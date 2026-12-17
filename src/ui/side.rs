//! The sidebar (`native_side.rs`): the places panel at the left of the list (Alt+B) — Explorer's usual shortcuts,
//! Quick access's pins, Bookmarks, the recent lists, the user's folders, This PC / Network / Linux, terminals and
//! the drives with how full they are — with Explorer's icons, scrollable, its right edge dragged to size it. What it
//! lists is in `side_data`; its choices are kept in the settings ("sidebar", the old format).
//!
//! The rows are laid out as the old `rows()` did (pure numbers, in points) and shown as absolutely placed views
//! bound to the scroll position, the pointer and the place on screen.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use nsh_core::element::ImageSrc;
use nsh_core::prelude::*;

use super::metrics::{FONT, LH};
use super::paint;
use super::search;
use super::side_data::{self as data, Item, Kind, Prefs, WIDTHS};
use super::state::{self, WinId};
use super::theme::{c, hex, mix, now};
use crate::i18n::t;

// ---- the shared model ---------------------------------------------------------------------------------------

/// What every window's panel shows (the old `Side`'s model): its choices, its rows, the drives, what the unfolded
/// places hold.
#[derive(Clone, PartialEq)]
struct Data {
    prefs: Prefs,
    items: Vec<Item>,
    drv: Vec<Item>,
    kids: HashMap<String, Vec<(String, String)>>,
    /// `crate::recent`'s, when the rows were read.
    gen: u64,
    /// Mosaic's own old pins sent to Quick access, this run (once: a pin it won't show can't loop).
    moved: bool,
}
impl Default for Data {
    fn default() -> Self {
        let st = crate::support::load_settings();
        let prefs: Prefs = st.get("sidebar").and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
        Data { prefs, items: Vec::new(), drv: Vec::new(), kids: HashMap::new(), gen: 0, moved: false }
    }
}

fn data() -> Signal<Data> {
    global::<Data>()
}

/// The rows' icons (by [`Item::ikey`]), decoded at the size they are drawn.
#[derive(Clone, Default, PartialEq)]
struct Icons(HashMap<String, ImageSrc>);

thread_local! {
    /// Icons and places being fetched (`kids:<place>` for a place's rows).
    static ASKED: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    static STARTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Each window's panel's view state, for what other modules ask of it.
    static VIEWS: RefCell<HashMap<WinId, Signal<View>>> = RefCell::new(HashMap::new());
    /// Each window's Bookmarks section: its rows' top and bottom in the panel's content (`marks_span`).
    static MARKS: RefCell<HashMap<WinId, Memo<Option<(f32, f32)>>>> = RefCell::new(HashMap::new());
}

/// One window's panel: its scroll, size and what the pointer does on it.
#[derive(Clone, Default, PartialEq)]
struct View {
    y: f32,
    h: f32,
    hot: Option<usize>,
    /// Dragging the scrollbar thumb: where it was grabbed, from its top; and the scroll then.
    grab: Option<(f32, f32)>,
    /// Dragging the right edge: the width it had.
    sizing: Option<i32>,
    /// A drag over Bookmarks: lit.
    dropping: bool,
    tracking: bool,
    /// The row a right-click menu is open for: it stays lit till the menu closes.
    menu: Option<usize>,
}

// ---- metrics (`Side::row_h`, `rows`, `thumb`) ---------------------------------------------------------------

fn row_h(p: &Prefs) -> f32 {
    LH + if p.compact { 4.0 } else { 10.0 }
}
/// A drive's row has its usage bar and free space under its name.
fn barred(p: &Prefs, it: &Item) -> bool {
    it.kind == Kind::Drive && p.bars
}
/// The small text's line height (9 px, CSS line-height 1.4).
const SMALL_LH: f32 = 9.0 * 1.4;

/// (top, bottom) of each item in content coordinates, and the content's height. The drives sit at the bottom of
/// the panel while everything fits, at the end of the list once it scrolls.
fn layout(p: &Prefs, items: &[Item], view_h: f32) -> (Vec<(f32, f32)>, f32) {
    let (rh, mut y) = (row_h(p), 6.0);
    let mut v = Vec::with_capacity(items.len());
    for it in items {
        let h = match it.kind {
            Kind::Sep => 9.0,
            _ if barred(p, it) => rh + 9.0 + SMALL_LH,
            _ => rh,
        };
        v.push((y, y + h));
        y += h;
    }
    let total = y + 6.0;
    let room = view_h - total;
    if let Some(k) = items.iter().position(|i| i.kind == Kind::Drive).filter(|_| room > 0.0) {
        for (i, r) in v.iter_mut().enumerate() {
            if i + 1 >= k {
                // from the line above them
                r.0 += room;
                r.1 += room;
            }
        }
        return (v, total + room);
    }
    (v, total)
}

fn max_scroll(total: f32, h: f32) -> f32 {
    (total - h).max(0.0)
}

/// The scrollbar thumb's top and length, when the rows don't fit.
fn thumb(total: f32, h: f32, y: f32) -> Option<(f32, f32)> {
    if total <= h {
        return None;
    }
    let len = (h * h / total).max(24.0);
    Some(((h - len) * y / max_scroll(total, h).max(1.0), len))
}

/// The item a row at content height `y` shows (one that goes somewhere).
fn item_at(items: &[Item], rows: &[(f32, f32)], y: f32) -> Option<usize> {
    rows.iter().enumerate().find(|&(i, &(a, b))| !items[i].target.is_empty() && y >= a && y < b).map(|r| r.0)
}

// ---- the model's work (`Side::rebuild`, `sync`, `ask_kids`, `ask_pins`, `ask_icons`, `refresh_space`) ----------

