//! The dialog windows (`native_themes.rs`, `native_icons.rs`, `native_apps.rs`, `native_update.rs`,
//! `native_help.rs`, and `native.rs`'s message boxes: `confirm`, `show_about`, `offer_install`, `check_updates`).
//!
//! Each dialog is a frameless popup window of the app's own over its Mosaic window (parent `w{win}`), which
//! waits (modal) until it closes; a click outside closes it as it closed a menu (`close_on_blur`: the platform
//! walks the owner chain as the old `owns` did), Esc too. Inside, every part sits where the old code drew it
//! (CSS px = points), with the old colours; its corners are rounded by DWM as before.
//!
//! API for the other modules:
//! - `themes(win)`, `folder_icons(win)`, `apps(win)`, `update(win)`, `about(win)`, `check_updates(win)`,
//!   `offer_install(win)`: the menus' and the tab strip's commands.
//! - `help(win, k, at)` / `date_picker(win, at)`: a search switch right-clicked (`k`: `chrome`'s toggle index,
//!   6 = Timestamps, which is the date filter), under the button at `at` (window points).
//! - `confirm(win, text).await -> bool`: OK / Cancel (a delete).
//! - `update_pending()` (tracked): an update is on offer (the strip's icon); `watch_updates()` starts the look.
//! - `track(win)`: call once in each Mosaic window's content (lets dialogs find where their owner is).

mod apps;
mod help;
mod icons;
mod themes;
mod update;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use nsh_core::desktop::{WindowAttributes, WindowCloseCause, WindowKind, WindowLevel, WindowPosition, Workspaces};
use nsh_core::element::desktop::{current_window, open_window, window, WindowRef};
use nsh_core::element::ImageSrc;
use nsh_core::prelude::*;

use super::metrics::FONT;
use super::state::{Rect, WinId};
use super::theme::{c, hex, mix, now};

pub(crate) use apps::apps;
#[allow(unused_imports)] // the date filter by its own name (`help(win, 6, at)` is the same)
pub(crate) use help::date_picker;
pub(crate) use help::help;
pub(crate) use icons::folder_icons;
pub(crate) use themes::themes;
pub(crate) use update::{check_updates, watch_updates};
pub(crate) use update::{refresh as refresh_update, update, update_pending};

// ---- the owner windows --------------------------------------------------------------------------------------

thread_local! {
    /// Each Mosaic window's ref (`track`): where it is on screen, for a dialog placed by it.
    static OWNERS: RefCell<HashMap<WinId, WindowRef>> = RefCell::new(HashMap::new());
    /// The dialogs open now, by kind and owner.
    static OPEN: RefCell<HashMap<String, WindowRef>> = RefCell::new(HashMap::new());
}

