//! Grid thumbnails (`native.rs`: `want_thumbs`, `got_thumb`, `THUMB_BYTES`): asked of the shell helpers for the
//! tiles on screen and one screen below, newest request first (so queued bottom-up, the top-left tile comes
//! first), and kept by key up to `THUMB_BYTES` of pixels.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};

use nsh_core::element::ImageSrc;

use super::icons::{self, Msg, Rgba};
use super::search;
use super::state::{self, PaneId};

/// Decoded thumbnails kept.
const THUMB_BYTES: usize = 24 << 20;
/// Thumbnail size asked of the shell: always its 256 px image (its jumbo icon / cached thumbnail), box-filtered
/// down to the tile (`tsize`).
const TSIZE: i32 = 256;

#[derive(Default)]
struct Cache {
    /// key → (picture, the tile size it was made for, its bytes)
    map: HashMap<String, (Option<ImageSrc>, i32, usize)>,
    order: VecDeque<String>,
    bytes: usize,
    pending: HashSet<String>,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
    /// The panes showing tiles now, asked again when a folder's kind lands.
    static LIVE: RefCell<HashSet<PaneId>> = RefCell::new(HashSet::new());
}

/// The thumbnail kept for `key` (at whatever tile size it was made), if any; `Some(None)`: it has none.
pub(crate) fn get(key: &str) -> Option<Option<ImageSrc>> {
    CACHE.with(|c| c.borrow().map.get(key).map(|t| t.0.clone()))
}

pub(crate) fn got(key: String, px: Option<Rgba>, tile: i32, ratio: f32) {
    if tile < 0 {
        return dropped(&key);
    }
    let bytes = px.as_ref().map_or(0, |p| p.0.len());
    let pic = px.and_then(|p| icons::src(p, ratio));
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        c.pending.remove(&key);
        c.bytes += bytes;
        if let Some(old) = c.map.insert(key.clone(), (pic, tile, bytes)) {
            c.bytes -= old.2;
            c.order.retain(|k| *k != key);
        }
        c.order.push_back(key);
        while c.bytes > THUMB_BYTES || c.order.len() > 20000 {
            let Some(k) = c.order.pop_front() else { break };
            if let Some(t) = c.map.remove(&k) {
                c.bytes -= t.2;
            }
        }
    });
}

/// Every thumbnail made again (View > Icons… changed).
pub(crate) fn forget() {
    CACHE.with(|c| *c.borrow_mut() = Cache::default());
}

/// Pane `id` shows tiles (`on`) or not: asked again with the others when a folder's kind lands.
pub(crate) fn live(id: PaneId, on: bool) {
    LIVE.with(|l| {
        if on {
            l.borrow_mut().insert(id);
        } else {
            l.borrow_mut().remove(&id);
        }
    });
}

/// Thumbnails for every pane showing tiles.
pub(crate) fn want_all() {
    let ids: Vec<PaneId> = LIVE.with(|l| l.borrow().iter().copied().collect());
    for id in ids {
        want(id);
    }
}

/// Ask the shell helpers for thumbnails of pane `id`'s tiles on screen and one screen below.
pub(crate) fn want(id: PaneId) {
    let g = super::pane::geom_untracked(id);
    if !g.grid || g.matches == 0 {
        return;
    }
    let y = state::list_untracked(id).y;
    let q = state::pane_untracked(id).map(|p| p.args.q).unwrap_or_default();
    let in_list = crate::support::list_of(&q).is_some();
    let fi = state::store().with_untracked(|s| s.prefs.folder_icons);
    let (h, rh) = (g.h as f64, g.rh() as f64);
    let r0 = (y / rh).floor().max(0.0) as usize;
    let r1 = ((y + 2.0 * h) / rh).floor().max(0.0) as usize;
    let per = g.per();
    let ratio = icons::ratio();
    let tile = (g.tile() * ratio).round() as i32;
    let mut seen = HashSet::new();
    // (key, path, icon only, a shortcut shown as what it opens, Both's kind folder and kind)
    let want: Vec<(String, String, bool, bool, Option<(String, u8)>)> = (r0 * per..((r1 + 1) * per).min(g.matches))
        .filter_map(|i| search::row_shown(id, i).filter(|r| !r.head))
        .filter_map(|r| {
            let own = icons::is_own(&r.path, &r.name, r.is_dir, in_list);
            let tkey = icons::type_key(&r.name, r.is_dir);
            let key = icons::icon_key(&r.path, r.is_dir, true, in_list);
            // a plain folder: what's inside (View > Icons…), else the type's jumbo folder
            let shown = tkey != "svg" && (!r.is_dir || own || key != r.path || fi != 0);
            let icon_only = r.is_dir && (own || key != r.path);
            let follow = tkey == "lnk";
            let get = if key.starts_with(crate::support::BOTH) { r.path.clone() } else { key.clone() };
            let both = icons::both(&r.path, r.is_dir, true, in_list);
            shown.then_some((key, get, icon_only, follow, both))
        })
        .filter(|(key, ..)| CACHE.with(|c| {
            let c = c.borrow();
            !c.pending.contains(key) && c.map.get(key).is_none_or(|t| t.1 != tile)
        }) && seen.insert(key.clone()))
        .collect();
    let ts = TSIZE;
    for (key, p, icon_only, follow, both) in want.into_iter().rev() {
        CACHE.with(|c| c.borrow_mut().pending.insert(key.clone()));
        crate::shell::shell_spawn(Box::new(move |dropped| {
            use crate::support::{fold_in, newest_of_kind, png_pixels, shrink};
            use crate::shell::thumbnail;
            if dropped {
                // asked again at the next look
                icons::post(Msg::Thumb(key, None, -1));
                return;
            }
            let px = if let Some(b) = both.as_ref().and_then(|(dir, _)| crate::folders10::both(dir, &p, ts)) {
                png_pixels(&b, ts).map(|i| shrink(i, tile)) // Windows 10's folders: drawn whole there
            } else if let Some((dir, kind)) = both {
                // the kind's folder holding a preview of its newest such file (that folder alone when there's none)
                let icon = thumbnail(&dir, ts, true).and_then(|b| png_pixels(&b, ts));
                let inner = newest_of_kind(&p, kind).and_then(|f| {
                    let f = f.to_string_lossy();
                    let b = thumbnail(&f, ts, false)?;
                    let icon = thumbnail(&f, ts, true).is_some_and(|i| i == b);
                    Some((b, icon))
                });
                icon.map(|i| shrink(inner.and_then(|(b, ic)| fold_in(&i, &b, ic)).unwrap_or(i), tile))
            } else if follow {
                // what it opens when that has a picture of its own; else the shortcut's own icon
                let pic = crate::shell::link_target(&p).and_then(|t| {
                    let b = thumbnail(&t, ts, false)?;
                    (thumbnail(&t, ts, true).as_ref() != Some(&b)).then_some(b)
                });
                pic.or_else(|| thumbnail(&p, ts, true)).and_then(|b| png_pixels(&b, tile))
            } else {
                thumbnail(&p, ts, icon_only).and_then(|b| png_pixels(&b, tile))
            };
            icons::post(Msg::Thumb(key, px.map(icons::rgba), tile));
        }));
    }
}

/// A dropped request (tile −1): forgotten, so it's asked again.
fn dropped(key: &str) {
    CACHE.with(|c| c.borrow_mut().pending.remove(key));
}
