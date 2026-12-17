//! One pane: its column header and its list or grid (`native.rs`: `place_pane`, `paint_head`, `paint_list`,
//! `item_texts`, `prepare`, `step_view`, `wheel`, `glide_to`, `show_row`, `sb_thumb`, `on_sb`, `item_at`,
//! `set_sel`, `click`, `band_update`, `band_edge`, `move_to`, `select_all`, `ldown`,
//! `mmove`, `lup`, `drag_col`, the list's window procedure). The list is NSH's own virtualized list (a native
//! scroll view: its wheel and smooth glide, its recycled rows, NSH's scroll bar for the thumb); the pane keeps
//! where it is scrolled to (`List::y`) in step with it, for what scrolls it from code.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use nsh_core::prelude::*;

use super::actions::{self, Act};
use super::grid::{Geom, G};
use super::icons;
use super::metrics::{label, FONT, HEAD_H, LH, REG, ROW_H, SB};
use super::search::{self, row_at, Row};
use super::state::{self, list_untracked, update_list, PaneId, Rect, WinId};
use super::theme::{c, hex, now};

use crate::support::{COLS_DEFAULT, NCOL};
/// Seconds items take to slide to their new place after a live refresh.
const SLIDE: f64 = 0.25;
/// Seconds a file that just appeared stays outlined.
const GLOW: f64 = 1.8;
/// Search-term highlights: bold, in this blue (the old list's emphasis brush).
const HL: u32 = 0x7aa2ff;

// ---- reading the pane's state -------------------------------------------------------------------------------
//
// The shared signals (`store`, `results`, `lists`, `Looks`) hold every pane's state: a binding reading them
// directly would run again on any change of any pane (every scroll frame of every list). Each pane on screen
// keeps memos of its own part instead (`Memos`, made with its view), which notify only when that part changes;
// the bindings read those.

#[derive(Clone, Copy)]
struct Memos {
    list: Memo<state::List>,
    res: Memo<(usize, u64)>,
    pane: Memo<Option<(bool, i32, String, String)>>,
    look: Memo<Look>,
}
thread_local! {
    static MEMOS: RefCell<HashMap<PaneId, (u64, Memos)>> = RefCell::new(HashMap::new());
    static MEMO_GEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The settings the rows show: made once, with the first pane.
    static PREFS: std::cell::OnceCell<Memo<RowPrefs>> = const { std::cell::OnceCell::new() };
}
/// The settings the rows show: the columns' widths and which are hidden, folder names coloured, extensions shown,
/// item check boxes.
#[derive(Clone, Copy, PartialEq)]
struct RowPrefs {
    colw: (f64, [i32; NCOL - 2]),
    col_off: u8,
    folder_color: bool,
    show_ext: bool,
    checks: bool,
}
fn row_prefs_of(p: &state::Prefs) -> RowPrefs {
    RowPrefs { colw: p.colw, col_off: p.col_off, folder_color: p.folder_color, show_ext: p.show_ext, checks: p.checks }
}
fn memos(id: PaneId) -> Option<Memos> {
    MEMOS.with(|m| m.borrow().get(&id).map(|x| x.1))
}
/// Pane `id`'s memos, made under the current owner (its view) and forgotten with it.
fn make_memos(id: PaneId) {
    PREFS.with(|p| {
        p.get_or_init(|| {
            // owned by the root, never disposed: made outside any view's owner
            Owner::detached().run(|| computed(|| state::store().with(|s| row_prefs_of(&s.prefs))))
        });
    });
    let m = Memos {
        list: computed(move || state::lists().with(|l| l.0.get(&id).cloned().unwrap_or_default())),
        res: computed(move || state::results().with(|r| r.0.get(&id).map_or((0, 0), |r| (r.matches, r.gen)))),
        pane: computed(move || state::store().with(|s| s.panes.get(&id).map(|p| (p.grid, p.size, p.args.sort.clone(), p.args.dir.clone())))),
        look: computed(move || global::<Looks>().with(|l| l.0.get(&id).cloned().unwrap_or_default())),
    };
    let g = MEMO_GEN.get() + 1;
    MEMO_GEN.set(g);
    MEMOS.with(|x| x.borrow_mut().insert(id, (g, m)));
    cleanup(move || {
        MEMOS.with(|x| {
            let mut x = x.borrow_mut();
            if x.get(&id).is_some_and(|e| e.0 == g) {
                x.remove(&id);
            }
        })
    });
}
fn prefs_memo() -> Option<Memo<RowPrefs>> {
    PREFS.with(|p| p.get().copied())
}
/// The settings the rows show, tracked.
fn row_prefs() -> RowPrefs {
    match prefs_memo() {
        Some(m) => m.get(),
        None => state::store().with(|s| row_prefs_of(&s.prefs)),
    }
}
fn folder_color() -> bool {
    row_prefs().folder_color
}

fn matches(id: PaneId) -> usize {
    match memos(id) {
        Some(m) => m.res.with(|r| r.0),
        None => state::results().with(|r| r.0.get(&id).map_or(0, |r| r.matches)),
    }
}
fn gen(id: PaneId) -> u64 {
    match memos(id) {
        Some(m) => m.res.with(|r| r.1),
        None => state::results().with(|r| r.0.get(&id).map_or(0, |r| r.gen)),
    }
}
/// A field of pane `id`'s list, tracked.
fn lw<R>(id: PaneId, f: impl FnOnce(&state::List) -> R) -> R {
    if let Some(m) = memos(id) {
        return m.list.with(f);
    }
    state::lists().with(|l| match l.0.get(&id) {
        Some(x) => f(x),
        None => f(&state::List::default()),
    })
}
/// Pane `id`'s view and sort: (grid, tile size, sort key, direction), tracked.
fn pv<R>(id: PaneId, f: impl FnOnce(Option<&(bool, i32, String, String)>) -> R) -> R {
    if let Some(m) = memos(id) {
        return m.pane.with(|p| f(p.as_ref()));
    }
    let p = state::store().with(|s| s.panes.get(&id).map(|p| (p.grid, p.size, p.args.sort.clone(), p.args.dir.clone())));
    f(p.as_ref())
}
fn smooth() -> bool {
    state::store().with_untracked(|s| s.prefs.smooth)
}
fn rtl() -> bool {
    crate::i18n::rtl()
}
fn win_of(id: PaneId) -> Option<WinId> {
    state::pane_untracked(id).map(|p| p.win)
}

/// Pane `id`'s list geometry (tracked).
pub(crate) fn geom(id: PaneId) -> Geom {
    let (grid, size) = pv(id, |p| p.map_or((false, 96), |p| (p.0, p.1)));
    let (w, h) = lw(id, |l| (l.w, l.h));
    Geom { grid, size, w, h, matches: matches(id) }
}
/// The same, untracked.
pub(crate) fn geom_untracked(id: PaneId) -> Geom {
    untracked(|| geom(id))
}

/// The columns ([`crate::support::col_defs`]) across `width`; a hidden one has no width (`native.rs` `cols`).
pub(crate) fn cols(width: f32) -> [(i32, i32); NCOL] {
    let p = row_prefs();
    crate::support::fit_cols(width as i32, 16, 10, p.colw.0, p.colw.1, p.col_off, 180, 60, rtl())
}

// ---- selection: sorted, disjoint, non-adjacent inclusive ranges (`Sel`) ---------------------------------------

pub(crate) fn sel_has(s: &[(usize, usize)], i: usize) -> bool {
    let k = s.partition_point(|r| r.1 < i);
    k < s.len() && s[k].0 <= i
}
pub(crate) fn sel_count(s: &[(usize, usize)]) -> usize {
    s.iter().map(|r| r.1 - r.0 + 1).sum()
}
fn sel_add(s: &mut Vec<(usize, usize)>, mut a: usize, mut b: usize) {
    let lo = s.partition_point(|r| r.1 + 1 < a);
    let hi = s.partition_point(|r| r.0 <= b + 1);
    if lo < hi {
        a = a.min(s[lo].0);
        b = b.max(s[hi - 1].1);
    }
    s.splice(lo..hi, [(a, b)]);
}
fn sel_remove(s: &mut Vec<(usize, usize)>, a: usize, b: usize) {
    let lo = s.partition_point(|r| r.1 < a);
    let hi = s.partition_point(|r| r.0 <= b);
    if lo >= hi {
        return;
    }
    let (first, last) = (s[lo].0, s[hi - 1].1);
    let mut keep = Vec::new();
    if first < a {
        keep.push((first, a - 1));
    }
    if last > b {
        keep.push((b + 1, last));
    }
    s.splice(lo..hi, keep);
}
fn sel_toggle(s: &mut Vec<(usize, usize)>, i: usize) {
    if sel_has(s, i) {
        sel_remove(s, i, i)
    } else {
        sel_add(s, i, i)
    }
}
/// `s` with `(a, b)` added (for other modules building a selection).
pub(crate) fn sel_with(mut s: Vec<(usize, usize)>, a: usize, b: usize) -> Vec<(usize, usize)> {
    sel_add(&mut s, a, b);
    s
}

/// The selection set to `s`, the focus to `focus`, and the anchor to `anchor` when given (`set_sel`).
pub(crate) fn set_sel(id: PaneId, s: Vec<(usize, usize)>, focus: Option<usize>, anchor: Option<Option<usize>>) {
    update_list(id, |l| {
        l.sel = s;
        l.focus = focus;
        if let Some(a) = anchor {
            l.anchor = a;
        }
    });
    super::tabs_follow::selected(id); // linked panes (`linked`)
}

/// A click (or Ctrl/Shift-click) on item `i` (`click`).
pub(crate) fn click(id: PaneId, i: usize, ctrl: bool, shift: bool) {
    let l = list_untracked(id);
    if let (true, Some(a)) = (shift, l.anchor) {
        let mut s = if ctrl { l.sel.clone() } else { Vec::new() };
        sel_add(&mut s, a.min(i), a.max(i));
        set_sel(id, s, Some(i), None);
    } else if ctrl {
        let mut s = l.sel.clone();
        sel_toggle(&mut s, i);
        set_sel(id, s, Some(i), Some(Some(i)));
    } else {
        set_sel(id, vec![(i, i)], Some(i), Some(Some(i)));
    }
}

/// Click on item `i`: a plain, Ctrl or Shift click (`click`).
pub(crate) fn select(id: PaneId, i: usize, ctrl: bool, shift: bool) {
    click(id, i, ctrl, shift);
}

/// Ctrl+A (`select_all`).
pub(crate) fn select_all(id: PaneId) {
    let n = geom_untracked(id).matches;
    if n > 0 {
        let f = list_untracked(id).focus;
        set_sel(id, vec![(0, n - 1)], f, Some(Some(0)));
    }
}

/// Edit > Select none (the focus kept), or Invert selection: every item not selected, and none of those that were
/// (`invert_sel`).
pub(crate) fn select_some(id: PaneId, invert: bool) {
    let l = list_untracked(id);
    if !invert {
        return set_sel(id, Vec::new(), l.focus, Some(None));
    }
    let n = geom_untracked(id).matches;
    let mut s = Vec::new();
    let mut at = 0;
    for &(a, b) in &l.sel {
        if a > at {
            s.push((at, a - 1));
        }
        at = b + 1;
    }
    if at < n {
        s.push((at, n - 1));
    }
    set_sel(id, s, l.focus, None);
}

