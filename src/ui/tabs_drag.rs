//! Pressing, dragging and dropping tabs, groups, panes and the gaps between panes (`native.rs`: `press_main`,
//! `click_main`'s tab parts, `dock_at`, `dock_rect`, `aim`, `drag_move`, `drag_end`, `landing`, the chip and the
//! landing zone; `paint_band`'s captions, gaps and grips; `WM_LBUTTONDBLCLK`, `WM_MBUTTONUP`, `WM_MOUSEWHEEL` on the
//! strip). Everything here is in window points.

use std::time::Instant;

use nsh_core::prelude::*;

use super::metrics::LH;
use super::state::{self, Dock, Node, PaneId, Rect, Tab, WinId};
use super::tabs::{self, edit, fx, fx_untracked, lay_memo, update_fx, Ask, AskFor, Drag, Grab, Hit, Ov, GAP};
use super::tabs_menu::{self, TA};
use super::tabs_strip::{self as strip, Pen};
use super::theme::{c, hex, now};

// ---- the pointer over the strip and the panes' band ---------------------------------------------------------------

/// The cursor over the strip and the band: a gap's way, a hand over the buttons.
fn cursor_of(win: WinId) -> Cursor {
    let (gut, hot) = fx(win, |f| (f.gut, f.hot));
    let sid = gut.or(match hot {
        Some(Hit::Gutter(s)) => Some(s),
        _ => None,
    });
    if let Some(s) = sid {
        let vert = lay_memo(win).with(|l| l.gutters.iter().find(|g| g.0 == s).map(|g| g.3));
        if let Some(v) = vert {
            return if v { Cursor::EwResize } else { Cursor::NsResize };
        }
    }
    match hot {
        Some(Hit::Tab(_) | Hit::Pane(_) | Hit::Gutter(_)) | None => Cursor::Default,
        Some(_) => Cursor::Pointer,
    }
}

/// `v` hearing the pointer for window `win`'s strip and band: what's pointed at, presses (on the button down, as
/// the old window did), drags, the middle button, the right one, the wheel.
pub(crate) fn pointer(v: View, win: WinId) -> View {
    v.cursor(move || cursor_of(win))
        .on_mouse_move(move |e: &MouseEvent| {
            if fx_untracked(win, |f| f.drag.is_none() && f.gut.is_none()) {
                strip::hover(win, e.page_position.x.0, e.page_position.y.0);
            }
        })
        .on_mouse_leave(move |_: &MouseEvent| {
            if fx_untracked(win, |f| f.drag.is_none() && f.gut.is_none() && (f.hot.is_some() || f.seg_hot.is_some())) {
                update_fx(win, |f| {
                    f.hot = None;
                    f.seg_hot = None;
                });
                strip::card_close(win);
            }
        })
        .claim_touches(TouchClaim::on_start().ask(move |r: &ClaimRequest| {
            let (x, y) = (r.event.page.x.0, r.event.page.y.0);
            if tabs::hit_at(win, x, y).is_some() || lay_memo(win).with_untracked(|l| strip::on_strip(l, x, y)) {
                r.claim();
            }
        }))
        .keep_touches(true)
        .on_responder_grant(move |e: &ResponderEvent| down(win, e.page.x.0, e.page.y.0))
        .on_responder_move(move |e: &ResponderEvent| moved(win, e.page.x.0, e.page.y.0))
        .on_responder_release(move |_: &ResponderEvent| up(win, true))
        .on_responder_terminate(move |_: &ResponderEvent| up(win, false))
        .on_mouse_up(move |e: &MouseEvent| {
            if e.button == Some(MouseButton::Middle) {
                middle(win, e.page_position.x.0, e.page_position.y.0);
            }
        })
        .on_context_menu(move |e: &ContextMenuEvent| tabs_menu::main_menu(win, e.page_position.x.0, e.page_position.y.0))
        .on_wheel(move |e: &WheelEvent| {
            // notches of the wheel (Windows' delta / 120), down (toward the user) positive
            let lines = wheel_lines();
            let notches = match e.delta {
                WheelDelta::Lines(p) => p.y / lines,
                WheelDelta::Points(p) => p.y.0 / (16.0 * lines),
            };
            wheel(win, e.page_position.x.0, e.page_position.y.0, notches);
        })
}

/// The lines a wheel notch scrolls (Windows' setting): NSH reports the wheel in lines.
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

/// Esc while dragging: the tab or pane goes back where it was (`drag_end(false)`).
pub(crate) fn cancel(win: WinId) {
    drag_end(win, false);
}

/// A second press here soon after the first: a double click (Windows' time and distance).
fn double(win: WinId, x: f32, y: f32) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXDOUBLECLK, SM_CYDOUBLECLK};
    // SAFETY: plain queries.
    let (ms, dx, dy) = unsafe { (GetDoubleClickTime(), GetSystemMetrics(SM_CXDOUBLECLK), GetSystemMetrics(SM_CYDOUBLECLK)) };
    let now = Instant::now();
    update_fx(win, |f| {
        let dbl = f.click.is_some_and(|(x0, y0, t)| now.duration_since(t).as_millis() <= ms as u128 && (x - x0).abs() * 2.0 <= dx as f32 && (y - y0).abs() * 2.0 <= dy as f32);
        f.click = if dbl { None } else { Some((x, y, now)) };
        dbl
    })
}