/// Call while rendering window `win`'s content: dialogs then know where it is. The first window also opens the
/// dialog it was started for, once it is on screen: `--file-windows`, `--icons`, `--switch-help=N` (N from 0,
/// Timestamps last, as `chrome`'s toggles), whose closing closes the window too.
pub(crate) fn track(win: WinId) {
    let me = current_window();
    OWNERS.with(|o| o.borrow_mut().insert(win, me));
    cleanup(move || {
        OWNERS.with(|o| {
            o.borrow_mut().remove(&win);
        })
    });
    thread_local!(static STARTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if STARTED.with(|s| s.replace(true)) {
        return;
    }
    let args: Vec<String> = std::env::args().collect();
    let help_n = args.iter().find_map(|a| a.strip_prefix("--switch-help=").and_then(|n| n.parse::<usize>().ok()));
    let (apps_, icons_) = (args.iter().any(|a| a == "--file-windows"), args.iter().any(|a| a == "--icons"));
    // the look for a newer Mosaic (not from a Save/Open window, nor one opened for a dialog)
    if !super::save::active() && !apps_ && !icons_ {
        watch_updates();
    }
    if !apps_ && !icons_ && help_n.is_none() {
        return;
    }
    spawn(async move {
        // over the window, once that is drawn
        for _ in 0..3 {
            next_frame().await;
        }
        if apps_ {
            apps(win);
        }
        if icons_ {
            folder_icons(win);
        }
        if let Some(n) = help_n {
            // under that switch's button, as a right-click on it opens it; none when the switch has no room to show
            let k = n.min(6);
            if let Some(r) = super::chrome::toggle_ref(win, k) {
                if let Some(m) = r.measure().await {
                    help(win, k, Rect::new(m.page.x.0, m.page.y.0, m.frame.size.width.0, m.frame.size.height.0));
                }
            }
        }
    });
}

/// Window `win`'s content area on screen (points), when known.
fn owner_bounds(win: WinId) -> Option<(Bounds<Points>, Option<nsh_core::desktop::DisplayId>)> {
    let r = OWNERS.with(|o| o.borrow().get(&win).cloned())?;
    let s = untracked(|| r.state())?;
    Some((s.content_bounds, s.display))
}

/// Close window `win` (a dialog opened by itself, `mosaic --file-windows` / `--icons`: its window goes with it).
pub(super) fn close_owner(win: WinId) {
    if let Some(r) = OWNERS.with(|o| o.borrow().get(&win).cloned()) {
        r.close();
    }
}

/// The work area (points) of the display `at` (screen points) is on.
fn work_area(x: f32, y: f32) -> Option<Bounds<Points>> {
    let ds = untracked(nsh_core::element::desktop::displays);
    let inside = |b: &Bounds<Points>| x >= b.origin.x.0 && x < b.origin.x.0 + b.size.width.0 && y >= b.origin.y.0 && y < b.origin.y.0 + b.size.height.0;
    ds.iter().find(|d| inside(&d.bounds)).or_else(|| ds.iter().find(|d| d.primary)).map(|d| d.visible_bounds)
}

// ---- the dialog window --------------------------------------------------------------------------------------

/// Where a dialog opens.
#[derive(Clone, Copy)]
pub(super) enum Place {
    /// Centred over its window (themes, icons, file windows).
    Parent,
    /// In the middle of its window's screen (update).
    Screen,
    /// Its top left corner here, in screen points (a switch's help, under its button).
    At(f32, f32),
}

pub(super) struct Dialog {
    /// One of each kind per window at a time.
    pub kind: &'static str,
    pub owner: WinId,
    pub title: String,
    pub w: f32,
    pub h: f32,
    pub place: Place,
    /// Dragged by the band this tall along its top (its title), as the old `WM_NCHITTEST`.
    pub drag_h: f32,
    /// Open already: brought forward (false: closed and opened again).
    pub keep: bool,
}

/// Close dialog `kind` of window `owner`, if open.
pub(super) fn close_kind(kind: &str, owner: WinId) {
    if let Some(w) = OPEN.with(|o| o.borrow_mut().remove(&format!("{kind}:w{owner}"))) {
        w.close();
    }
}

/// Open dialog `d`. `content` builds what it shows (given the dialog's own window, to close); `closed` runs once it
/// closed, with why (Esc, a click outside, its own `close`).
pub(super) fn open(d: Dialog, closed: impl Fn(WindowCloseCause) + 'static, content: impl Fn(WindowRef) -> AnyElement + 'static) -> Option<WindowRef> {
    let key = format!("{}:w{}", d.kind, d.owner);
    if let Some(w) = OPEN.with(|o| o.borrow().get(&key).cloned()) {
        if d.keep {
            w.focus();
            return Some(w);
        }
        close_kind(d.kind, d.owner);
    }
    thread_local!(static N: std::cell::Cell<u64> = const { std::cell::Cell::new(0) });
    let n = N.with(|n| {
        n.set(n.get() + 1);
        n.get()
    });
    let mut a = WindowAttributes::default();
    a.level = Some(WindowLevel::Normal); // owned: above its window, not above other programs
    a.workspaces = Some(Workspaces::Current);
    a.shadow = Some(true);
    a.close_on_blur = Some(true);
    a.close_on_escape = Some(true);
    a.resizable = Some(false);
    let (pos, display) = match d.place {
        Place::Parent => (WindowPosition::ParentCenter, None),
        Place::Screen => (WindowPosition::Center, owner_bounds(d.owner).and_then(|b| b.1)),
        Place::At(x, y) => (WindowPosition::At(point(px(x), px(y))), None),
    };
    let (drag_h, (w, h)) = (d.drag_h, (d.w, d.h));
    // the theme picker fades in (`native_themes.rs`: 0.16 s); the others just show
    let fade = d.kind == "themes";
    let gone = key.clone();
    let mut win = window()
        .id(format!("{key}:{n}"))
        .kind(WindowKind::Popup)
        .parent(format!("w{}", d.owner))
        .modal(true)
        .title(d.title)
        .default_size(Size::new(Points(w), Points(h)))
        .default_position(pos)
        .attributes(a)
        .on_open_change(move |e| {
            OPEN.with(|o| {
                o.borrow_mut().remove(&gone);
            });
            closed(e.reason);
        })
        .content(move || frame(drag_h, fade, content(current_window())));
    if let Some(dp) = display {
        win = win.display(dp);
    }
    let r = open_window(win)?;
    OPEN.with(|o| o.borrow_mut().insert(key, r.clone()));
    Some(r)
}

/// A dialog's inside: its card, `content`, the band along the top that drags it, and its outline along the rounded
/// edge (`frame`), drawn over everything. `fade`: the window fades in.
fn frame(drag_h: f32, fade: bool, content: AnyElement) -> impl IntoElement {
    let me = element_ref();
    round_corners(me, fade);
    view()
        .size_full()
        .relative()
        .overflow_hidden()
        .bg(c(|t| t.card))
        .element_ref(&me)
        .child(content)
        // over what's there (its title, which would take the press otherwise); a dialog with something to press up
        // there makes its own band (`drag_h` 0) holding it: what a drag region holds stays pressable
        .child(view().absolute().left(px(0.0)).top(px(0.0)).right(px(0.0)).h(px(drag_h)).window_drag(true))
        .child(
            view()
                .absolute()
                .inset(px(0.0))
                .rounded(px(8.0))
                .border(px(1.0))
                .border_color(move || hex(mix(now().line, now().muted, 0.35)))
                .pointer_events(PointerEvents::None),
        )
}

/// The window `el` shows in rounded as Windows 11 rounds a window (DWMWCP_ROUND: the compositor leaves a popup
/// square otherwise), once it exists. With `fade`, it fades in over 0.16 s as the old theme picker did (a layered
/// window's alpha, eased out: `1 - (1 - k)²`); only when it isn't on screen yet, so it never flashes, and always
/// ending fully opaque.
fn round_corners(el: ElementRef, fade: bool) {
    spawn(async move {
        let mut hwnd = None;
        for _ in 0..120 {
            next_frame().await;
            let Some(node) = el.node() else { continue };
            let done = run_on_main_thread(move || {
                use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, IsWindowVisible, SetLayeredWindowAttributes, SetWindowLongPtrW, GWL_EXSTYLE, LWA_ALPHA, WS_EX_LAYERED};
                let b = nsh_platform_windows::element_bounds(node)?;
                let h = b.window.0 as windows_sys::Win32::Foundation::HWND;
                let round: u32 = 2; // DWMWCP_ROUND
                // SAFETY: a 4-byte attribute, the window's style bits and its alpha, on a live top-level window of
                // this thread.
                unsafe {
                    windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute(h, 33, &round as *const u32 as _, 4);
                    if fade && IsWindowVisible(h) == 0 {
                        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
                        if ex & WS_EX_LAYERED as isize == 0 {
                            SetWindowLongPtrW(h, GWL_EXSTYLE, ex | WS_EX_LAYERED as isize);
                        }
                        // layered: drawn only once given an alpha, so in the same breath
                        if SetLayeredWindowAttributes(h, 0, 0, LWA_ALPHA) != 0 {
                            return Some(Some(h as isize));
                        }
                    }
                }
                Some(None)
            })
            .await;
            match done {
                Ok(None) => continue, // not laid out yet
                Ok(Some(h)) => {
                    hwnd = h;
                    break;
                }
                Err(_) => break,
            }
        }
        let Some(h) = hwnd else { return };
        let set = move |a: u8| {
            run_on_main_thread(move || {
                use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindow, SetLayeredWindowAttributes, LWA_ALPHA};
                let h = h as windows_sys::Win32::Foundation::HWND;
                // SAFETY: checked to be a window still; a layered window's alpha.
                unsafe {
                    if IsWindow(h) != 0 {
                        SetLayeredWindowAttributes(h, 0, a, LWA_ALPHA);
                    }
                }
            })
        };
        let born = std::time::Instant::now();
        loop {
            next_frame().await;
            let k = (born.elapsed().as_secs_f64() / 0.16).min(1.0);
            let a = 1.0 - (1.0 - k) * (1.0 - k);
            let _ = set((a * 255.0).round() as u8).await;
            if k >= 1.0 {
                break;
            }
        }
    });
}

