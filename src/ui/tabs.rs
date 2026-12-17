//! Tabs, split panes and windows (`native.rs`: `Tab`, `Node`, `switch_tab`, `new_tab`, `open_tab`, `close_tab_at`,
//! `close_pane`, `bury`, `split_here`, `activate`, `layout_at`, `step_ui`; `native_tabs.rs`: the tab operations,
//! groups, sleeping tabs, closed tabs, split tabs).
//!
//! The model lives in the store (`state::Win`); what only animates or follows the pointer (tabs sliding, closing
//! tabs folding away, the landing zone, the gap's grip, the card) lives here in [`Fx`], per window, so that a frame
//! of animation repaints the strip and the panes' band, not everything that reads the store.
//!
//! Other modules: `tabs_strip` (the strip: its flow, faces, painting, hover card, Ctrl+Tab switcher),
//! `tabs_drag` (dragging tabs and panes, docking, the gaps, the captions), `tabs_menu` (the tab menus and what
//! they do), `session` (session.json, workspaces, startup), `windows` (Mosaic windows, placement, full screen).

use std::collections::HashMap;
use std::time::Instant;

use nsh_core::prelude::*;

use super::state::{self, Dock, Node, NodeSpec, Pane, PaneId, PaneSpec, Prefs, Rect, Session, Store, Tab, TabSpec, Win, WinId};
use super::tabs_strip::{self as strip, Face, Flow, Item};
use super::{search, session, tabs_drag, windows};

/// A tab opening unfolds over this long, a closing one folds away over this long (s).
pub(crate) const TAB_IN: f64 = 0.22;
pub(crate) const TAB_OUT: f64 = 0.18;
/// Between split panes (a hairline in its middle).
pub(crate) const GAP: f32 = 8.0;
/// The 12 px line.
const LH: f32 = super::metrics::LH;

// ---- what the pointer is on ----------------------------------------------------------------------------------

/// What's under the pointer in the strip and the panes' band (`native.rs` `Hit`, the tab parts).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Hit {
    Tab(usize),
    TabClose(usize),
    Group(u64),
    NewTab,
    Scroll(bool),
    TabList,
    TreePane(usize, PaneId),
    Pane(PaneId),
    PaneClose(PaneId),
    Gutter(usize),
}

/// What's being dragged.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Grab {
    Tab(usize),
    Pane(PaneId),
    Group(u64),
}

/// A press that may become a drag (`on` once it has moved far enough).
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Drag {
    pub grab: Grab,
    pub x0: f32,
    pub y0: f32,
    pub on: bool,
    /// The tab on screen was lifted out: the one before it shows meanwhile.
    pub lifted: bool,
    pub to: Option<Dock>,
    /// Where the pointer is (window points).
    pub at: (f32, f32),
}

/// The landing zone: where it is (springing to `to`), how faded in, its label.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Ov {
    pub r: [f64; 4],
    pub v: [f64; 4],
    pub to: [f64; 4],
    pub a: f64,
    pub on: bool,
    pub label: String,
}

/// A closed tab folding away where it was.
#[derive(Clone, PartialEq)]
pub(crate) struct Ghost {
    pub r: Rect,
    pub face: Face,
    pub at: Instant,
}

/// A line of text typed in place (`ask`): over `r`, starting as `init`, `hint` while empty.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Ask {
    pub r: Rect,
    pub init: String,
    pub hint: String,
    pub what: AskFor,
    /// In the tab's own face (a tab's title typed over it), else a box.
    pub bare: Option<(u32, bool)>,
}
#[derive(Clone, PartialEq, Debug)]
pub(crate) enum AskFor {
    Title(u64),
    Icon(u64),
    Group(u64),
    Workspace,
    Key(&'static str),
}

/// Per window: what animates or follows the pointer.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct WinFx {
    pub hot: Option<Hit>,
    /// A split tab's name pointed at: (tab, which).
    pub seg_hot: Option<(usize, usize)>,
    /// The strip scrolled by (points).
    pub scroll: f64,
    /// Each tab's slide toward its slot: uid → (where it's drawn along the strip, speed, its slot across).
    pub slide: HashMap<u64, (f64, f64, f32)>,
    /// Each tab's slot as last laid out (by index), and the strip's clip: a change of clip puts tabs in place.
    pub slots: Vec<Rect>,
    pub clip: Rect,
    /// The + sliding after the last tab: (where it's drawn, speed).
    pub plus: Option<(f64, f64)>,
    pub ghosts: Vec<Ghost>,
    pub drag: Option<Drag>,
    /// A hole in the strip for a pane dragged there.
    pub hole: Option<usize>,
    pub ov: Option<Ov>,
    /// A gap being dragged, and where the pointer is.
    pub gut: Option<usize>,
    pub gut_to: Option<(f32, f32)>,
    pub gut_lit: (usize, f64),
    /// Panes closing: they shrink away as their neighbour takes the room.
    pub dying: Vec<PaneId>,
    /// A tab whose title is being typed over.
    pub naming: Option<usize>,
    /// The card over the window, and the tab the pointer waits on.
    pub card: Option<strip::Panel>,
    pub card_for: Option<usize>,
    pub card_seq: u64,
    pub ask: Option<Ask>,
    /// The pane focused before the last tab switch.
    pub last: Option<PaneId>,
    /// Its one tab went to another window: nothing left here to keep.
    pub merged: bool,
    /// The last press (for double clicks): where, when.
    pub click: Option<(f32, f32, Instant)>,
    /// Bumped every animation frame.
    pub frame: u64,
}

#[derive(Clone, Default, PartialEq)]
pub(crate) struct Fx(pub HashMap<WinId, WinFx>);

fn fx_sig() -> Signal<Fx> {
    global::<Fx>()
}
/// Window `win`'s effects (tracked).
pub(crate) fn fx<R>(win: WinId, f: impl FnOnce(&WinFx) -> R) -> R {
    fx_sig().with(|x| match x.0.get(&win) {
        Some(w) => f(w),
        None => f(&WinFx::default()),
    })
}
pub(crate) fn fx_untracked<R>(win: WinId, f: impl FnOnce(&WinFx) -> R) -> R {
    fx_sig().with_untracked(|x| match x.0.get(&win) {
        Some(w) => f(w),
        None => f(&WinFx::default()),
    })
}
pub(crate) fn update_fx<R>(win: WinId, f: impl FnOnce(&mut WinFx) -> R) -> R {
    let mut out = None;
    fx_sig().update(|x| out = Some(f(x.0.entry(win).or_default())));
    out.unwrap()
}

// ---- the model: operations on a window's tabs ----------------------------------------------------------------

/// Done after the store changed: searches started, panes let go of, the window closed.
#[derive(Default)]
pub(crate) struct After {
    run: Vec<PaneId>,
    dropped: Vec<PaneId>,
    close: bool,
    browse: Vec<(PaneId, String)>,
}

/// A window's tabs being changed: the window, the panes, the settings, its effects.
pub(crate) struct Cx<'a> {
    pub w: &'a mut Win,
    pub panes: &'a mut HashMap<PaneId, Pane>,
    pub prefs: &'a Prefs,
    next_pane: &'a mut PaneId,
    splits: &'a mut usize,
    pub fx: &'a mut WinFx,
    after: &'a mut After,
}

