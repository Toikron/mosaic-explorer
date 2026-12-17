//! The tab strip (`native_tabs.rs`: `Face`, `face`, `flow`, `place_strip`, `strip_index`, `on_strip`,
//! `scroll_strip`, `reveal_tab`, `paint_strip`, `draw_face`, `mini`; the hover card and the Ctrl+Tab switcher:
//! `card_*`, `mru_switch`): along the top (in the menu row, standing on the toolbar), along the bottom, or down
//! the left side. Drawn on a canvas, as the old one was, with the same numbers.

use std::collections::HashMap;
use std::f32::consts::PI;
use std::time::Instant;

use nsh_core::canvas::{CanvasTextBaseline, LineCap, LineJoin};
use nsh_core::prelude::*;

use super::state::{self, Node, NodeSpec, Pane, PaneId, Prefs, Rect, TabPrefs, Win, WinId};
use super::tabs::{self, fx, fx_untracked, lay_memo, update_fx, Grab, Hit, Lay, WinFx, TAB_IN, TAB_OUT};
use super::theme::{hex, mix, now};

// ---- what a tab shows --------------------------------------------------------------------------------------------

/// The colours a tab or a group can wear (0xRRGGBB), with their names' keys.
pub(crate) const PALETTE: [(u32, &str); 12] = [
    (0xE5484D, "color.red"),
    (0xF2994A, "color.orange"),
    (0xF5C542, "color.yellow"),
    (0x8BC34A, "color.lime"),
    (0x3CB371, "color.green"),
    (0x26A69A, "color.teal"),
    (0x29B6F6, "color.sky"),
    (0x4C8DF6, "color.blue"),
    (0x6E6AF0, "color.indigo"),
    (0xA66CF0, "color.purple"),
    (0xEC6CB9, "color.pink"),
    (0x9AA0A6, "color.grey"),
];
pub(crate) const EMOJI: [&str; 20] = ["📁", "📂", "⭐", "❤️", "🔥", "💼", "🏠", "🎵", "🎬", "📷", "📄", "💻", "🎮", "📦", "🧪", "🛠️", "💡", "🌐", "🔒", "✅"];

