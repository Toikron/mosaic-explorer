//! Files dragged onto a window (from Explorer, another app, or a pane here) (`native_drop.rs`): onto a tab (its
//! folder), the + (folders open in new tabs), a pane (its folder), or a folder in a pane. No zone is drawn: the
//! dragged image says where it goes ("Move to Documents").
//! Copied or moved by the shell (`fileops::transfer`, its progress and questions), never through the clipboard.
//! A tab held over for a moment opens, a folder held over opens in its pane. Onto a program or script (.exe, .bat…)
//! runs it with the files as its arguments, as Explorer does; onto the sidebar's Bookmarks, they are bookmarked.
//!
//! The window's OLE drop target (`IDropTarget`, in place of NSH's own) runs on the UI thread: it hands each point
//! (in window points) to the app's thread, which knows the layout and the rows, and waits a moment for the answer
//! (the effect, and the words under the dragged image).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use nsh_core::prelude::*;
use windows::Win32::System::Com::IDataObject;
use windows::Win32::UI::Shell::IDropTargetHelper;
use windows_sys::Win32::System::Ole::{RegisterDragDrop, RevokeDragDrop, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE};

use super::actions::{self, Undo};
use super::search;
use super::state::{self, PaneId, WinId};
use super::tabs::{self, Hit};
use crate::i18n::t;

#[derive(Clone, PartialEq, Debug)]
enum Spot {
    Tab(usize),
    NewTab,
    Pane(PaneId, String),
    Item(PaneId, String),
    Run(String), // a program or script in a pane: run with the files
    Mark,        // the sidebar's Bookmarks: bookmarked, never moved into one
    Crumb(usize, String), // a part of the address's path: into that folder
}

/// Under the dragged image: its icon (DROPIMAGE_MOVE…), a message with %1, and the name for %1.
type Say = (i32, String, String);

// ---- between the UI thread and the app's ----------------------------------------------------------------------

/// A point of the drag, in window `win`'s points, with the keys held (MK_*) and the effects the source allows.
struct Ask {
    win: WinId,
    x: f32,
    y: f32,
    keys: u32,
    allowed: u32,
    seq: u64,
}
enum Msg {
    Enter(WinId, Vec<String>),
    Over(Ask),
    Leave,
    Drop(Ask),
}

static INBOX: LazyLock<(Mutex<mpsc::Sender<Msg>>, Mutex<mpsc::Receiver<Msg>>)> = LazyLock::new(|| {
    let (tx, rx) = mpsc::channel();
    (Mutex::new(tx), Mutex::new(rx))
});
/// The app's answer to ask `seq`: the effect, the words.
static ANSWER: LazyLock<(Mutex<(u64, u32, Option<Say>)>, Condvar)> = LazyLock::new(|| (Mutex::new((0, DROPEFFECT_NONE, None)), Condvar::new()));
static SEQ: AtomicU64 = AtomicU64::new(0);
/// Each window's HWND (the owner of a transfer's progress and questions).
static HWNDS: LazyLock<Mutex<HashMap<WinId, isize>>> = LazyLock::new(Default::default);

fn post(m: Msg) {
    let _ = INBOX.0.lock().unwrap_or_else(|e| e.into_inner()).send(m);
}

/// Ask the app's thread what a drag at this point does, waiting a moment for the answer (its last one, if late:
/// the app may itself be waiting on this thread).
fn ask(win: WinId, x: f32, y: f32, keys: u32, allowed: u32, drop: bool) -> (u32, Option<Say>) {
    let seq = SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let a = Ask { win, x, y, keys, allowed, seq };
    post(if drop { Msg::Drop(a) } else { Msg::Over(a) });
    let (m, cv) = &*ANSWER;
    let g = m.lock().unwrap_or_else(|e| e.into_inner());
    let (g, _) = cv.wait_timeout_while(g, Duration::from_millis(60), |g| g.0 < seq).unwrap_or_else(|e| e.into_inner());
    (g.1, g.2.clone())
}

fn answer(seq: u64, eff: u32, say: Option<Say>) {
    let (m, cv) = &*ANSWER;
    *m.lock().unwrap_or_else(|e| e.into_inner()) = (seq, eff, say);
    cv.notify_all();
}

