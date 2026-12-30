//! Mosaic windows (`native.rs`: `run`, `hostable`, `open`, `window`, `place_of`, `next_place`, `placement`,
//! `fullscreen`, `WM_CLOSE`; `native_tabs.rs`: `windows`, `window_at`, `send_tabs`, `spawn_window`, `WM_MERGE`).
//! Every Mosaic window is an NSH window of the one process (`w{id}`); a second launch with a plain command line
//! hands it to the running one (`single_instance`), which opens it as a window of its own.

use std::cell::RefCell;
use std::collections::HashMap;

use nsh_core::desktop::{CloseReason, WindowAttributes, WindowMode, WindowPosition};
use nsh_core::element::desktop::{current_window, open_window, window, Window, WindowRef};
use nsh_core::prelude::*;

use super::state::{self, Session, WinId};
use super::tabs;

thread_local! {
    /// Each window's ref (to close, focus, show full screen) and its HWND once known.
    static REFS: RefCell<HashMap<WinId, WindowRef>> = RefCell::new(HashMap::new());
    static HWNDS: RefCell<HashMap<WinId, isize>> = RefCell::new(HashMap::new());
    /// The mode a window had before it went full screen, and its place then (`place_of` while full screen: the
    /// place it had before).
    static FULL: RefCell<HashMap<WinId, (WindowMode, String)>> = RefCell::new(HashMap::new());
}

/// A command line for a window like any other: no options but where it opens and with what tabs (`hostable`).
pub(crate) fn hostable(args: &[String]) -> bool {
    let mut i = args.iter();
    while let Some(a) = i.next() {
        match a.as_str() {
            "--native" | "--nsh" => {}
            "--tabs" | "--tabs-json" | "--at" | "--open" => drop(i.next()),
            _ => return false,
        }
    }
    true
}

// ---- where a window opens (`next_place`, `placement`) --------------------------------------------------------

/// Screen pixels (`x`, `y`) in screen points, on the monitor there.
fn to_points(x: i32, y: i32) -> Option<(f32, f32)> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    // SAFETY: plain queries with structures sized as the API wants.
    let (mon, scale, primary) = unsafe {
        let m = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(m, &mut mi) == 0 {
            return None;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        let s = if GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) >= 0 && dx > 0 { dx as f32 / 96.0 } else { 1.0 };
        (mi.rcMonitor, s, mi.dwFlags & 1 != 0)
    };
    let (mw, mh) = ((mon.right - mon.left) as f32, (mon.bottom - mon.top) as f32);
    let ds = nsh_core::element::desktop::displays();
    let fits = |d: &&nsh_core::desktop::Display| (d.scale_factor - scale).abs() < 0.01 && (d.bounds.size.width.0 * scale - mw).abs() < 2.0 && (d.bounds.size.height.0 * scale - mh).abs() < 2.0;
    let d = ds.iter().filter(fits).find(|d| d.primary == primary).or_else(|| ds.iter().find(fits)).or_else(|| ds.iter().find(|d| d.primary))?;
    Some((d.bounds.origin.x.0 + (x - mon.left) as f32 / scale, d.bounds.origin.y.0 + (y - mon.top) as f32 / scale))
}

/// The pixel scale at screen pixel (`x`, `y`).
fn scale_at(x: i32, y: i32) -> f32 {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    // SAFETY: plain queries.
    unsafe {
        let m = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (96u32, 96u32);
        if GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) >= 0 && dx > 0 {
            dx as f32 / 96.0
        } else {
            1.0
        }
    }
}