/// Change window `win`'s tabs with `f`; then what that set off (searches, panes gone) runs. None without the window.
pub(crate) fn edit<R>(win: WinId, f: impl FnOnce(&mut Cx) -> R) -> Option<R> {
    let mut fxv = fx_untracked(win, |x| x.clone());
    let before = fxv.clone();
    let mut after = After::default();
    let mut out = None;
    state::store().update(|s| {
        let Store { wins, panes, prefs, next_pane, splits, .. } = s;
        let Some(w) = wins.iter_mut().find(|w| w.id == win) else { return };
        let mut cx = Cx { w, panes, prefs, next_pane, splits, fx: &mut fxv, after: &mut after };
        out = Some(f(&mut cx));
    });
    if fxv != before {
        fx_sig().update(|x| {
            x.0.insert(win, fxv);
        });
    }
    for p in after.dropped {
        search::drop_pane(p);
    }
    for p in after.run {
        search::run(p, 0, false);
    }
    for (p, d) in after.browse {
        search::browse_to(p, &d);
    }
    if after.close {
        windows::close(win);
    }
    out
}

/// What a tab is called: its folder, a list's name, or its search (`native.rs` `place_name`).
pub(crate) fn place_name(q: &str) -> String {
    crate::support::place_name(q)
}

impl Cx<'_> {
    pub fn pane_q(&self, p: PaneId) -> String {
        self.panes.get(&p).map_or(String::new(), |v| v.args.q.clone())
    }
    pub fn cur_tab(&mut self) -> &mut Tab {
        let c = self.w.cur;
        &mut self.w.tabs[c]
    }
    /// The panes on screen: the shown tab's.
    pub fn visible(&self) -> Vec<PaneId> {
        self.w.tabs.get(self.w.cur).map_or(Vec::new(), |t| t.root.leaves())
    }
    pub fn focus(&self) -> PaneId {
        self.w.tabs.get(self.w.cur).map_or(usize::MAX, |t| t.focus)
    }
    pub fn browse_q(&self, dir: &str) -> String {
        let deep = self.prefs.browse == 2 && !crate::direct::outside(dir);
        format!("{}:\"{}\"", if deep { "descendant" } else { "child" }, dir.trim_end_matches('\\'))
    }
    pub fn next_split(&mut self) -> usize {
        *self.splits += 1;
        *self.splits
    }

    // -- panes
    /// A new pane listing `q` with the default view and toggles, its search started once the store is written.
    pub fn new_pane(&mut self, q: &str) -> PaneId {
        let id = self.new_pane_idle(q);
        self.after.run.push(id);
        id
    }
    fn new_pane_idle(&mut self, q: &str) -> PaneId {
        let id = *self.next_pane;
        *self.next_pane += 1;
        let args = crate::SearchArgs { q: q.to_string(), ..self.prefs.toggles.clone() };
        let (grid, size) = self.prefs.def_view;
        self.panes.insert(id, Pane { id, win: self.w.id, args, hist: (vec![q.to_string()], 0), grid, size, want_y: None });
        id
    }
    /// A pane as saved, made again: its history, view and sort, scrolled where it was once its listing lands.
    fn spawn(&mut self, s: &PaneSpec) -> PaneId {
        let id = self.new_pane(&s.q);
        let u = self.panes.get_mut(&id).unwrap();
        if !s.hist.is_empty() {
            u.hist = (s.hist.clone(), s.at.min(s.hist.len() - 1));
        }
        if s.size > 0 {
            (u.grid, u.size) = (s.grid, s.size.clamp(state::MIN_SIZE, state::MAX_SIZE));
        }
        if !s.sort.is_empty() {
            (u.args.sort, u.args.dir) = (s.sort.clone(), s.dir.clone());
        }
        u.args.cat = s.cat.clone();
        u.want_y = (s.y > 0.0).then_some(s.y);
        id
    }
    fn build(&mut self, s: &NodeSpec) -> Node {
        match s {
            NodeSpec::Leaf(p) => Node::Leaf(self.spawn(p)),
            NodeSpec::Split { vert, ratio, a, b } => {
                let (a, b) = (self.build(a), self.build(b));
                let r = ratio.clamp(0.05, 0.95);
                Node::Split { id: self.next_split(), vert: *vert, ratio: r, shown: r, vel: 0.0, a: Box::new(a), b: Box::new(b) }
            }
        }
    }
    pub fn drop_pane(&mut self, id: PaneId) {
        if self.panes.remove(&id).is_some() {
            self.after.dropped.push(id);
        }
    }
    /// Focus pane `id` of the tab shown (`activate`): the search box follows it.
    pub fn activate(&mut self, id: PaneId) {
        if self.fx.dying.contains(&id) {
            return;
        }
        let c = self.w.cur;
        if let Some(t) = self.w.tabs.get_mut(c).filter(|t| t.root.leaves().contains(&id)) {
            t.focus = id;
        }
    }
    /// Close pane `id` (the tab, when it's the only one): it shrinks away as its neighbour takes the room.
    pub fn close_pane(&mut self, id: PaneId) {
        if self.fx.dying.contains(&id) {
            return;
        }
        let c = self.w.cur;
        if !self.w.tabs[c].root.collapse(id) {
            return self.drop_tab(c, true);
        }
        self.fx.dying.push(id);
        if self.focus() == id {
            let next = self.visible().into_iter().find(|p| !self.fx.dying.contains(p)).unwrap_or(id);
            self.w.tabs[c].focus = next;
        }
    }
    /// Closing panes done with (or no longer on screen): out of their tab, and gone.
    pub fn bury(&mut self, all: bool) {
        for id in std::mem::take(&mut self.fx.dying) {
            let c = self.w.cur;
            if !all && self.w.tabs.get(c).and_then(|t| t.root.settled(id)) == Some(false) {
                self.fx.dying.push(id);
                continue;
            }
            if let Some(t) = self.w.tabs.iter_mut().find(|t| t.root.leaves().contains(&id)) {
                t.root.detach(id);
                if t.focus == id {
                    t.focus = t.root.leaves()[0];
                }
                t.o.folded.retain(|&p| p != id);
                if t.o.zoom == Some(id) {
                    t.o.zoom = None;
                }
            }
            self.drop_pane(id);
        }
    }
    /// Split the focused pane: the same place again on `side`, focused (Ctrl+\, Ctrl+Shift+\ below).
    pub fn split_here(&mut self, side: u8) {
        let me = self.focus();
        let q = self.pane_q(me);
        let id = self.new_pane(&q);
        let sid = self.next_split();
        self.cur_tab().root.insert(me, side, &mut Some(Node::Leaf(id)), sid);
        self.activate(id);
    }
    /// `dir` in a new pane on `side` of the focused one, focused.
    pub fn open_beside(&mut self, dir: &str, side: u8) {
        let q = self.browse_q(dir);
        let id = self.new_pane(&q);
        let sid = self.next_split();
        let me = self.focus();
        self.cur_tab().root.insert(me, side, &mut Some(Node::Leaf(id)), sid);
        self.activate(id);
    }
    /// Put `sub` (a pane, or a whole tab's) where it was dropped in the tab shown.
    pub fn dock(&mut self, sub: Node, to: Dock) {
        let sid = self.next_split();
        self.cur_tab().root.dock(sub, to, sid);
    }

    // -- sessions
    pub fn tab_spec(&self, k: usize) -> TabSpec {
        session::tab_spec(self.w, self.panes, k)
    }
    pub fn session_of(&self, ks: &[usize]) -> Session {
        session::session_of(self.w, self.panes, ks)
    }
    pub fn all(&self) -> Vec<usize> {
        (0..self.w.tabs.len()).collect()
    }
    /// A sleeping tab's panes made again (it's about to show).
    pub fn wake(&mut self, k: usize) {
        let Some((root, focus)) = self.w.tabs.get_mut(k).and_then(|t| t.o.asleep.take()) else { return };
        let r = self.build(&root);
        let leaves = r.leaves();
        let t = &mut self.w.tabs[k];
        t.focus = leaves.get(focus).copied().unwrap_or(leaves[0]);
        t.root = r;
    }
    /// Tab `k`'s panes let go of, kept as a spec till it's shown again.
    pub fn sleep_tab(&mut self, k: usize) {
        if k == self.w.cur || self.w.tabs[k].o.asleep.is_some() {
            return;
        }
        let s = self.tab_spec(k);
        let t = &mut self.w.tabs[k];
        t.o.asleep = Some((s.root, s.focus));
        t.focus = usize::MAX;
        let old = std::mem::replace(&mut t.root, Node::Leaf(usize::MAX));
        for p in old.leaves() {
            self.drop_pane(p);
        }
    }
    /// At most `tp.sleep` tabs awake: the ones used longest ago sleep (never the one shown, a pinned or a live one).
    pub fn auto_sleep(&mut self) {
        let max = self.prefs.tp.sleep;
        while max > 0 && self.w.tabs.iter().filter(|t| t.o.asleep.is_none()).count() > max {
            let tabs = &self.w.tabs;
            let Some(k) = (0..tabs.len()).filter(|&k| k != self.w.cur && tabs[k].o.asleep.is_none() && !tabs[k].o.pinned && !tabs[k].o.live).min_by_key(|&k| tabs[k].used) else { break };
            self.sleep_tab(k);
        }
    }
    /// Tab `cur` has just been shown (the one before it was `was`).
    fn shown_tab(&mut self, was: usize) {
        self.w.tick += 1;
        let (n, now) = (self.w.tick, now_secs());
        if let Some(t) = self.w.tabs.get_mut(was) {
            t.o.seen = now;
        }
        let c = self.w.cur;
        let t = &mut self.w.tabs[c];
        (t.used, t.o.dot, t.o.seen) = (n, false, now);
        if let Some(g) = t.o.group {
            if let Some(g) = self.w.groups.iter_mut().find(|x| x.id == g) {
                g.folded = false;
            }
        }
        self.auto_sleep();
        self.fx.card = None;
        self.fx.card_for = None;
    }
    /// `s`'s tabs after these (sleeping till shown), its current one shown; `replace`: instead of these.
    pub fn load_session(&mut self, s: Session, replace: bool) {
        if s.tabs.is_empty() {
            return;
        }
        let base = self.w.tabs.len();
        for g in s.groups {
            if !self.w.groups.iter().any(|x| x.id == g.id) {
                self.w.groups.push(g);
            }
        }
        let n = s.tabs.len();
        self.w.tabs.extend(s.tabs.into_iter().map(asleep));
        self.switch_tab(base + s.cur.min(n - 1));
        if replace {
            let old: Vec<Tab> = self.w.tabs.drain(..base).collect();
            self.w.cur -= base;
            for t in old {
                for p in t.root.leaves() {
                    self.drop_pane(p);
                }
            }
        }
        self.order_tabs();
    }

    // -- tabs
    /// Show tab `k`: its panes come back as they were.
    pub fn switch_tab(&mut self, k: usize) {
        if k >= self.w.tabs.len() || k == self.w.cur && self.w.tabs[k].o.asleep.is_none() {
            return;
        }
        self.wake(k);
        self.bury(true);
        self.fx.last = Some(self.focus());
        let was = self.w.cur;
        self.w.cur = k;
        self.shown_tab(was);
    }
    /// A new tab at `at` showing `q`, with no history behind it.
    pub fn new_tab(&mut self, q: &str, at: usize) {
        let at = at.min(self.w.tabs.len());
        let id = self.new_pane(q);
        let still = self.prefs.tp.still;
        self.w.tabs.insert(at, Tab { born: (!still).then(Instant::now), ..Tab::new(id) });
        if at <= self.w.cur && self.w.tabs.len() > 1 {
            self.w.cur += 1;
        }
        self.switch_tab(at);
    }
    /// A folder in a new tab, right after this one (as a browser opens links).
    pub fn open_tab(&mut self, dir: &str) {
        let q = self.browse_q(dir);
        let at = self.w.cur + 1;
        self.new_tab(&q, at);
    }
    /// Close tab `k` (`remember`: Reopen can bring it back); the last one closes the window, as Explorer's does.
    pub fn drop_tab(&mut self, k: usize, remember: bool) {
        if k >= self.w.tabs.len() {
            return;
        }
        if self.w.tabs.len() == 1 {
            // (not `remember`: it went to another window, so it isn't kept here too)
            self.fx.merged |= !remember;
            self.after.close = true;
            return;
        }
        if k == self.w.cur {
            self.switch_tab(if k + 1 < self.w.tabs.len() { k + 1 } else { k - 1 }); // the one to its right, else its left
        }
        if remember {
            let s = self.tab_spec(k);
            self.w.closed.push((s, k));
            if self.w.closed.len() > 25 {
                self.w.closed.remove(0);
            }
        }
        // it folds away where it is while the ones after it slide over its place
        if !self.prefs.tp.still {
            if let Some(r) = drawn(self.fx, &self.w.tabs[k], k, self.prefs.tp.pos == 2).filter(|r| r.w > 0.0) {
                let face = strip::face_of(self.w, self.panes, self.prefs, None, k);
                self.fx.ghosts.push(Ghost { r, face, at: Instant::now() });
            }
        }
        let t = self.w.tabs.remove(k);
        if k < self.w.cur {
            self.w.cur -= 1;
        }
        for p in t.root.leaves() {
            self.drop_pane(p);
        }
        self.order_tabs();
    }
    /// A closed tab back where it was (`i`: which, newest when None).
    pub fn reopen(&mut self, i: Option<usize>) {
        let i = i.unwrap_or(self.w.closed.len().wrapping_sub(1));
        if i >= self.w.closed.len() {
            return;
        }
        let (mut s, at) = self.w.closed.remove(i);
        if s.o.group.is_some_and(|g| !self.w.groups.iter().any(|x| x.id == g)) {
            s.o.group = None;
        }
        self.insert_tab(asleep(s), at, true);
    }
    /// `t` in the strip at `at`, shown (`show`) or left waiting.
    pub fn insert_tab(&mut self, mut t: Tab, at: usize, show: bool) {
        let at = at.min(self.w.tabs.len());
        t.born = (!self.prefs.tp.still).then(Instant::now);
        self.w.tabs.insert(at, t);
        if at <= self.w.cur && self.w.tabs.len() > 1 {
            self.w.cur += 1;
        }
        if show {
            self.switch_tab(at);
        }
        self.order_tabs();
    }
    /// `q` in a new tab at `at` that waits behind this one, as a browser's middle-click opens a link.
    pub fn new_tab_bg(&mut self, q: &str, at: usize) {
        let mut s = TabSpec::folder(q);
        s.o.group = self.w.tabs[self.w.cur].o.group.filter(|_| at == self.w.cur + 1);
        self.insert_tab(asleep(s), at, false);
    }
    pub fn duplicate(&mut self, k: usize) {
        let mut s = self.tab_spec(k);
        s.o.pinned = false;
        self.insert_tab(asleep(s), k + 1, true);
    }
    pub fn move_tab(&mut self, k: usize, d: isize) {
        let j = k as isize + d;
        if j < 0 || j >= self.w.tabs.len() as isize {
            return;
        }
        let uid = self.w.tabs[self.w.cur].uid;
        self.w.tabs.swap(k, j as usize);
        self.w.cur = self.w.tabs.iter().position(|t| t.uid == uid).unwrap_or(0);
        self.regroup(j as usize);
        self.order_tabs();
    }
    /// Pinned tabs first, each group's tabs together where its first one is; groups with no tab left go.
    pub fn order_tabs(&mut self) {
        let uid = self.w.tabs.get(self.w.cur).map(|t| t.uid);
        let (pinned, rest): (Vec<Tab>, Vec<Tab>) = std::mem::take(&mut self.w.tabs).into_iter().partition(|t| t.o.pinned);
        // grouped within each part: a tab never joins its group inside the other part
        let mut out: Vec<Tab> = Vec::with_capacity(pinned.len() + rest.len());
        for v in [pinned, rest] {
            let from = out.len();
            for t in v {
                match t.o.group.and_then(|g| out[from..].iter().rposition(|x| x.o.group == Some(g))) {
                    Some(i) => out.insert(from + i + 1, t),
                    None => out.push(t),
                }
            }
        }
        self.w.tabs = out;
        self.w.cur = self.w.tabs.iter().position(|t| Some(t.uid) == uid).unwrap_or(0);
        let tabs = &self.w.tabs;
        self.w.groups.retain(|g| tabs.iter().any(|t| t.o.group == Some(g.id)));
    }
    /// Tab `k` was dropped where it is: in the group around it, or out of one it left.
    pub fn regroup(&mut self, k: usize) {
        let tabs = &self.w.tabs;
        let g = |i: Option<usize>| i.and_then(|i| tabs.get(i)).and_then(|t| t.o.group);
        let (l, r, mine) = (g(k.checked_sub(1)), g(Some(k + 1)), tabs[k].o.group);
        self.w.tabs[k].o.group = if mine.is_some() && (l == mine || r == mine) { mine } else if l.is_some() && l == r { l } else { None };
    }
    /// Group `g`'s tabs moved to before the `j`th of the others (never into another group).
    pub fn move_group(&mut self, g: u64, j: usize) {
        let uid = self.w.tabs[self.w.cur].uid;
        let (mine, mut rest): (Vec<Tab>, Vec<Tab>) = std::mem::take(&mut self.w.tabs).into_iter().partition(|t| t.o.group == Some(g));
        let mut j = j.min(rest.len());
        while j > 0 && j < rest.len() && rest[j].o.group.is_some() && rest[j].o.group == rest[j - 1].o.group {
            j += 1;
        }
        rest.splice(j..j, mine);
        self.w.tabs = rest;
        self.w.cur = self.w.tabs.iter().position(|t| t.uid == uid).unwrap_or(0);
        self.order_tabs(); // pinned ones stay first
    }
    /// A folder opened from this tab: here, or in a new tab when it's locked.
    pub fn go_dir(&mut self, d: &str) {
        if self.w.tabs[self.w.cur].o.locked {
            self.open_tab(d);
        } else {
            let p = self.focus();
            self.after.browse.push((p, d.to_string()));
        }
    }
    /// Middle-click on tab `k`: over one of a split tab's names (`seg`), that pane closes; elsewhere the tab.
    pub fn close_tab_at(&mut self, k: usize, seg: Option<usize>) {
        let n = match &self.w.tabs[k].o.asleep {
            Some((r, _)) => r.leaves().len(),
            None => self.w.tabs[k].root.leaves().len(),
        };
        match seg {
            None => self.drop_tab(k, true),
            Some(3) if n > 4 => {} // "+N": several panes, none in particular
            Some(i) if k == self.w.cur => {
                let id = self.w.tabs[k].root.leaves()[i];
                self.close_pane(id);
            }
            Some(i) => {
                // a tab not shown: the pane simply goes, no closing to watch
                self.wake(k);
                let t = &mut self.w.tabs[k];
                let id = t.root.leaves()[i];
                if !t.root.detach(id) {
                    return self.drop_tab(k, true);
                }
                if t.focus == id {
                    t.focus = t.root.leaves()[0];
                }
                self.drop_pane(id);
            }
        }
    }

    // -- split tabs
    /// Tab `k`'s panes each in a tab of its own, after it.
    pub fn unfuse(&mut self, k: usize) {
        self.wake(k);
        let leaves = self.w.tabs[k].root.leaves();
        if leaves.len() < 2 {
            return;
        }
        let keep = self.w.tabs[k].focus;
        let mut at = k + 1;
        for p in leaves.into_iter().filter(|&p| p != keep) {
            self.w.tabs[k].root.detach(p);
            let mut t = Tab::new(p);
            t.o.group = self.w.tabs[k].o.group;
            self.w.tabs.insert(at, t);
            if at <= self.w.cur {
                self.w.cur += 1;
            }
            at += 1;
        }
        self.w.tabs[k].o.zoom = None;
        self.w.tabs[k].o.folded.clear();
    }
    /// Tab `k` and the one after (`next`) or before it as one, side by side.
    pub fn fuse(&mut self, k: usize, next: bool) {
        let j = if next { k + 1 } else { k.wrapping_sub(1) };
        if j >= self.w.tabs.len() {
            return;
        }
        self.switch_tab(k);
        self.wake(j);
        let t = self.w.tabs.remove(j);
        if j < self.w.cur {
            self.w.cur -= 1;
        }
        self.dock(t.root, Dock::Root(if next { 1 } else { 0 }));
    }
    /// Pane `p` out to a tab of its own, after this one.
    pub fn pane_tab(&mut self, p: PaneId) {
        let c = self.w.cur;
        if self.visible().len() < 2 || !self.w.tabs[c].root.detach(p) {
            return;
        }
        if self.focus() == p {
            self.w.tabs[c].focus = self.w.tabs[c].root.leaves()[0];
        }
        self.w.tabs.insert(c + 1, Tab::new(p));
        let o = &mut self.w.tabs[c].o;
        o.zoom = None;
        o.folded.retain(|&x| x != p);
    }
    /// The panes of the tab shown arranged: 0 two columns, 1 two rows, 2 a 2×2 grid, 3 one left and two right.
    /// Panes it lacks are made (listing what the focused one does); ones it has too many of go to tabs of their own.
    pub fn preset(&mut self, n: u8) {
        let want = [2, 2, 4, 3][n.min(3) as usize];
        let mut ps = self.visible();
        let me = self.focus();
        if let Some(i) = ps.iter().position(|&p| p == me) {
            ps.swap(0, i);
        }
        let c = self.w.cur;
        while ps.len() > want {
            let p = ps.pop().unwrap();
            self.w.tabs[c].root.detach(p);
            self.w.tabs.insert(c + 1, Tab::new(p));
        }
        let q = self.pane_q(me);
        while ps.len() < want {
            let p = self.new_pane(&q);
            ps.push(p);
        }
        let sp = |a: Node, b: Node, vert: bool, cx: &mut Cx| Node::Split { id: cx.next_split(), vert, ratio: 0.5, shown: 0.5, vel: 0.0, a: Box::new(a), b: Box::new(b) };
        let l = |i: usize| Node::Leaf(ps[i]);
        let root = match n {
            0 => sp(l(0), l(1), true, self),
            1 => sp(l(0), l(1), false, self),
            2 => {
                let top = sp(l(0), l(1), true, self);
                let bottom = sp(l(2), l(3), true, self);
                sp(top, bottom, false, self)
            }
            _ => {
                let right = sp(l(1), l(2), false, self);
                sp(l(0), right, true, self)
            }
        };
        let t = &mut self.w.tabs[c];
        t.root = root;
        t.o.zoom = None;
        t.o.folded.clear();
        if !t.root.leaves().contains(&t.focus) {
            t.focus = t.root.leaves()[0];
        }
    }
    /// The pane next to the focused one toward `d` (0 left, 1 right, 2 up, 3 down), in the window's last layout.
    pub fn pane_toward(&self, d: u8, areas: &[(PaneId, Rect)]) -> Option<PaneId> {
        let me_id = self.focus();
        let &(_, me) = areas.iter().find(|a| a.0 == me_id)?;
        let mid = |r: &Rect| (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let (mx, my) = mid(&me);
        areas
            .iter()
            .filter(|(p, _)| *p != me_id)
            .filter(|(_, r)| match d {
                0 => r.right() <= me.x + 2.0,
                1 => r.x >= me.right() - 2.0,
                2 => r.bottom() <= me.y + 2.0,
                _ => r.y >= me.bottom() - 2.0,
            })
            .min_by(|(_, a), (_, b)| {
                let da = (mid(a).0 - mx).powi(2) + (mid(a).1 - my).powi(2);
                let db = (mid(b).0 - mx).powi(2) + (mid(b).1 - my).powi(2);
                da.total_cmp(&db)
            })
            .map(|a| a.0)
    }
}