/// The app's side: answers the UI thread's asks (from the first pane on; runs for good).
pub(crate) fn start() {
    thread_local!(static ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if ON.replace(true) {
        return;
    }
    Owner::detached().run(|| {
        spawn(async move {
            loop {
                let got = blocking(|| {
                    let rx = INBOX.1.lock().unwrap_or_else(|e| e.into_inner());
                    let mut v: Vec<Msg> = rx.recv_timeout(Duration::from_millis(500)).into_iter().collect();
                    v.extend(rx.try_iter());
                    v
                })
                .await
                .unwrap_or_default();
                for m in got {
                    handle(m);
                }
            }
        });
    });
}

// ---- the app's side: where the drag points, what a drop there does (`spot_at`, `drag_over`, `dropped`) --------

/// The drag over a window now: what's dragged, where it points, since when.
struct Over {
    win: WinId,
    files: Vec<String>,
    spot: Option<Spot>,
    since: Instant,
    sprung: bool,
}
thread_local!(static OVER: RefCell<Option<Over>> = const { RefCell::new(None) });

fn handle(m: Msg) {
    match m {
        Msg::Enter(win, files) => {
            if let Some(o) = OVER.with(|o| o.borrow_mut().take()) {
                super::side::dropping(o.win, false);
                super::address::drop_hot(o.win, None);
            }
            OVER.with(|o| *o.borrow_mut() = Some(Over { win, files, spot: None, since: Instant::now(), sprung: false }));
        }
        Msg::Over(a) => {
            let (e, say) = drag_over(&a);
            answer(a.seq, e, say);
        }
        Msg::Leave => {
            if let Some(o) = OVER.with(|o| o.borrow_mut().take()) {
                super::side::dropping(o.win, false);
                super::address::drop_hot(o.win, None);
            }
        }
        Msg::Drop(a) => {
            let (e, say) = drag_over(&a);
            answer(a.seq, e, say);
            let Some(o) = OVER.with(|o| o.borrow_mut().take()) else { return };
            super::side::dropping(o.win, false);
            super::address::drop_hot(o.win, None);
            if let (Some(spot), true) = (o.spot, e != DROPEFFECT_NONE) {
                // done once the drag is over (the source waits for the drop's answer): the shell's progress, its
                // questions
                let (win, files) = (a.win, o.files);
                spawn(async move {
                    timer(Duration::from_millis(30)).await;
                    dropped(win, files, spot, e).await;
                });
            }
        }
    }
}

fn same(a: &str, b: &str) -> bool {
    a.trim_end_matches('\\').eq_ignore_ascii_case(b.trim_end_matches('\\'))
}
/// What a drop of `files` into `dest` does with keys `keys` held: Ctrl copies, Shift moves, Ctrl+Shift or Alt makes
/// shortcuts; else a move on the same drive, a copy across drives, as Explorer does. Nothing into itself.
fn effect(keys: u32, files: &[String], dest: &str, allowed: u32) -> u32 {
    let (ctrl, shift, alt) = (keys & 8 != 0, keys & 4 != 0, keys & 0x20 != 0);
    if files.iter().any(|f| same(f, dest) || parent_of(f).is_some_and(|p| same(&p, dest)) || dest.to_lowercase().starts_with(&format!("{}\\", f.trim_end_matches('\\').to_lowercase()))) {
        return DROPEFFECT_NONE;
    }
    let want = if ctrl && shift || alt {
        DROPEFFECT_LINK
    } else if ctrl {
        DROPEFFECT_COPY
    } else if shift {
        DROPEFFECT_MOVE
    } else if files.first().is_some_and(|f| volume_of(f) == volume_of(dest)) {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY
    };
    if allowed & want != 0 {
        want
    } else if allowed & DROPEFFECT_COPY != 0 {
        DROPEFFECT_COPY
    } else {
        DROPEFFECT_NONE
    }
}
/// The drive (`C:`) or share (`\\server\share`) `p` is on, lowercased.
fn volume_of(p: &str) -> String {
    let p = p.to_lowercase();
    match p.strip_prefix("\\\\") {
        Some(rest) => rest.splitn(3, '\\').take(2).collect::<Vec<_>>().join("\\"),
        None => p.chars().take(2).collect(),
    }
}

fn parent_of(p: &str) -> Option<String> {
    std::path::Path::new(p).parent().map(|d| d.to_string_lossy().into_owned())
}

fn is_dir_path(p: &str) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_dir())
}
/// A file Windows runs as a program (its extension in PATHEXT: .exe, .bat, .cmd…).
fn runnable(p: &str) -> bool {
    let Some(ext) = std::path::Path::new(p).extension() else { return false };
    let ext = format!(".{}", ext.to_string_lossy());
    std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into()).split(';').any(|e| e.eq_ignore_ascii_case(&ext))
}