/// The left button went down at (x, y).
fn down(win: WinId, x: f32, y: f32) {
    let hit = tabs::hit_at(win, x, y);
    if double(win, x, y) {
        // a tab: renamed; a pane's caption: zoomed; a gap: halved; the strip's empty space: a new tab
        let ta = match hit {
            Some(Hit::Tab(k)) => Some(TA::Rename(k)),
            Some(Hit::Pane(p)) => Some(TA::Zoom(p)),
            Some(Hit::Gutter(sid)) => Some(TA::Half(sid)),
            _ => None,
        };
        if let Some(a) = ta {
            drag_end(win, false);
            tabs_menu::tab_act(win, a);
            return;
        }
        if hit.is_none() && lay_memo(win).with_untracked(|l| strip::on_strip(l, x, y)) {
            edit(win, |cx| {
                let n = cx.w.tabs.len();
                cx.new_tab("home:", n);
            });
            tabs::changed(win);
            return;
        }
        // anywhere else it is a second click
    }
    let Some(hit) = hit else { return };
    strip::card_close(win);
    let grab = match hit {
        Hit::Tab(k) => Grab::Tab(k),
        Hit::Group(g) => Grab::Group(g),
        Hit::Pane(id) => {
            let (dying, folded) = state::store().with_untracked(|s| {
                let t = s.wins.iter().find(|w| w.id == win).and_then(|w| w.tabs.get(w.cur));
                (fx_untracked(win, |f| f.dying.contains(&id)), t.is_some_and(|t| t.o.folded.contains(&id)))
            });
            if dying {
                return;
            }
            if folded {
                // a folded pane's caption: unfolds it
                edit(win, |cx| {
                    let c = cx.w.cur;
                    cx.w.tabs[c].o.folded.retain(|&p| p != id);
                });
                return;
            }
            tabs::activate(win, id);
            super::pane::focus_list(id); // the keyboard to its list, as a click in it
            Grab::Pane(id)
        }
        Hit::Gutter(sid) => {
            update_fx(win, |f| {
                f.gut = Some(sid);
                f.gut_to = Some((x, y));
            });
            tabs::kick(win);
            return;
        }
        Hit::TabClose(k) => return tabs::close_tab(win, k),
        Hit::NewTab => {
            edit(win, |cx| {
                let at = cx.w.cur + 1;
                cx.new_tab("home:", at);
            });
            strip::reveal_cur(win);
            return tabs::changed(win);
        }
        Hit::TabList => return tabs_menu::tab_list_menu(win),
        Hit::Scroll(right) => return strip::scroll_strip(win, if right { 200.0 } else { -200.0 }),
        Hit::TreePane(k, p) => {
            edit(win, |cx| {
                if k != cx.w.cur {
                    cx.switch_tab(k);
                }
                cx.activate(p);
            });
            return tabs::changed(win);
        }
        Hit::PaneClose(id) => return tabs::close_pane(win, id),
    };
    update_fx(win, |f| f.drag = Some(Drag { grab, x0: x, y0: y, on: false, lifted: false, to: None, at: (x, y) }));
}

/// The pointer moved with the button down.
fn moved(win: WinId, x: f32, y: f32) {
    let (gut, drag) = fx_untracked(win, |f| (f.gut.is_some(), f.drag.is_some()));
    if gut {
        update_fx(win, |f| f.gut_to = Some((x, y))); // resized on the next frame (`step`)
        tabs::kick(win);
    } else if drag {
        drag_move(win, x, y);
    }
}

/// The button came up (`commit`), or the drag was taken away.
fn up(win: WinId, commit: bool) {
    let (gut, drag) = fx_untracked(win, |f| (f.gut.is_some(), f.drag.is_some()));
    if drag {
        drag_end(win, commit);
    } else if gut {
        update_fx(win, |f| {
            f.gut = None;
            f.gut_to = None;
        });
        tabs::kick(win);
        tabs::changed(win);
    }
}

/// Middle-click on a tab (or a pane's caption) closes it, as in a browser; on a split tab's name, that pane.
fn middle(win: WinId, x: f32, y: f32) {
    let pinned = |k: usize| state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).and_then(|w| w.tabs.get(k)).is_some_and(|t| t.o.pinned));
    match tabs::hit_at(win, x, y) {
        Some(Hit::Tab(k)) if !pinned(k) => {
            let seg = strip::seg_at(win, k, x, y).map(|s| s.1);
            edit(win, |cx| cx.close_tab_at(k, seg));
            tabs::changed(win);
        }
        Some(Hit::TabClose(k)) if !pinned(k) => tabs::close_tab(win, k),
        Some(Hit::Pane(id) | Hit::PaneClose(id)) => tabs::close_pane(win, id),
        _ => {}
    }
}

/// The wheel over the strip (`notches`, down positive): scrolled 60 a notch, when its tabs scroll; else the next
/// (down) or previous tab, one a turn.
fn wheel(win: WinId, x: f32, y: f32, notches: f32) {
    let (on, scrolls) = lay_memo(win).with_untracked(|l| (strip::on_strip(l, x, y), l.flow.max_scroll > 0.0));
    if !on || notches == 0.0 {
        return;
    }
    if scrolls {
        strip::scroll_strip(win, notches * 60.0);
    } else {
        edit(win, |cx| {
            let n = cx.w.tabs.len();
            let k = (cx.w.cur + if notches > 0.0 { 1 } else { n - 1 }) % n;
            cx.switch_tab(k);
        });
        strip::reveal_cur(win);
        tabs::changed(win);
    }
}

// ---- dragging (`drag_move`, `drag_end`) ---------------------------------------------------------------------

/// What's dragged, by name: the chip and the landing zone show it.
fn grab_name(win: WinId, g: Grab) -> String {
    state::store().with_untracked(|s| {
        let Some(w) = s.wins.iter().find(|w| w.id == win) else { return String::new() };
        match g {
            Grab::Tab(k) if k < w.tabs.len() => strip::tab_name(w, &s.panes, &s.prefs.tp, k),
            Grab::Tab(_) => String::new(),
            Grab::Pane(id) => tabs::place_name(&s.panes.get(&id).map_or(String::new(), |p| p.args.q.clone())),
            Grab::Group(g) => w.groups.iter().find(|x| x.id == g).map_or(String::new(), |x| x.name.clone()),
        }
    })
}

