//! View > Theme…: every theme as a miniature of the window (`native_themes.rs`). Picking one previews it live (the
//! whole app cross-fades to it); Apply keeps it, Cancel (Esc, or closing) goes back to the one before; a click
//! outside keeps the one picked, as a menu would.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use nsh_core::desktop::WindowCloseCause;
use nsh_core::prelude::*;

use super::super::state::{self, Rect, WinId};
use super::super::theme::{self as th, hex, now};
use super::{accent_button, at, at_r, col, ink, line, mid, open, plain_button, rrect, Dialog, Place};
use crate::theme::{Theme, THEMES};

const COLS: usize = 4;
const CARD_W: f32 = 148.0; // a theme's miniature
const CARD_H: f32 = 86.0;
const NAME_H: f32 = 26.0; // its name, under it
const GAP: f32 = 12.0;
const PAD: f32 = 24.0;

fn dark_n() -> usize {
    THEMES.iter().filter(|t| t.2.dark).count()
}

/// Where theme `i`'s card sits: the dark ones, then under their own heading the light ones, `COLS` a row.
fn cell(i: usize) -> (f32, f32) {
    let dark = dark_n();
    let (sec, k) = if i < dark { (0, i) } else { (1, i - dark) };
    let rows_before = if sec == 0 { 0 } else { dark.div_ceil(COLS) as i32 };
    let (col, row) = ((k % COLS) as i32, (k / COLS) as i32 + rows_before);
    (PAD + col as f32 * (CARD_W + GAP), (64 + (sec as i32 + 1) * 34 + sec as i32 * 8) as f32 + row as f32 * (CARD_H + NAME_H + GAP))
}

fn size() -> (f32, f32) {
    let w = 2.0 * PAD + COLS as f32 * CARD_W + (COLS as f32 - 1.0) * GAP;
    let h = cell(THEMES.len() - 1).1 + CARD_H + NAME_H + 100.0; // the last card, its name, the footer
    (w, h)
}

fn card(i: usize) -> Rect {
    let (x, y) = cell(i);
    Rect::new(x, y, CARD_W, CARD_H)
}

/// The selection ring's box around card `i`.
fn ring_to(i: usize) -> [f64; 4] {
    let r = card(i);
    [(r.x - 4.0) as f64, (r.y - 4.0) as f64, (r.right() + 4.0) as f64, (r.bottom() + 4.0) as f64]
}

/// The picked theme's neighbour on screen: by `dx` along a row, `dy` rows (the sections stacked as one grid).
fn nudge(sel: usize, dx: i32, dy: i32) -> usize {
    let dark = dark_n();
    let (sec, k) = if sel < dark { (0, sel) } else { (1, sel - dark) };
    let sizes = [dark, THEMES.len() - dark];
    let base = |s: usize| if s == 0 { 0 } else { dark };
    let (mut s, mut col, mut row) = (sec, (k % COLS) as i32 + dx, (k / COLS) as i32 + dy);
    let rows = |s: usize| sizes[s].div_ceil(COLS) as i32;
    if row < 0 && s == 1 {
        (s, row) = (0, rows(0) - 1);
    } else if row >= rows(s) && s == 0 {
        (s, row) = (1, 0);
    }
    col = col.clamp(0, COLS as i32 - 1);
    row = row.clamp(0, rows(s) - 1);
    let k = ((row * COLS as i32 + col) as usize).min(sizes[s] - 1);
    base(s) + k
}

