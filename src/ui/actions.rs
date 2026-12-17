//! What a menu item, a key or a button does to the selection or the folder on screen (`native.rs`: `Act`, `act`,
//! `undo`, `did`, `Undo`, `note_paste`, `new_folder`, `clip_read`, `clip_text`, `confirm`), and the status bar's
//! text (`flash`, `status`). Renaming in place is `rename.rs`'s.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use nsh_core::prelude::*;

use super::search;
use super::state::{self, PaneId, WinId};
use crate::i18n::t;
use crate::infrastructure::fileops;

/// The old `Act`, unchanged.
#[derive(Clone, Copy, PartialEq, Debug)]
#[allow(dead_code)]
pub(crate) enum Act {
    // on the selection
    Open,
    OpenHere, // a folder, listed in Mosaic
    OpenTab,  // … in a new tab
    Reveal,
    Props,
    Copy,
    Cut,
    Path,
    Rename,
    Del,
    DelNow, // skip the Recycle Bin
    SearchIn,
    Dupes, // the duplicate files in a folder
    // on the folder on screen (`here`), or the view: no selection needed
    Paste,
    PasteLink, // shortcuts to the clipboard's files
    NewFolder,
    HereProps,
    HereDupes,
    Refresh,
    SelectAll,
    Undo,
    View(i32), // grid tile size, 0: the list
    Sort(&'static str),
    Desc(bool),
    Group(&'static str), // by a column (sorted by it too); "": none
}

fn plural(n: usize) -> String {
    crate::i18n::t_plural("item", n as i64)
}

/// Do `a` in window `win`'s focused pane (`act`).
pub(crate) fn act(win: WinId, a: Act) {
    let Some(id) = state::focus_untracked(win) else { return };
    // the folder on screen, or the view: no selection needed
    match a {
        Act::Refresh => return search::run(id, 0, true),
        Act::SelectAll => return super::pane::select_all(id),
        Act::Undo => return undo(win),
        Act::View(size) => {
            let cur = state::pane_untracked(id).map_or(96, |p| p.size);
            return search::reshape(id, size > 0, if size > 0 { size } else { cur });
        }
        Act::Sort(_) | Act::Desc(_) => {
            state::update_pane(id, |p| match a {
                Act::Sort(k) => p.args.sort = k.into(),
                _ => p.args.dir = if matches!(a, Act::Desc(true)) { "desc" } else { "asc" }.into(),
            });
            return search::resort(id);
        }
        Act::Group(k) => {
            state::update_prefs(|p| p.grouped = !k.is_empty());
            if !k.is_empty() {
                state::update_pane(id, |p| p.args.sort = k.into());
            }
            super::save();
            return search::resort(id);
        }
        Act::PasteLink => {
            let Some(dir) = untracked(|| search::here(id)) else {
                flash(win, t("status.no_folder").into());
                return;
            };
            // the shortcuts made on the UI thread, as a drop's are (COM there)
            spawn(async move {
                let made = run_on_main_thread(move || crate::support::make_links(&crate::shell::clipboard_get().map(|c| c.0).unwrap_or_default(), &dir)).await.unwrap_or_default();
                let n = made.len();
                if n > 0 {
                    did(Undo::Made(made));
                }
                search::relist_soon();
                flash(win, t("status.copied").replace("{n}", &plural(n)));
            });
            return;
        }
        Act::HereDupes => {
            match untracked(|| search::here(id)) {
                Some(dir) => find_dupes(id, &dir),
                None => flash(win, t("status.no_folder").into()),
            }
            return;
        }
        Act::Paste | Act::NewFolder | Act::HereProps => {
            let Some(dir) = untracked(|| search::here(id)) else {
                flash(win, t("status.no_folder").into());
                return;
            };
            match a {
                Act::Paste => {
                    note_paste(&dir);
                    let (x, y) = cursor(); // where a paste's questions show
                    crate::shell::menu_verb(&dir, "paste", x, y)
                }
                Act::HereProps => crate::shell::properties(dir),
                _ => new_folder(win, &dir),
            }
            return;
        }
        _ => {}
    }
    let n = state::list_untracked(id).count();
    if n == 0 {
        return;
    }
    let paths = search::sel_paths(id);
    if paths.is_empty() {
        return;
    }
    let msg = match a {
        Act::OpenHere => return super::tabs::go_dir(win, &paths[0]),
        Act::OpenTab => return super::tabs::new_tab(win, &search::browse_q(&paths[0]), false),
        Act::Dupes => return find_dupes(id, &paths[0]),
        Act::Rename => return super::rename::start(id),
        Act::SearchIn => {
            let dir = if std::fs::metadata(&paths[0]).is_ok_and(|m| m.is_dir()) { paths[0].clone() } else { std::path::Path::new(&paths[0]).parent().map_or(String::new(), |d| d.to_string_lossy().into_owned()) };
            return search_in(win, id, &dir);
        }
        Act::Open => {
            // every one asked about is opened (the count is of the paths actually in hand)
            spawn(async move {
                if paths.len() > 5 && !confirm(t("confirm.open_items").replace("{n}", &paths.len().to_string())).await {
                    return;
                }
                for p in &paths {
                    super::pane::open_path(id, p, false);
                }
            });
            return;
        }
        Act::Reveal => return crate::shell::reveal(&paths[0]),
        Act::Props => return crate::shell::properties(paths[0].clone()),
        Act::Copy | Act::Cut => {
            let cut = matches!(a, Act::Cut);
            let r = crate::shell::clipboard_files(&paths, cut);
            super::pane::cut_poll(); // what's cut drawn faded at once
            match r {
                Ok(()) if cut => t("status.cut").replace("{n}", &plural(paths.len())),
                Ok(()) => t("status.copied").replace("{n}", &plural(paths.len())),
                Err(e) => t("status.failed").replace("{e}", &e),
            }
        }
        Act::Path => {
            let s = paths.join("\r\n");
            spawn(async move {
                let ok = run_on_main_thread(move || clip_text(&s)).await.unwrap_or(false);
                flash(win, t(if ok { "status.path_copied" } else { "status.clipboard_busy" }).into());
            });
            return;
        }
        Act::Del | Act::DelNow => {
            let recycle = matches!(a, Act::Del);
            spawn(async move {
                if !confirm(t(if recycle { "confirm.recycle" } else { "confirm.delete_now" }).replace("{n}", &plural(n))).await {
                    return;
                }
                super::preview::release(&paths);
                let Ok((res, gone)) = blocking(move || {
                    let res = fileops::delete_many(&paths, recycle);
                    let gone: Vec<String> = paths.iter().filter(|p| !fileops::exact(p).exists()).cloned().collect();
                    (res, gone)
                })
                .await
                else {
                    return;
                };
                if recycle && !gone.is_empty() {
                    did(Undo::Recycled(gone.clone()));
                }
                let gone = gone.len();
                search::relist_soon();
                super::pane::set_sel(id, Vec::new(), None, Some(None));
                let msg = if let (0, Err(e)) = (gone, &res) {
                    t("status.failed").replace("{e}", e)
                } else if gone == 0 {
                    t("status.nothing_deleted").into()
                } else if recycle {
                    t("status.moved_recycle").replace("{n}", &plural(gone))
                } else {
                    t("status.deleted").replace("{n}", &plural(gone))
                };
                flash(win, msg);
            });
            return;
        }
        _ => return, // the ones above, with no selection needed
    };
    flash(win, msg);
}

/// Where the mouse is on the screen (device pixels).
fn cursor() -> (i32, i32) {
    let mut p = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) };
    (p.x, p.y)
}

