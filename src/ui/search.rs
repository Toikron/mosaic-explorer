//! Searching and the rows it lists, per pane, as the old window does it (`native.rs`: `run`, `done`, `ensure`,
//! `row`, `visit`, `go_hist`, `browse_to`, `up_dir`): a search answers its first page (`PG` rows); the rest are
//! fetched when a row on screen needs them, and the newest `KEEP` pages stay in memory. A newer search of the
//! same pane supersedes an older one still running.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use nsh_core::prelude::*;

use super::state::{self, PaneId};
use crate::application::status::IndexStatus;
use crate::backend::{SearchBackend, SearchHandle};
use crate::{ext_of, find, find_slot, type_cache, SearchArgs};

pub(crate) const PG: usize = 100;
const KEEP: usize = 60;
/// Typing: the search starts this long after the last key (`T_TYPE`).
pub(crate) const TYPE_MS: u64 = 60;

static BACKEND: OnceLock<SearchBackend> = OnceLock::new();

pub(crate) fn backend() -> &'static SearchBackend {
    BACKEND.get_or_init(SearchBackend::detect)
}

/// One listed file or folder, formatted for the columns.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Row {
    pub path: String,
    pub name: String,
    pub dir: String,
    pub size: i64,
    pub size_s: String,
    pub ty: String,
    pub date: String,
    pub created: String,
    pub accessed: String,
    /// Explorer's letters: R H S A…
    pub attrs: String,
    pub modified: i64,
    pub attributes: u32,
    pub hidden: bool,
    pub is_dir: bool,
    /// A group's heading (Group by): `name` is its label and count, `path` a key no file has.
    pub head: bool,
}

/// Group by in a pane's rows: where each group starts (the result's own index) and its name, and the row each
/// one's heading is on.
#[derive(Clone, Default, PartialEq, Debug)]
struct Groups {
    starts: Vec<(usize, String)>,
    heads: Vec<usize>,
}
impl Groups {
    fn new(starts: Vec<(usize, String)>) -> Groups {
        let heads = starts.iter().enumerate().map(|(k, g)| g.0 + k).collect();
        Groups { starts, heads }
    }
}

#[derive(Default)]
struct Pages {
    args: Option<SearchArgs>,
    pages: HashMap<usize, Vec<Row>>,
    order: VecDeque<usize>,
    /// Rows: items and headings.
    matches: usize,
    groups: Groups,
    /// Pages asked for on a thread (`row_shown`), not here yet.
    pending: HashSet<usize>,
    /// Pages that came back empty/failed for the current result, so we don't retry them in a tight loop.
    failed: HashSet<usize>,
}
thread_local!(static PAGES: RefCell<HashMap<PaneId, Pages>> = RefCell::new(HashMap::new()));

/// Before the window: the index opened on a thread, so the first search finds it ready.
pub(crate) fn warm() {
    std::thread::spawn(|| {
        backend();
    });
}

fn seq_of(id: PaneId) -> u64 {
    state::results().with_untracked(|r| r.0.get(&id).map_or(0, |r| r.seq))
}

/// The arguments a pane's search really runs with: its words, scoped by its tab (`TabOpts::scope`).
fn scoped(id: PaneId, a: &SearchArgs) -> SearchArgs {
    let mut a = a.clone();
    let scope = state::store().with_untracked(|s| {
        let p = s.panes.get(&id)?;
        let w = s.wins.iter().find(|w| w.id == p.win)?;
        w.tabs.iter().find(|t| t.root.leaves().contains(&id)).and_then(|t| t.o.scope.clone())
    });
    if let Some(dir) = scope.filter(|d| !d.is_empty()) {
        if !a.q.contains("child:\"") && !a.q.contains("descendant:\"") {
            a.q = format!("descendant:\"{}\" {}", dir.trim_end_matches('\\'), a.q);
        }
    }
    a
}

/// Per pane, what a live refresh weighs (`live_cost`, `live_at`, `poll_y`, `meta_gen`, `fresh`, `typing`).
struct Live {
    /// The next result is a new search's, not a refresh's.
    fresh: bool,
    /// What the last refresh cost, and when it finished (or the one running started).
    cost: Duration,
    at: Instant,
    /// Where the list was at the last poll: scrolling since, no refresh.
    poll_y: f64,
    meta_gen: usize,
    /// A typed search waits for its start (`T_TYPE`).
    typing: bool,
    /// The main search currently running `(seq, started_at)`. `poll_view` waits it out so it
    /// never livelocks by superseding an in-flight user search/sort.
    in_flight: Option<(u64, Instant)>,
    /// Cooperative cancel token for the active main search.
    cancel: Option<Arc<AtomicBool>>,
    /// Cooperative cancel token shared by in-flight page fetches of the current result.
    page_cancel: Option<Arc<AtomicBool>>,
}
impl Default for Live {
    fn default() -> Self {
        Live {
            fresh: false,
            cost: Duration::ZERO,
            at: Instant::now(),
            poll_y: 0.0,
            meta_gen: 0,
            typing: false,
            in_flight: None,
            cancel: None,
            page_cancel: None,
        }
    }
}
thread_local!(static LIVE: RefCell<HashMap<PaneId, Live>> = RefCell::new(HashMap::new()));
fn live<R>(id: PaneId, f: impl FnOnce(&mut Live) -> R) -> R {
    LIVE.with(|l| f(l.borrow_mut().entry(id).or_default()))
}

fn pane_slot(id: PaneId, page: bool) -> u64 {
    ((std::process::id() as u64) << 32) | ((id as u64) << 1) | u64::from(page)
}

fn cancel_service_slot(slot: u64, seq: u64) {
    if matches!(backend().handle(), SearchHandle::Service(_)) {
        std::thread::spawn(move || {
            backend().handle().cancel(slot, seq);
        });
    }
}

fn cancel_main(id: PaneId) {
    let prev = live(id, |l| (l.cancel.take(), l.in_flight.take()));
    if let Some(flag) = prev.0 {
        flag.store(true, Ordering::Release);
    }
    if let Some((old_seq, _)) = prev.1 {
        cancel_service_slot(pane_slot(id, false), old_seq);
    }
}

