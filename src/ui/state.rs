//! The NSH frontend's shared state (`docs/nsh-port.md`): windows → tabs → split trees of panes, the settings, and
//! per pane its search, its results and its list's scroll/selection. Three signals, by how often they change:
//!
//! - [`store`]: windows, tabs, panes' searches and views, settings. Changes on user actions.
//! - [`results`]: per pane, the search on screen (sequence, match count, row generation, errors).
//! - [`lists`]: per pane, the list's scroll position, size, selection, hover. Changes every frame while scrolling.
//!
//! Everything else (row pages, icons, thumbnails) lives in caches outside the reactive graph, and a generation
//! number in `results` tells bindings when to read them again.
//!
//! The serde types (`TabOpts`, `TabPrefs`, `PaneSpec`, `NodeSpec`, `TabSpec`, `Group`, `Session`) are the old
//! frontend's, field for field: `session.json`, `workspaces.json` and the `tabs` setting stay readable both ways.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use nsh_core::prelude::*;
use serde::{Deserialize, Serialize};

use crate::SearchArgs;

pub(crate) type PaneId = usize;
pub(crate) type WinId = usize;

// ---- geometry -----------------------------------------------------------------------------------------------

/// A rectangle in the window, in points (the old code's `RECT` in CSS px).
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub(crate) struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}
impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }
    /// From edges, as the old `RECT { left, top, right, bottom }`.
    pub fn ltrb(l: f32, t: f32, r: f32, b: f32) -> Rect {
        Rect { x: l, y: t, w: r - l, h: b - t }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
}

// ---- split trees (native.rs `Node`) -------------------------------------------------------------------------

/// How a tab's room is shared: one pane, or two parts side by side (`vert`) or stacked. `shown` is the share `a`
/// has on screen, springing (at `vel`) toward `ratio`.
#[derive(Clone, PartialEq, Debug)]
pub(crate) enum Node {
    Leaf(PaneId),
    Split { id: usize, vert: bool, ratio: f64, shown: f64, vel: f64, a: Box<Node>, b: Box<Node> },
}

/// Where a dragged tab or pane lands: on a side of a pane (0 left, 1 right, 2 top, 3 bottom), of the whole tab, or
/// in the tab strip at an index.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Dock {
    Pane(PaneId, u8),
    Root(u8),
    Strip(usize),
}