/// Search inside `dir` (and below it), the box ready for the words to look for. Back returns to before
/// (`search_in`).
fn search_in(win: WinId, id: PaneId, dir: &str) {
    let q = format!("descendant:\"{}\" ", dir.trim_end_matches('\\'));
    search::visit(id, q.trim_end());
    state::update_pane(id, |p| p.args.q = q.clone());
    search::run(id, 0, false);
    super::keys::focus_search(win);
}

/// The duplicate files in `dir` and below (`dupe:`), twins together. Back returns to before (`find_dupes`).
fn find_dupes(id: PaneId, dir: &str) {
    search::go(id, &format!("dupe: descendant:\"{}\"", dir.trim_end_matches('\\')));
}

/// The window's HWND (on the main thread only).
fn owner() -> windows_sys::Win32::Foundation::HWND {
    nsh_platform_windows::presenting_window().map_or(std::ptr::null_mut(), |h| h.0 as _)
}

/// A yes/no question in a message box owned by the window (`confirm`).
async fn confirm(text: String) -> bool {
    run_on_main_thread(move || unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDOK, MB_ICONQUESTION, MB_OKCANCEL};
        let w = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        MessageBoxW(owner(), w(&text).as_ptr(), w("Mosaic").as_ptr(), MB_OKCANCEL | MB_ICONQUESTION) == IDOK
    })
    .await
    .unwrap_or(false)
}