/// Where a drop at (x, y) would land: the tab strip, an edge of the whole tab's room, or a side of a pane. Near
/// where two sides of a pane meet, the one it pointed at before (`was`) holds until the other is clearly nearer.
fn dock_at(win: WinId, x: f32, y: f32, g: Grab, was: Option<Dock>) -> Option<Dock> {
    let lay = lay_memo(win);
    if lay.with_untracked(|l| strip::on_strip(l, x, y)) {
        let tabs_of = state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).map_or(Vec::new(), |w| w.tabs.iter().map(|t| t.o.group).collect::<Vec<_>>()));
        return Some(Dock::Strip(match g {
            Grab::Tab(k) => strip::strip_index(win, x, y, |j| j != k),
            Grab::Pane(_) => strip::strip_index(win, x, y, |_| true),
            Grab::Group(gid) => strip::strip_index(win, x, y, |j| tabs_of.get(j).copied().flatten() != Some(gid)),
        }));
    }
    let (cur, root) = state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).map_or((0, None), |w| (w.cur, w.tabs.get(w.cur).map(|t| t.root.clone()))));
    if matches!(g, Grab::Tab(k) if k == cur) || matches!(g, Grab::Group(_)) {
        return None; // the tab on screen into itself, a group anywhere but the strip: nowhere
    }
    let (c, leaves) = lay.with_untracked(|l| (l.content, l.leaves.clone()));
    if !c.contains(x, y) {
        return None;
    }
    // a pane in hand has already left: aim at the room as it'd be without it, so its own spot is a target too
    let areas = match g {
        Grab::Pane(p) => {
            let mut root = root?;
            if !root.detach(p) {
                return None;
            }
            root.settle();
            let (mut leaves, mut gutters) = (Vec::new(), Vec::new());
            root.place(c, GAP, (&[], 0.0), &mut leaves, &mut gutters);
            leaves
        }
        Grab::Tab(_) | Grab::Group(_) => leaves,
    };
    // the room's own edges, once it's split: a part across the whole tab
    let band = 22.0;
    if areas.len() > 1 {
        let edges = [x - c.x, c.right() - x, y - c.y, c.bottom() - y];
        if let Some(side) = (0..4).filter(|&s| edges[s] < band).min_by(|&a, &b| edges[a].total_cmp(&edges[b])) {
            return Some(Dock::Root(side as u8));
        }
    }
    let &(id, r) = areas.iter().find(|(_, r)| r.contains(x, y))?;
    if fx_untracked(win, |f| f.dying.contains(&id)) {
        return None;
    }
    let (fx_, fy) = (((x - r.x) / r.w.max(1.0)) as f64, ((y - r.y) / r.h.max(1.0)) as f64);
    let d = [fx_, 1.0 - fx_, fy, 1.0 - fy];
    let side = (0..4).min_by(|&a, &b| d[a].total_cmp(&d[b])).unwrap_or(1);
    let side = match was {
        Some(Dock::Pane(w, s)) if w == id && d[s as usize] < d[side] + 0.06 => s as usize,
        _ => side,
    };
    Some(Dock::Pane(id, side as u8))
}

/// The box a landing shows in: the half of a pane or of the whole room it would take, or a tab slot.
fn dock_rect(win: WinId, d: Dock) -> Rect {
    let half = |r: Rect, side: u8| {
        let g = 4.0;
        let (mx, my) = ((r.x + r.right()) / 2.0, (r.y + r.bottom()) / 2.0);
        match side {
            0 => Rect::ltrb(r.x, r.y, mx - g, r.bottom()),
            1 => Rect::ltrb(mx + g, r.y, r.right(), r.bottom()),
            2 => Rect::ltrb(r.x, r.y, r.right(), my - g),
            _ => Rect::ltrb(r.x, my + g, r.right(), r.bottom()),
        }
    };
    let (c, leaves) = lay_memo(win).with_untracked(|l| (l.content, l.leaves.clone()));
    match d {
        Dock::Strip(i) => strip::slot(win, i),
        Dock::Root(side) => half(c, side),
        Dock::Pane(id, side) => half(leaves.iter().find(|a| a.0 == id).map_or(c, |a| a.1), side),
    }
}

/// Where `g` would end up dropped at `to` in the tab shown, exactly as the drop will lay it out.
fn landing(win: WinId, g: Grab, to: Dock) -> Option<Rect> {
    let c = lay_memo(win).with_untracked(|l| l.content);
    let (mut root, sub) = state::store().with_untracked(|s| {
        let w = s.wins.iter().find(|w| w.id == win)?;
        let mut root = w.tabs.get(w.cur)?.root.clone();
        let sub = match g {
            Grab::Pane(p) => {
                if !root.detach(p) {
                    return None;
                }
                Node::Leaf(p)
            }
            Grab::Tab(k) => w.tabs.get(k)?.root.clone(),
            Grab::Group(_) => return None,
        };
        Some((root, sub))
    })?;
    let ids = sub.leaves();
    root.dock(sub, to, usize::MAX);
    root.settle();
    let (mut leaves, mut gutters) = (Vec::new(), Vec::new());
    root.place(c, GAP, (&[], 0.0), &mut leaves, &mut gutters);
    leaves.into_iter().filter(|l| ids.contains(&l.0)).map(|l| l.1).reduce(|a, b| Rect::ltrb(a.x.min(b.x), a.y.min(b.y), a.right().max(b.right()), a.bottom().max(b.bottom())))
}

