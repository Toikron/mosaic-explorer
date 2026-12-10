//! The theme as a signal: every colour binding reads it, so a theme change (and its 0.22 s cross-fade,
//! as `native.rs`'s `fade_to`) repaints exactly what shows it.

use std::sync::RwLock;
use std::time::Instant;

use nsh_core::prelude::*;

use crate::theme::Theme;

static START: RwLock<Option<(String, Theme)>> = RwLock::new(None);
const FADE_S: f64 = 0.22;

/// The colours on screen now (mid-fade: the mix).
#[derive(Clone, Copy, PartialEq)]
struct Palette(Theme);
impl Default for Palette {
    fn default() -> Self {
        Palette(START.read().unwrap().as_ref().map_or(crate::theme::THEMES[0].2, |s| s.1))
    }
}

/// The theme's name, as saved in the settings ("default": Midnight).
#[derive(Clone, PartialEq, Default)]
struct Name(String);

/// Before the window: the saved theme.
pub(super) fn preset(name: &str) {
    *START.write().unwrap() = Some((name.to_string(), Theme::by_name(name)));
}

/// The theme's saved name (untracked).
pub(crate) fn name() -> String {
    global::<Name>().with_untracked(|n| n.0.clone())
}

/// Made once per surface, from `preset`.
pub(super) fn install() {
    let name = START.read().unwrap().as_ref().map(|s| s.0.clone()).unwrap_or_default();
    global::<Name>().set(Name(name));
}

/// The colours now (tracked where read).
pub(super) fn now() -> Theme {
    global::<Palette>().get().0
}

/// A colour of the theme, as a binding: `.bg(c(|t| t.card))`.
pub(super) fn c(f: fn(&Theme) -> u32) -> impl Fn() -> Hsla + Clone + 'static {
    move || hex(f(&now()))
}

pub(super) fn hex(c: u32) -> Hsla {
    rgb(c).into()
}

/// `a` mixed toward `b` by `k` (0..1), as the old `mix` helper.
#[allow(dead_code)]
pub(super) fn mix(a: u32, b: u32, k: f64) -> u32 {
    let ch = |s: u32| {
        let (x, y) = (((a >> s) & 0xff) as f64, ((b >> s) & 0xff) as f64);
        ((x + (y - x) * k).round() as u32) << s
    };
    ch(16) | ch(8) | ch(0)
}

/// Switch to `name` with the cross-fade.
#[allow(dead_code)]
pub(super) fn fade_to(name: &str) {
    let from = now();
    let to = Theme::by_name(name);
    global::<Name>().set(Name(name.to_string()));
    let t0 = Instant::now();
    spawn(async move {
        loop {
            let k = (t0.elapsed().as_secs_f64() / FADE_S).min(1.0);
            global::<Palette>().set(Palette(from.mix(&to, k * k * (3.0 - 2.0 * k))));
            if k >= 1.0 {
                break;
            }
            next_frame().await;
        }
    });
}

/// The title bar in the theme's colours, as `apply_titlebar` (DWM: dark mode, caption = the window's
/// background, caption text). NSH owns the window; these attributes only colour its caption. Runs again
/// whenever the colours change.
pub(super) fn follow_titlebar() {
    effect(move || {
        let t = now();
        spawn(async move {
            // the window shows after the first frame: until then there is none to colour
            for _ in 0..240 {
                let done = run_on_main_thread(move || {
                    let Some(h) = nsh_platform_windows::presenting_window() else { return false };
                    paint_caption(h.0 as _, t);
                    true
                })
                .await;
                if done.unwrap_or(true) {
                    break;
                }
                next_frame().await;
            }
        });
    });
}

fn paint_caption(h: windows_sys::Win32::Foundation::HWND, t: Theme) {
    use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
    let gdi = |c: u32| ((c & 0xff) << 16) | (c & 0xff00) | ((c >> 16) & 0xff);
    let dark: i32 = t.dark as i32;
    let (caption, text) = (gdi(t.bg), gdi(t.text));
    // SAFETY: plain attribute writes on a live top-level window, each value a 4-byte int.
    unsafe {
        DwmSetWindowAttribute(h, 20, &dark as *const _ as _, 4); // DWMWA_USE_IMMERSIVE_DARK_MODE
        DwmSetWindowAttribute(h, 35, &caption as *const _ as _, 4); // DWMWA_CAPTION_COLOR
        DwmSetWindowAttribute(h, 36, &text as *const _ as _, 4); // DWMWA_TEXT_COLOR
    }
}