/// A tab's colour from its drive (C: blue, D: green…).
pub(crate) fn drive_color(dir: &str) -> Option<u32> {
    let d = dir.chars().next()?.to_ascii_uppercase();
    if !d.is_ascii_alphabetic() || dir.get(1..2) != Some(":") {
        return None;
    }
    Some(match d {
        'C' => 0x4C8DF6,
        'D' => 0x3CB371,
        'E' => 0xF2994A,
        'F' => 0xA66CF0,
        'G' => 0x26A69A,
        _ => PALETTE[d as usize % PALETTE.len()].0,
    })
}
/// A tab's colour from the rules: a path is a folder and all below it, a plain name any folder of that name and
/// all below it. The longest that matches wins.
pub(crate) fn rule_color(rules: &[(String, u32)], dir: &str) -> Option<u32> {
    let d = dir.to_lowercase();
    let hit = |p: &str| {
        let p = p.trim().trim_end_matches('\\').to_lowercase();
        if p.is_empty() {
            false
        } else if p.contains('\\') || p.contains(':') {
            d == p || d.starts_with(&format!("{p}\\"))
        } else {
            d.split('\\').any(|c| c == p)
        }
    };
    rules.iter().filter(|(p, _)| hit(p)).max_by_key(|(p, _)| p.len()).map(|r| r.1)
}
/// Where a tab's place takes its icon from, as the sidebar's: Explorer's own place, or the folder. A search: none.
fn icon_src(q: &str) -> Option<String> {
    // the lists Mosaic makes itself, and Explorer's own place for each (`native.rs` `LISTS`)
    const LISTS: [(&str, &str); 6] = [
        ("home:", "shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}"),
        ("recent:", "shell:recent"),
        ("recent-dirs:", "shell:::{22877a6d-37a1-461a-91b0-dbda5aaebc99}"),
        ("pc:", "shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
        ("net:", "shell:::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}"),
        ("linux:", "shell:::{B2B4A4D1-2754-4140-A2EB-9A76D9D7CDC6}"),
    ];
    match q.trim() {
        "" => Some("shell:::{031E4825-7B94-4dc3-B131-E946B44C8DD5}".into()),
        "home:" => Some("shell:::{F874310E-B6B7-47DC-BC84-B9E6B38F5903}".into()),
        q => LISTS.iter().find(|l| l.0 == q).map(|l| l.1.to_string()).or_else(|| super::search::listed_dir(q)),
    }
}

/// Bumped when a tab's shell icon lands: the strips draw again.
#[derive(Clone, Copy, Default, PartialEq)]
struct TabPics(u64);

thread_local! {
    /// By icon source and screen ratio: the tab's 16 pt shell icon as a `data:` PNG (None: asked, or it has none).
    static PICS: std::cell::RefCell<HashMap<(String, u32), Option<String>>> = std::cell::RefCell::new(HashMap::new());
}

/// The shell icon of `src` for a tab (`tab_icons`, `got_tab_icon`): a PNG `data:` URI of 16 points at the screen's
/// pixels, taken at 3× and box-filtered down (sharper); asked of a shell helper the first time, None till it lands.
fn pic_uri(src: &str) -> Option<String> {
    let r = super::icons::ratio();
    let key = (src.to_string(), r.to_bits());
    let _ = global::<TabPics>().get();
    if let Some(v) = PICS.with(|p| p.borrow().get(&key).cloned()) {
        return v;
    }
    PICS.with(|p| {
        let mut p = p.borrow_mut();
        if p.len() > 300 {
            p.clear();
        }
        p.insert(key.clone(), None);
    });
    let (big, small) = ((48.0 * r).round() as i32, (16.0 * r).round() as i32);
    let s = src.to_string();
    untracked(|| {
        spawn(async move {
            let got = blocking(move || {
                let (tx, rx) = std::sync::mpsc::channel();
                crate::shell::shell_spawn(Box::new(move |dropped| {
                    let _ = tx.send(if dropped { Err(()) } else { Ok(crate::shell::thumbnail(&s, big, true)) });
                }));
                rx.recv().unwrap_or(Err(())).map(|png| png.and_then(|png| crate::support::png_pixels(&png, small)).and_then(|px| data_uri(super::icons::rgba(px))))
            })
            .await
            .unwrap_or(Err(()));
            match got {
                Ok(Some(u)) => {
                    PICS.with(|p| p.borrow_mut().insert(key, Some(u)));
                    global::<TabPics>().update(|x| x.0 += 1);
                }
                Ok(None) => {}
                // the helpers' queue dropped it (newer ones came): asked again when next drawn
                Err(()) => {
                    PICS.with(|p| p.borrow_mut().remove(&key));
                }
            }
        });
    });
    None
}

/// Straight RGBA pixels as a PNG `data:` URI.
fn data_uri((px, w, h): super::icons::Rgba) -> Option<String> {
    if w == 0 || h == 0 {
        return None;
    }
    let mut png = Vec::new();
    {
        let mut e = png::Encoder::new(&mut png, w, h);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        let mut wr = e.write_header().ok()?;
        wr.write_image_data(&px).ok()?;
    }
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(22 + png.len().div_ceil(3) * 4);
    out.push_str("data:image/png;base64,");
    for c in png.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { B64[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    Some(out)
}

pub(crate) fn kind_icon(q: &str) -> &'static str {
    match q.trim() {
        "" => "🗂️",
        "home:" => "🏠",
        "recent:" | "recent-dirs:" => "🕘",
        "pc:" => "💻",
        "net:" => "🌐",
        "linux:" => "🐧",
        q if super::search::listed_dir(q).is_some() => "📁",
        _ => "🔍",
    }
}

/// The names a split tab shows: each pane's; past 4, the first 3 and "+N" for the rest.
fn seg_names(panes: &[(usize, String)]) -> Vec<String> {
    let mut v: Vec<String> = panes.iter().map(|p| p.1.clone()).collect();
    if v.len() > 4 {
        let more = format!("+{}", v.len() - 3);
        v.truncate(3);
        v.push(more);
    }
    v
}
/// Widths for pieces wanting `want` in `room`: those that fit whole keep their width, the rest share what's left.
fn fair(want: &[f32], room: f32) -> Vec<f32> {
    let mut order: Vec<usize> = (0..want.len()).collect();
    order.sort_by(|&a, &b| want[a].total_cmp(&want[b]));
    let (mut out, mut left) = (vec![0.0; want.len()], room);
    for (n, &i) in order.iter().enumerate() {
        out[i] = want[i].min((left / (want.len() - n) as f32).floor());
        left -= out[i];
    }
    out
}
/// `ws` grown to fill `room`: what's to spare shared evenly.
fn spread(mut ws: Vec<f32>, room: f32) -> Vec<f32> {
    let (n, spare) = (ws.len() as i32, (room - ws.iter().sum::<f32>()) as i32);
    if n > 0 && spare > 0 {
        for (j, w) in ws.iter_mut().enumerate() {
            *w += (spare / n + ((j as i32) < spare % n) as i32) as f32;
        }
    }
    ws
}

/// What tab `k`'s focused pane lists.
pub(crate) fn focus_q(w: &Win, panes: &HashMap<PaneId, Pane>, k: usize) -> String {
    let Some(t) = w.tabs.get(k) else { return String::new() };
    match &t.o.asleep {
        Some((r, f)) => {
            let l = r.leaves();
            l.get(*f).or(l.first()).map_or(String::new(), |p| p.q.clone())
        }
        None => panes.get(&t.focus).map_or(String::new(), |p| p.args.q.clone()),
    }
}
pub(crate) fn qname(tp: &TabPrefs, q: &str) -> String {
    match super::search::listed_dir(q).filter(|_| tp.path) {
        Some(d) => d,
        None => tabs::place_name(q),
    }
}
pub(crate) fn tab_name(w: &Win, panes: &HashMap<PaneId, Pane>, tp: &TabPrefs, k: usize) -> String {
    match w.tabs.get(k).and_then(|t| t.o.title.clone()) {
        Some(s) => s,
        None => qname(tp, &focus_q(w, panes, k)),
    }
}
/// Its own colour, else its group's, a rule's, its drive's.
pub(crate) fn tab_color(w: &Win, panes: &HashMap<PaneId, Pane>, tp: &TabPrefs, k: usize) -> Option<u32> {
    let t = w.tabs.get(k)?;
    let dir = || super::search::listed_dir(&focus_q(w, panes, k)).unwrap_or_default();
    t.o.color
        .or_else(|| t.o.group.and_then(|g| w.groups.iter().find(|x| x.id == g)).map(|g| g.color))
        .or_else(|| rule_color(&tp.rules, &dir()))
        .or_else(|| tp.drive_color.then(|| drive_color(&dir())).flatten())
}
/// Pane `p`'s search hasn't answered for a while.
pub(crate) fn pane_busy(p: PaneId) -> bool {
    state::results().with(|r| r.0.get(&p).and_then(|r| r.busy).is_some_and(|b| b.elapsed().as_millis() > 150))
}
/// Its shape as a `Node` of panes numbered from `n` on: to draw it.
fn shape(s: &NodeSpec, n: &mut usize) -> Node {
    match s {
        NodeSpec::Leaf(_) => {
            *n += 1;
            Node::Leaf(*n - 1)
        }
        NodeSpec::Split { vert, ratio, a, b } => {
            let (a, b) = (shape(a, n), shape(b, n));
            Node::Split { id: 0, vert: *vert, ratio: *ratio, shown: *ratio, vel: 0.0, a: Box::new(a), b: Box::new(b) }
        }
    }
}

/// How a tab is drawn: worked out from it and the prefs, also kept by a closing tab while it folds away.
#[derive(Clone, PartialEq)]
pub(crate) struct Face {
    pub name: String,
    /// Its panes' names side by side ([`seg_names`]) instead of `name`.
    pub split: bool,
    /// In `root`: each pane and its place's name.
    pub panes: Vec<(usize, String)>,
    pub root: Node,
    pub color: Option<u32>,
    pub icon: Option<String>,
    /// Where its place's shell icon comes from ([`icon_src`]): drawn instead of `icon` once it has landed.
    pub pic: Option<String>,
    pub pinned: bool,
    pub asleep: bool,
    pub dot: bool,
    pub busy: bool,
    pub count: Option<usize>,
    /// Locked, muted, live, scoped.
    pub marks: String,
    /// Its title is being typed over: the field shows it.
    pub naming: bool,
}

/// How many names tab `k` shows side by side: each pane's, when split tabs show them (at most 4).
fn names_shown(w: &Win, tp: &TabPrefs, k: usize) -> usize {
    let t = &w.tabs[k];
    if tp.fused & 2 == 0 || t.o.title.is_some() || t.o.pinned || tp.pos == 2 {
        return 1;
    }
    let n = match &t.o.asleep {
        Some((r, _)) => r.leaves().len(),
        None => t.root.leaves().len(),
    };
    n.clamp(1, 4)
}

pub(crate) fn face_of(w: &Win, panes: &HashMap<PaneId, Pane>, prefs: &Prefs, naming: Option<usize>, k: usize) -> Face {
    let tp = &prefs.tp;
    let t = &w.tabs[k];
    let (root, names): (Node, Vec<(usize, String)>) = match &t.o.asleep {
        Some((r, _)) => (shape(r, &mut 0), r.leaves().iter().enumerate().map(|(i, p)| (i, qname(tp, &p.q))).collect()),
        None => (t.root.clone(), t.root.leaves().into_iter().map(|p| (p, qname(tp, &panes.get(&p).map_or(String::new(), |v| v.args.q.clone())))).collect()),
    };
    let awake = t.o.asleep.is_none();
    let marks: String = [(t.o.locked, "🔒"), (t.o.muted, "🔕"), (t.o.live, "⚡"), (t.o.scope.is_some(), "◎")].iter().filter(|m| m.0).map(|m| m.1).collect();
    let split = names_shown(w, tp, k) > 1;
    let name = if names.len() > 1 && tp.fused & 2 != 0 && t.o.title.is_none() { names.iter().map(|p| p.1.as_str()).collect::<Vec<_>>().join(" | ") } else { tab_name(w, panes, tp, k) };
    Face {
        name,
        split,
        panes: names,
        root,
        color: tab_color(w, panes, tp, k),
        icon: t.o.icon.clone().or_else(|| tp.icons.then(|| kind_icon(&focus_q(w, panes, k)).to_string())),
        pic: (t.o.icon.is_none() && tp.icons).then(|| icon_src(&focus_q(w, panes, k))).flatten(),
        pinned: t.o.pinned,
        asleep: !awake,
        dot: tp.dots && t.o.dot,
        busy: tp.busy && awake && t.root.leaves().iter().any(|&p| pane_busy(p)),
        count: (tp.count && awake).then(|| state::results().with(|r| r.0.get(&t.focus).map_or(0, |r| r.matches))),
        marks,
        naming: naming == Some(k),
    }
}

// ---- fonts ------------------------------------------------------------------------------------------------------

/// The tab font: (size, line height) for small, normal, large.
pub(crate) fn tab_font(tp: &TabPrefs) -> (f32, f32) {
    [(10.5, 15.0), (12.0, 17.0), (14.0, 20.0)][tp.font.min(2) as usize]
}
pub(crate) fn font_css(size: f32, semi: bool) -> String {
    format!("{}{size}px 'Segoe UI'", if semi { "600 " } else { "" })
}
/// A tab row's height.
pub(crate) fn tab_h(tp: &TabPrefs) -> f32 {
    tab_font(tp).1 + 14.0
}
pub(crate) fn text_w(font: &str, s: &str) -> f32 {
    measure_text(font, s).0.ceil()
}
/// `s` cut with "…" to fit `w`.
pub(crate) fn fit(font: &str, s: &str, w: f32) -> String {
    if text_w(font, s) <= w {
        return s.to_string();
    }
    let cs: Vec<(usize, char)> = s.char_indices().collect();
    let (mut lo, mut hi) = (0, cs.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let t = format!("{}…", &s[..cs.get(mid).map_or(s.len(), |c| c.0)]);
        if text_w(font, &t) <= w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        return if text_w(font, "…") <= w { "…".into() } else { String::new() };
    }
    format!("{}…", &s[..cs.get(lo).map_or(s.len(), |c| c.0)])
}

// ---- the strip's flow ------------------------------------------------------------------------------------------

/// What each button of the strip is.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Item {
    Tab(usize),
    Label(u64),
    Hole,
    Tree(usize, PaneId),
}

/// The strip laid out: tabs, group labels, a hole for a pane dragged in, panes listed under a split tab (left
/// strip); tabs hidden in a folded group (at their label); the +, the ▾ and ‹ › when the tabs don't fit; where
/// tabs show (the rest scrolled away); how tall it is; how far it scrolls and is scrolled.
#[derive(Clone, PartialEq, Default, Debug)]
pub(crate) struct Flow {
    pub items: Vec<(Item, Rect)>,
    pub hidden: Vec<(Item, Rect)>,
    pub plus: Rect,
    pub list: Option<Rect>,
    pub arrows: Option<(Rect, Rect)>,
    pub clip: Rect,
    pub height: f32,
    pub max_scroll: f32,
    pub scroll: f32,
    pub vert: bool,
    /// Laid out at all (the strip is where this flow is).
    pub on: bool,
}

/// What the flow reads.
pub(crate) struct StripCx<'a> {
    pub w: &'a Win,
    pub prefs: &'a Prefs,
    pub hole: Option<usize>,
}
impl StripCx<'_> {
    fn group(&self, g: u64) -> Option<&state::Group> {
        self.w.groups.iter().find(|x| x.id == g)
    }
    fn folded_away(&self, k: usize) -> bool {
        k != self.w.cur && self.w.tabs[k].o.group.and_then(|g| self.group(g)).is_some_and(|g| g.folded)
    }
    fn items(&self) -> Vec<Item> {
        let mut v = Vec::new();
        for k in 0..self.w.tabs.len() {
            if self.hole == Some(k) {
                v.push(Item::Hole);
            }
            let g = self.w.tabs[k].o.group;
            if let Some(g) = g.filter(|&g| k == 0 || self.w.tabs[k - 1].o.group != Some(g)) {
                v.push(Item::Label(g));
            }
            v.push(Item::Tab(k));
        }
        if self.hole.is_some_and(|h| h >= self.w.tabs.len()) {
            v.push(Item::Hole);
        }
        v
    }
}
pub(crate) fn label_text(w: &Win, g: &state::Group) -> String {
    let name = if g.name.is_empty() { "•".to_string() } else { g.name.clone() };
    if g.folded {
        format!("{name} {}", w.tabs.iter().filter(|t| t.o.group == Some(g.id)).count())
    } else {
        name
    }
}