/// Point the landing zone at `r` (springing there, or growing in where there was none), or fade it out.
fn aim(win: WinId, r: Option<Rect>, label: String) {
    update_fx(win, |f| {
        let Some(r) = r else {
            if let Some(o) = &mut f.ov {
                o.on = false;
            }
            return;
        };
        let to = [r.x as f64, r.y as f64, r.right() as f64, r.bottom() as f64];
        match &mut f.ov {
            Some(o) if o.a > 0.0 => (o.to, o.on, o.label) = (to, true, label),
            _ => {
                // grows in from a little inside where it lands
                let (cx, cy, k) = ((to[0] + to[2]) / 2.0, (to[1] + to[3]) / 2.0, 0.94);
                let r0 = [cx + (to[0] - cx) * k, cy + (to[1] - cy) * k, cx + (to[2] - cx) * k, cy + (to[3] - cy) * k];
                f.ov = Some(Ov { r: r0, v: [0.0; 4], to, a: 0.0, on: true, label });
            }
        }
    });
    tabs::kick(win);
}

/// The tab holding pane `p` in window `win`.
fn tab_of(win: WinId, p: Option<PaneId>) -> Option<usize> {
    let p = p?;
    state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win)?.tabs.iter().position(|t| t.root.leaves().contains(&p)))
}

fn drag_move(win: WinId, x: f32, y: f32) {
    let Some(mut d) = fx_untracked(win, |f| f.drag.clone()) else { return };
    d.at = (x, y);
    if !d.on {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXDRAG, SM_CYDRAG};
        // SAFETY: plain queries.
        let (dx, dy) = unsafe { (GetSystemMetrics(SM_CXDRAG) as f32, GetSystemMetrics(SM_CYDRAG) as f32) };
        if (x - d.x0).abs() <= dx && (y - d.y0).abs() <= dy {
            update_fx(win, |f| f.drag = Some(d));
            return;
        }
        d.on = true;
        if let Grab::Tab(k) = d.grab {
            let last = fx_untracked(win, |f| f.last);
            let to = tab_of(win, last).filter(|&j| j != k).unwrap_or(if k > 0 { k - 1 } else { 1 });
            d.lifted = edit(win, |cx| {
                cx.wake(k); // asleep: its panes back, to dock them
                if k == cx.w.cur && cx.w.tabs.len() > 1 {
                    // the tab on screen lifted out: the window shows the one before it meanwhile
                    cx.switch_tab(to);
                    return true;
                }
                false
            })
            .unwrap_or(false);
        }
        strip::card_close(win);
    }
    // a pane goes nowhere till it's clearly been pulled away: a slip on its caption leaves it put
    let near = matches!(d.grab, Grab::Pane(_)) && (x - d.x0).powi(2) + (y - d.y0).powi(2) < 40.0_f32.powi(2);
    d.to = if near { None } else { dock_at(win, x, y, d.grab, d.to) };
    let mut hole = None;
    let zone = match (d.grab, d.to) {
        (Grab::Tab(k), Some(Dock::Strip(j))) => {
            // reordered as it goes: the others slide aside
            if j != k {
                edit(win, |cx| {
                    let t = cx.w.tabs.remove(k);
                    cx.w.tabs.insert(j, t);
                    cx.w.cur = match cx.w.cur {
                        c if c == k => j,
                        c if k < c && j >= c => c - 1,
                        c if k > c && j <= c => c + 1,
                        c => c,
                    };
                });
                d.grab = Grab::Tab(j);
            }
            Some(Dock::Strip(j))
        }
        (Grab::Tab(k), None) => Some(Dock::Strip(k)), // back home
        (Grab::Group(gid), Some(Dock::Strip(j))) => {
            // the group moves along as it goes
            edit(win, |cx| cx.move_group(gid, j));
            None
        }
        (Grab::Group(_), _) => None,
        (Grab::Pane(_), Some(Dock::Strip(i))) => {
            hole = Some(i);
            Some(Dock::Strip(i))
        }
        (_, Some(to)) => Some(to),
        (_, None) => None,
    };
    let label = grab_name(win, d.grab);
    let grab = d.grab;
    update_fx(win, |f| {
        f.drag = Some(d);
        if f.hole != hole {
            f.hole = hole;
        }
    });
    // the slot as laid out now (with the hole, the tabs moved)
    let r = zone.map(|z| match (grab, z) {
        (Grab::Pane(_) | Grab::Tab(_), Dock::Strip(i)) => strip::slot(win, i),
        (g, to) => landing(win, g, to).unwrap_or_else(|| dock_rect(win, to)),
    });
    aim(win, r, label);
}