/// The theme picker over window `win` (which waits until it closes).
pub(crate) fn themes(win: WinId) {
    let (w, h) = size();
    let was = th::name();
    let start = THEMES.iter().position(|t| t.0 == was).unwrap_or(0);
    // the theme picked (kept here: the window's own state is gone once it closed)
    let picked = Rc::new(Cell::new(start));
    // decided: kept or gone back (so closing after does nothing more)
    let done = Rc::new(Cell::new(false));
    let finish = {
        let picked = picked.clone();
        move |keep: bool| {
            if done.replace(true) {
                return;
            }
            let p = THEMES[picked.get()].0;
            if keep {
                th::fade_to(p);
                super::super::save(); // `theme_apply`
            } else if p != was {
                th::fade_to(&was);
            }
        }
    };
    let finish = Rc::new(finish);
    let on_closed = {
        let finish = finish.clone();
        // a click outside keeps the theme picked; Esc and closing go back
        move |why: WindowCloseCause| finish(why == WindowCloseCause::Blur)
    };
    open(
        Dialog { kind: "themes", owner: win, title: crate::i18n::t("menu.theme").replace('…', ""), w, h, place: Place::Parent, drag_h: 56.0, keep: true },
        on_closed,
        move |me| {
            let finish = finish.clone();
            let sel = signal(picked.get());
            let p2 = picked.clone();
            effect(move || p2.set(sel.get()));
            let p3 = picked.clone();
            let close = move |keep: bool| {
                p3.set(sel.get_untracked());
                finish(keep);
                me.close();
            };
            body(sel, w, h, Rc::new(close))
        },
    );
}

fn pick(sel: Signal<usize>, i: usize) {
    if sel.get_untracked() != i {
        sel.set(i);
        th::fade_to(THEMES[i].0); // `theme_preview`: on screen, not saved
    }
}