/// The folder pane `id` lists, if it lists one (`pane_dir`).
fn pane_dir(id: PaneId) -> Option<String> {
    state::pane_untracked(id).and_then(|p| search::listed_dir(&p.args.q))
}

/// Where a drag at (x, y) in window `win` (window points) points (`spot_at`).
fn spot_at(win: WinId, x: f32, y: f32, files: &[String]) -> Option<Spot> {
    if let Some((k, d)) = super::address::drop_at(win, x, y) {
        return Some(Spot::Crumb(k, d));
    }
    let lay = tabs::lay_memo(win).get_untracked();
    if lay.side.w > 0.0 && lay.side.contains(x, y) && super::side::over_marks(win, x - lay.side.x, y - lay.side.y) {
        return Some(Spot::Mark);
    }
    match lay.hits.iter().find(|(r, _)| r.contains(x, y)).map(|h| h.1) {
        Some(Hit::Tab(k) | Hit::TabClose(k)) => return Some(Spot::Tab(k)),
        Some(Hit::NewTab) if files.iter().any(|f| is_dir_path(f)) => return Some(Spot::NewTab),
        _ => {}
    }
    let &(id, r) = lay.leaves.iter().find(|(_, r)| r.contains(x, y))?;
    // the list's corner: under the pane's caption (split) and its column header (the list view)
    let top = if lay.multi { r.y + super::metrics::LH + 14.0 } else { r.y };
    let grid = state::pane_untracked(id).is_some_and(|p| p.grid);
    let ly = y - top - if grid { 0.0 } else { super::metrics::HEAD_H };
    let item = (ly >= 0.0)
        .then(|| super::pane::item_at(id, x - r.x, ly))
        .flatten()
        .and_then(|i| search::row_at(id, i))
        .and_then(|row| (row.is_dir || runnable(&row.path)).then(|| (row.path.clone(), row.is_dir)));
    match item {
        Some((f, false)) => (!files.iter().any(|d| same(d, &f))).then_some(Spot::Run(f)),
        Some((d, _)) => Some(Spot::Item(id, d)),
        None => Some(Spot::Pane(id, pane_dir(id)?)),
    }
}

fn spot_dir(win: WinId, s: &Spot) -> Option<String> {
    match s {
        Spot::Tab(k) => state::store().with_untracked(|st| st.wins.iter().find(|w| w.id == win).map(|w| super::tabs_strip::focus_q(w, &st.panes, *k))).and_then(|q| search::listed_dir(&q)),
        Spot::Pane(_, d) | Spot::Item(_, d) | Spot::Crumb(_, d) => Some(d.clone()),
        _ => None,
    }
}