impl Node {
    pub fn is(&self, leaf: PaneId) -> bool {
        matches!(self, Node::Leaf(l) if *l == leaf)
    }
    pub fn leaves(&self) -> Vec<PaneId> {
        match self {
            Node::Leaf(l) => vec![*l],
            Node::Split { a, b, .. } => [a.leaves(), b.leaves()].concat(),
        }
    }
    pub fn split_off(me: Node, side: u8, new: Node, id: usize) -> Node {
        let (a, b, shown) = if side % 2 == 0 { (new, me, 0.0) } else { (me, new, 1.0) };
        Node::Split { id, vert: side < 2, ratio: 0.5, shown, vel: 0.0, a: Box::new(a), b: Box::new(b) }
    }
    pub fn insert(&mut self, target: PaneId, side: u8, sub: &mut Option<Node>, id: usize) -> bool {
        match self {
            Node::Leaf(l) if *l == target => {
                let Some(new) = sub.take() else { return false };
                *self = Node::split_off(Node::Leaf(target), side, new, id);
                true
            }
            Node::Leaf(_) => false,
            Node::Split { a, b, .. } => a.insert(target, side, sub, id) || b.insert(target, side, sub, id),
        }
    }
    pub fn dock(&mut self, sub: Node, to: Dock, id: usize) {
        match to {
            Dock::Pane(t, side) => {
                self.insert(t, side, &mut Some(sub), id);
            }
            Dock::Root(side) => {
                let old = std::mem::replace(self, Node::Leaf(0));
                *self = Node::split_off(old, side, sub, id);
            }
            Dock::Strip(_) => {}
        }
    }
    pub fn settle(&mut self) {
        if let Node::Split { ratio, shown, vel, a, b, .. } = self {
            (*shown, *vel) = (*ratio, 0.0);
            a.settle();
            b.settle();
        }
    }
    pub fn detach(&mut self, leaf: PaneId) -> bool {
        let rest = match self {
            Node::Split { a, b, .. } if a.is(leaf) => std::mem::replace(&mut **b, Node::Leaf(0)),
            Node::Split { a, b, .. } if b.is(leaf) => std::mem::replace(&mut **a, Node::Leaf(0)),
            Node::Split { a, b, .. } => return a.detach(leaf) || b.detach(leaf),
            Node::Leaf(_) => return false,
        };
        *self = rest;
        true
    }
    pub fn collapse(&mut self, leaf: PaneId) -> bool {
        match self {
            Node::Split { a, ratio, .. } if a.is(leaf) => *ratio = 0.0,
            Node::Split { b, ratio, .. } if b.is(leaf) => *ratio = 1.0,
            Node::Split { a, b, .. } => return a.collapse(leaf) || b.collapse(leaf),
            Node::Leaf(_) => return false,
        }
        true
    }
    pub fn settled(&self, leaf: PaneId) -> Option<bool> {
        match self {
            Node::Split { a, b, ratio, shown, vel, .. } if a.is(leaf) || b.is(leaf) => Some(shown == ratio && *vel == 0.0),
            Node::Split { a, b, .. } => a.settled(leaf).or_else(|| b.settled(leaf)),
            Node::Leaf(_) => None,
        }
    }
    pub fn moving(&self) -> bool {
        match self {
            Node::Leaf(_) => false,
            Node::Split { ratio, shown, vel, a, b, .. } => shown != ratio || *vel != 0.0 || a.moving() || b.moving(),
        }
    }
    pub fn set_ratio(&mut self, sid: usize, r: f64) {
        if let Node::Split { id, ratio, shown, vel, a, b, .. } = self {
            if *id == sid {
                (*ratio, *shown, *vel) = (r, r, 0.0);
            } else {
                a.set_ratio(sid, r);
                b.set_ratio(sid, r);
            }
        }
    }
    /// One animation step of `dt` seconds; true while anything still moves.
    pub fn animate(&mut self, dt: f64) -> bool {
        match self {
            Node::Leaf(_) => false,
            Node::Split { ratio, shown, vel, a, b, .. } => spring(shown, vel, *ratio, dt, 22.0, 0.0005) | a.animate(dt) | b.animate(dt),
        }
    }
    /// The panes' boxes in `r` (`leaves`: pane, box) and the gaps between them (`gutters`: split id, the split's
    /// box, the gap, side by side). `fold`: folded panes and the height they keep (their caption).
    pub fn place(&self, r: Rect, gap: f32, fold: (&[PaneId], f32), leaves: &mut Vec<(PaneId, Rect)>, gutters: &mut Vec<(usize, Rect, Rect, bool)>) {
        match self {
            Node::Leaf(id) => leaves.push((*id, r)),
            Node::Split { id, vert, shown, a, b, .. } => {
                let len = (if *vert { r.w } else { r.h } - gap).max(0.0);
                let folded = |n: &Node| matches!(n, Node::Leaf(l) if fold.0.contains(l));
                let k = match (folded(a), folded(b)) {
                    (true, false) => fold.1.min(len),
                    (false, true) => (len - fold.1).max(0.0),
                    _ => (len as f64 * shown.clamp(0.0, 1.0)).round() as f32,
                };
                let (ra, g, rb) = if *vert {
                    (Rect { w: k, ..r }, Rect { x: r.x + k, w: gap, ..r }, Rect { x: r.x + k + gap, w: r.w - k - gap, ..r })
                } else {
                    (Rect { h: k, ..r }, Rect { y: r.y + k, h: gap, ..r }, Rect { y: r.y + k + gap, h: r.h - k - gap, ..r })
                };
                gutters.push((*id, r, g, *vert));
                a.place(ra, gap, fold, leaves, gutters);
                b.place(rb, gap, fold, leaves, gutters);
            }
        }
    }
}

/// A critically damped spring (`w` rad/s) moving `x` (speed `v`) toward `to` over `dt`, in 2 ms substeps;
/// snapped within `snap`. True while it moves.
pub(crate) fn spring(x: &mut f64, v: &mut f64, to: f64, dt: f64, w: f64, snap: f64) -> bool {
    if *x == to && *v == 0.0 {
        return false;
    }
    let n = (dt / 0.002).ceil().max(1.0);
    let h = dt / n;
    for _ in 0..n as usize {
        let a = -2.0 * w * *v - w * w * (*x - to);
        *v += a * h;
        *x += *v * h;
    }
    if (*x - to).abs() < snap && v.abs() < snap * 10.0 {
        (*x, *v) = (to, 0.0);
        return false;
    }
    true
}

