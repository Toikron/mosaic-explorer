//! View > Icons…: what a tile shows for a folder holding one kind of file (that kind's Windows folder, what's
//! inside, or both), whose folders they are (Windows 11's, Windows 10's, or Windows 10's with Windows 11's coloured
//! special folders), and which arrow marks a shortcut, how big (`native_icons.rs`). Saved and shown at once.

use std::rc::Rc;
use std::sync::atomic::Ordering;

use nsh_core::element::ImageSrc;
use nsh_core::prelude::*;

use super::super::state::{self, Rect, WinId};
use super::super::theme::{c, hex, now};
use super::{accent_button, at, at_r, col, line, lh, mid, open, png_image, segment, tw, wrapped, wrapped_h, Dialog, Place};
use crate::i18n::t;
use crate::support::{Px, ARROWS};

const SAMPLE: &[u8] = include_bytes!("../../../icons/sample-photo.png");

// the layout, in points from the top: the folders' two sections, each a heading, three choices (each showing a
// folder of pictures that way) and what the chosen one does,
// then the arrows (a size slider beside their heading), each a swatch with its name, five to a row
const WIDTH: f32 = 520.0;
const PAD: f32 = 24.0;
const SEG_H: f32 = 104.0;
const PREVIEW: f32 = 64.0;
const SECTION: [f32; 3] = [70.0, 266.0, 462.0];
const SWATCH: f32 = 70.0;
const PER_ROW: usize = 5;
const ARROW: f32 = 32.0;
const FOOT_TOP: f32 = SECTION[2] + 26.0 + 2.0 * SWATCH + 8.0 + 34.0;
const HEIGHT: f32 = FOOT_TOP + 34.0 + PAD;
/// The arrow's sizes, in % of Windows' own (`native.rs` `ARROW_SIZES`).
const SIZES: (u8, u8) = (50, 200);

// per section: heading, then (label, what it does) for each value; an empty label is said the same in every
// language (`STYLES`)
const TEXT: [(&str, [(&str, &str); 3]); 2] = [
    ("icons.folders", [("icons.type", "icons.type_hint"), ("icons.contents", "icons.contents_hint"), ("icons.both", "icons.both_hint")]),
    ("icons.style", [("", ""); 3]),
];
const STYLES: [&str; 3] = ["Windows 11", "Windows 10", "Windows 10 + 11"];
// (key, or a name said the same in every language)
const ARROW_NAMES: [(&str, &str); 10] = [
    ("", "Windows 11"),
    ("icons.arrow_dark", ""),
    ("icons.arrow_classic", ""),
    ("icons.arrow_plain", ""),
    ("icons.arrow_badge", ""),
    ("icons.arrow_box", ""),
    ("icons.arrow_chain", ""),
    ("icons.arrow_corner", ""),
    ("", "macOS"),
    ("", "Windows 95"),
];

/// The three choices: folder_icons, folder_style, link_arrow (tracked).
fn val(k: usize) -> u8 {
    state::store().with(|s| match k {
        0 => s.prefs.folder_icons,
        1 => s.prefs.folder_style,
        _ => s.prefs.link_arrow,
    })
}

fn size_now() -> u8 {
    state::store().with(|s| s.prefs.link_size)
}

/// Choice `i` of section `k` (the three share their edges).
fn seg(k: usize, i: u8) -> Rect {
    let (l, r) = (PAD, WIDTH - PAD);
    let i = i as i32;
    let x = super::edge(l, r, i, 3) - (i > 0) as i32 as f32;
    Rect::new(x, SECTION[k] + 26.0, super::edge(l, r, i + 1, 3) - x, SEG_H)
}

/// Arrow `i`'s swatch.
fn swatch(i: u8) -> Rect {
    let (l, r) = (PAD, WIDTH - PAD);
    let (col, row) = ((i as usize % PER_ROW) as i32, (i as usize / PER_ROW) as i32);
    let edge = |i: i32| l + ((r - l + 8.0) as i32 * i / PER_ROW as i32) as f32;
    let top = SECTION[2] + 26.0 + row as f32 * (SWATCH + 8.0);
    Rect::new(edge(col), top, edge(col + 1) - 8.0 - edge(col), SWATCH)
}