fn reset_page_cancel(id: PaneId) -> Arc<AtomicBool> {
    let next = Arc::new(AtomicBool::new(false));
    let old = live(id, |l| l.page_cancel.replace(next.clone()));
    if let Some(flag) = old {
        flag.store(true, Ordering::Release);
    }
    next
}

fn current_page_cancel(id: PaneId) -> Arc<AtomicBool> {
    live(id, |l| l.page_cancel.get_or_insert_with(|| Arc::new(AtomicBool::new(false))).clone())
}

/// Search pane `id` again with its current arguments, `delay_ms` from now unless a newer call comes first.
/// `keep`: a refresh of the same search (selection and scroll stay, items that moved slide).
pub(crate) fn run(id: PaneId, delay_ms: u64, keep: bool) {
    if state::pane_untracked(id).is_none() {
        return;
    }
    let seq = seq_of(id) + 1;
    state::update_result(id, |r| r.seq = seq);
    cancel_main(id);
    if !keep {
        reset_page_cancel(id);
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = cancel.clone();
    live(id, |l| {
        l.fresh |= !keep;
        l.typing = delay_ms > 0;
        l.in_flight = Some((seq, Instant::now()));
        l.cancel = Some(cancel.clone());
        l.at = Instant::now(); // keeps `poll_view` from superseding an active user search or sort
    });
    spawn(async move {
        if delay_ms > 0 {
            timer(Duration::from_millis(delay_ms)).await;
            if seq_of(id) != seq || cancel.load(Ordering::Relaxed) {
                return;
            }
        }
        live(id, |l| l.typing = false);
        super::tabs_follow::ran(id, keep); // synced browsing (`navsync`)
        let Some(p) = state::pane_untracked(id) else {
            live(id, |l| {
                if l.in_flight.is_some_and(|(s, _)| s == seq) {
                    l.in_flight = None;
                    l.cancel = None;
                }
            });
            return;
        };
        // a new listing in Windows view: its folder's own view and sort
        if !keep && state::store().with_untracked(|s| s.prefs.windows) {
            let (g, s) = view_for(&p.args.q);
            shape(id, g, s);
            if seq_of(id) != seq || cancel.load(Ordering::Relaxed) {
                return;
            }
            if let Some((by, desc)) = sort_for(&p.args.q) {
                state::update_pane(id, |p| (p.args.sort, p.args.dir) = (by, if desc { "desc" } else { "asc" }.into()));
            }
        }
        let Some(p) = state::pane_untracked(id) else { return };
        state::update_result(id, |r| {
            if !keep {
                r.busy = Some(Instant::now());
            }
            r.terms = crate::support::terms(&p.args.q);
        });
        let a = scoped(id, &p.args);
        let q = a.clone();
        let slot = pane_slot(id, false);
        let grouping = !p.grid && state::store().with_untracked(|s| s.prefs.grouped) && crate::support::GROUPS.contains(&p.args.sort.as_str());
        let res = blocking(move || {
            let r = find_slot(&q, 0, PG, &backend().handle(), Some(&cancel_bg), Some((slot, seq)));
            if r.cancelled || cancel_bg.load(Ordering::Relaxed) {
                return None;
            }
            let groups = if grouping { group_starts(&q, r.total) } else { Vec::new() };
            Some((r, backend().status(), groups))
        })
        .await;
        if seq_of(id) != seq {
            return; // superseded; newer search owns `in_flight` and `busy`
        }
        live(id, |l| {
            if l.in_flight.is_some_and(|(s, _)| s == seq) {
                l.in_flight = None;
                l.cancel = None;
            }
            l.at = Instant::now();
        });
        let Ok(Some((r, st, groups))) = res else {
            state::update_result(id, |s| s.busy = None);
            return;
        };
        done(id, a, r, st, Groups::new(groups));
    });
}

/// Group by: where each group starts in a result of `total` items, from every item's place in it (ponytail: 50,000
/// items at most) (`done`'s `gstarts`).
fn group_starts(a: &SearchArgs, total: usize) -> Vec<(usize, String)> {
    if total > 50_000 {
        return Vec::new();
    }
    let all = find(a, 0, total, &backend().handle()).hits;
    let mut g: Vec<(usize, String)> = Vec::new();
    for (i, h) in all.iter().enumerate() {
        let l = crate::support::group_label(&a.sort, h);
        if g.last().is_none_or(|x| x.1 != l) {
            g.push((i, l));
        }
    }
    g
}

/// Group by's heading row for a group of `n` items.
fn head_row(label: &str, n: usize) -> Row {
    Row {
        path: format!("\0group:{label}"),
        name: format!("{label} ({})", super::actions::num(n)),
        dir: String::new(),
        size: 0,
        size_s: String::new(),
        ty: String::new(),
        date: String::new(),
        created: String::new(),
        accessed: String::new(),
        attrs: String::new(),
        modified: 0,
        attributes: 0,
        hidden: false,
        is_dir: false,
        head: true,
    }
}

/// Page `k` of a search's rows: its items, with Group by's headings among them (`ensure`). Empty when the result
/// changed under it.
fn page_rows(a: &SearchArgs, g: &Groups, matches: usize, k: usize) -> Vec<Row> {
    page_rows_cancellable(a, g, matches, k, None)
}

fn page_rows_cancellable(a: &SearchArgs, g: &Groups, matches: usize, k: usize, cancel: Option<&AtomicBool>) -> Vec<Row> {
    if g.starts.is_empty() {
        let r = find_slot(a, k * PG, PG, &backend().handle(), cancel, None);
        if r.cancelled {
            return Vec::new();
        }
        return r.hits.into_iter().map(row).collect();
    }
    let (lo, hi) = (k * PG, ((k + 1) * PG).min(matches));
    if lo >= hi {
        return Vec::new();
    }
    let mut hits = match crate::support::back_range(&g.heads, lo, hi - 1) {
        Some((a0, b0)) => {
            let r = find_slot(a, a0, b0 + 1 - a0, &backend().handle(), cancel, None);
            if r.cancelled {
                return Vec::new();
            }
            r.hits.into_iter()
        }
        None => Vec::new().into_iter(),
    };
    let total = matches - g.starts.len();
    let mut rows = Vec::with_capacity(hi - lo);
    for d in lo..hi {
        match crate::support::back(&g.heads, d) {
            Err(k) => rows.push(head_row(&g.starts[k].1, g.starts.get(k + 1).map_or(total, |x| x.0) - g.starts[k].0)),
            Ok(_) => match hits.next() {
                Some(h) => rows.push(row(h)),
                None => break, // the result changed under it: the next one lists it again
            },
        }
    }
    rows
}

/// The row pane `id`'s result item `i` is on (Group by's headings before it counted).
pub(crate) fn row_of(id: PaneId, i: usize) -> usize {
    PAGES.with(|p| p.borrow().get(&id).map_or(i, |p| i + p.groups.starts.partition_point(|g| g.0 <= i)))
}

/// A heading row `d`'s items, as rows (a click on a heading selects its group).
pub(crate) fn group_rows(id: PaneId, d: usize) -> Option<(usize, usize)> {
    PAGES.with(|p| {
        let p = p.borrow();
        let p = p.get(&id)?;
        let k = crate::support::back(&p.groups.heads, d).err()?;
        let end = p.groups.heads.get(k + 1).map_or(p.matches, |&h| h);
        (end > d + 1).then_some((d + 1, end - 1))
    })
}

/// How many of the rows in `sel` are Group by's headings (not items).
pub(crate) fn heads_in(id: PaneId, sel: &[(usize, usize)]) -> usize {
    PAGES.with(|p| p.borrow().get(&id).map_or(0, |p| p.groups.heads.iter().filter(|&&h| super::pane::sel_has(sel, h)).count()))
}

/// A loaded row (no fetching: `get`).
fn loaded(id: PaneId, i: usize) -> Option<Row> {
    PAGES.with(|p| p.borrow().get(&id).and_then(|p| p.pages.get(&(i / PG))).and_then(|v| v.get(i % PG)).cloned())
}

/// Where the file that was item `i` is now: a live refresh moves items a few places when files come and go
/// before them. `None` when it's gone (or moved further than a page) (`relocate`).
fn relocate(id: PaneId, i: usize, path: &str) -> Option<usize> {
    let p = i / PG;
    for q in [p, p.saturating_sub(1), p + 1] {
        if q * PG >= PAGES.with(|a| a.borrow().get(&id).map_or(0, |p| p.matches)) {
            continue;
        }
        row_at(id, q * PG); // loads the page
        let k = PAGES.with(|a| a.borrow().get(&id).and_then(|p| p.pages.get(&q)).and_then(|rows| rows.iter().position(|r| r.path == path)));
        if let Some(k) = k {
            return Some(q * PG + k);
        }
    }
    None
}

/// A search answered (`done`): the rows replaced; a refresh keeps the selection on the same files, the view on
/// the same rows, and what moved slides there while what's new is outlined.
fn done(id: PaneId, a: SearchArgs, r: crate::application::SearchResult, st: IndexStatus, groups: Groups) {
    let fresh = live(id, |l| {
        let f = std::mem::take(&mut l.fresh);
        if !f {
            l.cost = l.at.elapsed();
        }
        l.at = Instant::now();
        f
    });
    set_index(&st);
    let res = state::results().with_untracked(|x| x.0.get(&id).cloned().unwrap_or_default());
    // a live refresh of a folder nothing changed in: the very rows on screen, so they stay as they are
    let matches = r.total + groups.starts.len();
    if !fresh && r.stamp.is_some() && r.stamp == res.version && matches == res.matches && r.error.is_none() && res.shown.as_ref() == Some(&a) {
        state::update_result(id, |s| s.busy = None);
        return;
    }
    let g = super::pane::geom_untracked(id);
    let l = state::list_untracked(id);
    // a live refresh keeps the selection on the same files: note where they were (up to 1000 of them)
    let at = |i: Option<usize>| i.and_then(|i| loaded(id, i).map(|r| (i, r.path)));
    let count = super::pane::sel_count(&l.sel);
    let kept: Vec<(usize, String)> = if fresh || count > 1000 { Vec::new() } else { l.sel.iter().flat_map(|&(a, b)| a..=b).filter_map(|i| at(Some(i))).collect() };
    // more than that, or some not loaded: left where they are (by position) rather than dropped
    let whole = kept.len() == count;
    let (focus, anchor) = (at(l.focus), at(l.anchor));
    // ...and the view on the same rows: the focused item if it's on screen, else the top one
    let (n, rh, h) = (g.ncols(), g.rh() as f64, g.h as f64);
    let seen = |i: usize| (i / n) as f64 * rh + rh > l.y && ((i / n) as f64 * rh) < l.y + h;
    let pin = if fresh { None } else { focus.clone().filter(|(i, _)| seen(*i)).or_else(|| at(Some((l.y / rh) as usize * n))) };
    // ...and where every loaded item was drawn (mid-slide: where it is now), so the ones that still move glide
    let before: HashMap<String, (f64, f64)> = if fresh {
        HashMap::new()
    } else {
        PAGES.with(|p| {
            p.borrow().get(&id).map_or(HashMap::new(), |p| {
                p.pages
                    .iter()
                    .flat_map(|(k, rows)| rows.iter().enumerate().map(move |(j, r)| (k * PG + j, r)))
                    .map(|(i, r)| {
                        let (s, lg) = (g.spot(i, l.y), super::pane::lag_untracked(id, &r.path));
                        (r.path.clone(), (s.0 + lg.0, s.1 + lg.1))
                    })
                    .collect()
            })
        })
    };
    let had: std::collections::HashSet<usize> = PAGES.with(|p| p.borrow().get(&id).map(|p| p.pages.keys().copied().collect()).unwrap_or_default());
    let scanning = st.state == "indexing";
    let ngroups = groups.starts.len();
    let rows: Vec<Row> = if ngroups == 0 { r.hits.into_iter().map(row).collect() } else { page_rows(&a, &groups, matches, 0) };
    PAGES.with(|p| {
        let mut all = p.borrow_mut();
        let p = all.entry(id).or_default();
        *p = Pages { args: Some(a.clone()), matches, groups, ..Default::default() };
        p.pages.insert(0, rows);
        p.order.push_back(0);
    });
    let error = r.error.clone().or((st.state == "error").then_some(st.message.clone()));
    state::update_result(id, |s| {
        s.shown = Some(a.clone());
        s.matches = matches;
        s.groups = ngroups;
        s.gen += 1;
        s.error = error;
        s.busy = None;
        s.version = r.stamp;
        s.objects = st.count;
        s.changes = st.changes;
    });
    let g = super::pane::geom_untracked(id);
    if fresh {
        state::update_list(id, |l| {
            (l.y, l.target, l.glide) = (0.0, 0.0, None);
            l.sel.clear();
            l.focus = None;
            l.anchor = None;
            l.hover = None;
        });
    } else {
        let mut sel = Vec::new();
        let mut focus2 = l.focus;
        let mut anchor2 = l.anchor;
        if !kept.is_empty() || focus.is_some() {
            for (i, p) in &kept {
                if let Some(k) = relocate(id, *i, p) {
                    sel = super::pane::sel_with(sel, k, k);
                }
            }
            focus2 = focus.as_ref().and_then(|(i, p)| relocate(id, *i, p));
            anchor2 = anchor.and_then(|(i, p)| relocate(id, i, &p));
        }
        // files come and go all the time: scroll along with the pinned row so nothing on screen jumps
        let d = pin.and_then(|(i, p)| Some((i, relocate(id, i, &p)?))).map(|(i, k)| ((k / n) as f64 - (i / n) as f64) * rh).unwrap_or(0.0);
        let keep_sel = !kept.is_empty() || focus.is_some();
        state::update_list(id, |l| {
            if keep_sel {
                if whole {
                    l.sel = sel;
                }
                l.focus = focus2;
                l.anchor = anchor2;
            }
            l.y += d;
            l.target += d;
            if let Some(gl) = &mut l.glide {
                gl.0 += d;
            }
        });
    }
    super::pane::clamp(id);
    if let Some(y) = state::pane_untracked(id).and_then(|p| p.want_y) {
        // a restored tab: where it was scrolled to
        state::update_pane(id, |p| p.want_y = None);
        state::update_list(id, |l| (l.y, l.target, l.glide) = (y, y, None));
        super::pane::clamp(id);
    }
    // what's on screen now: slide what moved from where it was, outline what's new
    if !fresh && !scanning {
        let y = state::list_untracked(id).y;
        let mut slide = HashMap::new();
        let mut born = std::collections::HashSet::new();
        for i in g.on_screen(y) {
            let Some(p) = row_at(id, i).map(|r| r.path) else { continue };
            let now = g.spot(i, y);
            match before.get(&p) {
                Some(&(x, by)) if (x, by) != now && (by - now.1).abs() < 2.0 * h => {
                    slide.insert(p, (x - now.0, by - now.1));
                }
                None if had.contains(&(i / PG)) => {
                    born.insert(p);
                }
                _ => {}
            }
        }
        if born.len() > 50 {
            born.clear(); // a folder unpacked or deleted: too many to point at
        }
        super::pane::start_fx(id, slide, born);
    }
    super::rename::listed(id);
}

/// Typing in pane `id`'s search box.
pub(crate) fn set_query(id: PaneId, q: &str) {
    if state::pane_untracked(id).is_none_or(|p| p.args.q == q) {
        return;
    }
    state::update_pane(id, |p| p.args.q = q.to_string());
    run(id, TYPE_MS, false);
}

/// Forget pane `id`'s rows (the pane is gone).
pub(crate) fn drop_pane(id: PaneId) {
    cancel_main(id);
    reset_page_cancel(id);
    PAGES.with(|p| p.borrow_mut().remove(&id));
    LIVE.with(|l| l.borrow_mut().remove(&id));
    super::tabs_follow::forget(id);
    super::pane::forget(id);
    state::results().update(|r| {
        r.0.remove(&id);
    });
    state::lists().update(|l| {
        l.0.remove(&id);
    });
}

pub(crate) fn row(h: crate::application::index::Hit) -> Row {
    let ext = if h.is_dir { None } else { ext_of(&h.name) };
    let (dir, name) = match h.path.rsplit_once('\\') {
        Some((_, "")) => ("", h.name.as_str()),
        Some(p) => p,
        None => ("", h.path.as_str()),
    };
    Row {
        name: name.to_string(),
        dir: dir.to_string(),
        size: h.size,
        size_s: if h.is_dir && h.size < 0 { String::new() } else { crate::support::fmt_size(h.size.max(0)) },
        ty: type_cache(&ext, h.is_dir),
        date: String::from_utf16_lossy(&crate::support::fmt_date(h.modified)),
        created: String::from_utf16_lossy(&crate::support::fmt_date(h.created)),
        accessed: String::from_utf16_lossy(&crate::support::fmt_date(h.accessed)),
        attrs: crate::support::attr_letters(h.attributes),
        modified: h.modified,
        attributes: h.attributes,
        hidden: h.attributes & 0x2 != 0,
        is_dir: h.is_dir,
        path: h.path,
        head: false,
    }
}

/// Row `i` of pane `id`'s search: fetched with its page now if missing, so the frame that shows it has it.
pub(crate) fn row_at(id: PaneId, i: usize) -> Option<Row> {
    PAGES.with(|all| {
        let mut all = all.borrow_mut();
        let p = all.get_mut(&id)?;
        if i >= p.matches {
            return None;
        }
        let k = i / PG;
        if !p.pages.contains_key(&k) {
            let a = p.args.clone()?;
            let rows = page_rows(&a, &p.groups, p.matches, k);
            if rows.is_empty() {
                return None;
            }
            p.pages.insert(k, rows);
            p.order.retain(|&o| o != k);
            p.order.push_back(k);
            while p.order.len() > KEEP {
                let old = p.order.pop_front().unwrap();
                p.pages.remove(&old);
            }
        }
        p.pages.get(&k).and_then(|v| v.get(i % PG)).cloned()
    })
}

/// Row `i` of pane `id`'s search for drawing: from the pages in memory; a missing page is asked for on a thread
/// (the engine never waits for the index: a thumb dragged half way down ten million rows would wait on a page
/// for every step), and the rows show when it comes (their generation bumped).
pub(crate) fn row_shown(id: PaneId, i: usize) -> Option<Row> {
    let k = i / PG;
    let ask = PAGES.with(|all| {
        let mut all = all.borrow_mut();
        let p = all.get_mut(&id)?;
        if i >= p.matches {
            return None;
        }
        if let Some(r) = p.pages.get(&k) {
            return Some(Ok(r.get(i % PG).cloned()));
        }
        if p.failed.contains(&k) || !p.pending.insert(k) {
            return Some(Ok(None));
        }
        p.args.clone().map(|a| Err((a, p.groups.clone(), p.matches)))
    });
    match ask {
        Some(Ok(r)) => r,
        Some(Err((a, g, m))) => {
            fetch_page(id, k, a, g, m, false);
            None
        }
        None => None,
    }
}

fn fetch_page(id: PaneId, k: usize, a: SearchArgs, g: Groups, matches: usize, prefetch: bool) {
    let cancel = current_page_cancel(id);
    Owner::detached().run(|| {
        spawn(async move {
            // Brief coalesce so pages dragged straight past aren't requested, without adding visible lag.
            if !prefetch {
                timer(Duration::from_millis(10)).await;
            }
            if cancel.load(Ordering::Relaxed) {
                PAGES.with(|all| all.borrow_mut().get_mut(&id).map(|p| p.pending.remove(&k)));
                return;
            }
            let wanted = prefetch
                || super::pane::shown_range(id).is_some_and(|r| r.start <= (k + 1) * PG && k * PG <= r.end + PG);
            let same = PAGES.with(|all| all.borrow().get(&id).is_some_and(|p| p.args.as_ref() == Some(&a)));
            if !wanted || !same {
                PAGES.with(|all| all.borrow_mut().get_mut(&id).map(|p| p.pending.remove(&k)));
                return;
            }
            let q = a.clone();
            let g_bg = g.clone();
            let cancel_bg = cancel.clone();
            let Ok(rows) = blocking(move || page_rows_cancellable(&q, &g_bg, matches, k, Some(&cancel_bg))).await else {
                PAGES.with(|all| all.borrow_mut().get_mut(&id).map(|p| p.pending.remove(&k)));
                return;
            };
            let got = PAGES.with(|all| {
                let mut all = all.borrow_mut();
                let Some(p) = all.get_mut(&id) else { return false };
                p.pending.remove(&k);
                // a newer search since, or cancelled: leave it untouched
                if p.args.as_ref() != Some(&a) || cancel.load(Ordering::Relaxed) {
                    return false;
                }
                if rows.is_empty() {
                    p.failed.insert(k);
                    return false;
                }
                p.pages.insert(k, rows);
                p.order.retain(|&o| o != k);
                p.order.push_back(k);
                while p.order.len() > KEEP {
                    let old = p.order.pop_front().unwrap();
                    p.pages.remove(&old);
                }
                true
            });
            if got {
                state::update_result(id, |r| r.gen += 1);
                // Warm the next page ahead of scrolling so large lists glide without blank frames.
                if !prefetch && (k + 1) * PG < matches {
                    let next_k = k + 1;
                    let should_prefetch = PAGES.with(|all| {
                        let mut all = all.borrow_mut();
                        let Some(p) = all.get_mut(&id) else { return false };
                        if p.args.as_ref() != Some(&a)
                            || p.pages.contains_key(&next_k)
                            || p.failed.contains(&next_k)
                            || !p.pending.insert(next_k)
                        {
                            return false;
                        }
                        true
                    });
                    if should_prefetch {
                        fetch_page(id, next_k, a, g, matches, true);
                    }
                }
            }
        })
    });
}

/// Paths of pane `id`'s selection: from loaded rows when possible, else from the engine by index ranges (at
/// most 20000) (`sel_paths`).
pub(crate) fn sel_paths(id: PaneId) -> Vec<String> {
    let l = state::list_untracked(id);
    let count = super::pane::sel_count(&l.sel);
    if count <= 500 {
        if let Some(v) = l.sel.iter().flat_map(|&(a, b)| a..=b).map(|i| row_at(id, i).map(|r| (!r.head).then_some(r.path))).collect::<Option<Vec<_>>>() {
            return v.into_iter().flatten().collect();
        }
    }
    let Some((args, heads)) = PAGES.with(|p| p.borrow().get(&id).and_then(|p| Some((p.args.clone()?, p.groups.heads.clone())))) else { return Vec::new() };
    let mut out: Vec<String> = Vec::new();
    for &(a, b) in &l.sel {
        let Some((a, b)) = (if heads.is_empty() { Some((a, b)) } else { crate::support::back_range(&heads, a, b) }) else { continue };
        let n = (b + 1 - a).min(20000usize.saturating_sub(out.len()));
        if n == 0 {
            break;
        }
        out.extend(find(&args, a, n, &backend().handle()).hits.into_iter().map(|h| h.path));
    }
    out
}

/// The loaded rows of pane `id`'s selection: how many, and their total size (`status`).
pub(crate) fn sel_loaded(id: PaneId) -> (usize, i64) {
    let l = state::list_untracked(id);
    PAGES.with(|p| {
        let Some(p) = p.borrow().get(&id).map(|p| p.pages.iter().map(|(k, v)| (*k, v.iter().map(|r| (r.size.max(0), r.head)).collect::<Vec<_>>())).collect::<Vec<_>>()) else { return (0, 0) };
        let (mut seen, mut bytes) = (0, 0);
        for (k, sizes) in p {
            for (j, (s, head)) in sizes.into_iter().enumerate() {
                if !head && super::pane::sel_has(&l.sel, k * PG + j) {
                    seen += 1;
                    bytes += s;
                }
            }
        }
        (seen, bytes)
    })
}

// ---- places: history, browsing ------------------------------------------------------------------------------

/// The folder a `child:"…"` / `descendant:"…"` query lists (`listed_dir`). Drive roots get their `\`.
pub(crate) fn listed_dir(q: &str) -> Option<String> {
    let q = q.trim();
    for p in ["child:\"", "descendant:\""] {
        if let Some(rest) = q.strip_prefix(p) {
            let end = rest.find('"')?;
            let d = &rest[..end];
            return Some(if d.len() == 2 && d.ends_with(':') { format!("{d}\\") } else { d.to_string() });
        }
    }
    None
}

/// The folder on screen in pane `id` (`here`), tracked.
pub(crate) fn here(id: PaneId) -> Option<String> {
    state::pane(id).and_then(|p| listed_dir(&p.args.q))
}

/// The listed folder's parent: None without a folder listing, or already at a drive's top, or a share's.
pub(crate) fn up_dir(q: &str) -> Option<String> {
    let q = q.trim();
    let dir = q.strip_prefix("child:\"").or_else(|| q.strip_prefix("descendant:\"")).and_then(|d| d.strip_suffix('"'))?;
    let p = dir.rsplit_once('\\').map(|(p, _)| p).filter(|p| !p.is_empty() && !(p.starts_with(r"\\") && !p[2..].contains('\\')))?;
    Some(if p.len() == 2 && p.ends_with(':') { format!("{p}\\") } else { p.to_string() })
}

/// The query that lists folder `dir` under the browse mode (`browse_q`).
pub(crate) fn browse_q(dir: &str) -> String {
    let deep = state::store().with_untracked(|s| s.prefs.browse) == 2 && !crate::direct::outside(dir);
    format!("{}:\"{}\"", if deep { "descendant" } else { "child" }, dir.trim_end_matches('\\'))
}

/// Remember `q` as pane `id`'s newest place (dropping any "forward" ones), after the one it is leaving (`visit`).
pub(crate) fn visit(id: PaneId, q: &str) {
    if let Some(d) = listed_dir(q) {
        crate::recent::note(&d, true);
        super::side::sync(); // the sidebar's Recent rows
    }
    state::update_pane(id, |p| {
        let cur = p.args.q.clone();
        let (v, i) = &mut p.hist;
        if v.is_empty() {
            v.push(cur);
        } else if v[*i] != cur {
            v.truncate(*i + 1);
            v.push(cur);
            *i += 1;
        }
        v.truncate(*i + 1);
        v.push(q.to_string());
        *i = v.len() - 1;
    });
}

/// Pane `id` goes to `q`: remembered as a place, searched at once.
pub(crate) fn go(id: PaneId, q: &str) {
    visit(id, q);
    state::update_pane(id, |p| p.args.q = q.to_string());
    run(id, 0, false);
}

/// Pane `id` lists folder `dir` (`browse_to`).
pub(crate) fn browse_to(id: PaneId, dir: &str) {
    go(id, &browse_q(dir));
}

fn can_go_in(p: &state::Pane, back: bool) -> bool {
    let (v, i) = &p.hist;
    if back {
        *i > 0 || v.get(*i).is_some_and(|q| *q != p.args.q)
    } else {
        *i + 1 < v.len()
    }
}

/// Whether pane `id` can go back / forward (tracked).
pub(crate) fn can_go(id: PaneId, back: bool) -> bool {
    state::pane(id).is_some_and(|p| can_go_in(&p, back))
}

/// Back / forward through the places visited. A search typed since the last move is kept as a place too.
pub(crate) fn go_hist(id: PaneId, back: bool) {
    go_hist_by(id, back, 1);
}

/// The places Back (or Forward) goes to from pane `id`, nearest first: what its right-click lists (`hist_steps`).
pub(crate) fn hist_steps(id: PaneId, back: bool) -> Vec<String> {
    let Some(p) = state::pane_untracked(id) else { return Vec::new() };
    let (v, i) = &p.hist;
    match back {
        true if v.get(*i).is_some_and(|q| *q != p.args.q) => v[..=*i].iter().rev().cloned().collect(),
        true => v[..*i].iter().rev().cloned().collect(),
        false => v.get(*i + 1..).unwrap_or_default().to_vec(),
    }
}

/// `steps` places back (or forward) at once (`go_hist_by`).
pub(crate) fn go_hist_by(id: PaneId, back: bool, steps: usize) {
    if steps == 0 || steps > hist_steps(id, back).len() {
        return;
    }
    state::update_pane(id, |p| {
        let cur = p.args.q.clone();
        let (v, i) = &mut p.hist;
        if back && v[*i] != cur {
            v.truncate(*i + 1);
            v.push(cur);
            *i += 1;
        }
        *i = if back { *i - steps } else { *i + steps };
        p.args.q = v[*i].clone();
    });
    run(id, 0, false);
}

/// Up one folder; false without a folder listing to go up from.
pub(crate) fn go_up(id: PaneId) -> bool {
    let Some(q) = state::pane_untracked(id).map(|p| p.args.q) else { return false };
    let Some(parent) = up_dir(&q) else { return false };
    browse_to(id, &parent);
    true
}

// ---- live updates (`poll`, `poll_view`, `relist_soon`) ------------------------------------------------------

/// What the index says of itself, for the status bar (`scanning`, `objects`, `content_done`, `content_total`).
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Index {
    pub scanning: bool,
    pub objects: usize,
    pub content: (usize, usize),
    /// Metadata or content is being read: the status bar's progress shows (`was_building`).
    pub building: bool,
}

/// The index's state (tracked).
pub(crate) fn index() -> Index {
    global::<Index>().get()
}

fn set_index(st: &IndexStatus) {
    let tags = state::store().with_untracked(|s| s.wins.iter().filter_map(|w| w.tabs.get(w.cur)).any(|t| s.panes.get(&t.focus).is_some_and(|p| p.args.tags)));
    let building = crate::content_progress(st.content_done, st.content_total).is_some() || (tags && crate::metadata_progress().is_some());
    let i = Index { scanning: st.state == "indexing", objects: st.count, content: (st.content_done, st.content_total), building };
    let g = global::<Index>();
    // while something is being built its progress moves without the index changing: shown every poll
    if g.with_untracked(|x| *x != i) || building {
        g.set(i);
    }
}

thread_local! {
    static FAST: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    static POLLING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Files changed here (moved, deleted…): for two seconds the index is asked every 50 ms (the service hears of a
/// change the moment it lands) and the panes on screen list again each time it changed, without the pause kept
/// between live refreshes (`relist_soon`).
pub(crate) fn relist_soon() {
    FAST.set(Some(Instant::now()));
}

/// Twice a second (every 50 ms just after a change made here): the panes on screen searched again when the index
/// changed under them (`poll`). Started with the first pane; runs as long as the view that started it.
pub(crate) fn start_poll() {
    if POLLING.replace(true) {
        return;
    }
    struct Stop;
    impl Drop for Stop {
        fn drop(&mut self) {
            POLLING.set(false);
        }
    }
    spawn(async move {
        let _stop = Stop;
        loop {
            if FAST.get().is_some_and(|t| t.elapsed() > Duration::from_secs(2)) {
                FAST.set(None);
            }
            timer(Duration::from_millis(if FAST.get().is_some() { 50 } else { 500 })).await;
            let Ok(st) = blocking(|| backend().status()).await else { continue };
            poll(&st);
        }
    });
}

fn poll(st: &IndexStatus) {
    super::pane::cut_poll(); // files cut in Explorer, or pasted: drawn faded or not
    // a busy service refuses a connection now and then (every pipe instance taken while it scans); only an
    // unreachable one for ten polls in a row (5 s) is worth offering to install
    thread_local!(static ERRS: std::cell::Cell<(u32, bool)> = const { std::cell::Cell::new((0, false)) });
    let (n, offered) = ERRS.get();
    let n = if st.state == "error" { n + 1 } else { 0 };
    ERRS.set((n, offered || n >= 10));
    if n >= 10 && !offered {
        if let Some(w) = state::store().with_untracked(|s| s.wins.first().map(|w| w.id)) {
            super::dialogs::offer_install(w);
        }
        return;
    }
    set_index(st);
    let (count, changes) = (st.count, st.changes);
    // the panes on screen: each window's current tab's, unless it's muted; and live tabs' not shown (`tab_poll`)
    let panes: Vec<(PaneId, bool)> = state::store().with_untracked(|s| {
        let mut v: Vec<(PaneId, bool)> = s
            .wins
            .iter()
            .filter_map(|w| w.tabs.get(w.cur))
            .filter(|t| !t.o.muted)
            .flat_map(|t| t.root.leaves().into_iter().map(move |p| (p, p == t.focus)))
            .collect();
        for w in &s.wins {
            for (k, t) in w.tabs.iter().enumerate() {
                if k != w.cur && t.o.live && t.o.asleep.is_none() {
                    v.extend(t.root.leaves().into_iter().filter(|p| s.panes.contains_key(p)).map(|p| (p, false)));
                }
            }
        }
        v
    });
    for (id, focused) in panes {
        // a folder the index doesn't see (a USB stick…) changed
        if focused && state::pane_untracked(id).is_some_and(|p| crate::support::watch(&p.args.q)) {
            run(id, 0, true);
            continue;
        }
        poll_view(id, count, changes);
    }
}

/// A pane's share of `poll`: its search again when the index changed under it (`poll_view`).
fn poll_view(id: PaneId, count: usize, changes: u64) {
    let Some(p) = state::pane_untracked(id) else { return };
    let res = state::results().with_untracked(|r| r.0.get(&id).map(|r| (r.objects, r.changes)).unwrap_or_default());
    // Metadata: results fill in as the metadata index reads files
    let meta = p.args.tags && live(id, |l| l.meta_gen) != crate::metadata::generation();
    // Re-ranking millions of entries costs a core for about a second, and a busy disk changes the index all the
    // time: never while scrolling, and no more often than 8x the cost of the last refresh (2 s at least).
    let y = state::list_untracked(id).y;
    let (scrolling, gap, due, typing, busy_in_flight) = live(id, |l| {
        let scrolling = y != l.poll_y;
        l.poll_y = y;
        let gap = if FAST.get().is_some() { l.cost } else { (l.cost * 8).max(Duration::from_secs(2)) };
        let busy_in_flight = l.in_flight.is_some_and(|(_, started)| started.elapsed() < Duration::from_secs(15));
        (scrolling, gap, l.at.elapsed() >= gap, l.typing, busy_in_flight)
    });
    let _ = gap;
    if (count != res.0 || changes != res.1 || meta) && !typing && !busy_in_flight && !super::pane::pressed(id) && !scrolling && due {
        live(id, |l| l.meta_gen = crate::metadata::generation());
        state::update_result(id, |r| (r.objects, r.changes) = (count, changes)); // `done` skips a result that's the same as before
        run(id, 0, true);
    }
}

// ---- each folder's own view (`FolderView`, `view_for`, `sort_for`, `own_view`, `reshape`, `remember`, ...) --

/// A folder's own view: Mosaic's or Explorer's, whichever was set last (`own_view`).
fn own_view(d: &str) -> Option<crate::support::FolderView> {
    use crate::support::{bag_view, folder_views, FolderView};
    let def = state::store().with_untracked(|s| s.prefs.def_view.1);
    let mine = folder_views(|m, _| m.get(&d.trim_end_matches('\\').to_lowercase()).cloned());
    let theirs = bag_view(d).map(|v| FolderView { size: if v.grid { v.size } else { mine.as_ref().map_or(def, |m| m.size) }, ..v });
    match (mine, theirs) {
        // the same view, as Mosaic wrote it there: Mosaic's exact tile size
        (Some(a), Some(b)) if a.grid == b.grid && a.sort == b.sort && a.desc == b.desc && (!a.grid || crate::shellbags::icon_of(a.size) == crate::shellbags::icon_of(b.size)) => Some(a),
        (a, b) => [a, b].into_iter().flatten().max_by_key(|v| v.n),
    }
}

fn under(dir: &str, p: &Option<String>) -> bool {
    let k = dir.trim_end_matches('\\').to_lowercase();
    p.as_ref().is_some_and(|p| {
        let p = p.trim_end_matches('\\').to_lowercase();
        k == p || k.starts_with(&format!("{p}\\"))
    })
}

/// The folder type Explorer files `d` under: of the kind folder it is in, else generic (`kind_of`).
fn kind_of_dir(d: &str) -> &'static str {
    let i = super::icons::kind_dirs().iter().position(|p| under(d, p));
    ["Generic", "Pictures", "Videos", "Music", "Documents"][i.unwrap_or(0)]
}

/// The view a listing opens in: its folder's own, else large icons in Pictures and Videos, else the default
/// (`view_for`).
pub(crate) fn view_for(q: &str) -> (bool, i32) {
    let def = state::store().with_untracked(|s| s.prefs.def_view);
    let Some(d) = listed_dir(q) else { return def };
    if let Some(v) = own_view(&d) {
        return (v.grid, v.size);
    }
    if super::icons::kind_dirs().iter().skip(1).take(2).any(|p| under(&d, p)) {
        return (true, 96); // Explorer's large icons, as it opens these
    }
    def
}

/// The sort a listing opens in: its folder's own, else by name as Explorer's. A search keeps the one it has
/// (`sort_for`).
pub(crate) fn sort_for(q: &str) -> Option<(String, bool)> {
    Some(own_view(&listed_dir(q)?).map(|v| (v.sort, v.desc)).unwrap_or_else(|| ("name".into(), false)))
}

thread_local!(static VIEWS_DUE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) });

