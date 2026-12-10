//! The Save / Open / Select folder window (`native_save.rs`'s picker): `mosaic --nsh --save <dialog>`, started by
//! the watcher (`mosaic-dialogs.exe --dialogs`, unchanged) for another program's file window, which it keeps hidden.
//! This window shows the dialog's folder; a bar along its bottom (the status bar moves up under the toolbar) has
//! the name box, the type dropdown, "Windows dialog" and Save / Open / Select folder and Cancel. The answer is
//! checked here, then typed into the hidden dialog, which saves or opens as it would have.
//!
//! API: `begin()` (from `run`, before the window), `active()`, `title()`, `place()` (the first window's),
//! `start_dir()` (its first tab's folder), `open_arg()` (`--open <folder>`: a folder opened in place of
//! Explorer), `bar(win)` (the bar, under the panes), `open(id, path)` (a row opened: true when taken here).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use nsh_core::element::desktop::{current_window, WindowRef};
use nsh_core::prelude::*;
use windows_sys::Win32::Foundation::HWND;

use super::metrics::{label, width, BOX_H, FONT, LH};
use super::search;
use super::state::{self, PaneId, WinId};
use super::theme::{c, hex, mix, now};
use crate::i18n::t;
use crate::support::save::{self as ns, Kind};

/// What a file name can't have (`native.rs` `BAD_NAME`).
const BAD_NAME: &str = "\\/:*?\"<>|";

/// What the dialog asked for, read once at the start.
struct Pick {
    dlg: isize,
    kind: Kind,
    types: Vec<String>,
    ty: usize,
    name: String, // as the app suggested it
    app: String,
    start: String,
}

static PICK: OnceLock<Pick> = OnceLock::new();
/// Answered (or gone): closing the window no longer cancels, the dialog coming forward no longer brings this one.
static DONE: AtomicBool = AtomicBool::new(false);
/// This window's HWND, once shown.
static MAIN: AtomicIsize = AtomicIsize::new(0);

fn pick() -> Option<&'static Pick> {
    PICK.get()
}

fn dlg() -> HWND {
    pick().map_or(std::ptr::null_mut(), |p| p.dlg as HWND)
}

fn wz(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// `--save <dialog>`: read what the dialog suggests. Started for a dialog that is gone already: nothing to do.
pub(crate) fn begin() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CB_GETCOUNT, CB_GETCURSEL, CB_GETLBTEXT, CB_GETLBTEXTLEN};
    let args: Vec<String> = std::env::args().collect();
    let Some(dlg) = args.iter().position(|a| a == "--save").and_then(|i| args.get(i + 1)).and_then(|s| s.parse::<isize>().ok()) else { return };
    let h = dlg as HWND;
    // SAFETY: messages to another process's window, answered (or failed) by Windows; buffers sized as asked.
    unsafe {
        let Some(kind) = ns::kind(h) else { std::process::exit(0) };
        let (mut types, mut ty, mut name) = (Vec::new(), 0, String::new());
        if kind == Kind::Save {
            let Some(p) = ns::parts(h) else { std::process::exit(0) };
            let n = ns::send(p.types, CB_GETCOUNT, 0, 0).max(0) as usize;
            types = (0..n)
                .map(|i| {
                    let len = ns::send(p.types, CB_GETLBTEXTLEN, i, 0).clamp(0, 1000) as usize;
                    let mut b = vec![0u16; len + 1];
                    ns::send(p.types, CB_GETLBTEXT, i, b.as_mut_ptr() as isize);
                    String::from_utf16_lossy(&b[..len])
                })
                .collect();
            ty = (ns::send(p.types, CB_GETCURSEL, 0, 0).max(0) as usize).min(n.saturating_sub(1));
            name = ns::text(p.name);
        }
        let app = ns::program_name(&ns::exe_of(h));
        let start = ns::dialog_dir(h)
            .or_else(|| Some(ns::last_dir()).filter(|d| std::path::Path::new(d).is_dir()))
            .or_else(downloads)
            .unwrap_or_else(|| "C:\\".into());
        let _ = PICK.set(Pick { dlg, kind, types, ty, name, app, start });
    }
}

/// The user's Downloads folder (the first of the old `side::user_dirs`).
fn downloads() -> Option<String> {
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, FOLDERID_Downloads, KF_FLAG_DEFAULT};
    // SAFETY: the returned string is read, then freed with CoTaskMemFree as the API asks.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, windows::Win32::Foundation::HANDLE::default()).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
        s
    }
}

/// A Save/Open/folder window, this one.
pub(crate) fn active() -> bool {
    PICK.get().is_some()
}

/// The folder its first tab lists: the dialog's.
#[allow(dead_code)] // the tabs' first window (`session`) lists it: not called yet
pub(crate) fn start_dir() -> Option<String> {
    pick().map(|p| p.start.clone())
}