/// A placement as the settings write it ("left,top,right,bottom,maximized": the normal frame in pixels) as where
/// the window opens: its visible top left (points), its content's size (points), maximized.
fn opening(left: i32, top: i32, right: i32, bottom: i32, max: bool) -> Option<(Point<Points>, Size<Points>, bool)> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::HiDpi::AdjustWindowRectExForDpi;
    use windows_sys::Win32::UI::WindowsAndMessaging::WS_OVERLAPPEDWINDOW;
    let s = scale_at((left + right) / 2, (top + bottom) / 2);
    // the frame's share of the outer rectangle at that scale
    let mut fr = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: a plain computation on a local rectangle.
    unsafe { AdjustWindowRectExForDpi(&mut fr, WS_OVERLAPPEDWINDOW, 0, 0, (s * 96.0).round() as u32) };
    let (fl, ft, frr, fb) = (-fr.left, -fr.top, fr.right, fr.bottom);
    // what shows of the frame: a 1 px border at the sides and the bottom, the caption at the top
    let at = to_points(left + fl - 1, top)?;
    let w = (right - left - fl - frr) as f32 / s;
    let h = (bottom - top - ft - fb) as f32 / s;
    (w > 100.0 && h > 100.0).then(|| (Point { x: Points(at.0), y: Points(at.1) }, Size::new(Points(w), Points(h)), max))
}

/// [`place_of`]'s text back into where a window opens (`placement`); None when unreadable, too small, or on a
/// screen that's gone.
fn placement(s: &str) -> Option<(Point<Points>, Size<Points>, bool)> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{MonitorFromRect, MONITOR_DEFAULTTONULL};
    let v: Vec<i32> = s.split(',').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let [left, top, right, bottom, max] = v[..] else { return None };
    if right.saturating_sub(left) < 200 || bottom.saturating_sub(top) < 150 {
        return None;
    }
    // SAFETY: a plain query.
    if unsafe { MonitorFromRect(&RECT { left, top, right, bottom }, MONITOR_DEFAULTTONULL) }.is_null() {
        return None;
    }
    opening(left, top, right, bottom, max != 0)
}

/// A window's place for the settings: "left,top,right,bottom,maximized" of its normal size (`place_of`).
fn place_of(h: isize) -> String {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowPlacement, SW_SHOWMAXIMIZED, WINDOWPLACEMENT};
    // SAFETY: a plain query on a window handle (a stale one fails).
    unsafe {
        let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
        wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
        if GetWindowPlacement(h as _, &mut wp) == 0 {
            return String::new();
        }
        let r = wp.rcNormalPosition;
        format!("{},{},{},{},{}", r.left, r.top, r.right, r.bottom, (wp.showCmd == SW_SHOWMAXIMIZED as u32) as u8)
    }
}

/// The topmost other Mosaic window, a step down and right: past the work area's bottom it starts again at the top,
/// past its right at the left (`next_place`).
fn next_place(me: WinId) -> Option<(Point<Points>, Size<Points>, bool)> {
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindow, GetWindowPlacement, IsIconic, IsWindowVisible, GetTopWindow, GW_HWNDNEXT, SW_SHOWMAXIMIZED, WINDOWPLACEMENT};
    let mine: Vec<isize> = HWNDS.with(|m| m.borrow().iter().filter(|(w, _)| **w != me).map(|(_, h)| *h).collect());
    if mine.is_empty() {
        return None;
    }
    // SAFETY: plain queries on window handles; the walk is front to back.
    unsafe {
        let mut h = GetTopWindow(std::ptr::null_mut());
        while !h.is_null() && !(mine.contains(&(h as isize)) && IsWindowVisible(h) != 0 && IsIconic(h) == 0) {
            h = GetWindow(h, GW_HWNDNEXT);
        }
        if h.is_null() {
            return None;
        }
        let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
        wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetWindowPlacement(h, &mut wp) == 0 || GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi) == 0 {
            return None;
        }
        let mut r = wp.rcNormalPosition;
        let wa = mi.rcWork;
        let step = (30 * GetDpiForWindow(h) / 96) as i32;
        let (w, ht) = (r.right - r.left, r.bottom - r.top);
        r.left += step;
        r.top += step;
        if r.top + ht > wa.bottom {
            r.top = wa.top;
        }
        if r.left + w > wa.right {
            r.left = wa.left;
        }
        opening(r.left, r.top, r.left + w, r.top + ht, wp.showCmd == SW_SHOWMAXIMIZED as u32)
    }
}

// ---- opening and closing --------------------------------------------------------------------------------------