/// A tab that wakes (its panes made) when it's first shown.
pub(crate) fn asleep(s: TabSpec) -> Tab {
    let mut t = Tab::new(usize::MAX);
    t.o = state::TabOpts { zoom: None, folded: Vec::new(), dot: false, asleep: Some((s.root, s.focus)), ..s.o };
    t
}

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Where tab `t` (the `k`th) is drawn now: its slot, as far as it has slid there.
pub(crate) fn drawn(fx: &WinFx, t: &Tab, k: usize, vert: bool) -> Option<Rect> {
    let r = *fx.slots.get(k)?;
    let main = if vert { r.y } else { r.x };
    let d = fx.slide.get(&t.uid).map_or(0.0, |s| s.0 as f32 - main);
    Some(if vert { Rect { y: r.y + d, ..r } } else { Rect { x: r.x + d, ..r } })
}

// ---- the window's layout (`layout_at`) -------------------------------------------------------------------------

/// Window `win` laid out, in window points: the strip, the side panels, the panes and the gaps between them.
#[derive(Clone, PartialEq, Default)]
pub(crate) struct Lay {
    pub wd: f32,
    pub ht: f32,
    /// The menu row's height (taller when the strip in it is), and the header's (menu row + toolbar).
    pub menu_h: f32,
    pub head_h: f32,
    /// Where the status bar starts.
    pub status_top: f32,
    /// The body's top and bottom (window y): the toolbar's bottom (the status bar's, in a Save window) and the
    /// status bar's top (the Save window's bar's).
    pub body_y: f32,
    pub body_b: f32,
    /// The strip, laid out and scrolled.
    pub flow: Flow,
    /// The left strip's panel.
    pub panel: Option<Rect>,
    pub side: Rect,
    /// The preview panel with the gap at its left (none: hidden).
    pub pv: Option<Rect>,
    /// The panes' room.
    pub content: Rect,
    pub leaves: Vec<(PaneId, Rect)>,
    pub gutters: Vec<(usize, Rect, Rect, bool)>,
    /// Panes show captions.
    pub multi: bool,
    /// What can be pointed at, first match wins.
    pub hits: Vec<(Rect, Hit)>,
    /// Each pane's caption.
    pub caps: Vec<(PaneId, Rect)>,
}