/// `--open <folder>`: a folder opened from the desktop or elsewhere, in place of Explorer (the Tools menu's
/// "Open folders in Mosaic" registers `mosaic.exe --open "%1"`).
#[allow(dead_code)] // the tabs' first window (`session`) lists it: not called yet
pub(crate) fn open_arg(args: &[String]) -> Option<String> {
    args.iter().position(|a| a == "--open").and_then(|i| args.get(i + 1)).cloned()
}

/// The button that answers, which also names the window: Save, Open, Select folder.
fn verb(k: Kind) -> &'static str {
    match k {
        Kind::Save => t("save.save"),
        Kind::Open => t("save.open"),
        Kind::Folder => t("save.select"),
    }
}

/// "Save as — Firefox", "Open — Firefox", "Select folder — Firefox".
pub(crate) fn title() -> Option<String> {
    pick().map(|p| format!("{} — {}", if p.kind == Kind::Save { t("save.title") } else { verb(p.kind) }, p.app))
}

/// Where the window opens (points: x, y, width, height): where it was last left ("save_place"), else centred at
/// 80 % on the screen of the app's window.
pub(crate) fn place() -> Option<(f32, f32, f32, f32)> {
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindow, GW_OWNER};
    let p = pick()?;
    let saved = crate::support::load_settings().get("save_place").and_then(|s| {
        let v: Vec<i32> = s.split(',').filter_map(|x| x.trim().parse().ok()).collect();
        (v.len() >= 4 && v[2] > v[0] && v[3] > v[1]).then(|| (v[0], v[1], v[2], v[3]))
    });
    // SAFETY: plain queries with out structs sized as the API asks.
    unsafe {
        let mon = match saved {
            Some((l, t, r, b)) => MonitorFromPoint(windows_sys::Win32::Foundation::POINT { x: (l + r) / 2, y: (t + b) / 2 }, MONITOR_DEFAULTTONEAREST),
            None => MonitorFromWindow(GetWindow(p.dlg as HWND, GW_OWNER), MONITOR_DEFAULTTONEAREST),
        };
        let (mut dx, mut dy) = (96u32, 96u32);
        GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let s = dx.max(1) as f32 / 96.0;
        let (l, t, r, b) = match saved {
            Some(x) => x,
            None => {
                let mut mi: MONITORINFO = std::mem::zeroed();
                mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                if GetMonitorInfoW(mon, &mut mi) == 0 {
                    return None;
                }
                let a = mi.rcWork;
                let (w, h) = ((a.right - a.left) * 4 / 5, (a.bottom - a.top) * 4 / 5);
                let (x, y) = (a.left + (a.right - a.left - w) / 2, a.top + (a.bottom - a.top - h) / 2);
                (x, y, x + w, y + h)
            }
        };
        Some((l as f32 / s, t as f32 / s, (r - l) as f32 / s, (b - t) as f32 / s))
    }
}

// ---- the window's life --------------------------------------------------------------------------------------

/// What the bar keeps while the window is up (engine thread).
struct Live {
    win: WinId,
    me: Option<WindowRef>,
    /// The name box's text.
    text: Signal<String>,
    /// The type picked (an index into `types`).
    ty: Signal<usize>,
    /// The name box has the focus.
    focused: Signal<bool>,
    /// The bad-character tip shows.
    tip: Signal<bool>,
    /// What the list's selection put in the name box, and the full paths it stands for (files found by a search
    /// are in many folders): used as long as the box still says that.
    chosen: (String, Vec<String>),
    input: ElementRef,
}

thread_local!(static LIVE: RefCell<Option<Live>> = const { RefCell::new(None) });

fn live<R>(f: impl FnOnce(&mut Live) -> R) -> Option<R> {
    LIVE.with(|l| l.borrow_mut().as_mut().map(f))
}

/// This window and the dialog: the dialog takes the activation first (Windows then hands it back to the app when
/// the dialog closes), then this window hides (`leave`). Hidden first, it gave it to whatever came next.
async fn leave() {
    let (d, main) = (dlg() as isize, MAIN.load(Ordering::Relaxed));
    let _ = run_on_main_thread(move || {
        // SAFETY: plain calls on window handles (another process's dialog, this window).
        unsafe {
            ns::front(d as HWND);
            if main != 0 {
                windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(main as HWND, windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE);
            }
        }
    })
    .await;
}

/// The window goes (its work done, or the dialog gone).
fn close_window() {
    if let Some(me) = live(|l| l.me.clone()).flatten() {
        me.close();
    }
}

/// The window closing without an answer (×, Alt+F4, File > Exit, Cancel) is Cancel (`windows::close` calls it too,
/// as the old WM_CLOSE did).
pub(crate) fn closing() {
    if DONE.swap(true, Ordering::Relaxed) || !active() {
        return;
    }
    keep_place();
    let d = dlg() as isize;
    let _ = run_on_main_thread(move || {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, IDCANCEL, WM_COMMAND};
        // SAFETY: plain calls on another process's window handle.
        unsafe {
            ns::front(d as HWND); // see `leave`
            PostMessageW(d as HWND, WM_COMMAND, IDCANCEL as usize, 0);
        }
    });
}

