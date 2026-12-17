//! The address in the search box (`native.rs` 1.4: `crumbs`, `lay_crumbs`, `set_box`, `box_q`, `raw_box`,
//! `cook_box`, `crumb_popup`, `crumb_menu`, `folded_menu`, `crumb_go`): the folder the box searches in (a leading
//! `child:"D"` / `descendant:"D"`) shown as its path's parts left of the words (Explorer's breadcrumb bar), This
//! PC first. A part pressed goes there (a square press, full height, fading once let go); the › after it lists its
//! subfolders (This PC's: the drives), the leading `…` the parts folded away for room; while one of those menus is
//! open, pointing at another part switches to its menu. Files dropped onto a part go into that folder (`drop.rs`).
//!
//! Ctrl+L, F4, Ctrl+A with a folder listed, or a double-click in the empty box turn the address into text (a
//! folder's plain path, all selected): Enter goes to the folder typed (other words are searched for), Esc or
//! leaving the box shows the parts again. Typing words over the path (no `\`, `/` or drive) searches everywhere as
//! typed. Right-to-left languages get the whole query as text, as before.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use nsh_core::prelude::*;

use super::menu::{self, At, Item, Opts};
use super::metrics::{label, width, BOX_H};
use super::paint;
use super::search;
use super::state::{self, PaneId, WinId};
use super::theme::{hex, mix, now};

/// The address's first part, before a drive's path: This PC (its list's word).
pub(crate) const PC: &str = "pc:";
/// How long a part's press takes to fade once let go, in milliseconds (`PRESS_FADE`).
const PRESS_FADE: f64 = 180.0;
/// A part's room around its name, and the › after it.
const PART_PAD: f32 = 10.0;
const CHEV_W: f32 = 16.0;

// ---- the query and its folder -------------------------------------------------------------------------------

/// A query's leading folder (`child:"D"` or `descendant:"D"`), and the rest.
pub(crate) fn split_scope(q: &str) -> (&str, &str) {
    let t = q.trim_start();
    for p in ["child:\"", "descendant:\""] {
        if let Some(k) = t.strip_prefix(p).and_then(|r| r.find('"')) {
            let end = p.len() + k + 1;
            return (&t[..end], t[end..].trim_start());
        }
    }
    ("", q)
}

/// What the box searches for: its folder, then the words typed after it.
fn box_q(scope: &str, words: &str) -> String {
    match (scope.is_empty(), words.trim().is_empty()) {
        (true, _) => words.to_string(),
        (false, true) => scope.to_string(),
        (false, false) => format!("{scope} {}", words.trim_start()),
    }
}

/// A path part's name: the folder's, a drive's letter (`C:`), a share's `\\server\share`.
pub(crate) fn crumb_label(d: &str) -> String {
    if d == PC {
        return crate::i18n::t("side.this_pc").into();
    }
    let d = d.trim_end_matches('\\');
    match d.strip_prefix(r"\\") {
        Some(s) if s.matches('\\').count() <= 1 => d.to_string(),
        _ => d.rsplit('\\').next().unwrap_or(d).to_string(),
    }
}

/// The folders on the way to a scope's folder, from its drive (or share), This PC first for a drive.
fn crumb_dirs(scope: &str) -> Vec<String> {
    let Some(d) = search::listed_dir(scope) else { return Vec::new() };
    let unc = d.starts_with(r"\\");
    let parts: Vec<&str> = d.trim_end_matches('\\').split('\\').collect();
    let from = if unc { 4 } else { 1 }; // \\server\share, or C:
    let dirs = (from.min(parts.len())..=parts.len()).map(|k| parts[..k].join("\\") + if k == 1 && !unc { "\\" } else { "" });
    (!unc).then(|| PC.to_string()).into_iter().chain(dirs).collect()
}

