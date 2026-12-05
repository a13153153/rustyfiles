//! New-folder dialog: typed paths, missing parents and batch creation.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use gpui_kit::*;
use rf_core::Location;

use crate::folder_view::FolderView;
use crate::prompt::FolderSubmit;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Wanted {
    typed: String,
    target: PathBuf,
}

#[derive(Debug)]
struct Parsed {
    wanted: Vec<Wanted>,
    failures: Vec<(String, String)>,
}

#[derive(Debug)]
struct Batch {
    successes: Vec<(PathBuf, bool)>, // (target, existed before this line)
    undo_roots: Vec<PathBuf>,
    failures: Vec<(String, String)>,
}

impl FolderView {
    /// Opens the path-aware dialog for a disk folder. Archives and FTP keep their existing
    /// immediate-create-and-inline-rename flow.
    pub(crate) fn create_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shell_read_only(cx) {
            return;
        }
        let Some(base) = self.current_dir() else { return };
        if crate::archive_view::split(&base).is_some() || rf_win::ftp::is_ftp(&base) {
            self.create_new(true, cx);
            return;
        }

        let view = cx.entity().downgrade();
        crate::prompt::show_folder_paths(crate::t!("Yeni klasör").to_string(), move |text, submit, window, cx| {
            let several = submit == FolderSubmit::Batch;
            let wanted = parse_paths(&base, &text, several)?;
            let open_after = submit == FolderSubmit::CreateAndOpen;
            let handle = window.window_handle();
            let task = cx.background_executor().spawn(async move { create_all(wanted) });
            let view = view.clone();
            cx.spawn(async move |cx| {
                let batch = task.await;
                let _ = cx.update_window(handle, |_, window, cx| finish(&view, batch, several, open_after, window, cx));
            })
            .detach();
            Ok(())
        }, window, cx);
    }
}

fn parse_paths(base: &Path, text: &str, several: bool) -> Result<Parsed, String> {
    if !several && (text.contains('\n') || text.contains('\r')) {
        return Err(crate::t!("Geçersiz klasör adı").to_string());
    }
    let lines: Vec<&str> = if several { text.lines().collect() } else { vec![text] };
    let mut saw_path = false;
    let mut seen_typed = HashSet::new();
    let mut seen = HashSet::new();
    let mut wanted = Vec::new();
    let mut failures = Vec::new();
    for raw in lines {
        let mut typed = raw.trim();
        if typed.len() >= 2 && typed.starts_with('"') && typed.ends_with('"') {
            typed = typed[1..typed.len() - 1].trim();
        }
        if typed.is_empty() {
            continue;
        }
        saw_path = true;
        if !seen_typed.insert(typed.to_string()) {
            continue;
        }
        let parsed = parse_one(base, typed);
        let target = match parsed {
            Ok(target) => target,
            Err(why) if several => {
                failures.push((typed.to_string(), why));
                continue;
            }
            Err(why) => return Err(format!("{typed}: {why}")),
        };
        if seen.insert(target.clone()) {
            wanted.push(Wanted { typed: typed.to_string(), target });
        }
    }
    if !saw_path {
        return Err(crate::t!("Geçersiz klasör adı").to_string());
    }
    Ok(Parsed { wanted, failures })
}

fn parse_one(base: &Path, typed: &str) -> Result<PathBuf, String> {
    let path = Path::new(typed);
    let mut components = path.components();
    let has_prefix = matches!(components.next(), Some(Component::Prefix(_)));
    if !path.is_absolute() && (path.has_root() || has_prefix) {
        return Err(crate::t!("Geçersiz klasör adı").to_string());
    }
    for component in path.components() {
        if let Component::Normal(name) = component {
            let name = name.to_string_lossy();
            if let Err(e) = rf_core::rename::validate(&name) {
                return Err(crate::i18n::td(&e.to_string()));
            }
        }
    }
    let path = rf_core::addrcmd::normalize_lexical(path);
    let target = if path.is_absolute() { path } else { rf_core::addrcmd::normalize_lexical(&base.join(path)) };
    Ok(rf_core::history::clean_path(&target))
}