/// The strip laid out in `area` (its top-left, and how much room: the height only bounds a left strip), scrolled
/// by `scroll` (as far as it goes).
pub(crate) fn flow(cx: &StripCx, area: Rect, scroll: f64) -> Flow {
    let tp = &cx.prefs.tp;
    let (fs, _) = tab_font(tp);
    let fr = font_css(fs, false);
    let rh = tab_h(tp);
    let gap = 2.0;
    let items = cx.items();
    let maxw = [140.0, 220.0, 300.0][tp.width.min(2) as usize];
    let label_w = |g: u64| cx.group(g).map_or(30.0, |g| text_w(&fr, &label_text(cx.w, g)) + 24.0);
    let mut f = Flow { plus: area, clip: area, height: rh, vert: tp.pos == 2, on: true, ..Default::default() };
    if tp.pos == 2 {
        // down the left side: a row each, a split tab's panes under it
        let (x0, x1) = (area.x + 6.0, area.right() - 6.0);
        let mut y = area.y + 6.0;
        let mut label_at: HashMap<u64, Rect> = HashMap::new();
        for it in items {
            let r = Rect::ltrb(x0, y, x1, y + rh);
            match it {
                Item::Tab(k) if cx.folded_away(k) => {
                    let lr = cx.w.tabs[k].o.group.and_then(|g| label_at.get(&g).copied()).unwrap_or(r);
                    f.hidden.push((Item::Tab(k), lr));
                    continue;
                }
                Item::Tab(k) => {
                    let indent = if cx.w.tabs[k].o.group.is_some() { 10.0 } else { 0.0 };
                    f.items.push((Item::Tab(k), Rect::ltrb(x0 + indent, r.y, r.right(), r.bottom())));
                    y += rh + gap;
                    let t = &cx.w.tabs[k];
                    let leaves = t.root.leaves();
                    if t.o.asleep.is_none() && leaves.len() > 1 {
                        for p in leaves {
                            f.items.push((Item::Tree(k, p), Rect::ltrb(x0 + indent + 22.0, y, x1, y + rh - 6.0)));
                            y += rh - 6.0;
                        }
                        y += gap;
                    }
                    continue;
                }
                Item::Label(g) => {
                    label_at.insert(g, r);
                }
                Item::Hole | Item::Tree(..) => {}
            }
            f.items.push((it, r));
            y += rh + gap;
        }
        f.plus = Rect::new(x0, y, 28.0, 28.0);
        y += 28.0 + 6.0;
        f.height = y - area.y;
        f.max_scroll = (f.height - area.h).max(0.0);
        f.clip = area;
    } else {
        // along the top or bottom
        let pinw = 40.0;
        let width_of = |it: &Item, tw: f32| match it {
            Item::Tab(k) if cx.w.tabs[*k].o.pinned => pinw,
            Item::Tab(_) | Item::Hole => tw, // a split tab too: its panes' names share the width
            Item::Label(g) => label_w(*g),
            Item::Tree(..) => 0.0,
        };
        let shown = |it: &Item| !matches!(it, Item::Tab(k) if cx.folded_away(*k));
        // along the top, the current tab's bottom corners flare out: room for the first one's
        let x0 = area.x + if tp.pos == 0 { 8.0 } else { 0.0 };
        let total = |tw: f32| items.iter().filter(|i| shown(i)).map(|i| width_of(i, tw) + gap).sum::<f32>() + 6.0 + 28.0 + x0 - area.x;
        let room = area.w;
        let mut tw = maxw;
        let mut scroll = false;
        if total(tw) > room {
            match tp.fit {
                0 => {
                    let fixed = total(0.0); // labels, pinned tabs, gaps and the +
                    let n: f32 = items
                        .iter()
                        .map(|i| match i {
                            Item::Hole => 1.0,
                            Item::Tab(k) if shown(i) && !cx.w.tabs[*k].o.pinned => 1.0,
                            _ => 0.0,
                        })
                        .sum();
                    tw = ((room - fixed) / n.max(1.0)).floor().min(maxw);
                    if tw < 56.0 {
                        tw = 56.0_f32.max((maxw / 2.0).floor());
                        scroll = true;
                    }
                }
                1 => scroll = true,
                _ => {}
            }
        }
        let ctl = 26.0;
        let right = if scroll { area.right() - 4.0 * ctl } else { area.right() };
        let (mut x, mut y) = (x0, area.y);
        let mut label_at: HashMap<u64, Rect> = HashMap::new();
        for it in items {
            if let Item::Tab(k) = it {
                if cx.folded_away(k) {
                    let lr = cx.w.tabs[k].o.group.and_then(|g| label_at.get(&g).copied()).unwrap_or(Rect::new(x, y, 0.0, rh));
                    f.hidden.push((Item::Tab(k), lr));
                    continue;
                }
            }
            let wd = width_of(&it, tw);
            if tp.fit == 2 && x > x0 && x + wd > right - 34.0 {
                (x, y) = (x0, y + rh + gap);
            }
            let r = Rect::new(x, y, wd, rh);
            if let Item::Label(g) = it {
                label_at.insert(g, r);
            }
            f.items.push((it, r));
            x += wd + gap;
        }
        f.height = y + rh - area.y;
        if scroll {
            f.clip = Rect::ltrb(area.x, area.y, right, area.y + rh);
            f.max_scroll = (x - right).max(0.0);
            let cy = area.y + ((rh - ctl) / 2.0).floor();
            let b = |i: f32| Rect::new(right + i * ctl, cy, ctl, ctl);
            f.arrows = Some((b(0.0), b(1.0)));
            f.list = Some(b(2.0));
            f.plus = b(3.0);
        } else {
            f.clip = Rect::new(area.x, area.y, area.w, f.height);
            let ns = 28.0;
            let ny = y + ((rh - ns) / 2.0).floor();
            f.plus = Rect::new(x + 4.0, ny, ns, ns);
        }
    }
    // scrolled
    let off = (scroll as f32).round().clamp(0.0, f.max_scroll);
    f.scroll = off;
    let vert = f.vert;
    let mv = |r: Rect| if vert { Rect { y: r.y - off, ..r } } else { Rect { x: r.x - off, ..r } };
    for it in f.items.iter_mut().chain(f.hidden.iter_mut()) {
        it.1 = mv(it.1);
    }
    if f.arrows.is_none() {
        f.plus = mv(f.plus);
    }
    f
}

fn cut(r: Rect, c: Rect) -> Rect {
    Rect::ltrb(r.x.max(c.x), r.y.max(c.y), r.right().min(c.right()), r.bottom().min(c.bottom()))
}
fn grow(r: Rect, d: f32) -> Rect {
    Rect::new(r.x - d, r.y - d, r.w + 2.0 * d, r.h + 2.0 * d)
}
fn seen(r: Rect) -> bool {
    r.w > 0.0 && r.h > 0.0
}

/// What can be clicked in the strip (`place_strip`'s hits).
pub(crate) fn hits(cx: &StripCx, f: &Flow) -> Vec<(Rect, Hit)> {
    let mut hits = Vec::new();
    if !f.on {
        return hits;
    }
    let tp = &cx.prefs.tp;
    let vert = f.vert;
    for &(it, r) in &f.items {
        let vis = cut(r, f.clip);
        let shows = seen(vis);
        match it {
            Item::Tab(k) if shows => {
                let t = &cx.w.tabs[k];
                let narrow = r.w < 80.0 && k != cx.w.cur;
                if tp.close != 2 && !t.o.pinned && !narrow {
                    let x = tabs::tab_x(Rect { h: r.h - if vert { 0.0 } else { 4.0 }, ..r }, 20.0);
                    hits.push((cut(x, f.clip), Hit::TabClose(k)));
                }
                hits.push((vis, Hit::Tab(k)));
            }
            Item::Label(g) if shows => hits.push((vis, Hit::Group(g))),
            Item::Tree(k, p) if shows => hits.push((vis, Hit::TreePane(k, p))),
            _ => {}
        }
    }
    if f.arrows.is_some() || seen(cut(f.plus, f.clip)) {
        hits.push((f.plus, Hit::NewTab));
    }
    if let Some((a, b)) = f.arrows {
        hits.push((a, Hit::Scroll(false)));
        hits.push((b, Hit::Scroll(true)));
    }
    if let Some(l) = f.list {
        hits.push((l, Hit::TabList));
    }
    hits
}

