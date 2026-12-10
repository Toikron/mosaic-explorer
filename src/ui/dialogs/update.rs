//! The window an update icon in the tab strip opens (`native_update.rs`): what's new in the release, and what to do
//! about it: update now, be reminded later (after a time to pick), skip this version, never check, or read it on
//! GitHub. Also Help > Check for updates (`check_updates`) and the look every few hours behind the strip's icon.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use nsh_core::element::ImageSrc;
use nsh_core::prelude::*;

use super::super::state::{Rect, WinId};
use super::super::theme::{c, hex, mix, now};
use super::{at, at_r, col, ink, lh, line, mid, open, wrapped, wrapped_h, Dialog, Place};
use crate::i18n::t;
use crate::update::{self, Info, Progress, GREEN, REMIND};

const PAD: f32 = 20.0;
const WIDTH: f32 = 520.0;
const NOTES_H: f32 = 250.0;
const ROW_H: f32 = 42.0;

#[derive(Clone, Copy, PartialEq)]
enum Hot {
    Now,
    Remind,
    Skip,
    Never,
    Page,
}
const ROWS: [Hot; 5] = [Hot::Now, Hot::Remind, Hot::Skip, Hot::Never, Hot::Page];

// ---- the strip's icon ---------------------------------------------------------------------------------------

/// A release is on offer (`update::pending`), as last looked.
#[derive(Clone, Copy, Default, PartialEq)]
struct Pending(bool);

/// The icon brought up to date with `update::pending` now (Help > Auto updates turned off: it goes at once).
pub(crate) fn refresh() {
    let now_on = update::pending().is_some();
    let g = global::<Pending>();
    if g.get_untracked().0 != now_on {
        g.set(Pending(now_on));
    }
}

/// An update is on offer: the tab strip shows its icon (tracked). The first call starts the look.
pub(crate) fn update_pending() -> bool {
    watch_updates();
    global::<Pending>().get().0
}

/// Look at once and then every few hours (`update::start`), the strip's icon following the answer. Once.
pub(crate) fn watch_updates() {
    thread_local!(static ON: Cell<bool> = const { Cell::new(false) });
    if ON.with(|o| o.replace(true)) {
        return;
    }
    update::start(0, 0); // nothing posted: the answer is read here
    super::detach(async move {
        loop {
            refresh();
            timer(Duration::from_secs(5)).await;
        }
    });
}

/// Help > Check for updates: looks now (and turns checking back on); the answer as the old `WM_UPDATE`: the update
/// window, or a box saying this is the newest, or that GitHub couldn't be reached.
pub(crate) fn check_updates(win: WinId) {
    update::set_prefs(|p| {
        p.check = true;
        p.skip.clear();
        p.snooze_until = 0;
    });
    super::detach(async move {
        let found = blocking(update::check).await;
        refresh();
        match found {
            Ok(update::Found::Newer) => update(win),
            Ok(update::Found::Current) => super::inform(t("update.current").replace("{v}", &update::current())).await,
            _ => super::inform(t("update.unreachable").to_string()).await,
        }
    });
}

// ---- the window ---------------------------------------------------------------------------------------------

/// Where the parts start: the "you have" line, "What's new", its box, the options; and the window's height.
struct Lay {
    sub: f32,
    label: f32,
    notes: f32,
    opts: f32,
    height: f32,
}

fn lay() -> Lay {
    let sub = 18.0 + lh(17.0) + 2.0;
    let label = sub + lh(12.0) + 18.0;
    let notes = label + lh(17.0) + 6.0;
    let opts = notes + NOTES_H + 14.0;
    Lay { sub, label, notes, opts, height: opts + 5.0 * (ROW_H + 2.0) + (PAD - 6.0) }
}

fn notes_box() -> Rect {
    Rect::new(PAD, lay().notes, WIDTH - 2.0 * PAD, NOTES_H)
}

fn row(i: usize) -> Rect {
    Rect::new(PAD - 6.0, lay().opts + i as f32 * (ROW_H + 2.0), WIDTH - 2.0 * PAD + 12.0, ROW_H)
}

/// The ‹ and › around the reminder's time, and the time between them (in the Remind row's coordinates).
fn stepper(r: Rect) -> (Rect, Rect, Rect) {
    let (s, wd) = (26.0, 86.0);
    let right = r.w - 10.0;
    let y = (r.h / 2.0).trunc() - s / 2.0;
    (Rect::new(right - 2.0 * s - wd, y, s, s), Rect::new(right - s - wd, y, wd, s), Rect::new(right - s, y, s, s))
}