/// Text on the clipboard, owned by the window (`clip_text`): on the main thread.
fn clip_text(s: &str) -> bool {
    clip_put(owner(), s)
}

/// Text on the clipboard, owned by window `owner` (null: this thread) (`clip_text`).
pub(crate) fn clip_put(owner: windows_sys::Win32::Foundation::HWND, s: &str) -> bool {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows_sys::Win32::Foundation::GlobalFree;
    let bytes: Vec<u8> = s.encode_utf16().chain(std::iter::once(0)).flat_map(|c| c.to_le_bytes()).collect();
    unsafe {
        if OpenClipboard(owner) == 0 {
            return false;
        }
        EmptyClipboard();
        let h = crate::shell::global(&bytes);
        let ok = !SetClipboardData(13, h as _).is_null(); // CF_UNICODETEXT
        if !ok {
            GlobalFree(h as _);
        }
        CloseClipboard();
        ok
    }
}

/// The clipboard's text, if it holds some (`clip_read`).
pub(crate) fn clip_read() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    // SAFETY: the clipboard opened and closed around reading its CF_UNICODETEXT block, NUL-terminated by contract.
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let h = GetClipboardData(13); // CF_UNICODETEXT
        let p = if h.is_null() { std::ptr::null() } else { GlobalLock(h as _) as *const u16 };
        let s = (!p.is_null()).then(|| {
            let n = (0..).take_while(|&i| *p.add(i) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
        });
        if !p.is_null() {
            GlobalUnlock(h as _);
        }
        CloseClipboard();
        s
    }
}

// ---- undo (`Undo`, `did`, `undo`, `note_paste`, `new_folder`) ----------------------------------------------

/// A file operation done here, as Ctrl+Z reverses it. No redo (Ctrl+Y); drag-and-drop moves aren't recorded.
#[allow(dead_code)]
pub(crate) enum Undo {
    /// (now, was)
    Renamed(String, String),
    /// Where they were.
    Recycled(Vec<String>),
    /// A new folder: back to the Recycle Bin.
    Made(Vec<String>),
    /// A paste's copies (copy, original): back to the Recycle Bin.
    Copied(Vec<(String, String)>),
    /// A paste's moves: (now, was).
    Moved(Vec<(String, String)>),
}

thread_local!(static UNDO: RefCell<Vec<Undo>> = const { RefCell::new(Vec::new()) });

/// Note `u` for Ctrl+Z (the newest 100 kept).
pub(crate) fn did(u: Undo) {
    UNDO.with(|s| {
        let mut s = s.borrow_mut();
        s.push(u);
        if s.len() > 100 {
            s.remove(0);
        }
    });
}

