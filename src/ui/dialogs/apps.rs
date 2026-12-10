//! Tools > File windows…: which programs' Save, Open and Select folder windows Mosaic answers (`native_apps.rs`).
//! All of them, Custom (each program seen opening a file window, or added by hand, with its own switch: on until
//! switched off), or Off. A change is saved at once: the watcher reads the settings again when they change.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use nsh_core::element::ImageSrc;
use nsh_core::prelude::*;

use super::super::state::{Rect, WinId};
use super::super::theme::{c, hex, mix, now};
use super::{accent_button, at, at_r, col, ink, line, lh, mid, open, png_image, rrect, segment, tw, wrapped, wrapped_h, Dialog, Place};
use crate::i18n::t;
use crate::support::save;

// the layout, in points from the top
const WIDTH: f32 = 560.0;
const PAD: f32 = 24.0;
const SEG_TOP: f32 = 98.0; // All programs | Custom | Off
const HINT_TOP: f32 = 142.0;
const ROW: f32 = 46.0;
const ROWS: f32 = 6.0; // in view
const LIST_TOP: f32 = 168.0;
const LIST_H: f32 = ROWS * ROW + 8.0;
const ADD_TOP: f32 = LIST_TOP + LIST_H + 12.0;
const FOOT_TOP: f32 = ADD_TOP + 34.0 + 36.0;
const HEIGHT: f32 = FOOT_TOP + 34.0 + PAD;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    All,
    Custom,
    Off,
}

const MODES: [Mode; 3] = [Mode::All, Mode::Custom, Mode::Off];

fn mode() -> Mode {
    if !save::on() {
        Mode::Off
    } else if save::rules().custom {
        Mode::Custom
    } else {
        Mode::All
    }
}

#[derive(Clone, PartialEq)]
struct Prog {
    exe: String,  // firefox.exe: what the rules go by
    path: String, // for its icon ("" when not known)
    name: String, // Firefox
}

/// Every program the watcher saw or the rules name, by name.
fn list() -> Vec<Prog> {
    let mut paths: Vec<(String, String)> = Vec::new();
    for p in save::programs() {
        let exe = save::exe_name(&p);
        if !paths.iter().any(|x| x.0 == exe) {
            paths.push((exe, p));
        }
    }
    for exe in save::rules().apps.into_keys() {
        if !paths.iter().any(|x| x.0 == exe) {
            let p = save::app_path(&exe).unwrap_or_default();
            paths.push((exe, p));
        }
    }
    let mut v: Vec<Prog> = paths.into_iter().map(|(exe, path)| Prog { name: save::program_name(if path.is_empty() { &exe } else { &path }), exe, path }).collect();
    v.sort_by_key(|p| p.name.to_lowercase());
    v
}

/// The dialog's state: the rules live in `support::save`; `rev` is bumped whenever they change (what reads them
/// reads it too).
#[derive(Clone, Copy)]
struct St {
    rev: Signal<u64>,
    progs: Signal<Vec<Prog>>,
    icons: Signal<HashMap<String, ImageSrc>>,
    scroll: Signal<f32>,
}

impl St {
    fn changed(&self) {
        self.rev.update(|r| *r += 1);
        // saved at once: the watcher reads the settings file again
        super::super::state::update_prefs(|p| {
            p.rest.insert("save_dialog".into(), (save::on() as u8).to_string());
            p.rest.insert("dialog_apps".into(), save::rules_json());
        });
        super::super::save();
    }

    fn max_scroll(&self) -> f32 {
        (self.progs.with(|p| p.len()) as f32 * ROW + 8.0 - LIST_H).max(0.0)
    }

    fn scroll_by(&self, d: f32) {
        let max = untracked(|| self.max_scroll());
        self.scroll.set((self.scroll.get_untracked() + d).clamp(0.0, max));
    }
}

thread_local!(static ASKED: RefCell<HashSet<String>> = RefCell::new(HashSet::new()));