/// A drag moved to a point: a tab or folder held over opened. Returns the drop's effect and the words for under
/// the dragged image ("Move to Documents") (`drag_over`).
fn drag_over(a: &Ask) -> (u32, Option<Say>) {
    let Some(mut o) = OVER.with(|o| o.borrow_mut().take()) else { return (DROPEFFECT_NONE, None) };
    let win = a.win;
    if o.win != win {
        super::side::dropping(o.win, false);
        super::address::drop_hot(o.win, None);
        (o.win, o.spot) = (win, None);
    }
    let spot = spot_at(win, a.x, a.y, &o.files);
    if spot != o.spot {
        super::side::dropping(win, spot == Some(Spot::Mark));
        super::address::drop_hot(win, if let Some(Spot::Crumb(k, _)) = &spot { Some(*k) } else { None });
        (o.spot, o.since, o.sprung) = (spot.clone(), Instant::now(), false);
    }
    // held over: a tab opens, a folder opens in its pane
    let held = o.since.elapsed().as_secs_f64();
    let cur = state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).map_or(0, |w| w.cur));
    match &o.spot {
        Some(Spot::Tab(k)) if !o.sprung && held > 0.6 && *k != cur => {
            o.sprung = true;
            tabs::switch_tab(win, *k);
        }
        Some(Spot::Item(p, d)) if !o.sprung && held > 0.8 => {
            o.sprung = true;
            let q = search::browse_q(d);
            if state::pane_untracked(*p).is_some_and(|x| x.args.q != q) {
                search::go(*p, &q);
            }
        }
        _ => {}
    }
    let allowed = a.allowed;
    let eff = match &spot {
        None => DROPEFFECT_NONE,
        Some(Spot::NewTab | Spot::Mark) => {
            if allowed & DROPEFFECT_LINK != 0 {
                DROPEFFECT_LINK
            } else {
                DROPEFFECT_COPY & allowed
            }
        }
        Some(Spot::Run(_)) => DROPEFFECT_COPY & allowed,
        Some(s) => spot_dir(win, s).map_or(DROPEFFECT_NONE, |d| effect(a.keys, &o.files, &d, allowed)),
    };
    let say = match (&spot, eff) {
        (None, _) | (_, DROPEFFECT_NONE) => None,
        (Some(Spot::NewTab), _) => Some((6, t("drop.new_tab").to_string(), String::new())), // DROPIMAGE_LABEL: words only
        (Some(Spot::Mark), _) => Some((4, t("drop.bookmark").to_string(), String::new())),  // DROPIMAGE_LINK
        (Some(Spot::Run(f)), _) => Some((1, t("drop.open").replace("{name}", "%1"), std::path::Path::new(f).file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned()))),
        (Some(s), e) => {
            let name = spot_dir(win, s).map_or(String::new(), |d| tabs::place_name(&search::browse_q(&d)));
            let (img, key) = match e {
                DROPEFFECT_MOVE => (2, "drop.move"), // DROPIMAGE_MOVE: the shell's arrow
                DROPEFFECT_LINK => (4, "drop.link"),
                _ => (1, "drop.copy"),
            };
            Some((img, t(key).replace("{name}", "%1"), name))
        }
    };
    OVER.with(|x| *x.borrow_mut() = Some(o));
    (eff, say)
}