/// Where the window is, for the next one ("save_place": "left,top,right,bottom,maximized" of its normal size).
fn keep_place() {
    let main = MAIN.load(Ordering::Relaxed);
    if main == 0 {
        return;
    }
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowPlacement, SW_SHOWMAXIMIZED, WINDOWPLACEMENT};
    // SAFETY: an out struct sized as the API asks, for this process's own window.
    let place = unsafe {
        let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
        wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
        (GetWindowPlacement(main as HWND, &mut wp) != 0).then(|| {
            let r = wp.rcNormalPosition;
            format!("{},{},{},{},{}", r.left, r.top, r.right, r.bottom, (wp.showCmd == SW_SHOWMAXIMIZED as u32) as u8)
        })
    };
    if let Some(p) = place {
        remember("save_place", p);
    }
}

/// A setting this window writes (the folder answered in, its place): kept in the settings at once.
fn remember(key: &str, v: String) {
    state::update_prefs(|p| {
        p.rest.insert(key.to_string(), v);
    });
    super::save();
}

// ---- names ----------------------------------------------------------------------------------------------------

/// Names as an Open dialog takes several: "a.txt" "b.txt".
fn quoted(names: &[String]) -> String {
    if names.len() == 1 {
        return names[0].clone();
    }
    names.iter().map(|n| format!("\"{n}\"")).collect::<Vec<_>>().join(" ")
}

/// What was typed, as names: `"a" "b"` is two, anything else one.
fn unquote(s: &str) -> Vec<String> {
    let s = s.trim();
    if !s.starts_with('"') {
        return if s.is_empty() { Vec::new() } else { vec![s.to_string()] };
    }
    s.split('"').skip(1).step_by(2).map(str::trim).filter(|n| !n.is_empty()).map(String::from).collect()
}

fn file_name(p: &str) -> String {
    std::path::Path::new(p).file_name().map_or_else(|| p.to_string(), |n| n.to_string_lossy().into_owned())
}

/// The extensions a type's label lists: "Web Page, complete (*.htm;*.html)" → htm, html. None for "*.*".
fn exts(label: &str) -> Vec<String> {
    let Some(inner) = label.rfind('(').map(|k| &label[k + 1..]).and_then(|s| s.split(')').next()) else { return Vec::new() };
    inner.split(';').filter_map(|p| p.trim().strip_prefix("*.")).filter(|e| !e.is_empty() && !e.contains('*')).map(str::to_lowercase).collect()
}

fn ext(name: &str) -> String {
    name.rsplit_once('.').map(|x| x.1.to_lowercase()).unwrap_or_default()
}

/// `name` with type `to`'s extension: in place of one from `from`'s list, else added. Kept when `to` takes any.
fn with_ext(name: &str, from: &[String], to: &[String]) -> String {
    let Some(new) = to.first() else { return name.to_string() };
    if to.contains(&ext(name)) {
        return name.to_string();
    }
    match name.rsplit_once('.') {
        Some((stem, e)) if from.contains(&e.to_lowercase()) => format!("{stem}.{new}"),
        _ => format!("{name}.{new}"),
    }
}

/// Names Windows keeps for devices, whatever the extension.
fn reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit() && stem.as_bytes()[3] != b'0')
}

// ---- the list and the answer ----------------------------------------------------------------------------------

/// The folder pane `id` lists.
fn listed(id: PaneId) -> Option<String> {
    state::pane_untracked(id).and_then(|p| search::listed_dir(&p.args.q))
}

/// The list's selection in the name box, unless something was typed there. Save: one file's name. Open: the files.
/// Folder: the one folder picked, else the folder on screen.
fn picked(id: PaneId, rows: Vec<(String, bool)>) {
    let Some(kind) = pick().map(|p| p.kind) else { return };
    let paths: Vec<String> = match kind {
        Kind::Save if rows.len() == 1 && !rows[0].1 => vec![rows[0].0.clone()],
        Kind::Open => rows.iter().filter(|r| !r.1).map(|r| r.0.clone()).collect(),
        Kind::Folder if rows.len() == 1 && rows[0].1 => vec![rows[0].0.clone()],
        Kind::Folder if rows.is_empty() => listed(id).into_iter().collect(),
        _ => Vec::new(),
    };
    if paths.is_empty() {
        return;
    }
    let shown = quoted(&paths.iter().map(|p| file_name(p)).collect::<Vec<_>>());
    live(|l| {
        // typed in: kept; still what the list put there (or empty): follows it
        if !l.focused.get_untracked() || l.text.get_untracked() == l.chosen.0 {
            l.text.set(shown.clone());
            l.chosen = (shown, paths);
        }
    });
}