/// The shell helper draws each program's icon, once (twice the size shown, box-filtered down: sharper).
fn ask_icons(st: St) {
    let progs = st.progs.get_untracked();
    let size = (48.0 * super::ratio()).round() as i32;
    for p in progs.into_iter().filter(|p| !p.path.is_empty()) {
        if st.icons.with_untracked(|m| m.contains_key(&p.exe)) || !ASKED.with(|a| a.borrow_mut().insert(p.exe.clone())) {
            continue;
        }
        spawn(async move {
            let path = p.path.clone();
            let png = super::shell_job(move || crate::shell::thumbnail(&path, size, true)).await;
            ASKED.with(|a| a.borrow_mut().remove(&p.exe));
            if let Some(img) = png.and_then(|b| png_image(&b, 24.0)) {
                st.icons.update(|m| {
                    m.insert(p.exe, img);
                });
            }
        });
    }
}

/// The dialog over window `win` (which waits until it closes).
pub(crate) fn apps(win: WinId) {
    open(
        Dialog { kind: "apps", owner: win, title: t("apps.title").to_string(), w: WIDTH, h: HEIGHT, place: Place::Parent, drag_h: 50.0, keep: true },
        move |_| {
            // opened by itself (`mosaic --file-windows`): its window goes with it
            if std::env::args().any(|a| a == "--file-windows") {
                super::close_owner(win);
            }
        },
        move |me| {
            let st = St { rev: signal(0), progs: signal(list()), icons: signal(HashMap::new()), scroll: signal(0.0) };
            ask_icons(st);
            let close = Rc::new(move || me.close());
            body(st, close)
        },
    );
}

/// A click on a mode: its switch saved (on / off), and the rules' kind.
fn set_mode(st: St, m: Mode) {
    if save::on() != (m != Mode::Off) {
        save::set_on(m != Mode::Off);
    }
    let mut r = save::rules();
    if m != Mode::Off {
        r.custom = m == Mode::Custom;
    }
    save::set_rules(r);
    st.changed();
}

/// A program picked in Windows' own Open window: listed, and on, and scrolled into view.
fn added(st: St, path: &str) {
    let exe = save::exe_name(path);
    save::add_program(path);
    let mut r = save::rules();
    r.apps.insert(exe.clone(), true);
    save::set_rules(r);
    st.progs.set(list());
    if let Some(i) = st.progs.with_untracked(|v| v.iter().position(|p| p.exe == exe)) {
        let (top, bottom) = (i as f32 * ROW, (i as f32 + 1.0) * ROW + 8.0);
        let s = st.scroll.get_untracked();
        if top < s {
            st.scroll.set(top);
        } else if bottom > s + LIST_H {
            st.scroll.set(bottom - LIST_H);
        }
    }
    ask_icons(st);
    st.changed();
}