// ---- drawing helpers ----------------------------------------------------------------------------------------

/// Text that reads on `c`: near-black on a light colour, white on a dark one (`themes::ink`).
pub(super) fn ink(c: u32) -> u32 {
    let ch = |s: u32| ((c >> s) & 0xff) as f64 / 255.0;
    if 0.2126 * ch(16) + 0.7152 * ch(8) + 0.0722 * ch(0) > 0.55 {
        0x101216
    } else {
        0xffffff
    }
}

/// The CSS `font` of Segoe UI at `size` px, semibold or regular (for measuring).
pub(super) fn font(size: f32, semi: bool) -> String {
    format!("{} {size}px '{FONT}'", if semi { 600 } else { 400 })
}

/// Width of `s` on one line, rounded up as DirectWrite's layout width was (`Gfx::width`).
pub(super) fn tw(s: &str, size: f32, semi: bool) -> f32 {
    measure_text(&font(size, semi), s).0.ceil()
}

/// A line's height in Segoe UI at `size` px (line height 1.4, as the old fonts).
pub(super) fn lh(size: f32) -> f32 {
    (size * 1.4).round()
}

/// One line of Segoe UI at `size` px, cut with "…" (`Gfx::layout` with a one-line format).
pub(super) fn line(s: impl IntoReactive<SharedString>, size: f32, semi: bool) -> Text {
    text(s)
        .font_family(FONT)
        .text_size(px(size))
        .font_weight(if semi { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
        .line_height(nsh_core::LineHeight::Points(Points(lh(size))))
        .whitespace_nowrap()
        .truncate()
}

/// Text wrapped at word ends to its box's width (`Gfx::wrapped`).
pub(super) fn wrapped(s: impl IntoReactive<SharedString>, size: f32, semi: bool) -> Text {
    text(s)
        .font_family(FONT)
        .text_size(px(size))
        .font_weight(if semi { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
        .line_height(nsh_core::LineHeight::Points(Points(lh(size))))
        .whitespace_normal()
}

/// How tall `s` is wrapped to `width` (a greedy word wrap measured as DirectWrite wraps).
pub(super) fn wrapped_h(s: &str, size: f32, semi: bool, width: f32) -> f32 {
    let f = font(size, semi);
    let mut lines = 0;
    for para in s.split('\n') {
        let mut cur = String::new();
        let mut n = 1;
        for word in para.split(' ') {
            let try_ = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
            if !cur.is_empty() && measure_text(&f, &try_).0 > width {
                n += 1;
                cur = word.to_string();
            } else {
                cur = try_;
            }
        }
        lines += n;
    }
    lines as f32 * lh(size)
}

/// An absolutely placed box at (`x`, `y`), `w` × `h`.
pub(super) fn at(x: f32, y: f32, w: f32, h: f32) -> View {
    view().absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h))
}

/// `r` as a box (`at`).
pub(super) fn at_r(r: Rect) -> View {
    at(r.x, r.y, r.w, r.h)
}

/// Text centred in a box (`put_mid`): a box over `r` holding `t` in its middle.
pub(super) fn mid(r: Rect, t: impl IntoElement) -> View {
    at_r(r).flex_row().items_center().justify_center().pointer_events(PointerEvents::None).child(t)
}

/// A colour of the theme, picked by `f` from the theme now (tracked).
pub(super) fn col(f: impl Fn(&crate::theme::Theme) -> u32 + 'static) -> impl Fn() -> Hsla + Clone + 'static {
    let f = Rc::new(f);
    move || hex(f(&now()))
}

/// The primary button: filled with the accent, a shade toward its ink while hovered (`rrect_a(.., ink, 0.12)`);
/// `ready` false: faded (`rrect_a(.., 0.4)`), and nothing on hover.
pub(super) fn accent_button(r: Rect, label: &str, ready: impl Fn() -> bool + Copy + 'static, press: impl Fn() + 'static) -> View {
    let hot = signal(false);
    at_r(r)
        .rounded(px(6.0))
        .flex_row()
        .items_center()
        .justify_center()
        .bg(move || {
            let a = now().accent;
            let c = if hot.get() && ready() { mix(a, ink(a), 0.12) } else { a };
            hex(c).opacity(if ready() { 1.0 } else { 0.4 })
        })
        .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
        .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
        .on_press(move |_: &PressEvent| press())
        .child(line(label.to_string(), 12.0, true).text_color(col(|t| ink(t.accent))))
}

/// A plain button: the card (`hot` colour while hovered), a hairline, its label in the text colour.
pub(super) fn plain_button(r: Rect, label: &str, hot_bg: fn(&crate::theme::Theme) -> u32, press: impl Fn() + 'static) -> View {
    at_r(r)
        .rounded(px(6.0))
        .border(px(1.0))
        .flex_row()
        .items_center()
        .justify_center()
        .bg(c(|t| t.card))
        .border_color(c(|t| t.line))
        .hover(move |s| s.bg(c(hot_bg)))
        .on_press(move |_: &PressEvent| press())
        .child(line(label.to_string(), 12.0, false).text_color(c(|t| t.text)))
}

/// A segment of a segmented control (the three or four share their edges: `edge(i) - 1`): round outer corners,
/// the chosen one drawn last so its accent wins the shared edges.
pub(super) fn segment(r: Rect, first: bool, last: bool, sel: impl Fn() -> bool + Copy + 'static, hot_bg: Option<fn(&crate::theme::Theme) -> u32>) -> View {
    let (a, b) = (if first { 6.0 } else { 0.0 }, if last { 6.0 } else { 0.0 });
    let hot = signal(false);
    at_r(r)
        .rounded_tl(px(a))
        .rounded_bl(px(a))
        .rounded_tr(px(b))
        .rounded_br(px(b))
        .border(px(1.0))
        .z_index(move || sel() as i32)
        .bg(move || {
            let t = now();
            hex(if sel() {
                t.hl
            } else if hot.get() {
                hot_bg.map_or(t.card, |f| f(&t))
            } else {
                t.card
            })
        })
        .border_color(move || hex(if sel() { now().accent } else { now().line }))
        .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
        .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
}

/// The edges of `n` boxes sharing `l..r` (`l + (r - l) * i / n`, in whole px as the old integer math).
pub(super) fn edge(l: f32, r: f32, i: i32, n: i32) -> f32 {
    l + ((r - l) as i32 * i / n) as f32
}

/// The wheel's turn in notches (WHEEL_DELTA units, as the old `WM_MOUSEWHEEL` read it), down positive: NSH gives
/// the system's lines a notch (16 points each).
pub(super) fn notches(e: &WheelEvent) -> f32 {
    let per = {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETWHEELSCROLLLINES};
        let mut n: u32 = 3;
        // SAFETY: a u32 out value, as SPI_GETWHEELSCROLLLINES expects.
        unsafe { SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, &mut n as *mut u32 as _, 0) };
        if n == 0 || n > 100 { 3.0 } else { n as f32 }
    };
    match e.delta {
        WheelDelta::Lines(p) => p.y / per,
        WheelDelta::Points(p) => p.y.0 / (per * 16.0),
    }
}

/// `f` run on one of the shell's threads (`shell_spawn`: COM entered, its helper process), awaited. None when the
/// queue dropped it.
pub(super) async fn shell_job<R: Send + 'static>(f: impl FnOnce() -> Option<R> + Send + 'static) -> Option<R> {
    blocking(move || {
        let (tx, rx) = std::sync::mpsc::channel();
        crate::shell::shell_spawn(Box::new(move |dropped| {
            let _ = tx.send(if dropped { None } else { f() });
        }));
        rx.recv().ok().flatten()
    })
    .await
    .ok()
    .flatten()
}

