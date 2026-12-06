//! The one switch for the jobs that need administrator rights (Settings › Advanced, off by default). On: Windows asks once and the
//! helper (`rf_elevate`) is set up; the features that need the rights ask the helper from then on, without a prompt. Off: everything
//! is removed and rustyfiles never asks for the rights. Design and the reasons: notes/design/2026-12-05-yonetici-anahtari.md.
//!
//! The switch shows what is true (the helper's task is there), not a setting: a task removed from outside reads as off.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::{App, AppContext, SharedString};
use parking_lot::Mutex;

use crate::t;

/// Whether the switch is shown in Settings: not before a feature uses the helper (an on switch that unlocks nothing would only
/// ask for administrator rights for nothing). Debug builds show it all the same, for trying the set-up itself. True since Disk usage
/// reads a hard disk's file table through the helper (#1155).
pub const OFFERED: bool = true;

/// Whether the helper's task is there for this user.
pub static ON: AtomicBool = AtomicBool::new(false);

/// What the last turn of the switch came to, shown under it until the app is closed.
static NOTE: Mutex<Option<SharedString>> = Mutex::new(None);

/// While Windows' prompt is open or the helper is being set up (the switch is not turned again meanwhile).
static BUSY: AtomicBool = AtomicBool::new(false);

/// Reads whether the switch is on (off the interface's thread: it asks the task service).
pub fn refresh_state() {
    let on = rf_elevate::win::user_sid().is_some_and(|sid| rf_elevate::win::task_exists(&sid));
    ON.store(on, Ordering::Relaxed);
}

pub fn note() -> Option<SharedString> {
    NOTE.lock().clone()
}

pub fn busy() -> bool {
    BUSY.load(Ordering::Relaxed)
}

/// The outcome of a turn of the switch, as words for the note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Ready,
    Limited,
    Declined,
    Missing,
    Failed,
    Unreached,
    Removed,
}

fn words(o: Outcome) -> SharedString {
    match o {
        Outcome::Ready => t!("Hazır: yardımcı yönetici izniyle çalışıyor."),
        Outcome::Limited => t!("Bu hesap yönetici değil: yardımcı kuruldu ama yönetici izni olmadan çalışıyor."),
        Outcome::Declined => t!("Windows izin vermedi; hiçbir şey değişmedi."),
        Outcome::Missing => t!("Yardımcı program uygulamanın yanında bulunamadı."),
        Outcome::Failed => t!("Yardımcı kurulamadı ya da kaldırılamadı."),
        Outcome::Unreached => t!("Yardımcı kuruldu ama ona ulaşılamadı."),
        Outcome::Removed => t!("Kapatıldı; yardımcı ve görevi kaldırıldı."),
    }
    .into()
}

/// The blocking part of a turn: Windows' prompt, the helper's set-up or removal, then a question to the helper.
fn turn(on: bool) -> Outcome {
    let Some(sid) = rf_elevate::win::user_sid() else { return Outcome::Failed };
    let Some(helper) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(rf_elevate::EXE_NAME))).filter(|p| p.is_file())
    else {
        return Outcome::Missing;
    };
    let args = format!("{} --user {sid}", if on { "install" } else { "uninstall" });
    match rf_elevate::win::run_elevated(&helper, &args) {
        rf_elevate::win::PromptResult::Declined => return Outcome::Declined,
        rf_elevate::win::PromptResult::NotStarted => return Outcome::Missing,
        rf_elevate::win::PromptResult::Ran(code) if code != rf_elevate::exit::OK => {
            log::warn!("admin helper: {} ended with {code}", if on { "install" } else { "uninstall" });
            return Outcome::Failed;
        }
        rf_elevate::win::PromptResult::Ran(_) => {}
    }
    if !on {
        return Outcome::Removed;
    }
    match rf_elevate::win::call(&rf_elevate::Request::Version).map(|a| rf_elevate::parse_version_answer(&a)) {
        Ok(Some((_, true))) => Outcome::Ready,
        Ok(Some((_, false))) => Outcome::Limited,
        Ok(None) | Err(_) => {
            log::warn!("admin helper: set up, but no answer");
            Outcome::Unreached
        }
    }
}

/// The biggest record number taken from the helper's answer: a table of this many records is some 2.4 GB in memory already (a C: drive
/// has about five million). A larger number is a damaged answer, not a volume.
const MAX_RECORD: u32 = 100_000_000;

/// Disk usage's first try (#1155): the folder's tree from the volume's file table, asked of the helper. `None` whenever it is not
/// to be used or does not work, and the caller walks the folders as it always did: the switch is off, the folder is not on a fixed
/// local NTFS drive on a spinning disk (an SSD walks faster than the table is read), no task, an old helper that does not know the
/// request, a wrong or slow or cut answer, a cancel. Blocks: runs on the scan's own thread.
///
/// Only the drive letter goes to the helper; it answers names, sizes and folders of that volume, and the tree is cut from it here.
pub fn fast_tree(root: &std::path::Path, cancel: &AtomicBool, progress: &rf_win::diskusage::Progress) -> Option<rf_win::diskusage::DiskTree> {
    use rf_win::mft::{Name, Record, Table};
    if !ON.load(Ordering::Relaxed) {
        return None;
    }
    let letter = rf_win::diskusage::mft_volume(root)?;
    let started = std::time::Instant::now();
    let mut table = Table::default();
    let answer = rf_elevate::win::call_mft(
        letter,
        cancel,
        |l| {
            if l.record > MAX_RECORD {
                return;
            }
            table.add(Record {
                number: l.record as u64,
                dir: l.dir,
                names: vec![Name { parent: l.parent as u64, name: l.name.to_string() }],
                size: l.size,
                has_size: !l.dir,
                attrs: if l.dir { 0x10 } else { 0x20 },
                ..Default::default()
            });
        },
        |n| progress.entries.store(n, Ordering::Relaxed),
    );
    if let Err(e) = answer {
        // (a helper that does not know the request answers a text line: BadMagic. Quiet, it is the expected old-helper case.)
        log::info!("disk usage: the file table of {letter}: was not used ({e:?}), walking");
        return None;
    }
    let read = started.elapsed();
    progress.entries.store(0, Ordering::Relaxed);
    let tree = rf_win::diskusage::DiskTree::from_mft(root, &table, cancel, progress);
    log::info!("disk usage: {letter}: from the file table, {} entries, helper {read:?}, tree {:?}", table.links.len(), started.elapsed());
    tree
}

/// Turns the switch: `on` is what the user asked for.
pub fn toggle(on: bool, cx: &mut App) {
    if BUSY.swap(true, Ordering::Relaxed) {
        return;
    }
    let work = cx.background_spawn(async move {
        let o = turn(on);
        refresh_state();
        o
    });
    cx.spawn(async move |cx| {
        let o = work.await;
        *NOTE.lock() = Some(words(o));
        BUSY.store(false, Ordering::Relaxed);
        cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}