/// A letter typed in the list (unless typing searches): the next item whose name starts with what was typed
/// within a second of each other selected, as in Explorer; the same letter again goes on to the next one with it
/// (`jump`).
fn jump(id: PaneId, c: char) {
    thread_local!(static TYPED: RefCell<Option<(String, Instant)>> = const { RefCell::new(None) });
    let now_t = Instant::now();
    let mut typed = TYPED.with(|t| t.borrow_mut().take()).filter(|t| now_t - t.1 < Duration::from_secs(1)).map_or(String::new(), |t| t.0);
    typed.extend(c.to_lowercase());
    TYPED.with(|t| *t.borrow_mut() = Some((typed.clone(), now_t)));
    let first = typed.chars().next().unwrap_or(c);
    let (want, skip) = match typed.chars().all(|x| x == first) {
        true => (first.to_string(), 1), // "aaa": the next one starting with a
        false => (typed, 0),
    };
    let n = geom_untracked(id).matches;
    let from = list_untracked(id).focus.map_or(0, |f| f + skip);
    // ponytail: looks through 50,000 items at most (a search of everything has millions)
    for k in 0..n.min(50_000) {
        let i = (from + k) % n;
        if row_at(id, i).is_some_and(|r| !r.head && r.name.to_lowercase().starts_with(&want)) {
            return move_to(id, i as isize, false);
        }
    }
}

/// The keyboard's move to item `n` (Shift: extending from the anchor) (`move_to`).
fn move_to(id: PaneId, n: isize, extend: bool) {
    let m = geom_untracked(id).matches;
    if m == 0 {
        return;
    }
    let n = n.clamp(0, m as isize - 1) as usize;
    match (extend, list_untracked(id).anchor) {
        (true, Some(a)) => set_sel(id, vec![(a.min(n), a.max(n))], Some(n), None),
        _ => set_sel(id, vec![(n, n)], Some(n), Some(Some(n))),
    }
    show_row(id, n);
}

// ---- per pane, outside the reactive graph -------------------------------------------------------------------

/// A press in the list being held (`Press`), the scrollbar's thumb dragged, or a column edge.
#[derive(Clone)]
enum Press {
    /// On item `i`: `defer`, part of a multi-selection kept for dragging; `again`, on the name of the only
    /// selected item (a slow second click renames).
    Item { i: usize, defer: bool, x: f32, y: f32, again: bool },
    /// On empty space: a selection band from (x, y) (y in content coordinates) to (cx, cy) (list coordinates).
    Band { x: f32, y: f64, cx: f32, cy: f32, xor: bool, base: Vec<(usize, usize)>, shown: bool },
    /// The edge after column `k`, grabbed at `x0` (window points) with the columns as they were.
    Col { k: usize, x0: f32, w0: [i32; NCOL] },
    /// The scroll bar's thumb, grabbed this far below its top.
    Sb(f32),
}

/// Middle-click autoscroll: where it started, where the pointer is, since when, whether it moved.
#[derive(Clone)]
struct Auto {
    y: f32,
    cy: f32,
    t0: Instant,
    moved: bool,
}

#[derive(Default)]
struct Extra {
    press: Option<Press>,
    auto: Option<Auto>,
    /// The middle button is held, its press already handled (NSH reports no middle press: it is seen on the first
    /// move with it down, or on its release).
    mid: bool,
    /// Smooth scrolling off: wheel deltas (in 120ths of a notch) not yet a whole notch; Ctrl+wheel the same.
    step_acc: f64,
    zoom_acc: f64,
    /// The list's top-left in the window (points), from the mouse's events.
    origin: (f32, f32),
    /// The frame loop runs.
    looping: bool,
    /// Where the list shows itself scrolled to (its last report, or the last scroll sent it).
    shown_y: f64,
    /// A scroll sent to the list and when: its reports from before it applies are stale.
    sent: Option<(f64, Instant)>,
    /// The geometry the scroll position was last laid out for (`place_pane`: a new row length keeps the first
    /// item in view).
    laid: Option<(usize, f32)>,
    /// Thumbnails / kinds asked 80 ms after the list last changed (`T_THUMB`): the newest request.
    want_seq: u64,
    /// A slow second click's rename, waiting out the double-click time (`T_RENAME`).
    rename_seq: u64,
}

thread_local!(static EXTRA: RefCell<HashMap<PaneId, Extra>> = RefCell::new(HashMap::new()));

fn ex<R>(id: PaneId, f: impl FnOnce(&mut Extra) -> R) -> R {
    EXTRA.with(|e| f(e.borrow_mut().entry(id).or_default()))
}

/// Pane `id` is gone: what the list kept of it.
pub(crate) fn forget(id: PaneId) {
    EXTRA.with(|e| e.borrow_mut().remove(&id));
    LIST_REFS.with(|r| r.borrow_mut().remove(&id));
    SCROLL_REFS.with(|r| r.borrow_mut().remove(&id));
    BASES.with(|b| b.borrow_mut().remove(&id));
    global::<Looks>().update(|l| {
        l.0.remove(&id);
    });
    super::thumbs::live(id, false);
}

/// What the list draws over its items: the selection band, the autoscroll anchor, the column edge pointed at or
/// dragged, and a live refresh's slides and outlines.
#[derive(Clone, Default, PartialEq)]
struct Look {
    band: Option<Rect>,
    auto: Option<(f32, f32)>,
    edge_hot: Option<usize>,
    edge_drag: Option<usize>,
    fx: Option<Fx>,
}
#[derive(Clone, PartialEq)]
struct Fx {
    t0: Instant,
    /// Seconds since `t0`, as of this frame.
    t: f64,
    slide: HashMap<String, (f64, f64)>,
    born: HashSet<String>,
}
#[derive(Clone, Default, PartialEq)]
struct Looks(HashMap<PaneId, Look>);

fn look<R>(id: PaneId, f: impl FnOnce(&Look) -> R) -> R {
    if let Some(m) = memos(id) {
        return m.look.with(f);
    }
    global::<Looks>().with(|l| match l.0.get(&id) {
        Some(x) => f(x),
        None => f(&Look::default()),
    })
}
fn set_look(id: PaneId, f: impl FnOnce(&mut Look)) {
    let s = global::<Looks>();
    let mut v = s.with_untracked(|l| l.0.get(&id).cloned().unwrap_or_default());
    let before = v.clone();
    f(&mut v);
    if v != before {
        s.update(|l| {
            l.0.insert(id, v);
        });
    }
}

/// A live refresh moved the files `slide` (by how far, from their new place) and brought in `born`: they slide
/// there and are outlined (`done`'s `fx`).
pub(crate) fn start_fx(id: PaneId, slide: HashMap<String, (f64, f64)>, born: HashSet<String>) {
    set_look(id, |l| l.fx = (!slide.is_empty() || !born.is_empty()).then(|| Fx { t0: Instant::now(), t: 0.0, slide, born }));
    kick(id);
}

/// How far from its place an item is still drawn while it slides there (`lag`), tracked.
fn lag(id: PaneId, path: &str) -> (f64, f64) {
    look(id, |l| {
        let Some(fx) = &l.fx else { return (0.0, 0.0) };
        let Some(&(x, y)) = fx.slide.get(path) else { return (0.0, 0.0) };
        let f = (1.0 - (fx.t / SLIDE).min(1.0)).powi(3); // ease out
        (x * f, y * f)
    })
}
/// The same, untracked (where `done` notes where items were drawn).
pub(crate) fn lag_untracked(id: PaneId, path: &str) -> (f64, f64) {
    untracked(|| lag(id, path))
}
/// The outline around a file a live refresh brought in (`glow`): its alpha and how far out it is, tracked.
fn glow(id: PaneId, path: &str) -> Option<(f32, f32)> {
    look(id, |l| {
        let fx = l.fx.as_ref().filter(|f| f.born.contains(path))?;
        let t = fx.t;
        let a = ((t / 0.2).min(1.0) * (1.0 - ((t - GLOW + 0.7) / 0.7).clamp(0.0, 1.0))) as f32;
        let g = ((1.0 - (t / 0.35).min(1.0)).powi(2) * 6.0).round() as f32;
        Some((a, g))
    })
}

/// Whether a press is held in pane `id`'s list (a live refresh waits it out: `poll_view`).
pub(crate) fn pressed(id: PaneId) -> bool {
    ex(id, |e| e.press.is_some())
}

// ---- scrolling ----------------------------------------------------------------------------------------------

fn clamp_in(g: &Geom, l: &mut state::List) {
    let max = g.max_y();
    l.y = l.y.clamp(0.0, max);
    l.target = l.target.clamp(0.0, max);
}

/// Pane `id` scrolled back within its content.
pub(crate) fn clamp(id: PaneId) {
    let g = geom_untracked(id);
    update_list(id, |l| clamp_in(&g, l));
}

/// Scroll pane `id` toward `t`: at once, or gliding there (the list's own animated scroll) (`glide_to`).
pub(crate) fn glide_to(id: PaneId, t: f64, smooth: bool) {
    let g = geom_untracked(id);
    let sc = SCROLL_REFS.with(|r| r.borrow().get(&id).copied());
    let smooth = smooth && sc.is_some();
    update_list(id, |l| {
        l.target = t;
        clamp_in(&g, l);
        if !smooth {
            l.y = l.target;
            l.glide = None;
        } else {
            l.glide = Some((l.y, Instant::now()));
        }
    });
    let t = list_untracked(id).target;
    let base = base_of(id);
    if smooth && !in_window(&g, base, t) {
        // too far for the list's window: there at once (`follow` moves the window)
        update_list(id, |l| {
            l.y = l.target;
            l.glide = None;
        });
        scrolled(id);
    } else if smooth {
        // the list reports each step of the way (`scrolled_to`)
        ex(id, |e| e.sent = None);
        if let Some(sc) = sc {
            sc.scroll_to_offset(px((t - base as f64 * g.rh() as f64) as f32), true);
        }
    } else {
        scrolled(id);
    }
}

/// Item `n` brought into view (`show_row`).
pub(crate) fn show_row(id: PaneId, n: usize) {
    let g = geom_untracked(id);
    let (h, rh) = (g.h as f64, g.rh() as f64);
    update_list(id, |l| {
        let top = (n / g.ncols()) as f64 * rh;
        if top < l.y {
            l.y = top;
        } else if top + rh > l.y + h {
            l.y = top + rh - h;
        }
        l.target = l.y;
        l.glide = None;
        clamp_in(&g, l);
    });
    scrolled(id);
}

/// The list moved: the band follows, pictures are asked for once it rests (`scrolled`).
fn scrolled(id: PaneId) {
    band_update(id);
    want_soon(id);
    super::tabs_follow::scrolled(id); // synced scrolling (`sync_scroll`)
}

/// A wheel turn of `delta` 120ths of a notch (`wheel`).
fn wheel(id: PaneId, delta: f64) {
    stop_auto(id);
    let g = geom_untracked(id);
    let lines = wheel_lines();
    if !smooth() {
        // steps: the system's lines per notch in the list (one tile row in the grid), landing on row edges
        let n = ex(id, |e| {
            e.step_acc += delta;
            let n = (e.step_acc / 120.0).trunc();
            e.step_acc -= n * 120.0;
            n
        });
        if n != 0.0 {
            let rh = g.rh() as f64;
            let rows = if g.grid { 1.0 } else { lines };
            let y = list_untracked(id).y;
            glide_to(id, ((y / rh).round() - n * rows) * rh, false);
        }
        return;
    }
    let line = if g.grid { 40.0 } else { g.rh() as f64 }; // a tile row per line would jump a whole screen
    let t = list_untracked(id).target;
    glide_to(id, t - delta / 120.0 * lines * line, true);
}

/// The system's lines per wheel notch.
fn wheel_lines() -> f64 {
    let mut n: u32 = 3;
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(0x68, 0, &mut n as *mut u32 as *mut _, 0); // SPI_GETWHEELSCROLLLINES
    }
    if n == u32::MAX || n == 0 {
        3.0
    } else {
        n as f64
    }
}

/// Ctrl+wheel, Ctrl + / −, View > Zoom in / out: the tiles a step bigger or smaller, into the list past the
/// smallest (`zoom`, `zoom_step`).
pub(crate) fn zoom(id: PaneId, bigger: bool) {
    search::zoom(id, bigger);
}