/// What was dropped, done (`dropped`).
async fn dropped(win: WinId, files: Vec<String>, spot: Spot, effect: u32) {
    use crate::infrastructure::fileops;
    let dirs: Vec<String> = files.iter().filter(|f| is_dir_path(f)).cloned().collect();
    // dropped on from another window: this one in front, so the next key (Ctrl+Z) is Mosaic's, not the source's
    let hwnd = HWNDS.lock().unwrap_or_else(|e| e.into_inner()).get(&win).copied();
    if !matches!(spot, Spot::Run(_)) {
        if let Some(h) = hwnd {
            // SAFETY: a window of this process, on its UI thread
            let _ = run_on_main_thread(move || unsafe { crate::support::save::front(h as windows_sys::Win32::Foundation::HWND) }).await;
        }
    }
    match spot {
        Spot::Mark => super::side::bookmark(&files),
        Spot::Run(f) => crate::shell::run(&f, &files),
        Spot::NewTab => {
            for f in &dirs {
                tabs::new_tab(win, &search::browse_q(f), false);
            }
        }
        spot => {
            let Some(dest) = spot_dir(win, &spot) else { return };
            let main = HWNDS.lock().unwrap_or_else(|e| e.into_inner()).get(&win).copied().unwrap_or(0);
            let plural = |n: usize| crate::i18n::t_plural("item", n as i64);
            let msg = if effect == DROPEFFECT_LINK {
                let made: Vec<String> = run_on_main_thread(move || {
                    files
                        .iter()
                        .filter_map(|f| {
                            let name = std::path::Path::new(f).file_stem()?.to_string_lossy().into_owned();
                            // a free name, as Explorer picks one: saving over a shortcut already there would lose it
                            // (and undo would then delete it)
                            let base = format!("{}\\{name} - Shortcut", dest.trim_end_matches('\\'));
                            let lnk = (1..).map(|i| if i == 1 { format!("{base}.lnk") } else { format!("{base} ({i}).lnk") }).find(|l| !std::path::Path::new(l).exists())?;
                            crate::shell::make_link(f, &lnk).then_some(lnk)
                        })
                        .collect()
                })
                .await
                .unwrap_or_default();
                let n = made.len();
                if n > 0 {
                    actions::did(Undo::Made(made));
                }
                t("status.copied").replace("{n}", &plural(n))
            } else {
                let copy = effect == DROPEFFECT_COPY;
                let to = |p: &String| std::path::Path::new(&dest).join(std::path::Path::new(p).file_name().unwrap_or_default()).to_string_lossy().into_owned();
                let pairs: Vec<(String, String)> = files.iter().filter(|p| !std::path::Path::new(&to(p)).exists()).map(|p| (to(p), p.clone())).collect();
                if !copy {
                    super::preview::release(&files);
                }
                let n = files.len();
                let res = run_on_main_thread(move || fileops::transfer(&files, &dest, copy, main)).await.unwrap_or_else(|_| Err("cancelled".into()));
                match res {
                    Ok(()) => {
                        if !pairs.is_empty() {
                            actions::did(if copy { Undo::Made(pairs.into_iter().map(|p| p.0).collect()) } else { Undo::Moved(pairs) });
                        }
                        t(if copy { "status.copied" } else { "status.cut" }).replace("{n}", &plural(n))
                    }
                    Err(e) if e == "cancelled" => return,
                    Err(e) => t("status.failed").replace("{e}", &e),
                }
            };
            search::relist_soon();
            actions::flash(win, msg);
            if state::store().with_untracked(|s| s.prefs.tp.sounds) {
                beep();
            }
        }
    }
}

#[link(name = "user32")]
extern "system" {
    fn MessageBeep(utype: u32) -> i32;
}
/// The system's default sound.
fn beep() {
    unsafe { MessageBeep(0) };
}

// ---- the UI thread's side: the OLE drop target (`register`, `enter`, `over`, `leave`, `drop_in`) ---------------

#[repr(C)]
#[derive(Clone, Copy)]
struct Pointl {
    x: i32,
    y: i32,
}
#[repr(C)]
struct Vtbl {
    qi: unsafe extern "system" fn(*mut Target, *const windows_sys::core::GUID, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut Target) -> u32,
    release: unsafe extern "system" fn(*mut Target) -> u32,
    enter: unsafe extern "system" fn(*mut Target, *mut c_void, u32, Pointl, *mut u32) -> i32,
    over: unsafe extern "system" fn(*mut Target, u32, Pointl, *mut u32) -> i32,
    leave: unsafe extern "system" fn(*mut Target) -> i32,
    drop: unsafe extern "system" fn(*mut Target, *mut c_void, u32, Pointl, *mut u32) -> i32,
}
#[repr(C)]
struct Target {
    vtbl: *const Vtbl,
    refs: AtomicU32,
    win: WinId,
    hwnd: isize,
}
static VTBL: Vtbl = Vtbl { qi, add_ref, release, enter, over, leave, drop: drop_in };

unsafe extern "system" fn qi(this: *mut Target, iid: *const windows_sys::core::GUID, out: *mut *mut c_void) -> i32 {
    let g = &*iid;
    let unknown = g.data1 == 0 && g.data2 == 0 && g.data3 == 0 && g.data4 == [0xC0, 0, 0, 0, 0, 0, 0, 0x46];
    let target = g.data1 == 0x122 && g.data2 == 0 && g.data3 == 0 && g.data4 == [0xC0, 0, 0, 0, 0, 0, 0, 0x46];
    if unknown || target {
        add_ref(this);
        *out = this as *mut c_void;
        0
    } else {
        *out = null_mut();
        0x80004002u32 as i32 // E_NOINTERFACE
    }
}
unsafe extern "system" fn add_ref(this: *mut Target) -> u32 {
    (*this).refs.fetch_add(1, Ordering::Relaxed) + 1
}
unsafe extern "system" fn release(this: *mut Target) -> u32 {
    let n = (*this).refs.fetch_sub(1, Ordering::Relaxed) - 1;
    if n == 0 {
        drop(Box::from_raw(this));
    }
    n
}