/// The notes as items: (is it a bullet, its text).
fn items(info: &Info) -> Vec<(bool, String)> {
    let n = if info.notes.is_empty() { t("update.no_notes").to_string() } else { info.notes.clone() };
    n.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| match l.strip_prefix("• ") {
            Some(r) => (true, r.to_string()),
            None => (false, l.to_string()),
        })
        .collect()
}

fn open_url(url: &str) {
    if !url.starts_with("https://") {
        return;
    }
    let url = url.to_string();
    let _ = run_on_main_thread(move || {
        let wz = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        // SAFETY: plain call with NUL-terminated strings that outlive it.
        unsafe { windows_sys::Win32::UI::Shell::ShellExecuteW(std::ptr::null_mut(), wz("open").as_ptr(), wz(&url).as_ptr(), std::ptr::null(), std::ptr::null(), 1) };
    });
}

/// The GitHub mark (icons/github.png, white on clear) tinted `c`, 18 points square.
fn github_mark(c: u32) -> Option<ImageSrc> {
    let mut r = png::Decoder::new(&include_bytes!("../../../icons/github.png")[..]).read_info().ok()?;
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    let (cr, cg, cb) = (((c >> 16) & 0xff) as u8, ((c >> 8) & 0xff) as u8, (c & 0xff) as u8);
    let px: Vec<u8> = buf[..(info.width * info.height * 4) as usize].chunks_exact(4).flat_map(|p| [cr, cg, cb, p[3]]).collect();
    Some(ImageSrc::rgba(info.width, info.height, px).size(Size::new(Points(18.0), Points(18.0))))
}

/// The update window, in the middle of window `win`'s screen, for the release on offer.
pub(crate) fn update(win: WinId) {
    let Some(info) = update::pending() else { return };
    let l = lay();
    let info = Rc::new(info);
    open(
        Dialog { kind: "update", owner: win, title: "Mosaic".into(), w: WIDTH, h: l.height, place: Place::Screen, drag_h: l.sub + lh(12.0), keep: false },
        |_| {},
        move |me| {
            let close = Rc::new(move || {
                me.close();
            });
            body(info.clone(), close)
        },
    );
}

/// Do `h`; true when that leaves nothing more to decide (the window goes, and the strip loses its icon).
fn act(h: Hot, info: &Info, remind: usize) -> bool {
    match h {
        Hot::Now => {
            if info.installer.is_empty() {
                open_url(&info.page);
                false
            } else {
                update::reset();
                update::install(info);
                true // it carries on by itself: the installer's own window follows
            }
        }
        Hot::Remind => {
            update::remind_in(REMIND[remind].0);
            true
        }
        Hot::Skip => {
            update::skip(&info.version);
            true
        }
        Hot::Never => {
            update::set_prefs(|p| p.check = false);
            true
        }
        Hot::Page => {
            open_url(&info.page);
            false
        }
    }
}