/// The drag ends: dropped (`commit`) or let go of (Esc, the pointer taken away).
fn drag_end(win: WinId, commit: bool) {
    let Some(d) = fx_untracked(win, |f| f.drag.clone()) else { return };
    update_fx(win, |f| {
        f.drag = None;
        f.hole = None;
    });
    aim(win, None, String::new());
    let to = if commit { d.to } else { None };
    // a tab dropped outside the window: into the Mosaic window there, else a window of its own
    if let (true, true, None, Grab::Tab(k)) = (commit, d.on, to, d.grab) {
        if let Some(pt) = super::windows::cursor_outside(win) {
            if super::windows::tab_out(win, &[k], pt) {
                return;
            }
        }
    }
    edit(win, |cx| match (d.grab, d.on, to) {
        (Grab::Group(g), false, _) if commit => {
            if let Some(x) = cx.w.groups.iter_mut().find(|x| x.id == g) {
                x.folded = !x.folded;
            }
        }
        (Grab::Group(_), ..) => cx.order_tabs(),
        (Grab::Tab(k), false, _) if commit => cx.switch_tab(k),
        (Grab::Tab(k), true, Some(to @ (Dock::Pane(..) | Dock::Root(_)))) if k != cx.w.cur => {
            cx.wake(k);
            let t = cx.w.tabs.remove(k);
            if k < cx.w.cur {
                cx.w.cur -= 1;
            }
            let focus = t.focus;
            cx.dock(t.root, to);
            cx.activate(focus);
        }
        (Grab::Tab(k), true, _) => {
            if d.lifted {
                cx.switch_tab(k);
            }
            cx.regroup(k);
            cx.order_tabs();
        }
        (Grab::Pane(p), true, Some(Dock::Strip(i))) => {
            // out to a tab of its own, where the strip opened for it
            let c = cx.w.cur;
            if cx.w.tabs[c].root.detach(p) {
                if cx.focus() == p {
                    let next = cx.visible()[0];
                    cx.w.tabs[c].focus = next;
                }
                let o = &mut cx.w.tabs[c].o;
                o.folded.retain(|&x| x != p);
                if o.zoom == Some(p) {
                    o.zoom = None;
                }
                let mut t = Tab::new(p);
                // dropped between two tabs of a group: one of it
                t.o.group = cx.w.tabs.get(i).and_then(|x| x.o.group).filter(|&g| i > 0 && cx.w.tabs[i - 1].o.group == Some(g));
                let i = i.min(cx.w.tabs.len());
                cx.w.tabs.insert(i, t);
                if i <= cx.w.cur {
                    cx.w.cur += 1;
                }
            }
        }
        (Grab::Pane(p), true, Some(to)) => {
            let c = cx.w.cur;
            if cx.w.tabs[c].root.detach(p) {
                cx.dock(Node::Leaf(p), to);
                cx.activate(p);
            }
        }
        _ => {}
    });
    tabs::kick(win);
    tabs::changed(win);
}

// ---- the band under the panes: captions, gaps, grips -------------------------------------------------------------

/// The panes' band of window `win`: under the panes, the left strip's panel, each pane's caption (once its tab is
/// split), a hairline down the middle of each gap and the grip of the one pointed at; it hears the pointer there.
pub(crate) fn band(win: WinId) -> impl IntoElement {
    let lay = lay_memo(win);
    let oy = move || lay.with(|l| l.body_y);
    view()
        .absolute()
        .inset(px(0.0))
        .child(canvas(move || paint_band(win, oy())).absolute().inset(px(0.0)).pointer_events(PointerEvents::None))
        .child(pointer(view().absolute().inset(px(0.0)), win).child(tips(win, true, move || (0.0, oy()))))
}

// ---- tooltips (`tip_text`, `set_toolbar_tip`'s tab parts) ---------------------------------------------------------

/// A tooltip's look: the card, its line, the 12 px text.
fn tip(s: String) -> AnyElement {
    view()
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(4.0))
        .border(px(1.0))
        .bg(c(|t| t.card))
        .border_color(c(|t| t.line))
        .child(text(s).font_family(super::metrics::FONT).text_size(px(12.0)).line_height(nsh_core::LineHeight::Points(Points(LH))).text_color(c(|t| t.text)))
        .into_element()
}

/// What the tooltip over `h` says (`tip_text`): a tab's name in full when it has no card, Close / New tab with
/// their keys, the tab list, a pane's place.
fn tip_text(win: WinId, h: Hit) -> String {
    use crate::i18n::t;
    match h {
        Hit::TabClose(_) => format!("{} (Ctrl+W)", t("tab.close")),
        Hit::NewTab => format!("{} (Ctrl+T)", t("tab.new")),
        Hit::TabList => t("tab.recent").to_string(),
        Hit::PaneClose(_) => "Ctrl+W".into(),
        _ => state::store().with(|s| {
            let Some(w) = s.wins.iter().find(|w| w.id == win) else { return String::new() };
            let q = |p: PaneId| s.panes.get(&p).map_or(String::new(), |v| v.args.q.clone());
            match h {
                Hit::Tab(k) if k < w.tabs.len() => strip::tab_name(w, &s.panes, &s.prefs.tp, k),
                Hit::TreePane(_, p) => strip::qname(&s.prefs.tp, &q(p)),
                Hit::Pane(p) => tabs::place_name(&q(p)),
                _ => String::new(),
            }
        }),
    }
}

/// Window `win`'s tooltips over the strip (`band` false) or the panes' captions (true): a box over each button that
/// has one, in a view whose top left is at `origin()` (window points). The first hit wins, so the boxes go on top
/// of each other in reverse (the × over its tab).
pub(crate) fn tips(win: WinId, band: bool, origin: impl Fn() -> (f32, f32) + Copy + 'static) -> impl IntoElement {
    let lay = lay_memo(win);
    let cards = computed(|| state::store().with(|s| s.prefs.tp.cards));
    let keys = computed(move || {
        let cards = cards.get();
        lay.with(|l| {
            l.hits
                .iter()
                .rev()
                .map(|h| h.1)
                .filter(|h| match h {
                    Hit::Tab(_) => !band && !cards, // the card says it all
                    Hit::TabClose(_) | Hit::NewTab | Hit::TabList | Hit::TreePane(..) => !band,
                    Hit::Pane(_) | Hit::PaneClose(_) => band,
                    Hit::Group(_) | Hit::Scroll(_) | Hit::Gutter(_) => false,
                })
                .collect::<Vec<_>>()
        })
    });
    each(
        move || keys.get(),
        |h: &Hit| *h,
        move |h, _| {
            let h = h.get_untracked();
            let r = computed(move || lay.with(|l| l.hits.iter().find(|x| x.1 == h).map_or(Rect::default(), |x| x.0)));
            view()
                .absolute()
                .left(move || px(r.get().x - origin().0))
                .top(move || px(r.get().y - origin().1))
                .w(move || px(r.get().w.max(0.0)))
                .h(move || px(r.get().h.max(0.0)))
                .tooltip(dynamic(move || tip(tip_text(win, h))).into_element())
        },
    )
}

