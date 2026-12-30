//! Delete (to the Recycle Bin, or for good), move, and restore from the Recycle Bin: thin, best-effort wrappers.

use std::mem::zeroed;
use std::path::{Path, PathBuf};

use windows_sys::Win32::UI::Shell::{SHFileOperationW, FOF_ALLOWUNDO, FOF_MULTIDESTFILES, FOF_NOCONFIRMATION, FOF_NOCONFIRMMKDIR, FOF_SILENT, FO_COPY, FO_DELETE, FO_MOVE, SHFILEOPSTRUCTW};

/// `pFrom` / `pTo` lists: each path NUL-terminated, the whole list ending with an extra NUL.
fn list<'a>(paths: impl Iterator<Item = &'a str>) -> Vec<u16> {
    let mut v: Vec<u16> = paths.flat_map(|p| p.encode_utf16().chain([0])).collect();
    v.push(0);
    v
}

/// Names the shell would act on wrongly, made outside Windows (by WSL say), are refused: one with `*` or `?` it takes
/// as a pattern, acting on every file that matches; one ending in a dot or a space it trims, acting on the file
/// without them (`a.` deletes `a`).
fn wild<'a>(mut paths: impl Iterator<Item = &'a str>) -> Result<(), String> {
    let trims = |p: &str| p.split('\\').any(|c| c.ends_with([' ', '.']) && c != "." && c != "..");
    match paths.find_map(|p| Some(p.strip_prefix(r"\\?\").unwrap_or(p)).filter(|p| p.contains(['*', '?']) || trims(p))) {
        Some(p) if p.contains(['*', '?']) => Err("a name with * or ? in it".into()),
        Some(_) => Err("a name ending in a dot or a space".into()),
        None => Ok(()),
    }
}

/// `path` as Windows must take it literally (`\\?\C:\…`, `\\?\UNC\server\…`): the plain form drops a trailing dot
/// or space from each name, so renaming or checking `a.` would reach `a`.
pub fn exact(path: &str) -> PathBuf {
    match path {
        p if p.starts_with(r"\\?\") => p.into(),
        p if p.starts_with(r"\\") => format!(r"\\?\UNC\{}", &p[2..]).into(),
        p if p.get(1..3) == Some(":\\") => format!(r"\\?\{p}").into(),
        p => p.into(),
    }
}

fn shell_op(func: u32, from: &[u16], to: Option<&[u16]>, flags: u32) -> Result<(), String> {
    let mut op: SHFILEOPSTRUCTW = unsafe { zeroed() };
    op.wFunc = func;
    op.pFrom = from.as_ptr();
    op.pTo = to.map_or(std::ptr::null(), |t| t.as_ptr());
    op.fFlags = (flags | FOF_NOCONFIRMATION | FOF_SILENT) as u16;
    // SAFETY: `op` is fully initialized and the lists outlive the call.
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc != 0 {
        return Err(shell_err(rc));
    }
    if op.fAnyOperationsAborted != 0 {
        return Err("cancelled".into());
    }
    Ok(())
}

/// Remove duplicates and any path nested inside a folder that is already in `paths`, so deleting a folder
/// together with files found inside it never fails on the already-gone child.
fn prune_nested(paths: &[String]) -> Vec<String> {
    let mut order: Vec<&str> = paths.iter().map(|p| p.as_str()).collect();
    order.sort_by_key(|p| p.len());
    let mut kept: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for p in order {
        let low = p.trim_end_matches('\\').to_lowercase();
        if low.match_indices('\\').any(|(i, _)| seen.contains(&low[..i])) {
            continue;
        }
        if seen.insert(low) {
            kept.push(p.to_string());
        }
    }
    kept
}

#[derive(Default, Debug)]
pub(crate) struct DeleteReport {
    pub gone: Vec<String>,
    pub failed: Vec<(String, String)>,
}

/// Shell objects must stay on one STA. A shared blocking worker can already
/// belong to another COM apartment, so own a thread for the whole selection.
pub(crate) async fn delete_selected(paths: Vec<String>, recycle: bool, owner: Option<isize>) -> Result<DeleteReport, String> {
    let (send, recv) = oneshot::channel();
    std::thread::Builder::new()
        .name("Mosaic delete".into())
        .spawn(move || {
            let _ = send.send(delete_sta(&paths, recycle, owner));
        })
        .map_err(|e| e.to_string())?;
    recv.await.map_err(|e| e.to_string())?
}

/// PerformOperations can return success after skipping a locked file. Probe
/// the remaining path for a sharing or permission error without changing it.
fn delete_error(path: &str) -> Option<String> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT};
    std::fs::OpenOptions::new()
        .access_mode(DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(exact(path))
        .err()
        .map(|e| e.to_string())
}

/// Explorer records the long spelling in the Recycle Bin. Expand 8.3 names
/// before the item disappears, without resolving symlinks to their targets.
fn undo_path(path: String) -> String {
    use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
    if path.contains('~') {
        let short: Vec<_> = path.encode_utf16().chain([0]).collect();
        let n = unsafe { GetLongPathNameW(short.as_ptr(), std::ptr::null_mut(), 0) };
        if n > 0 {
            let mut long = vec![0; n as usize];
            let len = unsafe { GetLongPathNameW(short.as_ptr(), long.as_mut_ptr(), n) };
            if len > 0 && len < n {
                return String::from_utf16(&long[..len as usize]).unwrap_or(path);
            }
        }
    }
    path
}

/// Let Explorer show its progress and Cancel button. Mosaic already confirmed
/// the selection and reports skipped items, so suppress only those two prompts.
fn delete_flags(recycle: bool) -> windows::Win32::UI::Shell::FILEOPERATION_FLAGS {
    use windows::Win32::UI::Shell::{FOFX_ADDUNDORECORD, FOFX_RECYCLEONDELETE, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_NO_CONNECTED_ELEMENTS, FOF_WANTNUKEWARNING};
    let mut flags = FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_NO_CONNECTED_ELEMENTS;
    if recycle {
        flags |= FOFX_RECYCLEONDELETE | FOFX_ADDUNDORECORD | FOF_WANTNUKEWARNING;
    }
    flags
}

fn delete_sta(paths: &[String], recycle: bool, owner: Option<isize>) -> Result<DeleteReport, String> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{FileOperation, IFileOperation, IShellItem, SHCreateItemFromParsingName};

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }
    // SAFETY: the guard balances successful initialization on this thread,
    // after the operation and all its shell items have been released.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok().map_err(|e| e.to_string())?;
    let _apartment = Apartment;
    let op: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER) }.map_err(|e| e.to_string())?;
    if let Some(h) = owner {
        unsafe { op.SetOwnerWindow(HWND(h as _)) }.map_err(|e| e.to_string())?;
    }
    unsafe { op.SetOperationFlags(delete_flags(recycle)) }.map_err(|e| e.to_string())?;
    let mut report = DeleteReport::default();
    let mut queued = Vec::new();
    for path in prune_nested(paths) {
        let queue = || -> Result<(), String> {
            if !Path::new(&path).is_absolute() || path.contains('\0') || Path::new(&path).parent().is_none() {
                return Err(std::io::Error::from_raw_os_error(123).to_string());
            }
            wild(std::iter::once(path.as_str()))?;
            // An indexed result may be stale or inaccessible (e.g. Prefetch).
            // Don't mistake a file that was already missing for a successful delete.
            std::fs::symlink_metadata(exact(&path)).map_err(|e| e.to_string())?;
            let item: IShellItem = unsafe { SHCreateItemFromParsingName(&HSTRING::from(path.as_str()), None) }.map_err(|e| e.to_string())?;
            unsafe { op.DeleteItem(&item, None) }.map_err(|e| e.to_string())
        };
        match queue() {
            Ok(()) => queued.push(if recycle { undo_path(path) } else { path }),
            Err(e) => report.failed.push((path, e)),
        }
    }
    if !queued.is_empty() {
        let error = unsafe { op.PerformOperations() }.err().map(|e| e.to_string());
        for path in queued {
            match std::fs::symlink_metadata(exact(&path)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => report.gone.push(path),
                Err(e) => report.failed.push((path, e.to_string())),
                Ok(_) => {
                    let reason = delete_error(&path).or_else(|| error.clone()).unwrap_or_default();
                    report.failed.push((path, reason));
                }
            }
        }
    }
    Ok(report)
}