fn body(info: Rc<Info>, close: Rc<dyn Fn()>) -> AnyElement {
    let lay = lay();
    let remind = signal(update::prefs().remind.min(REMIND.len() - 1));
    let scroll = signal(0.0f32);
    // the download's progress, looked at every 300 ms while it runs
    let progress = signal(update::progress());
    spawn(async move {
        loop {
            timer(Duration::from_millis(300)).await;
            let p = update::progress();
            if p != progress.get_untracked() {
                progress.set(p);
            }
        }
    });
    let finish = {
        let close = close.clone();
        Rc::new(move || {
            close();
            refresh();
        })
    };
    let run = {
        let (info, finish) = (info.clone(), finish.clone());
        Rc::new(move |h: Hot| {
            if act(h, &info, remind.get_untracked()) {
                finish();
            } else {
                progress.set(update::progress());
            }
        })
    };
    {
        let run = run.clone();
        on_key("enter", move |_| run(Hot::Now));
    }
    let l = PAD;
    // the notes, laid out: each item's text width, its height, its indent
    let nb = notes_box();
    let laid: Vec<(bool, String, f32, f32)> = items(&info)
        .into_iter()
        .map(|(b, s)| {
            let indent = if b { 20.0 } else { 0.0 };
            let inner = nb.w - 40.0 - indent;
            let h = wrapped_h(&s, 14.0, !b, inner);
            (b, s, indent, h)
        })
        .collect();
    let notes_h: f32 = laid.iter().map(|x| x.3 + 8.0).sum();
    let max = (notes_h + 20.0 - NOTES_H).max(0.0);
    let mut v = view().absolute().inset(px(0.0)).on_wheel(move |e: &WheelEvent| scroll.set((scroll.get_untracked() + (super::notches(e) * 3.0 * lh(12.0)).trunc()).clamp(0.0, max)));
    // title: the download mark in green, the version on offer, and what's running
    let d = 30.0;
    let (bx, by) = (l + d / 2.0, 18.0 + ((lh(17.0) + lh(12.0) + 2.0) / 2.0).trunc());
    v = v.child(canvas(move || icon(Painter::new(), Hot::Now, bx, by, GREEN)).absolute().inset(px(0.0)).pointer_events(PointerEvents::None));
    let tx = l + d + 10.0;
    v = v.child(at(tx, 18.0, WIDTH - tx, lh(17.0)).child(line(t("update.title").replace("{v}", &info.version), 17.0, true).text_color(col(|t| t.text))));
    let mut have = t("update.have").replace("{c}", &update::current());
    if !info.date.is_empty() {
        have = format!("{have} · {}", t("update.released").replace("{d}", &info.date));
    }
    v = v.child(at(tx, lay.sub, WIDTH - tx, lh(12.0)).child(line(have, 12.0, false).text_color(col(|t| t.muted))));
    // what's new: each change on its own, a green dot before it
    v = v.child(at(l, lay.label, WIDTH - l, lh(17.0)).child(line(t("update.whats_new"), 17.0, true).text_color(col(|t| t.text))));
    v = v.child(at_r(nb).rounded(px(8.0)).border(px(1.0)).bg(c(|t| t.row)).border_color(c(|t| t.line)));
    let mut inner = view().absolute().left(px(-1.0)).top(px(-1.0)).w(px(nb.w)).h(px(notes_h + 24.0)).translate_y(move || px(-scroll.get()));
    let mut y = 12.0;
    for (b, s, indent, h) in laid {
        let x = 18.0;
        if b {
            inner = inner.child(at(x + 5.0 - 3.0, y + (lh(14.0) / 2.0).trunc() - 3.0, 6.0, 6.0).rounded(px(3.0)).bg(hex(GREEN)));
        }
        inner = inner.child(at(x + indent, y, nb.w - 40.0 - indent, h).child(wrapped(s, 14.0, !b).text_color(col(|t| t.text))));
        y += h + 8.0;
    }
    v = v.child(at(nb.x + 1.0, nb.y + 1.0, nb.w - 2.0, nb.h - 2.0).overflow_hidden().child(inner));
    if max > 0.0 {
        // a thin bar at the right edge: where the text is
        v = v.child(
            canvas(move || {
                let (track, total) = (nb.h - 12.0, max + NOTES_H);
                let (len, off) = (track * NOTES_H / total, track * scroll.get() / total);
                let x = nb.right() - 8.0;
                let (t0, t1) = ((nb.y + 6.0 + off).trunc(), (nb.y + 6.0 + off + len).trunc());
                super::rrect(Painter::new(), Rect::new(x, t0, 3.0, t1 - t0), 1.5, Some(hex(now().muted)), None)
            })
            .absolute()
            .inset(px(0.0))
            .pointer_events(PointerEvents::None),
        );
    }
    // the options
    for (i, &h) in ROWS.iter().enumerate() {
        v = v.child(option(i, h, remind, progress, run.clone()));
    }
    v.into_element()
}