/// Window `win`'s NSH window (`w{win}`): where it opens, its title (the tab shown's), its close button asking
/// first with many tabs open.
pub(crate) fn build(win: WinId, args: &[String]) -> Window {
    let arg = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let mut w = window()
        .id(format!("w{win}"))
        .title(move || tabs::title(win))
        .default_size(Size::new(Points(1400.0), Points(900.0)))
        .attributes({
            let mut a = WindowAttributes::default();
            a.close_on_press = Some(false);
            a
        })
        .on_close_press(move |_: CloseReason| close_request(win));
    // a step down and right of the window in front, else where and how big the last one was when closed (not a
    // window torn off another: that one opens at the cursor)
    let at = arg("--at").and_then(|s| {
        let (a, b) = s.split_once(',')?;
        Some((a.parse::<i32>().ok()?, b.parse::<i32>().ok()?))
    });
    match at {
        Some((x, y)) => {
            let s = scale_at(x, y);
            if let Some(p) = to_points(x - (200.0 * s) as i32, y - (16.0 * s) as i32) {
                w = w.default_position(WindowPosition::At(Point { x: Points(p.0), y: Points(p.1) }));
            }
        }
        None => {
            let saved = state::store().with_untracked(|s| s.prefs.rest.get("place").cloned()).unwrap_or_default();
            if let Some((p, size, max)) = next_place(win).or_else(|| placement(&saved)) {
                w = w.default_position(WindowPosition::At(p)).default_size(size);
                if max {
                    w = w.default_mode(WindowMode::Maximized);
                }
            }
        }
    }
    w.content(move || {
        REFS.with(|r| r.borrow_mut().insert(win, current_window()));
        // the language changed (`set_lang`): the whole window made again in it, as the old one relabelled and laid
        // out everything (only what the language reads: nothing else rebuilds it)
        let lang = computed(|| global::<super::context::LangTick>().get());
        view()
            .size_full()
            .flex_col()
            // a click while a shortcut is asked for (Tabs > Keyboard shortcuts): none (`capture`; NSH has no
            // bubbling button-down to watch, so on its release)
            .on_mouse_up(move |_: &MouseEvent| super::tabs_menu::capture_cancel(win))
            .child(dynamic(move || {
                let _ = lang.get();
                untracked(|| super::chrome::window(win).into_element())
            }))
    })
}

/// A new Mosaic window with these arguments (`--at x,y`, `--tabs-json <session>`, `--open <folder>`).
pub(crate) fn open(args: Vec<String>) -> Option<WinId> {
    let win = tabs::first_window(args.clone());
    open_window(build(win, &args))?;
    Some(win)
}

/// Owner for native Shell progress dialogs, even when focus moves to another window.
pub(crate) fn hwnd(win: WinId) -> Option<isize> {
    HWNDS.with(|m| m.borrow().get(&win).copied())
}

/// What's needed to know of the window on screen: its HWND (from an element of its content).
pub(crate) fn track(win: WinId, r: ElementRef) {
    if HWNDS.with(|m| m.borrow().contains_key(&win)) {
        return;
    }
    let Some(node) = r.node() else { return };
    spawn(async move {
        let h = run_on_main_thread(move || {
            let h = nsh_platform_windows::element_bounds(node).map(|b| b.window.0 as isize);
            if let Some(h) = h {
                super::drop::register(win, h); // files dropped onto it (`native_drop.rs` `register`)
            }
            h
        })
        .await
        .ok()
        .flatten();
        if let Some(h) = h {
            HWNDS.with(|m| m.borrow_mut().insert(win, h));
        }
    });
}

/// Window `win`'s close button (or Alt+F4, File > Exit): with more than 10 tabs (not just sent away), asked first.
pub(crate) fn close_request(win: WinId) {
    let n = if tabs::fx_untracked(win, |f| f.merged) { 0 } else { state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).map_or(0, |w| w.tabs.len())) };
    if n > 10 {
        spawn(async move {
            if super::dialogs::confirm(win, crate::i18n::t("tabs.close_many").replace("{n}", &n.to_string())).await {
                close(win);
            }
        });
        return;
    }
    close(win);
}