/// Read the rows again from the settings, the places read and the drives (keeping the icons fetched).
fn rebuild() {
    ask_kids();
    data().update(|d| {
        d.items = data::build(&d.prefs, &d.drv, &d.kids);
        d.gen = crate::recent::generation();
    });
    ask_icons();
}

/// First panel of the process: the drives read, Quick access's pins read and watched.
fn start() {
    if STARTED.with(|s| s.replace(true)) {
        return;
    }
    rebuild();
    spawn(async {
        if let Ok(drv) = blocking(data::drives).await {
            data().update(|d| d.drv = drv);
            rebuild();
        }
    });
    // each time Explorer saves its Quick access list: its pins read again
    spawn(async {
        while blocking(data::wait_pins).await.unwrap_or(false) {
            ask_pins();
        }
    });
    // a drive came or went (the old `WM_DEVICECHANGE`, DBT_DEVICEARRIVAL / DBT_DEVICEREMOVECOMPLETE): the drives
    // read again, and a pane listing This PC or Network listed again
    spawn(async {
        // SAFETY: a plain call.
        let mask = || unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
        let mut last = mask();
        loop {
            timer(std::time::Duration::from_secs(2)).await;
            let now = mask();
            if now == last {
                continue;
            }
            last = now;
            relabel();
            let ids: Vec<state::PaneId> = state::store().with_untracked(|s| s.panes.iter().filter(|(_, p)| matches!(p.args.q.trim(), "pc:" | "net:")).map(|(id, _)| *id).collect());
            for id in ids {
                search::run(id, 0, true);
            }
        }
    });
}

/// The History rows again: something was done or undone.
pub(crate) fn history_changed() {
    if STARTED.with(|s| s.get()) {
        rebuild();
    }
}

/// The recent rows again, if the lists changed (something was opened).
pub(crate) fn sync() {
    let (open, gen) = data().with_untracked(|d| ((d.prefs.recent_files && d.prefs.open_files) || (d.prefs.recent_dirs && d.prefs.open_dirs), d.gen));
    if open && gen != crate::recent::generation() {
        rebuild();
    }
}

/// The labels follow the UI language (and a drive may have come or gone): the rows read again.
pub(crate) fn relabel() {
    spawn(async {
        if let Ok(drv) = blocking(data::drives).await {
            data().update(|d| {
                d.drv = drv;
                d.kids.retain(|k, _| k == "qa:");
            });
            rebuild();
        }
    });
}

/// View > Icons… changed the folders' look: every icon fetched again.
pub(crate) fn reload_icons() {
    global::<Icons>().set(Icons::default());
    ASKED.with(|a| a.borrow_mut().retain(|k| k.starts_with("kids:")));
    ask_icons();
}

/// Read what each unfolded place holds, off the engine (a network can take a while); rebuilt when it's in.
fn ask_kids() {
    if data().with_untracked(|d| !d.kids.contains_key("qa:")) {
        ask_pins();
    }
    for (k, q) in ["pc:", "net:", "linux:"].into_iter().enumerate() {
        let (want, have) = data().with_untracked(|d| (d.prefs.places && d.prefs.open_places[k], d.kids.contains_key(q)));
        if !want {
            if have {
                data().update(|d| {
                    d.kids.remove(q); // read again when unfolded again
                });
            }
            continue;
        }
        if have || !ASKED.with(|a| a.borrow_mut().insert(format!("kids:{q}"))) {
            continue;
        }
        spawn(async move {
            if let Ok(rows) = blocking(move || crate::direct::places(q)).await {
                got_kids(q.to_string(), rows);
            }
        });
    }
}

/// Explorer's pinned folders, read off the engine (the shell can take a moment); in as the place "qa:".
fn ask_pins() {
    if !ASKED.with(|a| a.borrow_mut().insert("kids:qa:".into())) {
        return;
    }
    spawn(async {
        if let Ok(rows) = blocking(data::explorer_pins).await {
            got_kids("qa:".into(), rows);
        }
    });
}

fn got_kids(q: String, rows: Vec<(String, String)>) {
    ASKED.with(|a| a.borrow_mut().remove(&format!("kids:{q}")));
    // Mosaic's own old pins: forgotten once Quick access shows them, sent there (once a run) till then
    let mut save_now = false;
    let mut send = None;
    let changed = data().with_untracked(|d| d.kids.get(&q) != Some(&rows));
    data().update(|d| {
        let n = d.prefs.pins.len();
        if q == "qa:" {
            d.prefs.pins.retain(|p| !rows.iter().any(|r| r.1.eq_ignore_ascii_case(p)));
            if !d.moved && !d.prefs.pins.is_empty() {
                d.moved = true;
                send = Some(d.prefs.pins.clone());
            }
        }
        save_now = d.prefs.pins.len() != n;
        if changed {
            d.kids.insert(q.clone(), rows);
        }
    });
    if let Some(p) = send {
        data::quick_access(p, true);
    }
    if changed {
        rebuild();
    }
    if save_now {
        save();
    }
}

/// Ask the shell helper for every item's icon (once each), decoded at the size it's drawn.
fn ask_icons() {
    let ratio = untracked(pixel_ratio);
    let items = data().with_untracked(|d| d.items.iter().filter(|i| !i.target.is_empty()).map(|i| (i.ikey().to_string(), barred(&d.prefs, i))).collect::<Vec<_>>());
    for (key, big) in items {
        let have = global::<Icons>().with_untracked(|i| i.0.contains_key(&key));
        if have || !ASKED.with(|a| a.borrow_mut().insert(key.clone())) {
            continue;
        }
        // 3x, box-filtered down: sharper than the shell's own scaling
        let (size, isz) = (((if big { 96.0 } else { 48.0 }) * ratio).round() as i32, ((if big { 32.0 } else { 16.0 }) * ratio).round() as i32);
        spawn(async move {
            let got = super::preview_img::shell_thumb(key.clone(), size, true).await;
            ASKED.with(|a| a.borrow_mut().remove(&key));
            if let Some(px) = got.flatten().and_then(|png| super::preview_img::png_rgba(&png, isz)) {
                let src = super::preview_img::src(px, ratio);
                global::<Icons>().update(|i| {
                    i.0.insert(key, src);
                });
            }
        });
    }
}

