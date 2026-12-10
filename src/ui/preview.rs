//! The preview panel at the right of the list (Alt+P), as `native_preview.rs` drew it: the one selected file, shown
//! or played, under its name and details.
//! - video and audio play with Media Foundation's media engine, under our own play / seek / time / volume bar
//! - documents (PDF, Office, …) use the preview handler Explorer's preview pane would, which Windows runs in its
//!   own process (prevhost): it draws into a child window NSH hosts in the body (`preview_native`)
//! - text and code, folder and archive listings are drawn here, scrollable (wheel, scrollbar, middle-click)
//! - pictures, and anything else, come from the shell's thumbnail helper at the pane's size (else the file's icon)
//!
//! The panel includes the divider strip at its left (`GAP`): its grip lights while the pointer is along it, and
//! dragging the grip sizes the panel (`pvw` in the settings).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use nsh_core::canvas::{LineCap, LineJoin};
use nsh_core::element::ImageSrc;
use nsh_core::prelude::*;

use super::metrics::{label, width as text_w, LH};
use super::preview_img as img;
use super::preview_load::{self as load, Entry};
use super::preview_native as nat;
use super::search;
use super::state::{self, Rect, WinId};
use super::theme::{c, hex, now};

/// Width of the divider strip at the panel's left.
pub(crate) const GAP: f32 = 8.0;
const PAD: f32 = 12.0;
/// The body's top: under the name and the details.
const TOP: f32 = PAD + 2.0 * LH + 10.0;
/// Consolas' line.
const LINE: f32 = 12.0 * 1.17;
/// A folder listing's row.
const ROW_H: f32 = LH + 8.0;
/// Rows of a folder listing kept as views, reused as it scrolls (a screen of 2500 points).
const POOL: usize = 100;

// ---- what it shows ------------------------------------------------------------------------------------------