/// A path part: its box's left and width (in the search box, its border included), the › after it (0 wide for
/// the leading `…`), its folder ("" for the `…`).
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Crumb {
    pub x: f32,
    pub w: f32,
    pub cw: f32,
    pub dir: String,
}

/// Each part of `scope`'s path in a search box `box_w` wide. When they'd leave the words too little room, the
/// leading ones fold into a first `…` part that lists them.
fn lay(scope: &str, box_w: f32, measure: impl Fn(&str) -> f32) -> Vec<Crumb> {
    let dirs = crumb_dirs(scope);
    if dirs.is_empty() {
        return Vec::new();
    }
    let ws: Vec<f32> = dirs.iter().map(|d| measure(&crumb_label(d)) + PART_PAD).collect();
    let ell = measure("…") + PART_PAD;
    let room = box_w - BOX_H - 160.0; // the copy button, and the words
    let fits = |k: usize| (if k > 0 { ell } else { 0.0 }) + ws[k..].iter().map(|w| w + CHEV_W).sum::<f32>() <= room;
    let first = (0..dirs.len()).find(|&k| fits(k)).unwrap_or(dirs.len() - 1);
    let mut x = 3.0;
    let mut out = Vec::new();
    if first > 0 {
        out.push(Crumb { x, w: ell, cw: 0.0, dir: String::new() });
        x += ell;
    }
    for (d, w) in dirs.into_iter().zip(ws).skip(first) {
        out.push(Crumb { x, w, cw: CHEV_W, dir: d });
        x += w + CHEV_W;
    }
    out
}

// ---- per window: the address as text, the part pointed at, pressed, open ------------------------------------

/// The address shown as text (`raw_box`): in pane `pane` while it searches `q`; what was there before, whether
/// it's a folder's plain path (else the whole query), the text now.
#[derive(Clone, PartialEq)]
struct Raw {
    pane: PaneId,
    q: String,
    before: String,
    path: bool,
    text: String,
}
#[derive(Clone, Default, PartialEq)]
struct Raws(HashMap<WinId, Raw>);
/// The part pointed at (or with `true`, the › after it), per window; the menu open (its part).
#[derive(Clone, Default, PartialEq)]
struct Hot(HashMap<WinId, (usize, bool)>, HashMap<WinId, usize>);
/// The part pressed (its folder): still held, or let go at (ms, `state::now_ms`); `tick` moves its fade on.
#[derive(Clone, Default, PartialEq)]
struct Press(HashMap<WinId, (String, bool, u64)>, u64);
/// The copy button says "Copied" for a moment.
#[derive(Clone, Default, PartialEq)]
struct Copied(HashMap<WinId, u64>);

thread_local! {
    /// What was typed in each window's box and the query it made: shown as typed while the pane still searches it
    /// (the box's words aren't the query's: a space typed at the end, before the words).
    static TYPED: RefCell<HashMap<WinId, (PaneId, String, String)>> = RefCell::new(HashMap::new());
    /// Each window's parts' menu anchors (the › after a part, the `…` part itself).
    static ANCHORS: RefCell<HashMap<WinId, Vec<ElementRef>>> = RefCell::new(HashMap::new());
}

fn raw_now(win: WinId) -> Option<Raw> {
    let p = state::focus_untracked(win)?;
    let q = state::pane_untracked(p)?.args.q;
    global::<Raws>().with_untracked(|r| r.0.get(&win).filter(|r| r.pane == p && r.q == q).cloned())
}

/// The address as text in window `win` (tracked).
fn raw(win: WinId) -> Option<Raw> {
    let p = state::focus_of(win)?;
    let q = state::pane(p)?.args.q;
    global::<Raws>().with(|r| r.0.get(&win).filter(|r| r.pane == p && r.q == q).cloned())
}

fn set_raw(win: WinId, r: Option<Raw>) {
    global::<Raws>().update(|m| match r {
        Some(r) => _ = m.0.insert(win, r),
        None => _ = m.0.remove(&win),
    });
}