/// `dir`'s view set to `v`; written a second later, Explorer's bags too (`set_folder_view`, `T_VIEWS`).
fn set_folder_view(dir: &str, kind: &'static str, v: crate::support::FolderView) {
    use crate::support::{folder_views, now_secs, FolderView, BAGS_DUE, MAX_VIEWS};
    folder_views(|m, dirty| {
        m.insert(dir.trim_end_matches('\\').to_lowercase(), FolderView { n: now_secs(), ..v.clone() });
        if m.len() > MAX_VIEWS {
            if let Some(old) = m.iter().min_by_key(|v| v.1.n).map(|v| v.0.clone()) {
                m.remove(&old);
            }
        }
        *dirty = true;
    });
    {
        let mut q = BAGS_DUE.lock().unwrap_or_else(|e| e.into_inner());
        q.retain(|b| !b.0.eq_ignore_ascii_case(dir));
        q.push((dir.to_string(), kind, v));
    }
    let seq = VIEWS_DUE.get() + 1;
    VIEWS_DUE.set(seq);
    spawn(async move {
        timer(Duration::from_millis(1000)).await;
        if VIEWS_DUE.get() == seq {
            let _ = blocking(|| {
                crate::support::write_views();
                crate::support::write_bags();
            })
            .await;
        }
    });
}