fn body(sel: Signal<usize>, w: f32, h: f32, close: Rc<dyn Fn(bool)>) -> AnyElement {
    // the ring springs to the picked card (a frame at a time while it moves; settled, it looks every 16 ms)
    let ring = signal(ring_to(sel.get_untracked()));
    spawn(async move {
        let mut vel = [0.0f64; 4];
        let mut tick = Instant::now();
        loop {
            let to = ring_to(sel.get_untracked());
            let mut r = ring.get_untracked();
            if r == to {
                timer(std::time::Duration::from_millis(16)).await;
                tick = Instant::now();
                continue;
            }
            next_frame().await;
            let now = Instant::now();
            let dt = (now - tick).as_secs_f64().min(1.0 / 30.0);
            tick = now;
            let mut any = false;
            for k in 0..4 {
                any |= state::spring(&mut r[k], &mut vel[k], to[k], dt, 26.0, 0.3);
            }
            if !any {
                (r, vel) = (to, [0.0; 4]);
            }
            ring.set(r);
        }
    });
    {
        let c = close.clone();
        on_key("enter", move |_| c(true));
        on_key("left", move |_| pick(sel, nudge(sel.get_untracked(), -1, 0)));
        on_key("right", move |_| pick(sel, nudge(sel.get_untracked(), 1, 0)));
        on_key("up", move |_| pick(sel, nudge(sel.get_untracked(), 0, -1)));
        on_key("down", move |_| pick(sel, nudge(sel.get_untracked(), 0, 1)));
    }
    let mut v = view().absolute().inset(px(0.0));
    // title, then the two sections' headings
    v = v.child(at(PAD, 22.0, w - 2.0 * PAD, super::lh(17.0)).child(line(crate::i18n::t("menu.theme").replace('…', ""), 17.0, true).text_color(col(|t| t.text))));
    for dark in [true, false] {
        let c = card(THEMES.iter().position(|t| t.2.dark == dark).unwrap_or(0));
        let head = crate::i18n::t(if dark { "theme.dark" } else { "theme.light" });
        v = v.child(at(c.x, c.y - 30.0, w - c.x, super::lh(12.0)).child(line(head, 12.0, true).text_color(col(|t| t.muted))));
    }
    // the cards: each a miniature of the window in its own colours
    for (i, (_, name, p)) in THEMES.iter().enumerate() {
        let r = card(i);
        let hot = signal(false);
        let p = *p;
        // the hover ring (not on the picked one: the selection ring is there)
        v = v.child(
            at(r.x - 4.0, r.y - 4.0, r.w + 8.0, r.h + 8.0)
                .rounded(px(12.0))
                .border(px(1.0))
                .border_color(move || hex(now().muted).opacity(if hot.get() && sel.get() != i { 1.0 } else { 0.0 }))
                .pointer_events(PointerEvents::None),
        );
        v = v.child(at_r(r).rounded(px(6.0)).overflow_hidden().pointer_events(PointerEvents::None).child(canvas(move || mini(Painter::new(), r.w, r.h, &p)).absolute().inset(px(0.0))));
        let nr = Rect::new(r.x, r.bottom() + 6.0, r.w, super::lh(12.0));
        let name = *name;
        v = v.child(mid(
            nr,
            dynamic(move || {
                let on = sel.get() == i;
                line(name, 12.0, on).text_color(move || hex(if sel.get() == i || hot.get() { now().text } else { now().muted }))
            }),
        ));
        // what the pointer takes: the card and its name
        let c = close.clone();
        v = v.child(
            at(r.x, r.y, r.w, r.h + NAME_H)
                .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
                .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
                .on_press_down(move |_: &PressEvent| pick(sel, i)) // picked on the press: its preview starts at once
                .on_press(move |e: &PressEvent| {
                    if e.clicks == 2 {
                        c(true);
                    }
                }),
        );
    }
    // the selection ring, on its way to the picked card, with a check
    v = v.child(
        canvas(move || {
            let t = now();
            let r = ring.get();
            let (l, tp, rr, b) = (r[0].round() as f32, r[1].round() as f32, r[2].round() as f32, r[3].round() as f32);
            let a = hex(t.accent);
            let mut p = rrect(Painter::new(), Rect::ltrb(l, tp, rr, b), 12.0, None, Some(a));
            p = rrect(p, Rect::ltrb(l + 1.0, tp + 1.0, rr - 1.0, b - 1.0), 11.0, None, Some(a));
            let (cx, cy) = (rr - 4.0, tp + 4.0);
            p = super::circle(p, cx, cy, 9.0, a);
            p = super::circle_line(p, cx, cy, 9.0, hex(t.card), 2.0);
            super::lines(p, &[(cx - 4.0, cy), (cx - 4.0 * 0.3, cy + 4.0 * 0.7), (cx + 4.0, cy - 4.0 * 0.7)], hex(ink(t.accent)), 1.6)
        })
        .absolute()
        .inset(px(0.0))
        .pointer_events(PointerEvents::None),
    );
    // footer: a rule, then Cancel and Apply
    let (bw, bh) = (104.0, 34.0);
    let (y, x) = (h - PAD - bh, w - PAD);
    let apply = Rect::new(x - bw, y, bw, bh);
    let cancel = Rect::new(apply.x - 10.0 - bw, y, bw, bh);
    v = v.child(at(0.0, apply.y - PAD + 4.0, w, 1.0).bg(super::super::theme::c(|t| t.line)));
    let c = close.clone();
    v = v.child(plain_button(cancel, crate::i18n::t("theme.cancel"), |t| t.hl, move || c(false)));
    let c = close.clone();
    v = v.child(accent_button(apply, crate::i18n::t("theme.apply"), || true, move || c(true)));
    v.into_element()
}