/// Ctrl+Z: the newest operation reversed, as far as the files still allow (nothing put back over a newer file).
fn undo(win: WinId) {
    let Some(u) = UNDO.with(|s| s.borrow_mut().pop()) else {
        return flash(win, t("status.nothing_undo").into());
    };
    let release: Vec<String> = match &u {
        Undo::Renamed(now, _) => vec![now.clone()],
        Undo::Made(p) => p.clone(),
        Undo::Copied(p) | Undo::Moved(p) => p.iter().map(|p| p.0.clone()).collect(),
        Undo::Recycled(_) => Vec::new(),
    };
    super::preview::release(&release);
    spawn(async move {
        let ok = blocking(move || {
            let gone = |p: &String| !fileops::exact(p).exists();
            match u {
                Undo::Renamed(now, was) => !gone(&now) && (gone(&was) || now.to_lowercase() == was.to_lowercase()) && std::fs::rename(fileops::exact(&now), fileops::exact(&was)).is_ok(),
                Undo::Recycled(paths) => fileops::restore(&paths) > 0,
                Undo::Made(paths) => {
                    let there: Vec<String> = paths.into_iter().filter(|p| !gone(p)).collect();
                    !there.is_empty() && fileops::delete_many(&there, true).is_ok()
                }
                Undo::Copied(pairs) => {
                    // only what is still that copy: a cancelled paste leaves the name free for some other file (a
                    // file's copy keeps its size and date; a folder's gets a new date, so only that it's a folder)
                    let stamp = |p: &str| std::fs::metadata(p).ok().map(|m| if m.is_dir() { (0, None) } else { (m.len() + 1, m.modified().ok()) });
                    let there: Vec<String> = pairs.into_iter().filter(|(c, o)| stamp(c).is_some() && stamp(c) == stamp(o)).map(|p| p.0).collect();
                    !there.is_empty() && fileops::delete_many(&there, true).is_ok()
                }
                Undo::Moved(pairs) => {
                    let back: Vec<(String, String)> = pairs.into_iter().filter(|(now, was)| !gone(now) && gone(was)).collect();
                    !back.is_empty() && fileops::move_many(&back).is_ok()
                }
            }
        })
        .await
        .unwrap_or(false);
        flash(win, t(if ok { "status.undone" } else { "status.nothing_undo" }).into());
        search::relist_soon();
    });
}

/// Ctrl+V into `dir`: what the paste will make, noted for Ctrl+Z (checked again then, as the paste runs on its
/// own and may be cancelled). Names already there are left out: the shell asks about those, or makes "- Copy"s.
fn note_paste(dir: &str) {
    let Some((files, cut)) = crate::shell::clipboard_get() else { return };
    if cut {
        super::preview::release(&files);
    }
    let dest = std::path::Path::new(dir);
    let pairs: Vec<(String, String)> = files
        .into_iter()
        .filter_map(|f| {
            let to = dest.join(std::path::Path::new(&f).file_name()?);
            (!to.exists()).then(|| (to.to_string_lossy().into_owned(), f))
        })
        .collect();
    if pairs.is_empty() {
        return;
    }
    did(if cut { Undo::Moved(pairs) } else { Undo::Copied(pairs) });
}

/// New folder in `dir`: the first free "New folder", "New folder (2)", …, renamed in place once the list shows
/// it, as in Explorer (`new_folder`).
fn new_folder(win: WinId, dir: &str) {
    let stem = t("new.folder");
    let made = (1..1000).find_map(|k| {
        let p = std::path::Path::new(dir).join(if k == 1 { stem.to_string() } else { format!("{stem} ({k})") });
        match std::fs::create_dir(&p) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
            r => Some(r.map(|_| p)),
        }
    });
    match made {
        Some(Ok(p)) => {
            let p = p.to_string_lossy().into_owned();
            did(Undo::Made(vec![p.clone()]));
            super::rename::listed_soon(&p, true);
            search::relist_soon();
        }
        Some(Err(e)) => flash(win, t("status.failed").replace("{e}", &e.to_string())),
        None => {}
    }
}

/// Explorer's New ▸ was picked on folder `dir`'s empty space: the item that shows up there in the next 10 s opens
/// in rename, as in Explorer (`NEW_IN`).
pub(crate) fn expect_new(dir: &str) {
    super::rename::expect_new(dir);
}

// ---- the status bar's text (`flash`, `status`) --------------------------------------------------------------

/// Per window: a message the status bar shows until a time instead of its counts.
#[derive(Clone, Default)]
struct Flash(HashMap<WinId, (String, Instant)>);

