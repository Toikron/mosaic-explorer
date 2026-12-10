//! What folders hold (`crate::folder_kind`; 0 = mixed), kept between runs so a folder is only ever looked into once
//! (`native.rs`: `kinds_path`, `load_kinds`, `Kinds`, `kinds`, `kind_of`, `save_kinds`, `mtime_secs`). Each answer
//! is stamped with the folder's modified time and recomputed when that changes. A `kvlog` store: a save appends the
//! new answers (the whole file, MBs, was rewritten every few minutes while browsing). Shared by every window of
//! the process: loaded once. `icons.rs` asks (`want_kinds`) and fills it (`got_kind`).

use std::collections::HashMap;
use std::time::Instant;

/// `%LOCALAPPDATA%\Mosaic\foldericons.bin` (the same file as before).
fn path() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Mosaic").join("foldericons.bin")
}

fn load() -> HashMap<String, (u8, u64)> {
    let kinds = crate::kvlog::load(&path());
    if !kinds.is_empty() {
        return kinds;
    }
    // the text file of earlier versions (`kind<TAB>mtime<TAB>path` per line), replaced at the first save
    let old = path().with_extension("txt");
    std::fs::read_to_string(old)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut f = l.splitn(3, '\t');
            let (k, m) = (f.next()?.parse().ok()?, f.next()?.parse().ok()?);
            Some((f.next()?.to_string(), (k, m)))
        })
        .collect()
}

/// The folders' kinds, loaded once.
pub(crate) struct Kinds {
    /// Folder path -> its kind, and its modified time when looked at.
    pub map: HashMap<String, (u8, u64)>,
    /// Folders in `map` changed (or dropped) since the last save.
    pub changed: Vec<String>,
    pub saved: Instant,
}

pub(crate) fn kinds() -> std::sync::MutexGuard<'static, Kinds> {
    static K: std::sync::LazyLock<std::sync::Mutex<Kinds>> = std::sync::LazyLock::new(|| std::sync::Mutex::new(Kinds { map: load(), changed: Vec::new(), saved: Instant::now() }));
    K.lock().unwrap_or_else(|e| e.into_inner())
}

/// What folder `path` holds, and its modified time then, if it was looked into.
pub(crate) fn kind_of(path: &str) -> Option<(u8, u64)> {
    kinds().map.get(path).copied()
}

/// The answers changed since the last save, appended to the file (the first save writes it whole, so the old
/// text file can go).
pub(crate) fn save() {
    let mut g = kinds();
    if !g.changed.is_empty() {
        g.saved = Instant::now();
        let changed = std::mem::take(&mut g.changed);
        if crate::kvlog::save(&path(), &g.map, &changed).is_ok() {
            let _ = std::fs::remove_file(path().with_extension("txt"));
        } else {
            g.changed = changed; // tried again next time
        }
    }
}

/// A file's modified time, in seconds since 1970 (0 when unknown).
pub(crate) fn mtime_secs(p: &str) -> u64 {
    std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}