/// The focused pane's query in window `win` (tracked).
fn query(win: WinId) -> String {
    state::focus_of(win).and_then(state::pane).map(|p| p.args.q).unwrap_or_default()
}

/// What window `win`'s box shows (tracked): the address as text, else the words after the folder (all of a
/// right-to-left language's query), as typed while they make the query searched.
pub(crate) fn shown(win: WinId) -> String {
    if let Some(r) = raw(win) {
        return r.text;
    }
    let q = query(win);
    let p = state::focus_untracked(win);
    if let Some(t) = TYPED.with(|t| t.borrow().get(&win).filter(|t| Some(t.0) == p && t.1 == q).map(|t| t.2.clone())) {
        return t;
    }
    if crate::i18n::rtl() {
        return q;
    }
    split_scope(&q).1.to_string()
}

/// What window `win`'s box shows now (untracked: the keys' selection is in it).
pub(crate) fn box_text(win: WinId) -> String {
    untracked(|| shown(win))
}

/// The folder part of the focused pane's query, shown as parts (tracked); none while the address is text.
fn scope(win: WinId) -> String {
    if crate::i18n::rtl() || raw(win).is_some() {
        return String::new();
    }
    split_scope(&query(win)).0.to_string()
}

/// The parts in window `win`'s search box, `box_w` wide (tracked).
pub(crate) fn crumbs(win: WinId, box_w: f32) -> Vec<Crumb> {
    lay(&scope(win), box_w, width)
}

/// The text typed in window `win`'s box (`on_change`).
pub(crate) fn typed(win: WinId, v: &str) {
    let Some(p) = state::focus_untracked(win) else { return };
    if let Some(mut r) = raw_now(win) {
        r.text = v.to_string();
        if r.path {
            let t = v.trim().trim_matches('"');
            if t.is_empty() || t.contains(['\\', '/']) || t.as_bytes().get(1) == Some(&b':') {
                return set_raw(win, Some(r)); // a path being edited: gone to on Enter (`cook`)
            }
            // the path typed over with words: searched for everywhere (All), as typed
            set_raw(win, None);
        } else {
            // the whole query as text: searched as typed, still text until Enter, Esc or leaving the box
            r.q = v.to_string();
            set_raw(win, Some(r));
        }
        TYPED.with(|t| t.borrow_mut().insert(win, (p, v.to_string(), v.to_string())));
        return search::set_query(p, v);
    }
    let q = state::pane_untracked(p).map(|p| p.args.q).unwrap_or_default();
    let q = if crate::i18n::rtl() { v.to_string() } else { box_q(split_scope(&q).0, v) };
    TYPED.with(|t| t.borrow_mut().insert(win, (p, q.clone(), v.to_string())));
    search::set_query(p, &q);
}

/// Whether window `win` lists a folder shown as parts (untracked).
pub(crate) fn has_parts(win: WinId) -> bool {
    untracked(|| !scope(win).is_empty())
}

/// Ctrl+L / F4 / Ctrl+A or a double-click in the empty box with a folder listed: the address as text, all
/// selected, to copy, edit or paste over: a folder's plain path, else the whole query (`raw_box`).
pub(crate) fn raw_box(win: WinId) {
    let Some(p) = state::focus_untracked(win) else { return };
    let q = state::pane_untracked(p).map(|p| p.args.q).unwrap_or_default();
    let path = search::listed_dir(&q).filter(|_| split_scope(&q).1.trim().is_empty());
    let text = path.clone().unwrap_or_else(|| q.clone());
    set_raw(win, Some(Raw { pane: p, q: q.clone(), before: q, path: path.is_some(), text }));
    super::keys::focus_search(win);
    // once the box has the new text
    spawn(async move {
        for _ in 0..2 {
            next_frame().await;
        }
        super::keys::find(win);
    });
}