/// Drops onto window `win` (its HWND `h`) taken here, in place of NSH's own target. On the UI thread (OLE is
/// initialized there).
pub(crate) fn register(win: WinId, h: isize) {
    HWNDS.lock().unwrap_or_else(|e| e.into_inner()).insert(win, h);
    let t = Box::into_raw(Box::new(Target { vtbl: &VTBL, refs: AtomicU32::new(1), win, hwnd: h }));
    unsafe {
        RevokeDragDrop(h as _); // NSH's, if it took drops for a view
        if RegisterDragDrop(h as _, t as *mut c_void) < 0 {
            drop(Box::from_raw(t));
        } else {
            release(t); // the window holds it now
        }
    }
}
/// Window `win` (its HWND `h`) closing: no more drops. On the UI thread.
pub(crate) fn revoke(win: WinId, h: isize) {
    HWNDS.lock().unwrap_or_else(|e| e.into_inner()).remove(&win);
    unsafe { RevokeDragDrop(h as _) };
}

/// The drag over a window now, on the UI thread: the drag's data and the shell's helper drawing its image over
/// the window, the words last put under the dragged image.
struct Shown {
    data: Option<IDataObject>,
    helper: Option<IDropTargetHelper>,
    said: Option<Say>,
}
thread_local!(static SHOWN: RefCell<Option<Shown>> = const { RefCell::new(None) });

/// The files a drag carries (CF_HDROP).
fn files(data: *mut c_void) -> Vec<String> {
    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
    let Some(d) = (unsafe { windows::core::Interface::from_raw_borrowed(&data) }) else { return Vec::new() };
    let d: &IDataObject = d;
    let f = FORMATETC { cfFormat: 15, ptd: null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
    let Ok(mut m) = (unsafe { d.GetData(&f) }) else { return Vec::new() };
    let h = HDROP(unsafe { m.u.hGlobal.0 });
    let n = unsafe { DragQueryFileW(h, u32::MAX, None) };
    let v = (0..n)
        .map(|i| {
            let len = unsafe { DragQueryFileW(h, i, None) } as usize;
            let mut b = vec![0u16; len + 1];
            unsafe { DragQueryFileW(h, i, Some(&mut b)) };
            String::from_utf16_lossy(&b[..len])
        })
        .collect();
    unsafe { windows::Win32::System::Ole::ReleaseStgMedium(&mut m) };
    v
}

fn wpt(pt: Pointl) -> windows::Win32::Foundation::POINT {
    windows::Win32::Foundation::POINT { x: pt.x, y: pt.y }
}

/// Screen point `pt` in window points of the window `h`.
fn to_window(h: isize, pt: Pointl) -> (f32, f32) {
    use windows_sys::Win32::Foundation::POINT;
    let mut p = POINT { x: pt.x, y: pt.y };
    let dpi = unsafe {
        windows_sys::Win32::Graphics::Gdi::ScreenToClient(h as _, &mut p);
        windows_sys::Win32::UI::HiDpi::GetDpiForWindow(h as _)
    };
    let s = if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 };
    (p.x as f32 / s, p.y as f32 / s)
}