/// The drives' free space now (read when the panel shows or the pointer comes over it, not on a timer).
fn refresh_space() {
    let roots: Vec<String> = data().with_untracked(|d| d.items.iter().filter(|i| i.kind == Kind::Drive).map(|i| i.target.clone()).collect());
    if roots.is_empty() {
        return;
    }
    spawn(async move {
        let Ok(sp) = blocking(move || roots.iter().map(|r| (r.clone(), data::space(r))).collect::<Vec<_>>()).await else { return };
        let changed = data().with_untracked(|d| d.items.iter().any(|i| i.kind == Kind::Drive && sp.iter().any(|(r, s)| *r == i.target && *s != i.space)));
        if changed {
            data().update(|d| {
                for it in d.items.iter_mut().filter(|i| i.kind == Kind::Drive) {
                    if let Some((_, s)) = sp.iter().find(|(r, _)| *r == it.target) {
                        it.space = *s;
                    }
                }
            });
        }
    });
}

/// The panel's choices written to the settings ("sidebar").
fn save() {
    let json = data().with_untracked(|d| serde_json::to_string(&d.prefs).unwrap_or_default());
    state::update_prefs(|p| {
        p.rest.insert("sidebar".into(), json);
    });
    super::save();
}

/// The panel's choices, as the settings file keeps them.
#[allow(dead_code)]
pub(crate) fn prefs_json() -> String {
    data().with_untracked(|d| serde_json::to_string(&d.prefs).unwrap_or_default())
}

/// `files` bookmarked (those not yet), Bookmarks shown and unfolded, and saved.
pub(crate) fn bookmark(files: &[String]) {
    data().update(|d| {
        let p = &mut d.prefs;
        for f in files {
            if !p.bookmarks.iter().any(|b| b.eq_ignore_ascii_case(f)) {
                p.bookmarks.push(f.clone());
            }
        }
        (p.marks, p.open_marks) = (true, true);
    });
    rebuild();
    save();
}

/// Whether (x, y) in window `win`'s panel (its points) is on the Bookmarks section, where a drag bookmarks what it
/// carries (`over_marks`).
pub(crate) fn over_marks(win: WinId, x: f32, y: f32) -> bool {
    let Some(m) = MARKS.with(|m| m.borrow().get(&win).copied()).and_then(|m| m.get_untracked()) else { return false };
    let Some(sy) = VIEWS.with(|m| m.borrow().get(&win).copied()).map(|v| v.with_untracked(|v| v.y)) else { return false };
    x >= 0.0 && x < width(win) && y >= m.0 - sy && y < m.1 - sy
}

/// A drag is over window `win`'s Bookmarks (or not): they light up.
pub(crate) fn dropping(win: WinId, on: bool) {
    if let Some(v) = VIEWS.with(|m| m.borrow().get(&win).copied()) {
        if v.with_untracked(|v| v.dropping) != on {
            v.update(|v| v.dropping = on);
        }
    }
}

// ---- places: where a click goes (`native.rs` `go_place`, `go_place_tab`, `term_dir`, `toggle_side`) -------------