/// The menu bar's labels end here (window x): the strip along the top starts 20 after.
fn menu_end() -> f32 {
    let mut mx = 8.0;
    for l in crate::support::menu_bar_labels() {
        mx += super::metrics::width(l) + 20.0;
    }
    mx
}

/// Window `win` laid out (tracked: the store, the strip's scroll and hole, the closing panes).
pub(crate) fn layout(win: WinId) -> Lay {
    let (scroll, hole, dying) = fx(win, |f| (f.scroll, f.hole, f.dying.clone()));
    state::store().with(|s| {
        let Some(w) = s.wins.iter().find(|w| w.id == win) else { return Lay::default() };
        layout_of(s, w, scroll, hole, &dying)
    })
}

fn layout_of(s: &Store, w: &Win, scroll: f64, hole: Option<usize>, dying: &[PaneId]) -> Lay {
    let p = &s.prefs;
    let tp = &p.tp;
    let (wd, ht) = w.size;
    let mut lay = Lay { wd, ht, ..Default::default() };
    let pos = tp.pos;
    let mut menu_h = LH + 20.0;
    // a newer Mosaic: its icon ends the menu row, the tabs stopping short of it (`chrome::update_icon`)
    let right = if super::dialogs::update_pending() { wd - 10.0 - (LH + 10.0) - 8.0 } else { wd - 16.0 };
    let cx = strip::StripCx { w, prefs: p, hole };
    if pos == 0 {
        let area = Rect::ltrb(menu_end() + 20.0, 6.0, right, ht);
        let f = strip::flow(&cx, area, scroll);
        menu_h = menu_h.max(6.0 + f.height);
        lay.flow = f;
    }
    let head_h = menu_h + super::metrics::TOOL_H;
    let status_top = ht - super::metrics::BAR_H;
    let body_y = head_h + if super::save::active() { super::metrics::BAR_H } else { 0.0 };
    let body_b = bodies().with(|b| b.0.get(&w.id).copied()).map_or(status_top, |h| body_y + h);
    (lay.body_y, lay.body_b) = (body_y, body_b);
    let (top, mut bottom) = (body_y, body_b);
    let mut left = 0.0;
    match pos {
        1 => {
            let area = Rect::ltrb(8.0, 0.0, wd - 8.0, ht);
            let sh = strip::flow(&cx, area, 0.0).height;
            let area = Rect::ltrb(8.0, bottom - sh - 4.0, wd - 8.0, ht);
            lay.flow = strip::flow(&cx, area, scroll);
            bottom = area.y - 4.0;
        }
        2 => {
            left = 210.0;
            let area = Rect::ltrb(0.0, top, left, bottom);
            lay.flow = strip::flow(&cx, area, scroll);
            lay.panel = Some(area);
        }
        _ => {}
    }
    // the places panel, left of the list: it gives way first on a narrow window
    let side_w = super::side::width(w.id);
    lay.side = Rect::ltrb(left, top, left + side_w, bottom);
    let left = left + side_w;
    // the preview beside the list, the gap at its left included (`preview::width`: the old numbers)
    let pv_w = super::preview::width(w.id);
    let right = wd - pv_w;
    if pv_w > 0.0 {
        lay.pv = Some(Rect::ltrb(right, top, wd, bottom));
    }
    // the panes share the room: each its caption (once split), column header and list
    lay.content = Rect::ltrb(left, top + 8.0, right, bottom);
    if let Some(t) = w.tabs.get(w.cur) {
        let cap = LH + 14.0;
        match t.o.zoom {
            Some(z) => Node::Leaf(z).place(lay.content, GAP, (&[], 0.0), &mut lay.leaves, &mut lay.gutters),
            None => t.root.place(lay.content, GAP, (&t.o.folded, cap), &mut lay.leaves, &mut lay.gutters),
        }
        lay.multi = lay.leaves.len() > 1 && (tp.captions || !t.o.folded.is_empty());
    }
    let mut hits = strip::hits(&cx, &lay.flow);
    for &(sid, _, g, _) in &lay.gutters {
        hits.push((g, Hit::Gutter(sid)));
    }
    if lay.multi {
        for &(id, r) in &lay.leaves {
            let c = Rect::ltrb(r.x + 6.0, r.y, r.right() - 4.0, r.y + LH + 10.0);
            lay.caps.push((id, c));
            if !dying.contains(&id) {
                hits.push((tab_x(c, c.h - 6.0), Hit::PaneClose(id)));
                hits.push((c, Hit::Pane(id)));
            }
        }
    }
    lay.hits = hits;
    (lay.menu_h, lay.head_h, lay.status_top) = (menu_h, head_h, status_top);
    lay
}