fn paint_band(win: WinId, oy: f32) -> Painter {
    let lay = lay_memo(win);
    let th = now();
    let mut pen = Pen::new(0.0, oy);
    let f = fx(win, |f| (f.hot, f.gut, f.gut_lit, f.dying.clone()));
    let (hot, gut, (gid, a), dying) = f;
    state::store().with(|s| {
        let Some(w) = s.wins.iter().find(|w| w.id == win) else { return };
        let Some(t) = w.tabs.get(w.cur) else { return };
        lay.with(|l| {
            if let Some(p) = l.panel {
                let panel = Rect::ltrb(0.0, l.body_y, p.right(), l.body_b);
                pen.fill(panel, th.card, 1.0);
                pen.fill(Rect { x: panel.right() - 1.0, w: 1.0, ..panel }, th.line, 1.0);
            }
            if s.prefs.tp.pos == 1 {
                let y = l.flow.clip.y - 4.0;
                pen.fill(Rect::ltrb(0.0, y, l.wd, y + 1.0), th.line, 1.0);
            }
            // each pane's caption: the focused one stands out (a card, its name in full colour, an accent dot); the
            // others are quiet until pointed at
            let reg = super::metrics::REG;
            for &(id, c) in &l.caps {
                if c.w <= 0.0 {
                    continue;
                }
                let on = id == t.focus && !dying.contains(&id);
                let near = matches!(hot, Some(Hit::Pane(p) | Hit::PaneClose(p)) if p == id);
                if on || near {
                    pen.rrect(c, 6.0, Some(if on { th.card } else { th.hl }), on.then_some(th.line), 1.0);
                }
                let my = c.y + c.h / 2.0;
                let tc = strip::tab_color(w, &s.panes, &s.prefs.tp, w.cur);
                pen.circle(c.x + 12.0, my, 3.0, tc.unwrap_or(if on { th.accent } else { th.line }), 1.0);
                let x = tabs::tab_x(c, c.h - 6.0);
                let ty = c.y + ((c.h - LH) / 2.0).floor();
                let name = tabs::place_name(&s.panes.get(&id).map_or(String::new(), |p| p.args.q.clone()));
                pen.text(&name, reg, c.x + 22.0, ty, LH, x.x - c.x - 26.0, if on { th.text } else { th.muted }, 1.0);
                if on || near {
                    if hot == Some(Hit::PaneClose(id)) {
                        pen.rrect(x, 3.0, Some(th.line), None, 1.0);
                    }
                    let xw = strip::text_w(reg, "×");
                    pen.text("×", reg, x.x + ((x.w - xw) / 2.0).floor(), ty, LH, xw + 2.0, if near { th.text } else { th.muted }, 1.0);
                }
            }
            // between split panes: a hairline down (or across) the middle of the gap
            for &(_, _, g, vert) in &l.gutters {
                let line = if vert { Rect::new(((g.x + g.right()) / 2.0).floor(), g.y, 1.0, g.h) } else { Rect::new(g.x, ((g.y + g.bottom()) / 2.0).floor(), g.w, 1.0) };
                pen.fill(line, th.line, 1.0);
            }
            // a split's gap: its grip, lit while the pointer is on it
            if a > 0.0 {
                if let Some(&(_, _, g, vert)) = l.gutters.iter().find(|x| x.0 == gid) {
                    let a = (a * a * (3.0 - 2.0 * a)) as f32;
                    let (mx, my) = ((g.x + g.right()) / 2.0, (g.y + g.bottom()) / 2.0);
                    let (len, thk) = ((if vert { g.h } else { g.w } / 8.0).floor(), 4.0);
                    let len = len.clamp(24.0, 90.0);
                    let r = if vert { Rect::new(mx - thk / 2.0, my - len / 2.0, thk, len) } else { Rect::new(mx - len / 2.0, my - thk / 2.0, len, thk) };
                    pen.rrect(r, thk / 2.0, Some(if gut.is_some() { th.accent } else { th.muted }), None, a);
                }
            }
        });
    });
    pen.p
}

/// Pane `id`'s box in window `win`: where its tab's layout puts it, under its caption; a press in it focuses it.
pub(crate) fn pane_box(win: WinId, id: PaneId) -> impl IntoElement {
    let lay = lay_memo(win);
    let at = computed(move || {
        lay.with(|l| {
            let r = l.leaves.iter().find(|x| x.0 == id).map(|x| x.1)?;
            let top = if l.multi { r.y + LH + 10.0 + 4.0 } else { r.y };
            let b = Rect::ltrb(r.x, top, r.right(), r.bottom());
            (b.h > 1.0 && b.w > 1.0).then_some((b.x, b.y - l.body_y, b.w, b.h))
        })
    });
    view()
        .absolute()
        .left(move || px(at.get().map_or(-10000.0, |r| r.0)))
        .top(move || px(at.get().map_or(0.0, |r| r.1)))
        .w(move || px(at.get().map_or(0.0, |r| r.2)))
        .h(move || px(at.get().map_or(0.0, |r| r.3)))
        .opacity(move || if at.get().is_some() { 1.0_f32 } else { 0.0 })
        .flex_col()
        .on_press_down(move |_: &PressEvent| tabs::activate(win, id))
        .child(super::pane::pane(id))
}

// ---- over everything: the landing zone, the chip, the card, a name typed -----------------------------------------