/// Where a terminal opens: the folder selected, else the one being browsed, else beside the selected file, else home.
fn term_dir(win: WinId) -> String {
    let Some(p) = state::focus_untracked(win) else { return std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".into()) };
    let sel = search::sel_paths(p);
    let is_dir = |p: &str| std::fs::metadata(p).is_ok_and(|m| m.is_dir());
    if let Some(d) = sel.iter().find(|p| is_dir(p)).filter(|_| sel.len() == 1) {
        return d.clone();
    }
    if let Some(d) = state::pane_untracked(p).and_then(|p| search::listed_dir(&p.args.q)) {
        return d;
    }
    if let Some(parent) = sel.first().and_then(|p| std::path::Path::new(p).parent()) {
        return parent.to_string_lossy().into_owned();
    }
    std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".into())
}

fn browse_mode() -> u8 {
    state::store().with_untracked(|s| s.prefs.browse)
}

/// A click in the places panel. Real folders are listed in the focused pane when Browse is on (like a folder in the
/// results); everything else, and every folder with Browse off, opens in Explorer.
pub(crate) fn go_place(win: WinId, target: &str, mosaic: bool) {
    if target == "history:" {
        return super::history::open(win);
    }
    if let Some(p) = target.strip_prefix("hist:") {
        return super::history::show_item(win, p);
    }
    if let Some(spec) = target.strip_prefix("term:") {
        let dir = term_dir(win);
        return crate::shell::terminal(spec.starts_with("ps"), spec.ends_with("admin"), &dir);
    }
    let focus = state::focus_untracked(win);
    if target == "all:" {
        // every file, as with an empty search box
        if let Some(p) = focus {
            return search::go(p, "");
        }
    }
    if let Some(l) = crate::support::list_of(target) {
        if let (true, Some(p)) = (browse_mode() > 0, focus) {
            return search::go(p, target);
        }
        return crate::shell::open_special(l.2);
    }
    if let (true, Some(_)) = (mosaic && browse_mode() > 0, focus) {
        return super::tabs::go_dir(win, target); // a locked tab opens it in a new one
    }
    if target.starts_with("shell:") {
        crate::shell::open_special(target);
    } else {
        crate::recent::note(target, std::path::Path::new(target).is_dir());
        sync();
        crate::shell::open(target);
    }
}

/// A middle-click on a place: a folder (or Home) in a new tab behind this one, as a browser's middle-click does;
/// anything else as a click.
pub(crate) fn go_place_tab(win: WinId, target: &str, mosaic: bool) {
    let q = match target {
        _ if crate::support::list_of(target).is_some() => target.to_string(),
        t if std::path::Path::new(t).is_dir() => search::browse_q(t),
        _ => return go_place(win, target, mosaic),
    };
    super::tabs::new_tab(win, &q, true);
}

/// What `q` (the focused pane's search) marks: a folder listed (lowercased), All, Home, one of Mosaic's lists, or
/// none (`side::current`).
fn current(q: &str) -> String {
    let q = q.trim();
    match q {
        "" => "all:".to_string(),
        _ if crate::support::list_of(q).is_some() => q.to_string(),
        _ => search::listed_dir(q).map_or(String::new(), |d| d.to_lowercase()),
    }
}

// ---- the panel ----------------------------------------------------------------------------------------------

/// Window `win`'s width in points (tracked).
fn win_w(win: WinId) -> f32 {
    state::store().with(|s| s.wins.iter().find(|w| w.id == win).map_or(0.0, |w| w.size.0))
}

/// Window `win`'s sidebar width in points (tracked): 0 when hidden; it gives way first on a narrow window.
pub(crate) fn width(win: WinId) -> f32 {
    let show = state::store().with(|s| s.prefs.show_side);
    if !show || win_w(win) < 760.0 {
        return 0.0;
    }
    data().with(|d| d.prefs.width.clamp(WIDTHS.0, WIDTHS.1)) as f32
}

/// Window `win`'s sidebar, at its width (none when hidden): fills its parent's height.
pub(crate) fn sidebar(win: WinId) -> impl IntoElement {
    start();
    let view_s = signal(View::default());
    VIEWS.with(|m| m.borrow_mut().insert(win, view_s));
    let w = computed(move || width(win));
    let shown = computed(move || w.get() > 0.0);
    // shown again: the drives' space and the recent rows brought up to date
    effect(move || {
        if shown.get() {
            untracked(|| {
                refresh_space();
                sync();
            });
        }
    });
    let prefs = computed(move || data().with(|d| d.prefs.clone()));
    let items = computed(move || data().with(|d| d.items.clone()));
    let rows = computed(move || {
        let h = view_s.with(|v| v.h);
        prefs.with(|p| items.with(|it| layout(p, it, h)))
    });
    let scroll = move || view_s.with(|v| v.y);
    // the place on screen: the last row going there (Pictures rather than Gallery, which lists the same folder), not
    // a recent one
    let q = computed(move || state::focus_of(win).and_then(state::pane).map(|p| p.args.q).unwrap_or_default());
    let mark = computed(move || {
        let cur = current(&q.get());
        if cur.is_empty() {
            return None;
        }
        items.with(|it| it.iter().rposition(|i| i.kind != Kind::Child && i.target.to_lowercase() == cur))
    });
    let set_y = move |y: f32| {
        let (total, h) = (rows.with_untracked(|r| r.1), view_s.with_untracked(|v| v.h));
        let y = y.clamp(0.0, max_scroll(total, h));
        if view_s.with_untracked(|v| v.y) != y {
            view_s.update(|v| v.y = y);
        }
    };
    // the rows read again (`Side::rebuild`): nothing lit or pressed any more, the scroll kept within the new length
    // (which rows, not a drive's space read again)
    let shape = computed(move || items.with(|v| v.iter().map(|i| (i.kind, i.target.clone())).collect::<Vec<_>>()));
    effect(move || {
        shape.with(|_| ());
        untracked(|| {
            if view_s.with(|v| v.hot.is_some()) {
                view_s.update(|v| v.hot = None);
            }
        });
    });
    effect(move || {
        let total = rows.with(|r| r.1);
        untracked(|| {
            let (y, h) = view_s.with(|v| (v.y, v.h));
            let c = y.clamp(0.0, max_scroll(total, h));
            if c != y {
                view_s.update(|v| v.y = c);
            }
        });
    });
    let hot_at = move |x: f32, y: f32| -> Option<usize> {
        if x >= w.get_untracked() - 5.0 {
            return None;
        }
        let off = view_s.with_untracked(|v| v.y);
        items.with_untracked(|it| rows.with_untracked(|r| item_at(it, &r.0, y + off)))
    };

    let panel = view()
        .relative()
        .flex_none()
        .h_full()
        .overflow_hidden()
        .w(move || px(w.get()))
        .bg(c(|t| t.card))
        .cursor(move || if view_s.with(|v| v.hot.is_some()) { Cursor::Pointer } else { Cursor::Auto })
        .on_layout(move |b: &Bounds<Points>| {
            let h = b.size.height.0;
            if view_s.with_untracked(|v| v.h) != h {
                view_s.update(|v| v.h = h);
                let y = view_s.with_untracked(|v| v.y);
                set_y(y);
            }
        })
        .on_mouse_enter(move |_: &MouseEvent| {
            if !view_s.with_untracked(|v| v.tracking) {
                view_s.update(|v| v.tracking = true);
                refresh_space(); // the pointer came over the panel
                sync();
            }
        })
        .on_mouse_move(move |e: &MouseEvent| {
            let v = view_s.with_untracked(|v| (v.sizing.is_some() || v.grab.is_some(), v.hot));
            if v.0 {
                return;
            }
            let hot = hot_at(e.position.x.0, e.position.y.0);
            if hot != v.1 {
                view_s.update(|v| v.hot = hot);
            }
        })
        .on_mouse_leave(move |_: &MouseEvent| {
            view_s.update(|v| {
                v.tracking = false;
                v.hot = None;
            })
        })
        .on_wheel(move |e: &WheelEvent| {
            // notches of the wheel (Windows' delta / 120): 1.5 rows each
            let notches = match e.delta {
                WheelDelta::Lines(p) => p.y / wheel_lines(),
                WheelDelta::Points(p) => p.y.0 / (16.0 * wheel_lines()),
            };
            let rh = prefs.with_untracked(row_h);
            set_y(view_s.with_untracked(|v| v.y) + notches * 1.5 * rh);
        })
        .on_context_menu(move |e: &ContextMenuEvent| {
            let i = hot_at(0.0, e.position.y.0);
            menu(win, view_s, i, e.page_position.x.0, e.page_position.y.0);
        });

    // the rows, clipped short of the hairline
    let content = view().absolute().left(px(0.0)).top(px(0.0)).bottom(px(0.0)).right(px(1.0)).overflow_hidden().child(dynamic(move || {
        let n = items.with(|i| i.len());
        (0..n).map(|i| row(win, i, items, prefs, rows, view_s, mark, w)).collect::<Vec<_>>()
    }));

    // a drag over Bookmarks: the section framed, as where it lands; files dropped there are bookmarked
    let marks = computed(move || {
        items.with(|it| {
            rows.with(|r| {
                let idx: Vec<usize> = (0..it.len()).filter(|&i| matches!(it[i].kind, Kind::Head(2) | Kind::Mark)).collect();
                Some((r.0[*idx.first()?].0, r.0[*idx.last()?].1))
            })
        })
    });
    // (the window's drop target, `drop.rs`, asks `over_marks` and calls `dropping` and `bookmark`)
    MARKS.with(|m| m.borrow_mut().insert(win, marks));
    let drop_zone = view()
        .absolute()
        .left(px(0.0))
        .right(px(1.0))
        .top(move || px(marks.get().map_or(-10000.0, |m| m.0 - scroll())))
        .h(move || px(marks.get().map_or(0.0, |m| m.1 - m.0)))
        .pointer_events(PointerEvents::None)
        .child(
            view()
                .absolute()
                .left(px(4.0))
                .top(px(-2.0))
                .bottom(px(-2.0))
                .right(px(4.0))
                .rounded(px(7.0))
                .border(px(1.0))
                .bg(move || hex(now().accent).opacity(0.10))
                .border_color(c(|t| t.accent))
                .opacity(move || if view_s.with(|v| v.dropping) { 1.0_f32 } else { 0.0 })
                .pointer_events(PointerEvents::None),
        );

    // the scrollbar: its strip (16 wide) pages or grabs the thumb
    let th = move || {
        let (total, h, y) = (rows.with(|r| r.1), view_s.with(|v| v.h), scroll());
        thumb(total, h, y)
    };
    let strip = view()
        .absolute()
        .top(px(0.0))
        .bottom(px(0.0))
        .right(px(0.0))
        .w(px(16.0))
        .pointer_events(move || if th().is_some() { PointerEvents::Auto } else { PointerEvents::None })
        .claim_touches(TouchClaim::on_start().ask(move |r: &ClaimRequest| {
            if th().is_some() {
                r.claim();
            }
        }))
        .keep_touches(true)
        .on_responder_grant(move |e: &ResponderEvent| {
            let Some((top, len)) = untracked(th) else { return };
            let y = e.location.y.0;
            if y >= top && y < top + len {
                view_s.update(|v| v.grab = Some((y - top, top)));
            } else {
                let page = view_s.with_untracked(|v| v.h) - prefs.with_untracked(row_h);
                set_y(view_s.with_untracked(|v| v.y) + if y < top { -page } else { page });
            }
        })
        .on_responder_move(move |e: &ResponderEvent| {
            let Some((_, top0)) = view_s.with_untracked(|v| v.grab) else { return };
            let (total, h) = (rows.with_untracked(|r| r.1), view_s.with_untracked(|v| v.h));
            let len = (h * h / total).max(24.0);
            let t = ((top0 + e.gesture.delta.y.0) / (h - len).max(1.0)).clamp(0.0, 1.0);
            set_y(t * max_scroll(total, h));
        })
        .on_responder_release(move |_: &ResponderEvent| view_s.update(|v| v.grab = None))
        .on_responder_terminate(move |_: &ResponderEvent| view_s.update(|v| v.grab = None))
        .child(
            view()
                .absolute()
                .right(px(6.0))
                .w(move || px(if view_s.with(|v| v.grab.is_some()) { 7.0 } else { 4.0 }))
                .top(move || px(th().map_or(0.0, |t| t.0)))
                .h(move || px(th().map_or(0.0, |t| t.1)))
                .rounded(move || px(if view_s.with(|v| v.grab.is_some()) { 3.5 } else { 2.0 }))
                .bg(move || hex(now().muted).opacity(if th().is_none() { 0.0 } else if view_s.with(|v| v.grab.is_some()) { 0.9 } else { 0.45 }))
                .pointer_events(PointerEvents::None),
        );

    // the right edge's few px: dragged, they size the panel
    let edge = view()
        .absolute()
        .top(px(0.0))
        .bottom(px(0.0))
        .right(px(0.0))
        .w(px(5.0))
        .cursor(Cursor::EwResize)
        .claim_touches(TouchClaim::on_start().ask(move |r: &ClaimRequest| r.claim()))
        .keep_touches(true)
        .on_responder_grant(move |_: &ResponderEvent| {
            let w0 = data().with_untracked(|d| d.prefs.width.clamp(WIDTHS.0, WIDTHS.1));
            view_s.update(|v| {
                v.sizing = Some(w0);
                v.hot = None;
            });
        })
        .on_responder_move(move |e: &ResponderEvent| {
            let Some(w0) = view_s.with_untracked(|v| v.sizing) else { return };
            let nw = (w0 as f32 + e.gesture.delta.x.0).round() as i32;
            let nw = nw.clamp(WIDTHS.0, WIDTHS.1);
            if data().with_untracked(|d| d.prefs.width) != nw {
                data().update(|d| d.prefs.width = nw);
            }
        })
        .on_responder_release(move |_: &ResponderEvent| {
            view_s.update(|v| v.sizing = None);
            save();
        })
        .on_responder_terminate(move |_: &ResponderEvent| {
            view_s.update(|v| v.sizing = None);
            save();
        });

    panel
        .child(content)
        .child(drop_zone)
        // flush against the window's left edge: a panel, a hairline along its right
        .child(view().absolute().top(px(0.0)).bottom(px(0.0)).right(px(0.0)).w(px(1.0)).bg(c(|t| t.line)))
        .child(strip)
        .child(edge)
}

/// Row `i` of the panel (`Side::paint`'s loop body), placed by `rows` and scrolled by the view's `y`.
#[allow(clippy::too_many_arguments)]
fn row(win: WinId, i: usize, items: Memo<Vec<Item>>, prefs: Memo<Prefs>, rows: Memo<(Vec<(f32, f32)>, f32)>, view_s: Signal<View>, mark: Memo<Option<usize>>, w: Memo<f32>) -> AnyElement {
    let Some(it) = untracked(|| items.with(|v| v.get(i).cloned())) else { return view().into_element() };
    let geom = move || rows.with(|r| r.0.get(i).copied().unwrap_or((0.0, 0.0)));
    let top = move || px((geom().0 - view_s.with(|v| v.y)).round());
    let hgt = move || geom().1 - geom().0;
    // the row's box: 6 in from either side
    let rw = move || (w.get() - 12.0).max(0.0);
    let base = view().absolute().left(px(6.0)).top(top).h(move || px(hgt())).w(move || px(rw()));
    if it.kind == Kind::Sep {
        return base
            .pointer_events(PointerEvents::None)
            .child(view().absolute().left(px(4.0)).right(px(4.0)).top(move || px((hgt() / 2.0).floor())).h(px(1.0)).bg(c(|t| t.line)))
            .into_element();
    }
    let on = move || mark.get() == Some(i);
    let hot = move || view_s.with(|v| v.hot == Some(i) || v.menu == Some(i));
    let target = it.target.clone();
    let mosaic = it.mosaic;
    let (kind, key, muted_label) = (it.kind, it.ikey().to_string(), it.target.is_empty());
    let is_drive = kind == Kind::Drive;
    let drive = move || is_drive && prefs.with(|p| p.bars);
    let isz = move || if drive() { 32.0 } else { 16.0 };
    let ix = move || match kind {
        Kind::Child | Kind::Mark | Kind::Hist(_) => 36.0,
        _ if drive() => 14.0,
        _ => 24.0,
    };
    // a drive's name over its bar over its free space, the three centred together
    let ty = move || ((hgt() - LH - if drive() { 9.0 + SMALL_LH } else { 0.0 }) / 2.0).floor();
    let tx = move || ix() + isz() + 8.0;
    let right = move || rw() - 10.0;
    let mut v = base
        .child(
            view()
                .absolute()
                .inset(px(0.0))
                .rounded(px(6.0))
                .bg(move || {
                    let t = now();
                    match (on(), hot()) {
                        (true, false) => hex(mix(t.card, t.hl, 0.85)),
                        (_, true) => hex(t.hl),
                        _ => hex(t.card).opacity(0.0),
                    }
                })
                .pointer_events(PointerEvents::None),
        )
        // a short accent bar at the row's left, as Explorer's navigation pane marks where you are
        .child(
            view()
                .absolute()
                .left(px(1.0))
                .w(px(3.0))
                .top(move || px(((hgt() - (16.0_f32).min(hgt() - 8.0)) / 2.0).floor()))
                .h(move || px((16.0_f32).min(hgt() - 8.0).max(0.0)))
                .rounded(px(2.0))
                .bg(c(|t| t.accent))
                .opacity(move || if on() { 1.0_f32 } else { 0.0 })
                .pointer_events(PointerEvents::None),
        );
    if let Kind::Head(k) = kind {
        // its chevron, in the gutter: › folded, ⌄ open
        v = v.child(
            canvas(move || {
                let open = prefs.with(|p| p.is_open(k));
                let (cx, cy, h) = (12.0, hgt() / 2.0, 3.5);
                let col = hex(now().muted);
                if open {
                    paint::chevron(cx, cy, h, true, col, 1.3)
                } else {
                    paint::strokes(&[&[(cx - h / 2.0, cy - h), (cx + h / 2.0, cy), (cx - h / 2.0, cy + h)]], col, 1.3)
                }
            })
            .absolute()
            .inset(px(0.0))
            .pointer_events(PointerEvents::None),
        );
    }
    let icon = computed(move || global::<Icons>().with(|i| i.0.get(&key).cloned()));
    v = v.child(dynamic(move || {
        icon.get().map(|src| {
            image(src)
                .absolute()
                .left(move || px(ix()))
                .top(move || px(((hgt() - isz()) / 2.0).floor()))
                .w(move || px(isz()))
                .h(move || px(isz()))
                .pointer_events(PointerEvents::None)
        })
    }));
    if kind == Kind::Drive {
        let space = move || items.with(|v| v.get(i).and_then(|it| it.space));
        let sy = move || ty() + LH + 9.0;
        let free = move || space().map(|(f, _)| t("side.free").replace("{n}", &crate::support::fmt_size(f as i64))).unwrap_or_default();
        let total = move || space().map(|(_, tt)| crate::support::fmt_size(tt as i64)).unwrap_or_default();
        let used = move || space().map_or(0.0, |(f, tt)| 1.0 - f as f32 / tt as f32);
        let bar_w = move || (right() - tx()).max(0.0);
        let shown = move || drive() && space().is_some();
        v = v.child(
            view()
                .absolute()
                .inset(px(0.0))
                .opacity(move || if shown() { 1.0_f32 } else { 0.0 })
                .pointer_events(PointerEvents::None)
                .child(small(move || SharedString::from(free())).absolute().left(move || px(tx())).top(move || px(sy())))
                .child(small(move || SharedString::from(total())).absolute().left(move || px(right() - measure_text("9px 'Segoe UI'", &total()).0.ceil())).top(move || px(sy())))
                .child(view().absolute().left(move || px(tx())).top(move || px(ty() + LH + 4.0)).w(move || px(bar_w())).h(px(4.0)).rounded(px(2.0)).bg(c(|t| t.line)))
                .child(
                    view()
                        .absolute()
                        .left(move || px(tx()))
                        .top(move || px(ty() + LH + 4.0))
                        .w(move || {
                            let w = (bar_w() * used()).round();
                            px(if w > 0.0 { w.max(4.0) } else { 0.0 })
                        })
                        .h(px(4.0))
                        .rounded(px(2.0))
                        .bg(move || hex(data::usage_color(used()))),
                ),
        );
    }
    let name = it.label.clone();
    v = v.child(
        view()
            .absolute()
            .left(move || px(tx()))
            .top(move || px(ty()))
            .h(px(LH))
            .w(move || px((rw() - 8.0 - tx()).max(0.0)))
            .overflow_hidden()
            .pointer_events(PointerEvents::None)
            // clipped, not cut with "…" (the old `put` under a clip)
            .child(text(name).font_family(FONT).text_size(px(12.0)).line_height(nsh_core::LineHeight::Points(Points(LH))).whitespace_nowrap().text_color(move || hex(if muted_label { now().muted } else { now().text }))),
    );
    if it.target.is_empty() {
        return v.pointer_events(PointerEvents::None).into_element();
    }
    let t2 = target.clone();
    v.on_press(move |e: &PressEvent| click(win, i, e.position.x.0 + 6.0, &target, mosaic, false))
        .on_mouse_up(move |e: &MouseEvent| {
            // a middle-click (`WM_MBUTTONUP`): a header's chevron folds as a click does, anything else opens in a tab
            if e.button == Some(MouseButton::Middle) {
                click(win, i, e.position.x.0 + 6.0, &t2, mosaic, true);
            }
        })
        .on_context_menu(move |e: &ContextMenuEvent| menu(win, view_s, Some(i), e.page_position.x.0, e.page_position.y.0))
        .into_element()
}

/// Text in the 9 px face (a drive's space), muted.
fn small(s: impl IntoReactive<SharedString>) -> Text {
    text(s).font_family(FONT).text_size(px(9.0)).line_height(nsh_core::LineHeight::Points(Points(SMALL_LH))).whitespace_nowrap().text_color(c(|t| t.muted))
}

/// The release of a press on row `i` at `x` (panel coordinates): a header's chevron folds or unfolds its rows
/// (Bookmarks' whole row); anything else goes to its place (`tab`: a middle-click, in a new tab behind).
fn click(win: WinId, i: usize, x: f32, target: &str, mosaic: bool, tab: bool) {
    let kind = data().with_untracked(|d| d.items.get(i).map(|it| it.kind));
    if let Some(Kind::Head(k)) = kind {
        if k == 2 || x < 30.0 {
            data().update(|d| {
                let o = d.prefs.open(k);
                *o = !*o;
            });
            rebuild();
            save();
            return;
        }
    }
    if tab {
        go_place_tab(win, target, mosaic);
    } else {
        go_place(win, target, mosaic);
    }
}

/// Windows' lines per wheel notch (3 unless changed).
fn wheel_lines() -> f32 {
    let mut n: u32 = 3;
    // SAFETY: SPI_GETWHEELSCROLLLINES into a u32.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(0x68, 0, &mut n as *mut u32 as *mut _, 0);
    }
    if n == 0 || n == u32::MAX {
        3.0
    } else {
        n as f32
    }
}