/// Ease-out cubic of `t` in 0..1.
pub(crate) fn ease_out(t: f64) -> f64 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

// ---- saved shapes (native_tabs.rs, unchanged) ---------------------------------------------------------------

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}
pub(crate) fn new_uid() -> u64 {
    static N: std::sync::LazyLock<AtomicU64> = std::sync::LazyLock::new(|| AtomicU64::new(now_ms() << 12));
    N.fetch_add(1, Ordering::Relaxed)
}

/// What a tab has of its own beyond its panes. The ones not saved are about this run only.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub(crate) struct TabOpts {
    pub title: Option<String>,
    pub color: Option<u32>,
    pub icon: Option<String>,
    pub pinned: bool,
    pub locked: bool,
    pub muted: bool,
    pub live: bool,
    pub scope: Option<String>,
    pub group: Option<u64>,
    pub sync: bool,
    pub link: bool,
    pub compare: bool,
    pub navsync: bool,
    #[serde(skip)]
    pub zoom: Option<PaneId>,
    #[serde(skip)]
    pub folded: Vec<PaneId>,
    #[serde(skip)]
    pub asleep: Option<(NodeSpec, usize)>,
    #[serde(skip)]
    pub dot: bool,
    #[serde(skip)]
    pub seen: u64,
}

/// How the tab strip looks and behaves, kept with the settings ("tabs").
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub(crate) struct TabPrefs {
    pub fused: u8,
    pub color_style: u8,
    pub width: u8,
    pub fit: u8,
    pub pos: u8,
    pub close: u8,
    pub icons: bool,
    pub path: bool,
    pub font: u8,
    pub still: bool,
    pub count: bool,
    pub busy: bool,
    pub dots: bool,
    pub drive_color: bool,
    pub rules: Vec<(String, u32)>,
    pub mru: bool,
    pub captions: bool,
    pub sounds: bool,
    pub start: u8,
    pub startup: Vec<String>,
    pub sleep: usize,
    pub keys: HashMap<String, String>,
    pub cards: bool,
}
impl Default for TabPrefs {
    fn default() -> Self {
        TabPrefs {
            fused: 1 | 2,
            color_style: 0,
            width: 1,
            fit: 0,
            pos: 0,
            close: 0,
            icons: true,
            path: false,
            font: 1,
            still: false,
            count: false,
            busy: true,
            dots: true,
            drive_color: false,
            rules: Vec::new(),
            mru: false,
            captions: true,
            sounds: false,
            start: 3,
            startup: Vec::new(),
            sleep: 0,
            keys: HashMap::new(),
            cards: true,
        }
    }
}

/// A pane as saved: what it lists, its history, its view, where it was scrolled to (size 0: the defaults).
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub(crate) struct PaneSpec {
    pub q: String,
    pub hist: Vec<String>,
    pub at: usize,
    pub grid: bool,
    pub size: i32,
    pub sort: String,
    pub dir: String,
    pub cat: String,
    pub y: f64,
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub(crate) enum NodeSpec {
    Leaf(PaneSpec),
    Split { vert: bool, ratio: f64, a: Box<NodeSpec>, b: Box<NodeSpec> },
}
impl Default for NodeSpec {
    fn default() -> Self {
        NodeSpec::Leaf(PaneSpec::default())
    }
}
impl NodeSpec {
    pub fn leaves(&self) -> Vec<&PaneSpec> {
        match self {
            NodeSpec::Leaf(p) => vec![p],
            NodeSpec::Split { a, b, .. } => [a.leaves(), b.leaves()].concat(),
        }
    }
}
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub(crate) struct TabSpec {
    pub root: NodeSpec,
    pub focus: usize,
    pub o: TabOpts,
}
impl TabSpec {
    pub fn folder(q: &str) -> TabSpec {
        TabSpec { root: NodeSpec::Leaf(PaneSpec { q: q.into(), ..Default::default() }), ..Default::default() }
    }
}
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub(crate) struct Group {
    pub id: u64,
    pub name: String,
    pub color: u32,
    pub folded: bool,
}
/// A window's tabs, as saved, sent to another window, or kept as a workspace.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub(crate) struct Session {
    pub tabs: Vec<TabSpec>,
    pub cur: usize,
    pub groups: Vec<Group>,
}

// ---- the store ----------------------------------------------------------------------------------------------