/// What the preview is asked to show (`Target`).
#[derive(Clone, PartialEq, Debug)]
pub(crate) enum Target {
    Note(&'static str),
    File { path: String, name: String, detail: String },
}
impl Target {
    fn key(&self) -> String {
        match self {
            Target::Note(m) => m.to_string(),
            Target::File { path, .. } => path.clone(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
enum Body {
    #[default]
    Note,
    Picture,
    Text,
    Dir, // a folder's contents as clickable rows with icons
    Media,
    Handler,
    Anim, // animated GIF, decoded and played frame-by-frame ourselves
}

/// The file shown and how.
#[derive(Clone, PartialEq, Default, Debug)]
struct Shown {
    /// The path shown (or the note), so re-selecting the same file changes nothing.
    key: String,
    title: String,
    detail: String,
    body: Body,
    /// `Body::Note`'s message.
    msg: &'static str,
    /// Under a fallback picture.
    note: &'static str,
    cut: bool,
    audio: bool,
}

/// The picture decoded for the box: its source, pixel size, and the size it was decoded for.
#[derive(Clone, PartialEq)]
struct Pic {
    src: ImageSrc,
    w: u32,
    h: u32,
    size: i32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Bar {
    Seek,
    Volume,
}

/// The media's state for the control bar, and the volume kept from file to file.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Media {
    t: nat::Times,
    vol: f32,
    muted: bool,
    drag: Option<Bar>,
}
impl Default for Media {
    fn default() -> Self {
        Media { t: nat::Times::default(), vol: 1.0, muted: false, drag: None }
    }
}

/// Middle-click autoscroll, as in the list: the pointer's distance from the anchor is the speed.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Auto {
    x: f32,
    y: f32,
    t0: Instant,
    moved: bool,
}

/// One window's preview: its signals (`Preview`'s fields).
#[derive(Clone, Copy)]
struct Pv {
    win: WinId,
    seq: Signal<u64>,
    shown: Signal<Shown>,
    png: Signal<Option<std::sync::Arc<Vec<u8>>>>,
    pic: Signal<Option<Pic>>,
    text: Signal<Rc<String>>,
    text_h: Signal<f32>,
    scroll: Signal<f32>,
    rows: Signal<Rc<Vec<Entry>>>,
    /// Folder rows' icons by `Entry::key` (`None`: none to be had).
    icons: Signal<HashMap<String, Option<ImageSrc>>>,
    hot: Signal<Option<usize>>,
    media: Signal<Media>,
    gif: Signal<Option<(ImageSrc, u32, u32)>>,
    auto: Signal<Option<Auto>>,
    /// The pointer's height over the panel (autoscroll follows it).
    mouse_y: Signal<f32>,
    /// The panel's size (divider strip included).
    size: Signal<(f32, f32)>,
    /// Its divider is being dragged: the width it had (the picture stretches, the text keeps its wrap, until it's
    /// let go).
    live: Signal<Option<f32>>,
    /// How lit the divider's grip is, and whether the pointer is along the strip.
    grip: Signal<f32>,
    gap_hot: Signal<bool>,
    /// Pressed on a folder row (a click opens it).
    press: Signal<Option<usize>>,
}

thread_local! {
    static PVS: RefCell<HashMap<WinId, Pv>> = RefCell::new(HashMap::new());
    static ASKED: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

/// The body, and (for media) the control bar under it, in the panel (`rects`).
fn rects(w: f32, h: f32, media: bool) -> (Rect, Rect) {
    let (left, top) = (GAP + PAD, TOP);
    let mut body = Rect::ltrb(left, top, (w - PAD).max(left + 1.0), (h - PAD).max(top + 1.0));
    let mut ctl = Rect::default();
    if media {
        ctl = Rect::ltrb(body.x, (body.bottom() - LH - 12.0).max(body.y), body.right(), body.bottom());
        body.h = ((ctl.y - 8.0).max(body.y + 1.0)) - body.y;
    }
    (body, ctl)
}
fn play_btn(ctl: Rect) -> Rect {
    Rect { w: ctl.h, ..ctl }
}
/// The volume bar at the bar's right end, the speaker (mute) button before it.
fn vol_track(ctl: Rect) -> Rect {
    Rect::ltrb((ctl.right() - 64.0).max(ctl.x), ctl.y, ctl.right(), ctl.bottom())
}
fn mute_btn(ctl: Rect) -> Rect {
    let x = vol_track(ctl).x - 6.0;
    Rect::ltrb(x - ctl.h, ctl.y, x, ctl.bottom())
}
/// The seek bar's clickable box: between ▶ and the time.
fn track(ctl: Rect) -> Rect {
    let tw = text_w("0:00:00 / 0:00:00");
    Rect::ltrb(ctl.x + ctl.h + 12.0, ctl.y, (mute_btn(ctl).x - tw - 24.0).max(ctl.x), ctl.bottom())
}

impl Pv {
    fn new(win: WinId) -> Pv {
        Pv {
            win,
            seq: signal(0),
            shown: signal(Shown::default()),
            png: signal(None),
            pic: signal(None),
            text: signal(Rc::new(String::new())),
            text_h: signal(0.0),
            scroll: signal(0.0),
            rows: signal(Rc::new(Vec::new())),
            icons: signal(HashMap::new()),
            hot: signal(None),
            media: signal(Media::default()),
            gif: signal(None),
            auto: signal(None),
            mouse_y: signal(0.0),
            size: signal((0.0, 0.0)),
            live: signal(None),
            grip: signal(0.0),
            gap_hot: signal(false),
            press: signal(None),
        }
    }

    fn live(&self, seq: u64) -> bool {
        self.seq.get_untracked() == seq
    }
    fn body(&self) -> Body {
        self.shown.with(|s| s.body)
    }
    fn set_body(&self, b: Body) {
        self.shown.update(|s| s.body = b);
    }
    /// The body and control bar now (tracked).
    fn rects(&self) -> (Rect, Rect) {
        let (w, h) = self.size.get();
        rects(w, h, self.body() == Body::Media)
    }
    fn rects_untracked(&self) -> (Rect, Rect) {
        untracked(|| self.rects())
    }
    /// The text's or rows' line (a wheel notch is three).
    fn line(&self) -> f32 {
        if self.shown.with_untracked(|s| s.body) == Body::Dir {
            ROW_H
        } else {
            LINE
        }
    }
    fn max_scroll(&self) -> f32 {
        let (body, _) = self.rects_untracked();
        let dir = self.shown.with_untracked(|s| s.body) == Body::Dir;
        let slack = if dir { 0.0 } else { LINE };
        (self.text_h.get_untracked() - body.h + slack).max(0.0)
    }
    fn scroll_to(&self, y: f32) {
        let y = y.clamp(0.0, self.max_scroll());
        if self.scroll.get_untracked() != y {
            self.scroll.set(y);
        }
    }
    /// The scrollbar's thumb (top, length): only for text and listings that don't fit (tracked).
    fn thumb(&self) -> Option<(f32, f32)> {
        let (body, _) = self.rects();
        let th = self.text_h.get();
        if !matches!(self.body(), Body::Text | Body::Dir) || th <= body.h {
            return None;
        }
        let len = (body.h * body.h / th).max(24.0);
        let slack = if self.body() == Body::Dir { 0.0 } else { LINE };
        let max = (th - body.h + slack).max(1.0);
        Some((body.y + (body.h - len) * self.scroll.get() / max, len))
    }

    /// Let go of what is shown: playback stops, the file is let go (`clear`).
    fn clear(&self) {
        self.press.set(None); // a press on the last thing shown: not a click on the next
        self.auto.set(None);
        self.shown.set(Shown::default());
        self.png.set(None);
        self.pic.set(None);
        self.text.set(Rc::new(String::new()));
        self.rows.set(Rc::new(Vec::new()));
        self.hot.set(None);
        self.text_h.set(0.0);
        self.scroll.set(0.0);
        self.gif.set(None);
        self.media.update(|m| {
            m.t = nat::Times::default();
            m.drag = None;
        });
        self.seq.update(|s| *s += 1); // what is still loading goes nowhere
        let win = self.win;
        let _ = run_on_main_thread(move || {
            nat::clear(win);
            nat::trim_video();
        });
    }

    /// Show `t` (`show`): nothing changes when it's already shown.
    fn show(&self, t: Target) {
        if t.key() == self.shown.with_untracked(|s| s.key.clone()) {
            return;
        }
        self.clear();
        let seq = self.seq.get_untracked();
        match t {
            Target::Note(m) => self.shown.set(Shown { key: m.to_string(), body: Body::Note, msg: m, ..Default::default() }),
            Target::File { path, name, detail } => {
                self.shown.set(Shown { key: path.clone(), title: name, detail, body: Body::Note, ..Default::default() });
                let pv = *self;
                spawn(async move { pv.open(seq, path).await });
            }
        }
    }

    /// A text page (a file, a folder's or an archive's contents).
    fn set_text(&self, s: String, cut: bool) {
        self.text.set(Rc::new(expand_tabs(&s)));
        self.scroll.set(0.0);
        self.shown.update(|x| {
            x.cut = cut;
            x.body = Body::Text;
        });
    }

    /// A fallback picture (the shell's, else the file's icon), with `note` under it.
    fn picture(&self, seq: u64, path: String, size: i32, note: &'static str) {
        self.shown.update(|s| {
            s.body = Body::Picture;
            s.note = note;
        });
        self.fetch(seq, path, size);
    }

    /// The shell's picture of `path` at `size` px, for the box (`got_pic`).
    fn fetch(&self, seq: u64, path: String, size: i32) {
        let pv = *self;
        spawn(async move {
            let png = img::shell_thumb(path, size, false).await.flatten();
            if !pv.live(seq) || !matches!(pv.shown.with_untracked(|s| s.body), Body::Picture | Body::Media) {
                return;
            }
            if png.is_none() && pv.shown.with_untracked(|s| s.body) == Body::Picture {
                pv.shown.update(|s| {
                    s.body = Body::Note;
                    s.msg = "No preview";
                });
            }
            pv.png.set(png.map(std::sync::Arc::new));
            pv.pic.set(None);
        });
    }

    /// Pick how to show `path` (`open`).
    async fn open(self, seq: u64, path: String) {
        let ext = std::path::Path::new(&path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let (body, _) = self.rects_untracked();
        let ratio = untracked(pixel_ratio);
        let fetch = ((body.w.max(body.h)) * ratio).round().clamp(64.0, 1600.0) as i32;
        let e = ext.as_str();
        let p = path.clone();
        let is_dir = blocking(move || std::path::Path::new(&p).is_dir()).await.unwrap_or(false);
        if !self.live(seq) {
            return;
        }
        if is_dir {
            let p = path.clone();
            match blocking(move || load::folder_listing(&p)).await.ok().flatten() {
                _ if !self.live(seq) => {}
                Some(v) => {
                    self.hot.set(None);
                    self.text_h.set(v.len() as f32 * ROW_H);
                    self.rows.set(Rc::new(v));
                    self.set_body(Body::Dir);
                }
                None => self.picture(seq, path, fetch, "Can't read this folder"),
            }
            return;
        }
        if e == "gif" {
            // Media Foundation has no real GIF source, so this is decoded and animated by hand
            let p = path.clone();
            let got = blocking(move || load::load_gif(&p)).await.ok().flatten();
            if !self.live(seq) {
                return;
            }
            match got {
                Some((first, rx)) => {
                    let delay = first.3;
                    self.gif.set(Some(gif_src(first)));
                    self.set_body(Body::Anim);
                    let pv = self;
                    spawn(async move {
                        let mut delay = delay;
                        loop {
                            timer(Duration::from_millis(delay as u64)).await;
                            if !pv.live(seq) {
                                return;
                            }
                            match rx.try_recv() {
                                Ok(f) => {
                                    delay = f.3;
                                    pv.gif.set(Some(gif_src(f)));
                                }
                                Err(std::sync::mpsc::TryRecvError::Empty) => delay = 10, // decoder a little behind
                                Err(_) => return, // ended (a still image) or gone: keep the last frame
                            }
                        }
                    });
                }
                None => self.picture(seq, path, fetch, ""),
            }
            return;
        }
        if load::VIDEO.contains(&e) || load::AUDIO.contains(&e) {
            let audio = load::AUDIO.contains(&e);
            self.shown.update(|s| {
                s.audio = audio;
                s.body = Body::Media;
            });
            let (win, p, m) = (self.win, path.clone(), self.media.get_untracked());
            let ok = run_on_main_thread(move || nat::play(win, &p, audio, m.vol, m.muted)).await.unwrap_or(false);
            if !self.live(seq) {
                return;
            }
            if ok {
                self.tick_media(seq);
                if audio {
                    self.fetch(seq, path, fetch); // the album art (or the file's icon)
                }
            } else {
                self.picture(seq, path, fetch, "This file can't be played");
            }
            return;
        }
        if load::IMAGES.contains(&e) {
            return self.picture(seq, path, fetch, "");
        }
        if load::ARCHIVES.contains(&e) {
            let (p, x) = (path.clone(), ext.clone());
            if let Some(t) = blocking(move || load::archive_listing(&p, &x)).await.ok().flatten() {
                if self.live(seq) {
                    self.set_text(t, false);
                }
                return;
            }
        }
        if load::TEXTS.contains(&e) {
            let p = path.clone();
            if let Some((t, cut)) = blocking(move || load::load_text(&p, true)).await.ok().flatten() {
                if self.live(seq) {
                    self.set_text(t, cut);
                }
                return;
            }
        }
        // the shell's preview handler, in the body's window
        if !self.live(seq) {
            return;
        }
        self.set_body(Body::Handler);
        let t = untracked(now);
        let (win, p, x) = (self.win, path.clone(), ext.clone());
        let ok = run_on_main_thread(move || nat::open_handler(win, &p, &x, t.card, t.text)).await.unwrap_or(false);
        if !self.live(seq) || ok {
            return;
        }
        self.set_body(Body::Note);
        if load::OFFICE.contains(&e) {
            let (p, x) = (path.clone(), ext.clone());
            if let Some(t) = blocking(move || load::office_text(&p, &x)).await.ok().flatten() {
                if self.live(seq) {
                    self.set_text(t, false);
                }
                return;
            }
        }
        let p = path.clone();
        if let Some((t, cut)) = blocking(move || load::load_text(&p, false)).await.ok().flatten() {
            if self.live(seq) {
                self.set_text(t, cut);
            }
            return;
        }
        if self.live(seq) {
            self.picture(seq, path, fetch, "No preview for this type of file");
        }
    }

    /// Every 250 ms while media is open: move the time along; give up on files Media Foundation can't open.
    fn tick_media(&self, seq: u64) {
        let pv = *self;
        spawn(async move {
            loop {
                if !pv.media_once(seq).await {
                    return;
                }
                timer(Duration::from_millis(250)).await;
            }
        });
    }

    /// The media's time read once: false once it's over (another file, or it can't be played).
    async fn media_once(self, seq: u64) -> bool {
        if !self.live(seq) {
            return false;
        }
        let win = self.win;
        let t = run_on_main_thread(move || nat::tick(win)).await.ok().flatten();
        if !self.live(seq) {
            return false;
        }
        match t {
            None => false,
            Some(t) if t.failed => {
                self.shown.update(|s| {
                    s.body = Body::Note;
                    s.msg = "This file can't be played";
                });
                false
            }
            Some(t) => {
                self.media.update(|m| m.t = t);
                true
            }
        }
    }

    fn toggle(&self) {
        let win = self.win;
        let pv = *self;
        let seq = self.seq.get_untracked();
        spawn(async move {
            let _ = run_on_main_thread(move || nat::toggle(win)).await;
            pv.media_once(seq).await;
        });
    }
    fn seek(&self, x: f32) {
        let (_, ctl) = self.rects_untracked();
        let t = track(ctl);
        let f = ((x - t.x) / t.w.max(1.0)).clamp(0.0, 1.0) as f64;
        self.media.update(|m| {
            if m.t.known {
                m.t.pos = f * m.t.dur;
            }
        });
        let win = self.win;
        let _ = run_on_main_thread(move || nat::seek(win, f));
    }
    fn volume(&self, x: f32) {
        let t = vol_track(self.rects_untracked().1);
        let v = ((x - t.x) / t.w.max(1.0)).clamp(0.0, 1.0);
        self.media.update(|m| {
            m.vol = v;
            m.muted = false;
        });
        self.apply_volume();
    }
    fn mute(&self) {
        self.media.update(|m| m.muted = !m.muted);
        self.apply_volume();
    }
    fn apply_volume(&self) {
        let (win, m) = (self.win, self.media.get_untracked());
        let _ = run_on_main_thread(move || nat::volume(win, m.vol, m.muted));
    }

    fn stop_auto(&self) {
        if self.auto.get_untracked().is_some() {
            self.auto.set(None);
        }
    }
    /// Middle-click autoscroll from (`x`, `y`): only where there is something to scroll.
    fn start_auto(&self, x: f32, y: f32) {
        if untracked(|| self.thumb()).is_none() {
            return;
        }
        let now = Instant::now();
        self.auto.set(Some(Auto { x, y, t0: now, moved: false }));
        let pv = *self;
        spawn(async move {
            let mut last = now;
            loop {
                next_frame().await;
                let Some(a) = pv.auto.get_untracked() else { return };
                let now = Instant::now();
                let dt = (now - last).as_secs_f32().min(0.05);
                last = now;
                let d = pv.mouse_y.get_untracked() - a.y;
                let e = if d.abs() < 12.0 { 0.0 } else { d - 12.0 * d.signum() };
                if e != 0.0 && !a.moved {
                    // written only when it changes: the anchor's mark redraws on every write
                    pv.auto.set(Some(Auto { moved: true, ..a }));
                }
                let v = (e * e.abs() * 0.05 + e * 4.0) * dt;
                if v != 0.0 {
                    pv.scroll_to(pv.scroll.get_untracked() + v);
                }
            }
        });
    }

    /// The divider's grip fades in (0.25 s) and out (0.35 s), eased; fully lit for a whole drag.
    fn fade_grip(&self) {
        let pv = *self;
        spawn(async move {
            let mut last = Instant::now();
            loop {
                next_frame().await;
                let want = if pv.gap_hot.get_untracked() || pv.live.get_untracked().is_some() { 1.0 } else { 0.0 };
                let a = pv.grip.get_untracked();
                if a == want {
                    return;
                }
                let dt = last.elapsed().as_secs_f32().min(1.0 / 30.0);
                last = Instant::now();
                let step = dt / if want > a { 0.25 } else { 0.35 };
                pv.grip.set(if want > a { (a + step).min(want) } else { (a - step).max(want) });
            }
        });
    }
}

/// Tabs to 4-column stops (Consolas: every character as wide), as the old text format's incremental tab stop.
fn expand_tabs(s: &str) -> String {
    if !s.contains('\t') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 64);
    let mut col = 0;
    for ch in s.chars() {
        match ch {
            '\t' => {
                let n = 4 - col % 4;
                out.extend(std::iter::repeat_n(' ', n));
                col += n;
            }
            '\n' => {
                out.push(ch);
                col = 0;
            }
            _ => {
                out.push(ch);
                col += 1;
            }
        }
    }
    out
}

/// The system's lines per wheel notch (what NSH multiplied a notch by).
fn wheel_lines() -> f32 {
    let mut n: u32 = 3;
    // SAFETY: SPI_GETWHEELSCROLLLINES writes one u32.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(0x68, 0, &mut n as *mut u32 as *mut _, 0);
    }
    if n == u32::MAX || n == 0 {
        3.0
    } else {
        n as f32
    }
}

fn gif_src(f: load::GifFrame) -> (ImageSrc, u32, u32) {
    let (px, w, h, _) = f;
    (ImageSrc::rgba(w, h, px), w, h)
}

// ---- the commands other modules call ------------------------------------------------------------------------

/// Window `win`'s width in points (tracked).
fn win_w(win: WinId) -> f32 {
    state::store().with(|s| s.wins.iter().find(|w| w.id == win).map_or(0.0, |w| w.size.0))
}

/// The pane's width beside the list (`layout`): as dragged (`pv_w`), else 40% of the window; the list keeps
/// 220, so on a narrow window the pane shrinks, then hides, first. 0 when hidden.
fn pane_w(win: WinId) -> f32 {
    let (show, pv_w, pos) = state::store().with(|s| (s.prefs.show_pv, s.prefs.pv_w, s.prefs.tp.pos));
    if !show {
        return 0.0;
    }
    let wd = win_w(win);
    let left = super::side::width(win) + if pos == 2 { 210.0 } else { 0.0 };
    let max_pane = (wd - 220.0 - left - GAP).max(0.0);
    if max_pane < 160.0 {
        return 0.0;
    }
    let auto = (wd * 0.4).floor().clamp(240.0, 960.0).min((wd / 2.0).floor()).min(max_pane);
    if pv_w > 0 {
        (pv_w as f32).min(max_pane).max(160.0)
    } else {
        auto
    }
}

/// Window `win`'s preview panel width in points, the divider strip at its left included (tracked): 0 when hidden.
pub(crate) fn width(win: WinId) -> f32 {
    let w = pane_w(win);
    if w > 0.0 {
        w + GAP
    } else {
        0.0
    }
}

/// About to move, delete or rename `paths`: a preview showing one of them (or something inside one) lets go of it,
/// else a playing video holds the file and the shell waits on it ("File In Use"). True if one did. The native
/// part is let go on the UI thread before anything queued there after this call.
pub(crate) fn release(paths: &[String]) -> bool {
    let pvs: Vec<Pv> = PVS.with(|m| m.borrow().values().copied().collect());
    let mut any = false;
    for pv in pvs {
        let k = pv.shown.with_untracked(|s| s.key.to_lowercase());
        let hit = !k.is_empty()
            && paths.iter().any(|f| {
                let f = f.trim_end_matches('\\').to_lowercase();
                k == f || k.starts_with(&format!("{f}\\"))
            });
        if hit {
            pv.clear();
            any = true;
        }
    }
    any
}

/// [`release`], waiting until the UI thread has let go.
#[allow(dead_code)]
pub(crate) async fn release_wait(paths: Vec<String>) -> bool {
    let hit = release(&paths);
    if hit {
        let _ = run_on_main_thread(|| ()).await;
    }
    hit
}

/// What the preview should show for window `win`: the focused pane's one selected file, else a note (`pv_target`,
/// tracked).
fn pv_target(win: WinId) -> Target {
    let Some(id) = state::focus_of(win) else { return Target::Note("") };
    let (n, first) = state::lists().with(|l| l.0.get(&id).map_or((0, None), |l| (l.count(), l.sel.first().map(|s| s.0))));
    state::results().with(|r| r.0.get(&id).map(|r| r.gen)); // new rows
    match n {
        0 => Target::Note("Select a file to preview"),
        1 => match first.and_then(|i| untracked(|| search::row_at(id, i))) {
            None => Target::Note(""),
            Some(r) => Target::File {
                path: r.path.clone(),
                name: r.name.clone(),
                detail: if r.is_dir { format!("{} · {}", r.date, r.dir) } else { format!("{} · {} · {}", r.size_s, r.date, r.dir) },
            },
        },
        _ => Target::Note("Select one file to preview"),
    }
}

/// A folder row clicked: listed here with Browse on (a shortcut to a folder too), else opened by the shell
/// (`native.rs` `open_item`).
pub(crate) fn open_path(win: WinId, p: &str) {
    if let Some(id) = state::focus_untracked(win) {
        // a Save/Open window's answer, a folder listed here, else the shell (`open_item`)
        return super::pane::open_path(id, p, false);
    }
    let low = p.to_ascii_lowercase();
    let linked = if low.ends_with(".lnk") { crate::shell::link_target(p) } else if low.ends_with(".url") { crate::shell::url_target(p) } else { None };
    let p = match &linked {
        Some(t) if std::fs::metadata(t).is_ok_and(|m| m.is_dir()) => t.as_str(),
        _ => p,
    };
    let browse = state::store().with_untracked(|s| s.prefs.browse);
    let is_dir = std::fs::metadata(p).is_ok_and(|m| m.is_dir());
    if let (true, Some(id)) = (browse > 0 && (is_dir || crate::direct::server(p)), state::focus_untracked(win)) {
        search::browse_to(id, p);
    } else {
        crate::recent::note(p, is_dir);
        super::side::sync();
        crate::shell::open(p);
    }
}

// ---- the panel ----------------------------------------------------------------------------------------------

/// Window `win`'s preview panel, at its width (none when hidden): fills its parent's height.
pub(crate) fn preview(win: WinId) -> impl IntoElement {
    let pv = Pv::new(win);
    PVS.with(|m| m.borrow_mut().insert(win, pv));
    let w = computed(move || width(win));
    let shown_on = computed(move || w.get() > 0.0);

    // hidden: playback stops and the file is let go; shown: what is selected, once the selection settles
    // (arrowing through a list opens nothing on the way)
    let target = computed(move || if shown_on.get() { Some(pv_target(win)) } else { None });
    effect(move || {
        let t = target.get();
        untracked(move || match t {
            None => {
                if !pv.shown.with_untracked(|s| s.key.is_empty() && s.body == Body::Note && s.msg.is_empty()) {
                    pv.clear();
                }
            }
            Some(t) => {
                if t.key() == pv.shown.with_untracked(|s| s.key.clone()) {
                    return;
                }
                spawn(async move {
                    timer(Duration::from_millis(120)).await;
                    if target.get_untracked().as_ref() == Some(&t) {
                        pv.show(t);
                    }
                });
            }
        });
    });

    // the picture decoded for the box (after a resize, again; not while the divider is dragged)
    effect(move || {
        let Some(png) = pv.png.get() else { return };
        let (body, _) = pv.rects();
        let live = pv.live.with(|l| l.is_some());
        let size = ((body.w.max(body.h)) * pixel_ratio()).round() as i32;
        let have = pv.pic.with_untracked(|p| p.as_ref().map(|p| p.size));
        if have == Some(size) || (have.is_some() && live) {
            return;
        }
        let seq = pv.seq.get_untracked();
        spawn(async move {
            let got = blocking(move || img::png_rgba(&png, size)).await.ok().flatten();
            if pv.live(seq) {
                if let Some((px, w, h)) = got {
                    pv.pic.set(Some(Pic { src: ImageSrc::rgba(w, h, px), w, h, size }));
                }
            }
        });
    });

    // the icons of the folder rows on screen (once per kind)
    effect(move || {
        if pv.body() != Body::Dir {
            return;
        }
        let (body, _) = pv.rects();
        let y = pv.scroll.get();
        let rows = pv.rows.get();
        let a = ((y / ROW_H) as usize).min(rows.len());
        let b = (((y + body.h) / ROW_H).ceil() as usize + 1).min(rows.len());
        let ratio = untracked(pixel_ratio);
        let size = (16.0 * ratio).round() as i32;
        for e in &rows[a..b.max(a)] {
            let key = e.key();
            if pv.icons.with_untracked(|i| i.contains_key(&key)) || !ASKED.with(|s| s.borrow_mut().insert(format!("{win}:{key}"))) {
                continue;
            }
            let path = e.path.clone();
            spawn(async move {
                let got = img::shell_thumb(path, size, true).await;
                ASKED.with(|s| s.borrow_mut().remove(&format!("{win}:{key}")));
                // dropped (never asked): asked again; no icon to be had: not asked again
                let Some(png) = got else { return };
                let src = png.and_then(|p| img::png_rgba(&p, size)).map(|px| img::src(px, ratio));
                pv.icons.update(|i| {
                    i.insert(key, src);
                });
            });
        }
    });

    let body_r = move || pv.rects().0;
    let ctl_r = move || pv.rects().1;
    let kind = computed(move || pv.body());
    let th = move || pv.thumb();

    let panel = view()
        .relative()
        .flex_none()
        .h_full()
        .overflow_hidden()
        .w(move || px(w.get()))
        .bg(c(|t| t.card))
        .cursor(move || {
            if pv.live.with(|l| l.is_some()) {
                Cursor::EwResize
            } else if pv.auto.with(|a| a.is_some()) {
                Cursor::NsResize
            } else if pv.hot.with(|h| h.is_some()) {
                Cursor::Pointer
            } else {
                Cursor::Auto
            }
        })
        .on_layout(move |b: &Bounds<Points>| {
            let size = (b.size.width.0, b.size.height.0);
            if pv.size.get_untracked() != size {
                pv.size.set(size);
            }
            let y = pv.scroll.get_untracked();
            pv.scroll_to(y);
        })
        .on_wheel(move |e: &WheelEvent| {
            pv.stop_auto();
            if !matches!(pv.shown.with_untracked(|s| s.body), Body::Text | Body::Dir) {
                return;
            }
            // three lines a notch (`wheel`); NSH's lines are already the system's lines per notch
            let notches = match e.delta {
                WheelDelta::Lines(p) => p.y / wheel_lines(),
                WheelDelta::Points(p) => p.y.0 / (16.0 * wheel_lines()),
            };
            pv.scroll_to(pv.scroll.get_untracked() + notches * 3.0 * pv.line());
        })
        .on_mouse_move(move |e: &MouseEvent| {
            pv.mouse_y.set(e.position.y.0);
            if e.pressed_button == Some(MouseButton::Middle) && pv.auto.get_untracked().is_none() {
                pv.start_auto(e.position.x.0, e.position.y.0);
            }
        })
        .on_mouse_up(move |e: &MouseEvent| {
            if e.button != Some(MouseButton::Middle) {
                return;
            }
            // held and dragged: stop on release; a quick click keeps scrolling until the next click
            match pv.auto.get_untracked() {
                Some(a) if a.moved || a.t0.elapsed() > Duration::from_millis(400) => pv.stop_auto(),
                Some(_) => {}
                None => pv.start_auto(e.position.x.0, e.position.y.0),
            }
        })
        .on_press_down(move |_: &PressEvent| pv.stop_auto())
        .on_context_menu(move |_: &ContextMenuEvent| pv.stop_auto());

    // a hairline along its left (the divider strip is the panel's own)
    let hairline = view().absolute().left(px(0.0)).top(px(0.0)).bottom(px(0.0)).w(px(1.0)).bg(c(|t| t.line));

    let title = label(move || SharedString::from(pv.shown.with(|s| s.title.clone())))
        .absolute()
        .left(move || px(body_r().x))
        .top(px(PAD))
        .w(move || px(body_r().w))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(c(|t| t.text));
    let detail = label(move || {
        SharedString::from(pv.shown.with(|s| if s.cut { format!("{} · first {} KB shown", s.detail, load::TEXT_MAX / 1024) } else { s.detail.clone() }))
    })
    .absolute()
    .left(move || px(body_r().x))
    .top(px(PAD + LH))
    .w(move || px(body_r().w))
    .text_color(c(|t| t.muted));

    // the body, clipped to its box
    let body = view()
        .absolute()
        .left(move || px(body_r().x))
        .top(move || px(body_r().y))
        .w(move || px(body_r().w))
        .h(move || px(body_r().h))
        .overflow_hidden()
        .child(dynamic(move || match kind.get() {
            Body::Note => note_body(pv).into_element(),
            Body::Text => text_body(pv).into_element(),
            Body::Dir => dir_body(pv).into_element(),
            Body::Picture | Body::Media => picture_body(pv).into_element(),
            Body::Anim => anim_body(pv).into_element(),
            Body::Handler => view().into_element(),
        }));

    // the window a preview handler or a video shows in: at the body while one does
    let hosted = move || {
        let s = pv.shown.with(|s| (s.body, s.audio));
        s.0 == Body::Handler || (s.0 == Body::Media && !s.1)
    };
    let host = nsh_core::element::native(nat::NAME)
        .prop("win", serde_json::json!(win))
        .prop("bg", move || serde_json::json!(if pv.shown.with(|s| s.body) == Body::Media { 0 } else { now().card }))
        .on_native_event(move |e: &NativeEvent| {
            if &*e.name == "changed" {
                let seq = pv.seq.get_untracked();
                spawn(async move {
                    pv.media_once(seq).await;
                });
            }
        })
        .absolute()
        .left(move || px(body_r().x))
        .top(move || px(body_r().y))
        .w(move || px(if hosted() { body_r().w } else { 0.0 }))
        .h(move || px(if hosted() { body_r().h } else { 0.0 }));

    // the scrollbar of a text or listing: its strip (16 wide) pages or grabs the thumb
    let grab = signal(None::<(f32, f32)>);
    let strip = view()
        .absolute()
        .right(px(0.0))
        .w(px(16.0))
        .top(move || px(body_r().y))
        .h(move || px(body_r().h))
        .pointer_events(move || if th().is_some() { PointerEvents::Auto } else { PointerEvents::None })
        .claim_touches(TouchClaim::on_start().ask(move |r: &ClaimRequest| {
            if untracked(th).is_some() {
                r.claim();
            }
        }))
        .keep_touches(true)
        .on_responder_grant(move |e: &ResponderEvent| {
            pv.stop_auto();
            let Some((top, len)) = untracked(th) else { return };
            let body = untracked(body_r);
            let y = e.location.y.0 + body.y;
            if y >= top && y < top + len {
                grab.set(Some((y - top, top)));
            } else {
                let page = body.h - pv.line();
                pv.scroll_to(pv.scroll.get_untracked() + if y < top { -page } else { page });
            }
        })
        .on_responder_move(move |e: &ResponderEvent| {
            let Some((_, top0)) = grab.get_untracked() else { return };
            let body = untracked(body_r);
            let len = untracked(th).map_or(24.0, |t| t.1);
            let free = (body.h - len).max(1.0);
            let t = ((top0 + e.gesture.delta.y.0 - body.y) / free).clamp(0.0, 1.0);
            pv.scroll_to(t * pv.max_scroll());
        })
        .on_responder_release(move |_: &ResponderEvent| grab.set(None))
        .on_responder_terminate(move |_: &ResponderEvent| grab.set(None));
    let thumb_v = view()
        .absolute()
        .right(px(3.0))
        .w(move || px(if grab.with(|g| g.is_some()) { 7.0 } else { 4.0 }))
        .top(move || px(th().map_or(0.0, |t| t.0)))
        .h(move || px(th().map_or(0.0, |t| t.1)))
        .rounded(move || px(if grab.with(|g| g.is_some()) { 3.5 } else { 2.0 }))
        .bg(move || hex(now().muted).opacity(if th().is_none() { 0.0 } else if grab.with(|g| g.is_some()) { 0.9 } else { 0.45 }))
        .pointer_events(PointerEvents::None);

    // middle-click autoscroll's anchor
    let auto_mark = canvas(move || {
        let Some(a) = pv.auto.get() else { return Painter::new() };
        let t = now();
        let (x, y) = (a.x, a.y);
        Painter::new()
            .global_alpha(0.95)
            .fill_color(hex(t.card))
            .begin_path()
            .arc(x, y, 13.0, 0.0, std::f32::consts::TAU)
            .fill()
            .global_alpha(1.0)
            .stroke_color(hex(t.muted))
            .line_width(1.0)
            .begin_path()
            .arc(x, y, 13.0, 0.0, std::f32::consts::TAU)
            .stroke()
            // ∧ over ∨ (`paint::chevron`'s shapes)
            .stroke_color(hex(t.text))
            .line_width(1.5)
            .line_cap(LineCap::Round)
            .line_join(LineJoin::Round)
            .begin_path()
            .move_to(x - 4.0, y - 3.0)
            .line_to(x, y - 7.0)
            .line_to(x + 4.0, y - 3.0)
            .move_to(x - 4.0, y + 3.0)
            .line_to(x, y + 7.0)
            .line_to(x + 4.0, y + 3.0)
            .stroke()
    })
    .absolute()
    .inset(px(0.0))
    .pointer_events(PointerEvents::None);

    panel
        .child(hairline)
        .child(title)
        .child(detail)
        .child(body)
        .child(host)
        .child(dynamic(move || (kind.get() == Body::Media).then(|| controls(pv, ctl_r))))
        .child(strip)
        .child(thumb_v)
        .child(auto_mark)
        .child(divider(pv))
}

/// `Body::Note`: the message, centred.
fn note_body(pv: Pv) -> impl IntoElement {
    label(move || SharedString::from(pv.shown.with(|s| s.msg)))
        .absolute()
        .left(px(0.0))
        .right(px(0.0))
        .top(move || px(((pv.rects().0.h - LH) / 2.0).floor()))
        .text_center()
        .text_color(c(|t| t.muted))
}

/// `Body::Text`: the page in Consolas, wrapped to the box (kept while the divider is dragged), scrolled.
fn text_body(pv: Pv) -> impl IntoElement {
    let tw = move || pv.live.get().unwrap_or_else(|| pv.rects().0.w);
    text(move || SharedString::from(pv.text.with(|t| t.as_str().to_owned())))
        .font_family("Consolas")
        .text_size(px(12.0))
        .line_height(nsh_core::LineHeight::Points(Points(LINE)))
        .text_color(c(|t| t.text))
        .absolute()
        .left(px(0.0))
        .top(move || px(-pv.scroll.get().round()))
        .w(move || px(tw()))
        .on_layout(move |b: &Bounds<Points>| {
            if pv.text_h.get_untracked() != b.size.height.0 {
                pv.text_h.set(b.size.height.0);
            }
        })
}

/// `Body::Dir`: the folder's rows (a pool of views over the scroll), each with its icon and size; a click opens it.
fn dir_body(pv: Pv) -> impl IntoElement {
    // the row under a point of the body (`row_at`)
    let row_at = move |x: f32, y: f32| {
        let (body, _) = pv.rects_untracked();
        if x < 0.0 || x >= body.w || y < 0.0 || y >= body.h {
            return None;
        }
        let i = (y + pv.scroll.get_untracked()) / ROW_H;
        (i >= 0.0).then_some(i as usize).filter(|&i| i < pv.rows.with_untracked(|r| r.len()))
    };
    let set_hot = move |h: Option<usize>| {
        if pv.hot.get_untracked() != h {
            pv.hot.set(h);
        }
    };
    let mut v = view()
        .absolute()
        .inset(px(0.0))
        .on_mouse_move(move |e: &MouseEvent| set_hot(row_at(e.position.x.0, e.position.y.0)))
        .on_mouse_leave(move |_: &MouseEvent| set_hot(None))
        .on_press_down(move |e: &PressEvent| pv.press.set(row_at(e.position.x.0, e.position.y.0)))
        .on_press(move |e: &PressEvent| {
            // a click on the row that was pressed opens it
            let at = row_at(e.position.x.0, e.position.y.0);
            if let Some(i) = pv.press.get_untracked().filter(|i| at == Some(*i)) {
                pv.press.set(None);
                if let Some(e) = pv.rows.with_untracked(|r| r.get(i).cloned()) {
                    open_path(pv.win, &e.path);
                }
            }
        });
    v = v.child(
        label("(empty)")
            .absolute()
            .left(px(0.0))
            .right(px(0.0))
            .top(px(8.0))
            .text_center()
            .text_color(c(|t| t.muted))
            .opacity(move || if pv.rows.with(|r| r.is_empty()) { 1.0_f32 } else { 0.0 }),
    );
    for k in 0..POOL {
        let index = move || (pv.scroll.get().round() / ROW_H).floor().max(0.0) as usize + k;
        let entry = computed(move || pv.rows.with(|r| r.get(index()).cloned()));
        let visible = move || {
            let top = index() as f32 * ROW_H - pv.scroll.get().round();
            entry.with(|e| e.is_some()) && top < pv.rects().0.h
        };
        let hot = move || pv.hot.get() == Some(index());
        let size_s = computed(move || entry.with(|e| e.as_ref().filter(|e| !e.dir).map(|e| crate::support::fmt_size(e.size as i64)).unwrap_or_default()));
        let sw = move || size_s.with(|s| if s.is_empty() { 0.0 } else { text_w(s) });
        let rw = move || pv.rects().0.w - 10.0;
        let icon = computed(move || entry.with(|e| e.as_ref().and_then(|e| pv.icons.with(|i| i.get(&e.key()).cloned().flatten()))));
        let row = view()
            .absolute()
            .left(px(0.0))
            .top(move || px(index() as f32 * ROW_H - pv.scroll.get().round()))
            .h(px(ROW_H))
            .w(move || px(rw().max(0.0)))
            .opacity(move || if visible() { 1.0_f32 } else { 0.0 })
            .pointer_events(PointerEvents::None)
            .rounded(px(5.0))
            .bg(move || if hot() { hex(now().hl) } else { hex(now().card).opacity(0.0) })
            .child(dynamic(move || icon.get().map(|src| image(src).absolute().left(px(6.0)).top(px(((ROW_H - 16.0) / 2.0).floor())).w(px(16.0)).h(px(16.0)).pointer_events(PointerEvents::None))))
            .child(label(move || SharedString::from(size_s.get())).absolute().top(px(((ROW_H - LH) / 2.0).floor())).left(move || px(rw() - 8.0 - sw())).text_color(c(|t| t.muted)).pointer_events(PointerEvents::None))
            .child(
                view()
                    .absolute()
                    .left(px(28.0))
                    .top(px(0.0))
                    .h(px(ROW_H))
                    .w(move || px((rw() - 16.0 - sw() - 28.0).max(0.0)))
                    .overflow_hidden()
                    .pointer_events(PointerEvents::None)
                    .child(label(move || SharedString::from(entry.with(|e| e.as_ref().map(|e| e.name.clone()).unwrap_or_default()))).absolute().left(px(2.0)).top(px(((ROW_H - LH) / 2.0).floor())).text_color(c(|t| t.text))),
            );
        v = v.child(row);
    }
    v
}

/// The picture contained and centred in `bx` (never enlarged): its box.
fn contain(bx: Rect, pw: f32, ph: f32) -> Rect {
    let k = (bx.w / pw.max(1.0)).min(bx.h / ph.max(1.0)).min(1.0);
    let (dw, dh) = ((pw * k).round(), (ph * k).round());
    Rect::new(((bx.w - dw) / 2.0).floor(), ((bx.h - dh) / 2.0).floor(), dw, dh)
}

/// `Body::Picture` / `Body::Media`: the picture (for audio: the album art, else the file's icon), contained and
/// centred, and a note under it.
fn picture_body(pv: Pv) -> impl IntoElement {
    let note = move || pv.shown.with(|s| s.note);
    let bx = move || {
        let b = pv.rects().0;
        Rect { x: 0.0, y: 0.0, w: b.w, h: if note().is_empty() { b.h } else { b.h - 2.0 * LH } }
    };
    let at = move || {
        let ratio = pixel_ratio().max(0.01);
        pv.pic.with(|p| p.as_ref().map(|p| (p.w as f32 / ratio, p.h as f32 / ratio))).map(|(w, h)| {
            // dragging the divider: the picture decoded before stretches with the box
            contain(bx(), w, h)
        })
    };
    let shows = move || pv.shown.with(|s| s.body == Body::Picture || s.audio);
    view()
        .absolute()
        .inset(px(0.0))
        .child(dynamic(move || {
            pv.pic.get().filter(|_| shows()).map(|p| {
                image(p.src)
                    .absolute()
                    .left(move || px(at().map_or(0.0, |r| r.x)))
                    .top(move || px(at().map_or(0.0, |r| r.y)))
                    .w(move || px(at().map_or(0.0, |r| r.w)))
                    .h(move || px(at().map_or(0.0, |r| r.h)))
            })
        }))
        .child(
            label(move || SharedString::from(note()))
                .absolute()
                .left(px(0.0))
                .right(px(0.0))
                .top(move || px(pv.rects().0.h - LH - 4.0))
                .text_center()
                .text_color(c(|t| t.muted)),
        )
}

/// `Body::Anim`: the GIF's frame on screen, contained and centred.
fn anim_body(pv: Pv) -> impl IntoElement {
    let at = move || {
        let ratio = pixel_ratio().max(0.01);
        let b = pv.rects().0;
        pv.gif.with(|g| g.as_ref().map(|g| contain(Rect::new(0.0, 0.0, b.w, b.h), g.1 as f32 / ratio, g.2 as f32 / ratio)))
    };
    view().absolute().inset(px(0.0)).child(dynamic(move || {
        pv.gif.get().map(|g| {
            image(g.0)
                .absolute()
                .left(move || px(at().map_or(0.0, |r| r.x)))
                .top(move || px(at().map_or(0.0, |r| r.y)))
                .w(move || px(at().map_or(0.0, |r| r.w)))
                .h(move || px(at().map_or(0.0, |r| r.h)))
        })
    }))
}

/// The media bar: ▶ / ❚❚, the seek bar, the time, then the speaker (mute) and the volume.
fn controls(pv: Pv, ctl_r: impl Fn() -> Rect + Copy + 'static) -> impl IntoElement {
    // in the bar's own coordinates
    let local = move |r: Rect| {
        let c = ctl_r();
        Rect { x: r.x - c.x, y: r.y - c.y, ..r }
    };
    let glyph = |s: &'static str| text(s).font_family("Segoe MDL2 Assets").text_size(px(14.0)).whitespace_nowrap().pointer_events(PointerEvents::None);
    let playing = move || pv.media.with(|m| m.t.playing);
    let v = move || pv.media.with(|m| if m.muted { 0.0 } else { m.vol });
    let speaker = move || {
        let v = v();
        if v <= 0.0 {
            "\u{E74F}"
        } else if v < 0.34 {
            "\u{E993}"
        } else if v < 0.67 {
            "\u{E994}"
        } else {
            "\u{E995}"
        }
    }; // mute, volume 1–3
    let centred = move |r: Rect| {
        let r = local(r);
        view().absolute().left(px(r.x)).top(px(r.y)).w(px(r.w)).h(px(r.h)).items_center().justify_center().pointer_events(PointerEvents::None)
    };
    let pb = move || local(play_btn(ctl_r()));
    let mb = move || local(mute_btn(ctl_r()));
    let time = move || {
        let t = pv.media.with(|m| m.t);
        if t.dur > 0.0 {
            format!("{} / {}", load::clock(t.pos), load::clock(t.dur))
        } else {
            "…".into()
        }
    };
    view()
        .absolute()
        .left(move || px(ctl_r().x))
        .top(move || px(ctl_r().y))
        .w(move || px(ctl_r().w))
        .h(move || px(ctl_r().h))
        .claim_touches(TouchClaim::on_start().ask(move |r: &ClaimRequest| r.claim()))
        .keep_touches(true)
        .on_responder_grant(move |e: &ResponderEvent| {
            pv.stop_auto();
            let c = untracked(ctl_r);
            let (x, y) = (e.location.x.0 + c.x, e.location.y.0 + c.y);
            let wide = |t: Rect| Rect { x: t.x - 8.0, w: t.w + 16.0, ..t };
            if play_btn(c).contains(x, y) {
                pv.toggle();
            } else if mute_btn(c).contains(x, y) {
                pv.mute();
            } else if wide(track(c)).contains(x, y) {
                pv.media.update(|m| m.drag = Some(Bar::Seek));
                pv.seek(x);
            } else if wide(vol_track(c)).contains(x, y) {
                pv.media.update(|m| m.drag = Some(Bar::Volume));
                pv.volume(x);
            }
        })
        .on_responder_move(move |e: &ResponderEvent| {
            let c = untracked(ctl_r);
            let x = e.location.x.0 + c.x;
            match pv.media.with_untracked(|m| m.drag) {
                Some(Bar::Seek) => pv.seek(x),
                Some(Bar::Volume) => pv.volume(x),
                None => {}
            }
        })
        .on_responder_release(move |_: &ResponderEvent| pv.media.update(|m| m.drag = None))
        .on_responder_terminate(move |_: &ResponderEvent| pv.media.update(|m| m.drag = None))
        // the play button's box
        .child(
            view()
                .absolute()
                .left(move || px(pb().x))
                .top(move || px(pb().y))
                .w(move || px(pb().w))
                .h(move || px(pb().h))
                .rounded(px(6.0))
                .border(px(1.0))
                .bg(c(|t| t.bg))
                .border_color(c(|t| t.line))
                .pointer_events(PointerEvents::None),
        )
        // the bars
        .child(
            canvas(move || {
                let t = now();
                let cr = ctl_r();
                let m = pv.media.get();
                let bar = |p: Painter, r: Rect, f: f64| {
                    let r = local(r);
                    let y = (r.y + r.h / 2.0).floor();
                    let x = r.x + (r.w as f64 * f.clamp(0.0, 1.0)) as f32;
                    p.global_alpha(0.35)
                        .fill_color(hex(t.muted))
                        .begin_path()
                        .round_rect(bounds(point(px(r.x), px(y - 2.0)), size(px(r.w), px(4.0))), px(2.0))
                        .fill()
                        .global_alpha(1.0)
                        .fill_color(hex(t.accent))
                        .begin_path()
                        .round_rect(bounds(point(px(r.x), px(y - 2.0)), size(px((x.max(r.x + 4.0) - r.x).max(0.0)), px(4.0))), px(2.0))
                        .fill()
                        .begin_path()
                        .arc(x, y, 6.0, 0.0, std::f32::consts::TAU)
                        .fill()
                };
                let f = if m.t.dur > 0.0 { m.t.pos / m.t.dur } else { 0.0 };
                let p = bar(Painter::new(), track(cr), f);
                bar(p, vol_track(cr), if m.muted { 0.0 } else { m.vol as f64 })
            })
            .absolute()
            .inset(px(0.0))
            .pointer_events(PointerEvents::None),
        )
        .child(dynamic(move || {
            let p = playing();
            centred(play_btn(untracked(ctl_r))).child(glyph(if p { "\u{E769}" } else { "\u{E768}" }).text_color(c(|t| t.text)))
        }))
        .child(
            label(move || SharedString::from(time()))
                .absolute()
                .left(move || px(local(track(ctl_r())).right() + 12.0))
                .top(move || px(((ctl_r().h - LH) / 2.0).floor()))
                .text_color(c(|t| t.muted))
                .pointer_events(PointerEvents::None),
        )
        .child(
            view()
                .absolute()
                .left(move || px(mb().x))
                .top(move || px(mb().y))
                .w(move || px(mb().w))
                .h(move || px(mb().h))
                .items_center()
                .justify_center()
                .pointer_events(PointerEvents::None)
                .child(
                    text(move || SharedString::from(speaker()))
                        .font_family("Segoe MDL2 Assets")
                        .text_size(px(14.0))
                        .whitespace_nowrap()
                        .pointer_events(PointerEvents::None)
                        .text_color(move || hex(if pv.media.with(|m| m.muted) { now().muted } else { now().text })),
                ),
        )
}

/// The divider strip at the panel's left: its grip (the middle quarter, lit while the pointer is along the strip
/// or dragging) sizes the panel.
fn divider(pv: Pv) -> impl IntoElement {
    let grip_r = move || {
        let h = pv.size.get().1;
        let (x, y, half) = (GAP / 2.0, (h / 2.0).floor(), (h / 8.0).floor());
        Rect::ltrb(x - 2.0, y - half, x + 2.0, y + half)
    };
    let set_hot = move |on: bool| {
        if pv.gap_hot.get_untracked() != on {
            pv.gap_hot.set(on);
            pv.fade_grip();
        }
    };
    view()
        .absolute()
        .left(px(0.0))
        .top(px(0.0))
        .bottom(px(0.0))
        .w(px(GAP))
        .tooltip(dynamic(move || tip(crate::i18n::t("tip.split"))).into_element())
        .on_mouse_enter(move |_: &MouseEvent| set_hot(true))
        .on_mouse_leave(move |_: &MouseEvent| set_hot(false))
        .child(
            view()
                .absolute()
                .left(move || px(grip_r().x))
                .top(move || px(grip_r().y))
                .w(move || px(grip_r().w))
                .h(move || px(grip_r().h))
                .rounded(px(2.0))
                .bg(c(|t| t.accent))
                .opacity(move || {
                    let a = pv.grip.get();
                    if pv.live.with(|l| l.is_some()) {
                        1.0
                    } else {
                        a * a * (3.0 - 2.0 * a)
                    }
                })
                .pointer_events(PointerEvents::None),
        )
        // only the grip drags
        .child(
            view()
                .absolute()
                .left(px(0.0))
                .w(px(GAP))
                .top(move || px(grip_r().y))
                .h(move || px(grip_r().h))
                .cursor(move || if pv.gap_hot.get() || pv.live.with(|l| l.is_some()) { Cursor::EwResize } else { Cursor::Auto })
                .claim_touches(TouchClaim::on_start().ask(move |r: &ClaimRequest| r.claim()))
                .keep_touches(true)
                .on_responder_grant(move |_: &ResponderEvent| {
                    let w0 = pane_w(pv.win);
                    pv.live.set(Some(untracked(|| pv.rects().0.w)));
                    pv.grip.set(1.0);
                    pv.live.update(|_| {});
                    SPLIT.with(|s| s.set(w0));
                })
                .on_responder_move(move |e: &ResponderEvent| {
                    let w0 = SPLIT.with(|s| s.get());
                    let w = (w0 - e.gesture.delta.x.0).round().max(240.0) as i32;
                    if state::store().with_untracked(|s| s.prefs.pv_w) != w {
                        state::update_prefs(|p| p.pv_w = w);
                    }
                })
                .on_responder_release(move |_: &ResponderEvent| end_split(pv))
                .on_responder_terminate(move |_: &ResponderEvent| end_split(pv)),
        )
}

/// A tooltip's look (`pane.rs`'s): the card, its line, the 12 px text.
fn tip(s: impl Into<String>) -> AnyElement {
    let s: String = s.into();
    view()
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(4.0))
        .border(px(1.0))
        .bg(c(|t| t.card))
        .border_color(c(|t| t.line))
        .child(label(s).text_color(c(|t| t.text)))
        .into_element()
}

thread_local!(static SPLIT: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) });

/// The divider let go: saved, the text wrapped again at the new width, the grip fading out.
fn end_split(pv: Pv) {
    pv.live.set(None);
    super::save();
    pv.fade_grip();
}

/// A drag out was cancelled: what [`release`] let go of in window `win` shown again (`pv_key.clear()`,
/// `want_preview`).
pub(crate) fn reshow(win: WinId) {
    let Some(pv) = PVS.with(|m| m.borrow().get(&win).copied()) else { return };
    if untracked(|| width(win)) > 0.0 {
        pv.show(untracked(|| pv_target(win)));
    }
}