/// A close button's square of side `s` at the right end of `r`, centred across it (`tab_x`).
pub(crate) fn tab_x(r: Rect, s: f32) -> Rect {
    let m = ((r.h - s) / 2.0).floor();
    Rect::new(r.right() - s - m, r.y + m, s, s)
}

/// Each window's body height as laid out (the room between the toolbar and the status bar).
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Bodies(pub HashMap<WinId, f32>);
fn bodies() -> Signal<Bodies> {
    global::<Bodies>()
}

/// Window `win`'s layout as a memo: bindings that place things read it.
pub(crate) fn lay_memo(win: WinId) -> Memo<Lay> {
    thread_local!(static MEMOS: std::cell::RefCell<HashMap<WinId, Memo<Lay>>> = std::cell::RefCell::new(HashMap::new()));
    if let Some(m) = MEMOS.with(|m| m.borrow().get(&win).copied()) {
        return m;
    }
    let m = Owner::detached().run(|| computed(move || layout(win)));
    MEMOS.with(|x| x.borrow_mut().insert(win, m));
    m
}

/// What is at (x, y) in window `win` (window points), of the strip and the panes' band.
pub(crate) fn hit_at(win: WinId, x: f32, y: f32) -> Option<Hit> {
    lay_memo(win).with_untracked(|l| l.hits.iter().find(|(r, _)| r.contains(x, y)).map(|h| h.1))
}