/// Band-select auto-scroll speed (points per 60 Hz frame) while the pointer is past the list's top or bottom
/// edge (`band_edge`).
fn band_edge(id: PaneId) -> f64 {
    let h = geom_untracked(id).h;
    ex(id, |e| {
        let Some(Press::Band { cy, shown: true, .. }) = &e.press else { return 0.0 };
        let d = if *cy < 0.0 { *cy } else if *cy > h { cy - h } else { 0.0 };
        if d == 0.0 {
            return 0.0;
        }
        // the old code's device pixels: as far past the edge, as fast at any scale
        d.signum() as f64 * (d.abs() as f64 * ratio() as f64 / 3.0 + 2.0).min(30.0)
    })
}

/// Device pixels per point in the window.
fn ratio() -> f32 {
    untracked(pixel_ratio).max(0.5)
}

fn stop_auto(id: PaneId) {
    if ex(id, |e| e.auto.take()).is_some() {
        set_look(id, |l| l.auto = None);
    }
}

/// The pane's frame loop (`step_view`, with the pointer's moves while a button is held): autoscroll, a band past
/// the edges, a column edge dragged, a live refresh's slides and outlines. Runs while any of them does. (Glides
/// and the scroll bar are the list's own.)
fn kick(id: PaneId) {
    if ex(id, |e| std::mem::replace(&mut e.looping, true)) {
        return;
    }
    /// `looping` cleared however the loop ends (a task dropped never runs the code after its last await: the loop
    /// would never start again).
    struct Done(PaneId);
    impl Drop for Done {
        fn drop(&mut self) {
            let id = self.0;
            let _ = EXTRA.try_with(|e| {
                if let Ok(mut e) = e.try_borrow_mut() {
                    if let Some(x) = e.get_mut(&id) {
                        x.looping = false;
                    }
                }
            });
        }
    }
    // owned by no view: a loop started from a handler or an effect that goes away (a region rebuilt) would be
    // cancelled with it
    Owner::detached().run(|| {
        spawn(async move {
            let _done = Done(id);
            frames(id).await;
        })
    });
}

async fn frames(id: PaneId) {
    let mut last = Instant::now();
    loop {
        next_frame().await;
        let now_t = Instant::now();
        let dt = (now_t - last).as_secs_f64().min(0.05);
        last = now_t;
        if state::pane_untracked(id).is_none() {
            break;
        }
        let mut more = false;
        // the pointer, while a press, autoscroll or the middle button needs it: NSH has no pointer capture, the
        // list hears the mouse only while it is over it (the old list had the mouse captured)
        let (pressed, auto, mid) = ex(id, |e| (e.press.is_some(), e.auto.is_some(), e.mid));
        if pressed || auto || mid {
            more = true;
            if let Some((x, y, down, mdown)) = pointer(id).await {
                if !mdown && ex(id, |e| std::mem::take(&mut e.mid)) {
                    mid_up(id); // released outside the list
                }
                let (pressed, auto) = ex(id, |e| (e.press.is_some(), e.auto.is_some()));
                if pressed && !down {
                    lup(id); // released outside the list
                } else if pressed || auto {
                    mmove(id, x, y);
                }
            }
        }
        let g = geom_untracked(id);
        let before = list_untracked(id).y;
        let auto = ex(id, |e| e.auto.as_ref().map(|a| (a.cy - a.y) as f64));
        let edge = band_edge(id);
        update_list(id, |l| {
            if let Some(d) = auto {
                let e = if d.abs() < 12.0 { 0.0 } else { d - 12.0 * d.signum() };
                l.y += (e * e.abs() * 0.05 + e * 4.0) * dt;
                l.target = l.y;
                l.glide = None;
            } else if edge != 0.0 {
                l.y += edge * dt * 60.0;
                l.target = l.y;
                l.glide = None;
            }
            clamp_in(&g, l);
        });
        more |= auto.is_some() || edge != 0.0;
        if list_untracked(id).y != before {
            scrolled(id);
        }
        // slides and outlines
        let fx = global::<Looks>().with_untracked(|l| l.0.get(&id).and_then(|l| l.fx.as_ref().map(|f| (f.t0, f.born.is_empty()))));
        if let Some((t0, plain)) = fx {
            let t = t0.elapsed().as_secs_f64();
            set_look(id, |l| {
                if t > if plain { SLIDE } else { GLOW } {
                    l.fx = None;
                } else if let Some(f) = &mut l.fx {
                    f.t = t;
                }
            });
            more = true;
        }
        if !more {
            break;
        }
    }
}

/// Where the mouse is in pane `id`'s list (points from its top-left, wherever the mouse is), and whether the
/// primary and the middle buttons are down. Asked of the UI thread: the list's window and place there
/// (`element_bounds`), the cursor.
async fn pointer(id: PaneId) -> Option<(f32, f32, bool, bool)> {
    let node = LIST_REFS.with(|r| r.borrow().get(&id).and_then(|r| r.node()))?;
    run_on_main_thread(move || unsafe {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetSystemMetrics};
        let b = nsh_platform_windows::element_bounds(node)?;
        let hwnd = b.window.0 as windows_sys::Win32::Foundation::HWND;
        let mut p = POINT { x: 0, y: 0 };
        GetCursorPos(&mut p);
        ScreenToClient(hwnd, &mut p);
        let s = b.scale_factor.max(0.5);
        let swap = GetSystemMetrics(23) != 0; // SM_SWAPBUTTON
        let down = GetAsyncKeyState(if swap { 0x02 } else { 0x01 }) < 0;
        let mdown = GetAsyncKeyState(0x04) < 0; // VK_MBUTTON
        Some((p.x as f32 / s - b.bounds.origin.x.0, p.y as f32 / s - b.bounds.origin.y.0, down, mdown))
    })
    .await
    .ok()
    .flatten()
}

// ---- the pointer in the list (`ldown`, `mmove`, `lup`, the list's window procedure) -------------------------

/// The window's drag threshold (`SM_CXDRAG`, `SM_CYDRAG`: device pixels, as the old list compared them), in
/// points.
fn drag_px() -> (f32, f32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetSystemMetrics;
    let r = ratio();
    unsafe { (GetSystemMetrics(68) as f32 / r, GetSystemMetrics(69) as f32 / r) }
}

/// Make pane `id` its window's focused pane (a press in a pane: `activate_list`).
fn activate(id: PaneId) {
    if let Some(win) = win_of(id) {
        super::tabs::activate(win, id);
    }
}

fn on_sb(id: PaneId, x: f32) -> bool {
    x >= geom_untracked(id).w - SB
}

/// (top, length) of the scrollbar's thumb, or None when everything fits (`sb_thumb`).
fn sb_thumb(g: &Geom, y: f64) -> Option<(f32, f32)> {
    let h = g.h as f64;
    let total = g.content_h();
    if total <= h + 0.5 {
        return None;
    }
    let len = (h * h / total).max(24.0).min(h);
    Some(((y / (total - h) * (h - len)).round() as f32, len.round() as f32))
}

/// The items on pane `id`'s screen (`row_shown`: which pages are still wanted).
pub(crate) fn shown_range(id: PaneId) -> Option<std::ops::Range<usize>> {
    state::pane_untracked(id)?;
    let g = geom_untracked(id);
    Some(g.on_screen(list_untracked(id).y))
}

/// A press on the scroll bar: the thumb grabbed, or the list paged towards the pointer (`sb_down`).
fn sb_down(id: PaneId, y: f32) {
    let g = geom_untracked(id);
    let l = list_untracked(id);
    let Some((top, len)) = sb_thumb(&g, l.y) else { return };
    if y >= top && y < top + len {
        ex(id, |e| e.press = Some(Press::Sb(y - top)));
        update_list(id, |l| l.sb_drag = Some(y - top));
        kick(id); // the thumb follows the pointer outside the list too
    } else {
        let h = g.h as f64;
        glide_to(id, l.target + if y < top { -h } else { h }, smooth());
    }
}

/// The thumb, grabbed `grab` below its top, dragged to `y` (`sb_move`): the pane's position over all its rows.
fn sb_move(id: PaneId, grab: f32, y: f32) {
    let g = geom_untracked(id);
    let Some((_, len)) = sb_thumb(&g, list_untracked(id).y) else { return };
    let h = g.h as f64;
    let t = ((y - grab) as f64 / (h - len as f64).max(1.0)).clamp(0.0, 1.0);
    let y = (t * g.max_y()).round();
    if (list_untracked(id).y - y).abs() < 0.5 {
        return;
    }
    update_list(id, |l| {
        l.y = y;
        l.target = y;
        l.glide = None;
    });
    scrolled(id);
}

fn ldown(id: PaneId, x: f32, y: f32, ctrl: bool, shift: bool) {
    super::rename::end(true);
    if ex(id, |e| e.auto.is_some()) {
        stop_auto(id);
        return;
    }
    if on_sb(id, x) {
        return sb_down(id, y); // a list that fits has no thumb: the strip does nothing, as before
    }
    let g = geom_untracked(id);
    let ticked = g.item_at(x, y, list_untracked(id).y).filter(|&i| check_box(id, i).is_some_and(|r| r.contains(x, y))); // before hover goes
    update_list(id, |l| l.hover = None);
    let l = list_untracked(id);
    let press = match g.item_at(x, y, l.y) {
        // an item's check box: it alone added or taken out
        Some(i) if ticked == Some(i) => return click(id, i, true, false),
        // a Group by heading: its group selected
        Some(i) if !ctrl && !shift && search::group_rows(id, i).is_some() => {
            let (a, b) = search::group_rows(id, i).unwrap_or((i, i));
            return set_sel(id, vec![(a, b)], Some(i), Some(Some(a)));
        }
        Some(i) => {
            let mut defer = false;
            let again = !ctrl && !shift && sel_count(&l.sel) == 1 && sel_has(&l.sel, i) && name_box(id, i).contains(x, y);
            if ctrl || shift {
                click(id, i, ctrl, shift);
            } else if !sel_has(&l.sel, i) {
                set_sel(id, vec![(i, i)], Some(i), Some(Some(i)));
            } else {
                defer = true; // part of a multi-selection: kept for dragging, a plain click collapses it
            }
            Press::Item { i, defer, x, y, again }
        }
        None => {
            let base = if ctrl || shift { l.sel.clone() } else { Vec::new() };
            Press::Band { x, y: y as f64 + l.y, cx: x, cy: y, xor: ctrl, base, shown: false }
        }
    };
    ex(id, |e| e.press = Some(press));
    kick(id);
}

/// The pointer at (x, y) in the list (from its own moves, or from the frame loop while a button is held, wherever
/// the pointer is): hover, the scrollbar lit, a column edge dragged, a band drawn, a drag started (`mmove`).
fn mmove(id: PaneId, x: f32, y: f32) {
    let press = ex(id, |e| e.press.clone());
    match press {
        Some(Press::Col { k, x0, w0 }) => return drag_col(k, x0, w0, x),
        Some(Press::Sb(grab)) => return sb_move(id, grab, y),
        _ => {}
    }
    let r = ratio();
    let auto = ex(id, |e| e.auto.is_some());
    let g = geom_untracked(id);
    let sb_hot = press.is_none() && !auto && x >= g.w - SB;
    if list_untracked(id).sb_hot != sb_hot {
        update_list(id, |l| l.sb_hot = sb_hot);
    }
    if auto {
        ex(id, |e| {
            if let Some(a) = &mut e.auto {
                a.cy = y;
                if (y - a.y).abs() * r > 12.0 {
                    a.moved = true;
                }
            }
        });
        return;
    }
    let hov = if press.is_none() { g.item_at(x, y, list_untracked(id).y) } else { None };
    if list_untracked(id).hover != hov {
        update_list(id, |l| l.hover = hov);
    }
    let (dx, dy) = drag_px();
    match press {
        Some(Press::Item { x: px, y: py, .. }) if (x - px).abs() > dx || (y - py).abs() > dy => {
            ex(id, |e| e.press = None);
            super::drag::out(id);
        }
        Some(Press::Band { x: bx, y: by, xor, base, shown, .. }) => {
            let sy = list_untracked(id).y;
            let shown = shown || ((x - bx).powi(2) as f64 + (y as f64 + sy - by).powi(2)).sqrt() * r as f64 >= 5.0;
            ex(id, |e| e.press = Some(Press::Band { x: bx, y: by, cx: x, cy: y, xor, base, shown }));
            band_update(id);
        }
        _ => {}
    }
}