/// The size slider's track (as tall as its row, for the mouse), right of the arrows' heading after "Size".
fn track() -> Rect {
    let (mid, r) = (WIDTH / 2.0, WIDTH - PAD);
    let cy = SECTION[2] + (lh(12.0) / 2.0).trunc();
    let left = mid + tw(t("icons.arrow_size"), 12.0, false) + 16.0;
    Rect::ltrb(left, cy - 14.0, r - 52.0, cy + 14.0)
}

/// Where the knob stands for size `v` (whole points, as the old integer math).
fn knob_x(tr: Rect, v: u8) -> f32 {
    tr.x + ((tr.w as i32) * (v as i32 - SIZES.0 as i32) / (SIZES.1 as i32 - SIZES.0 as i32)) as f32
}

/// The arrow's size: shown at once; saved when `save` (the choice is final: the knob let go, a key).
fn resize(v: u8, save: bool) {
    let v = v.clamp(SIZES.0, SIZES.1);
    if v != untracked(size_now) {
        state::update_prefs(|p| p.link_size = v);
        super::super::icons::bump(); // the arrows drawn again (`arrow_changed`)
    }
    if save {
        super::super::save();
    }
}

/// A choice made: saved, and every picture made again (only the arrows, for an arrow).
fn act(k: usize, v: u8, previews: Signal<Option<Vec<Option<ImageSrc>>>>) {
    if untracked(|| val(k)) == v {
        return;
    }
    state::update_prefs(|p| match k {
        0 => p.folder_icons = v,
        1 => p.folder_style = v,
        _ => p.link_arrow = v,
    });
    if k < 2 {
        crate::folders10::STYLE.store(untracked(|| val(1)), Ordering::Relaxed); // read by the shell helpers' threads
        super::super::icons::forget();
        super::super::side::reload_icons(); // the sidebar's folders too (`icons_changed`)
    } else {
        super::super::icons::bump(); // the arrows drawn again (`arrow_changed`)
    }
    super::super::save();
    if k == 1 {
        ask_previews(previews); // the folders' choices drawn in the new style
    }
}

/// A folder of pictures as Type (Pictures' own folder), Contents (a plain folder showing a photo inside) and Both
/// (Pictures' folder holding it) show it in the folder style chosen, then as each style shows it, made on a shell
/// thread.
fn ask_previews(previews: Signal<Option<Vec<Option<ImageSrc>>>>) {
    let size = (PREVIEW * super::ratio()).round() as i32;
    spawn(async move {
        let got = super::shell_job(move || Some(previews_now(size))).await;
        if let Some(p) = got {
            previews.set(Some(p.into_iter().map(|p| p.and_then(super::pic)).collect()));
        }
    });
}

/// Pictures' folder (FOLDERID_Pictures).
fn pictures_dir() -> Option<String> {
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, FOLDERID_Pictures, KF_FLAG_DEFAULT};
    // SAFETY: the returned string is read, then freed with CoTaskMemFree as the API asks.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Pictures, KF_FLAG_DEFAULT, windows::Win32::Foundation::HANDLE::default()).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
        s
    }
}

/// `previews`' pictures (`size` px), on a shell thread.
fn previews_now(size: i32) -> Vec<Option<Px>> {
    use crate::support::{fold_in, png_pixels, shrink};
    use crate::shell::{thumbnail, windows_thumbnail};
    let big = 256; // drawn large, made small as a whole: smooth edges
    let style = crate::folders10::STYLE.load(Ordering::Relaxed);
    let png = |b: Option<Vec<u8>>| b.and_then(|b| png_pixels(&b, big));
    let windows = |p: &str| png(windows_thumbnail(p, big, true));
    let ours = |s: u8| png(crate::folders10::preview(s, big, SAMPLE));
    let pictures = pictures_dir();
    let (win_kind, plain) = (pictures.as_deref().and_then(windows), windows(&std::env::temp_dir().to_string_lossy()));
    let inside = |f: &Option<Px>| f.as_ref().and_then(|f| fold_in(f, SAMPLE, false));
    let win_contents = inside(&plain).or(plain);
    // Windows 10's: Pictures' own folder as that style draws it; Both, that folder holding the photo
    let [kind, contents, both] = if style == 0 {
        [win_kind.clone(), win_contents.clone(), inside(&win_kind).or(win_kind)]
    } else {
        [pictures.and_then(|d| png(thumbnail(&d, big, true))), ours(1), png(crate::folders10::preview_both(style, big, SAMPLE))]
    };
    [kind, contents, both, win_contents, ours(1), ours(2)].into_iter().map(|p| p.map(|p| shrink(p, size))).collect()
}