fn create_all(parsed: Parsed) -> Batch {
    let mut successes = Vec::new();
    let mut roots = Vec::new();
    let mut failures = parsed.failures;
    for item in parsed.wanted {
        match rf_win::fileops::ensure_folder_tree(&item.target) {
            Ok(done) => {
                if let Some(root) = done.created.first() {
                    roots.push(root.clone());
                }
                successes.push((done.target, done.existed));
            }
            Err(e) => failures.push((item.typed, crate::i18n::td(&format!("{e:#}")))),
        }
    }
    Batch { successes, undo_roots: minimal_roots(roots), failures }
}

fn minimal_roots(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.sort_by_key(|p| p.components().count());
    let mut roots = Vec::<PathBuf>::new();
    for path in paths {
        if !roots.iter().any(|root| path.starts_with(root)) {
            roots.push(path);
        }
    }
    roots
}

fn finish(view: &WeakEntity<FolderView>, batch: Batch, several: bool, open_after: bool, window: &mut Window, cx: &mut App) {
    match batch.undo_roots.as_slice() {
        [] => {}
        [one] => crate::undo::push(crate::undo::UndoOp::Created { path: one.clone() }),
        many => crate::undo::push(crate::undo::UndoOp::CreatedAll { paths: many.to_vec() }),
    }

    let completed = batch.successes.len();
    let single = (!several).then(|| batch.successes.first().cloned()).flatten();
    let navigate = single.as_ref().filter(|(_, existed)| *existed || open_after).map(|(path, _)| path.clone());
    let _ = view.update(cx, |folder, cx| {
        if let Some(path) = navigate {
            folder.navigate(Location::Path(path), cx);
        } else {
            if let Some((path, _)) = single.as_ref()
                && path.parent() == folder.current_dir().as_deref()
                && let Some(name) = path.file_name()
            {
                folder.set_reselect(name.to_string_lossy().into_owned());
            }
            folder.soft_reload(cx);
        }
    });

    if !batch.failures.is_empty() {
        let details = batch
            .failures
            .into_iter()
            .map(|(path, why)| format!("{path}\n{why}"))
            .collect::<Vec<_>>()
            .join("\n\n");
        let message = if several { format!("{}: {completed}\n\n{details}", crate::t!("Tamamlandı")) } else { details };
        crate::prompt::notice(crate::t!("İşlem başarısız"), message, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{minimal_roots, parse_paths};

    #[test]
    fn relative_absolute_unc_and_duplicate_paths_are_resolved() {
        let base = Path::new(r"C:\work");
        let got = parse_paths(base, "one\\two\nC:/data/./three\n\\\\server\\share\\four\none\\two", true).unwrap();
        let paths: Vec<_> = got.wanted.into_iter().map(|w| w.target).collect();
        assert_eq!(paths, [PathBuf::from(r"C:\work\one\two"), PathBuf::from(r"C:\data\three"), PathBuf::from(r"\\server\share\four")]);
        assert!(got.failures.is_empty());
    }

    #[test]
    fn parent_parts_and_outer_quotes_are_supported() {
        let got = parse_paths(Path::new(r"C:\work\here"), r#""..\there\final""#, false).unwrap();
        assert_eq!(got.wanted[0].target, PathBuf::from(r"C:\work\there\final"));
    }

    #[test]
    fn drive_relative_and_invalid_component_names_are_refused() {
        assert!(parse_paths(Path::new(r"D:\base"), r"C:relative", false).is_err());
        assert!(parse_paths(Path::new(r"D:\base"), r"ok\CON\last", false).is_err());
        assert!(parse_paths(Path::new(r"D:\base"), r"bad*name", false).is_err());
    }

    #[test]
    fn invalid_batch_lines_do_not_stop_valid_ones() {
        let got = parse_paths(Path::new(r"D:\base"), "one\nbad*name\ntwo\nbad*name", true).unwrap();
        assert_eq!(got.wanted.iter().map(|w| w.target.clone()).collect::<Vec<_>>(), [PathBuf::from(r"D:\base\one"), PathBuf::from(r"D:\base\two")]);
        assert_eq!(got.failures.len(), 1, "an exact duplicate is reported once");
        assert_eq!(got.failures[0].0, "bad*name");
    }

    #[test]
    fn nested_undo_roots_are_collapsed() {
        assert_eq!(
            minimal_roots(vec![PathBuf::from(r"C:\a\b"), PathBuf::from(r"C:\a"), PathBuf::from(r"D:\x")]),
            [PathBuf::from(r"C:\a"), PathBuf::from(r"D:\x")]
        );
    }
}