/// Theme `p` drawn small in a `w` × `h` box: the tab strip with its tab, the toolbar and search box, the places
/// panel, a few rows (one selected, one a folder in the accent) and the status bar (`mini`). Its corners are the
/// box's (rounded by its view); the outline last.
fn mini(p0: Painter, w: f32, h: f32, p: &Theme) -> Painter {
    let (l, t, rr, b) = (0.0f32, 0.0f32, w, h);
    let c = |v: u32| hex(v);
    let ca = |v: u32, a: f32| hex(v).opacity(a);
    let fill = |pt: Painter, r: Rect, col: Hsla| pt.fill_color(col).fill_rect(r.x, r.y, r.w, r.h);
    let bar = |pt: Painter, x0: f32, y: f32, bw: f32, col: u32, a: f32| rrect(pt, Rect::new(x0, y, bw, 4.0), 2.0, Some(ca(col, a)), None);
    let mut pt = fill(p0, Rect::new(0.0, 0.0, w, h), c(p.bg));
    // tab strip and the open tab
    let strip = t + 14.0;
    pt = tab(pt, Rect::ltrb(l + 12.0, t + 4.0, l + 52.0, strip), 3.0, 3.0, c(p.card));
    pt = bar(pt, l + 18.0, t + 7.5, 22.0, p.text, 0.8);
    pt = bar(pt, l + 60.0, t + 7.5, 20.0, p.muted, 0.6);
    // toolbar and search box
    let tool = strip + 14.0;
    pt = fill(pt, Rect::ltrb(l, strip, rr, tool), c(p.card));
    pt = fill(pt, Rect::ltrb(l, tool, rr, tool + 1.0), c(p.line));
    pt = rrect(pt, Rect::ltrb(l + 26.0, strip + 3.0, rr - 30.0, tool - 3.0), 2.0, Some(c(p.bg)), Some(c(p.line)));
    pt = rrect(pt, Rect::ltrb(rr - 26.0, strip + 3.0, rr - 8.0, tool - 3.0), 2.0, Some(c(p.hl)), Some(c(p.accent)));
    // status bar
    let st = b - 9.0;
    pt = fill(pt, Rect::ltrb(l, st, rr, b), c(p.card));
    pt = fill(pt, Rect::ltrb(l, st, rr, st + 1.0), c(p.line));
    // places panel
    let side = l + 34.0;
    pt = fill(pt, Rect::ltrb(l, tool + 1.0, side, st), c(p.card));
    pt = fill(pt, Rect::ltrb(side - 1.0, tool + 1.0, side, st), c(p.line));
    for k in 0..3 {
        let y = tool + (6.0 + 8.0 * k as f32).round();
        if k == 1 {
            pt = rrect(pt, Rect::ltrb(l + 3.0, y - 2.0, side - 4.0, y + 6.0), 2.0, Some(c(p.hl)), None);
        }
        pt = bar(pt, l + 7.0, y, 20.0, if k == 1 { p.text } else { p.muted }, 0.7);
    }
    // rows: a folder (accent), the selected one, two plain
    for k in 0..4 {
        let y = tool + (5.0 + 9.5 * k as f32).round();
        if y + 8.0 > st {
            break;
        }
        if k == 1 {
            pt = rrect(pt, Rect::ltrb(side + 4.0, y - 2.5, rr - 4.0, y + 6.5), 2.0, Some(c(p.sel)), None);
        }
        let name = if k == 0 { p.accent } else { p.text };
        pt = bar(pt, side + 8.0, y, (30.0 + 6.0 * ((k * 5) % 3) as f32).round(), name, 0.85);
        pt = bar(pt, rr - 36.0, y, 14.0, p.muted, 0.6);
        pt = bar(pt, rr - 18.0, y, 10.0, p.muted, 0.6);
    }
    rrect(pt, Rect::new(0.0, 0.0, w, h), 6.0, None, Some(c(p.line)))
}

/// A browser tab (`Canvas::tab`, filled): rounded top corners, and at its foot concave flares of radius `flare`.
fn tab(p: Painter, r: Rect, rad: f32, flare: f32, fill: Hsla) -> Painter {
    use std::f32::consts::{FRAC_PI_2, PI};
    let (l, t, rr, b) = (r.x, r.y, r.right(), r.bottom());
    p.fill_color(fill)
        .begin_path()
        .move_to(l - flare, b)
        .arc_counterclockwise(l - flare, b - flare, flare, FRAC_PI_2, 0.0)
        .line_to(l, t + rad)
        .arc(l + rad, t + rad, rad, PI, PI * 1.5)
        .line_to(rr - rad, t)
        .arc(rr - rad, t + rad, rad, PI * 1.5, PI * 2.0)
        .line_to(rr, b - flare)
        .arc_counterclockwise(rr + flare, b - flare, flare, PI, FRAC_PI_2)
        .close_path()
        .fill()
}
