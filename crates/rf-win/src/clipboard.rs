//! Explorer-compatible file clipboard: CF_HDROP + "Preferred DropEffect".

use std::path::PathBuf;

use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND, POINT};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
    OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::CF_HDROP;
use windows::Win32::UI::Shell::{DROPFILES, DragQueryFileW, HDROP};
use windows::core::w;

use crate::fileops::Transfer;
use crate::wide::wide;

const DROPEFFECT_COPY: u32 = 1;
const DROPEFFECT_MOVE: u32 = 2;
const DROPEFFECT_LINK: u32 = 4;

struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn open(owner: HWND) -> anyhow::Result<Guard> {
    // The clipboard can be briefly locked by another app; retry a few times.
    for _ in 0..10 {
        if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
            return Ok(Guard);
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    anyhow::bail!(crate::tr::tr("pano açılamadı"))
}

unsafe fn alloc(bytes: &[u8]) -> anyhow::Result<HGLOBAL> {
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let p = GlobalLock(h) as *mut u8;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(h);
        Ok(h)
    }
}

/// Empties the clipboard (so a paste can't pick up what was there before).
pub fn clear(owner: HWND) -> anyhow::Result<()> {
    let _g = open(owner)?;
    unsafe { EmptyClipboard()? };
    Ok(())
}

/// Changes every time the clipboard's content changes.
pub fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// Puts files on the clipboard for copy or cut. `owner` must be a real window (any thread).
pub fn set_files(owner: HWND, paths: &[PathBuf], kind: Transfer) -> anyhow::Result<()> {
    let header = DROPFILES {
        pFiles: std::mem::size_of::<DROPFILES>() as u32,
        pt: POINT::default(),
        fNC: false.into(),
        fWide: true.into(),
    };
    let mut bytes = Vec::new();
    bytes.extend_from_slice(unsafe {
        std::slice::from_raw_parts(&header as *const _ as *const u8, std::mem::size_of::<DROPFILES>())
    });
    for p in paths {
        for c in wide(p) {
            bytes.extend_from_slice(&c.to_le_bytes());
        }
    }
    bytes.extend_from_slice(&[0, 0]);
    let effect = match kind {
        // (as Explorer's own copy: copy, and a shortcut is allowed, which is what "Paste shortcut" asks for)
        Transfer::Copy => DROPEFFECT_COPY | DROPEFFECT_LINK,
        Transfer::Move => DROPEFFECT_MOVE,
    };
    let _g = open(owner)?;
    unsafe {
        EmptyClipboard()?;
        let h = alloc(&bytes)?;
        SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(h.0)))?;
        let fmt = RegisterClipboardFormatW(w!("Preferred DropEffect"));
        let h2 = alloc(&effect.to_le_bytes())?;
        SetClipboardData(fmt, Some(HANDLE(h2.0)))?;
        // Without the item list Explorer's menus only offer a plain Paste: no "Paste shortcut" on the desktop or in a folder.
        // (best effort: a clipboard without it still pastes files)
        if let Some(cida) = shell_id_list(paths) {
            let fmt = RegisterClipboardFormatW(w!("Shell IDList Array"));
            if let Ok(h3) = alloc(&cida) {
                let _ = SetClipboardData(fmt, Some(HANDLE(h3.0)));
            }
        }
    }
    Ok(())
}

/// The "Shell IDList Array" (CIDA) of `paths`: the folder they share as an absolute item id list, then each item's own id.
/// `None` when they do not share a folder or one of them cannot be named to the shell.
fn shell_id_list(paths: &[PathBuf]) -> Option<Vec<u8>> {
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{ILClone, ILFindLastID, ILFree, ILGetSize, ILRemoveLastID, SHParseDisplayName};
    use windows::core::PCWSTR;

    let parent = paths.first()?.parent()?.to_path_buf();
    if paths.iter().any(|p| p.parent() != Some(parent.as_path())) {
        return None;
    }
    unsafe fn bytes_of(pidl: *const ITEMIDLIST) -> Vec<u8> {
        unsafe { std::slice::from_raw_parts(pidl as *const u8, ILGetSize(Some(pidl)) as usize).to_vec() }
    }
    unsafe {
        let mut folder: *mut ITEMIDLIST = std::ptr::null_mut();
        let first = wide(&paths[0]);
        SHParseDisplayName(PCWSTR(first.as_ptr()), None, &mut folder, 0, None).ok()?;
        if folder.is_null() {
            return None;
        }
        let mut parts: Vec<Vec<u8>> = Vec::new();
        // the parent: the first item's list without its last id
        let up = ILClone(folder);
        let mut ok = !up.is_null();
        if ok {
            let _ = ILRemoveLastID(Some(up));
            parts.push(bytes_of(up));
            ILFree(Some(up));
        }
        ILFree(Some(folder));
        if !ok {
            return None;
        }
        for p in paths {
            let w = wide(p);
            let mut item: *mut ITEMIDLIST = std::ptr::null_mut();
            if SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut item, 0, None).is_err() || item.is_null() {
                ok = false;
                break;
            }
            parts.push(bytes_of(ILFindLastID(item)));
            ILFree(Some(item));
        }
        if !ok {
            return None;
        }
        // CIDA: the count of items, then the offsets of the parent and of each item, then the lists
        let n = paths.len() as u32;
        let head = 4 + 4 * (n + 1);
        let mut out = Vec::new();
        out.extend_from_slice(&n.to_le_bytes());
        let mut at = head;
        for part in &parts {
            out.extend_from_slice(&at.to_le_bytes());
            at += part.len() as u32;
        }
        for part in &parts {
            out.extend_from_slice(part);
        }
        Some(out)
    }
}