/// Delete every item in `paths` in a single shell operation: to the Recycle Bin with `recycle` (one undo group and
/// one progress UI), else for good. UI-less and non-interactive: the caller asks first.
pub fn delete_many(paths: &[String], recycle: bool) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    let paths = prune_nested(paths);
    wild(paths.iter().map(|p| p.as_str()))?;
    shell_op(FO_DELETE, &list(paths.iter().map(|p| p.as_str())), None, if recycle { FOF_ALLOWUNDO } else { 0 })
}

/// Move each `(from, to)`, across volumes too, making `to`'s folders as needed.
pub fn move_many(pairs: &[(String, String)]) -> Result<(), String> {
    if pairs.is_empty() {
        return Ok(());
    }
    wild(pairs.iter().flat_map(|p| [p.0.as_str(), p.1.as_str()]))?;
    let (from, to) = (list(pairs.iter().map(|p| p.0.as_str())), list(pairs.iter().map(|p| p.1.as_str())));
    shell_op(FO_MOVE, &from, Some(&to), FOF_MULTIDESTFILES | FOF_NOCONFIRMMKDIR | FOF_ALLOWUNDO)
}

/// Copy or move `paths` into the folder `dir` the way Explorer does a drop: its progress, and its questions when a
/// name is taken (replace, skip, keep both). Undoable from Explorer too.
pub fn transfer(paths: &[String], dir: &str, copy: bool, owner: isize) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    wild(paths.iter().map(|p| p.as_str()).chain([dir]))?;
    let (from, to) = (list(paths.iter().map(|p| p.as_str())), list(std::iter::once(dir)));
    let mut op: SHFILEOPSTRUCTW = unsafe { zeroed() };
    op.hwnd = owner as _;
    op.wFunc = if copy { FO_COPY } else { FO_MOVE };
    op.pFrom = from.as_ptr();
    op.pTo = to.as_ptr();
    op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMMKDIR) as u16;
    // SAFETY: `op` is fully initialized and the lists outlive the call.
    match unsafe { SHFileOperationW(&mut op) } {
        0 if op.fAnyOperationsAborted != 0 => Err("cancelled".into()),
        0 => Ok(()),
        rc => Err(shell_err(rc)),
    }
}