/// Over the strip (a little around it too).
pub(crate) fn on_strip(l: &Lay, x: f32, y: f32) -> bool {
    l.flow.on && grow(l.flow.clip, 6.0).contains(x, y)
}

/// Where in the strip a drop at (x, y) goes: how many of the tabs `count` picks are before it.
pub(crate) fn strip_index(win: WinId, x: f32, y: f32, count: impl Fn(usize) -> bool) -> usize {
    let (slots, vert) = lay_memo(win).with_untracked(|l| (slots_of(&l.flow), l.flow.vert));
    let key = |r: &Rect| if vert { (0.0, r.y + r.h / 2.0) } else { (r.y, r.x + r.w / 2.0) };
    let pt = if vert {
        (0.0, y)
    } else {
        let tops = slots.iter().map(|r| r.y);
        let row = tops.clone().filter(|&t| t <= y).fold(f32::NAN, f32::max);
        let row = if row.is_nan() { slots.iter().map(|r| r.y).fold(f32::INFINITY, f32::min) } else { row };
        (if row.is_finite() { row } else { 0.0 }, x)
    };
    slots.iter().enumerate().filter(|&(k, r)| count(k) && (key(r).0 < pt.0 || key(r).0 == pt.0 && key(r).1 < pt.1)).count()
}
/// Each tab's slot (by index), hidden ones at their group's label.
pub(crate) fn slots_of(f: &Flow) -> Vec<Rect> {
    let mut v: Vec<(usize, Rect)> = f.items.iter().chain(f.hidden.iter()).filter_map(|(it, r)| if let Item::Tab(k) = it { Some((*k, *r)) } else { None }).collect();
    v.sort_by_key(|x| x.0);
    let n = v.last().map_or(0, |x| x.0 + 1);
    let mut out = vec![Rect::default(); n];
    for (k, r) in v {
        out[k] = r;
    }
    out
}
/// Tab slot `i` (or the hole).
pub(crate) fn slot(win: WinId, i: usize) -> Rect {
    lay_memo(win).with_untracked(|l| {
        let hole = l.flow.items.iter().find(|x| x.0 == Item::Hole).map(|x| x.1);
        if let Some(h) = hole.filter(|_| fx_untracked(win, |f| f.hole == Some(i))) {
            return h;
        }
        slots_of(&l.flow).get(i).copied().or(hole).unwrap_or_default()
    })
}

/// Scroll the strip by `d` (points).
pub(crate) fn scroll_strip(win: WinId, d: f32) {
    let max = lay_memo(win).with_untracked(|l| l.flow.max_scroll) as f64;
    update_fx(win, |f| {
        let to = (f.scroll + d as f64).clamp(0.0, max);
        if to != f.scroll {
            f.scroll = to;
            f.slide.clear();
        }
    });
}
/// The strip scrolled so the tab shown shows.
pub(crate) fn reveal_cur(win: WinId) {
    let cur = state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).map_or(0, |w| w.cur));
    let (r, c, vert) = lay_memo(win).with_untracked(|l| (slots_of(&l.flow).get(cur).copied(), l.flow.clip, l.flow.vert));
    let Some(r) = r else { return };
    let (a, b, ca, cb) = if vert { (r.y, r.bottom(), c.y, c.bottom()) } else { (r.x, r.right(), c.x, c.right()) };
    if a < ca {
        scroll_strip(win, a - ca);
    } else if b > cb {
        scroll_strip(win, b - cb);
    }
}

// ---- painting ---------------------------------------------------------------------------------------------------

fn bounds(r: Rect) -> Bounds<Points> {
    Bounds { origin: Point { x: Points(r.x), y: Points(r.y) }, size: Size { width: Points(r.w.max(0.0)), height: Points(r.h.max(0.0)) } }
}
fn pt(x: f32, y: f32) -> Point<Points> {
    Point { x: Points(x), y: Points(y) }
}
fn col(c: u32, a: f32) -> Hsla {
    hex(c).opacity(a)
}

/// Drawing helpers over a [`Painter`], at an origin (the canvas's top left in window points).
pub(crate) struct Pen {
    pub p: Painter,
    pub ox: f32,
    pub oy: f32,
}
impl Pen {
    pub fn new(ox: f32, oy: f32) -> Pen {
        Pen { p: Painter::new(), ox, oy }
    }
    fn map(&self, r: Rect) -> Rect {
        Rect::new(r.x - self.ox, r.y - self.oy, r.w, r.h)
    }
    fn take(&mut self) -> Painter {
        std::mem::take(&mut self.p)
    }
    pub fn fill(&mut self, r: Rect, c: u32, a: f32) {
        let r = self.map(r);
        let p = self.take();
        self.p = p.fill_color(col(c, a)).fill_rect(r.x, r.y, r.w, r.h);
    }
    /// A rounded box, filled and / or outlined (1 px, inside).
    pub fn rrect(&mut self, r: Rect, rad: f32, fill: Option<u32>, line: Option<u32>, a: f32) {
        let r = self.map(r);
        let rad = rad.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
        let mut p = self.take();
        if let Some(c) = fill {
            p = p.begin_path().round_rect(bounds(r), Points(rad)).fill_color(col(c, a)).fill();
        }
        if let Some(c) = line {
            let ri = Rect::new(r.x + 0.5, r.y + 0.5, r.w - 1.0, r.h - 1.0);
            p = p.begin_path().round_rect(bounds(ri), Points((rad - 0.5).max(0.0))).stroke_color(col(c, a)).line_width(1.0).stroke();
        }
        self.p = p;
    }
    pub fn circle(&mut self, x: f32, y: f32, rad: f32, c: u32, a: f32) {
        let (x, y) = (x - self.ox, y - self.oy);
        let p = self.take();
        self.p = p.begin_path().arc(x, y, rad, Radians(0.0), Radians(2.0 * PI)).fill_color(col(c, a)).fill();
    }
    pub fn lines(&mut self, pts: &[(f32, f32)], c: u32, w: f32, a: f32) {
        let Some(&(x0, y0)) = pts.first() else { return };
        let mut p = self.take().begin_path().move_to(x0 - self.ox, y0 - self.oy);
        for &(x, y) in &pts[1..] {
            p = p.line_to(x - self.ox, y - self.oy);
        }
        self.p = p.stroke_color(col(c, a)).line_width(w).line_cap(LineCap::Round).line_join(LineJoin::Round).stroke();
    }
    /// `s` with its line box's top at `y`, `lh` tall, from `x`, cut with "…" at `max` wide.
    pub fn text(&mut self, s: &str, font: &str, x: f32, y: f32, lh: f32, max: f32, c: u32, a: f32) {
        if s.is_empty() || max <= 0.0 {
            return;
        }
        let s = fit(font, s, max);
        let (x, y) = (x - self.ox, y - self.oy + lh / 2.0);
        let p = self.take();
        self.p = p.font(font).text_baseline(CanvasTextBaseline::Middle).fill_color(col(c, a)).fill_text(&s, x, y);
    }
    /// The image at `uri` in `r`, `a` opaque.
    pub fn image(&mut self, uri: &str, r: Rect, a: f32) {
        let r = self.map(r);
        let p = self.take();
        self.p = p.save().global_alpha(a).draw_image(uri, bounds(r)).restore();
    }
    pub fn clip(&mut self, r: Rect) {
        let r = self.map(r);
        let p = self.take();
        self.p = p.save().begin_path().rect(bounds(r)).clip();
    }
    pub fn unclip(&mut self) {
        let p = self.take();
        self.p = p.restore();
    }
    /// A browser tab: rounded top corners, and at its foot concave flares of radius `flare` that run out into the
    /// line under the tab strip; `border` outlines the sides and the top (`Canvas::tab`).
    pub fn tab(&mut self, r: Rect, rad: f32, flare: f32, fill: u32, border: Option<u32>) {
        let r = self.map(r);
        let shape = |p: Painter, inset: f32, closed: bool| {
            let (l, t, rr, b) = (r.x + inset, r.y + inset, r.right() - inset, r.bottom());
            let (rad, fl) = ((rad - inset).max(0.0), flare + inset);
            let p = p
                .begin_path()
                .move_to(l - fl, b)
                .arc_to(pt(l, b), pt(l, b - fl), Points(fl))
                .line_to(l, t + rad)
                .arc_to(pt(l, t), pt(l + rad, t), Points(rad))
                .line_to(rr - rad, t)
                .arc_to(pt(rr, t), pt(rr, t + rad), Points(rad))
                .line_to(rr, b - fl)
                .arc_to(pt(rr, b), pt(rr + fl, b), Points(fl));
            if closed {
                p.close_path()
            } else {
                p
            }
        };
        let mut p = shape(self.take(), 0.0, true).fill_color(hex(fill)).fill();
        if let Some(c) = border {
            p = shape(p, 0.5, false).stroke_color(hex(c)).line_width(1.0).stroke();
        }
        self.p = p;
    }
    /// A × centred on (x, y).
    pub fn cross(&mut self, x: f32, y: f32, half: f32, c: u32, w: f32) {
        self.lines(&[(x - half, y - half), (x + half, y + half)], c, w, 1.0);
        self.lines(&[(x - half, y + half), (x + half, y - half)], c, w, 1.0);
    }
    pub fn chevron(&mut self, x: f32, y: f32, half: f32, down: bool, c: u32, w: f32) {
        let d = if down { half / 2.0 } else { -half / 2.0 };
        self.lines(&[(x - half, y - d), (x, y + d), (x + half, y - d)], c, w, 1.0);
    }
}