/// A file or folder opened in pane `id`'s list: true when this window takes it. Save: a folder is listed, a file
/// is the one to save over. Open: the file (with the rest of the selection, if it is part of it) is the answer.
/// Folder: a folder is listed.
pub(crate) fn open(id: PaneId, path: &str) -> bool {
    let Some(kind) = pick().map(|p| p.kind) else { return false };
    let dir = std::fs::metadata(path).is_ok_and(|m| m.is_dir()) || crate::direct::server(path);
    match kind {
        _ if dir => search::browse_to(id, path),
        Kind::Save => {
            let name = file_name(path);
            live(|l| l.text.set(name.clone()));
            if !DONE.load(Ordering::Relaxed) {
                let parent = std::path::Path::new(path).parent().map(|d| d.to_string_lossy().into_owned());
                spawn(commit_save(name, parent)); // its own folder: a recursive listing shows subfolders' files
            }
        }
        Kind::Open => {
            // the box shows the selection when the opened file is in it; else just this one
            live(|l| {
                if !l.chosen.1.iter().any(|c| c == path) {
                    l.chosen = (file_name(path), vec![path.to_string()]);
                    l.text.set(l.chosen.0.clone());
                }
            });
            spawn(commit());
        }
        Kind::Folder => {}
    }
    true
}

fn focus_name() {
    if let Some(r) = live(|l| l.input) {
        r.focus();
    }
}

/// Save / Open / Select folder: checked here (so no Windows box pops up behind the hidden dialog), then handed to
/// the dialog.
async fn commit() {
    let Some(p) = pick() else { return };
    if DONE.load(Ordering::Relaxed) {
        return; // answered already (a few files opened at once)
    }
    let Some((win, typed, chosen)) = live(|l| (l.win, l.text.get_untracked(), (l.chosen.0 == l.text.get_untracked()).then(|| l.chosen.1.clone()))) else { return };
    let dir = state::focus_untracked(win).and_then(listed).filter(|d| std::path::Path::new(d).is_dir());
    // what the selection put there, else what was typed: full paths, or names in the folder on screen
    let at = |n: &str| match &dir {
        _ if std::path::Path::new(n).is_absolute() => Some(n.to_string()),
        Some(d) => Some(std::path::Path::new(d).join(n).to_string_lossy().into_owned()),
        None => None,
    };
    match p.kind {
        Kind::Save => commit_save(typed, dir).await,
        Kind::Open => {
            let paths = match chosen {
                Some(c) => c,
                None => {
                    let names = unquote(&typed);
                    if names.is_empty() {
                        return focus_name();
                    }
                    let Some(paths) = names.iter().map(|n| at(n)).collect::<Option<Vec<_>>>() else { return super::dialogs::warn(t("save.no_folder")).await };
                    paths
                }
            };
            // a folder typed in: listed here
            if paths.len() == 1 && std::path::Path::new(&paths[0]).is_dir() {
                live(|l| l.text.set(String::new()));
                if let Some(id) = state::focus_untracked(win) {
                    search::browse_to(id, &paths[0]);
                }
                return;
            }
            if let Some(gone) = paths.iter().find(|p| !std::path::Path::new(p).is_file()) {
                return super::dialogs::warn(t("save.not_found").replace("{name}", &file_name(gone))).await;
            }
            let remember = paths.first().and_then(|p| std::path::Path::new(p).parent()).map(|d| d.to_string_lossy().into_owned());
            hand_over(quoted(&paths), false, remember).await;
        }
        Kind::Folder => {
            let target = match chosen {
                Some(c) => c.into_iter().next(),
                None if typed.trim().is_empty() => dir.clone(),
                None => at(typed.trim()),
            };
            let Some(target) = target.filter(|t| std::path::Path::new(t).is_dir()) else {
                return super::dialogs::warn(t("save.not_found").replace("{name}", typed.trim())).await;
            };
            hand_over(target.clone(), true, Some(target)).await;
        }
    }
}

/// The answer typed into the hidden dialog's name box, then its button. A folder dialog first goes into the folder
/// typed (that is what its button does with a path), then takes the folder it is in. If the dialog stays (it said
/// no, with a message of its own), the real dialog it is.
async fn hand_over(answer: String, folder: bool, remember: Option<String>) {
    DONE.store(true, Ordering::Relaxed);
    keep_place();
    leave().await;
    let d = dlg() as isize;
    let ok = blocking(move || {
        use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindow, PostMessageW, IDOK, WM_COMMAND, WM_SETTEXT};
        // SAFETY: messages to another process's window, with NUL-terminated text that outlives them.
        unsafe {
            let dlg = d as HWND;
            let e = ns::name_edit(dlg);
            if !e.is_null() {
                ns::send(e, WM_SETTEXT, 0, wz(&answer).as_ptr() as isize);
                PostMessageW(dlg, WM_COMMAND, IDOK as usize, 0);
                if folder {
                    // in it once its box shows the folder's name in place of the path (measured: ~50 ms)
                    let t0 = Instant::now();
                    while IsWindow(dlg) != 0 && ns::text(e) == answer && t0.elapsed() < Duration::from_secs(2) {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    if IsWindow(dlg) != 0 && ns::text(e) == answer {
                        ns::unhide(dlg); // it never went in: its own OK now would answer with some other folder
                        return false;
                    }
                    ns::send(e, WM_SETTEXT, 0, wz("").as_ptr() as isize);
                    PostMessageW(dlg, WM_COMMAND, IDOK as usize, 0);
                }
            }
            true
        }
    })
    .await
    .unwrap_or(false);
    if ok {
        finish(remember).await;
    } else {
        close_window();
    }
}