/// Device pixels a point now.
pub(super) fn ratio() -> f32 {
    untracked(pixel_ratio).max(0.5)
}

/// A PNG drawn `pts` points square: box-filtered to the device pixels it covers (`png_pixels`), shown at that size.
pub(super) fn png_image(png: &[u8], pts: f32) -> Option<ImageSrc> {
    let px_ = crate::support::png_pixels(png, (pts * ratio()).round() as i32)?;
    pic(px_)
}

/// Premultiplied BGRA (the old pictures) as an image whose natural size is in points now.
pub(super) fn pic((px_, w, h): crate::support::Px) -> Option<ImageSrc> {
    if w <= 0 || h <= 0 || px_.len() != (w * h * 4) as usize {
        return None;
    }
    let mut out = px_;
    for p in out.chunks_exact_mut(4) {
        let a = p[3] as u32;
        let un = |c: u8| if a == 0 { 0 } else { (c as u32 * 255 / a).min(255) as u8 };
        let (b, g, r) = (un(p[0]), un(p[1]), un(p[2]));
        (p[0], p[1], p[2]) = (r, g, b);
    }
    let r = ratio();
    Some(ImageSrc::rgba(w as u32, h as u32, out).size(Size::new(Points(w as f32 / r), Points(h as f32 / r))))
}