/// One tab: its split tree, the focused pane, its strip animation (`x` springing at `v` to `to`), and its options.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Tab {
    pub root: Node,
    pub focus: PaneId,
    pub x: f64,
    pub v: f64,
    pub to: f64,
    pub born: Option<Instant>,
    pub uid: u64,
    pub used: u64,
    pub o: TabOpts,
}
impl Tab {
    pub fn new(pane: PaneId) -> Tab {
        Tab { root: Node::Leaf(pane), focus: pane, x: f64::NAN, v: 0.0, to: 0.0, born: None, uid: new_uid(), used: 0, o: TabOpts::default() }
    }
}

/// One Mosaic window (an NSH `window()` with id `w{id}`).
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Win {
    pub id: WinId,
    /// Its command line (`--at`, `--tabs-json`, `--save <hwnd>`, ...).
    pub args: Vec<String>,
    pub tabs: Vec<Tab>,
    pub cur: usize,
    pub groups: Vec<Group>,
    pub closed: Vec<(TabSpec, usize)>,
    /// Bumped on every tab switch: `Tab::used`.
    pub tick: u64,
    /// The window's client size (points).
    pub size: (f32, f32),
    /// A window opened from another (a tab dragged out): never writes the session.
    pub secondary: bool,
}

/// One pane's search and view (what `View` swapped in and out of `Ui` in the old code).
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Pane {
    pub id: PaneId,
    pub win: WinId,
    /// What the controls say.
    pub args: SearchArgs,
    /// Folders / searches visited and where we are in them.
    pub hist: (Vec<String>, usize),
    pub grid: bool,
    /// Grid tile size (CSS px).
    pub size: i32,
    /// Where a restored pane scrolls to once its first result lands.
    pub want_y: Option<f64>,
}

/// The settings (`native.json`), as the old `Ui` fields of the same names.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Prefs {
    pub smooth: bool,
    pub folded: bool,
    pub folder_color: bool,
    /// File names with their extension (off: `report` for `report.pdf`, as Explorer can).
    pub show_ext: bool,
    /// Item check boxes: on the items pointed at or selected, clicked to add or take out one.
    pub checks: bool,
    /// Typing in the list goes to the search box (off: it selects the item starting so, as Explorer).
    pub type_search: bool,
    /// Group by: the list in groups of the column it's sorted by (when that's one of `support::GROUPS`).
    pub grouped: bool,
    pub folder_icons: u8,
    pub folder_style: u8,
    pub link_arrow: u8,
    pub link_size: u8,
    pub browse: u8,
    pub timestamps: bool,
    pub colw: (f64, [i32; crate::support::NCOL - 2]),
    /// The list's columns hidden (a bit each; never Name).
    pub col_off: u8,
    pub def_view: (bool, i32),
    pub windows: bool,
    pub show_pv: bool,
    pub pv_w: i32,
    pub show_side: bool,
    pub tp: TabPrefs,
    /// The search toggles every new pane starts with.
    pub toggles: SearchArgs,
    /// Settings this frontend doesn't model itself (sidebar, save_dialog, explorer, dialog_apps, save_dir, place,
    /// save_place, ...): written back as read.
    pub rest: HashMap<String, String>,
}

pub(crate) const MIN_SIZE: i32 = 32;
pub(crate) const MAX_SIZE: i32 = 256;

impl Prefs {
    pub fn load() -> Prefs {
        let st = crate::support::load_settings();
        let get = |k: &str| st.get(k).cloned().unwrap_or_default();
        let size = get("size").parse().unwrap_or(70).clamp(MIN_SIZE, MAX_SIZE);
        Prefs {
            smooth: get("smooth") == "1",
            folded: get("folded") != "0",
            folder_color: get("folder_color") == "1",
            show_ext: get("show_ext") != "0",
            checks: get("checks") == "1",
            type_search: get("type_search") == "1",
            grouped: get("group") == "1",
            folder_icons: get("folder_icons").parse().map_or(2, |v: u8| v.min(2)),
            folder_style: get("folder_style").parse().map_or(0, |v: u8| v.min(2)),
            link_arrow: get("link_arrow").parse().map_or(0, |v: u8| v.min(9)),
            link_size: get("link_size").parse().map_or(70, |v: u8| v.clamp(50, 200)),
            browse: get("browse").parse().unwrap_or(1).min(2),
            timestamps: get("timestamps") == "1",
            colw: crate::support::parse_cols(&get("cols")),
            col_off: get("col_off").parse().map_or(crate::support::COLS_OFF, |v: u8| v & !1),
            def_view: (get("view") != "list", size),
            windows: get("windows_view") == "1",
            show_pv: get("preview") != "0",
            pv_w: get("pvw").parse().unwrap_or(240),
            show_side: get("side") != "0",
            tp: serde_json::from_str(&get("tabs")).unwrap_or_default(),
            toggles: SearchArgs {
                q: String::new(),
                cat: String::new(),
                sort: "name".into(),
                dir: "asc".into(),
                meta: String::new(),
                tags: get("tags") != "0",
                content: get("content") == "1",
                match_case: get("match_case") == "1",
                whole_word: get("whole_word") == "1",
                regex: get("regex") == "1",
                diacritics: get("diacritics") == "1",
                hidden: get("hidden") != "0",
                system: get("system") == "1",
            },
            rest: st,
        }
    }