fn lup(id: PaneId) {
    if list_untracked(id).sb_drag.is_some() {
        update_list(id, |l| l.sb_drag = None);
    }
    let press = ex(id, |e| e.press.take());
    let ctrl_shift = key_down(0x11) || key_down(0x10);
    match press {
        Some(Press::Col { .. }) => {
            set_look(id, |l| l.edge_drag = None);
            super::save();
        }
        // as in Explorer: a click on the selected item's name renames it, once a double-click is ruled out
        Some(Press::Item { again: true, .. }) => {
            let seq = ex(id, |e| {
                e.rename_seq += 1;
                e.rename_seq
            });
            let ms = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() };
            spawn(async move {
                timer(Duration::from_millis(ms as u64)).await;
                let l = list_untracked(id);
                if ex(id, |e| e.rename_seq == seq && e.press.is_none()) && sel_count(&l.sel) == 1 {
                    super::rename::start(id);
                }
            });
        }
        Some(Press::Item { i, defer: true, .. }) => set_sel(id, vec![(i, i)], Some(i), Some(Some(i))),
        Some(Press::Band { shown: false, base, .. }) if base.is_empty() && !ctrl_shift => set_sel(id, Vec::new(), None, Some(None)),
        _ => {}
    }
    set_look(id, |l| l.band = None);
}

fn key_down(vk: i32) -> bool {
    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyState(vk) < 0 }
}

/// A double-click on the list (`WM_LBUTTONDBLCLK`): a folder with Ctrl in a new tab, with Shift beside this
/// pane; anything else opens.
fn dbl(id: PaneId, x: f32, y: f32, ctrl: bool, shift: bool) {
    ex(id, |e| e.rename_seq += 1); // a double-click opens, never renames
    if on_sb(id, x) {
        return;
    }
    let g = geom_untracked(id);
    let Some(r) = g.item_at(x, y, list_untracked(id).y).and_then(|i| row_at(id, i)).filter(|r| !r.head) else { return };
    let Some(win) = win_of(id) else { return };
    match (r.is_dir, ctrl, shift) {
        (true, true, _) => super::tabs::new_tab(win, &search::browse_q(&r.path), false),
        (true, _, true) => {
            super::tabs::edit(win, |cx| cx.open_beside(&r.path, 1));
            super::tabs::changed(win);
        }
        _ => open_path(id, &r.path, r.is_dir),
    }
}

/// Open `path` from pane `id`: a folder is listed in the pane when browsing, anything else opens (`open_item`).
pub(crate) fn open_path(id: PaneId, path: &str, is_dir: bool) {
    // a shortcut to a folder opens that folder here (with Browse on); any other shortcut is run by the shell
    let low = path.to_ascii_lowercase();
    let linked = if low.ends_with(".lnk") { crate::shell::link_target(path) } else if low.ends_with(".url") { crate::shell::url_target(path) } else { None };
    let (p, dir) = match &linked {
        Some(t) if std::fs::metadata(t).is_ok_and(|m| m.is_dir()) => (t.as_str(), true),
        _ => (path, is_dir || std::fs::metadata(path).is_ok_and(|m| m.is_dir())),
    };
    // a Save/Open/folder window: a folder opens here, a file may be the answer
    if super::save::open(id, p) {
        return;
    }
    let browse = state::store().with_untracked(|s| s.prefs.browse);
    if browse > 0 && (dir || crate::direct::server(p)) {
        search::browse_to(id, p);
        return;
    }
    crate::recent::note(p, dir);
    super::side::sync(); // the sidebar's Recent rows
    crate::shell::open(p);
}

/// The middle button pressed on the list at (x, y) (`WM_MBUTTONDOWN`; NSH reports no middle press: called on the
/// first move with it held, or on its release when it never moved): on a folder, it opens in a new background tab,
/// as a browser's middle-click does; elsewhere, autoscroll starts, or stops.
fn mid_down(id: PaneId, x: f32, y: f32) {
    activate(id);
    if ex(id, |e| e.auto.is_some()) {
        return stop_auto(id);
    }
    let g = geom_untracked(id);
    let dir = g.item_at(x, y, list_untracked(id).y).and_then(|i| row_at(id, i)).filter(|r| r.is_dir && !r.head).map(|r| r.path);
    if let (Some(d), Some(win)) = (dir, win_of(id)) {
        return super::tabs::new_tab(win, &search::browse_q(&d), true);
    }
    ex(id, |e| e.auto = Some(Auto { y, cy: y, t0: Instant::now(), moved: false }));
    set_look(id, |l| l.auto = Some((x, y)));
    kick(id);
}

/// The middle button released (`WM_MBUTTONUP`): held and dragged, autoscroll stops; a quick click keeps it
/// scrolling until the next click.
fn mid_up(id: PaneId) {
    if ex(id, |e| e.auto.as_ref().is_some_and(|a| a.moved || a.t0.elapsed() > Duration::from_millis(400))) {
        stop_auto(id);
    }
}

/// The band's rectangle and the items in it selected (`band_update`).
fn band_update(id: PaneId) {
    let Some(Press::Band { x, y, cx, cy, xor, base, shown: true }) = ex(id, |e| e.press.clone()) else { return };
    let g = geom_untracked(id);
    let sy = list_untracked(id).y;
    let w = g.cw();
    let (rh, pad, total) = (g.rh() as f64, 2.0, g.matches);
    let ey = cy as f64 + sy;
    let (y0, y1, x0, x1) = (y.min(ey), y.max(ey), x.min(cx), x.max(cx));
    let mut res = base.clone();
    let mut first: Option<usize> = None;
    let mut take = |a: usize, b: usize, res: &mut Vec<(usize, usize)>| {
        if xor {
            (a..=b).for_each(|i| sel_toggle(res, i));
        } else {
            sel_add(res, a, b);
        }
        first = Some(first.map_or(a, |f| f.min(a)));
    };
    if g.grid && total > 0 {
        // only the clickable box of a tile counts, not its gutter
        let per = g.per();
        let (gg, rows) = (G as f64, total.div_ceil(per));
        let (ra, rb) = ((y0 / rh).floor().max(0.0) as usize, ((y1 / rh).floor().max(0.0) as usize).min(rows - 1));
        let cs: Vec<usize> = (0..per)
            .filter(|&c| {
                let (a, b) = g.cell_x(c);
                x1 >= a + G && x0 < b - G
            })
            .collect();
        if let (Some(&ca), Some(&cb)) = (cs.first(), cs.last()) {
            for r in ra..=rb {
                if y1 >= r as f64 * rh + gg && y0 <= (r + 1) as f64 * rh - gg {
                    let (a, b) = (r * per + ca, (r * per + cb).min(total - 1));
                    if a <= b {
                        take(a, b, &mut res);
                    }
                }
            }
        }
    } else if total > 0 && x1 >= 0.0 && x0 <= w {
        let hit = |r: f64| y1 >= r * rh + pad && y0 <= (r + 1.0) * rh - pad;
        let (ra, rb) = ((y0 / rh).floor().max(0.0), (y1 / rh).floor().min(total as f64 - 1.0));
        let a = if hit(ra) { ra } else { ra + 1.0 };
        let b = if hit(rb) { rb } else { rb - 1.0 };
        if a <= b {
            take(a as usize, b as usize, &mut res);
        }
    }
    let l = list_untracked(id);
    let (f, an) = (first.or(l.focus), first.or(l.anchor));
    if (&res, f, an) != (&l.sel, l.focus, l.anchor) {
        set_sel(id, res, f, Some(an));
    }
    let by = (y - sy) as f32;
    set_look(id, |lk| lk.band = Some(Rect::ltrb(x.min(cx), by.min(cy), x.max(cx), by.max(cy))));
}

/// Where item `i`'s name is drawn now (`name_box`), in the list's coordinates.
pub(crate) fn name_box(id: PaneId, i: usize) -> Rect {
    let g = geom_untracked(id);
    let c = untracked(|| cols(g.cw()))[0];
    g.name_box(i, list_untracked(id).y, c, rtl())
}

/// Item `i`'s check box in pane `id`'s list, when it shows one (View > Item check boxes; on the items pointed at
/// or selected): over the icon in the list, in the tile's corner (`check_box`).
fn check_box(id: PaneId, i: usize) -> Option<Rect> {
    let l = list_untracked(id);
    if !untracked(row_prefs).checks || !(sel_has(&l.sel, i) || l.hover == Some(i)) || search::row_shown(id, i).is_none_or(|r| r.head) {
        return None;
    }
    let g = geom_untracked(id);
    let (x, top) = g.spot(i, l.y);
    let (x, top) = (x as f32, top.round() as f32);
    let (left, top) = if g.grid {
        (x + G + 4.0, top + G + 4.0)
    } else {
        let c = untracked(|| cols(g.cw()))[0];
        (if rtl() { (c.1 - 17) as f32 } else { (c.0 + 1) as f32 }, top + ((g.rh() - 16.0) / 2.0).trunc())
    };
    Some(Rect::new(left, top, 16.0, 16.0))
}

/// The item at (x, y) of pane `id`'s list (`item_at`): on its clickable box, else None (empty space).
pub(crate) fn item_at(id: PaneId, x: f32, y: f32) -> Option<usize> {
    geom_untracked(id).item_at(x, y, list_untracked(id).y)
}

/// Where item `i` of pane `id` is in its list: its box's left and bottom (a menu from the keyboard opens there).
pub(crate) fn item_spot(id: PaneId, i: usize) -> (f32, f32) {
    let g = geom_untracked(id);
    let (x, top) = g.spot(i, list_untracked(id).y);
    (x as f32, top as f32 + g.rh())
}

/// The edge after column `k` dragged to window x `x` (grabbed at `x0`, columns `w0` then): every pane's columns
/// take the new widths (`drag_col`).
fn drag_col(k: usize, x0: f32, w0: [i32; NCOL], x: f32) {
    let d = (if rtl() { x0 - x } else { x - x0 }).round() as i32;
    let Some(j) = (k + 1..NCOL).find(|&j| w0[j] > 0) else { return };
    let w = crate::support::col_resize(w0, k, j, d, 40);
    let old = state::store().with_untracked(|s| s.prefs.colw);
    let f = if w[0] > 0 && w[1] > 0 { w[0] as f64 / (w[0] + w[1]) as f64 } else { old.0 };
    // a column that's out keeps the width it comes back with
    let colw = (f.clamp(0.05, 0.95), std::array::from_fn(|i| if w0[i + 2] > 0 { w[i + 2] } else { old.1[i] }));
    if colw != old {
        state::update_prefs(|p| p.colw = colw);
    }
}

/// The widths of the columns as they are now in a list `width` wide.
fn col_widths(width: f32) -> [i32; NCOL] {
    let cs = untracked(|| cols(width));
    let mut w = [0; NCOL];
    for (k, c) in cs.iter().enumerate() {
        w[k] = c.1 - c.0;
    }
    w
}

// ---- pictures asked for once the list rests (`T_THUMB`, `want_kinds`, `prepare`) -----------------------------

/// Thumbnails and folder kinds for what's on screen, 80 ms after the list last changed.
pub(crate) fn want_soon(id: PaneId) {
    let seq = ex(id, |e| {
        e.want_seq += 1;
        e.want_seq
    });
    spawn(async move {
        timer(Duration::from_millis(80)).await;
        if ex(id, |e| e.want_seq) == seq {
            want_now(id);
        }
    });
}

fn want_now(id: PaneId) {
    let g = geom_untracked(id);
    let y = list_untracked(id).y;
    let q = state::pane_untracked(id).map(|p| p.args.q).unwrap_or_default();
    if crate::support::list_of(&q).is_none() {
        let dirs: Vec<String> = g.on_screen(y).filter_map(|i| search::row_shown(id, i)).filter(|r| r.is_dir).map(|r| r.path).collect();
        icons::want_kinds(dirs);
    }
    super::thumbs::want(id);
}