/// SHFileOperation's result as words: below 0x71 it is a Windows error (32: the file is open in another program),
/// which Windows words in the user's language; above, one of the shell's own codes.
fn shell_err(rc: i32) -> String {
    match rc {
        1..0x71 => std::io::Error::from_raw_os_error(rc).to_string().split(" (os error").next().unwrap_or_default().trim().into(),
        _ => format!("failed (code {rc})"),
    }
}

/// A Recycle Bin `$I…` record: when the item was deleted (FILETIME) and the path it was deleted from.
fn recycled_from(b: &[u8]) -> Option<(u64, String)> {
    let num = |r: std::ops::Range<usize>| Some(u64::from_le_bytes(b.get(r)?.try_into().ok()?));
    let name = match num(0..8)? {
        1 => b.get(24..24 + 520)?, // Vista – 8.1: a fixed MAX_PATH buffer
        2 => {
            let n = u32::from_le_bytes(b.get(24..28)?.try_into().ok()?) as usize;
            b.get(28..28 + n * 2)?
        }
        _ => return None,
    };
    let w: Vec<u16> = name.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
    Some((num(16..24)?, String::from_utf16_lossy(&w)))
}

/// Put each of `paths` back from the Recycle Bin where it was deleted from (its newest deletion), as Explorer's
/// Restore does: the bin's `$R…` item moved back and its `$I…` record dropped. Returns how many came back.
pub fn restore(paths: &[String]) -> usize {
    let mut back = 0;
    // each drive's bin read once (not once per file: undoing a 1000-file delete took half a minute): where each
    // item came from, its newest deletion
    let mut bins: std::collections::HashMap<String, std::collections::HashMap<String, (u64, PathBuf)>> = Default::default();
    for p in paths {
        let Some(drive) = p.get(..3).filter(|d| d.ends_with(":\\")) else { continue };
        let bin = bins.entry(drive.to_lowercase()).or_insert_with(|| {
            let mut best: std::collections::HashMap<String, (u64, PathBuf)> = Default::default();
            // only the user's own SID folder is readable: the rest are skipped
            for sid in std::fs::read_dir(Path::new(drive).join("$Recycle.Bin")).into_iter().flatten().flatten() {
                for e in std::fs::read_dir(sid.path()).into_iter().flatten().flatten() {
                    if !e.file_name().to_string_lossy().starts_with("$I") {
                        continue;
                    }
                    let Some((when, from)) = std::fs::read(e.path()).ok().and_then(|b| recycled_from(&b)) else { continue };
                    let b = best.entry(from.to_lowercase()).or_insert((when, e.path()));
                    if when > b.0 {
                        *b = (when, e.path());
                    }
                }
            }
            best
        });
        let Some((_, info)) = bin.remove(&p.to_lowercase()) else { continue };
        let item = info.with_file_name(format!("$R{}", &info.file_name().unwrap_or_default().to_string_lossy()[2..]));
        // something new took its place (or may have: one it can't look at): leave both alone
        if !matches!(std::fs::symlink_metadata(p), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
            continue;
        }
        if let Some(dir) = Path::new(p).parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if std::fs::rename(&item, p).is_ok() {
            let _ = std::fs::remove_file(&info);
            back += 1;
        }
    }
    back
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_deletes_allow_shell_progress_and_keep_recycling_explicit() {
        use windows::Win32::UI::Shell::{FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING};
        for recycle in [true, false] {
            let flags = delete_flags(recycle);
            assert!(!flags.contains(FOF_SILENT));
            assert!(flags.contains(FOF_NOERRORUI));
            assert!(!flags.contains(FOFX_EARLYFAILURE));
            assert_eq!(flags.contains(FOFX_RECYCLEONDELETE), recycle);
            assert_eq!(flags.contains(FOF_WANTNUKEWARNING), recycle);
        }
    }

    #[test]
    fn prune_nested_drops_children_and_duplicates_only() {
        let v = vec![
            r"C:\Users\A\Desktop\tequila-win64\tequila.exe".to_string(),
            r"C:\Users\A\Desktop\tequila-win64 (1)\.tequila-install.lock".to_string(),
            r"C:\Users\A\Desktop\tequila-win64".to_string(),
            r"C:\Users\A\Desktop\tequila-win64 (1)".to_string(),
            r"c:\users\a\desktop\tequila-win64".to_string(),
            r"C:\Users\A\Downloads\tequila-win64.zip".to_string(),
        ];
        assert_eq!(
            prune_nested(&v),
            vec![
                r"C:\Users\A\Desktop\tequila-win64",
                r"C:\Users\A\Desktop\tequila-win64 (1)",
                r"C:\Users\A\Downloads\tequila-win64.zip",
            ]
        );
    }

    #[test]
    fn shell_errors_are_worded() {
        assert!(!shell_err(32).contains("code") && !shell_err(32).is_empty());
        assert_eq!(shell_err(0x7C), "failed (code 124)");
    }

    #[test]
    fn names_the_shell_would_trim_are_refused_and_kept_whole() {
        assert!(wild([r"C:\a\twin."].into_iter()).is_err());
        assert!(wild([r"C:\a\sp \x.txt"].into_iter()).is_err());
        assert!(wild([r"C:\a\b*.txt"].into_iter()).is_err());
        assert!(wild([r"C:\a\.git\b.txt", r"C:\a\..\b"].into_iter()).is_ok());
        assert_eq!(exact(r"C:\a\twin."), PathBuf::from(r"\\?\C:\a\twin."));
        assert_eq!(exact(r"\\srv\share\a."), PathBuf::from(r"\\?\UNC\srv\share\a."));
        assert_eq!(exact(r"\\?\C:\a"), PathBuf::from(r"\\?\C:\a"));
    }

    #[test]
    fn reads_both_recycle_record_versions() {
        let path: Vec<u8> = "C:\\a\\b.txt".encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect();
        let mut v2 = [2u64.to_le_bytes(), 5u64.to_le_bytes(), 77u64.to_le_bytes()].concat();
        v2.extend(((path.len() / 2) as u32).to_le_bytes());
        v2.extend(&path);
        assert_eq!(recycled_from(&v2), Some((77, "C:\\a\\b.txt".into())));
        let mut v1 = [1u64.to_le_bytes(), 5u64.to_le_bytes(), 9u64.to_le_bytes()].concat();
        v1.extend(&path);
        v1.resize(24 + 520, 0);
        assert_eq!(recycled_from(&v1), Some((9, "C:\\a\\b.txt".into())));
        assert_eq!(recycled_from(&[3, 0, 0]), None);
    }

    /// Exercise Explorer's progress dialog on a large selection, then time Undo.
    #[test]
    #[ignore = "shows Windows progress while recycling and restoring 1000 temporary files"]
    fn restore_many_is_quick() {
        let tag = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("MosaicQA-progress-{tag}"));
        std::fs::create_dir(&dir).unwrap();
        let paths: Vec<String> = (0..1000).map(|i| dir.join(format!("u{i}.txt")).to_string_lossy().into_owned()).collect();
        for p in &paths {
            std::fs::write(p, "x").unwrap();
        }
        let report = delete_sta(&paths, true, None).unwrap();
        let t = std::time::Instant::now();
        let back = restore(&report.gone);
        eprintln!("restored {back} in {:?}", t.elapsed());
        assert!(report.failed.is_empty(), "{:?}", report.failed.first());
        assert_eq!(back, paths.len());
        for p in paths {
            std::fs::remove_file(p).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
    }
}