    /// Writes `native.json` with the same keys the old frontend writes. `extra` overrides keys owned by other
    /// modules (sidebar prefs, Save window settings, window placement).
    pub fn save(&self, extra: &[(&str, String)]) {
        let p = crate::support::settings_path();
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        let a = &self.toggles;
        let mut m: HashMap<String, String> = self.rest.clone();
        for (k, v) in [
            ("view", (if self.def_view.0 { "grid" } else { "list" }).to_string()),
            ("size", self.def_view.1.to_string()),
            ("windows_view", (self.windows as u8).to_string()),
            ("preview", (self.show_pv as u8).to_string()),
            ("pvw", self.pv_w.to_string()),
            ("cols", format!("{:.4},{}", self.colw.0, self.colw.1.map(|w| w.to_string()).join(","))),
            ("col_off", self.col_off.to_string()),
            ("smooth", (self.smooth as u8).to_string()),
            ("folded", (self.folded as u8).to_string()),
            ("folder_color", (self.folder_color as u8).to_string()),
            ("show_ext", (self.show_ext as u8).to_string()),
            ("checks", (self.checks as u8).to_string()),
            ("type_search", (self.type_search as u8).to_string()),
            ("group", (self.grouped as u8).to_string()),
            ("folder_icons", self.folder_icons.to_string()),
            ("folder_style", self.folder_style.to_string()),
            ("link_arrow", self.link_arrow.to_string()),
            ("link_size", self.link_size.to_string()),
            ("browse", self.browse.to_string()),
            ("side", (self.show_side as u8).to_string()),
            ("tags", (a.tags as u8).to_string()),
            ("content", (a.content as u8).to_string()),
            ("match_case", (a.match_case as u8).to_string()),
            ("whole_word", (a.whole_word as u8).to_string()),
            ("regex", (a.regex as u8).to_string()),
            ("diacritics", (a.diacritics as u8).to_string()),
            ("hidden", (a.hidden as u8).to_string()),
            ("system", (a.system as u8).to_string()),
            ("timestamps", (self.timestamps as u8).to_string()),
            ("theme", super::theme::name()),
            ("lang", crate::i18n::lang()),
            ("tabs", serde_json::to_string(&self.tp).unwrap_or_default()),
        ] {
            m.insert(k.to_string(), v);
        }
        // a window's place and a Save/Open window's are each written only by their own kind (another process may
        // have changed the other since this one read the settings): the other kept as the file has it now
        let fresh = |k: &str, m: &mut HashMap<String, String>| match crate::support::load_settings().remove(k) {
            Some(v) => _ = m.insert(k.to_string(), v),
            None => _ = m.remove(k),
        };
        let dialog = std::env::args().any(|a| a == "--file-windows" || a == "--icons");
        if super::save::active() || dialog {
            fresh("place", &mut m);
        }
        if !super::save::active() || dialog {
            fresh("save_place", &mut m);
        }
        for (k, v) in extra {
            m.insert(k.to_string(), v.clone());
        }
        let new = serde_json::to_string(&m).unwrap_or_default();
        if std::fs::read_to_string(&p).ok().as_deref() != Some(new.as_str()) {
            let _ = crate::write_safe(p, new);
        }
    }
}

/// Everything that changes on user actions.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Store {
    pub wins: Vec<Win>,
    pub panes: HashMap<PaneId, Pane>,
    pub prefs: Prefs,
    pub next_pane: PaneId,
    pub next_win: WinId,
    /// Split ids handed out.
    pub splits: usize,
}
impl Default for Store {
    fn default() -> Self {
        Store { wins: Vec::new(), panes: HashMap::new(), prefs: Prefs::load(), next_pane: 0, next_win: 0, splits: 0 }
    }
}