/// Option `h`, row `i`: its icon, its name (Update now says how the download goes), for Remind the time to pick.
fn option(i: usize, h: Hot, remind: Signal<usize>, progress: Signal<Progress>, run: Rc<dyn Fn(Hot)>) -> View {
    let rc = row(i);
    let hot = signal(false);
    let primary = h == Hot::Now;
    let (cx, cy) = (26.0, (rc.h / 2.0).trunc());
    let tx = 52.0;
    let (less, mid_r, more) = stepper(rc);
    let avail = if h == Hot::Remind { less.x - tx - 8.0 } else { rc.w - tx - 12.0 };
    let name = move || -> &'static str {
        match h {
            Hot::Now => match progress.get() {
                Progress::Downloading => t("update.downloading"),
                Progress::Installing => t("update.installing"),
                Progress::Failed(e) => t(if e == "cancelled" { "update.cancelled" } else { "update.failed" }),
                Progress::Idle => t("update.now"),
            },
            Hot::Remind => t("update.remind"),
            Hot::Skip => t("update.skip"),
            Hot::Never => t("update.never"),
            Hot::Page => t("update.page"),
        }
    };
    let mut v = at_r(rc)
        .rounded(px(8.0))
        .bg(move || {
            let th = now();
            if primary {
                hex(if hot.get() && progress.get() == Progress::Idle { mix(GREEN, ink(GREEN), 0.12) } else { GREEN })
            } else {
                hex(th.row).opacity(if hot.get() { 1.0 } else { 0.0 })
            }
        })
        .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
        .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
        .on_press({
            let run = run.clone();
            move |_: &PressEvent| run(h)
        });
    if h == Hot::Page {
        let s = 18.0;
        v = v.child(at(cx - s / 2.0, cy - s / 2.0, s, s).pointer_events(PointerEvents::None).child(dynamic(move || github_mark(now().accent).map(|src| image(src).w(px(18.0)).h(px(18.0))))));
    } else {
        v = v.child(canvas(move || icon(Painter::new(), h, cx, cy, if primary { ink(GREEN) } else { now().accent })).absolute().inset(px(0.0)).pointer_events(PointerEvents::None));
    }
    let th_ = lh(14.0);
    v = v.child(
        at(tx, ((rc.h - th_) / 2.0).trunc(), avail, th_)
            .pointer_events(PointerEvents::None)
            .child(line(name, 14.0, true).text_color(move || hex(if primary { ink(GREEN) } else { now().text }))),
    );
    if h == Hot::Remind {
        for (r, more_) in [(less, false), (more, true)] {
            let shot = signal(false);
            v = v.child(
                at_r(r)
                    .rounded(px(6.0))
                    .bg(move || hex(now().hl).opacity(if shot.get() { 1.0 } else { 0.0 }))
                    .on_mouse_enter(move |_: &MouseEvent| shot.set(true))
                    .on_mouse_leave(move |_: &MouseEvent| shot.set(false))
                    .on_press(move |_: &PressEvent| {
                        let n = REMIND.len();
                        let k = if more_ { (remind.get_untracked() + 1) % n } else { (remind.get_untracked() + n - 1) % n };
                        remind.set(k);
                        update::set_prefs(|p| p.remind = k);
                    })
                    .child(
                        canvas(move || {
                            let (cx, cy, s) = (r.w / 2.0, r.h / 2.0, 3.5);
                            let k = if more_ { -1.0 } else { 1.0 };
                            let c = hex(if shot.get() { now().text } else { now().muted });
                            super::lines(Painter::new(), &[(cx + k * s / 1.6, cy - s), (cx - k * s / 1.6, cy), (cx + k * s / 1.6, cy + s)], c, 1.6)
                        })
                        .absolute()
                        .inset(px(0.0)),
                    ),
            );
        }
        v = v.child(mid(mid_r, line(move || t(REMIND[remind.get()].1), 12.0, true).text_color(col(|t| t.text))));
    }
    v
}

/// Option `h`'s icon, centred at (x, y) (`Dlg::icon`).
fn icon(p: Painter, h: Hot, x: f32, y: f32, c: u32) -> Painter {
    let (c, wd) = (hex(c), 1.7);
    let l = super::lines;
    match h {
        // down into a tray
        Hot::Now => {
            let p = l(p, &[(x, y - 7.0), (x, y + 3.0)], c, wd);
            let p = l(p, &[(x - 4.0, y - 1.0), (x, y + 3.0), (x + 4.0, y - 1.0)], c, wd);
            l(p, &[(x - 6.0, y + 7.0), (x + 6.0, y + 7.0)], c, wd)
        }
        // a clock
        Hot::Remind => {
            let p = super::circle_line(p, x, y, 8.0, c, wd);
            l(p, &[(x, y - 4.5), (x, y), (x + 3.5, y + 2.0)], c, wd)
        }
        // on to the one after
        Hot::Skip => {
            let p = l(p, &[(x - 6.0, y - 5.0), (x - 1.0, y), (x - 6.0, y + 5.0)], c, wd);
            l(p, &[(x + 1.0, y - 5.0), (x + 6.0, y), (x + 1.0, y + 5.0)], c, wd)
        }
        // a circle struck through
        Hot::Never => {
            let p = super::circle_line(p, x, y, 8.0, c, wd);
            l(p, &[(x - 5.7, y - 5.7), (x + 5.7, y + 5.7)], c, wd)
        }
        Hot::Page => p,
    }
}