// ---- the views ----------------------------------------------------------------------------------------------

/// The pane: column header over the list, filling its parent.
pub(crate) fn pane(id: PaneId) -> impl IntoElement {
    make_memos(id);
    icons::start();
    super::drop::start();
    search::start_poll();
    let is_grid = computed(move || pv(id, |p| p.is_some_and(|p| p.0)));
    // tiles keep their size: a new row length (or row height) keeps the first item in view (`place_pane`)
    effect(move || {
        let g = geom(id);
        if g.w <= 0.0 {
            return;
        }
        let key = (g.ncols(), g.rh());
        untracked(|| {
            let was = ex(id, |e| e.laid.replace(key));
            if let Some((n0, rh0)) = was.filter(|w| *w != key) {
                let y = list_untracked(id).y;
                let first = (y / rh0 as f64).max(0.0) as usize * n0;
                let ny = g.y_for(first);
                update_list(id, |l| {
                    (l.y, l.target, l.glide) = (ny, ny, None);
                    clamp_in(&g, l);
                });
            } else {
                update_list(id, |l| clamp_in(&g, l));
            }
            super::thumbs::live(id, g.grid);
            want_soon(id);
        });
    });
    // new rows: their pictures
    effect(move || {
        gen(id);
        untracked(|| want_soon(id));
    });
    view().flex_1().flex_col().relative().child(dynamic(move || (!is_grid.get()).then(|| header(id)))).child(list(id, is_grid)).child(super::history::pill_view(id))
}

fn header(id: PaneId) -> impl IntoElement {
    let width = move || lw(id, |l| l.w) - SB;
    let col = move |k: usize| {
        let cd = crate::support::col_defs();
        let (lab, key) = cd[k];
        let right = k == 2;
        let sorted = move || pv(id, |p| p.is_some_and(|p| p.2 == key));
        let arrow = move || if pv(id, |p| p.is_some_and(|p| p.3 == "desc")) { " ▼" } else { " ▲" };
        let bx = move || cols(width())[k];
        // the label, and right after it the sort arrow in the 9 px face on the same baseline; Size (trailing)
        // flips sides with RTL
        let x = move || {
            let (a, b) = bx();
            if right != rtl() {
                let aw = if sorted() { measure_text("9px 'Segoe UI'", arrow()).0.ceil() } else { 0.0 };
                b as f32 - super::metrics::width(lab) - aw
            } else {
                a as f32
            }
        };
        let on = move || {
            let (a, b) = bx();
            b > a
        };
        let hot = signal(false);
        // the column's box answers the press (`Hit::Col`); its label sits in it
        view()
            .absolute()
            .top(px(0.0))
            .h(px(HEAD_H))
            .left(move || px(bx().0 as f32))
            .w(move || px((bx().1 - bx().0).max(0) as f32))
            .pointer_events(move || if on() { PointerEvents::Auto } else { PointerEvents::None })
            .cursor(Cursor::Pointer)
            .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
            .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
            // on the press, as the old header's `click_main`; a second click of a double-click sorts back
            .on_press_down(move |_: &PressEvent| {
                activate(id);
                search::set_sort(id, key);
            })
            .tooltip(tip(crate::i18n::t("tip.col").replace("{col}", lab)))
            .child(
                view()
                    .absolute()
                    .top(px((HEAD_H - LH) / 2.0))
                    .left(move || px(x() - bx().0 as f32))
                    .flex_row()
                    .items_baseline()
                    .opacity(move || if on() { 1.0_f32 } else { 0.0 })
                    .child(label(lab).text_color(move || hex(if hot.get() { now().text } else { now().muted })))
                    .child(
                        text(move || SharedString::from(if sorted() { arrow() } else { "" }))
                            .font_family(FONT)
                            .text_size(px(9.0))
                            .line_height(nsh_core::LineHeight::Points(Points(13.0)))
                            .whitespace_nowrap()
                            .text_color(c(|t| t.accent)),
                    ),
            )
    };
    // a column gap pointed at or dragged: a thin bar shows where it grabs; at rest, a faint tick (`ColEdge`)
    let edge = move |k: usize| {
        // between column k and the next one shown
        let at = move || {
            let cs = cols(width());
            let on = |k: usize| cs[k].1 > cs[k].0;
            let j = (k + 1..NCOL).find(|&j| on(j))?;
            on(k).then(|| if rtl() { (cs[k].0 + cs[j].1) / 2 } else { (cs[k].1 + cs[j].0) / 2 } as f32)
        };
        let lit = move || look(id, |l| l.edge_drag == Some(k) || (l.edge_drag.is_none() && l.edge_hot == Some(k)));
        view()
            .absolute()
            .top(px(4.0))
            .h(px(HEAD_H - 8.0))
            .w(px(8.0))
            .left(move || px(at().map_or(-1000.0, |x| x - 4.0)))
            .cursor(Cursor::EwResize)
            .on_mouse_enter(move |_: &MouseEvent| set_look(id, |l| l.edge_hot = Some(k)))
            .on_mouse_leave(move |_: &MouseEvent| {
                set_look(id, |l| {
                    if l.edge_hot == Some(k) {
                        l.edge_hot = None
                    }
                })
            })
            .on_press_down(move |e: &PressEvent| {
                if e.clicks >= 2 {
                    // a double-click on a column gap: back to the default widths
                    ex(id, |x| x.press = None);
                    set_look(id, |l| l.edge_drag = None);
                    if state::store().with_untracked(|s| s.prefs.colw) != COLS_DEFAULT {
                        state::update_prefs(|p| p.colw = COLS_DEFAULT);
                    }
                    super::save();
                    return;
                }
                let Some(ax) = at() else { return };
                let w0 = col_widths(width());
                // where it was grabbed, from the list's left (the header and the list share it): the frame loop
                // follows the pointer in the list's coordinates
                let x0 = ax - 4.0 + e.position.x.0;
                ex(id, |x| x.press = Some(Press::Col { k, x0, w0 }));
                set_look(id, |l| l.edge_drag = Some(k));
                kick(id);
            })
            .child(
                view()
                    .absolute()
                    .top(move || px(if lit() { 0.0 } else { 4.0 }))
                    .bottom(move || px(if lit() { 0.0 } else { 4.0 }))
                    .left(move || px(if lit() { 3.0 } else { 4.0 }))
                    .w(move || px(if lit() { 2.0 } else { 1.0 }))
                    .rounded(px(1.0))
                    .bg(move || hex(if lit() { now().accent } else { now().line })),
            )
    };
    let mut v = view()
        .relative()
        .h(px(HEAD_H))
        .mr(px(SB))
        // the main window passed a wheel turn over the header on to the list
        .on_wheel(move |e: &WheelEvent| wheel_ev(id, e))
        // which columns show, as in Explorer (`col_menu`)
        .on_context_menu(move |e: &ContextMenuEvent| col_menu(id, e.page_position.x.0, e.page_position.y.0))
        .child(view().absolute().top(px(0.0)).bottom(px(0.0)).left(px(6.0)).right(px(0.0)).rounded(px(8.0)).border(px(1.0)).bg(c(|t| t.card)).border_color(c(|t| t.line)));
    for k in 0..NCOL {
        v = v.child(col(k));
    }
    for k in 0..NCOL - 1 {
        v = v.child(edge(k));
    }
    v
}

/// Right-click on the list's column headers: which columns show, as in Explorer (Name always does) (`col_menu`).
fn col_menu(id: PaneId, x: f32, y: f32) {
    let Some(win) = win_of(id) else { return };
    let off = state::store().with_untracked(|s| s.prefs.col_off);
    let items = crate::support::col_defs()[1..]
        .iter()
        .enumerate()
        .map(|(k, c)| {
            super::menu::Item::new(c.0, move || {
                state::update_prefs(|p| p.col_off ^= 1 << (k + 1));
                super::save();
            })
            .checked(off & (1 << (k + 1)) == 0)
        })
        .collect();
    super::menu::popup(win, x, y, items);
}

/// A tooltip's look: the card, its line, the 12 px text.
fn tip(s: impl Into<String>) -> AnyElement {
    let s: String = s.into();
    view()
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(4.0))
        .border(px(1.0))
        .bg(c(|t| t.card))
        .border_color(c(|t| t.line))
        .child(text(s).font_family(FONT).text_size(px(12.0)).line_height(nsh_core::LineHeight::Points(Points(LH))).text_color(c(|t| t.text)))
        .into_element()
}

/// Text `s` with the search's terms in it bold, in the highlight blue (`item_texts`' `hl`).
fn marked(s: &str, terms: &[Vec<u16>]) -> Text {
    let u: Vec<u16> = s.encode_utf16().collect();
    let runs = if terms.is_empty() { Vec::new() } else { crate::support::runs(&u, terms) };
    if !runs.iter().any(|r| r.2) {
        return text(s.to_string());
    }
    let mut t = text("");
    for (a, b, m) in runs {
        let seg = text(String::from_utf16_lossy(&u[a..b]));
        t = t.child(if m { seg.font_weight(FontWeight::BOLD).text_color(hex(HL)) } else { seg });
    }
    t
}

fn terms(id: PaneId) -> Vec<Vec<u16>> {
    state::results().with(|r| r.0.get(&id).map(|r| r.terms.clone()).unwrap_or_default())
}

thread_local! {
    /// Each pane's list (the view around the scroll view: focus, pointer).
    static LIST_REFS: RefCell<HashMap<PaneId, ElementRef>> = RefCell::new(HashMap::new());
    /// Each pane's scroll view (NSH's list).
    static SCROLL_REFS: RefCell<HashMap<PaneId, ElementRef>> = RefCell::new(HashMap::new());
}

/// The keyboard focus back to pane `id`'s list (after a rename).
pub(crate) fn focus_list(id: PaneId) {
    if let Some(r) = LIST_REFS.with(|r| r.borrow().get(&id).copied()) {
        r.focus();
    }
}

/// A wheel turn over the list or its column header (`WM_MOUSEWHEEL`; the main window passed its own on to the
/// list): Ctrl zooms (and makes the pane the focused one), else the list scrolls.
fn wheel_ev(id: PaneId, e: &WheelEvent) {
    super::rename::end(true); // the field would stay put while its item scrolls away
    let lines = wheel_lines();
    let delta = match e.delta {
        WheelDelta::Lines(p) => -(p.y as f64) / lines * 120.0,
        WheelDelta::Points(p) => -(p.y.0 as f64) / (16.0 * lines) * 120.0,
    };
    if delta == 0.0 {
        return;
    }
    if !e.modifiers.ctrl {
        ex(id, |x| x.zoom_acc = 0.0);
        return wheel(id, delta);
    }
    activate(id);
    let steps = ex(id, |x| {
        x.zoom_acc += delta;
        let mut v = Vec::new();
        while x.zoom_acc.abs() >= 120.0 {
            v.push(x.zoom_acc > 0.0);
            x.zoom_acc -= 120.0 * x.zoom_acc.signum();
        }
        v
    });
    for bigger in steps {
        zoom(id, bigger);
    }
}