// ---- canvas shapes (`native_gfx.rs`'s `rrect`, `circle`, `circle_line`, `corners`) ----------------------------

/// A rounded box as the old `rrect`: filled over its whole box, a 1 px border inside its edge.
pub(super) fn rrect(p: Painter, r: Rect, rad: f32, fill: Option<Hsla>, border: Option<Hsla>) -> Painter {
    let mut p = p;
    if let Some(f) = fill {
        p = p.fill_color(f).begin_path().round_rect(bounds(point(px(r.x), px(r.y)), size(px(r.w), px(r.h))), px(rad)).fill();
    }
    if let Some(b) = border {
        let i = bounds(point(px(r.x + 0.5), px(r.y + 0.5)), size(px((r.w - 1.0).max(0.0)), px((r.h - 1.0).max(0.0))));
        p = p.stroke_color(b).line_width(1.0).begin_path().round_rect(i, px((rad - 0.5).max(0.0))).stroke();
    }
    p
}

pub(super) fn circle(p: Painter, x: f32, y: f32, rad: f32, fill: Hsla) -> Painter {
    p.fill_color(fill).begin_path().arc(x, y, rad.max(0.0), 0.0, std::f32::consts::TAU).fill()
}

pub(super) fn circle_line(p: Painter, x: f32, y: f32, rad: f32, c: Hsla, width: f32) -> Painter {
    p.stroke_color(c).line_width(width).begin_path().arc(x, y, rad.max(0.0), 0.0, std::f32::consts::TAU).stroke()
}

