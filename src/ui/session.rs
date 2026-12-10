//! Sessions (`native_tabs.rs`: `restore`, `session_json`, `json_of`, `autosave`, the workspaces, `tab_poll`'s
//! dots and saving): `session.json` and `workspaces.json` next to the settings, in the old format, so either
//! frontend reads what the other wrote.

use std::cell::RefCell;
use std::collections::HashMap;

use nsh_core::prelude::*;

use super::state::{self, Node, NodeSpec, Pane, PaneId, PaneSpec, Session, TabSpec, Win, WinId};
use super::tabs;
use super::tabs_strip as strip;

fn app_dir() -> std::path::PathBuf {
    crate::support::settings_path().parent().map(|p| p.to_path_buf()).unwrap_or_default()
}
fn session_path() -> std::path::PathBuf {
    app_dir().join("session.json")
}
fn workspaces_path() -> std::path::PathBuf {
    app_dir().join("workspaces.json")
}
pub(crate) fn load_workspaces() -> Vec<(String, Session)> {
    std::fs::read_to_string(workspaces_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}
pub(crate) fn save_workspaces(v: &[(String, Session)]) {
    let _ = std::fs::create_dir_all(app_dir());
    let _ = crate::write_safe(workspaces_path(), serde_json::to_string(v).unwrap_or_default());
}

thread_local! {
    /// The session as last written, scroll positions and all: the same again isn't written.
    static WRITTEN: RefCell<String> = const { RefCell::new(String::new()) };
    /// Each window's session as last saved, without the scroll positions: scrolling alone writes nothing.
    static SAVED: RefCell<HashMap<WinId, String>> = RefCell::new(HashMap::new());
}

// ---- a window's tabs as saved -------------------------------------------------------------------------------

/// Pane `p` as saved: what it lists, its last 50 places (the one on screen among them), its view, its scroll.
pub(crate) fn pane_spec(panes: &HashMap<PaneId, Pane>, p: PaneId) -> PaneSpec {
    let Some(v) = panes.get(&p) else { return PaneSpec::default() };
    let (h, at) = &v.hist;
    let skip = h.len().saturating_sub(50).min(*at);
    let y = state::lists().with_untracked(|l| l.0.get(&p).map_or(0.0, |l| l.y));
    PaneSpec { q: v.args.q.clone(), hist: h[skip..].iter().take(50).cloned().collect(), at: at.saturating_sub(skip), grid: v.grid, size: v.size, sort: v.args.sort.clone(), dir: v.args.dir.clone(), cat: v.args.cat.clone(), y }
}
pub(crate) fn node_spec(panes: &HashMap<PaneId, Pane>, n: &Node) -> NodeSpec {
    match n {
        Node::Leaf(p) => NodeSpec::Leaf(pane_spec(panes, *p)),
        Node::Split { vert, ratio, a, b, .. } => NodeSpec::Split { vert: *vert, ratio: *ratio, a: Box::new(node_spec(panes, a)), b: Box::new(node_spec(panes, b)) },
    }
}
pub(crate) fn tab_spec(w: &Win, panes: &HashMap<PaneId, Pane>, k: usize) -> TabSpec {
    let t = &w.tabs[k];
    match &t.o.asleep {
        Some((root, focus)) => TabSpec { root: root.clone(), focus: *focus, o: t.o.clone() },
        None => TabSpec { root: node_spec(panes, &t.root), focus: t.root.leaves().iter().position(|&p| p == t.focus).unwrap_or(0), o: t.o.clone() },
    }
}
/// Tabs `ks` of window `w`, with their groups.
pub(crate) fn session_of(w: &Win, panes: &HashMap<PaneId, Pane>, ks: &[usize]) -> Session {
    let groups = w.groups.iter().filter(|g| ks.iter().any(|&k| w.tabs[k].o.group == Some(g.id))).cloned().collect();
    Session { tabs: ks.iter().map(|&k| tab_spec(w, panes, k)).collect(), cur: ks.iter().position(|&k| k == w.cur).unwrap_or(0), groups }
}
fn zero_y(n: &mut NodeSpec) {
    match n {
        NodeSpec::Leaf(p) => p.y = 0.0,
        NodeSpec::Split { a, b, .. } => {
            zero_y(a);
            zero_y(b);
        }
    }
}
/// Window `win`'s whole session as JSON (`scroll`: with where each pane was scrolled to).
fn session_json(win: WinId, scroll: bool) -> Option<String> {
    state::store().with_untracked(|s| {
        let w = s.wins.iter().find(|w| w.id == win)?;
        let mut ses = session_of(w, &s.panes, &(0..w.tabs.len()).collect::<Vec<_>>());
        if !scroll {
            ses.tabs.iter_mut().for_each(|t| zero_y(&mut t.root));
        }
        Some(serde_json::to_string(&ses).unwrap_or_default())
    })
}
/// Tabs `ks` of window `win` as JSON (to another window).
pub(crate) fn json_of(win: WinId, ks: &[usize]) -> Option<String> {
    state::store().with_untracked(|s| {
        let w = s.wins.iter().find(|w| w.id == win)?;
        let ks: Vec<usize> = ks.iter().copied().filter(|&k| k < w.tabs.len()).collect();
        Some(serde_json::to_string(&session_of(w, &s.panes, &ks)).unwrap_or_default())
    })
}

// ---- opening a window, and keeping its session ------------------------------------------------------------

/// The Desktop folder (`side::desktop`).
fn desktop() -> Option<String> {
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    // SAFETY: the returned string is read, then freed with CoTaskMemFree as the API asks.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, windows::Win32::Foundation::HANDLE::default()).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
        s
    }
}

