//! A search switch right-clicked (`native_help.rs`): what it does, shown on names it would and wouldn't find with
//! it off and on, and the switch itself. Timestamps instead: a date filter to pick (which date; on, before, after
//! or between; a period or a calendar's days), written into the search box as `dm:`/`dc:`/`da:`.

use std::rc::Rc;

use chrono::{Datelike, Days, Local, Months, NaiveDate};
use nsh_core::prelude::*;

use super::super::state::{self, Rect, WinId};
use super::super::theme::{c, hex, now};
use super::{accent_button, at, at_r, col, ink, lh, line, mid, open, tw, wrapped, wrapped_h, Dialog, Place};
use crate::i18n::t;

const PAD: f32 = 20.0;
const HELP_W: f32 = 440.0;
const DATES_W: f32 = 360.0;

/// The switches as `chrome` numbers them (its `TOGGLES`).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Content,
    Tags,
    MatchCase,
    WholeWord,
    Regex,
    Diacritics,
    Timestamps,
}

impl Hit {
    fn of(k: usize) -> Hit {
        [Hit::Content, Hit::Tags, Hit::MatchCase, Hit::WholeWord, Hit::Regex, Hit::Diacritics].get(k).copied().unwrap_or(Hit::Timestamps)
    }
}

/// A switch's examples: (search, a file's name, what else it holds or "", found with the switch off, on).
type Example = (&'static str, &'static str, (&'static str, &'static str), bool, bool);

fn examples(h: Hit) -> &'static [Example] {
    const NONE: (&str, &str) = ("", "");
    match h {
        Hit::MatchCase => &[("Report", "report.pdf", NONE, true, false), ("Report", "Report 2026.pdf", NONE, true, true)],
        Hit::WholeWord => &[("cat", "concatenate.txt", NONE, true, false), ("cat", "cat photo.jpg", NONE, true, true)],
        Hit::Regex => &[(r"^IMG_\d+\.jpg$", "IMG_0042.jpg", NONE, false, true), ("a.c", "abc.txt", NONE, false, true)],
        Hit::Diacritics => &[("cafe", "Café menu.pdf", NONE, false, true), ("resume", "Résumé.docx", NONE, false, true), ("cafe", "cafe.txt", NONE, true, true)],
        Hit::Content => &[("invoice", "notes.txt", ("help.contains", "…the invoice is due Friday…"), false, true), ("invoice", "invoice-2026.pdf", NONE, true, true)],
        _ => &[("canon", "IMG_0042.jpg", ("help.camera", "Canon EOS R6"), false, true), ("beatles", "track01.mp3", ("help.artist", "The Beatles"), false, true)],
    }
}

fn title(h: Hit) -> &'static str {
    t(match h {
        Hit::Tags => "toolbar.metadata",
        Hit::Content => "toolbar.content",
        Hit::MatchCase => "toolbar.match_case",
        Hit::WholeWord => "toolbar.whole_word",
        Hit::Regex => "toolbar.regex",
        Hit::Diacritics => "toolbar.diacritics",
        Hit::Timestamps => "help.dates",
    })
}

fn tip(h: Hit) -> &'static str {
    t(match h {
        Hit::Tags => "tip.tags",
        Hit::Content => "tip.content",
        Hit::MatchCase => "tip.match_case",
        Hit::WholeWord => "tip.whole_word",
        Hit::Regex => "tip.regex",
        _ => "tip.diacritics",
    })
}

// the periods search knows by name: (keyword, label)
const PERIODS: [(&str, &str); 8] = [
    ("today", "help.today"),
    ("yesterday", "help.yesterday"),
    ("thisweek", "help.this_week"),
    ("lastweek", "help.last_week"),
    ("thismonth", "help.this_month"),
    ("lastmonth", "help.last_month"),
    ("thisyear", "help.this_year"),
    ("lastyear", "help.last_year"),
];
const FIELDS: [(&str, &str); 3] = [("dm:", "col.modified"), ("dc:", "help.created"), ("da:", "help.accessed")];
const MODES: [&str; 4] = ["help.on_day", "help.before", "help.after", "help.between"];