/// The text back to the parts (`cook_box`). A path shown: with `go` (Enter) the folder typed is gone to, other
/// words are searched for; without, it's put back as it was. True when that took the key.
pub(crate) fn cook(win: WinId, go: bool) -> bool {
    let Some(r) = raw_now(win) else { return false };
    set_raw(win, None);
    if !r.path {
        return false; // the query was searched as typed already
    }
    if !go {
        return true;
    }
    let typed = r.text.trim().trim_matches('"');
    if !typed.is_empty() && std::path::Path::new(typed).is_dir() {
        if !search::listed_dir(&r.before).is_some_and(|d| d.trim_end_matches('\\').eq_ignore_ascii_case(typed.trim_end_matches('\\'))) {
            search::browse_to(r.pane, typed);
        }
    } else {
        TYPED.with(|t| t.borrow_mut().insert(win, (r.pane, r.text.clone(), r.text.clone())));
        search::set_query(r.pane, &r.text);
        search::run(r.pane, 0, false);
    }
    true
}

/// The address as text is over once the pane goes somewhere else (`set_box`): made in the search box.
pub(crate) fn follow(win: WinId) {
    effect(move || {
        let p = state::focus_of(win);
        let q = query(win);
        if global::<Raws>().with_untracked(|r| r.0.get(&win).is_some_and(|r| Some(r.pane) != p || r.q != q)) {
            set_raw(win, None);
        }
    });
}

/// A part clicked (or picked from the `…` part's menu): its folder, or This PC.
fn go(win: WinId, d: &str) {
    let Some(p) = state::focus_untracked(win) else { return };
    match d == PC {
        true => search::go(p, PC),
        false => search::browse_to(p, d),
    }
}

// ---- pointing, pressing, dropping ---------------------------------------------------------------------------

fn set_hot(win: WinId, h: Option<(usize, bool)>) {
    let s = global::<Hot>();
    if s.with_untracked(|x| x.0.get(&win).copied()) != h {
        s.update(|x| match h {
            Some(h) => _ = x.0.insert(win, h),
            None => _ = x.0.remove(&win),
        });
    }
}

/// Files dragged over part `k` of window `win` (lit as pointed at), or off the parts (`drop.rs`).
pub(crate) fn drop_hot(win: WinId, k: Option<usize>) {
    set_hot(win, k.map(|k| (k, false)));
}

/// The part of window `win` at window point (x, y): its index, whether on the › after it, its folder.
fn at(win: WinId, x: f32, y: f32) -> Option<(usize, bool, String)> {
    let b = super::chrome::search_rect(win)?;
    if !b.contains(x, y) {
        return None;
    }
    let (x, y) = (x - b.x, y - b.y);
    if !(1.0..BOX_H - 1.0).contains(&y) {
        return None;
    }
    untracked(|| crumbs(win, b.w)).into_iter().enumerate().find_map(|(k, c)| match x {
        x if (c.x..c.x + c.w).contains(&x) => Some((k, false, c.dir)),
        x if (c.x + c.w..c.x + c.w + c.cw).contains(&x) => Some((k, true, c.dir)),
        _ => None,
    })
}

/// A drop at window point (x, y) of window `win` onto a part's folder: the part and its folder (not This PC's,
/// not the `…`).
pub(crate) fn drop_at(win: WinId, x: f32, y: f32) -> Option<(usize, String)> {
    at(win, x, y).filter(|c| !c.2.is_empty() && c.2 != PC).map(|c| (c.0, c.2))
}

/// A press let go (`on_mouse_up` anywhere in window `win`) outside the box: the address as text gives way to its
/// parts again (`dispatch`).
pub(crate) fn clicked(win: WinId, x: f32, y: f32) {
    if super::chrome::search_rect(win).is_some_and(|b| !b.contains(x, y)) && raw_now(win).is_some() {
        cook(win, false);
    }
}