/// The list: NSH's own virtualized list (a native scroll view: its wheel, keys, smooth wheel glide; only the
/// rows near the viewport are built, their cells recycled), one row per item, or one row of tiles in the grid;
/// over it the band, the autoscroll anchor, the scroll bar and the rename field. The pane's scroll position
/// (`List::y`) follows the list's (`on_scroll`), and what moves it in code (a row shown, a refresh keeping its
/// place, synced panes, autoscroll) scrolls the list (`follow`).
fn list(id: PaneId, is_grid: Memo<bool>) -> impl IntoElement {
    let me = element_ref();
    let sc = element_ref();
    LIST_REFS.with(|r| r.borrow_mut().insert(id, me));
    SCROLL_REFS.with(|r| r.borrow_mut().insert(id, sc));
    // the focused item's name, as the list's own: what a screen reader reads out (`announce`)
    let name = computed(move || {
        let f = lw(id, |l| l.focus);
        gen(id);
        f.and_then(|i| untracked(|| search::row_shown(id, i))).map_or(String::new(), |r| r.name)
    });
    // Ctrl held over the list: the wheel zooms, the list does not scroll under it
    let ctrl = signal(false);
    let base = signal(0usize);
    BASES.with(|b| b.borrow_mut().insert(id, base));
    follow(id, sc);
    view()
        .flex_1()
        .relative()
        .overflow_hidden()
        .focusable(true)
        .element_ref(&me)
        .on_focus(move || super::keys::list_focus(id, true))
        .on_blur(move || super::keys::list_focus(id, false))
        .label(move || name.get())
        .cursor(move || if look(id, |l| l.auto.is_some()) { Cursor::NsResize } else { Cursor::Default })
        .on_layout(move |b: &Bounds<Points>| {
            let size = (b.size.width.0, b.size.height.0);
            if { let l = list_untracked(id); (l.w, l.h) != size } {
                update_list(id, |l| (l.w, l.h) = size);
            }
        })
        // the list scrolls the wheel itself; heard here (around it) for Ctrl+wheel's zoom
        .on_wheel(move |e: &WheelEvent| {
            if ctrl.get_untracked() != e.modifiers.ctrl {
                ctrl.set(e.modifiers.ctrl); // (Ctrl pressed with the mouse at rest: the list may take this notch too)
            }
            if e.modifiers.ctrl {
                wheel_ev(id, e)
            } else {
                super::rename::end(true); // the field would stay put while its item scrolls away
                stop_auto(id);
            }
        })
        .on_mouse_move(move |e: &MouseEvent| {
            if ctrl.get_untracked() != e.modifiers.ctrl {
                ctrl.set(e.modifiers.ctrl);
            }
            ex(id, |x| x.origin = (e.page_position.x.0 - e.position.x.0, e.page_position.y.0 - e.position.y.0));
            let (x, y) = (e.position.x.0, e.position.y.0);
            // the middle button's press (NSH reports none): seen on its first move
            if e.pressed_button == Some(MouseButton::Middle) && !ex(id, |x| std::mem::replace(&mut x.mid, true)) {
                mid_down(id, x, y);
                kick(id); // watches for its release outside the list
            }
            // a button held from elsewhere (a tab dragged over): the old list, the mouse captured by another
            // window, heard nothing
            let (pressed, auto) = ex(id, |x| (x.press.is_some(), x.auto.is_some()));
            if pressed || auto || e.pressed_button.is_none() {
                mmove(id, x, y);
            }
        })
        .on_mouse_leave(move |_: &MouseEvent| {
            if ctrl.get_untracked() {
                ctrl.set(false);
            }
            if ex(id, |x| x.press.is_none()) {
                update_list(id, |l| {
                    l.hover = None;
                    l.sb_hot = false;
                })
            }
        })
        .on_press_down(move |e: &PressEvent| {
            activate(id);
            me.focus();
            ex(id, |x| x.origin = (e.page_position.x.0 - e.position.x.0, e.page_position.y.0 - e.position.y.0));
            let (x, y, m) = (e.position.x.0, e.position.y.0, e.modifiers);
            if e.clicks >= 2 {
                dbl(id, x, y, m.ctrl, m.shift);
            } else {
                ldown(id, x, y, m.ctrl, m.shift);
            }
        })
        // no `on_press_up`: NSH ends a press (`onPressUp`) once the pointer moves past its press slop (10 points),
        // which ended a band or a drag before it began; the release itself ends it (`WM_LBUTTONUP`), over the list
        // here, elsewhere seen by the frame loop
        .on_mouse_up(move |e: &MouseEvent| match e.button {
            Some(MouseButton::Left) => {
                if list_untracked(id).sb_drag.is_some() {
                    update_list(id, |l| l.sb_drag = None);
                }
                if ex(id, |x| x.press.is_some()) {
                    lup(id);
                }
            }
            Some(MouseButton::Middle) => {
                // a quick click that never moved: its press now
                if !ex(id, |x| std::mem::take(&mut x.mid)) {
                    mid_down(id, e.position.x.0, e.position.y.0);
                }
                mid_up(id);
            }
            Some(MouseButton::Right) => stop_auto(id),
            _ => {}
        })
        .on_context_menu(move |e: &ContextMenuEvent| {
            shell_warm(); // `WM_RBUTTONDOWN`: Explorer's menu helper warmed
            stop_auto(id);
            activate(id);
            super::rename::end(true);
            super::context::list_menu(id, e);
        })
        .on_key_down(move |e: &KeyEvent| typed(id, e))
        .child(dynamic(move || {
            let grid = is_grid.get();
            // the window of rows the list holds (`win_rows`), from `base`
            let rows = move || {
                let g = geom(id);
                total_rows(&g).saturating_sub(base.get()).min(win_rows(&g))
            };
            // a list made again (the grid turned on or off) opens where the pane is scrolled to; its reports from
            // before that are stale
            let y0 = untracked(|| list_untracked(id).y);
            let base0 = untracked(|| base_for(&geom_untracked(id), y0));
            base.set(base0);
            let off0 = y0 - base0 as f64 * untracked(|| geom_untracked(id).rh()) as f64;
            ex(id, |e| {
                e.shown_y = y0;
                e.sent = Some((y0, Instant::now()));
            });
            nsh_core::element::list(rows, move |at: Position| if grid { tile_row(id, at, base) } else { list_row(id, at, base) })
                .element_ref(&sc)
                .content_offset(Point { x: px(0.0), y: px(off0 as f32) })
                .absolute()
                .inset(px(0.0))
                // every row is as tall as the geometry says: what the list adds up is the old content height
                .estimated_item_size(move || px(geom(id).rh()))
                .scrollbar(false)
                .smooth_wheel(move || state::store().with(|s| s.prefs.smooth))
                // a notch: the system's lines of a row each; in the grid 40 points a line (a tile row per line would
                // jump a whole screen), without smooth scrolling a tile row a notch
                .wheel_line_height(move || {
                    let g = geom(id);
                    let smooth = state::store().with(|s| s.prefs.smooth);
                    px(if !g.grid { ROW_H } else if smooth { 40.0 } else { g.rh() / wheel_lines() as f32 })
                })
                .scrollable(move || !ctrl.get())
                .on_scroll(move |e: &ScrollEvent| scrolled_to(id, e.offset.y.0 as f64))
        }))
        .child(overlay(id))
        // the pane's own scroll bar, over all the rows (the list holds a window of them)
        .child(scrollbar(id))
        .child(dynamic(move || super::rename::field(id)))
}

/// The list reported scrolling to `y` (the wheel, the keys, the scroll bar, or a scroll of ours landing): the
/// pane's position follows, unless it is a report from before a scroll of ours not applied yet.
fn scrolled_to(id: PaneId, off: f64) {
    let g = geom_untracked(id);
    let y = base_of(id) as f64 * g.rh() as f64 + off;
    let stale = ex(id, |e| match e.sent {
        Some((t, at)) if (t - y).abs() > 0.5 && at.elapsed() < Duration::from_millis(150) => true,
        _ => {
            e.sent = None;
            e.shown_y = y;
            false
        }
    });
    if stale || (list_untracked(id).y - y).abs() < 0.01 {
        return;
    }
    update_list(id, |l| {
        l.y = y;
        // a glide of ours (`glide_to`) keeps its target, for the next notch over the header to add to
        if l.glide.is_some_and(|(_, t0)| (l.target - y).abs() > 0.5 && t0.elapsed() < Duration::from_millis(400)) {
            return;
        }
        (l.target, l.glide) = (y, None);
    });
    scrolled(id);
    if !in_window(&g, base_of(id), y) {
        move_window(id, y);
    }
}

// ---- the list's window of rows ------------------------------------------------------------------------------
// NSH's list places its rows at f32 points, exact to a point only up to a few million points: ten million rows
// reach 280 million, where an f32 steps by 32 (rows land on top of each other, the wheel jumps). So the list holds
// a window of the rows, at most `WIN_PT` long, from row `base`; the pane's own position (`List::y`, an f64 over
// all the rows) is the truth, the window moves along with it (`move_window`), the scroll bar is the pane's own.

const WIN_PT: f64 = 2_000_000.0;

thread_local!(static BASES: RefCell<HashMap<PaneId, Signal<usize>>> = RefCell::new(HashMap::new()));

/// The first row of pane `id`'s window.
fn base_of(id: PaneId) -> usize {
    BASES.with(|b| b.borrow().get(&id).map_or(0, |s| s.get_untracked()))
}

/// The list rows (tile rows in the grid) the window holds at most.
fn win_rows(g: &Geom) -> usize {
    ((WIN_PT / g.rh().max(1.0) as f64) as usize).max(64)
}

/// The list rows over all the items.
fn total_rows(g: &Geom) -> usize {
    if g.grid {
        g.matches.div_ceil(g.per())
    } else {
        g.matches
    }
}

/// The window's first row with the pane scrolled to `y`: `y` in its middle.
fn base_for(g: &Geom, y: f64) -> usize {
    let (w, n) = (win_rows(g), total_rows(g));
    if n <= w {
        return 0;
    }
    let row = (y.max(0.0) / g.rh() as f64) as usize;
    row.saturating_sub(w / 2).min(n - w)
}

/// Whether the screen from `y` is well inside the window from `base` (a quarter of it from either end, unless that
/// end is the content's own).
fn in_window(g: &Geom, base: usize, y: f64) -> bool {
    let (w, n, rh) = (win_rows(g), total_rows(g), g.rh() as f64);
    if n <= w {
        return base == 0;
    }
    let m = w as f64 * rh / 4.0;
    let (top, bottom) = (base as f64 * rh, (base + w) as f64 * rh);
    (base == 0 || y >= top + m) && (base + w >= n || y + g.h as f64 <= bottom - m)
}

/// The window moved for the pane scrolled to `y`, and the list scrolled to the same place in it.
fn move_window(id: PaneId, y: f64) {
    let g = geom_untracked(id);
    let nb = base_for(&g, y);
    let Some(base) = BASES.with(|b| b.borrow().get(&id).copied()) else { return };
    if base.get_untracked() != nb {
        base.set(nb);
    }
    ex(id, |e| {
        e.shown_y = y;
        e.sent = Some((y, Instant::now()));
    });
    if let Some(sc) = SCROLL_REFS.with(|r| r.borrow().get(&id).copied()) {
        sc.scroll_to_offset(px((y - nb as f64 * g.rh() as f64) as f32), false);
    }
}

/// The list scrolled to pane `id`'s position whenever code moves it (and the list does not already show it).
fn follow(id: PaneId, sc: ElementRef) {
    effect(move || {
        let y = lw(id, |l| l.y);
        let g = geom(id); // a new count or row height may leave the window
        untracked(|| {
            if !in_window(&g, base_of(id), y) {
                return move_window(id, y);
            }
            let go = ex(id, |e| {
                let go = (e.shown_y - y).abs() > 0.5;
                if go {
                    e.shown_y = y;
                    e.sent = Some((y, Instant::now()));
                }
                go
            });
            if go {
                sc.scroll_to_offset(px((y - base_of(id) as f64 * g.rh() as f64) as f32), false);
            }
        });
    });
}

/// A list row: item `at.index()`'s row.
fn list_row(id: PaneId, at: Position, base: Signal<usize>) -> AnyElement {
    let item = computed(move || {
        let i = base.get() + at.index();
        (i < matches(id)).then_some(i)
    });
    view()
        .relative()
        .w_full()
        .h(px(ROW_H))
        .pointer_events(PointerEvents::None)
        .child(item_view(id, item, false))
        .into_element()
}

/// A grid row: the tiles of row `at.index()`, as many as fit across.
fn tile_row(id: PaneId, at: Position, base: Signal<usize>) -> AnyElement {
    let per = computed(move || geom(id).per());
    view()
        .relative()
        .w_full()
        .h(move || px(geom(id).rh()))
        .pointer_events(PointerEvents::BoxNone)
        .child(dynamic(move || {
            let n = per.get();
            let mut v = view().absolute().inset(px(0.0)).pointer_events(PointerEvents::BoxNone);
            for c in 0..n {
                let item = computed(move || {
                    let i = (base.get() + at.index()) * n + c;
                    (i < matches(id)).then_some(i)
                });
                v = v.child(item_view(id, item, true));
            }
            v
        }))
        .into_element()
}