pub fn has_files() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() }
}

/// Is there something Paste can bring into a folder: files with paths, or files that live only in another program (a remote
/// desktop session, a tool that carries the clipboard between PCs: `crate::vfiles`)?
pub fn can_paste() -> bool {
    has_files() || crate::vfiles::clipboard_has()
}

/// Reads files + intended operation (cut → Move) from the clipboard.
pub fn get_files(owner: HWND) -> anyhow::Result<Option<(Vec<PathBuf>, Transfer)>> {
    if !has_files() {
        return Ok(None);
    }
    let _g = open(owner)?;
    unsafe {
        let h = GetClipboardData(CF_HDROP.0 as u32)?;
        let hdrop = HDROP(h.0);
        let n = DragQueryFileW(hdrop, u32::MAX, None);
        let mut out = Vec::with_capacity(n as usize);
        for i in 0..n {
            let len = DragQueryFileW(hdrop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            DragQueryFileW(hdrop, i, Some(&mut buf));
            out.push(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
        }
        let fmt = RegisterClipboardFormatW(w!("Preferred DropEffect"));
        let mut kind = Transfer::Copy;
        if let Ok(he) = GetClipboardData(fmt) {
            let hg = HGLOBAL(he.0);
            if GlobalSize(hg) >= 4 {
                let p = GlobalLock(hg) as *const u32;
                if !p.is_null() {
                    if *p & DROPEFFECT_MOVE != 0 {
                        kind = Transfer::Move;
                    }
                    let _ = GlobalUnlock(hg);
                }
            }
        }
        Ok(Some((out, kind)))
    }
}

/// Puts a picture on the clipboard: as a bitmap (CF_DIB, every app) and as PNG (the format
/// Discord, browsers and Office paste with transparency). `rgba` is `w * h * 4` bytes, top row
/// first; `png` is the same picture encoded.
pub fn set_image(owner: HWND, w: u32, h: u32, rgba: &[u8], png: &[u8]) -> anyhow::Result<()> {
    use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
    use windows::Win32::System::Ole::CF_DIB;
    anyhow::ensure!(rgba.len() == (w * h * 4) as usize, "picture size");
    let header = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w as i32,
        // positive height: rows bottom-up, what every reader of CF_DIB expects
        biHeight: h as i32,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: w * h * 4,
        ..Default::default()
    };
    let mut dib = Vec::with_capacity(std::mem::size_of::<BITMAPINFOHEADER>() + rgba.len());
    dib.extend_from_slice(unsafe { std::slice::from_raw_parts(&header as *const _ as *const u8, std::mem::size_of::<BITMAPINFOHEADER>()) });
    for row in (0..h as usize).rev() {
        for px in rgba[row * w as usize * 4..(row + 1) * w as usize * 4].chunks_exact(4) {
            dib.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
    }
    let _g = open(owner)?;
    unsafe {
        EmptyClipboard()?;
        SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(alloc(&dib)?.0)))?;
        let fmt = RegisterClipboardFormatW(w!("PNG"));
        SetClipboardData(fmt, Some(HANDLE(alloc(png)?.0)))?;
    }
    Ok(())
}

#[cfg(test)]
mod cida_tests {
    use super::*;

    #[test]
    fn item_list_names_the_folder_then_each_item() {
        let dir = std::env::temp_dir();
        let (a, b) = (dir.join("rf_cida_a.txt"), dir.join("rf_cida_b.txt"));
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let cida = shell_id_list(&[a.clone(), b.clone()]).expect("two files of one folder");
        let u = |i: usize| u32::from_le_bytes(cida[i..i + 4].try_into().unwrap());
        assert_eq!(u(0), 2);
        assert_eq!(u(4) as usize, 16, "the folder's list follows the three offsets");
        assert!(u(8) > u(4) && u(12) > u(8) && (u(12) as usize) < cida.len());
        // files of different folders cannot share a list
        assert!(shell_id_list(&[a.clone(), dir.parent().unwrap().join("x.txt")]).is_none());
        let _ = (std::fs::remove_file(a), std::fs::remove_file(b));
    }
}