/// How pressed part `dir` of window `win` looks (tracked): 1 held, easing to 0 once let go.
fn pressed(win: WinId, dir: &str) -> f32 {
    global::<Press>().with(|p| match p.0.get(&win) {
        Some((d, true, _)) if d == dir => 1.0,
        Some((d, false, at)) if d == dir => (1.0 - (state::now_ms().saturating_sub(*at)) as f64 / PRESS_FADE).max(0.0) as f32,
        _ => 0.0,
    })
}

fn press(win: WinId, dir: &str, held: bool) {
    let at = state::now_ms();
    global::<Press>().update(|p| _ = p.0.insert(win, (dir.to_string(), held, at)));
    if held {
        return;
    }
    // the fade: a frame at a time, one more past its end to clear it
    spawn(async move {
        loop {
            next_frame().await;
            let done = state::now_ms().saturating_sub(at) as f64 > PRESS_FADE + 50.0;
            global::<Press>().update(|p| {
                p.1 += 1;
                if done && p.0.get(&win).is_some_and(|x| !x.1 && x.2 == at) {
                    p.0.remove(&win);
                }
            });
            if done {
                break;
            }
        }
    });
}

// ---- the menus ----------------------------------------------------------------------------------------------

/// The drives This PC lists, as (name, root).
fn drive_roots() -> Vec<(String, String)> {
    super::side_data::drives().into_iter().map(|d| (d.label, d.target)).collect()
}

/// The folders in `dir` (This PC's: the drives), as (name, folder), by name.
fn subfolders(win: WinId, dir: &str) -> Vec<(String, String)> {
    use std::os::windows::fs::MetadataExt;
    if dir == PC {
        return drive_roots();
    }
    let hidden = state::focus_untracked(win).and_then(state::pane_untracked).is_some_and(|p| p.args.hidden);
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.metadata().is_ok_and(|m| m.is_dir() && (hidden || m.file_attributes() & 0x2 == 0)))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_by_cached_key(|n| crate::application::index::NameKey(n.to_lowercase()));
    names.into_iter().map(|n| (format!("{}\\{n}", dir.trim_end_matches('\\')), n)).map(|(d, n)| (n, d)).collect()
}

/// Part `k`'s menu (`crumb_popup`): the folders in it, or the `…` part's: those folded into it, nearest first.
/// While it's open, pointing at another part switches to that one's menu, as the menu bar does.
fn open(win: WinId, k: usize) {
    let box_w = super::chrome::search_rect(win).map_or(0.0, |b| b.w);
    let cs = untracked(|| crumbs(win, box_w));
    let (Some(c), Some(anchor)) = (cs.get(k), ANCHORS.with(|a| a.borrow().get(&win).and_then(|v| v.get(k).copied()))) else { return };
    let (items, find): (Vec<Item>, bool) = if c.dir.is_empty() {
        let all = crumb_dirs(&untracked(|| scope(win)));
        let folded: Vec<String> = all[..(all.len() + 1).saturating_sub(cs.len()).min(all.len())].iter().rev().cloned().collect();
        (folded.into_iter().map(|d| Item::new(crumb_label(&d), move || go(win, &d))).collect(), false)
    } else {
        let subs = subfolders(win, &c.dir);
        let n = subs.len();
        (subs.into_iter().map(|(name, d)| Item::new(name, move || go(win, &d))).collect(), n > 15)
    };
    if items.is_empty() {
        return menu::close(None);
    }
    global::<Hot>().update(|h| _ = h.1.insert(win, k)); // the open one stays lit
    let over: Rc<dyn Fn(f32, f32)> = Rc::new(move |x, y| {
        if let Some((j, _, _)) = at(win, x, y) {
            if j != k {
                open(win, j);
            }
        }
    });
    let done = Box::new(move || {
        if global::<Hot>().with_untracked(|h| h.1.get(&win) == Some(&k)) {
            global::<Hot>().update(|h| _ = h.1.remove(&win));
        }
    });
    menu::show(win, At::Under(anchor, 0.0), items, Opts { find, over: Some(over), done: Some(done), ..Default::default() });
    global::<Hot>().update(|h| _ = h.1.insert(win, k));
}