/// Window `win`'s overlays: the landing zone a drag points at, the dragged thing's chip by the pointer, the card
/// (a tab's, the Ctrl+Tab switcher, a note) and a name being typed.
pub(crate) fn overlay(win: WinId) -> impl IntoElement {
    let zone = computed(move || fx(win, |f| f.ov.clone()));
    // the chip: what's dragged (by name, so a tab reordered on the way keeps its chip), and where the pointer is
    let chip = computed(move || {
        let g = fx(win, |f| f.drag.as_ref().filter(|d| d.on).map(|d| d.grab))?;
        let multi = match g {
            Grab::Tab(k) => state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).and_then(|w| w.tabs.get(k)).is_some_and(|t| t.root.leaves().len() > 1)),
            _ => false,
        };
        Some((untracked(|| grab_name(win, g)), multi))
    });
    let card = computed(move || strip::card(win).map(|c| c.0));
    let card_on = computed(move || card.get().is_some());
    let mru = computed(move || fx(win, |f| matches!(f.card, Some(strip::Panel::Mru(..)))));
    let ask = computed(move || fx(win, |f| f.ask.clone()));
    view()
        .absolute()
        .inset(px(0.0))
        .pointer_events(PointerEvents::BoxNone)
        .child(dynamic(move || {
            let o = zone.get()?;
            let r = Rect::ltrb(o.r[0].round() as f32, o.r[1].round() as f32, o.r[2].round() as f32, o.r[3].round() as f32);
            (r.w > 0.0 && r.h > 0.0).then(|| nsh_core::element::overlay().absolute().left(px(r.x)).top(px(r.y)).w(px(r.w)).h(px(r.h)).pointer_events(PointerEvents::None).child(canvas(move || paint_zone(win, r)).absolute().inset(px(0.0))))
        }))
        .child(dynamic(move || {
            // the Ctrl+Tab switcher open: a press anywhere lets it go, no tab picked, and goes no further
            // (`mru_switch`'s loop ate it)
            mru.get().then(|| {
                let shut = move || update_fx(win, |f| f.card = None);
                nsh_core::element::overlay()
                    .absolute()
                    .inset(px(0.0))
                    .on_press_down(move |_: &PressEvent| shut())
                    .on_context_menu(move |_: &ContextMenuEvent| shut())
                    .on_mouse_up(move |_: &MouseEvent| shut())
            })
        }))
        .child(dynamic(move || {
            let (label, multi) = chip.get()?;
            Some(chip_view(win, label, multi))
        }))
        .child(dynamic(move || {
            // a window of its own over everything (it may reach past the window), under the tab it's about or in
            // the middle of the window; it never takes the pointer
            card_on.get().then(|| {
                let r = move || card.get().unwrap_or_default();
                nsh_core::element::overlay()
                    .anchor_bounds(move || {
                        let r = r();
                        Bounds { origin: Point { x: Points(r.x), y: Points(r.y) }, size: Size { width: Points(0.0), height: Points(0.0) } }
                    })
                    .placement(Placement::Bottom)
                    .align(Align::Start)
                    .w(move || px(r().w))
                    .h(move || px(r().h))
                    .rounded(px(8.0))
                    .shadow([drop_shadow()])
                    .pointer_events(PointerEvents::None)
                    .child(canvas(move || strip::card(win).map_or_else(Painter::new, |c| c.1)).absolute().inset(px(0.0)))
            })
        }))
        .child(dynamic(move || {
            // a key being bound takes no field: the keys go to `tabs::key` (the note card says what to press)
            let a = ask.get().filter(|a| !matches!(a.what, AskFor::Key(_)))?;
            Some(ask_view(win, a))
        }))
}

/// The landing zone in `r` (window points), as faded in as it is (`paint_ov`).
fn paint_zone(win: WinId, r: Rect) -> Painter {
    let a = fx(win, |f| f.ov.as_ref().map_or(0.0, |o| o.a)) as f32;
    let label = fx_untracked(win, |f| f.ov.as_ref().map_or(String::new(), |o| o.label.clone()));
    let th = now();
    let mut pen = Pen::new(r.x, r.y);
    if a <= 0.0 {
        return pen.p;
    }
    let rad = (r.h / 4.0).min(10.0).max(1.0);
    pen.rrect(r, rad, Some(th.accent), None, 0.16 * a);
    pen.rrect(r, rad, None, Some(th.accent), 0.9 * a);
    pen.rrect(Rect::new(r.x + 1.0, r.y + 1.0, r.w - 2.0, r.h - 2.0), rad - 1.0, None, Some(th.accent), 0.5 * a);
    let room = r.w - 20.0;
    if room > 24.0 && r.h > LH {
        let reg = super::metrics::REG;
        let tw = strip::text_w(reg, &label).min(room);
        pen.text(&label, reg, ((r.x + r.right() - tw) / 2.0).floor(), ((r.y + r.bottom() - LH) / 2.0).floor(), LH, room, th.accent, a);
    }
    pen.p
}

/// The drop shadow of the old `CS_DROPSHADOW` windows (the chip, the card), as the menus draw it.
fn drop_shadow() -> BoxShadow {
    BoxShadow { offset_x: Points(2.0), offset_y: Points(2.0), blur: Points(8.0), spread: Points(0.0), color: nsh_core::Color::rgba(0, 0, 0, 90), inset: false }
}