/// Windows' own Open window, for a program file, over the dialog. Mosaic's own file windows are never answered by
/// Mosaic.
async fn ask_program() -> Option<String> {
    let title = t("apps.add").trim_end_matches('…').to_string();
    let filter = format!("{} (*.exe)\0*.exe\0\0", t("apps.exe"));
    run_on_main_thread(move || {
        use windows_sys::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW};
        let wz = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let mut buf = vec![0u16; 1024];
        let filter: Vec<u16> = filter.encode_utf16().collect();
        let title = wz(&title);
        let dir = wz(&std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".into()));
        // SAFETY: the struct and every buffer it points to outlive the (modal) call.
        unsafe {
            let mut o: OPENFILENAMEW = std::mem::zeroed();
            o.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
            o.hwndOwner = nsh_platform_windows::presenting_window().map_or(std::ptr::null_mut(), |h| h.0 as _);
            o.lpstrFilter = filter.as_ptr();
            o.lpstrFile = buf.as_mut_ptr();
            o.nMaxFile = buf.len() as u32;
            o.lpstrTitle = title.as_ptr();
            o.lpstrInitialDir = dir.as_ptr();
            o.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
            if GetOpenFileNameW(&mut o) == 0 {
                return None;
            }
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        Some(String::from_utf16_lossy(&buf[..n])).filter(|p| !p.is_empty())
    })
    .await
    .ok()
    .flatten()
}

fn body(st: St, close: Rc<dyn Fn()>) -> AnyElement {
    {
        let c = close.clone();
        on_key("enter", move |_| c());
    }
    let (l, r) = (PAD, WIDTH - PAD);
    let custom = move || {
        st.rev.get();
        mode() == Mode::Custom
    };
    let mut v = view().absolute().inset(px(0.0)).on_wheel(move |e: &WheelEvent| st.scroll_by(super::notches(e) * ROW));
    // title, and what it is about
    v = v.child(at(l, 22.0, r - l, lh(17.0)).child(line(t("apps.title"), 17.0, true).text_color(col(|t| t.text))));
    v = v.child(at(l, 56.0, r - l, 2.0 * lh(12.0)).overflow_hidden().child(wrapped(t("apps.intro"), 12.0, false).text_color(col(|t| t.muted))));
    // All programs | Custom | Off: the chosen one over the others, so its accent wins the shared edges
    for (i, m) in MODES.into_iter().enumerate() {
        let i = i as i32;
        let rc = Rect::new(super::edge(l, r, i, 3) - (i > 0) as i32 as f32, SEG_TOP, 0.0, 34.0);
        let rc = Rect { w: super::edge(l, r, i + 1, 3) - rc.x, ..rc };
        let sel = move || {
            st.rev.get();
            mode() == m
        };
        let hot = signal(false);
        let label = t(match m {
            Mode::All => "apps.all",
            Mode::Custom => "tab.custom",
            Mode::Off => "apps.off",
        });
        v = v.child(
            segment(rc, i == 0, i == 2, sel, None)
                .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
                .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
                .on_press(move |_: &PressEvent| set_mode(st, m)),
        );
        v = v.child(
            mid(
                rc,
                dynamic(move || line(label, 12.0, sel()).text_color(move || hex(if sel() { now().accent } else if hot.get() { now().text } else { now().muted }))),
            )
            .z_index(2),
        );
    }
    v = v.child(
        at(l, HINT_TOP, WIDTH - l, lh(12.0)).child(
            line(
                move || {
                    st.rev.get();
                    t(match mode() {
                        Mode::All => "apps.all_hint",
                        Mode::Custom => "apps.custom_hint",
                        Mode::Off => "apps.off_hint",
                    })
                },
                12.0,
                false,
            )
            .text_color(col(|t| t.muted)),
        ),
    );
    // the programs
    let lr = Rect::new(l, LIST_TOP, r - l, LIST_H);
    v = v.child(at_r(lr).rounded(px(8.0)).border(px(1.0)).bg(c(|t| t.bg)).border_color(c(|t| t.line)));
    v = v.child(
        at(lr.x + 1.0, lr.y + 1.0, lr.w - 2.0, lr.h - 2.0).overflow_hidden().child(dynamic(move || {
            let progs = st.progs.get();
            if progs.is_empty() {
                return mid(Rect::new(-1.0, -1.0, lr.w, lr.h), line(t("apps.empty"), 12.0, false).text_color(col(|t| t.muted))).into_element();
            }
            let mut rows = view().absolute().left(px(-1.0)).top(px(-1.0)).w(px(lr.w)).h(px(progs.len() as f32 * ROW + 8.0)).translate_y(move || px(-st.scroll.get()));
            for (i, p) in progs.into_iter().enumerate() {
                rows = rows.child(row(st, i, p, lr.w));
            }
            rows.into_element()
        })),
    );
    // a scroll mark, when there are more than fit
    v = v.child(
        canvas(move || {
            let max = st.max_scroll();
            if max <= 0.0 {
                return Painter::new();
            }
            let track = lr.h - 12.0;
            let len = (track * LIST_H / (LIST_H + max)).max(24.0);
            let y = lr.y + 6.0 + (track - len) * st.scroll.get() / max;
            let x = lr.right() - 6.0;
            rrect(Painter::new(), Rect::new(x - 3.0, y.trunc(), 3.0, (y + len).trunc() - y.trunc()), 1.5, Some(hex(now().muted)), None)
        })
        .absolute()
        .inset(px(0.0))
        .pointer_events(PointerEvents::None),
    );
    // Add program…
    let add = Rect::new(l, ADD_TOP, tw(t("apps.add"), 12.0, false) + 32.0, 34.0);
    v = v.child(
        at_r(add)
            .rounded(px(6.0))
            .border(px(1.0))
            .flex_row()
            .items_center()
            .justify_center()
            .bg(c(|t| t.card))
            .border_color(c(|t| t.line))
            .hover(|s| s.bg(c(|t| t.hl)))
            .on_press(move |_: &PressEvent| {
                spawn(async move {
                    if let Some(path) = ask_program().await {
                        added(st, &path);
                    }
                });
            })
            .child(line(t("apps.add"), 12.0, false).text_color(c(|t| t.text))),
    );
    // switched one by one only in Custom: otherwise shown as they are, dimmed (and out of reach)
    v = v.child(
        at(0.0, LIST_TOP - 4.0, WIDTH, ADD_TOP + 34.0 + 4.0 - (LIST_TOP - 4.0))
            .bg(move || hex(now().card).opacity(if custom() { 0.0 } else { 0.6 }))
            .pointer_events(move || if custom() { PointerEvents::None } else { PointerEvents::Auto })
            .z_index(3),
    );
    // footer: a rule, the Shift tip, Done
    let done_w = (tw(t("apps.done"), 12.0, true) + 32.0).max(104.0);
    let done = Rect::new(r - done_w, FOOT_TOP, done_w, 34.0);
    v = v.child(at(0.0, done.y - 18.0, WIDTH, 1.0).bg(c(|t| t.line)));
    let tip_w = done.x - 16.0 - l;
    let tip_h = wrapped_h(t("apps.shift"), 12.0, false, tip_w).min(2.0 * lh(12.0));
    v = v.child(at(l, ((done.y + done.bottom() - tip_h) / 2.0).trunc(), tip_w, tip_h).overflow_hidden().child(wrapped(t("apps.shift"), 12.0, false).text_color(col(|t| t.muted))));
    let c2 = close.clone();
    v = v.child(accent_button(done, t("apps.done"), || true, move || c2()));
    v.into_element()
}

/// Program `i`'s row: its icon, its name over where it lives, × (while the pointer is on the row) and its switch.
fn row(st: St, i: usize, p: Prog, list_w: f32) -> View {
    let rw = Rect::new(4.0, 4.0 + i as f32 * ROW, list_w - 8.0, ROW);
    let over = signal(false);
    let x_hot = signal(false);
    // in the row's own coordinates
    let sw = Rect::new(rw.w - 12.0 - 40.0, (ROW - 20.0) / 2.0, 40.0, 20.0);
    let x = Rect::new(sw.x - 12.0 - 26.0, (ROW - 26.0) / 2.0, 26.0, 26.0);
    let ic = Rect::new(10.0, (ROW - 24.0) / 2.0, 24.0, 24.0);
    let tx = ic.right() + 12.0;
    let room = x.x - 8.0 - tx;
    let small_lh = lh(9.0);
    let ty = ((ROW - lh(12.0) - small_lh) / 2.0).trunc();
    let exe = p.exe.clone();
    let on = move || {
        st.rev.get();
        save::on() && save::rules().wants(&exe)
    };
    let letter: String = p.name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
    let where_ = if p.path.is_empty() { p.exe.clone() } else { p.path.clone() };
    let exe = p.exe.clone();
    let icon = dynamic(move || match st.icons.with(|m| m.get(&exe).cloned()) {
        Some(src) => at_r(ic).child(image(src).w(px(24.0)).h(px(24.0))).into_element(),
        None => at_r(ic)
            .rounded(px(5.0))
            .bg(c(|t| t.line))
            .flex_row()
            .items_center()
            .justify_center()
            .child(line(letter.clone(), 12.0, true).text_color(c(|t| t.text)))
            .into_element(),
    });
    let exe_t = p.exe.clone();
    let exe_x = p.exe.clone();
    at_r(rw)
        .rounded(px(6.0))
        .bg(move || hex(now().hl).opacity(if over.get() { 1.0 } else { 0.0 }))
        .on_mouse_enter(move |_: &MouseEvent| over.set(true))
        .on_mouse_leave(move |_: &MouseEvent| over.set(false))
        .on_press(move |_: &PressEvent| {
            let mut r = save::rules();
            let on = r.wants(&exe_t);
            r.apps.insert(exe_t.clone(), !on);
            save::set_rules(r);
            st.changed();
        })
        .child(icon)
        .child(at(tx, ty, room, lh(12.0)).child(line(p.name.clone(), 12.0, false).text_color(c(|t| t.text))))
        .child(at(tx, ty + lh(12.0), room, small_lh).child(line(where_, 9.0, false).text_color(c(|t| t.muted))))
        // × (off the list: it comes back by itself the next time it opens a file window)
        .child(
            at_r(x)
                .opacity(move || if over.get() { 1.0f32 } else { 0.0 })
                .on_mouse_enter(move |_: &MouseEvent| x_hot.set(true))
                .on_mouse_leave(move |_: &MouseEvent| x_hot.set(false))
                .on_press(move |_: &PressEvent| {
                    if !over.get_untracked() {
                        return;
                    }
                    let mut r = save::rules();
                    r.apps.remove(&exe_x);
                    save::set_rules(r);
                    save::remove_program(&exe_x);
                    st.progs.update(|v| v.retain(|p| p.exe != exe_x));
                    st.scroll_by(0.0);
                    st.changed();
                })
                .child(
                    canvas(move || {
                        let t = now();
                        let (cx, cy) = (13.0, 13.0);
                        let hot = x_hot.get();
                        let mut pt = Painter::new();
                        if hot {
                            pt = super::circle(pt, cx, cy, 13.0, hex(mix(t.hl, t.text, 0.12)));
                        }
                        let k = if hot { t.text } else { t.muted };
                        let pt = super::lines(pt, &[(cx - 4.0, cy - 4.0), (cx + 4.0, cy + 4.0)], hex(k), 1.4);
                        super::lines(pt, &[(cx - 4.0, cy + 4.0), (cx + 4.0, cy - 4.0)], hex(k), 1.4)
                    })
                    .absolute()
                    .inset(px(0.0)),
                ),
        )
        .child(at_r(sw).pointer_events(PointerEvents::None).child(canvas(move || switch(sw.w, sw.h, on(), over.get() && !x_hot.get())).absolute().inset(px(0.0))))
}

/// A switch `w` × `h` (`Dlg::switch`): a filled pill with its knob right when on, an outline with it left when off.
pub(super) fn switch(w: f32, h: f32, on: bool, hot: bool) -> Painter {
    let t = now();
    let r = Rect::new(0.0, 0.0, w, h);
    let p = if on {
        rrect(Painter::new(), r, h / 2.0, Some(hex(if hot { mix(t.accent, t.text, 0.15) } else { t.accent })), None)
    } else {
        rrect(Painter::new(), r, h / 2.0, None, Some(hex(if hot { t.text } else { t.muted })))
    };
    let cx = if on { w - h / 2.0 } else { h / 2.0 };
    let k = if on { ink(t.accent) } else if hot { t.text } else { t.muted };
    super::circle(p, cx, h / 2.0, h / 2.0 - 4.0, hex(k))
}