/// Close window `win`: the session written with each pane's scroll, its place kept for the next window, its
/// panes let go of.
pub(crate) fn close(win: WinId) {
    super::save::closing(); // a Save/Open window closing unanswered: Cancel
    super::session::autosave(win, true);
    // what the old WM_DESTROY wrote: folders' kinds, recent items, folders' views
    super::kinds::save();
    crate::recent::save();
    crate::support::write_views();
    let h = HWNDS.with(|m| m.borrow_mut().remove(&win));
    let secondary = state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).is_none_or(|w| w.secondary));
    let r = REFS.with(|m| m.borrow_mut().remove(&win));
    // full screen: the place it had before (`place_of`)
    let full = FULL.with(|m| m.borrow_mut().remove(&win)).map(|f| f.1).filter(|p| !p.is_empty());
    // a window opened for a dialog alone (`--file-windows`, `--icons`) leaves the place alone (`save_settings`)
    let keep_place = !std::env::args().any(|a| a == "--file-windows" || a == "--icons");
    let gone = move || {
        let panes: Vec<_> = state::store().with_untracked(|s| s.panes.values().filter(|p| p.win == win).map(|p| p.id).collect());
        state::store().update(|s| {
            s.wins.retain(|w| w.id != win);
            s.panes.retain(|_, p| p.win != win);
        });
        for p in panes {
            super::search::drop_pane(p);
        }
        super::session::forget(win);
        if let Some(r) = r {
            r.close();
        }
    };
    match h {
        // where it was, for the next window (a window the session isn't kept from too: it's the user's last place)
        Some(h) => {
            spawn(async move {
            let place = run_on_main_thread(move || {
                super::drop::revoke(win, h);
                full.unwrap_or_else(|| place_of(h))
            })
            .await
            .unwrap_or_default();
            if !place.is_empty() && !super::save::active() && keep_place {
                state::update_prefs(|p| {
                    p.rest.insert("place".into(), place);
                });
                super::save();
            }
            let _ = secondary;
            gone();
        });
        }
        None => gone(),
    }
}

/// F11: the window over its whole screen, no frame; again: back as it was.
pub(crate) fn fullscreen(win: WinId) {
    let Some(r) = REFS.with(|m| m.borrow().get(&win).cloned()) else { return };
    let mode = r.state().map_or(WindowMode::Normal, |s| s.mode);
    if mode == WindowMode::FullScreen {
        let back = FULL.with(|m| m.borrow_mut().remove(&win)).map_or(WindowMode::Normal, |f| f.0);
        r.set_mode(back);
    } else {
        let place = hwnd(win).map(place_of).unwrap_or_default();
        FULL.with(|m| m.borrow_mut().insert(win, (mode, place)));
        r.set_mode(WindowMode::FullScreen);
    }
}

/// Bring window `win` to the front.
pub(crate) fn focus(win: WinId) {
    if let Some(r) = REFS.with(|m| m.borrow().get(&win).cloned()) {
        r.show();
        r.focus();
    }
}

/// The other Mosaic windows: (window, title).
pub(crate) fn others(me: WinId) -> Vec<(WinId, String)> {
    let ids: Vec<WinId> = state::store().with_untracked(|s| s.wins.iter().map(|w| w.id).filter(|&w| w != me).collect());
    ids.into_iter().filter(|w| REFS.with(|m| m.borrow().contains_key(w))).map(|w| (w, untracked(move || tabs::title(w)))).collect()
}

// ---- tabs between windows ---------------------------------------------------------------------------------

/// The pointer on screen (pixels).
pub(crate) fn cursor_pos() -> (i32, i32) {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut p = POINT { x: 0, y: 0 };
    // SAFETY: a plain query.
    unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

/// The pointer, when it's outside window `win` (screen pixels).
pub(crate) fn cursor_outside(win: WinId) -> Option<(i32, i32)> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let h = hwnd(win)?;
    let (x, y) = cursor_pos();
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: a plain query.
    if unsafe { GetWindowRect(h as _, &mut r) } == 0 {
        return None;
    }
    (!(x >= r.left && x < r.right && y >= r.top && y < r.bottom)).then_some((x, y))
}

