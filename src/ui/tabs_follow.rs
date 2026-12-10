//! Panes of a split tab that follow each other (`native_tabs.rs`: `sync_scroll`, `linked`, `navsync`, `compare`,
//! `cmp_mark`; the Layout menu's Synced scrolling, Synced browsing, Linked panes and Compare): hooks the panes call
//! (`pane::scrolled`, `pane::set_sel`, `search::run`) and the compare pass of the window's poll.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use nsh_core::prelude::*;

use super::state::{self, PaneId, TabOpts, WinId};
use super::theme::hex;

thread_local! {
    /// The folder each pane listed when its search last ran (`navsync`'s old folder).
    static DIRS: RefCell<HashMap<PaneId, Option<String>>> = RefCell::new(HashMap::new());
}

/// Compare mode's marks, per window: the two panes compared, and per path (lowercase) 1 (only this side has it)
/// or 2 (both, but they differ) (`cmp`).
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Cmp(HashMap<WinId, (Vec<PaneId>, Rc<HashMap<String, u8>>)>);

/// When `id` is the focused pane of its window's tab on screen: the window, that tab's options, its panes.
fn focused_tab(id: PaneId) -> Option<(WinId, TabOpts, Vec<PaneId>)> {
    state::store().with_untracked(|s| {
        let p = s.panes.get(&id)?;
        let w = s.wins.iter().find(|w| w.id == p.win)?;
        let t = w.tabs.get(w.cur).filter(|t| t.focus == id)?;
        Some((w.id, t.o.clone(), t.root.leaves()))
    })
}

/// Pane `p` taken to folder `d`, into its history (`take_to`).
fn take_to(p: PaneId, d: &str) {
    let q = super::search::browse_q(d);
    if state::pane_untracked(p).is_some_and(|x| x.args.q != q) {
        super::search::go(p, &q);
    }
}

/// Pane `id`'s list moved (`scrolled`): with synced scrolling, the other panes of its tab along with it
/// (`sync_scroll`).
pub(crate) fn scrolled(id: PaneId) {
    if super::save::active() {
        return;
    }
    let Some((_, o, panes)) = focused_tab(id) else { return };
    if !o.sync {
        return;
    }
    let l = state::list_untracked(id);
    for p in panes.into_iter().filter(|&p| p != id) {
        let o = state::list_untracked(p);
        if o.y == l.y && o.target == l.target && o.glide.is_none() {
            continue;
        }
        state::update_list(p, |x| {
            (x.y, x.target, x.glide) = (l.y, l.target, None);
        });
        super::pane::clamp(p);
        super::pane::want_soon(p);
    }
}

/// Pane `id`'s selection changed (`set_sel`): with linked panes, a single folder selected in the focused one is
/// listed in the next (`linked`).
pub(crate) fn selected(id: PaneId) {
    if super::save::active() {
        return;
    }
    let Some((_, o, panes)) = focused_tab(id) else { return };
    if !o.link || panes.len() < 2 {
        return;
    }
    let sel = state::list_untracked(id).sel;
    if super::pane::sel_count(&sel) != 1 {
        return;
    }
    let Some(r) = sel.first().and_then(|&(i, _)| super::search::row_at(id, i)).filter(|r| r.is_dir) else { return };
    let Some(me) = panes.iter().position(|&p| p == id) else { return };
    take_to(panes[(me + 1) % panes.len()], &r.path);
}

/// Pane `id`'s search starts (`typed`): a new search (not `keep`) going from one folder to another takes the other
/// panes of its tab the same way with synced browsing (`navsync`).
pub(crate) fn ran(id: PaneId, keep: bool) {
    let Some(q) = state::pane_untracked(id).map(|p| p.args.q) else { return };
    let new = super::search::listed_dir(&q);
    let old = DIRS.with(|m| m.borrow_mut().insert(id, new.clone()));
    if keep || super::save::active() {
        return;
    }
    let (Some(Some(old)), Some(new)) = (old, new) else { return };
    let Some((_, o, panes)) = focused_tab(id) else { return };
    if o.navsync {
        navsync(id, &panes, &old, &new);
    }
}