/// Per pane: the search on screen.
#[derive(Clone, Default, PartialEq, Debug)]
pub(crate) struct Result {
    pub seq: u64,
    /// What the rows on screen came from (pages are fetched with these).
    pub shown: Option<SearchArgs>,
    /// Rows: the result's items, and Group by's headings among them.
    pub matches: usize,
    /// Group by's headings among the rows (not items).
    pub groups: usize,
    /// Bumped whenever the rows change (bindings that show rows read it).
    pub gen: u64,
    pub error: Option<String>,
    /// Its search hasn't answered yet: since when.
    pub busy: Option<Instant>,
    /// The search terms, for highlighting (`native.rs` `terms`).
    pub terms: Vec<Vec<u16>>,
    /// The index's object count and change counter when the rows were fetched.
    pub objects: usize,
    pub changes: u64,
    pub version: Option<u64>,
}

/// Per pane: the list's scroll and selection.
#[derive(Clone, Default, PartialEq, Debug)]
pub(crate) struct List {
    pub y: f64,
    pub target: f64,
    /// A glide in progress: where it started, and when.
    pub glide: Option<(f64, Instant)>,
    /// The list view's size.
    pub w: f32,
    pub h: f32,
    /// Selected rows as sorted, disjoint inclusive ranges.
    pub sel: Vec<(usize, usize)>,
    pub focus: Option<usize>,
    pub anchor: Option<usize>,
    pub hover: Option<usize>,
    pub sb_hot: bool,
    pub sb_drag: Option<f32>,
}
impl List {
    pub fn has(&self, i: usize) -> bool {
        self.sel.iter().any(|&(a, b)| a <= i && i <= b)
    }
    pub fn count(&self) -> usize {
        self.sel.iter().map(|&(a, b)| b - a + 1).sum()
    }
}

#[derive(Clone, Default, PartialEq)]
pub(crate) struct Results(pub HashMap<PaneId, Result>);
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Lists(pub HashMap<PaneId, List>);

pub(crate) fn store() -> Signal<Store> {
    global::<Store>()
}
pub(crate) fn results() -> Signal<Results> {
    global::<Results>()
}
pub(crate) fn lists() -> Signal<Lists> {
    global::<Lists>()
}

// ---- accessors (tracked where read, unless named `_untracked`) ----------------------------------------------

pub(crate) fn update_prefs(f: impl FnOnce(&mut Prefs)) {
    store().update(|s| f(&mut s.prefs));
}
pub(crate) fn pane(id: PaneId) -> Option<Pane> {
    store().with(|s| s.panes.get(&id).cloned())
}
pub(crate) fn pane_untracked(id: PaneId) -> Option<Pane> {
    store().with_untracked(|s| s.panes.get(&id).cloned())
}
pub(crate) fn update_pane(id: PaneId, f: impl FnOnce(&mut Pane)) {
    store().update(|s| {
        if let Some(p) = s.panes.get_mut(&id) {
            f(p)
        }
    });
}
pub(crate) fn update_win(id: WinId, f: impl FnOnce(&mut Win)) {
    store().update(|s| {
        if let Some(w) = s.wins.iter_mut().find(|w| w.id == id) {
            f(w)
        }
    });
}
/// The focused pane of window `id`'s current tab.
pub(crate) fn focus_of(id: WinId) -> Option<PaneId> {
    store().with(|s| s.wins.iter().find(|w| w.id == id).and_then(|w| w.tabs.get(w.cur)).map(|t| t.focus))
}
pub(crate) fn focus_untracked(id: WinId) -> Option<PaneId> {
    store().with_untracked(|s| s.wins.iter().find(|w| w.id == id).and_then(|w| w.tabs.get(w.cur)).map(|t| t.focus))
}
pub(crate) fn result(id: PaneId) -> Result {
    results().with(|r| r.0.get(&id).cloned().unwrap_or_default())
}
pub(crate) fn update_result(id: PaneId, f: impl FnOnce(&mut Result)) {
    results().update(|r| f(r.0.entry(id).or_default()));
}
pub(crate) fn list(id: PaneId) -> List {
    lists().with(|l| l.0.get(&id).cloned().unwrap_or_default())
}
pub(crate) fn list_untracked(id: PaneId) -> List {
    lists().with_untracked(|l| l.0.get(&id).cloned().unwrap_or_default())
}
pub(crate) fn update_list(id: PaneId, f: impl FnOnce(&mut List)) {
    lists().update(|l| f(l.0.entry(id).or_default()));
}