/// Waits for the dialog to take the answer: remembered when it did, the real dialog shown when it didn't.
async fn finish(remember: Option<String>) -> bool {
    let d = dlg() as isize;
    let taken = blocking(move || {
        use windows_sys::Win32::UI::WindowsAndMessaging::IsWindow;
        let t0 = Instant::now();
        // SAFETY: plain checks of another process's window handle.
        unsafe {
            while IsWindow(d as HWND) != 0 && t0.elapsed() < Duration::from_secs(3) {
                std::thread::sleep(Duration::from_millis(20));
            }
            let taken = IsWindow(d as HWND) == 0;
            if !taken {
                ns::unhide(d as HWND);
            }
            taken
        }
    })
    .await
    .unwrap_or(false);
    if taken {
        if let Some(dir) = remember {
            *ns::DIR.lock().unwrap() = dir.clone();
            remember_dir(dir);
        }
    }
    close_window();
    taken
}

fn remember_dir(dir: String) {
    remember("save_dir", dir);
}

async fn commit_save(typed: String, dir: Option<String>) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CBN_EDITCHANGE, CBN_SELCHANGE, CBN_SELENDOK, CB_SETCURSEL, GetDlgCtrlID, GetParent, PostMessageW, IDOK, WM_COMMAND, WM_SETTEXT};
    let Some(p) = pick() else { return };
    let ty = live(|l| l.ty.get_untracked()).unwrap_or(p.ty);
    let mut name = typed.trim().trim_end_matches(['.', ' ']).to_string();
    if name.is_empty() || name.contains(|c: char| BAD_NAME.contains(c) || c < ' ') {
        focus_name();
        if !name.is_empty() {
            show_tip();
        }
        return;
    }
    if reserved(&name) {
        return super::dialogs::warn(t("save.reserved").replace("{name}", &name)).await;
    }
    let want = p.types.get(ty).map(|s| exts(s)).unwrap_or_default();
    if !want.is_empty() && !want.contains(&ext(&name)) {
        name = format!("{name}.{}", want[0]);
    }
    let Some(dir) = dir else {
        return super::dialogs::warn(t("save.no_folder")).await;
    };
    let path = std::path::Path::new(&dir).join(&name).to_string_lossy().into_owned();
    match std::fs::metadata(&path) {
        Ok(m) if m.is_dir() => return super::dialogs::warn(t("save.is_folder").replace("{name}", &name)).await,
        Ok(_) => {
            let win = live(|l| l.win).unwrap_or(0);
            if !super::dialogs::confirm_warning(win, t("save.replace").replace("{name}", &name)).await {
                return;
            }
            // the old one to the Recycle Bin first: the dialog then has nothing to ask
            let gone = path.clone();
            if !blocking(move || crate::infrastructure::fileops::delete_many(&[gone], true).is_ok()).await.unwrap_or(false) {
                return super::dialogs::warn(t("save.cant_replace")).await;
            }
        }
        Err(_) => {}
    }
    DONE.store(true, Ordering::Relaxed);
    keep_place();
    leave().await;
    let d = dlg() as isize;
    let answer = path.clone();
    let handed = blocking(move || {
        let dlg = d as HWND;
        // SAFETY: messages to another process's window, with NUL-terminated text that outlives them.
        unsafe {
            let Some(p) = ns::parts(dlg) else {
                ns::unhide(dlg);
                return false;
            };
            // the type first (the dialog rewrites the name's extension when it changes), then the name, then its Save
            if !p.types.is_null() {
                let id = GetDlgCtrlID(p.types) as usize;
                ns::send(p.types, CB_SETCURSEL, ty, 0);
                ns::send(GetParent(p.types), WM_COMMAND, (CBN_SELENDOK as usize) << 16 | id, p.types as isize);
                ns::send(GetParent(p.types), WM_COMMAND, (CBN_SELCHANGE as usize) << 16 | id, p.types as isize);
            }
            ns::send(p.name, WM_SETTEXT, 0, wz(&answer).as_ptr() as isize);
            ns::send(GetParent(p.name_box), WM_COMMAND, (CBN_EDITCHANGE as usize) << 16 | GetDlgCtrlID(p.name_box) as usize, p.name_box as isize);
            PostMessageW(dlg, WM_COMMAND, IDOK as usize, 0);
            true
        }
    })
    .await
    .unwrap_or(false);
    if !handed {
        return close_window();
    }
    if finish(Some(dir)).await {
        crate::recent::note(&path, false);
    }
}

/// Cancel: the dialog answered with Cancel, the window gone.
fn cancel() {
    closing();
    close_window();
}

/// "Windows dialog": the real one, in place of this window.
fn give_back() {
    DONE.store(true, Ordering::Relaxed);
    keep_place();
    spawn(async move {
        leave().await;
        let d = dlg() as isize;
        let _ = run_on_main_thread(move || {
            // SAFETY: another process's window handle, shown again.
            unsafe { ns::unhide(d as HWND) }
        })
        .await;
        close_window();
    });
}