/// The days `PERIODS[k]` covers, first and last, as search reads them (weeks from Monday).
fn period(k: usize, today: NaiveDate) -> (NaiveDate, NaiveDate) {
    let day = |n: u64| today - Days::new(n);
    let monday = day(today.weekday().num_days_from_monday() as u64);
    let month = today.with_day(1).unwrap_or(today);
    let year = NaiveDate::from_ymd_opt(today.year(), 1, 1).unwrap_or(today);
    let before = |d: NaiveDate| d - Days::new(1);
    match k {
        0 => (today, today),
        1 => (day(1), day(1)),
        2 => (monday, monday + Days::new(6)),
        3 => (monday - Days::new(7), before(monday)),
        4 => (month, before(month + Months::new(1))),
        5 => (month - Months::new(1), before(month)),
        6 => (year, before(year + Months::new(12))),
        _ => (year - Months::new(12), before(year)),
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Pick {
    Day(NaiveDate),
    Month(NaiveDate), // its first day
    Period(usize),
    Range(NaiveDate, Option<NaiveDate>),
}

/// The filter for `field` (an index into `FIELDS`) in `mode` (on, before, after, between): `dm:2026-10-15`,
/// `dc:<thisweek`, `da:2026-10-01..2026-10-15`...
fn token(field: usize, mode: u8, pick: Pick) -> String {
    let op = match mode {
        1 => "<",
        2 => ">",
        _ => "",
    };
    let day = |d: NaiveDate| d.format("%Y-%m-%d").to_string();
    let v = match pick {
        Pick::Day(d) | Pick::Range(d, None) => format!("{op}{}", day(d)),
        Pick::Month(m) => format!("{op}{}", m.format("%Y-%m")),
        Pick::Period(k) => format!("{op}{}", PERIODS[k].0),
        Pick::Range(a, Some(b)) => format!("{}..{}", day(a.min(b)), day(a.max(b))),
    };
    format!("{}{v}", FIELDS[field].0)
}

/// `q` without its `prefix` filters (`dm:`...), with `add` at the end instead.
fn with_filter(q: &str, prefix: &str, add: Option<&str>) -> String {
    let mut out: Vec<&str> = q.split(' ').filter(|s| !s.to_lowercase().starts_with(prefix)).collect();
    while out.last() == Some(&"") {
        out.pop();
    }
    out.extend(add);
    out.join(" ").trim_start().to_string()
}

fn wz(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// A locale's string (`what` a LOCALE_ constant) for the app's language, or the user's when Windows lacks it.
fn locale(what: u32, user: bool) -> String {
    use windows_sys::Win32::Globalization::GetLocaleInfoEx;
    let mut b = [0u16; 80];
    let lang = wz(&crate::i18n::lang());
    // SAFETY: an 80-character buffer, its size given.
    unsafe {
        let mut n = if user { 0 } else { GetLocaleInfoEx(lang.as_ptr(), what, b.as_mut_ptr(), 80) };
        if n <= 1 {
            n = GetLocaleInfoEx(std::ptr::null(), what, b.as_mut_ptr(), 80);
        }
        String::from_utf16_lossy(&b[..(n.max(1) - 1) as usize])
    }
}

/// "October 2026", as the app's language writes a month.
fn month_name(m: NaiveDate) -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::Globalization::GetDateFormatEx;
    let st = SYSTEMTIME { wYear: m.year() as u16, wMonth: m.month() as u16, wDayOfWeek: 0, wDay: 1, wHour: 0, wMinute: 0, wSecond: 0, wMilliseconds: 0 };
    let mut b = [0u16; 80];
    let lang = wz(&crate::i18n::lang());
    // SAFETY: an 80-character buffer, its size given; the date is a plain struct.
    let s = unsafe {
        let mut n = GetDateFormatEx(lang.as_ptr(), 8, &st, std::ptr::null(), b.as_mut_ptr(), 80, std::ptr::null()); // DATE_YEARMONTH
        if n <= 1 {
            n = GetDateFormatEx(std::ptr::null(), 8, &st, std::ptr::null(), b.as_mut_ptr(), 80, std::ptr::null());
        }
        String::from_utf16_lossy(&b[..(n.max(1) - 1) as usize])
    };
    let mut c = s.chars();
    c.next().map_or(s.clone(), |f| f.to_uppercase().chain(c).collect()) // "octobre 2026" → "Octobre 2026"
}

/// Switch `h` of window `win` is on (tracked): Timestamps is a setting, the others the focused pane's.
fn is_on(win: WinId, h: Hit) -> bool {
    if h == Hit::Timestamps {
        return state::store().with(|s| s.prefs.timestamps);
    }
    let Some(a) = state::focus_of(win).and_then(state::pane).map(|p| p.args) else { return false };
    match h {
        Hit::Content => a.content,
        Hit::Tags => a.tags,
        Hit::MatchCase => a.match_case,
        Hit::WholeWord => a.whole_word,
        Hit::Regex => a.regex,
        _ => a.diacritics,
    }
}

/// The search box's `prefix` filters replaced by `add` (or just gone): searched again as typed.
fn put_filter(win: WinId, prefix: &str, add: Option<&str>) {
    let Some(id) = state::focus_untracked(win) else { return };
    let Some(q) = state::pane_untracked(id).map(|p| p.args.q) else { return };
    super::super::search::set_query(id, &with_filter(&q, prefix, add));
}

// ---- the window ---------------------------------------------------------------------------------------------

/// The help for search switch `k` (`chrome`'s toggle index; 6, Timestamps: the date filter), under its button at
/// `at` (window `win`'s points), kept on its screen.
pub(crate) fn help(win: WinId, k: usize, at: Rect) {
    let what = Hit::of(k);
    let (w, h) = if what == Hit::Timestamps { (DATES_W, DATE_H) } else { (HELP_W, help_lay(what).height) };
    let place = match super::owner_bounds(win) {
        Some((b, _)) => {
            let (px_, py) = (b.origin.x.0 + at.x, b.origin.y.0 + at.bottom());
            let wa = super::work_area(px_, py).map_or((f32::MIN / 4.0, f32::MIN / 4.0, f32::MAX / 4.0, f32::MAX / 4.0), |a| (a.origin.x.0, a.origin.y.0, a.origin.x.0 + a.size.width.0, a.origin.y.0 + a.size.height.0));
            let x = px_.min(wa.2 - w - 8.0).max(wa.0 + 8.0);
            let mut y = py + 6.0;
            if y + h > wa.3 - 8.0 {
                y = (py - at.h - 6.0 - h).max(wa.1 + 8.0); // no room below: above it
            }
            Place::At(x, y)
        }
        None => Place::Parent,
    };
    open(
        Dialog { kind: "help", owner: win, title: title(what).to_string(), w, h, place, drag_h: 0.0, keep: false },
        move |_| {
            // opened by itself (`mosaic --switch-help=N`): its window goes with it
            if std::env::args().any(|a| a.starts_with("--switch-help")) {
                super::close_owner(win);
            }
        },
        move |me| {
            let close: Rc<dyn Fn()> = Rc::new(move || me.close());
            if what == Hit::Timestamps {
                dates(win, close)
            } else {
                help_body(win, what)
            }
        },
    );
}

/// The date filter, under the Timestamps button at `at` (`help(win, 6, at)`).
#[allow(dead_code)]
pub(crate) fn date_picker(win: WinId, at: Rect) {
    help(win, 6, at)
}

/// The band along the top that drags the window, holding the switch (which stays pressable in it).
fn title_band(w: f32, sw: impl IntoElement) -> View {
    at(0.0, 0.0, w, 50.0).window_drag(true).child(sw)
}

/// The switch (`paint_switch`) at `r`, for switch `h`; `hot` shared with what else turns it (the dates' label).
fn switch(win: WinId, h: Hit, r: Rect, hot: Signal<bool>) -> View {
    at_r(r)
        .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
        .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
        .on_press(move |_: &PressEvent| super::super::chrome::flip(win, if h == Hit::Timestamps { 6 } else { h as usize }))
        .child(
            canvas(move || {
                let (th, on, hot) = (now(), is_on(win, h), hot.get());
                let rad = r.h / 2.0;
                let box_ = Rect::new(0.0, 0.0, r.w, r.h);
                let p = if on {
                    super::rrect(Painter::new(), box_, rad, Some(hex(th.accent)), None)
                } else {
                    super::rrect(Painter::new(), box_, rad, Some(hex(if hot { th.row } else { th.card })), Some(hex(th.muted)))
                };
                let k = rad - 5.0 + if hot { 1.0 } else { 0.0 };
                let cx = if on { r.w - rad } else { rad };
                super::circle(p, cx, r.h / 2.0, k, hex(if on { ink(th.accent) } else { th.muted }))
            })
            .absolute()
            .inset(px(0.0)),
        )
}

// ---- a switch's help ----------------------------------------------------------------------------------------

/// Where the help's parts start: the description, the note, the examples' heading, their first row; its height.
struct HelpLay {
    desc: f32,
    note: f32,
    head: f32,
    rows: f32,
    height: f32,
}

fn help_lay(what: Hit) -> HelpLay {
    let inner = HELP_W - 2.0 * PAD;
    let tall = |s: &str| wrapped_h(s, 12.0, false, inner);
    let desc = 18.0 + lh(17.0) + 10.0;
    let note = desc + tall(tip(what)) + 8.0;
    let head = note + if what == Hit::Regex { tall(t("help.regex_note")) + 14.0 } else { 6.0 };
    let rows = head + lh(12.0) + 10.0 + 20.0;
    let height = rows + examples(what).iter().map(row_h).sum::<f32>() + (PAD - 4.0);
    HelpLay { desc, note, head, rows, height }
}

fn row_h(e: &Example) -> f32 {
    if e.2 .0.is_empty() {
        36.0
    } else {
        48.0
    }
}

fn help_body(win: WinId, what: Hit) -> AnyElement {
    let (l, r) = (PAD, HELP_W - PAD);
    let lay = help_lay(what);
    let reg = lh(12.0);
    let on = move || is_on(win, what);
    let mut v = view().absolute().inset(px(0.0));
    v = v.child(at(l, 18.0, r - l - 48.0, lh(17.0)).child(line(title(what), 17.0, true).text_color(col(|t| t.text))));
    v = v.child(at(l, lay.desc, r - l, lay.note - 8.0 - lay.desc).child(wrapped(tip(what), 12.0, false).text_color(col(|t| t.text))));
    if what == Hit::Regex {
        v = v.child(at(l, lay.note, r - l, lay.head - 14.0 - lay.note).child(wrapped(t("help.regex_note"), 12.0, false).text_color(col(|t| t.muted))));
    }
    v = v.child(at(l, lay.head, r - l, reg).child(line(t("help.examples"), 12.0, true).text_color(col(|t| t.text))));
    // columns: what's searched, the file, found with the switch off, on (the one in force stands out)
    let (file_x, off_x, on_x) = (l + 150.0, r - 96.0, r - 34.0);
    let band = 26.0;
    let all: f32 = examples(what).iter().map(row_h).sum();
    v = v.child(at(0.0, 0.0, HELP_W, lay.height).pointer_events(PointerEvents::None).child(
        canvas(move || {
            let x = if on() { on_x } else { off_x };
            super::rrect(Painter::new(), Rect::ltrb(x - band, lay.rows - 24.0, x + band, lay.rows + all), 6.0, Some(hex(now().accent).opacity(0.08)), None)
        })
        .absolute()
        .inset(px(0.0)),
    ));
    let hy = lay.rows - 20.0;
    v = v.child(at(l, hy, 140.0, lh(9.0)).child(line(t("help.search"), 9.0, false).text_color(col(|t| t.muted))));
    v = v.child(at(file_x, hy, off_x - file_x, lh(9.0)).child(line(t("help.file"), 9.0, false).text_color(col(|t| t.muted))));
    for (x, label, of_on) in [(off_x, t("help.off"), false), (on_x, t("help.on"), true)] {
        // centred on its column; semibold and in the accent while in force
        v = v.child(dynamic(move || {
            let now_ = on() == of_on;
            let (size, semi) = if now_ { (12.0, true) } else { (9.0, false) };
            let w = tw(label, size, semi);
            at((x - (w / 2.0).trunc()).trunc(), hy, w + 1.0, lh(size)).child(line(label, size, semi).text_color(move || hex(if now_ { now().accent } else { now().muted })))
        }));
    }
    let mut y = lay.rows;
    for e in examples(what) {
        let h = row_h(e);
        v = v.child(at(l, y, r - l, 1.0).bg(c(|t| t.line)));
        let detail = !e.2 .0.is_empty();
        let ty = y + ((h - if detail { 2.0 * reg } else { reg }) / 2.0).trunc();
        // the search, as typed, in a box of its own
        let qw = tw(e.0, 12.0, false).min(file_x - l - 28.0);
        let qy = y + ((h - reg) / 2.0).trunc() - 4.0;
        v = v.child(
            at(l, qy, qw + 16.0, reg + 8.0)
                .rounded(px(4.0))
                .border(px(1.0))
                .bg(c(|t| t.row))
                .border_color(c(|t| t.line))
                .child(at(8.0, 3.0, qw + 1.0, reg).child(line(e.0, 12.0, false).text_color(col(|t| t.text)))),
        );
        let fw = off_x - band - file_x - 4.0;
        v = v.child(at(file_x, ty, fw, reg).child(line(e.1, 12.0, false).text_color(col(|t| t.text))));
        if detail {
            let s = t(e.2 .0).replace("{t}", e.2 .1);
            v = v.child(at(file_x, ty + reg, fw, lh(9.0)).child(line(s, 9.0, false).text_color(col(|t| t.muted))));
        }
        let cy = y + (h / 2.0).trunc();
        let (off_found, on_found) = (e.3, e.4);
        v = v.child(at(0.0, 0.0, HELP_W, lay.height).pointer_events(PointerEvents::None).child(
            canvas(move || {
                let (th, on) = (now(), on());
                let mut p = Painter::new();
                for (x, found, now_) in [(off_x, off_found, !on), (on_x, on_found, on)] {
                    let c = hex(if !now_ { th.muted } else if found { th.accent } else { th.text });
                    p = if found {
                        let k = 6.0;
                        super::lines(p, &[(x - k, cy), (x - k * 0.3, cy + k * 0.7), (x + k, cy - k * 0.7)], c, 2.0)
                    } else {
                        let k = 4.0;
                        let p = super::lines(p, &[(x - k, cy - k), (x + k, cy + k)], c, 2.0);
                        super::lines(p, &[(x - k, cy + k), (x + k, cy - k)], c, 2.0)
                    };
                }
                p
            })
            .absolute()
            .inset(px(0.0)),
        ));
        y += h;
    }
    // the title's band, with the switch right of the title
    let cy = 18.0 + (lh(17.0) / 2.0).trunc();
    let sw = Rect::new(r - 36.0, cy - 10.0, 36.0, 20.0);
    v = v.child(title_band(HELP_W, switch(win, what, sw, signal(false))));
    v.into_element()
}

// ---- the date filter ----------------------------------------------------------------------------------------

// the date filter's layout, in points from the top
const DATE_FIELD: f32 = 58.0;
const DATE_MODE: f32 = 98.0;
const DATE_CHIPS: f32 = 142.0;
const DATE_CAL: f32 = 212.0;
const DATE_GRID: f32 = 268.0;
const DATE_TOKEN: f32 = DATE_GRID + 6.0 * 32.0 + 12.0;
const DATE_TRACK: f32 = DATE_TOKEN + 34.0 + 14.0;
const DATE_FOOT: f32 = DATE_TRACK + 20.0 + 32.0;
const DATE_H: f32 = DATE_FOOT + 32.0 + PAD;

/// The date filter's state.
#[derive(Clone, Copy)]
struct Dates {
    field: Signal<usize>,
    mode: Signal<u8>,
    month: Signal<NaiveDate>, // the first of the month shown
    pick: Signal<Option<Pick>>,
    /// The day under the pointer (a range's end being chosen lights up to it).
    hover: Signal<Option<NaiveDate>>,
    today: NaiveDate,
    first: u32, // the week's first day, 0 Monday (the user's own setting)
}

impl Dates {
    /// The calendar `n` months on.
    fn turn(&self, n: i32) {
        let m = self.month.get_untracked();
        let to = if n > 0 { m.checked_add_months(Months::new(n as u32)) } else { m.checked_sub_months(Months::new(-n as u32)) };
        self.month.set(to.unwrap_or(m));
    }

    /// Day cell `i`'s date (row-major, 6 rows of 7).
    fn cell_day(&self, i: usize) -> NaiveDate {
        let m = self.month.get();
        let lead = (m.weekday().num_days_from_monday() + 7 - self.first) % 7;
        m - Days::new(lead as u64) + Days::new(i as u64)
    }

    /// The days to light: the pick's (the range so far up to the hovered day, while its end is being chosen).
    fn lit(&self) -> Option<(NaiveDate, NaiveDate)> {
        let span = |a: NaiveDate, b: NaiveDate| (a.min(b), a.max(b));
        Some(match self.pick.get()? {
            Pick::Day(x) => (x, x),
            Pick::Month(m) => (m, m + Months::new(1) - Days::new(1)),
            Pick::Period(k) => period(k, self.today),
            Pick::Range(a, Some(b)) => span(a, b),
            Pick::Range(a, None) => match self.hover.get() {
                Some(h) => span(a, h),
                None => (a, a),
            },
        })
    }

    fn set_mode(&self, m: u8) {
        let p = match (self.pick.get_untracked(), m == 3) {
            (Some(Pick::Day(x)), true) => Some(Pick::Range(x, None)),
            (Some(Pick::Range(a, _)), false) => Some(Pick::Day(a)),
            (Some(Pick::Month(_) | Pick::Period(_)), true) => None,
            (p, _) => p,
        };
        self.pick.set(p);
        self.mode.set(m);
    }

    fn day(&self, x: NaiveDate) {
        let p = match (self.mode.get_untracked(), self.pick.get_untracked()) {
            (3, Some(Pick::Range(a, None))) => Pick::Range(a, Some(x)),
            (3, _) => Pick::Range(x, None),
            _ => Pick::Day(x),
        };
        self.pick.set(Some(p));
        if x.month() != self.month.get_untracked().month() {
            self.month.set(x.with_day(1).unwrap_or(x)); // a day of the month before or after: that month
        }
    }
}

/// Segment `i` of `n` in the row at `top`.
fn seg(top: f32, i: usize, n: usize) -> Rect {
    let (l, r) = (PAD, DATES_W - PAD);
    let i = i as i32;
    let x = super::edge(l, r, i, n as i32) - (i > 0) as i32 as f32;
    Rect::new(x, top, super::edge(l, r, i + 1, n as i32) - x, 30.0)
}

fn chip(k: usize) -> Rect {
    let (l, r, gap) = (PAD, DATES_W - PAD, 6.0);
    let (col, row) = ((k % 4) as i32, (k / 4) as i32);
    let edge = |i: i32| l + ((r - l + gap) as i32 * i / 4) as f32;
    let top = DATE_CHIPS + row as f32 * 32.0;
    Rect::new(edge(col), top, edge(col + 1) - gap - edge(col), 26.0)
}

fn nav(next: bool) -> Rect {
    let (l, r, s) = (PAD, DATES_W - PAD, 28.0);
    Rect::new(if next { r - s } else { l }, DATE_CAL, s, s)
}

fn cell(i: usize) -> Rect {
    let (col, row) = ((i % 7) as i32, (i / 7) as i32);
    let (x0, x1) = (super::edge(PAD, DATES_W - PAD, col, 7), super::edge(PAD, DATES_W - PAD, col + 1, 7));
    Rect::new(x0, DATE_GRID + row as f32 * 32.0, x1 - x0, 32.0)
}

fn dates(win: WinId, close: Rc<dyn Fn()>) -> AnyElement {
    let today = Local::now().date_naive();
    let names: Vec<String> = (0..7).map(|i| locale(0x60 + i, false)).collect(); // LOCALE_SSHORTESTDAYNAME1.., Monday on
    let d = Dates {
        field: signal(0),
        mode: signal(0),
        month: signal(today.with_day(1).unwrap_or(today)),
        pick: signal(None),
        hover: signal(None),
        today,
        first: locale(0x100C, true).parse().unwrap_or(0) % 7, // LOCALE_IFIRSTDAYOFWEEK
    };
    let (l, r) = (PAD, DATES_W - PAD);
    let reg = lh(12.0);
    let add = {
        let close = close.clone();
        Rc::new(move || {
            if let Some(p) = d.pick.get_untracked() {
                let f = d.field.get_untracked();
                put_filter(win, FIELDS[f].0, Some(&token(f, d.mode.get_untracked(), p)));
                close();
            }
        })
    };
    {
        let add = add.clone();
        on_key("enter", move |_| add());
        on_key("pageup", move |_| d.turn(-1));
        on_key("pagedown", move |_| d.turn(1));
    }
    let mut v = view().absolute().inset(px(0.0)).on_wheel(move |e: &WheelEvent| {
        let n = super::notches(e);
        if n != 0.0 {
            d.turn(if n < 0.0 { -1 } else { 1 });
        }
    });
    v = v.child(at(l, 18.0, r - l, lh(17.0)).child(line(title(Hit::Timestamps), 17.0, true).text_color(col(|t| t.text))));
    // which date, then on / before / after / between: segments, the chosen over the others so its accent wins the
    // shared edges
    let rows: [(f32, Vec<&'static str>, bool); 2] = [(DATE_FIELD, FIELDS.iter().map(|f| t(f.1)).collect(), true), (DATE_MODE, MODES.iter().map(|m| t(m)).collect(), false)];
    for (top, labels, is_field) in rows {
        let n = labels.len();
        for (i, label) in labels.into_iter().enumerate() {
            let rc = seg(top, i, n);
            let sel = move || if is_field { d.field.get() == i } else { d.mode.get() as usize == i };
            let hot = signal(false);
            v = v.child(
                super::segment(rc, i == 0, i + 1 == n, sel, Some(|t| t.row))
                    .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
                    .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
                    .on_press(move |_: &PressEvent| {
                        if is_field {
                            d.field.set(i);
                        } else {
                            d.set_mode(i as u8);
                        }
                    }),
            );
            v = v.child(mid(rc, dynamic(move || line(label, 12.0, sel()).text_color(move || hex(if sel() { now().accent } else if hot.get() { now().text } else { now().muted })))).z_index(2));
        }
    }
    // the named periods: pills
    for (k, (_, key)) in PERIODS.iter().enumerate() {
        let rc = chip(k);
        let on = move || d.pick.get() == Some(Pick::Period(k));
        let hot = signal(false);
        let label = t(key);
        let small = tw(label, 12.0, false) > rc.w - 10.0;
        v = v.child(
            at_r(rc)
                .rounded(px(rc.h / 2.0))
                .border(px(1.0))
                .bg(move || hex(if on() { now().accent } else if hot.get() { now().row } else { now().card }))
                .border_color(move || hex(if on() { now().accent } else { now().line }))
                .flex_row()
                .items_center()
                .justify_center()
                .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
                .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
                .on_press(move |_: &PressEvent| {
                    if d.mode.get_untracked() == 3 {
                        d.mode.set(0);
                    }
                    d.pick.set(Some(Pick::Period(k)));
                })
                .child(line(label, if small { 9.0 } else { 12.0 }, false).max_w(px(rc.w - 6.0)).text_color(move || hex(if on() { ink(now().accent) } else { now().text }))),
        );
    }
    // the month: ‹ October 2026 › (the name picks the whole month)
    for next in [false, true] {
        let rc = nav(next);
        let hot = signal(false);
        v = v.child(
            at_r(rc)
                .rounded(px(6.0))
                .bg(move || hex(now().row).opacity(if hot.get() { 1.0 } else { 0.0 }))
                .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
                .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
                .on_press(move |_: &PressEvent| d.turn(if next { 1 } else { -1 }))
                .child(
                    canvas(move || {
                        let (cx, cy, s) = (rc.w / 2.0, rc.h / 2.0, 4.0);
                        let k = if next { -1.0 } else { 1.0 };
                        super::lines(Painter::new(), &[(cx + k * s / 1.6, cy - s), (cx - k * s / 1.6, cy), (cx + k * s / 1.6, cy + s)], hex(if hot.get() { now().text } else { now().muted }), 1.6)
                    })
                    .absolute()
                    .inset(px(0.0)),
                ),
        );
    }
    let name = computed(move || month_name(d.month.get()));
    let month_hot = signal(false);
    v = v.child(dynamic(move || {
        let label = name.get();
        let half = (tw(&label, 12.0, true) / 2.0).trunc() + 10.0;
        let mid_x = DATES_W / 2.0;
        let mr = Rect::new(mid_x - half, DATE_CAL, 2.0 * half, 28.0);
        let month_on = move || d.pick.get() == Some(Pick::Month(d.month.get()));
        at_r(mr)
            .rounded(px(6.0))
            .border(px(1.0))
            .bg(move || {
                let shown = month_on() || month_hot.get() && d.mode.get() != 3;
                hex(if month_on() { now().hl } else { now().row }).opacity(if shown { 1.0 } else { 0.0 })
            })
            .border_color(move || hex(now().accent).opacity(if month_on() { 1.0 } else { 0.0 }))
            .flex_row()
            .items_center()
            .justify_center()
            .on_mouse_enter(move |_: &MouseEvent| month_hot.set(true))
            .on_mouse_leave(move |_: &MouseEvent| month_hot.set(false))
            .on_press(move |_: &PressEvent| {
                if d.mode.get_untracked() != 3 {
                    d.pick.set(Some(Pick::Month(d.month.get_untracked())));
                }
            })
            .child(line(label, 12.0, true).text_color(move || hex(if month_on() { now().accent } else { now().text })))
    }));
    // the week's days, then the grid
    for c_ in 0..7 {
        let rc = cell(c_);
        let name = names[((c_ as u32 + d.first) % 7) as usize].clone();
        v = v.child(mid(Rect::new(rc.x, DATE_GRID - 22.0, rc.w, lh(9.0)), line(name, 9.0, false).text_color(col(|t| t.muted))));
    }
    let disk = 14.0;
    // what's lit, the picked ends and today: drawn under the days' numbers
    v = v.child(
        canvas(move || {
            let th = now();
            let lit = d.lit();
            let ends = match d.pick.get() {
                Some(Pick::Day(x)) => Some((x, x)),
                Some(Pick::Range(..)) => lit,
                _ => None,
            };
            let hover = d.hover.get();
            let mut p = Painter::new();
            for i in 0..42 {
                let (rc, day) = (cell(i), d.cell_day(i));
                let (cx, cy) = (rc.x + rc.w / 2.0, rc.y + rc.h / 2.0);
                let in_lit = lit.is_some_and(|(a, b)| day >= a && day <= b);
                let end = ends.is_some_and(|(a, b)| day == a || day == b);
                if in_lit && !end || in_lit && ends.is_some_and(|(a, b)| a != b) {
                    // the band: through the cell, rounded off at a row's or the range's ends
                    let (first, last) = (i % 7 == 0 || lit.is_some_and(|(a, _)| day == a), i % 7 == 6 || lit.is_some_and(|(_, b)| day == b));
                    let (x0, x1) = (if first { (cx - disk).trunc() } else { rc.x }, if last { (cx + disk).trunc() } else { rc.right() });
                    let b = bounds(point(px(x0), px((cy - disk).trunc())), size(px(x1 - x0), px((cy + disk).trunc() - (cy - disk).trunc())));
                    let (a, z) = (if first { disk } else { 0.0 }, if last { disk } else { 0.0 });
                    p = p.fill_color(hex(th.hl)).begin_path().round_rect_corners(b, Corners { top_left: px(a), top_right: px(z), bottom_right: px(z), bottom_left: px(a) }).fill();
                }
                if end {
                    p = super::circle(p, cx, cy, disk, hex(th.accent));
                } else if hover == Some(day) {
                    p = super::circle(p, cx, cy, disk, hex(th.row));
                }
                if day == d.today && !end {
                    p = super::circle_line(p, cx, cy, disk - 0.5, hex(th.accent), 1.2);
                }
            }
            p
        })
        .absolute()
        .inset(px(0.0))
        .pointer_events(PointerEvents::None),
    );
    for i in 0..42 {
        let rc = cell(i);
        v = v.child(
            at_r(rc)
                .flex_row()
                .justify_center()
                .on_mouse_enter(move |_: &MouseEvent| d.hover.set(Some(untracked(|| d.cell_day(i)))))
                .on_mouse_leave(move |_: &MouseEvent| {
                    if d.hover.get_untracked() == Some(untracked(|| d.cell_day(i))) {
                        d.hover.set(None);
                    }
                })
                .on_press(move |_: &PressEvent| d.day(untracked(|| d.cell_day(i))))
                .child(dynamic(move || {
                    let th = now();
                    let day = d.cell_day(i);
                    let lit = d.lit();
                    let ends = match d.pick.get() {
                        Some(Pick::Day(x)) => Some((x, x)),
                        Some(Pick::Range(..)) => lit,
                        _ => None,
                    };
                    let ours = day.month() == d.month.get().month();
                    let in_lit = lit.is_some_and(|(a, b)| day >= a && day <= b);
                    let end = ends.is_some_and(|(a, b)| day == a || day == b);
                    let c = if end { ink(th.accent) } else if in_lit { th.accent } else if ours { th.text } else { th.muted };
                    let a = if ours || end || in_lit { 1.0 } else { 0.55 };
                    line(day.day().to_string(), 12.0, day == d.today || end).mt(px((rc.h / 2.0).trunc() - (reg / 2.0).trunc())).text_color(hex(c).opacity(a))
                })),
        );
    }
    // what goes in the search box
    let tr = Rect::new(l, DATE_TOKEN, r - l, 34.0);
    v = v.child(at_r(tr).rounded(px(6.0)).border(px(1.0)).bg(c(|t| t.row)).border_color(c(|t| t.line)));
    v = v.child(mid(
        tr,
        dynamic(move || match d.pick.get() {
            Some(p) => line(token(d.field.get(), d.mode.get(), p), 12.0, true).text_color(col(|t| t.text)),
            None => line(t(if d.mode.get() == 3 { "help.pick_range" } else { "help.pick" }), 12.0, false).text_color(col(|t| t.muted)),
        }),
    ));
    // tracking created and accessed times (the Timestamps switch): wanted for those two; its label turns it too
    let sw_hot = signal(false);
    let sw = Rect::new(PAD, DATE_TRACK, 36.0, 20.0);
    v = v.child(switch(win, Hit::Timestamps, sw, sw_hot));
    let lr = Rect::ltrb(sw.right(), sw.y, r, sw.bottom());
    v = v.child(
        at_r(lr)
            .on_mouse_enter(move |_: &MouseEvent| sw_hot.set(true))
            .on_mouse_leave(move |_: &MouseEvent| sw_hot.set(false))
            .on_press(move |_: &PressEvent| super::super::chrome::flip(win, 6))
            .child(
                at(10.0, ((lr.h - reg) / 2.0).trunc(), lr.w - 10.0, reg).child(line(t("help.track"), 12.0, false).text_color(move || {
                    let need = d.field.get() != 0 && !is_on(win, Hit::Timestamps);
                    hex(if need { now().accent } else if sw_hot.get() { now().text } else { now().muted })
                })),
            ),
    );
    // footer: a rule, Clear, Add to search
    let add_w = (tw(t("help.add"), 12.0, true) + 32.0).max(104.0);
    let add_r = Rect::new(r - add_w, DATE_FOOT, add_w, 32.0);
    let clr_w = tw(t("help.clear"), 12.0, false) + 28.0;
    let clr = Rect::new(add_r.x - 8.0 - clr_w, DATE_FOOT, clr_w, 32.0);
    v = v.child(at(0.0, add_r.y - 16.0, DATES_W, 1.0).bg(c(|t| t.line)));
    v = v.child(super::plain_button(clr, t("help.clear"), |t| t.row, move || {
        put_filter(win, FIELDS[d.field.get_untracked()].0, None);
        d.pick.set(None);
    }));
    v = v.child(accent_button(add_r, t("help.add"), move || d.pick.get().is_some(), move || add()));
    // the title's band (nothing to press in it here)
    v = v.child(title_band(DATES_W, view()));
    v.into_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_date_filter_replaces_its_own_kind_only() {
        assert_eq!(with_filter("cat dm:today", "dm:", Some("dm:2026-10-15")), "cat dm:2026-10-15");
        assert_eq!(with_filter("cat  dc:today ", "dm:", Some("dm:<lastweek")), "cat  dc:today dm:<lastweek");
        assert_eq!(with_filter("DM:2026 cat", "dm:", None), "cat");
        assert_eq!(with_filter("", "dm:", Some("dm:today")), "dm:today");
        let d = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        assert_eq!(token(0, 3, Pick::Range(d(2026, 10, 15), Some(d(2026, 10, 1)))), "dm:2026-10-01..2026-10-15");
        assert_eq!(token(1, 1, Pick::Period(2)), "dc:<thisweek");
        assert_eq!(token(2, 2, Pick::Month(d(2026, 3, 1))), "da:>2026-03");
        assert_eq!(period(2, d(2026, 10, 15)), (d(2026, 10, 12), d(2026, 10, 18)));
        assert_eq!(period(5, d(2026, 1, 15)), (d(2025, 12, 1), d(2025, 12, 31)));
    }
}