/// The Mosaic window (not `me`) at screen point `p` (`window_at`).
fn window_at(me: WinId, (x, y): (i32, i32)) -> Option<WinId> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetAncestor, WindowFromPoint, GA_ROOT};
    // SAFETY: plain queries.
    let h = unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) } as isize;
    if h == 0 {
        return None;
    }
    HWNDS.with(|m| m.borrow().iter().find(|(w, hw)| **w != me && **hw == h).map(|(w, _)| *w))
}

/// Tabs `ks` of window `win` dropped (or sent) at screen point `pt`: into the Mosaic window there, else a window of
/// their own there. True when they went.
pub(crate) fn tab_out(win: WinId, ks: &[usize], pt: (i32, i32)) -> bool {
    if let Some(to) = window_at(win, pt) {
        return send_tabs(win, ks, to);
    }
    let n = state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).map_or(0, |w| w.tabs.len()));
    if n <= ks.len() {
        return false; // all of it: the window itself is what moves
    }
    let Some(json) = super::session::json_of(win, ks) else { return false };
    let args = vec!["--tabs-json".to_string(), json, "--at".to_string(), format!("{},{}", pt.0, pt.1)];
    if open(args).is_none() {
        return false;
    }
    drop_tabs(win, ks);
    true
}

/// Tab > New window, Group > Window (`spawn_window`): tabs `ks` of window `win` in a new window of their own at
/// screen point `pt`, gone from here (all of them: this window closes, its session not kept: `merged`).
pub(crate) fn new_window(win: WinId, ks: &[usize], pt: (i32, i32)) -> bool {
    if ks.is_empty() {
        return false;
    }
    let Some(json) = super::session::json_of(win, ks) else { return false };
    let args = vec!["--tabs-json".to_string(), json, "--at".to_string(), format!("{},{}", pt.0, pt.1)];
    if open(args).is_none() {
        return false;
    }
    drop_tabs(win, ks);
    true
}

/// Tabs `ks` of window `win` into window `to`, shown there; gone from here (all of them: this window closes, and
/// when it kept the session, `to` keeps it from now on).
pub(crate) fn send_tabs(win: WinId, ks: &[usize], to: WinId) -> bool {
    let Some(json) = super::session::json_of(win, ks) else { return false };
    let Ok(s) = serde_json::from_str::<Session>(&json) else { return false };
    let (n, keeps) = state::store().with_untracked(|st| st.wins.iter().find(|w| w.id == win).map_or((0, false), |w| (w.tabs.len(), !w.secondary)));
    tabs::edit(to, |cx| cx.load_session(s, false));
    tabs::kick(to);
    if n <= ks.len() {
        tabs::update_fx(win, |f| f.merged = true); // its one tab went on: nothing left here to keep
        if keeps {
            super::session::keep_session(to);
        }
        close(win);
    } else {
        drop_tabs(win, ks);
    }
    tabs::changed(to);
    focus(to);
    true
}

/// Tabs `ks` gone from window `win` (sent away: not kept for Reopen).
fn drop_tabs(win: WinId, ks: &[usize]) {
    let mut ks = ks.to_vec();
    ks.sort_unstable();
    tabs::edit(win, |cx| {
        for &k in ks.iter().rev() {
            cx.drop_tab(k, false);
        }
    });
    tabs::kick(win);
    tabs::changed(win);
}

/// Tabs > Windows > Merge: every other window's tabs into this one, and those windows closed (`WM_MERGE`).
pub(crate) fn merge_into(win: WinId) {
    for (w, _) in others(win) {
        let all: Vec<usize> = state::store().with_untracked(|s| s.wins.iter().find(|x| x.id == w).map_or(Vec::new(), |x| (0..x.tabs.len()).collect()));
        if !all.is_empty() {
            send_tabs(w, &all, win);
        }
    }
}

/// A second launch with a plain command line: its window opens here (`forward` / `host_proc`).
pub(crate) fn listen_second_instances() {
    spawn(async move {
        loop {
            let launch = nsh_core::element::next_second_instance().await;
            let args: Vec<String> = launch.args.clone();
            if hostable(&args) {
                open(args);
            }
        }
    });
}