// ---- animation: one step a frame while anything moves (`step_ui`) ----------------------------------------------

thread_local!(static RUNNING: std::cell::RefCell<std::collections::HashSet<WinId>> = Default::default());

/// Window `win`'s animations: run every frame until nothing moves.
pub(crate) fn kick(win: WinId) {
    if RUNNING.with(|r| !r.borrow_mut().insert(win)) {
        return;
    }
    spawn(async move {
        let mut t = Instant::now();
        loop {
            next_frame().await;
            let now = Instant::now();
            let dt = (now - t).as_secs_f64().min(1.0 / 30.0);
            t = now;
            if state::store().with_untracked(|s| !s.wins.iter().any(|w| w.id == win)) || !step(win, dt) {
                break;
            }
        }
        RUNNING.with(|r| r.borrow_mut().remove(&win));
    });
}

/// One frame of window `win`'s animations; true while any moves.
fn step(win: WinId, dt: f64) -> bool {
    let mut moved = false;
    // a split's gap dragged: resized to where the pointer was, once a frame
    let (gut, gut_to) = fx_untracked(win, |f| (f.gut, f.gut_to));
    if let (Some(sid), Some((x, y))) = (gut, gut_to) {
        let g = lay_memo(win).with_untracked(|l| l.gutters.iter().find(|g| g.0 == sid).copied());
        if let Some((_, r, g, vert)) = g {
            let gw = if vert { g.w } else { g.h };
            let (pos, len) = if vert { (x - r.x, r.w - gw) } else { (y - r.y, r.h - gw) };
            let min = (140.0 / len.max(1.0) as f64).min(0.5);
            let ratio = ((pos - gw / 2.0) as f64 / len.max(1.0) as f64).clamp(min, 1.0 - min);
            state::update_win(win, |w| {
                let c = w.cur;
                if let Some(t) = w.tabs.get_mut(c) {
                    t.root.set_ratio(sid, ratio);
                }
            });
        }
        update_fx(win, |f| f.gut_to = None);
        moved = true;
    }
    // splits opening and closing
    let root = state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).and_then(|w| w.tabs.get(w.cur)).map(|t| t.root.clone()));
    if let Some(mut root) = root.filter(|r| r.moving()) {
        root.animate(dt);
        state::update_win(win, |w| {
            let c = w.cur;
            if let Some(t) = w.tabs.get_mut(c) {
                t.root = root;
            }
        });
        moved = true;
    }
    if fx_untracked(win, |f| !f.dying.is_empty()) {
        edit(win, |cx| cx.bury(false));
        moved = true;
    }
    // tabs opening: unfold, then settle
    let born = state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).is_some_and(|w| w.tabs.iter().any(|t| t.born.is_some())));
    if born {
        moved = true;
        if state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).is_some_and(|w| w.tabs.iter().any(|t| t.born.is_some_and(|b| b.elapsed().as_secs_f64() >= TAB_IN)))) {
            state::update_win(win, |w| {
                for t in &mut w.tabs {
                    if t.born.is_some_and(|b| b.elapsed().as_secs_f64() >= TAB_IN) {
                        t.born = None;
                    }
                }
            });
        }
    }
    let (uids, pos, still, busy): (Vec<u64>, u8, bool, bool) = state::store().with_untracked(|s| {
        let w = s.wins.iter().find(|w| w.id == win);
        let busy = s.prefs.tp.busy && w.is_some_and(|w| w.tabs.iter().any(|t| t.o.asleep.is_none() && t.root.leaves().iter().any(|&p| strip::pane_busy(p))));
        (w.map_or(Vec::new(), |w| w.tabs.iter().map(|t| t.uid).collect()), s.prefs.tp.pos, s.prefs.tp.still, busy)
    });
    let (slots, clip, plus) = lay_memo(win).with_untracked(|l| {
        let mut slots = vec![Rect::default(); uids.len()];
        for (it, r) in l.flow.items.iter().chain(l.flow.hidden.iter()) {
            if let Item::Tab(k) = it {
                if let Some(s) = slots.get_mut(*k) {
                    *s = *r;
                }
            }
        }
        (slots, l.flow.clip, l.flow.plus)
    });
    let vert = pos == 2;
    let main = |r: &Rect| if vert { r.y } else { r.x } as f64;
    let cross = |r: &Rect| if vert { r.x } else { r.y };
    let dragged = fx_untracked(win, |f| match &f.drag {
        Some(Drag { grab: Grab::Tab(k), on: true, .. }) => Some(*k),
        _ => None,
    });
    let mut fxv = fx_untracked(win, |f| f.clone());
    let before = fxv.clone();
    let resized = fxv.clip != clip;
    // each tab slides from where it was drawn to its new slot
    let mut slide = HashMap::new();
    for (k, &uid) in uids.iter().enumerate() {
        let to = main(&slots[k]);
        let (mut x, mut v) = match fxv.slide.get(&uid) {
            Some(&(x, v, c)) if !resized && !still && dragged != Some(k) && c == cross(&slots[k]) && x.is_finite() => (x, v),
            _ => (to, 0.0),
        };
        moved |= state::spring(&mut x, &mut v, to, dt, 28.0, 0.3);
        slide.insert(uid, (x, v, cross(&slots[k])));
    }
    fxv.slide = slide;
    fxv.slots = slots;
    fxv.clip = clip;
    // the + slides after the last tab
    let pto = main(&plus);
    let (mut px_, mut pv) = match fxv.plus {
        Some((x, v)) if !resized && !still => (x, v),
        _ => (pto, 0.0),
    };
    moved |= state::spring(&mut px_, &mut pv, pto, dt, 28.0, 0.3);
    fxv.plus = Some((px_, pv));
    // closing tabs fold away
    fxv.ghosts.retain(|g| g.at.elapsed().as_secs_f64() < TAB_OUT);
    if !fxv.ghosts.is_empty() || busy {
        moved = true;
    }
    // the landing zone springs to where it lands and fades in or out
    if let Some(o) = &mut fxv.ov {
        let mut m = false;
        for i in 0..4 {
            m |= state::spring(&mut o.r[i], &mut o.v[i], o.to[i], dt, 36.0, 0.25);
        }
        let want = if o.on { 1.0 } else { 0.0 };
        if o.a != want {
            o.a = if want > o.a { (o.a + dt / 0.08).min(1.0) } else { (o.a - dt / 0.15).max(0.0) };
            m = true;
        }
        if !o.on && o.a == 0.0 {
            fxv.ov = None;
            m = true;
        }
        moved |= m;
    }
    // a gap's grip: lit while the pointer is on the gap or drags it
    let hot = fxv.gut.or(match fxv.hot {
        Some(Hit::Gutter(s)) => Some(s),
        _ => None,
    });
    let (id, a) = fxv.gut_lit;
    let want = if hot.is_some() { 1.0 } else { 0.0 };
    let (id, a) = match hot {
        Some(h) if h != id => (h, 0.0),
        _ => (id, a),
    };
    let a2 = if want > a { (a + dt / 0.2).min(1.0) } else if want < a { (a - dt / 0.3).max(0.0) } else { a };
    if a2 != a {
        moved = true;
    }
    fxv.gut_lit = (id, a2);
    // the Ctrl+Tab switcher: picked once Ctrl is let go of
    if matches!(fxv.card, Some(strip::Panel::Mru(..))) {
        moved = true;
        if !ctrl_down() {
            if let Some(strip::Panel::Mru(order, pick)) = fxv.card.take() {
                fx_sig().update(|x| {
                    x.0.insert(win, fxv.clone());
                });
                edit(win, |cx| cx.switch_tab(order[pick]));
                strip::reveal_cur(win);
                return true;
            }
        }
    }
    if moved {
        fxv.frame = fxv.frame.wrapping_add(1);
    }
    if fxv != before {
        fx_sig().update(|x| {
            x.0.insert(win, fxv);
        });
    }
    moved
}