/// When the spinners started turning: they all turn together.
static SPIN_T: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);

/// A split tab's layout, small: its outline and the lines between its panes.
fn mini(pen: &mut Pen, r: Rect, root: &Node, c: u32) {
    let (mut leaves, mut gutters) = (Vec::new(), Vec::new());
    root.place(r, 0.0, (&[], 0.0), &mut leaves, &mut gutters);
    pen.rrect(r, 1.5, None, Some(c), 1.0);
    for (_, _, g, vert) in gutters {
        let l = if vert { Rect { w: 1.0, ..g } } else { Rect { h: 1.0, ..g } };
        pen.fill(l, c, 1.0);
    }
}

/// Where a tab's parts go: its body, its text's line, the × box, where the text starts and may run to.
struct Geom {
    body: Rect,
    ty: f32,
    cy: f32,
    x_r: Rect,
    tx: f32,
    /// The names' room ends here (the × goes after; shown or not, names don't shift as it comes and goes).
    room_end: f32,
}

fn geom(tp: &TabPrefs, full: Rect, a: f64, fc: &Face, on: bool) -> (Rect, Geom) {
    let vert = tp.pos == 2;
    let bottom = tp.pos == 1;
    let (fs, flh) = tab_font(tp);
    let r = Rect { w: (full.w as f64 * a).round() as f32, ..full };
    let body = if vert || bottom { Rect::ltrb(r.x, r.y + 1.0, r.right(), r.bottom() - 1.0) } else { Rect::ltrb(r.x + 2.0, r.y + 1.0, r.right() - 2.0, r.bottom() - 5.0) };
    let ty = body.y + ((body.h - flh) / 2.0).floor() + if on && !vert && !bottom { 2.0 } else { 0.0 };
    let cy = (body.y + body.h / 2.0).floor();
    let x_r = tabs::tab_x(Rect::ltrb(full.x, body.y, full.right(), body.bottom()), 20.0);
    let mut tx = r.x + if fc.pinned { 0.0 } else { 12.0 };
    if fc.color.is_some() && tp.color_style == 2 {
        tx += 11.0;
    }
    if fc.busy {
        tx += 20.0;
    } else if fc.pic.as_deref().and_then(pic_uri).is_some() {
        tx += 16.0 + 6.0;
    } else if let Some(ic) = &fc.icon {
        let iw = text_w(&font_css(fs, false), ic);
        tx += iw + 6.0;
    }
    let multi = fc.panes.len() > 1;
    if multi && tp.fused & 1 != 0 && !fc.pinned {
        tx += 20.0;
    }
    let room_end = x_r.x - 2.0;
    (r, Geom { body, ty, cy, x_r, tx, room_end })
}

/// A split tab's names: (box it lights, which, x, width given) for tab `k` drawn at `full`.
fn segs(tp: &TabPrefs, full: Rect, fc: &Face, on: bool) -> Vec<(Rect, usize, f32, f32)> {
    let vert = tp.pos == 2;
    if !(fc.split && !vert && !fc.pinned && !fc.naming) {
        return Vec::new();
    }
    let (r, g) = geom(tp, full, 1.0, fc, on);
    let (fs, _) = tab_font(tp);
    let font = font_css(fs, on);
    let mut segs = seg_names(&fc.panes);
    let extra = suffix(fc);
    if let Some(l) = segs.last_mut() {
        l.push_str(&extra);
    }
    let gap = 13.0;
    let badge = if fc.panes.len() > 1 && tp.fused & 4 != 0 { 18.0 } else { 0.0 };
    let room = (g.room_end - g.tx - badge - gap * (segs.len() as f32 - 1.0)).max(1.0);
    let want: Vec<f32> = segs.iter().map(|s| text_w(&font, s) + 1.0).collect();
    let ws = spread(fair(&want, room), room);
    let mut x = g.tx;
    let mut out = Vec::new();
    for (i, sw) in ws.into_iter().enumerate() {
        out.push((Rect::ltrb(x - gap / 2.0, r.y, x + sw + gap / 2.0, r.bottom()), i, x, sw));
        x += sw + gap;
    }
    out
}
/// The count and marks after a tab's name.
fn suffix(fc: &Face) -> String {
    let mut s = String::new();
    if let Some(n) = fc.count {
        s += &format!(" ({n})");
    }
    if !fc.marks.is_empty() {
        s += " ";
        s += &fc.marks;
    }
    s
}