/// A new Mosaic window's tabs (`restore`): the tabs sent from another window (`--tabs-json`, `--tabs`), a folder
/// (`--open`), else the last session's, else the startup folders. Returns the window.
pub(crate) fn open_win(args: Vec<String>) -> WinId {
    let arg = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let tp = state::store().with_untracked(|s| s.prefs.tp.clone());
    let one = |q: String| Some(Session { tabs: vec![TabSpec::folder(&q)], ..Default::default() });
    // `--file-windows` / `--icons`: a dialog on its own, the session left alone
    let mut secondary = std::env::args().any(|a| a == "--file-windows" || a == "--icons");
    let tabs_in = arg("--tabs-json").is_some() || arg("--tabs").is_some();
    let s: Option<Session> = if let Some(d) = super::save::start_dir().filter(|_| !tabs_in) {
        secondary = true; // a Save window: its own folder, not the session's (tabs torn off it keep theirs)
        one(super::search::browse_q(&d))
    } else if let Some(d) = super::save::open_arg(&args) {
        secondary = true; // a folder opened from the desktop or elsewhere, in place of Explorer
        one(super::search::browse_q(&d))
    } else if let Some(j) = arg("--tabs-json") {
        secondary = true;
        serde_json::from_str(&j).ok()
    } else if let Some(f) = arg("--tabs") {
        secondary = true;
        let s = std::fs::read_to_string(&f).ok().and_then(|s| serde_json::from_str(&s).ok());
        let _ = std::fs::remove_file(&f);
        s
    } else {
        match tp.start {
            0 => std::fs::read_to_string(session_path()).ok().and_then(|s| serde_json::from_str(&s).ok()),
            1 => desktop().and_then(|d| one(super::search::browse_q(&d))),
            2 => one("home:".into()),
            4 if !tp.startup.is_empty() => Some(Session { tabs: tp.startup.iter().map(|d| TabSpec::folder(&super::search::browse_q(d))).collect(), ..Default::default() }),
            _ => one(String::new()),
        }
    };
    let s = s.filter(|s| !s.tabs.is_empty()).or_else(|| one(String::new())).unwrap_or_default();
    let mut wid = 0;
    state::store().update(|st| {
        wid = st.next_win;
        st.next_win += 1;
        st.wins.push(Win { id: wid, args: args.clone(), tabs: Vec::new(), cur: 0, groups: Vec::new(), closed: Vec::new(), tick: 0, size: (0.0, 0.0), secondary });
    });
    tabs::edit(wid, |cx| cx.load_session(s, true));
    if let Some(j) = session_json(wid, false) {
        SAVED.with(|m| m.borrow_mut().insert(wid, j));
    }
    if !secondary {
        if let Some(j) = session_json(wid, true) {
            WRITTEN.with(|w| *w.borrow_mut() = j);
        }
    }
    poll(wid);
    wid
}