/// Item `item`'s row or tile, in its list row.
fn item_view(id: PaneId, item: Memo<Option<usize>>, grid: bool) -> AnyElement {
    let data = computed(move || {
        gen(id); // new rows
        item.get().and_then(|i| untracked(|| search::row_shown(id, i)))
    });
    let path = move || data.with(|r| r.as_ref().map(|r| r.path.clone()).unwrap_or_default());
    // the item being renamed looks unselected, its name in the field, as in Explorer
    let renaming = move || super::rename::renaming(id).is_some_and(|p| data.with(|r| r.as_ref().is_some_and(|r| r.path == p)));
    let sel = move || item.get().is_some_and(|i| lw(id, |l| sel_has(&l.sel, i))) && !renaming();
    let hover = move || item.get().is_some_and(|i| lw(id, |l| l.hover == Some(i))) && !renaming();
    // hidden files, and files cut to the clipboard until pasted, drawn faded, as Explorer does
    let fade = move || if data.with(|r| r.as_ref().is_some_and(|r| r.hidden || is_cut(&r.path))) { 0.5_f32 } else { 1.0 };
    // its place in the row (its cell in the grid), while it slides there after a live refresh
    let at = move || {
        let i = item.get()?;
        let x = if grid { geom(id).cell_x(i % geom(id).per()).0 as f64 } else { 0.0 };
        let (dx, dy) = lag(id, &path());
        Some(((x + dx).round() as f32, dy.round() as f32))
    };
    let base = view()
        .absolute()
        .left(move || px(at().map_or(0.0, |a| a.0)))
        .top(move || px(at().map_or(0.0, |a| a.1)))
        .opacity(move || if at().is_some() { 1.0_f32 } else { 0.0 })
        .pointer_events(PointerEvents::None);
    if grid {
        tile(id, base, data, sel, hover, fade).into_element()
    } else {
        row(id, base, data, sel, hover, fade).into_element()
    }
}

/// Explorer's menu is asked for on the right button's release: its helper warmed now (`menu_warm`).
fn shell_warm() {
    std::thread::spawn(crate::shell::menu_warm);
}

/// The outline around a file that just came in (`glow`), over the box `inset` in from the row's or tile's edges, radius `rad`.
fn glow_view(id: PaneId, data: Memo<Option<Row>>, inset: (f32, f32, f32, f32), rad: f32) -> impl IntoElement {
    let gl = move || data.with(|r| r.as_ref().filter(|r| !r.head).and_then(|r| glow(id, &r.path)));
    let (l, t, r, b) = inset;
    view()
        .absolute()
        .pointer_events(PointerEvents::None)
        .left(move || px(l - gl().map_or(0.0, |g| g.1)))
        .top(move || px(t - gl().map_or(0.0, |g| g.1)))
        .right(move || px(r - gl().map_or(0.0, |g| g.1)))
        .bottom(move || px(b - gl().map_or(0.0, |g| g.1)))
        .rounded(move || px(rad + gl().map_or(0.0, |g| g.1)))
        .border(px(2.0))
        .bg(move || hex(now().accent).opacity(gl().map_or(0.0, |g| 0.10 * g.0)))
        .border_color(move || hex(now().accent).opacity(gl().map_or(0.0, |g| g.0)))
}

fn in_list(id: PaneId) -> bool {
    state::pane(id).is_some_and(|p| crate::support::list_of(&p.args.q).is_some())
}

fn is_link(name: &str) -> bool {
    matches!(crate::ext_of(name).as_deref(), Some("lnk" | "url"))
}

/// The name a row or tile shows: without its extension when View > Show file name extensions is off (`report` for
/// `report.pdf`); a folder's, a heading's whole.
fn shown_name(r: &Row) -> String {
    if row_prefs().show_ext || r.is_dir || r.head {
        r.name.clone()
    } else {
        crate::support::stem(&r.name).to_string()
    }
}

/// An item check box (View > Item check boxes), 16 points square at (`x`, `y`) in its row or tile: ticked (in the
/// accent colour) when the item is selected (`check_mark`).
fn check_view(x: impl Fn() -> f32 + 'static, y: f32, shown: impl Fn() -> bool + Copy + 'static, on: impl Fn() -> bool + Copy + 'static) -> impl IntoElement {
    view()
        .absolute()
        .left(move || px(x()))
        .top(px(y))
        .w(px(16.0))
        .h(px(16.0))
        .rounded(px(3.0))
        .border(move || px(if on() { 0.0 } else { 1.0 }))
        .bg(move || hex(if on() { now().accent } else { now().bg }))
        .border_color(c(|t| t.muted))
        .opacity(move || if shown() { 1.0_f32 } else { 0.0 })
        .child(canvas(move || if on() { super::paint::check(8.0, 8.0, 16.0 * 0.28, hex(now().bg), 1.6) } else { Painter::new() }).absolute().inset(px(0.0)))
}

// ---- files cut to the clipboard (`CUT`, `cut_changed`) --------------------------------------------------------

/// The files cut to the clipboard (here or in Explorer), lowercased: drawn faded until pasted, as Explorer does.
#[derive(Clone, Default, PartialEq)]
struct Cut(HashSet<String>);

/// Whether `path` is cut to the clipboard (tracked).
fn is_cut(path: &str) -> bool {
    global::<Cut>().with(|c| !c.0.is_empty() && c.0.contains(&path.to_lowercase()))
}

/// The clipboard looked at (with the index's poll, and after a cut or copy here): when it changed, its cut files
/// read again (the old window heard `WM_CLIPBOARDUPDATE`).
pub(crate) fn cut_poll() {
    thread_local!(static SEEN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
    let n = unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() };
    if SEEN.replace(n) == n {
        return;
    }
    let cut: HashSet<String> = crate::shell::clipboard_get().filter(|c| c.1).map(|c| c.0.iter().map(|f| f.to_lowercase()).collect()).unwrap_or_default();
    let g = global::<Cut>();
    if g.with_untracked(|c| c.0 != cut) {
        g.set(Cut(cut));
    }
}

/// A list row (`paint_list`, list): its box, its icon, its five columns.
fn row(id: PaneId, base: View, data: Memo<Option<Row>>, sel: impl Fn() -> bool + Copy + 'static, hover: impl Fn() -> bool + Copy + 'static, fade: impl Fn() -> f32 + Copy + 'static) -> impl IntoElement {
    let cw = move || lw(id, |l| l.w) - SB;
    let color = move || {
        let t = now();
        if folder_color() && data.with(|r| r.as_ref().is_some_and(|r| r.is_dir)) {
            hex(t.accent)
        } else {
            hex(t.text)
        }
    };
    // the icon: the file's own (exe/lnk) or its type's, centered in an 18 px box at the Name column's near edge
    let head = move || data.with(|r| r.as_ref().is_some_and(|r| r.head));
    let checks = move || row_prefs().checks && (sel() || hover()) && !head();
    let icon = computed(move || {
        icons::pics();
        let il = in_list(id);
        data.with(|r| {
            let r = r.as_ref().filter(|r| !r.head)?;
            let key = icons::icon_key(&r.path, r.is_dir, false, il);
            let own = icons::is_own(&r.path, &r.name, r.is_dir, il);
            let pic = if own || key != r.path { icons::own(&key).flatten() } else { None };
            Some((pic.or_else(|| icons::sys(&icons::type_key(&r.name, r.is_dir)))?, is_link(&r.name)))
        })
    });
    let icon_x = move || {
        let cs = cols(cw());
        if rtl() {
            (cs[0].1 - 18) as f32
        } else {
            cs[0].0 as f32
        }
    };
    let ty = 2.0 + ((ROW_H - 4.0 - LH) / 2.0).floor();
    let cell = move |k: usize| {
        let place = move || {
            let (a, b) = cols(cw())[k];
            match k {
                0 if rtl() => (a as f32, (b - a) as f32 - 26.0),
                0 => (a as f32 + 26.0, (b - a) as f32 - 26.0),
                _ => (a as f32, (b - a) as f32),
            }
        };
        let shown_col = move || k == 0 || {
            let (a, b) = cols(cw())[k];
            b > a
        };
        let content = move || {
            let s = data
                .with(|r| {
                    r.as_ref().filter(|r| !r.head).map(|r| match k {
                        0 => shown_name(r),
                        1 => r.dir.clone(),
                        2 => r.size_s.clone(),
                        3 => r.ty.clone(),
                        4 => r.date.clone(),
                        5 => r.created.clone(),
                        6 => r.accessed.clone(),
                        _ => r.attrs.clone(),
                    })
                })
                .unwrap_or_default();
            let tx = if k <= 1 { marked(&s, &terms(id)) } else { text(s) };
            let tx = tx.font_family(FONT).text_size(px(12.0)).line_height(nsh_core::LineHeight::Points(Points(LH))).whitespace_nowrap().truncate().w_full();
            // Size is trailing-aligned (right in LTR)
            if k == 2 {
                tx.text_right()
            } else {
                tx
            }
        };
        view()
            .absolute()
            .top(px(ty))
            .left(move || px(place().0))
            .w(move || px(place().1.max(0.0)))
            .h(px(LH))
            .overflow_hidden()
            .opacity(move || if shown_col() { fade() } else { 0.0 })
            .text_color(move || if k == 0 { color() } else { hex(now().muted) })
            .child(dynamic(content))
    };
    let mut v = base
        .h(px(ROW_H))
        .w(move || px(cw()))
        // the row's box: 2 in from top and bottom, 6 from the left
        .child(
            view()
                .absolute()
                .left(px(6.0))
                .right(px(0.0))
                .top(px(2.0))
                .bottom(px(2.0))
                .rounded(px(6.0))
                .bg(move || {
                    let t = now();
                    if sel() {
                        hex(t.sel)
                    } else if hover() {
                        hex(t.row)
                    } else {
                        hex(t.bg).opacity(0.0)
                    }
                }),
        )
        .child(glow_view(id, data, (6.0, 2.0, 0.0, 2.0), 6.0))
        .child(super::tabs_follow::cmp_view(id, data, (6.0, 2.0, 0.0, 2.0)))
        .child(
            // the check box takes the icon's place
            view().absolute().top(px(2.0)).bottom(px(2.0)).w(px(18.0)).left(move || px(icon_x())).items_center().justify_center().opacity(move || if checks() { 0.0 } else { fade() }).child(dynamic(move || {
                icon.get().map(|(pic, link)| {
                    let mut v = view().relative().child(image(pic.clone()));
                    if link {
                        if let Some((s, b)) = icons::badge(16.0, 16.0) {
                            v = v.child(image(b).absolute().left(px(0.0)).bottom(px(0.0)).w(px(s)).h(px(s)));
                        }
                    }
                    v
                })
            })),
        );
    for k in 0..NCOL {
        v = v.child(cell(k));
    }
    let check_x = move || {
        let c = cols(cw())[0];
        (if rtl() { c.1 - 17 } else { c.0 + 1 }) as f32
    };
    // Group by's heading: its name and count in the accent colour, a line to the row's end
    let title = move || data.with(|r| r.as_ref().filter(|r| r.head).map(|r| r.name.clone())).unwrap_or_default();
    let line_x = move || 16.0 + measure_text(REG, &title()).0.ceil() + 10.0;
    v.child(check_view(check_x, ((ROW_H - 16.0) / 2.0).trunc(), checks, sel))
        .child(
            view()
                .absolute()
                .top(px(ty))
                .left(px(16.0))
                .w(move || px((cw() - 40.0).max(1.0)))
                .h(px(LH))
                .overflow_hidden()
                .opacity(move || if head() { 1.0_f32 } else { 0.0 })
                .text_color(c(|t| t.accent))
                .child(dynamic(move || text(title()).font_family(FONT).text_size(px(12.0)).line_height(nsh_core::LineHeight::Points(Points(LH))).whitespace_nowrap().truncate().w_full())),
        )
        .child(
            view()
                .absolute()
                .top(px((ROW_H / 2.0).floor()))
                .h(px(1.0))
                .left(move || px(line_x()))
                .w(move || px((cw() - 16.0 - line_x()).max(0.0)))
                .bg(move || hex(now().line).opacity(if head() && line_x() < cw() - 16.0 { 1.0 } else { 0.0 })),
        )
}