// ---- drawing ------------------------------------------------------------------------------------------------

/// Window `win`'s parts, in its search box (its border-inset coordinates), `box_w` its width now.
pub(crate) fn parts(win: WinId, box_w: Memo<f32>) -> impl IntoElement {
    let cs = computed(move || crumbs(win, box_w.get()));
    let h = BOX_H - 2.0;
    dynamic(move || {
        let cs = cs.get();
        let refs: Vec<ElementRef> = cs.iter().map(|_| element_ref()).collect();
        ANCHORS.with(|a| a.borrow_mut().insert(win, refs.clone()));
        let mut out: Vec<AnyElement> = Vec::new();
        for (k, c) in cs.into_iter().enumerate() {
            let dir = c.dir.clone();
            let folded = dir.is_empty();
            let lit = move |chev: bool| global::<Hot>().with(|h| h.0.get(&win) == Some(&(k, chev)) || (h.1.get(&win) == Some(&k) && chev != folded));
            let d = dir.clone();
            let fill = move || {
                let t = now();
                let hot = lit(false);
                let p = if folded { 0.0 } else { pressed(win, &d) };
                if p > 0.0 {
                    hex(mix(if hot { t.hl } else { t.bg }, mix(t.hl, t.text, 0.14), p as f64))
                } else {
                    hex(t.hl).opacity(if hot { 1.0 } else { 0.0 })
                }
            };
            let name = SharedString::from(if folded { "…".to_string() } else { crumb_label(&dir) });
            let mut part = view()
                .absolute()
                .left(px(c.x - 1.0))
                .top(px(0.0))
                .w(px(c.w))
                .h(px(h))
                .items_center()
                .justify_center()
                .bg(fill)
                .on_mouse_enter(move |_: &MouseEvent| set_hot(win, Some((k, false))))
                .on_mouse_leave(move |_: &MouseEvent| set_hot(win, None))
                .child(label(name).text_color(move || hex(now().text)));
            if folded {
                part = part.element_ref(&refs[k]).on_press_down(move |_: &PressEvent| open(win, k));
            } else {
                let (d1, d2, d3) = (dir.clone(), dir.clone(), dir.clone());
                part = part
                    .on_press_down(move |_: &PressEvent| press(win, &d1, true))
                    .on_press_up(move |_: &PressEvent| press(win, &d2, false))
                    .on_press(move |_: &PressEvent| go(win, &d3));
            }
            out.push(part.into_element());
            if c.cw > 0.0 {
                let cw = c.cw;
                out.push(
                    view()
                        .element_ref(&refs[k])
                        .absolute()
                        .left(px(c.x + c.w - 1.0))
                        .top(px(0.0))
                        .w(px(cw))
                        .h(px(h))
                        .bg(move || hex(now().hl).opacity(if lit(true) { 1.0 } else { 0.0 }))
                        .on_mouse_enter(move |_: &MouseEvent| set_hot(win, Some((k, true))))
                        .on_mouse_leave(move |_: &MouseEvent| set_hot(win, None))
                        .on_press_down(move |_: &PressEvent| open(win, k))
                        .child(
                            canvas(move || {
                                let (cx, cy, s) = (cw / 2.0, h / 2.0, 4.0);
                                paint::strokes(&[&[(cx - s / 2.0, cy - s), (cx + s / 2.0, cy), (cx - s / 2.0, cy + s)]], hex(now().muted), 1.4)
                            })
                            .absolute()
                            .inset(px(0.0))
                            .pointer_events(PointerEvents::None),
                        )
                        .into_element(),
                );
            }
        }
        out
    })
}

/// Where the box's words start (its border-inset coordinates): right of the parts, else 8 in.
pub(crate) fn text_left(win: WinId, box_w: f32) -> f32 {
    crumbs(win, box_w).last().map_or(8.0, |c| c.x + c.w + c.cw + 4.0) - 1.0
}