/// The folder pane `id` lists keeps its view and sort as they are now (`remember`).
fn remember(id: PaneId) {
    if !state::store().with_untracked(|s| s.prefs.windows) {
        return;
    }
    let Some(p) = state::pane_untracked(id) else { return };
    if let Some(d) = listed_dir(&p.args.q) {
        set_folder_view(&d, kind_of_dir(&d), crate::support::FolderView { grid: p.grid, size: p.size, sort: p.args.sort.clone(), desc: p.args.dir == "desc", n: 0 });
    }
}

/// Switch pane `id`'s view or tile size (the list keeps its first item in view) (`shape`).
pub(crate) fn shape(id: PaneId, grid: bool, size: i32) {
    let Some(p) = state::pane_untracked(id) else { return };
    if p.grid != grid || p.size != size {
        state::update_pane(id, |p| (p.grid, p.size) = (grid, size));
    }
    // tiles don't group: Group by's headings come or go
    if p.grid != grid && state::store().with_untracked(|s| s.prefs.grouped) {
        run(id, 0, false);
    }
}

/// The user's switch of view or tile size: kept as the folder's own (Windows), else as List or Grid's (`reshape`).
pub(crate) fn reshape(id: PaneId, grid: bool, size: i32) {
    let Some(p) = state::pane_untracked(id) else { return };
    if p.grid == grid && p.size == size {
        return;
    }
    shape(id, grid, size);
    let windows = state::store().with_untracked(|s| s.prefs.windows);
    if windows && listed_dir(&p.args.q).is_some() {
        remember(id);
    } else {
        state::update_prefs(|p| p.def_view = (grid, size));
        super::save();
    }
}

/// The user's sort: kept as the folder's own, and listed again (`resort`).
pub(crate) fn resort(id: PaneId) {
    remember(id);
    run(id, 0, false);
}

/// A column header clicked: by that column (the same one again: the other way; size and date start
/// descending) (`Hit::Col`).
pub(crate) fn set_sort(id: PaneId, key: &str) {
    state::update_pane(id, |p| {
        if p.args.sort == key {
            p.args.dir = if p.args.dir == "desc" { "asc" } else { "desc" }.into();
        } else {
            p.args.sort = key.into();
            p.args.dir = if matches!(key, "size" | "mtime" | "created" | "accessed") { "desc" } else { "asc" }.into();
        }
    });
    resort(id);
}

/// Ctrl+wheel / Ctrl +/−: bigger or smaller icons, a step. Like Explorer, zooming in from the list opens the
/// grid at its smallest tiles, and zooming out past those goes back to the list (`zoom`).
pub(crate) fn zoom(id: PaneId, bigger: bool) {
    let Some(p) = state::pane_untracked(id) else { return };
    let (grid, size) = crate::support::zoom_step(p.grid, p.size, bigger);
    reshape(id, grid, size);
}