/// Show `s` in window `win`'s status bar for 3.5 s (`flash`).
pub(crate) fn flash(win: WinId, s: String) {
    global::<Flash>().update(|f| {
        f.0.insert(win, (s, Instant::now() + Duration::from_millis(3500)));
    });
    spawn(async move {
        timer(Duration::from_millis(3600)).await;
        let g = global::<Flash>();
        if g.with_untracked(|f| f.0.get(&win).is_some_and(|m| m.1 <= Instant::now())) {
            g.update(|f| {
                f.0.remove(&win);
            });
        }
    });
}

/// `n` with the locale's thousands separator (`num`).
pub(crate) fn num(n: usize) -> String {
    let sep = String::from_utf16_lossy(&unsafe { crate::support::thousands() });
    let s = n.to_string();
    let mut out = String::new();
    for (k, c) in s.chars().enumerate() {
        if k > 0 && (s.len() - k).is_multiple_of(3) {
            out += &sep;
        }
        out.push(c);
    }
    out
}

/// The status bar's text for window `win` (tracked): a message just flashed, else Everything's formats: "$o
/// items", "$o items | Size: $s | Date Modified: $m | Path: $p", "$o items | $x items selected | $z", with the
/// index's progress (`status`).
pub(crate) fn status_text(win: WinId) -> String {
    if let Some(m) = global::<Flash>().with(|f| f.0.get(&win).filter(|m| Instant::now() < m.1).map(|m| m.0.clone())) {
        return m;
    }
    let Some(id) = state::focus_of(win) else { return String::new() };
    // Group by's headings aren't items
    let (matches, error) = state::results().with(|r| r.0.get(&id).map(|r| (r.matches - r.groups, r.error.clone())).unwrap_or_default());
    let ix = search::index();
    let items = |n: usize| crate::i18n::t_count("item", n as i64, &num(n));
    let mut s = items(matches);
    if ix.scanning {
        s += &t("status.indexing").replace("{items}", &items(ix.objects));
    }
    let eta_suffix = |eta: Duration| {
        let e = eta.as_secs();
        match e {
            0..=119 => t("status.eta_secs").replace("{s}", &e.to_string()),
            120..=5399 => t("status.eta_min").replace("{m}", &(e / 60).to_string()),
            _ => t("status.eta_hm").replace("{h}", &(e / 3600).to_string()).replace("{m}", &((e % 3600) / 60).to_string()),
        }
    };
    let tags = state::pane(id).is_some_and(|p| p.args.tags);
    if let Some((done, all, eta)) = crate::metadata_progress().filter(|_| tags) {
        s += &t("status.reading_metadata").replace("{done}", &num(done)).replace("{all}", &num(all));
        if let Some(eta) = eta {
            s += &eta_suffix(eta);
        }
    }
    if let Some((done, all, eta)) = crate::content_progress(ix.content.0, ix.content.1) {
        s += &t("status.building_index").replace("{done}", &num(done)).replace("{all}", &num(all));
        if let Some(eta) = eta {
            s += &eta_suffix(eta);
        }
    }
    if let Some(e) = &error {
        s += &t("status.error").replace("{e}", e);
    }
    let sel = state::lists().with(|l| l.0.get(&id).map(|l| (l.sel.clone(), l.count())).unwrap_or_default());
    let n = sel.1 - untracked(|| search::heads_in(id, &sel.0));
    if n == 1 {
        if let Some(r) = untracked(|| sel.0.iter().flat_map(|&(a, b)| a..=b).find_map(|i| search::row_at(id, i).filter(|r| !r.head))) {
            if !r.size_s.is_empty() {
                s += &t("status.size").replace("{size}", &r.size_s);
            }
            s += &t("status.date_path").replace("{date}", &r.date).replace("{path}", &r.dir);
        }
    } else if n > 1 {
        let (seen, bytes) = untracked(|| search::sel_loaded(id));
        s += &t("status.selected").replace("{items}", &items(n));
        if bytes > 0 || seen < n {
            s += &format!(" | {}{}", crate::support::fmt_size(bytes), if seen < n { "+" } else { "" });
        }
    }
    s
}