/// An open line through `pts`, round-capped (`Canvas::lines`; a check, a cross, a chevron are made of these).
pub(super) fn lines(p: Painter, pts: &[(f32, f32)], c: Hsla, width: f32) -> Painter {
    use nsh_core::canvas::{LineCap, LineJoin};
    let Some(&(x0, y0)) = pts.first() else { return p };
    let mut p = p.stroke_color(c).line_width(width).line_cap(LineCap::Round).line_join(LineJoin::Round).begin_path().move_to(x0, y0);
    for &(x, y) in &pts[1..] {
        p = p.line_to(x, y);
    }
    p.stroke()
}

/// `fut` run on the engine thread for as long as it takes, not ended with whoever started it (a menu that closed).
pub(super) fn detach(fut: impl std::future::Future<Output = ()> + 'static) {
    Owner::detached().run(|| {
        spawn(fut);
    });
}

// ---- message boxes (`native.rs`: `confirm`, `show_about`, `offer_install`) ------------------------------------

/// Windows' own message box over the window the user is in; its answer (IDOK, IDYES...).
async fn message_box(text: String, flags: u32) -> i32 {
    run_on_main_thread(move || {
        use windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW;
        let owner = nsh_platform_windows::presenting_window().map_or(std::ptr::null_mut(), |h| h.0 as _);
        let wz = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        // SAFETY: plain call with NUL-terminated strings that outlive it.
        unsafe { MessageBoxW(owner, wz(&text).as_ptr(), wz("Mosaic").as_ptr(), flags) }
    })
    .await
    .unwrap_or(0)
}