/// Window `win`'s session to disk when its tabs changed (not for scrolling alone), or `force` (closing: with where
/// each pane was scrolled to). The same text twice is never written. Only the window that keeps the session does.
pub(crate) fn autosave(win: WinId, force: bool) {
    let keeps = state::store().with_untracked(|s| s.prefs.tp.start == 0 && s.wins.iter().find(|w| w.id == win).is_some_and(|w| !w.secondary));
    if !keeps || tabs::fx_untracked(win, |f| f.merged) {
        return;
    }
    let Some(now) = session_json(win, false) else { return };
    if SAVED.with(|m| m.borrow().get(&win) == Some(&now)) && !force {
        return;
    }
    let Some(full) = session_json(win, true) else { return };
    if WRITTEN.with(|w| *w.borrow() == full) {
        SAVED.with(|m| m.borrow_mut().insert(win, now));
        return;
    }
    let _ = std::fs::create_dir_all(app_dir());
    if crate::write_safe(session_path(), &full).is_ok() {
        // a failed write is tried again on the next change check
        SAVED.with(|m| m.borrow_mut().insert(win, now));
        WRITTEN.with(|w| *w.borrow_mut() = full);
    }
}

/// Window `win` closed: its caches let go of.
pub(crate) fn forget(win: WinId) {
    SAVED.with(|m| m.borrow_mut().remove(&win));
}

/// The window took over keeping the session (another that kept it merged into it).
pub(crate) fn keep_session(win: WinId) {
    state::update_win(win, |w| w.secondary = false);
    autosave(win, true);
}

/// Twice a second while window `win` is open (`tab_poll`): dots on tabs whose folder changed, the session kept.
fn poll(win: WinId) {
    spawn(async move {
        let mut n: u64 = 0;
        loop {
            timer(std::time::Duration::from_millis(500)).await;
            if state::store().with_untracked(|s| !s.wins.iter().any(|w| w.id == win)) {
                break;
            }
            n = n.wrapping_add(1);
            if n % 4 == 0 && state::store().with_untracked(|s| s.prefs.tp.dots) {
                dots(win);
            }
            if n % 4 == 1 {
                super::tabs_follow::compare(win);
            }
            if n % 10 == 0 {
                autosave(win, false);
            }
        }
    });
}

/// When `d` last changed (seconds since 1970).
fn mtime_secs(d: &str) -> u64 {
    std::fs::metadata(d).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

/// A dot on each tab not shown whose folder changed since it was last shown.
fn dots(win: WinId) {
    let todo: Vec<(u64, Option<String>, u64)> = state::store().with_untracked(|s| {
        let Some(w) = s.wins.iter().find(|w| w.id == win) else { return Vec::new() };
        (0..w.tabs.len()).filter(|&k| k != w.cur && !w.tabs[k].o.dot).map(|k| (w.tabs[k].uid, super::search::listed_dir(&strip::focus_q(w, &s.panes, k)), w.tabs[k].o.seen)).collect()
    });
    let mut seen_now = Vec::new();
    let mut dot = Vec::new();
    for (uid, d, seen) in todo {
        let Some(d) = d else { continue };
        if seen == 0 {
            seen_now.push(uid);
        } else if mtime_secs(&d) > seen {
            dot.push(uid);
        }
    }
    if seen_now.is_empty() && dot.is_empty() {
        return;
    }
    let now = tabs::now_secs();
    state::update_win(win, |w| {
        for t in &mut w.tabs {
            if seen_now.contains(&t.uid) {
                t.o.seen = now;
            }
            if dot.contains(&t.uid) {
                t.o.dot = true;
            }
        }
    });
}