/// Put `say` under the dragged image (`None`: the source's own words again). Explorer's drags, and ours, show it.
unsafe fn describe(data: &IDataObject, say: &Option<Say>) {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL};
    use windows::Win32::UI::Shell::{DROPDESCRIPTION, DROPIMAGETYPE};
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW;
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    let mut d: DROPDESCRIPTION = std::mem::zeroed();
    d.r#type = DROPIMAGETYPE(-1); // DROPIMAGE_INVALID
    if let Some((img, msg, ins)) = say {
        let z = |s: &str| {
            let mut a = [0u16; 260];
            a.iter_mut().take(259).zip(s.encode_utf16()).for_each(|(a, b)| *a = b);
            a
        };
        (d.r#type, d.szMessage, d.szInsert) = (DROPIMAGETYPE(*img), z(msg), z(ins)); // packed: whole fields only
    }
    let h = GlobalAlloc(GMEM_MOVEABLE, size_of::<DROPDESCRIPTION>());
    if h.is_null() {
        return;
    }
    std::ptr::write(GlobalLock(h) as *mut DROPDESCRIPTION, d);
    GlobalUnlock(h);
    let name: Vec<u16> = "DropDescription".encode_utf16().chain([0]).collect();
    let f = FORMATETC { cfFormat: RegisterClipboardFormatW(name.as_ptr()) as u16, ptd: null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
    let m = STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: HGLOBAL(h) }, pUnkForRelease: std::mem::ManuallyDrop::new(None) };
    if data.SetData(&f, &m, true).is_err() {
        GlobalFree(h);
    }
}
/// The drag left or dropped: its image off this window, its words cleared.
unsafe fn done(o: Option<Shown>) {
    let Some(o) = o else { return };
    if let (Some(d), Some(_)) = (&o.data, &o.said) {
        describe(d, &None);
    }
    if let Some(h) = &o.helper {
        let _ = h.DragLeave();
    }
}

unsafe extern "system" fn enter(this: *mut Target, data: *mut c_void, keys: u32, pt: Pointl, eff: *mut u32) -> i32 {
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    let fs = files(data);
    if fs.is_empty() {
        *eff = DROPEFFECT_NONE;
        return 0;
    }
    let data: Option<IDataObject> = windows::core::Interface::from_raw_borrowed(&data).cloned();
    let helper: Option<IDropTargetHelper> = CoCreateInstance(&windows::Win32::UI::Shell::CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok();
    if let (Some(h), Some(d)) = (&helper, &data) {
        let _ = h.DragEnter(windows::Win32::Foundation::HWND((*this).hwnd as _), d, &wpt(pt), windows::Win32::System::Ole::DROPEFFECT(*eff));
    }
    post(Msg::Enter((*this).win, fs));
    SHOWN.with(|o| *o.borrow_mut() = Some(Shown { data, helper, said: None }));
    over(this, keys, pt, eff)
}
unsafe extern "system" fn over(this: *mut Target, keys: u32, pt: Pointl, eff: *mut u32) -> i32 {
    if SHOWN.with(|o| o.borrow().is_none()) {
        *eff = DROPEFFECT_NONE;
        return 0;
    }
    let (x, y) = to_window((*this).hwnd, pt);
    let (e, say) = ask((*this).win, x, y, keys, *eff, false);
    *eff = e;
    // outside the borrow: the source may be another process
    let Some((data, helper, changed)) = SHOWN.with(|o| {
        let mut o = o.borrow_mut();
        let o = o.as_mut()?;
        let changed = o.said != say;
        o.said.clone_from(&say);
        Some((o.data.clone(), o.helper.clone(), changed))
    }) else {
        return 0;
    };
    if let (Some(d), true) = (&data, changed) {
        describe(d, &say);
    }
    if let Some(h) = helper {
        let _ = h.DragOver(&wpt(pt), windows::Win32::System::Ole::DROPEFFECT(e));
    }
    0
}
unsafe extern "system" fn leave(_: *mut Target) -> i32 {
    let o = SHOWN.with(|o| o.borrow_mut().take());
    if o.is_some() {
        post(Msg::Leave);
    }
    done(o);
    0
}
unsafe extern "system" fn drop_in(this: *mut Target, _: *mut c_void, keys: u32, pt: Pointl, eff: *mut u32) -> i32 {
    let o = SHOWN.with(|o| o.borrow_mut().take());
    if o.is_none() {
        *eff = DROPEFFECT_NONE;
        return 0;
    }
    let (x, y) = to_window((*this).hwnd, pt);
    let (e, _) = ask((*this).win, x, y, keys, *eff, true);
    done(o);
    // the files are moved here, not by the source: it must not delete them too
    *eff = if e == DROPEFFECT_COPY { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
    0
}