// ---- the copy button's "Copied" -----------------------------------------------------------------------------

/// The copy button says "Copied" in window `win` (tracked).
pub(crate) fn copied(win: WinId) -> bool {
    global::<Copied>().with(|c| c.0.contains_key(&win))
}

/// The path was copied: "Copied" for 1.2 s (`T_COPIED`).
pub(crate) fn note_copied(win: WinId) {
    let at = state::now_ms();
    global::<Copied>().update(|c| _ = c.0.insert(win, at));
    spawn(async move {
        timer(std::time::Duration::from_millis(1200)).await;
        if global::<Copied>().with_untracked(|c| c.0.get(&win) == Some(&at)) {
            global::<Copied>().update(|c| _ = c.0.remove(&win));
        }
    });
}

/// The copy button's width: its icon's square, or wide enough for "Copied" just after a click (`copy_box`).
pub(crate) fn copy_w(win: WinId) -> f32 {
    let cs = BOX_H - 6.0;
    if copied(win) {
        (width(crate::i18n::t("history.copied")) + 14.0).max(cs)
    } else {
        cs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_splits_into_its_folder_and_its_words() {
        assert_eq!(split_scope(r#"child:"C:\x y" report 2024"#), (r#"child:"C:\x y""#, "report 2024"));
        assert_eq!(split_scope(r#"descendant:"\\nas\p""#), (r#"descendant:"\\nas\p""#, ""));
        assert_eq!(split_scope(r#"dupe: descendant:"C:\x""#), ("", r#"dupe: descendant:"C:\x""#));
        assert_eq!(split_scope("report"), ("", "report"));
        assert_eq!(box_q(r#"child:"C:\x""#, "  a "), r#"child:"C:\x" a "#);
        assert_eq!(box_q(r#"child:"C:\x""#, " "), r#"child:"C:\x""#);
        assert_eq!(box_q("", " a"), " a");
    }

    #[test]
    fn a_path_part_is_named_as_explorer_names_it() {
        assert_eq!(crumb_label(r"C:\"), "C:");
        assert_eq!(crumb_label(r"C:\Users\frenc"), "frenc");
        assert_eq!(crumb_label(r"\\nas\photos"), r"\\nas\photos");
        assert_eq!(crumb_label(r"\\nas\photos\2024"), "2024");
    }

    #[test]
    fn the_parts_run_from_this_pc_and_fold_into_a_first_part_when_short_of_room() {
        assert_eq!(crumb_dirs(r#"child:"C:\Users\x""#), [PC, r"C:\", r"C:\Users", r"C:\Users\x"]);
        assert_eq!(crumb_dirs(r#"child:"C:""#), [PC, r"C:\"]);
        assert_eq!(crumb_dirs(r#"descendant:"\\nas\p\2024""#), [r"\\nas\p", r"\\nas\p\2024"]);
        assert!(crumb_dirs("report").is_empty());
        // 10 a letter: every part is 10 + its name, 16 for its ›
        let m = |s: &str| 10.0 * s.chars().count() as f32;
        let all = lay(r#"child:"C:\ab""#, 1000.0, m);
        assert_eq!(all.iter().map(|c| (c.x, c.w)).collect::<Vec<_>>(), [(3.0, 10.0 * crumb_label(PC).chars().count() as f32 + 10.0), (all[1].x, 30.0), (all[2].x, 30.0)]);
        assert_eq!(all[2].x, all[1].x + 30.0 + 16.0);
        // room for the last one only (BOX_H + 160 kept): the others behind a `…`
        let few = lay(r#"child:"C:\ab""#, BOX_H + 160.0 + 20.0 + 46.0, m);
        assert_eq!(few.iter().map(|c| c.dir.as_str()).collect::<Vec<_>>(), ["", r"C:\ab"]);
        assert_eq!(few[0].cw, 0.0);
    }
}