/// OK / Cancel, as the old `confirm` (a question box over the window the user is in): true for OK.
/// Async: `spawn(async move { if dialogs::confirm(win, text).await { … } })`.
pub(crate) async fn confirm(win: WinId, text: impl Into<String>) -> bool {
    let _ = win;
    use windows_sys::Win32::UI::WindowsAndMessaging::{IDOK, MB_ICONQUESTION, MB_OKCANCEL};
    message_box(text.into(), MB_OKCANCEL | MB_ICONQUESTION).await == IDOK
}

/// OK / Cancel with a warning's sound and icon (the Save window's "replace it?"): true for OK.
pub(crate) async fn confirm_warning(win: WinId, text: impl Into<String>) -> bool {
    let _ = win;
    use windows_sys::Win32::UI::WindowsAndMessaging::{IDOK, MB_ICONWARNING, MB_OKCANCEL};
    message_box(text.into(), MB_OKCANCEL | MB_ICONWARNING).await == IDOK
}

/// Something in the way (a warning, with Windows' own sound): `say` of the Save window.
pub(crate) async fn warn(text: impl Into<String>) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK};
    message_box(text.into(), MB_OK | MB_ICONWARNING).await;
}

/// A plain notice (update checks' answers).
async fn inform(text: String) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK};
    message_box(text, MB_OK | MB_ICONINFORMATION).await;
}

/// Help > About: just the version, like any small utility's about box (`show_about`).
pub(crate) fn about(win: WinId) {
    let _ = win;
    let text = format!("Mosaic {}\n\nA fast native file search.", env!("CARGO_PKG_VERSION"));
    detach(inform(text));
}

/// The index service isn't there: offered (one admin prompt), as the old `offer_install`. Once installed, the
/// focused pane of `win` searches again (the backend is detected again by `search`).
pub(crate) fn offer_install(win: WinId) {
    detach(async move {
        use windows_sys::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONINFORMATION, MB_YESNO};
        let text = "Reading the file table needs the background index service (one admin prompt).\n\nInstall it now?";
        if message_box(text.into(), MB_YESNO | MB_ICONINFORMATION).await != IDYES {
            return;
        }
        let _ok = blocking(|| {
            let ok = crate::infrastructure::elevation::run_elevated("--svc-setup").is_ok();
            std::thread::sleep(std::time::Duration::from_millis(1500));
            ok
        })
        .await;
        // `WM_INSTALLED`: search again
        if let Some(p) = super::state::focus_untracked(win) {
            super::search::run(p, 0, true);
        }
    });
}