/// A grid tile (`paint_list`, grid): its box, its thumbnail (or the type's jumbo icon), its two-line label.
fn tile(id: PaneId, base: View, data: Memo<Option<Row>>, sel: impl Fn() -> bool + Copy + 'static, hover: impl Fn() -> bool + Copy + 'static, fade: impl Fn() -> f32 + Copy + 'static) -> impl IntoElement {
    let g = move || geom(id);
    let tile = move || g().tile();
    let color = move || {
        let t = now();
        if folder_color() && data.with(|r| r.as_ref().is_some_and(|r| r.is_dir)) {
            hex(t.accent)
        } else {
            hex(t.text)
        }
    };
    // the thumbnail: contained in the preview box, never enlarged past its own size; until then the type's
    // jumbo icon filling the box, one with nothing that big (a 48 px .ahk icon) at its own size in the middle, as
    // Explorer draws it, not stretched into a blur
    let pic = computed(move || {
        icons::pics();
        let il = in_list(id);
        let ts = tile();
        data.with(|r| {
            let r = r.as_ref()?;
            let key = icons::icon_key(&r.path, r.is_dir, true, il);
            match super::thumbs::get(&key).flatten() {
                Some(p) => Some((p, is_link(&r.name), true, (ts, ts))),
                None => {
                    let ratio = icons::ratio();
                    let px = ((ts * ratio).round() as i32).min(256);
                    icons::jumbo(&icons::type_key(&r.name, r.is_dir), px).map(|(p, w, h)| {
                        let tp = ts * ratio;
                        let k = (tp / w as f32).min(tp / h as f32).min(ratio.max(1.0));
                        (p, false, false, ((w as f32 * k).round() / ratio, (h as f32 * k).round() / ratio))
                    })
                }
            }
        })
    });
    // tiles show the full path and details on hover (names are cut to two lines there) (`set_tip`)
    let tip_text = move || {
        data.with(|r| {
            r.as_ref().map(|r| {
                let details: Vec<&str> = [r.ty.as_str(), r.size_s.as_str(), r.date.as_str()].into_iter().filter(|s| !s.is_empty()).collect();
                format!("{}\n{}", r.path, details.join(" - "))
            })
        })
        .unwrap_or_default()
    };
    // the tile takes no pointer but for a box over its clickable one, there only to carry the tooltip (presses,
    // moves and the wheel go on to the list around it)
    base.pointer_events(PointerEvents::BoxNone)
        .w(move || px(tile() + 2.0 * G + 10.0))
        .h(move || px(g().rh()))
        // the clickable box: G in from the cell's edges
        .child(
            view()
                .absolute()
                .inset(px(G))
                .pointer_events(PointerEvents::None)
                .rounded(px(8.0))
                .border(px(1.0))
                .bg(move || {
                    let t = now();
                    if sel() {
                        hex(t.sel)
                    } else if hover() {
                        hex(t.row)
                    } else {
                        hex(t.bg).opacity(0.0)
                    }
                })
                .border_color(move || if sel() { hex(now().accent) } else { hex(now().accent).opacity(0.0) }),
        )
        .child(glow_view(id, data, (G, G, G, G), 8.0))
        .child(super::tabs_follow::cmp_view(id, data, (G, G, G, G)))
        .child(
            view()
                .absolute()
                .left(px(G + 5.0))
                .top(px(G + 5.0))
                .w(move || px(tile()))
                .h(move || px(tile()))
                .items_center()
                .justify_center()
                .opacity(fade)
                .child(dynamic(move || {
                    pic.get().map(|(p, link, thumb, (dw, dh))| {
                        let ts = tile();
                        let img = image(p.clone()).object_fit(if thumb { ResizeMode::ScaleDown } else { ResizeMode::Contain });
                        let mut v = view().relative();
                        v = if thumb { v.max_w(px(ts)).max_h(px(ts)).child(img.max_w(px(ts)).max_h(px(ts))) } else { v.w(px(dw)).h(px(dh)).child(img.w(px(dw)).h(px(dh))) };
                        if link {
                            if let Some((s, b)) = icons::badge(ts, ts) {
                                v = v.child(image(b).absolute().left(px(0.0)).bottom(px(0.0)).w(px(s)).h(px(s)));
                            }
                        }
                        v
                    })
                })),
        )
        .child(
            view()
                .absolute()
                .left(px(G + 5.0))
                .top(move || px(G + 5.0 + tile() + 6.0))
                .w(move || px(tile()))
                .h(px(2.0 * LH))
                .overflow_hidden()
                .opacity(fade)
                .text_color(color)
                .child(dynamic(move || {
                    let s = data.with(|r| r.as_ref().map(shown_name)).unwrap_or_default();
                    marked(&s, &terms(id))
                        .font_family(FONT)
                        .text_size(px(12.0))
                        .line_height(nsh_core::LineHeight::Points(Points(LH)))
                        .whitespace_normal()
                        .text_center()
                        .number_of_lines(2)
                        .w_full()
                })),
        )
        .child(check_view(|| G + 4.0, G + 4.0, move || row_prefs().checks && (sel() || hover()), sel))
        .child(
            view()
                .absolute()
                .inset(px(G))
                .pointer_events(move || if data.with(|r| r.is_some()) { PointerEvents::Auto } else { PointerEvents::None })
                .tooltip(dynamic(move || tip(tip_text())).into_element()),
        )
}

/// The selection band and the autoscroll anchor, over the items.
fn overlay(id: PaneId) -> impl IntoElement {
    let band = move || look(id, |l| l.band);
    let auto = move || look(id, |l| l.auto);
    view()
        .absolute()
        .inset(px(0.0))
        .pointer_events(PointerEvents::None)
        .child(
            view()
                .absolute()
                .left(move || px(band().map_or(0.0, |r| r.x)))
                .top(move || px(band().map_or(0.0, |r| r.y)))
                .w(move || px(band().map_or(0.0, |r| r.w)))
                .h(move || px(band().map_or(0.0, |r| r.h)))
                .rounded(px(2.0))
                .border(px(1.0))
                .bg(move || hex(now().accent).opacity(0.18))
                .border_color(c(|t| t.accent))
                .opacity(move || if band().is_some() { 1.0_f32 } else { 0.0 }),
        )
        .child(
            view()
                .absolute()
                .left(move || px(auto().map_or(-100.0, |a| a.0 - 13.0)))
                .top(move || px(auto().map_or(-100.0, |a| a.1 - 13.0)))
                .w(px(26.0))
                .h(px(26.0))
                .rounded(px(13.0))
                .border(px(1.0))
                .bg(move || hex(now().card).opacity(0.95))
                .border_color(c(|t| t.muted))
                .opacity(move || if auto().is_some() { 1.0_f32 } else { 0.0 })
                .child(canvas(move || super::paint::chevron(13.0, 8.0, 4.0, false, hex(now().text), 1.5)).absolute().inset(px(0.0)))
                .child(canvas(move || super::paint::chevron(13.0, 18.0, 4.0, true, hex(now().text), 1.5)).absolute().inset(px(0.0))),
        )
}

fn scrollbar(id: PaneId) -> impl IntoElement {
    // `sb_thumb`: proportional, at least 24 tall; 4 wide, 8 while pointed at or dragged (inset 2 from the edge
    // and the thumb's ends), over a faint track then
    let thumb = move || {
        let g = geom(id);
        sb_thumb(&g, lw(id, |l| l.y))
    };
    let wide = move || lw(id, |l| l.sb_hot || l.sb_drag.is_some());
    let alpha = move || if lw(id, |l| l.sb_drag.is_some()) { 0.9 } else if wide() { 0.7 } else { 0.45 };
    view()
        .absolute()
        .top(px(0.0))
        .bottom(px(0.0))
        .right(px(0.0))
        .w(px(SB))
        .pointer_events(PointerEvents::None)
        .bg(move || hex(now().text).opacity(if wide() && thumb().is_some() { 0.04 } else { 0.0 }))
        .child(
            view()
                .absolute()
                .right(px(2.0))
                .w(move || px(if wide() { 8.0 } else { 4.0 }))
                .top(move || px(thumb().map_or(0.0, |t| t.0) + 2.0))
                .h(move || px(thumb().map_or(0.0, |t| (t.1 - 4.0).max(0.0))))
                .rounded(move || px(if wide() { 4.0 } else { 2.0 }))
                .bg(move || hex(now().muted).opacity(if thumb().is_some() { alpha() } else { 0.0 })),
        )
}

// ---- keys ---------------------------------------------------------------------------------------------------

/// The list's moving keys (`Ui::key`'s arrows, PgUp/PgDn, Home/End, Enter), routed here by `keys.rs`.
pub(crate) fn key(id: PaneId, e: &KeyEvent) {
    let shift = e.modifiers.shift;
    let g = geom_untracked(id);
    let l = list_untracked(id);
    let i = l.focus.unwrap_or(0) as isize;
    let none = l.focus.is_none();
    let cols = g.ncols() as isize;
    let page = ((g.h / g.rh()) as isize).max(1) * cols;
    match e.key.as_str() {
        "ArrowDown" => move_to(id, if none { 0 } else { i + cols }, shift),
        "ArrowUp" => move_to(id, if none { 0 } else { i - cols }, shift),
        "ArrowRight" if g.grid => move_to(id, i + 1, shift),
        "ArrowLeft" if g.grid => move_to(id, i - 1, shift),
        "PageDown" => move_to(id, i + page, shift),
        "PageUp" => move_to(id, i - page, shift),
        "Home" => move_to(id, 0, shift),
        "End" => move_to(id, g.matches as isize - 1, shift),
        "Enter" => {
            if l.sel.is_empty() && g.matches > 0 {
                let i = (i as usize).min(g.matches - 1);
                set_sel(id, vec![(i, i)], Some(i), Some(Some(i)));
            }
            if let Some(win) = win_of(id) {
                actions::act(win, if e.modifiers.ctrl { Act::Reveal } else { Act::Open });
            }
        }
        "Escape" => {
            if ex(id, |x| x.auto.is_some()) {
                stop_auto(id);
            } else {
                set_sel(id, Vec::new(), None, Some(None));
            }
        }
        _ => {}
    }
}

/// A key no window binding took, with the list focused (`WM_CHAR` on the list): a character typed selects the next
/// item whose name starts so, as in Explorer (`jump`); with Search > Type in the list to search, it goes to the
/// search box instead: a list like Home is replaced (it takes no words), a folder listing gets the word after a
/// space (narrowing that folder), anything else gets it at the end.
fn typed(id: PaneId, e: &KeyEvent) {
    let m = e.modifiers;
    let k = e.key.as_str();
    // (AltGr's characters are typed: `\`, `@`, `|` on many layouts)
    if (m.ctrl || m.alt) && !m.alt_graph || m.cmd || k.chars().count() != 1 || k.chars().next().is_some_and(|c| c.is_control()) {
        return;
    }
    if !state::store().with_untracked(|s| s.prefs.type_search) {
        if let Some(c) = k.chars().next() {
            jump(id, c);
        }
        return;
    }
    let Some(win) = win_of(id) else { return };
    let q = state::pane_untracked(id).map(|p| p.args.q).unwrap_or_default();
    let q = if crate::support::list_of(&q).is_some() {
        k.to_string()
    } else if search::listed_dir(&q).is_some() && q.ends_with('"') {
        format!("{q} {k}")
    } else {
        format!("{q}{k}")
    };
    search::set_query(id, &q);
    super::keys::focus_search(win);
}