fn show_tip() {
    let Some(tip) = live(|l| l.tip) else { return };
    tip.set(true);
    spawn(async move {
        timer(Duration::from_secs(4)).await;
        tip.set(false);
    });
}

// ---- the bar along the bottom ---------------------------------------------------------------------------------

/// "File name:", or "Folder:" when picking one.
fn label_of(k: Kind) -> &'static str {
    if k == Kind::Folder {
        t("save.folder_label")
    } else {
        t("save.name_label")
    }
}

/// The bar's height: two rows for a Save with types, else one; then a gap and the buttons.
pub(crate) fn height() -> f32 {
    let Some(p) = pick() else { return 0.0 };
    let rows = 1.0 + (p.kind == Kind::Save && !p.types.is_empty()) as i32 as f32;
    14.0 + rows * BOX_H + (rows - 1.0) * 6.0 + 30.0 + BOX_H + 14.0
}

/// A chevron (`Canvas::chevron`) at (x, y), pointing down or up.
fn chevron(p: Painter, x: f32, y: f32, half: f32, down: bool, c: Hsla, w: f32) -> Painter {
    let d = if down { half / 2.0 } else { -half / 2.0 };
    use nsh_core::canvas::{LineCap, LineJoin};
    p.stroke_color(c).line_width(w).line_cap(LineCap::Round).line_join(LineJoin::Round).begin_path().move_to(x - half, y - d).line_to(x, y + d).line_to(x + half, y - d).stroke()
}