// ---- the right-click menu (`native_side.rs` `menu`) ---------------------------------------------------------

/// Right-click: what can be done with the row under the pointer, then what the panel shows.
fn menu(win: WinId, view_s: Signal<View>, i: Option<usize>, x: f32, y: f32) {
    use super::menu::Item as M;
    view_s.update(|v| v.menu = i); // the row the menu is for stays lit
    let (it, p, qa) = data().with_untracked(|d| (i.and_then(|i| d.items.get(i).cloned()), d.prefs.clone(), d.kids.get("qa:").cloned().unwrap_or_default()));
    let cur_dir = state::focus_untracked(win).and_then(state::pane_untracked).and_then(|p| search::listed_dir(&p.args.q));
    let mut v: Vec<M> = Vec::new();
    if let Some(Item { kind: Kind::Hist(at), target, mosaic, .. }) = &it {
        let (at, tg, mosaic) = (*at, target.clone(), *mosaic);
        v.push(M::new(t("menu.open"), move || go_place(win, &tg, mosaic)).bold(true));
        v.push(M::new(t("menu.undo"), move || super::history::undo_at(win, Some(at), |_| {})));
        v.push(M::sep());
        v.push(M::new(t("side.hide"), move || show(8)));
        v.push(M::sep());
    } else if let Some(it) = &it {
        let real = it.target.contains('\\'); // a drive, a folder, a file, a share
        let list = crate::support::list_of(&it.target);
        let dir = list.is_some() || (it.mosaic && std::path::Path::new(&it.target).is_dir());
        let explorer = match () {
            _ if it.target == "home:" => Some(it.icon.clone()),
            _ => list.map(|l| l.2.to_string()).or_else(|| (real && dir).then(|| it.target.clone())),
        };
        let (target, mosaic) = (it.target.clone(), it.mosaic);
        let tg = target.clone();
        v.push(M::new(t("menu.open"), move || go_place(win, &tg, mosaic)).bold(true));
        if dir {
            let tg = target.clone();
            v.push(M::new(t("menu.open_tab"), move || go_place_tab(win, &tg, mosaic)));
        }
        if let Some(x) = explorer {
            v.push(M::new(t("side.open_explorer"), move || if x.starts_with("shell:") { crate::shell::open_special(&x) } else { crate::shell::open(&x) }));
        }
        if matches!(it.kind, Kind::Child | Kind::Mark) && real {
            let tg = target.clone();
            v.push(M::new(t("menu.open_folder"), move || crate::shell::reveal(&tg)));
        }
        if real {
            let tg = target.clone();
            v.push(M::new(t("menu.copy_path"), move || {
                let _ = set_clipboard_text(tg.clone()); // written as asked; how it went is not waited for
            }));
        }
        v.push(M::sep());
        if real && dir && it.kind != Kind::Drive {
            let pinned = qa.iter().any(|(_, d)| d.eq_ignore_ascii_case(&it.target));
            let tg = target.clone();
            v.push(if pinned { M::new(t("side.unpin"), move || data::quick_access(vec![tg.clone()], false)) } else { M::new(t("side.pin"), move || data::quick_access(vec![tg.clone()], true)) });
        }
        match it.kind {
            Kind::Pin => {}
            Kind::Mark => {
                let tg = target.clone();
                v.push(M::new(t("side.unmark"), move || {
                    data().update(|d| d.prefs.bookmarks.retain(|b| *b != tg));
                    rebuild();
                    save();
                }))
            }
            Kind::Head(2) => v.push(M::new(t("side.hide"), move || show(7))),
            Kind::Head(6) => v.push(M::new(t("side.hide"), move || show(8))),
            Kind::Child if !real || it.target.starts_with(r"\\") || it.target.len() <= 3 => {} // a place's drive or server
            Kind::Child => {
                let tg = target.clone();
                v.push(M::new(t("side.remove_recent"), move || {
                    crate::recent::forget(&tg);
                    rebuild();
                }))
            }
            _ => {
                let tg = target.clone();
                v.push(M::new(t("side.hide"), move || {
                    data().update(|d| d.prefs.hidden.push(tg.to_lowercase()));
                    rebuild();
                    save();
                }))
            }
        }
        if it.kind == Kind::Drive && data::removable(&it.target) {
            let tg = target.clone();
            v.push(M::new(t("side.eject"), move || crate::shell::item_verb(&tg, "eject")));
        }
        if real {
            let tg = target.clone();
            v.push(M::new(t("menu.properties"), move || crate::shell::properties(tg.clone())));
        }
        v.push(M::sep());
    }
    if let Some(d) = cur_dir.filter(|d| !qa.iter().any(|(_, x)| x.eq_ignore_ascii_case(d))) {
        v.push(M::new(t("side.pin_current"), move || data::quick_access(vec![d.clone()], true)));
    }
    let mut q = p.clone();
    let shows = [("side.bookmarks", 7), ("side.recent_files", 0), ("side.recent_folders", 1), ("side.folders", 2), ("side.places", 3), ("side.terminals", 4), ("side.drives", 5), ("side.usage", 6), ("menu.history", 8)];
    let sub = shows.iter().map(|&(k, n)| M::new(t(k), move || show(n)).checked(*q.flag(n))).collect();
    v.push(M::sub(t("side.show"), sub));
    let sub = [5usize, 10, 20]
        .iter()
        .map(|&n| {
            M::new(n.to_string(), move || {
                data().update(|d| d.prefs.recent_n = n);
                rebuild();
                save();
            })
            .checked(p.recent_n == n)
        })
        .collect();
    v.push(M::sub(t("side.recent_count"), sub));
    v.push(
        M::new(t("side.compact"), || {
            data().update(|d| d.prefs.compact = !d.prefs.compact);
            rebuild();
            save();
        })
        .checked(p.compact),
    );
    v.push(M::sep());
    v.push(M::new(t("side.clear_recent"), || {
        crate::recent::clear();
        rebuild();
    }));
    v.push(
        M::new(t("side.unhide"), || {
            data().update(|d| d.prefs.hidden.clear());
            rebuild();
            save();
        })
        .disabled(p.hidden.is_empty()),
    );
    // the check column always, like the old `cascade(.., checks: true, ..)`
    let done: Box<dyn FnOnce()> = Box::new(move || {
        view_s.update(|v| {
            v.menu = None;
            v.hot = None;
        })
    });
    super::menu::show(win, super::menu::At::Point { x, y, above: y }, v, super::menu::Opts { checks: true, done: Some(done), ..Default::default() });
}

/// A "Show" switch flipped (`A::Show`).
fn show(n: u8) {
    data().update(|d| {
        let f = d.prefs.flag(n);
        *f = !*f;
    });
    rebuild();
    save();
}