/// The dragged thing's chip, a little right of and below the pointer (`chip_open`, `chip_move`, `paint_chip`): a
/// window of its own over everything, so it follows the pointer out of the window too (a tab torn off).
fn chip_view(win: WinId, label: String, multi: bool) -> AnyElement {
    let reg = super::metrics::REG;
    let wd = strip::text_w(reg, &label).min(260.0) + if multi { 46.0 } else { 28.0 };
    let ht = LH + 14.0;
    let r = Rect::new(0.0, 0.0, wd, ht);
    let at = move || fx(win, |f| f.drag.as_ref().map_or((0.0, 0.0), |d| d.at));
    nsh_core::element::overlay()
        .anchor_bounds(move || {
            let (x, y) = at();
            Bounds { origin: Point { x: Points(x + 14.0), y: Points(y + 12.0) }, size: Size { width: Points(0.0), height: Points(0.0) } }
        })
        .placement(Placement::Bottom)
        .align(Align::Start)
        .w(px(r.w))
        .h(px(r.h))
        .rounded(px(6.0))
        .shadow([drop_shadow()])
        .pointer_events(PointerEvents::None)
        .child(
            canvas(move || {
                let th = now();
                let mut pen = Pen::new(r.x, r.y);
                pen.rrect(r, 6.0, Some(th.card), None, 1.0);
                pen.rrect(r, 6.0, Some(th.hl), Some(th.accent), 1.0);
                let mut tx = r.x + 14.0;
                if multi {
                    let (gx, gy) = (tx, r.y + ((r.h - 10.0) / 2.0).floor());
                    pen.rrect(Rect::new(gx, gy, 14.0, 10.0), 1.5, None, Some(th.accent), 1.0);
                    pen.fill(Rect::new(gx + 7.0, gy, 1.0, 10.0), th.accent, 1.0);
                    tx += 20.0;
                }
                pen.text(&label, reg, tx, r.y + ((r.h - LH) / 2.0).floor(), LH, r.right() - tx - 10.0, th.text, 1.0);
                pen.p
            })
            .absolute()
            .inset(px(0.0)),
        )
        .into_element()
}

/// A line typed in place (`ask`): over a tab, in its own font (its title), or a box (a group's name, an icon, a
/// workspace's name). Enter keeps it, Esc lets it go, a click elsewhere keeps it.
fn ask_view(win: WinId, a: Ask) -> AnyElement {
    let field = element_ref();
    let text = signal(a.init.clone());
    let r = a.r;
    let (size, semi) = a.bare.map_or((12.0, false), |b| (b.0 as f32 / 10.0, b.1));
    let bare = a.bare.is_some();
    let done = move |keep: bool| tabs_menu::ask_done(win, keep.then(|| text.get_untracked().trim().to_string()));
    // the old `field`: `Look::Bare` is the text where it was drawn, in that box; `Look::Box` a box of its own, 8 px
    // of padding each side, at least as tall as the text + 10 and centred on `r`, starting 8 px left of it, at
    // least 150 px wide and widening as typed into (text + 4 × 8) up to the window's edge, in a rounded accent line
    let pad = if bare { 0.0 } else { 8.0 };
    let (x, y, h) = if bare { (r.x, r.y, r.h) } else {
        let h = (16.0f32 + 10.0).max(r.h);
        ((r.x - pad).max(0.0), ((2.0 * r.y + r.h - h) / 2.0).floor(), h)
    };
    let wd = move || lay_memo(win).with(|l| l.wd);
    let w = move || if bare { r.w } else { (super::metrics::width(&text.get()) + 4.0 * pad).min(wd() - x - 2.0).max(150.0) };
    let all = a.init.encode_utf16().count() as u32;
    nsh_core::element::overlay()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(move || px(w()))
        .h(px(h))
        .rounded(px(4.0))
        .border(px(if bare { 0.0 } else { 1.0 }))
        .border_color(c(|t| t.accent))
        .bg(move || if bare { hex(now().card).opacity(0.0) } else { hex(now().bg) })
        .child(
            nsh_core::element::input()
                .absolute()
                .left(px(pad))
                .right(px(pad))
                .top(px(0.0))
                .bottom(px(0.0))
                .selected_range((0, all))
                .value(move || text.get())
                .placeholder(a.hint.clone())
                .placeholder_color(c(|t| t.muted))
                .on_change(move |v: &str| text.set(v.to_string()))
                .on_submit(move |_: &str| done(true))
                .on_blur(move || done(true))
                .font_family(super::metrics::FONT)
                .font_weight(if semi { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                .text_size(px(size))
                .text_color(c(|t| t.text))
                .caret_color(c(|t| t.text))
                .auto_focus(true)
                .element_ref(&field),
        )
        .into_element()
}

/// The ask's box for a tab's title: over its name, in the tab's own font (`Look::Bare`); None when the tab doesn't
/// show (pinned, scrolled away): a box over the search box instead.
pub(crate) fn name_slot(win: WinId, k: usize) -> Option<Rect> {
    let r = strip::slot(win, k);
    let (pinned, tp) = state::store().with_untracked(|s| (s.wins.iter().find(|w| w.id == win).and_then(|w| w.tabs.get(k)).is_some_and(|t| t.o.pinned), s.prefs.tp.clone()));
    let clip = lay_memo(win).with_untracked(|l| l.flow.clip);
    if pinned || r.w < 24.0 || r.right() <= clip.x || r.x >= clip.right() {
        return None;
    }
    let (_, flh) = strip::tab_font(&tp);
    let x0 = r.x + 12.0 + if tp.icons { 20.0 } else { 0.0 };
    let x1 = tabs::tab_x(r, 20.0).x - 2.0;
    (x1 - x0 > 24.0).then(|| Rect::new(x0, r.y + ((r.h - (if tp.pos == 0 { 4.0 } else { 0.0 }) - flh) / 2.0).floor(), x1 - x0, flh))
}

/// A box for typing over the toolbar's search box, `w` wide.
pub(crate) fn box_at(win: WinId, w: f32) -> Rect {
    let (menu_h, wd) = lay_memo(win).with_untracked(|l| (l.menu_h, l.wd));
    let top = menu_h + ((super::metrics::TOOL_H - super::metrics::BOX_H) / 2.0).floor();
    let left = 10.0 + 3.0 * (super::metrics::BOX_H + 8.0) - 4.0 + 16.0;
    Rect::new(left, top, w.min(wd - left - 10.0).max(60.0), super::metrics::BOX_H)
}

/// The ask open for `what` over `r`, starting as `init`.
pub(crate) fn ask(win: WinId, r: Rect, init: String, hint: String, what: AskFor, bare: Option<(u32, bool)>) {
    update_fx(win, |f| f.ask = Some(Ask { r, init, hint, what, bare }));
}