/// The dialog over window `win` (which waits until it closes).
pub(crate) fn folder_icons(win: WinId) {
    open(
        Dialog { kind: "icons", owner: win, title: t("icons.title").to_string(), w: WIDTH, h: HEIGHT, place: Place::Parent, drag_h: 50.0, keep: true },
        move |_| {
            // opened by itself (`mosaic --icons`): its window goes with it
            if std::env::args().any(|a| a == "--icons") {
                super::close_owner(win);
            }
        },
        move |me| {
            let previews = signal(None);
            ask_previews(previews);
            let close = Rc::new(move || me.close());
            body(previews, close)
        },
    );
}

fn body(previews: Signal<Option<Vec<Option<ImageSrc>>>>, close: Rc<dyn Fn()>) -> AnyElement {
    {
        let c = close.clone();
        on_key("enter", move |_| c());
        on_key("left", move |_| resize(untracked(size_now).saturating_sub(10), true));
        on_key("right", move |_| resize(untracked(size_now).saturating_add(10), true));
    }
    let (l, r) = (PAD, WIDTH - PAD);
    let mut v = view().absolute().inset(px(0.0));
    v = v.child(at(l, 22.0, r - l, lh(17.0)).child(line(t("icons.title"), 17.0, true).text_color(col(|t| t.text))));
    for (k, (head, choices)) in TEXT.iter().enumerate() {
        v = v.child(at(l, SECTION[k], WIDTH - l, lh(12.0)).child(line(t(head), 12.0, true).text_color(col(|t| t.text))));
        for (i, (label, _)) in choices.iter().enumerate() {
            let i = i as u8;
            let rc = seg(k, i);
            let sel = move || val(k) == i;
            let hot = signal(false);
            v = v.child(
                segment(rc, i == 0, i == 2, sel, Some(|t| t.row))
                    .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
                    .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
                    .on_press(move |_: &PressEvent| act(k, i, previews)),
            );
            // the folder that way, over its name
            let n = k * 3 + i as usize;
            v = v.child(
                at(rc.x + ((rc.w - PREVIEW) / 2.0).trunc(), rc.y + 8.0, PREVIEW, PREVIEW)
                    .z_index(2)
                    .pointer_events(PointerEvents::None)
                    .child(dynamic(move || previews.with(|p| p.as_ref().and_then(|p| p.get(n).cloned().flatten())).map(|src| image(src).w(px(PREVIEW)).h(px(PREVIEW))))),
            );
            let row = Rect { y: rc.bottom() - 30.0, h: 30.0, ..rc };
            let label = if label.is_empty() { STYLES[i as usize] } else { t(label) };
            v = v.child(mid(row, dynamic(move || line(label, 12.0, sel()).text_color(move || hex(if sel() { now().accent } else if hot.get() { now().text } else { now().muted })))).z_index(2));
        }
        if !choices[0].1.is_empty() {
            let hints: Vec<&'static str> = choices.iter().map(|c| t(c.1)).collect();
            let hint = move || hints[val(k).min(2) as usize];
            v = v.child(at(l, SECTION[k] + 26.0 + SEG_H + 10.0, r - l, 2.0 * lh(12.0)).overflow_hidden().child(wrapped(hint, 12.0, false).text_color(col(|t| t.muted))));
        }
    }
    v = v.child(at(l, SECTION[2], WIDTH / 2.0 - l, lh(12.0)).child(line(t("icons.arrow"), 12.0, true).text_color(col(|t| t.text))));
    // Size: a track, filled up to the knob, a tick at Windows' own size, the value
    let tr = track();
    v = v.child(at(WIDTH / 2.0, tr.y + ((tr.h - lh(12.0)) / 2.0).trunc(), tr.x - WIDTH / 2.0, lh(12.0)).child(line(t("icons.arrow_size"), 12.0, false).text_color(col(|t| t.muted))));
    let sliding = signal(false);
    let hot = signal(false);
    let grab_x = signal(0.0f32);
    let slide = move |x: f32| {
        let f = ((x - tr.x) / tr.w.max(1.0)).clamp(0.0, 1.0);
        let (a, b) = (SIZES.0 as f32, SIZES.1 as f32);
        resize((((a + f * (b - a)) / 10.0).round() as u8).saturating_mul(10), false);
    };
    v = v.child(
        at(0.0, 0.0, WIDTH, HEIGHT)
            .pointer_events(PointerEvents::None)
            .child(
                canvas(move || {
                    let t = now();
                    let cy = tr.y + tr.h / 2.0;
                    let kx = knob_x(tr, size_now());
                    let bar = 2.0;
                    let mut p = super::rrect(Painter::new(), Rect::ltrb(tr.x, cy - bar, tr.right(), cy + bar), bar, Some(hex(t.line)), None);
                    p = super::rrect(p, Rect::ltrb(tr.x, cy - bar, kx, cy + bar), bar, Some(hex(t.accent)), None);
                    let tick = knob_x(tr, 100);
                    p = p.fill_color(hex(t.muted)).fill_rect(tick, cy + 5.0, 1.0, 4.0);
                    let big = hot.get() || sliding.get();
                    p = super::circle(p, kx, cy, if big { 9.0 } else { 8.0 }, hex(t.accent));
                    super::circle(p, kx, cy, 3.5, hex(t.card))
                })
                .absolute()
                .inset(px(0.0)),
            ),
    );
    v = v.child(
        at_r(tr)
            .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
            .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
            .claim_touches(TouchClaim::on_start().ask(|r: &ClaimRequest| r.claim()))
            .keep_touches(true)
            .on_responder_grant(move |e: &ResponderEvent| {
                sliding.set(true);
                grab_x.set(tr.x + e.location.x.0);
                slide(tr.x + e.location.x.0);
            })
            .on_responder_move(move |e: &ResponderEvent| slide(grab_x.get_untracked() + e.gesture.delta.x.0))
            .on_responder_release(move |_: &ResponderEvent| {
                sliding.set(false);
                resize(untracked(size_now), true);
            })
            .on_responder_terminate(move |_: &ResponderEvent| {
                sliding.set(false);
                resize(untracked(size_now), true);
            }),
    );
    let val_r = Rect::ltrb(tr.right() + 8.0, tr.y, r, tr.bottom());
    v = v.child(mid(val_r, line(move || format!("{}%", size_now()), 12.0, false).text_color(col(|t| t.text))));
    for (i, name) in ARROW_NAMES.iter().enumerate() {
        let i = i as u8;
        let rc = swatch(i);
        let sel = move || val(2) == i;
        let hot = signal(false);
        let pic = png_image(ARROWS[i as usize], ARROW);
        let label = if name.0.is_empty() { name.1 } else { t(name.0) };
        let row = Rect::ltrb(rc.x, rc.y + 10.0 + ARROW + 4.0, rc.right(), rc.bottom() - 4.0);
        v = v.child(
            at_r(rc)
                .rounded(px(6.0))
                .border(px(1.0))
                .bg(move || hex(if sel() { now().hl } else if hot.get() { now().row } else { now().card }))
                .border_color(move || hex(if sel() { now().accent } else { now().line }))
                .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
                .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
                .on_press(move |_: &PressEvent| act(2, i, previews)),
        );
        if let Some(src) = pic {
            v = v.child(at(rc.x + ((rc.w - ARROW) / 2.0).trunc(), rc.y + 10.0, ARROW, ARROW).pointer_events(PointerEvents::None).child(image(src).w(px(ARROW)).h(px(ARROW))));
        }
        v = v.child(mid(row, dynamic(move || line(label, 12.0, sel()).text_color(move || hex(if sel() { now().accent } else { now().muted })))));
    }
    // footer: a rule, where it shows, Done
    let done_w = (tw(t("apps.done"), 12.0, true) + 32.0).max(104.0);
    let done = Rect::new(r - done_w, FOOT_TOP, done_w, 34.0);
    v = v.child(at(0.0, done.y - 18.0, WIDTH, 1.0).bg(c(|t| t.line)));
    let tip_w = done.x - 16.0 - l;
    let tip_h = wrapped_h(t("icons.grid"), 12.0, false, tip_w).min(2.0 * lh(12.0));
    v = v.child(at(l, ((done.y + done.bottom() - tip_h) / 2.0).trunc(), tip_w, tip_h).overflow_hidden().child(wrapped(t("icons.grid"), 12.0, false).text_color(col(|t| t.muted))));
    let c2 = close.clone();
    v = v.child(accent_button(done, t("apps.done"), || true, move || c2()));
    v.into_element()
}