/// A tab's button in `full`, `a` of the way unfolded (0: a sliver, faded out; 1: all there). `on`: the one shown,
/// `near`: it or pointed at, `sep`: a hairline after it, `close`: its × shows (and whether it's pointed at),
/// `seg_lit`: the split name pointed at.
#[allow(clippy::too_many_arguments)]
fn draw_face(pen: &mut Pen, tp: &TabPrefs, full: Rect, a: f64, fc: &Face, on: bool, near: bool, sep: bool, close: Option<bool>, seg_lit: Option<usize>) {
    let t = now();
    let vert = tp.pos == 2;
    let bottom = tp.pos == 1;
    let (fs, flh) = tab_font(tp);
    let (r, g) = geom(tp, full, a, fc, on);
    let wd = r.w;
    if wd < 2.0 {
        return;
    }
    let rad = |v: f32| v.min(wd / 2.0);
    let fade = |c: u32| mix(t.bg, c, a);
    let color = fc.color;
    let tint = |base: u32| match color.filter(|_| tp.color_style == 1) {
        Some(c) => mix(base, c, if on { 0.22 } else { 0.18 }),
        None => base,
    };
    let multi = fc.panes.len() > 1;
    let body = g.body;
    if on && !vert && !bottom {
        // over the strip's bottom line: the tab opens onto the toolbar
        pen.tab(Rect { h: r.h + 1.0, ..r }, rad(8.0), rad(8.0), fade(tint(t.card)), Some(fade(t.line)));
    } else if on {
        pen.rrect(body, rad(7.0), Some(fade(tint(t.hl))), Some(fade(t.line)), 1.0);
    } else if near {
        pen.rrect(body, rad(7.0), Some(fade(tint(t.hl))), None, 1.0);
    } else if color.is_some() && tp.color_style == 1 {
        pen.rrect(body, rad(7.0), Some(fade(tint(t.bg))), None, 1.0);
    } else if sep && a >= 1.0 {
        let (x, my, half) = (r.right() + 1.0, ((r.y + r.bottom() - 4.0) / 2.0).floor(), (r.h / 4.0).floor());
        pen.fill(Rect::new(x, my - half, 1.0, 2.0 * half), t.line, 1.0);
    }
    if let Some(c) = color.filter(|_| tp.color_style == 0) {
        let s = if vert {
            Rect::ltrb(body.x + 2.0, body.y + 6.0, body.x + 5.0, body.bottom() - 6.0)
        } else if bottom {
            Rect::ltrb(body.x + 8.0, body.bottom() - 3.0, body.right() - 8.0, body.bottom())
        } else {
            Rect::ltrb(r.x + 8.0, r.y + 1.0, r.right() - 8.0, r.y + 4.0)
        };
        pen.rrect(s, rad(1.5), Some(c), None, a as f32);
    }
    if multi && tp.fused & 8 != 0 {
        let u = Rect::ltrb(body.x + 10.0, body.bottom() - 3.0, body.right() - 10.0, body.bottom() - 1.0);
        pen.fill(u, t.accent, (0.8 * a) as f32);
    }
    let (ty, cy) = (g.ty, g.cy);
    let fr = font_css(fs, false);
    let mut tx = r.x + if fc.pinned { 0.0 } else { 12.0 };
    pen.clip(Rect::ltrb(r.x, r.y, r.right() - 4.0_f32.min(wd / 4.0), r.bottom()));
    let ta = (a * if fc.asleep { 0.55 } else { 1.0 }) as f32;
    if let Some(c) = color.filter(|_| tp.color_style == 2) {
        pen.circle(tx + 3.0, cy, 3.5, c, a as f32);
        tx += 11.0;
    }
    if fc.busy {
        // a spinner where the icon is
        let tt = Instant::now().duration_since(*SPIN_T).as_secs_f32() * 6.0;
        let (sx, s) = (tx + 8.0, 5.5);
        let pts: Vec<(f32, f32)> = (0..=10)
            .map(|i| {
                let ang = tt + i as f32 * 0.47;
                (sx + s * ang.cos(), cy + s * ang.sin())
            })
            .collect();
        pen.lines(&pts, t.accent, 1.6, 1.0);
        tx += 20.0;
    } else if let Some(u) = fc.pic.as_deref().and_then(pic_uri) {
        // its place's shell icon, once it has landed
        let s = 16.0;
        if fc.pinned {
            tx = r.x + ((full.w - s) / 2.0).floor();
        }
        pen.image(&u, Rect::new(tx, (cy - s / 2.0).floor(), s, s), ta);
        tx += s + 6.0;
    } else if let Some(ic) = &fc.icon {
        let iw = text_w(&fr, ic);
        if fc.pinned {
            tx = r.x + ((full.w - iw) / 2.0).floor();
        }
        pen.text(ic, &fr, tx, ty, flh, iw + 4.0, t.text, ta);
        tx += iw + 6.0;
    }
    if multi && tp.fused & 1 != 0 && !fc.pinned {
        mini(pen, Rect::new(tx, cy - 5.0, 14.0, 10.0), &fc.root, fade(if on { t.accent } else { t.muted }));
        tx += 20.0;
    }
    if !fc.pinned && !fc.naming {
        let name = format!("{}{}", fc.name, suffix(fc));
        let end = if close.is_some() { g.x_r.x - 2.0 } else { full.right() - 8.0 };
        let badge = if multi && tp.fused & 4 != 0 { 18.0 } else { 0.0 };
        let font = font_css(fs, on);
        let small = "9px 'Segoe UI'";
        if fc.split && !vert {
            // each pane's name, side by side: short ones whole, long ones sharing what's left, cut with …
            let mut names = seg_names(&fc.panes);
            if let Some(l) = names.last_mut() {
                l.push_str(&suffix(fc));
            }
            let gap = 13.0;
            let ss = segs(tp, full, fc, on);
            let mut x = tx;
            for (i, (s, &(_, _, sx, sw))) in names.iter().zip(ss.iter()).enumerate() {
                x = sx;
                if i > 0 {
                    let dx = x - gap / 2.0 - 1.0;
                    pen.fill(Rect::new(dx, cy - 6.0, 1.0, 12.0), t.line, a as f32);
                }
                // pointed at: this name's pane is the one a middle-click closes (not "+N", which is several)
                let lit = seg_lit == Some(i) && !(i == 3 && fc.panes.len() > 4);
                if lit {
                    let b = Rect::ltrb(x - 5.0, cy - flh / 2.0 - 3.0, x + sw + 5.0, cy + flh / 2.0 + 3.0);
                    pen.rrect(b, rad(5.0), Some(t.accent), None, (0.22 * a) as f32);
                }
                // centred in its share of the tab, so a short name leaves no gap at the end
                let tw = (text_w(&font, s) + 1.0).min(sw);
                pen.text(s, &font, x + ((sw - tw) / 2.0).floor(), ty, flh, tw.max(1.0), if near || lit { t.text } else { t.muted }, ta);
                x += sw + gap;
            }
            if badge > 0.0 {
                let bx = x - gap + 5.0;
                let b = Rect::new(bx, cy - 7.0, 14.0, 14.0);
                pen.rrect(b, rad(7.0), Some(t.line), None, a as f32);
                let n = fc.panes.len().to_string();
                let nw = text_w(small, &n);
                pen.text(&n, small, b.x + ((14.0 - nw) / 2.0).floor(), cy - 7.0, 14.0, 14.0, t.text, 1.0);
            }
        } else {
            let room = (end - tx - badge).max(1.0);
            let shown = fit(&font, &name, room);
            let tw = text_w(&font, &shown);
            pen.text(&shown, &font, tx, ty, flh, room + 1.0, if near { t.text } else { t.muted }, ta);
            if badge > 0.0 {
                let b = Rect::new(tx + tw + 5.0, cy - 7.0, 14.0, 14.0);
                pen.rrect(b, rad(7.0), Some(t.line), None, a as f32);
                let n = fc.panes.len().to_string();
                let nw = text_w(small, &n);
                pen.text(&n, small, b.x + ((14.0 - nw) / 2.0).floor(), cy - 7.0, 14.0, 14.0, t.text, 1.0);
            }
        }
    }
    pen.unclip();
    if fc.dot {
        pen.circle(full.right() - 9.0, body.y + 6.0, rad(3.0), t.accent, a as f32);
    }
    if let Some(hot) = close.filter(|_| a >= 1.0) {
        let (cx, cy) = (g.x_r.x + g.x_r.w / 2.0, g.x_r.y + g.x_r.h / 2.0);
        if hot {
            pen.circle(cx, cy, rad(9.0), if on { t.hl } else { t.line }, 1.0);
        }
        pen.cross(cx, cy, rad(3.5), if hot { t.text } else { t.muted }, rad(1.3));
    }
}