/// Control is held (the Ctrl+Tab switcher waits for its release).
pub(crate) fn ctrl_down() -> bool {
    // SAFETY: a plain query of the keyboard's state.
    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x11) < 0 }
}

/// Window `win`'s animations start whenever its layout changes or a tab's spinner turns.
fn watch(win: WinId) {
    let lay = lay_memo(win);
    effect(move || {
        lay.with(|_| ());
        let _ = state::store().with(|s| s.wins.iter().find(|w| w.id == win).map(|w| w.tabs.iter().filter(|t| t.born.is_some()).count()));
        let busy = state::results().with(|r| r.0.values().any(|r| r.busy.is_some()));
        let _ = busy;
        let _ = fx(win, |f| (f.ov.is_some(), f.ghosts.len(), f.gut, f.hot, f.dying.len(), f.gut_to.is_some(), matches!(f.card, Some(strip::Panel::Mru(..)))));
        kick(win);
    });
}

// ---- building the window's parts -----------------------------------------------------------------------------

/// The menu row: the menu bar, and along the rest of it the tab strip (when it's at the top), standing on the
/// toolbar: the tab shown opens onto it.
pub(crate) fn menu_row(win: WinId) -> impl IntoElement {
    let lay = lay_memo(win);
    view()
        .relative()
        .h(move || px(lay.with(|l| l.menu_h)))
        .z_index(2)
        .child(super::menu::menu_strip(win))
        .child(strip::strip_view(win, 0))
}

/// Everything between the toolbar and the status bar of window `win`: the tab strip (bottom or left), the current
/// tab's panes with their captions and the gaps between them, the sidebar and the preview. Fills its parent, whose
/// top is the toolbar's bottom (window y `head_h`).
pub(crate) fn body(win: WinId) -> impl IntoElement {
    watch(win);
    let lay = lay_memo(win);
    let oy = move || lay.with(|l| l.body_y);
    let place = move |r: Rect| (r.x, r.y - oy(), r.w, r.h);
    let side = move || lay.with(|l| l.side);
    let pv = move || lay.with(|l| l.pv);
    let leaves = computed(move || lay.with(|l| l.leaves.iter().map(|x| x.0).collect::<Vec<_>>()));
    let me = element_ref();
    view()
        .absolute()
        .inset(px(0.0))
        .element_ref(&me)
        .on_layout(move |b: &Bounds<Points>| {
            let h = b.size.height.0;
            if bodies().with_untracked(|x| x.0.get(&win) != Some(&h)) {
                bodies().update(|x| {
                    x.0.insert(win, h);
                });
            }
            windows::track(win, me);
        })
        // the band under the panes: captions, the gaps' hairlines and grips; the left strip's panel
        .child(tabs_drag::band(win))
        .child(
            view()
                .absolute()
                .left(move || px(place(side()).0))
                .top(move || px(place(side()).1))
                .w(move || px(side().w))
                .h(move || px(side().h.max(0.0)))
                .opacity(move || if side().w > 0.0 { 1.0_f32 } else { 0.0 })
                .overflow_hidden()
                .flex_col()
                .child(super::side::sidebar(win)),
        )
        .child(each(
            move || leaves.get(),
            |id: &PaneId| *id,
            move |id, _| tabs_drag::pane_box(win, id.get_untracked()),
        ))
        .child(
            view()
                .absolute()
                .left(move || px(pv().map_or(-10000.0, |r| r.x)))
                .top(move || px(pv().map_or(0.0, |r| r.y - oy())))
                .w(move || px(pv().map_or(0.0, |r| r.w)))
                .h(move || px(pv().map_or(0.0, |r| r.h.max(0.0))))
                .flex_col()
                .child(super::preview::preview(win)),
        )
        // the strip, when it's at the bottom or down the left
        .child(strip::strip_view(win, 1))
        // over everything: the landing zone, the dragged thing's chip, the card, a field typed in
        .child(tabs_drag::overlay(win))
}

// ---- commands other modules call (menus, keys, the sidebar) -------------------------------------------------

/// The first window of the process, from its command line (`--at`, `--tabs-json`, the saved session...).
pub(crate) fn first_window(args: Vec<String>) -> WinId {
    session::open_win(args)
}

/// A new tab in window `win` listing `q` (`new_tab` / `open_tab`), switched to unless `background`.
pub(crate) fn new_tab(win: WinId, q: &str, background: bool) {
    edit(win, |cx| {
        let at = cx.w.cur + 1;
        if background {
            cx.new_tab_bg(q, at);
        } else {
            cx.new_tab(q, at);
        }
    });
    changed(win);
}

/// Close tab `at` of window `win` (`close_tab_at`).
pub(crate) fn close_tab(win: WinId, at: usize) {
    edit(win, |cx| cx.drop_tab(at, true));
    changed(win);
}

/// Switch window `win` to tab `at` (`switch_tab`).
pub(crate) fn switch_tab(win: WinId, at: usize) {
    edit(win, |cx| cx.switch_tab(at));
    strip::reveal_cur(win);
    changed(win);
}

/// Split the focused pane of window `win` (`split_here`): side by side when `vert`.
#[allow(dead_code)]
pub(crate) fn split(win: WinId, vert: bool) {
    edit(win, |cx| cx.split_here(if vert { 1 } else { 3 }));
    changed(win);
}

/// A new Mosaic window with these arguments (`--at <folder>`, `--tabs-json <session>`...).
#[allow(dead_code)]
pub(crate) fn open_window(args: Vec<String>) {
    windows::open(args);
}

/// Folder `dir` from window `win`'s focused pane: there, or in a new tab when its tab is locked (`go_dir`).
#[allow(dead_code)]
pub(crate) fn go_dir(win: WinId, dir: &str) {
    edit(win, |cx| cx.go_dir(dir));
    changed(win);
}

/// Focus pane `id` of window `win` (`activate`).
pub(crate) fn activate(win: WinId, id: PaneId) {
    if state::focus_untracked(win) != Some(id) {
        edit(win, |cx| cx.activate(id));
    }
}

/// Close pane `id` of window `win` (`close_pane`).
pub(crate) fn close_pane(win: WinId, id: PaneId) {
    edit(win, |cx| cx.close_pane(id));
    changed(win);
}

/// After a change to window `win`'s tabs: the session kept (`autosave`).
pub(crate) fn changed(win: WinId) {
    session::autosave(win, false);
}

/// The window's title: the tab shown's name (the taskbar and Alt+Tab show it).
pub(crate) fn title(win: WinId) -> String {
    if let Some(t) = super::save::title() {
        return t;
    }
    state::store().with(|s| {
        let Some(w) = s.wins.iter().find(|w| w.id == win) else { return "Mosaic".into() };
        if w.tabs.is_empty() {
            return "Mosaic".into();
        }
        format!("{} - Mosaic", strip::tab_name(w, &s.panes, &s.prefs.tp, w.cur))
    })
}