/// The focused pane went from folder `old` to `new`: the others go the same way (into the same subfolder, or up),
/// where they have it.
fn navsync(me: PaneId, panes: &[PaneId], old: &str, new: &str) {
    let (ol, nl) = (old.trim_end_matches('\\').to_lowercase(), new.trim_end_matches('\\').to_lowercase());
    for &p in panes.iter().filter(|&&p| p != me) {
        let Some(d) = state::pane_untracked(p).and_then(|x| super::search::listed_dir(&x.args.q)) else { continue };
        let d = d.trim_end_matches('\\').to_string();
        let to = if let Some(rest) = nl.strip_prefix(&format!("{ol}\\")) {
            // the new name's own letters, found by length: only when lowercasing didn't change that
            let nt = new.trim_end_matches('\\');
            nt.len().checked_sub(rest.len()).and_then(|i| nt.get(i..)).filter(|t| t.to_lowercase() == rest).map(|tail| format!("{d}\\{tail}"))
        } else if ol.starts_with(&format!("{nl}\\")) {
            let up = ol[nl.len() + 1..].split('\\').count();
            let mut x = std::path::PathBuf::from(&d);
            (0..up).all(|_| x.pop()).then(|| x.to_string_lossy().into_owned())
        } else {
            None
        };
        if let Some(to) = to.filter(|t| std::path::Path::new(t).is_dir()) {
            take_to(p, &to);
        }
    }
}

/// Pane `id` is gone: what was kept of it let go of.
pub(crate) fn forget(id: PaneId) {
    DIRS.with(|m| m.borrow_mut().remove(&id));
}

/// Compare mode (every 2 s, from the window's poll): what's only in each of the two panes' folders, and what
/// differs (size or time) (`compare`).
pub(crate) fn compare(win: WinId) {
    let dirs: Option<(Vec<PaneId>, Vec<String>)> = state::store().with_untracked(|s| {
        let w = s.wins.iter().find(|w| w.id == win)?;
        let t = w.tabs.get(w.cur)?;
        let v = t.root.leaves();
        if !t.o.compare || v.len() != 2 {
            return None;
        }
        let d: Option<Vec<String>> = v.iter().map(|p| s.panes.get(p).and_then(|x| super::search::listed_dir(&x.args.q))).collect();
        Some((v, d?))
    });
    let Some((panes, dirs)) = dirs else {
        if global::<Cmp>().with_untracked(|c| c.0.contains_key(&win)) {
            global::<Cmp>().update(|c| {
                c.0.remove(&win);
            });
        }
        return;
    };
    spawn(async move {
        // a folder's listing read every 2 s while comparing; a file changed in place shows once its size or time does
        let Ok(cmp) = blocking(move || {
            let list = |d: &str| -> HashMap<String, (bool, u64, u64)> {
                std::fs::read_dir(d)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter_map(|e| {
                        let m = e.metadata().ok()?;
                        let t = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
                        Some((e.file_name().to_string_lossy().to_lowercase(), (m.is_dir(), if m.is_dir() { 0 } else { m.len() }, if m.is_dir() { 0 } else { t })))
                    })
                    .collect()
            };
            let (a, b) = (list(&dirs[0]), list(&dirs[1]));
            let mut cmp = HashMap::new();
            for (mine, other, d) in [(&a, &b, &dirs[0]), (&b, &a, &dirs[1])] {
                for (name, info) in mine {
                    let path = format!("{}\\{name}", d.trim_end_matches('\\')).to_lowercase();
                    match other.get(name) {
                        None => {
                            cmp.insert(path, 1u8);
                        }
                        Some(o) if o != info => {
                            cmp.insert(path, 2u8);
                        }
                        _ => {}
                    }
                }
            }
            cmp
        })
        .await
        else {
            return;
        };
        let same = global::<Cmp>().with_untracked(|c| c.0.get(&win).is_some_and(|(p, m)| *p == panes && **m == cmp));
        if !same {
            global::<Cmp>().update(|c| {
                c.0.insert(win, (panes, Rc::new(cmp)));
            });
        }
    });
}

/// Compare mode's mark on an item of pane `id` (`cmp_mark`): a bar at the left of its box (`inset` in from the
/// slot: left, top, right, bottom), green when only this side has it, orange when the two differ.
pub(crate) fn cmp_view(id: PaneId, data: Memo<Option<super::search::Row>>, inset: (f32, f32, f32, f32)) -> impl IntoElement {
    let mark = computed(move || {
        let path = data.with(|r| r.as_ref().map(|r| r.path.to_lowercase()))?;
        global::<Cmp>().with(|c| c.0.values().find(|(p, _)| p.contains(&id)).and_then(|(_, m)| m.get(&path).copied()))
    });
    view()
        .absolute()
        .left(px(inset.0))
        .top(px(inset.1 + 3.0))
        .bottom(px(inset.3 + 3.0))
        .w(px(3.0))
        .rounded(px(1.5))
        .pointer_events(PointerEvents::None)
        .bg(move || hex(if mark.get() == Some(1) { 0x3CB371 } else { 0xF2994A }))
        .opacity(move || if mark.get().is_some() { 1.0_f32 } else { 0.0 })
}