/// The strip of window `win`, painted with its canvas's top left at (ox, oy) (window points).
fn paint(win: WinId, ox: f32, oy: f32) -> Painter {
    let lay = lay_memo(win);
    let f = fx(win, |f| f.clone());
    let th = now();
    let mut pen = Pen::new(ox, oy);
    state::store().with(|s| {
        let Some(w) = s.wins.iter().find(|w| w.id == win) else { return };
        let tp = &s.prefs.tp;
        lay.with(|l| {
            let fl = &l.flow;
            if !fl.on {
                return;
            }
            let vert = fl.vert;
            let (fs, flh) = tab_font(tp);
            let fr = font_css(fs, false);
            let c = fl.clip;
            let hot = |h: Hit| f.hot == Some(h);
            let dragged = match &f.drag {
                Some(tabs::Drag { grab: Grab::Tab(j), on: true, .. }) => Some(*j),
                _ => None,
            };
            let main = |r: &Rect| if vert { r.y } else { r.x };
            let slots = slots_of(fl);
            let drawn = |k: usize| -> Option<Rect> {
                let r = *slots.get(k)?;
                let uid = w.tabs.get(k)?.uid;
                let d = f.slide.get(&uid).map_or(0.0, |s| s.0 as f32 - main(&r));
                Some(if vert { Rect { y: r.y + d, ..r } } else { Rect { x: r.x + d, ..r } })
            };
            let scx = StripCx { w, prefs: &s.prefs, hole: f.hole };
            pen.clip(grow(c, 2.0));
            // groups: a pill with the name, a line along their tabs
            for &(r, h) in &l.hits {
                let Hit::Group(g) = h else { continue };
                let Some(gr) = w.groups.iter().find(|x| x.id == g) else { continue };
                let fill = mix(th.bg, gr.color, if hot(h) { 0.5 } else { 0.35 });
                let pill = Rect::ltrb(r.x, r.y + 4.0, r.right(), r.bottom() - if vert { 2.0 } else { 6.0 });
                pen.rrect(pill, 8.0, Some(fill), None, 1.0);
                let name = label_text(w, gr);
                pen.text(&name, &fr, pill.x + 8.0, pill.y + ((pill.h - flh) / 2.0).floor(), flh, (pill.w - 12.0).max(1.0), th.text, 1.0);
                for k in (0..w.tabs.len()).filter(|&k| w.tabs[k].o.group == Some(g) && !scx.folded_away(k)) {
                    let Some(d) = drawn(k) else { continue };
                    let line = if vert { Rect::ltrb(d.x - 5.0, d.y, d.x - 3.0, d.bottom()) } else { Rect::ltrb(d.x, d.bottom() - 5.0, d.right(), d.bottom() - 3.0) };
                    pen.fill(line, gr.color, 0.9);
                }
            }
            // closing tabs fold away under the ones sliding over their place
            for gh in &f.ghosts {
                let a = 1.0 - state::ease_out(gh.at.elapsed().as_secs_f64() / TAB_OUT);
                draw_face(&mut pen, tp, gh.r, a, &gh.face, false, false, false, None, None);
            }
            let lit = |j: usize| matches!(f.hot, Some(Hit::Tab(i) | Hit::TabClose(i)) if i == j);
            let order: Vec<usize> = (0..w.tabs.len()).filter(|&k| k != w.cur).chain([w.cur]).collect();
            for k in order {
                if k >= w.tabs.len() || dragged == Some(k) || scx.folded_away(k) {
                    continue;
                }
                let Some(r) = drawn(k) else { continue };
                if r.w <= 0.0 {
                    continue;
                }
                let a = w.tabs[k].born.map_or(1.0, |b| state::ease_out(b.elapsed().as_secs_f64() / TAB_IN));
                let on = k == w.cur;
                let near = on || lit(k) || f.naming == Some(k);
                let next = k + 1 < w.tabs.len() && !scx.folded_away(k + 1);
                let sep = !vert && !near && next && k + 1 != w.cur && !lit(k + 1);
                let close = match tp.close {
                    2 => None,
                    _ if w.tabs[k].o.pinned => None,
                    1 => Some(hot(Hit::TabClose(k))),
                    _ => near.then_some(hot(Hit::TabClose(k))),
                };
                let fc = face_of(w, &s.panes, &s.prefs, f.naming, k);
                let seg_lit = f.seg_hot.filter(|h| h.0 == k).map(|h| h.1);
                draw_face(&mut pen, tp, r, a, &fc, on, near, sep, close, seg_lit);
            }
            // a split tab's panes, under it (left strip)
            for &(r, h) in &l.hits {
                let Hit::TreePane(k, p) = h else { continue };
                let on = k == w.cur && w.tabs.get(k).is_some_and(|t| t.focus == p);
                if on || hot(h) {
                    pen.rrect(r, 5.0, Some(if on { th.hl } else { th.bg }), None, 1.0);
                }
                pen.circle(r.x + 6.0, r.y + r.h / 2.0, 2.5, if on { th.accent } else { th.line }, 1.0);
                let name = qname(tp, &s.panes.get(&p).map_or(String::new(), |v| v.args.q.clone()));
                pen.text(&name, &fr, r.x + 14.0, r.y + ((r.h - flh) / 2.0).floor(), flh, (r.w - 18.0).max(1.0), if on { th.text } else { th.muted }, 1.0);
            }
            pen.unclip();
            // the +, the ‹ › and ▾
            for &(r, h) in &l.hits {
                match h {
                    Hit::NewTab => {
                        let d = if fl.arrows.is_some() && !vert { 0.0 } else { f.plus.map_or(0.0, |p| p.0 as f32 - main(&r)) };
                        let r = if vert { Rect { y: r.y + d, ..r } } else { Rect { x: r.x + d, ..r } };
                        if hot(h) {
                            pen.rrect(r, 6.0, Some(th.hl), None, 1.0);
                        }
                        let (cx, cy, half, thk) = ((r.x + r.w / 2.0).floor(), (r.y + r.h / 2.0).floor(), 6.0, 1.5);
                        let c = if hot(h) { th.text } else { th.muted };
                        pen.fill(Rect::new(cx - half, cy - thk / 2.0, 2.0 * half, thk), c, 1.0);
                        pen.fill(Rect::new(cx - thk / 2.0, cy - half, thk, 2.0 * half), c, 1.0);
                    }
                    Hit::Scroll(right) => {
                        let on = if right { fl.scroll < fl.max_scroll } else { fl.scroll > 0.0 };
                        if hot(h) && on {
                            pen.rrect(r, 6.0, Some(th.hl), None, 1.0);
                        }
                        let c = if on { th.text } else { th.line };
                        let (cx, cy, s) = (r.x + r.w / 2.0, r.y + r.h / 2.0, 3.5);
                        let d = if right { s / 2.0 } else { -s / 2.0 };
                        pen.lines(&[(cx - d, cy - s), (cx + d, cy), (cx - d, cy + s)], c, 1.4, 1.0);
                    }
                    Hit::TabList => {
                        if hot(h) {
                            pen.rrect(r, 6.0, Some(th.hl), None, 1.0);
                        }
                        pen.chevron(r.x + r.w / 2.0, r.y + r.h / 2.0, 3.5, true, th.text, 1.4);
                    }
                    _ => {}
                }
            }
        });
    });
    let _ = f.frame;
    pen.p
}

// ---- the strip's view and its pointer -----------------------------------------------------------------------------

/// The strip's view in window `win`: `which` 0 in the menu row (along the top), 1 in the body (bottom, left).
pub(crate) fn strip_view(win: WinId, which: u8) -> impl IntoElement {
    let lay = lay_memo(win);
    let mine = move || state::store().with(|s| (s.prefs.tp.pos == 0) == (which == 0));
    // the canvas's top left in window points
    let origin = move || if which == 0 { (0.0, 0.0) } else { (0.0, lay.with(|l| l.body_y)) };
    // where the pointer is heard: the strip and around it, the + and the arrows
    let lane = move || {
        lay.with(|l| {
            let f = &l.flow;
            let mut r = grow(f.clip, 6.0);
            for h in [Some(f.plus), f.list, f.arrows.map(|a| a.0), f.arrows.map(|a| a.1)].into_iter().flatten() {
                r = Rect::ltrb(r.x.min(h.x), r.y.min(h.y), r.right().max(h.right()), r.bottom().max(h.bottom()));
            }
            r
        })
    };
    let at = move || {
        let (ox, oy) = origin();
        let r = lane();
        (r.x - ox, r.y - oy, r.w, r.h)
    };
    view()
        .absolute()
        .inset(px(0.0))
        .pointer_events(PointerEvents::BoxNone)
        .child(
            canvas(move || if mine() { paint(win, origin().0, origin().1) } else { Painter::new() })
                .absolute()
                .left(px(0.0))
                .top(px(0.0))
                .w(move || px(lay.with(|l| l.wd)))
                .h(move || px(if which == 0 { lay.with(|l| l.menu_h) + 2.0 } else { lay.with(|l| l.body_b - l.body_y).max(0.0) }))
                .pointer_events(PointerEvents::None),
        )
        .child(super::tabs_drag::pointer(
            view()
                .absolute()
                .left(move || px(if mine() { at().0 } else { -10000.0 }))
                .top(move || px(at().1))
                .w(move || px(if mine() { at().2 } else { 0.0 }))
                .h(move || px(if mine() { at().3 } else { 0.0 })),
            win,
        )
        .child(super::tabs_drag::tips(win, false, move || {
            let r = lane();
            (r.x, r.y)
        })))
}

/// The pointer moved to (x, y) (window points): what's hot, a split name lit, the card's wait.
pub(crate) fn hover(win: WinId, x: f32, y: f32) {
    let hot = tabs::hit_at(win, x, y);
    let seg = match hot {
        Some(Hit::Tab(k)) => seg_at(win, k, x, y),
        _ => None,
    };
    let changed = fx_untracked(win, |f| f.hot != hot || f.seg_hot.map(|s| (s.0, s.1)) != seg);
    if changed {
        update_fx(win, |f| {
            f.hot = hot;
            f.seg_hot = seg;
        });
        card_hover(win);
    }
}

/// Which of tab `k`'s split names is at (x, y).
pub(crate) fn seg_at(win: WinId, k: usize, x: f32, y: f32) -> Option<(usize, usize)> {
    let r = lay_memo(win).with_untracked(|l| slots_of(&l.flow).get(k).copied())?;
    let naming = fx_untracked(win, |f| f.naming);
    state::store().with_untracked(|s| {
        let w = s.wins.iter().find(|w| w.id == win)?;
        if k >= w.tabs.len() {
            return None;
        }
        let fc = face_of(w, &s.panes, &s.prefs, naming, k);
        segs(&s.prefs.tp, r, &fc, k == w.cur).into_iter().find(|s| s.0.contains(x, y)).map(|s| (k, s.1))
    })
}

// ---- the card: a tab pointed at, the Ctrl+Tab switcher, a note ----------------------------------------------------

/// What the card over the window shows.
#[derive(Clone, PartialEq, Debug)]
pub(crate) enum Panel {
    Tab(usize),
    Mru(Vec<usize>, usize),
    Note(String),
}
enum CardRow {
    Title(String, Option<String>),
    Text(String),
    Shape(Node, Vec<(usize, String)>, u32),
    Pick(String, Option<String>, bool),
}