/// Window `win`'s bar (nothing when it isn't a Save/Open/folder window), as Windows' own: a row per box, full
/// width, labels right-aligned before them; a gap; [Windows dialog] at the left and [Save] [Cancel] at the right.
pub(crate) fn bar(win: WinId) -> AnyElement {
    // one window answers: the first
    let Some(p) = pick().filter(|_| LIVE.with(|l| l.borrow().is_none())) else { return view().into_element() };
    let kind = p.kind;
    let types = p.types.clone();
    let typed = signal(p.name.clone());
    let ty = signal(p.ty);
    let focused = signal(false);
    let tip = signal(false);
    let input_ref = element_ref();
    let me = current_window();
    LIVE.with(|l| *l.borrow_mut() = Some(Live { win, me: Some(me.clone()), text: typed, ty, focused, tip, chosen: Default::default(), input: input_ref }));
    started(me.clone());
    // the list's selection follows into the name box
    effect(move || {
        let Some(id) = state::focus_of(win) else { return };
        let sel = state::list(id).sel;
        let _ = state::result(id).gen;
        let rows: Vec<(String, bool)> = untracked(|| sel.iter().flat_map(|&(a, b)| a..=b).take(10_000).filter_map(|i| search::row_at(id, i)).map(|r| (r.path, r.is_dir)).collect());
        untracked(|| picked(id, rows));
    });
    let col = 16.0 + width(label_of(kind)).max(if types.is_empty() { 0.0 } else { width(t("save.type_label")) }) + 8.0;
    let bh = height();
    let mut v = view()
        .relative()
        .h(px(bh))
        .bg(move || hex(mix(now().card, now().text, 0.04))) // a shade off the bars: lighter on dark, darker on light
        .child(view().absolute().left(px(0.0)).right(px(0.0)).top(px(0.0)).h(px(1.0)).bg(c(|t| t.line)));
    let ty_y = ((BOX_H - LH) / 2.0).floor();
    // labels end where the boxes begin
    let right_label = |s: &'static str, top: f32| view().absolute().left(px(0.0)).w(px(col - 8.0)).top(px(top + ty_y)).h(px(LH)).flex_row().justify_end().child(label(s).text_color(c(|t| t.text)));
    let name_top = 14.0;
    v = v.child(right_label(label_of(kind), name_top));
    let bad = BAD_NAME.chars().map(String::from).collect::<Vec<_>>().join("  ");
    let stem = p.name.rfind('.').filter(|&k| k > 0).unwrap_or(p.name.len());
    let stem = p.name[..stem].encode_utf16().count() as u32;
    let input = nsh_core::element::input()
        .absolute()
        .left(px(8.0))
        .right(px(8.0))
        .top(px(ty_y - 1.0))
        .h(px(LH + 2.0))
        .element_ref(&input_ref)
        .value(move || typed.get())
        .selected_range((0, stem))
        .auto_focus(true)
        .font_family(FONT)
        .text_size(px(12.0))
        .line_height(nsh_core::LineHeight::Points(Points(LH)))
        .text_color(c(|t| t.text))
        .caret_color(c(|t| t.text))
        .on_focus(move || focused.set(true))
        .on_blur(move || focused.set(false))
        .on_change(move |s: &str| {
            // a Save's name can't have what Windows keeps out of names: dropped, with a tip saying what that is
            if kind == Kind::Save {
                let clean: String = s.chars().filter(|&ch| !BAD_NAME.contains(ch)).collect();
                if clean != s {
                    show_tip();
                }
                typed.set(clean);
            } else {
                typed.set(s.to_string());
            }
        })
        .on_submit(move |_: &str| {
            spawn(commit());
        })
        .on_key_press(move |k: &str| {
            if k == "Escape" {
                cancel();
            }
        });
    v = v.child(
        view()
            .absolute()
            .left(px(col))
            .right(px(16.0))
            .top(px(name_top))
            .h(px(BOX_H))
            .rounded(px(4.0))
            .border(px(1.0))
            .bg(c(|t| t.bg))
            .border_color(move || hex(if focused.get() { now().accent } else { now().line }))
            .on_press(move |_: &PressEvent| focus_name())
            .child(input)
            .child(
                view()
                    .absolute()
                    .left(px(0.0))
                    .bottom(px(BOX_H + 4.0))
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(4.0))
                    .border(px(1.0))
                    .bg(c(|t| t.card))
                    .border_color(c(|t| t.line))
                    .opacity(move || if tip.get() { 1.0_f32 } else { 0.0 })
                    .pointer_events(PointerEvents::None)
                    .child(text(bad).font_family(FONT).text_size(px(12.0)).whitespace_nowrap().text_color(c(|t| t.text))),
            ),
    );
    if !types.is_empty() {
        let top = name_top + BOX_H + 6.0;
        v = v.child(right_label(t("save.type_label"), top));
        let hot = signal(false);
        let r = element_ref();
        let box_w = signal(0.0f32);
        let types2 = types.clone();
        let types3 = types.clone();
        v = v.child(
            view()
                .absolute()
                .left(px(col))
                .right(px(16.0))
                .top(px(top))
                .h(px(BOX_H))
                .rounded(px(4.0))
                .border(px(1.0))
                .bg(c(|t| t.bg))
                .border_color(move || hex(if hot.get() { now().muted } else { now().line }))
                .element_ref(&r)
                .on_layout(move |b: &Bounds<Points>| {
                    if box_w.get_untracked() != b.size.width.0 {
                        box_w.set(b.size.width.0);
                    }
                })
                .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
                .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
                .on_press(move |_: &PressEvent| type_menu(win, r, box_w.get_untracked(), types2.clone(), ty, typed))
                .child(view().absolute().left(px(9.0)).right(px(25.0)).top(px(ty_y)).h(px(LH)).child(label(move || types3.get(ty.get()).cloned().unwrap_or_default()).text_color(c(|t| t.text))))
                .child(
                    view()
                        .absolute()
                        .right(px(0.0))
                        .top(px(0.0))
                        .w(px(26.0))
                        .h(px(BOX_H))
                        .pointer_events(PointerEvents::None)
                        .child(canvas(move || chevron(Painter::new(), 13.0, BOX_H / 2.0, 3.5, true, hex(now().text), 1.25)).absolute().inset(px(0.0))),
                ),
        );
    }
    // the buttons, along the bottom
    let top = bh - 14.0 - BOX_H;
    let btn = |s: &str| (width(s) + 32.0).max(96.0);
    let cancel_w = btn(t("save.cancel"));
    let ok_w = btn(verb(kind));
    let ok_hot = signal(false);
    v = v.child(
        view()
            .absolute()
            .right(px(16.0 + cancel_w + 10.0))
            .w(px(ok_w))
            .top(px(top))
            .h(px(BOX_H))
            .rounded(px(4.0))
            .flex_row()
            .items_center()
            .justify_center()
            // the default button: filled with the accent
            .bg(move || hex(if ok_hot.get() { mix(now().accent, now().text, 0.15) } else { now().accent }))
            .on_mouse_enter(move |_: &MouseEvent| ok_hot.set(true))
            .on_mouse_leave(move |_: &MouseEvent| ok_hot.set(false))
            .on_press(move |_: &PressEvent| {
                spawn(commit());
            })
            .child(label(verb(kind)).text_color(c(|t| t.bg))),
    );
    v = v.child(
        view()
            .absolute()
            .right(px(16.0))
            .w(px(cancel_w))
            .top(px(top))
            .h(px(BOX_H))
            .rounded(px(4.0))
            .border(px(1.0))
            .flex_row()
            .items_center()
            .justify_center()
            .bg(c(|t| t.card))
            .border_color(c(|t| t.line))
            .hover(|s| s.bg(c(|t| t.hl)))
            .on_press(move |_: &PressEvent| cancel())
            .child(label(t("save.cancel")).text_color(c(|t| t.text))),
    );
    // where Windows has "Hide Folders": a quiet link, ˄ before it
    let win_hot = signal(false);
    let ink_ = move || hex(if win_hot.get() { now().text } else { now().muted });
    v = v.child(
        view()
            .absolute()
            .left(px(10.0))
            .w(px(width(t("save.windows")) + 36.0))
            .top(px(top))
            .h(px(BOX_H))
            .rounded(px(4.0))
            .bg(move || hex(now().hl).opacity(if win_hot.get() { 1.0 } else { 0.0 }))
            .on_mouse_enter(move |_: &MouseEvent| win_hot.set(true))
            .on_mouse_leave(move |_: &MouseEvent| win_hot.set(false))
            .on_press(move |_: &PressEvent| give_back())
            .child(canvas(move || chevron(Painter::new(), 13.0, BOX_H / 2.0, 3.5, false, ink_(), 1.25)).absolute().inset(px(0.0)).pointer_events(PointerEvents::None))
            .child(view().absolute().left(px(26.0)).top(px(ty_y)).h(px(LH)).child(label(t("save.windows")).text_color(ink_))),
    );
    // the window closing (×, Alt+F4, its last tab) is Cancel
    me.on_close_press(|_| closing());
    nsh_core::element::desktop::on_last_window_closed(closing);
    v.into_element()
}