// ---- keys (`tab_key`) -----------------------------------------------------------------------------------------

/// A key pressed in window `win` (its list or the window): a tab shortcut done, true; false: not one of these.
pub(crate) fn key(win: WinId, e: &KeyEvent) -> bool {
    let m = e.modifiers;
    // Esc while a tab or pane is dragged: it goes back where it was (`dispatch`)
    if e.code.as_str() == "Escape" && fx_untracked(win, |f| f.drag.as_ref().is_some_and(|d| d.on)) {
        tabs_drag::cancel(win);
        return true;
    }
    // the Ctrl+Tab switcher open: Tab and the arrows pick, Esc lets go, Enter picks at once
    if fx_untracked(win, |f| matches!(f.card, Some(strip::Panel::Mru(..)))) {
        return strip::mru_key(win, e);
    }
    if fx_untracked(win, |f| f.ask.is_some()) {
        return super::tabs_menu::ask_key(win, e);
    }
    let Some(name) = key_name(&e.code) else { return false };
    if name == "F11" && !m.ctrl && !m.alt && !m.shift {
        windows::fullscreen(win);
        return true;
    }
    match tab_key(win, &name, m.ctrl, m.shift, m.alt) {
        Some(a) => {
            super::tabs_menu::tab_act(win, a);
            true
        }
        None => false,
    }
}

/// What a key does to tabs, pressed in a list; None: nothing (the key is the list's).
fn tab_key(win: WinId, name: &str, ctrl: bool, shift: bool, alt: bool) -> Option<super::tabs_menu::TA> {
    use super::tabs_menu::TA;
    let c = combo_of(ctrl, shift, alt, name);
    // pressed in a list, not the search box (`dispatch`'s `in_list`)
    let in_list = !super::keys::search_focused(win);
    let (split, n, cur) = state::store().with_untracked(|s| {
        let w = s.wins.iter().find(|w| w.id == win);
        (w.and_then(|w| w.tabs.get(w.cur)).is_some_and(|t| t.root.leaves().len() > 1), w.map_or(0, |w| w.tabs.len()), w.map_or(0, |w| w.cur))
    });
    if n == 0 {
        return None;
    }
    for (id, ..) in KEYS {
        if binding(id) != c {
            continue;
        }
        if matches!(id, "copy_other" | "move_other") && !(in_list && split) || id == "result_tab" && !in_list {
            continue;
        }
        return Some(TA::Key(id));
    }
    let dir = |s: &str| match s {
        "Left" => 0,
        "Right" => 1,
        "Up" => 2,
        _ => 3,
    };
    let digit = name.len() == 1 && name.as_bytes()[0].is_ascii_digit() && name != "0";
    match name {
        "PgUp" | "PgDn" if ctrl && !shift && !alt => Some(TA::Goto((cur + if name == "PgDn" { 1 } else { n - 1 }) % n)),
        _ if digit && ctrl && !shift && !alt => {
            let d = name.parse::<usize>().unwrap_or(1);
            Some(TA::Goto(if d == 9 { n - 1 } else { (d - 1).min(n - 1) }))
        }
        _ if digit && alt && !ctrl && !shift && split => Some(TA::FocusN(name.parse::<usize>().unwrap_or(1) - 1)),
        "Left" | "Right" | "Up" | "Down" if ctrl && alt && !shift && split => Some(TA::FocusDir(dir(name))),
        "Left" | "Right" | "Up" | "Down" if ctrl && shift && !alt && split && in_list => Some(TA::MoveDir(dir(name))),
        _ => None,
    }
}

/// The commands with a shortcut that can be changed: (id, default, label key).
pub(crate) const KEYS: [(&str, &str, &str); 18] = [
    ("new_tab", "Ctrl+T", "tab.new"),
    ("close_tab", "Ctrl+Shift+W", "tab.close"),
    ("close_pane", "Ctrl+W", "layout.close_pane"),
    ("reopen", "Ctrl+Shift+T", "tab.reopen"),
    ("next", "Ctrl+Tab", "keys.next"),
    ("prev", "Ctrl+Shift+Tab", "keys.prev"),
    ("move_left", "Ctrl+Shift+PgUp", "keys.move_left"),
    ("move_right", "Ctrl+Shift+PgDn", "keys.move_right"),
    ("duplicate", "Ctrl+Shift+D", "tab.duplicate"),
    ("unfuse", "Ctrl+Shift+U", "tab.unfuse"),
    ("rename", "Ctrl+F2", "tab.rename"),
    ("search", "Ctrl+Shift+A", "tabs.search"),
    ("split_right", "Ctrl+\\", "tab.split_right"),
    ("split_below", "Ctrl+Shift+\\", "tab.split_below"),
    ("zoom", "Ctrl+Shift+M", "layout.zoom"),
    ("copy_other", "Shift+F5", "layout.copy_other"),
    ("move_other", "Shift+F6", "layout.move_other"),
    ("result_tab", "Ctrl+Shift+Enter", "act.open_parent_tab"),
];

/// The key bound to command `id` (the user's, else the default).
pub(crate) fn binding(id: &str) -> String {
    match state::store().with_untracked(|s| s.prefs.tp.keys.get(id).cloned()) {
        Some(b) => b,
        None => KEYS.iter().find(|k| k.0 == id).map_or(String::new(), |k| k.1.to_string()),
    }
}

/// A shortcut's name as the bindings write it ("Ctrl+Shift+T").
pub(crate) fn combo_of(ctrl: bool, shift: bool, alt: bool, name: &str) -> String {
    let mut s = String::new();
    for (on, m) in [(ctrl, "Ctrl+"), (shift, "Shift+"), (alt, "Alt+")] {
        if on {
            s += m;
        }
    }
    s + name
}

/// A key's name as the bindings write it, from its physical code (`combo_of`'s virtual keys).
pub(crate) fn key_name(code: &str) -> Option<String> {
    if let Some(c) = code.strip_prefix("Key").filter(|c| c.len() == 1) {
        return Some(c.to_string());
    }
    if let Some(d) = code.strip_prefix("Digit").filter(|c| c.len() == 1) {
        return Some(d.to_string());
    }
    if code.len() >= 2 && code.starts_with('F') && code[1..].parse::<u8>().is_ok_and(|n| (1..=24).contains(&n)) {
        return Some(code.to_string());
    }
    Some(
        match code {
            "Tab" => "Tab",
            "PageUp" => "PgUp",
            "PageDown" => "PgDn",
            "ArrowLeft" => "Left",
            "ArrowRight" => "Right",
            "ArrowUp" => "Up",
            "ArrowDown" => "Down",
            "Enter" | "NumpadEnter" => "Enter",
            "Delete" => "Del",
            "Insert" => "Ins",
            "Home" => "Home",
            "End" => "End",
            "Space" => "Space",
            "Backspace" => "Backspace",
            "Backslash" | "IntlBackslash" => "\\",
            "Comma" => ",",
            "Period" => ".",
            "Slash" => "/",
            "Semicolon" => ";",
            "BracketLeft" => "[",
            "BracketRight" => "]",
            "Quote" => "'",
            "Backquote" => "`",
            "Equal" => "=",
            "Minus" => "-",
            _ => return None,
        }
        .to_string(),
    )
}

/// The menu bar's Tabs menu (`native_tabs.rs` `tabs_bar_menu` → `tabs_menu`): its entries, each doing its
/// `tab_act` (`menubar.rs` shows them under the Tabs label, with a check column).
pub(crate) fn bar_menu(win: WinId) -> Vec<super::menu::Item> {
    super::tabs_menu::tabs_menu(win)
}

/// File > Exit: close window `win` as its close button does (`WM_CLOSE`: the session written, tabs kept).
pub(crate) fn close_window(win: WinId) {
    windows::close_request(win);
}