fn card_rows(w: &Win, panes: &HashMap<PaneId, Pane>, prefs: &Prefs, p: &Panel) -> Vec<CardRow> {
    use crate::i18n::t;
    let tp = &prefs.tp;
    match p {
        Panel::Tab(k) => {
            let Some(tb) = w.tabs.get(*k) else { return Vec::new() };
            let f = face_of(w, panes, prefs, None, *k);
            let mut v = vec![CardRow::Title(tab_name(w, panes, tp, *k), f.icon.clone())];
            let q = focus_q(w, panes, *k);
            v.push(CardRow::Text(super::search::listed_dir(&q).unwrap_or(q)));
            if f.panes.len() > 1 {
                v.push(CardRow::Shape(f.root.clone(), f.panes.clone(), f.color.unwrap_or(now().accent)));
            }
            if let Some(g) = tb.o.group.and_then(|g| w.groups.iter().find(|x| x.id == g)) {
                v.push(CardRow::Text(format!("{} {}", t("tab.group"), g.name)));
            }
            let flags: Vec<&str> = [(tb.o.pinned, "tab.pin"), (tb.o.locked, "tab.lock"), (tb.o.muted, "tab.mute"), (tb.o.live, "tab.live"), (tb.o.scope.is_some(), "tab.scope"), (tb.o.asleep.is_some(), "tab.sleep")].iter().filter(|f| f.0).map(|f| t(f.1)).collect();
            if !flags.is_empty() {
                v.push(CardRow::Text(flags.join(" - ")));
            }
            v
        }
        Panel::Mru(order, pick) => order.iter().enumerate().filter(|(_, &k)| k < w.tabs.len()).map(|(i, &k)| CardRow::Pick(tab_name(w, panes, tp, k), face_of(w, panes, prefs, None, k).icon, i == *pick)).collect(),
        Panel::Note(s) => vec![CardRow::Text(s.clone())],
    }
}
fn row_h(r: &CardRow) -> f32 {
    let lh = super::metrics::LH;
    match r {
        CardRow::Title(..) => lh + 8.0,
        CardRow::Text(_) => lh + 4.0,
        CardRow::Shape(..) => 78.0,
        CardRow::Pick(..) => lh + 12.0,
    }
}

/// The card's box in window points, and its painting (`card_open`, `paint_card`).
pub(crate) fn card(win: WinId) -> Option<(Rect, Painter)> {
    let f = fx(win, |f| (f.card.clone(), f.slide.clone()));
    let panel = f.0?;
    let lay = lay_memo(win);
    state::store().with(|s| {
        let w = s.wins.iter().find(|w| w.id == win)?;
        let rows = card_rows(w, &s.panes, &s.prefs, &panel);
        if rows.is_empty() {
            return None;
        }
        let wd = if matches!(panel, Panel::Mru(..)) { 380.0 } else { 320.0 };
        let ht = rows.iter().map(row_h).sum::<f32>() + 20.0;
        let (ww, wh) = w.size;
        let at = match &panel {
            Panel::Tab(k) => {
                let r = lay.with(|l| slots_of(&l.flow).get(*k).copied())?;
                let main = if s.prefs.tp.pos == 2 { r.y } else { r.x };
                let d = w.tabs.get(*k).and_then(|t| f.1.get(&t.uid)).map_or(0.0, |s| s.0 as f32 - main);
                let r = if s.prefs.tp.pos == 2 { Rect { y: r.y + d, ..r } } else { Rect { x: r.x + d, ..r } };
                match s.prefs.tp.pos {
                    2 => (r.right() + 8.0, r.y),
                    1 => (r.x, r.y - 8.0 - ht),
                    _ => (r.x, r.bottom() + 6.0),
                }
            }
            _ => (((ww - wd) / 2.0).floor(), ((wh - ht) / 2.0).floor()),
        };
        let bx = Rect::new(at.0, at.1, wd, ht);
        let th = now();
        let mut pen = Pen::new(bx.x, bx.y);
        let c = bx;
        pen.rrect(c, 8.0, Some(th.card), Some(th.line), 1.0);
        let lh = super::metrics::LH;
        let reg = super::metrics::REG;
        let semi = "600 12px 'Segoe UI'";
        let mut y = c.y + 10.0;
        let x0 = c.x + 14.0;
        let room = c.right() - x0 - 14.0;
        for row in &rows {
            let rh = row_h(row);
            match row {
                CardRow::Title(name, icon) | CardRow::Pick(name, icon, _) => {
                    let picked = matches!(row, CardRow::Pick(_, _, true));
                    if picked {
                        pen.rrect(Rect::ltrb(c.x + 6.0, y, c.right() - 6.0, y + rh), 6.0, Some(th.hl), Some(th.accent), 1.0);
                    }
                    let mut x = x0;
                    let ty = y + ((rh - lh) / 2.0).floor();
                    if let Some(i) = icon {
                        pen.text(i, reg, x, ty, lh, 1e4, th.text, 1.0);
                        x += text_w(reg, i) + 6.0;
                    }
                    let bold = matches!(row, CardRow::Title(..)) || picked;
                    pen.text(name, if bold { semi } else { reg }, x, ty, lh, room - (x - x0), th.text, 1.0);
                }
                CardRow::Text(t) => pen.text(t, reg, x0, y + ((rh - lh) / 2.0).floor(), lh, room, th.muted, 1.0),
                CardRow::Shape(root, panes, colr) => {
                    let r = Rect::ltrb(x0, y + 4.0, c.right() - 14.0, y + rh - 4.0);
                    let (mut leaves, mut gutters) = (Vec::new(), Vec::new());
                    root.place(r, 3.0, (&[], 0.0), &mut leaves, &mut gutters);
                    for (p, pr) in leaves {
                        pen.rrect(pr, 4.0, Some(mix(th.bg, *colr, 0.18)), Some(mix(th.line, *colr, 0.5)), 1.0);
                        let name = panes.iter().find(|x| x.0 == p).map_or("", |x| x.1.as_str());
                        pen.text(name, "9px 'Segoe UI'", pr.x + 4.0, pr.y + ((pr.h - lh) / 2.0).floor(), lh, (pr.w - 8.0).max(1.0), th.text, 1.0);
                    }
                }
            }
            y += rh;
        }
        Some((bx, pen.p))
    })
}

/// The pointer came to (or left) a tab: its card shows after a moment (`card_hover`, `card_due`).
pub(crate) fn card_hover(win: WinId) {
    let cards = state::store().with_untracked(|s| s.prefs.tp.cards);
    let (k, mru) = fx_untracked(win, |f| {
        let k = match f.hot {
            Some(Hit::Tab(k)) if cards && f.drag.is_none() => Some(k),
            _ => None,
        };
        (k, matches!(f.card, Some(Panel::Mru(..))))
    });
    if mru || fx_untracked(win, |f| f.card_for == k) {
        return;
    }
    let seq = update_fx(win, |f| {
        if matches!(f.card, Some(Panel::Tab(_))) || k.is_none() {
            f.card = None;
        }
        f.card_for = k;
        f.card_seq += 1;
        f.card_seq
    });
    if let Some(k) = k {
        spawn(async move {
            timer(std::time::Duration::from_millis(550)).await;
            let due = fx_untracked(win, |f| f.card_seq == seq && f.card_for == Some(k) && f.hot == Some(Hit::Tab(k)) && !matches!(f.card, Some(Panel::Mru(..))));
            if due {
                update_fx(win, |f| f.card = Some(Panel::Tab(k)));
            }
        });
    }
}

/// The card closed.
pub(crate) fn card_close(win: WinId) {
    if fx_untracked(win, |f| f.card.is_some() || f.card_for.is_some()) {
        update_fx(win, |f| {
            f.card = None;
            f.card_for = None;
        });
    }
}

/// Ctrl+Tab with the switcher: the tabs in the order they were used, Tab / Shift+Tab to pick one, shown once Ctrl
/// is let go of (Esc: none) (`mru_switch`).
pub(crate) fn mru_open(win: WinId, back: bool) {
    let order = state::store().with_untracked(|s| {
        let Some(w) = s.wins.iter().find(|w| w.id == win) else { return Vec::new() };
        let mut v: Vec<usize> = (0..w.tabs.len()).collect();
        v.sort_by_key(|&k| std::cmp::Reverse(w.tabs[k].used));
        v
    });
    if order.len() < 2 {
        return;
    }
    let n = order.len();
    let pick = if back { n - 1 } else { 1 };
    update_fx(win, |f| {
        f.card = Some(Panel::Mru(order, pick));
        f.card_for = None;
    });
}

/// A key while the switcher is open.
pub(crate) fn mru_key(win: WinId, e: &KeyEvent) -> bool {
    let Some(Panel::Mru(order, pick)) = fx_untracked(win, |f| f.card.clone()) else { return false };
    let n = order.len();
    let code = e.code.as_ref();
    let back = code == "ArrowLeft" || code == "ArrowUp" || code == "Tab" && e.modifiers.shift;
    match code {
        "Escape" => update_fx(win, |f| f.card = None),
        "Enter" | "NumpadEnter" => {
            update_fx(win, |f| f.card = None);
            tabs::switch_tab(win, order[pick]);
        }
        "Tab" | "ArrowLeft" | "ArrowRight" | "ArrowUp" | "ArrowDown" => {
            let p = if back { (pick + n - 1) % n } else { (pick + 1) % n };
            update_fx(win, |f| f.card = Some(Panel::Mru(order, p)));
        }
        _ => return false,
    }
    true
}

/// Window `win`'s effects, as they are (for the menus' checks).
#[allow(dead_code)]
pub(crate) fn effects(win: WinId) -> WinFx {
    fx_untracked(win, |f| f.clone())
}