/// The type dropdown: another type puts its extension on the name.
fn type_menu(win: WinId, at: ElementRef, w: f32, types: Vec<String>, ty: Signal<usize>, text: Signal<String>) {
    use super::menu::{show, At, Item, Opts};
    let cur = ty.get_untracked();
    let types = Rc::new(types);
    let items = types
        .iter()
        .enumerate()
        .map(|(k, s)| {
            let types = types.clone();
            Item::new(s.clone(), move || {
                let name = text.get_untracked();
                if !name.trim().is_empty() {
                    text.set(with_ext(&name, &exts(&types[ty.get_untracked()]), &exts(&types[k])));
                }
                ty.set(k);
            })
            .checked(k == cur)
        })
        .collect();
    show(win, At::Under(at, 4.0), items, Opts { min_w: w, checks: true, ..Default::default() });
}

/// The window up: its HWND kept, the dialog's coming forward (Firefox clicked) brings this one forward instead, and
/// the dialog going away by itself (the app closed it) takes this window with it.
fn started(me: WindowRef) {
    let d = dlg() as isize;
    spawn(async move {
        // this window's HWND, once it has one
        for _ in 0..300 {
            next_frame().await;
            if untracked(|| me.state()).is_none() {
                continue;
            }
            let got = run_on_main_thread(move || nsh_platform_windows::presenting_window().map_or(0, |h| h.0 as isize)).await.unwrap_or(0);
            if got != 0 {
                MAIN.store(got, Ordering::Relaxed);
                break;
            }
        }
        let _ = run_on_main_thread(move || {
            use windows_sys::Win32::UI::Accessibility::SetWinEventHook;
            use windows_sys::Win32::UI::WindowsAndMessaging::{EVENT_SYSTEM_FOREGROUND, WINEVENT_OUTOFCONTEXT};
            let main = MAIN.load(Ordering::Relaxed);
            // SAFETY: plain calls; the hook's callback runs on this (the main) thread's message loop.
            unsafe {
                if main != 0 {
                    ns::front(main as HWND); // on screen: in front (Windows refuses that to a window still cloaked)
                }
                SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, std::ptr::null_mut(), Some(foreground), ns::pid_of(d as HWND), 0, WINEVENT_OUTOFCONTEXT);
            }
        })
        .await;
        // the dialog went away by itself (the app closed it): so does this window
        loop {
            timer(Duration::from_millis(500)).await;
            // SAFETY: a plain check of another process's window handle.
            if !DONE.load(Ordering::Relaxed) && unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(d as HWND) } == 0 {
                DONE.store(true, Ordering::Relaxed);
                close_window();
                break;
            }
        }
    });
}

unsafe extern "system" fn foreground(_: windows_sys::Win32::UI::Accessibility::HWINEVENTHOOK, _: u32, h: HWND, _: i32, _: i32, _: u32, _: u32) {
    let main = MAIN.load(Ordering::Relaxed);
    if h == dlg() && !DONE.load(Ordering::Relaxed) && main != 0 {
        ns::front(main as HWND);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_give_their_extensions() {
        assert_eq!(exts("Web Page, complete (*.htm;*.html)"), ["htm", "html"]);
        assert!(exts("All Files (*.*)").is_empty());
    }

    #[test]
    fn another_type_swaps_the_extension() {
        let (page, text) = (exts("Web (*.htm;*.html)"), exts("Text (*.txt)"));
        assert_eq!(with_ext("a.html", &page, &text), "a.txt");
        assert_eq!(with_ext("v1.2", &page, &text), "v1.2.txt");
        assert_eq!(with_ext("a.html", &page, &[]), "a.html");
    }

    #[test]
    fn several_names_go_in_quotes() {
        let two = ["a b.txt".to_string(), "c.txt".to_string()];
        assert_eq!(quoted(&two), "\"a b.txt\" \"c.txt\"");
        assert_eq!(unquote(&quoted(&two)), two);
        assert!(reserved("nul.txt") && !reserved("nullable"));
    }

    #[test]
    fn device_names_are_refused() {
        for n in ["CON", "nul.txt", "com1.html", "LPT9"] {
            assert!(reserved(n), "{n}");
        }
        for n in ["console", "com0", "comx", "a.con", "nullable"] {
            assert!(!reserved(n), "{n}");
        }
    }
}
