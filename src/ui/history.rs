//! Edit > History (Ctrl+H): every file operation done in Mosaic (moves, copies, renames, deletes, new folders),
//! newest first under its day, each with its file's icon, what was done, where, when, and Undo (`native_history.rs`).
//! Kept in a file, so it outlives the window and every Mosaic window shares it; the sidebar's History shows the
//! last few. Only what was done here is in it: nothing other programs do to the files.
//!
//! Also Ctrl+Z / Ctrl+Y ([`undo`], [`redo`]) and the pill over the list that says what they did ([`pill_view`]).
//!
//! API for the other modules:
//! - `did(Undo::…)`: an operation done (a drop, a paste, a rename, …): into the history, Ctrl+Y's list cleared.
//! - `undo(win)`, `redo(win)`, `undo_at(win, Some(k), then)`: reversed / done again, the pill (or the status bar)
//!   saying so in window `win`.
//! - `open(win)`: the History window over window `win`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use nsh_core::element::ImageSrc;
use nsh_core::keymap::When;
use nsh_core::prelude::*;

use super::dialogs::{self as dlg, accent_button, at, at_r, col, ink, line, lh, mid, rrect, tw, wrapped, wrapped_h, Dialog, Place};
use super::state::{self, PaneId, Rect, WinId};
use super::theme::{c, hex, mix, now};
use crate::i18n::{t, t_plural};
use crate::infrastructure::fileops;

// ---- what was done ---------------------------------------------------------------------------------------------

/// A file operation done here, as Ctrl+Z or History reverses it, and Ctrl+Y does again (the history file's own
/// format: `[[unix seconds, {"Moved": [[now, was], …]}], …]`).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) enum Undo {
    /// (now, was)
    Renamed(String, String),
    /// Where they were.
    Recycled(Vec<String>),
    /// A new folder, or what a drop copied in: back to the Recycle Bin.
    Made(Vec<String>),
    /// A paste's copies (copy, original): back to the Recycle Bin.
    Copied(Vec<(String, String)>),
    /// A paste's or a drop's moves: (now, was).
    Moved(Vec<(String, String)>),
}

const KEEP: usize = 300;

/// What was done, oldest first, with when (Unix seconds). Read, changed and written whole with no lock across
/// processes (two operations in the same instant can lose one), as before.
fn file() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Mosaic").join("history.json")
}
fn history() -> Vec<(i64, Undo)> {
    std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Bumped whenever this process changes the history: the History window and the sidebar read it again.
#[derive(Clone, Copy, Default, PartialEq)]
struct Rev(u64);

fn set_history(h: &[(i64, Undo)]) {
    let p = file();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = crate::write_safe(p, serde_json::to_vec(h).unwrap_or_default());
    global::<Rev>().update(|r| r.0 += 1);
    super::side::history_changed();
}

thread_local! {
    /// Per window: what was undone there, newest last. Ctrl+Y does it again; anything newly done clears it, as in
    /// Explorer.
    static REDO: RefCell<HashMap<WinId, Vec<Undo>>> = RefCell::new(HashMap::new());
}

/// `u` was just done: into the history (the newest 300 kept); nothing is left to redo.
pub(crate) fn did(u: Undo) {
    REDO.with(|r| r.borrow_mut().clear());
    noted(u);
}
fn noted(u: Undo) {
    let mut h = history();
    h.push((chrono::Local::now().timestamp(), u));
    if h.len() > KEEP {
        h.drain(..h.len() - KEEP);
    }
    set_history(&h);
}

/// Ctrl+Z in window `win`: the newest operation reversed.
pub(crate) fn undo(win: WinId) {
    undo_at(win, None, |_| {});
}

/// The files `u` undone (`undo`: else redone) moves away from: let go by the preview first.
fn touched(u: &Undo, undo: bool) -> Vec<String> {
    match (u, undo) {
        (Undo::Renamed(now, _), true) => vec![now.clone()],
        (Undo::Renamed(_, was), false) => vec![was.clone()],
        (Undo::Made(p), true) | (Undo::Recycled(p), false) => p.clone(),
        (Undo::Copied(p) | Undo::Moved(p), true) => p.iter().map(|p| p.0.clone()).collect(),
        (Undo::Moved(p), false) => p.iter().map(|p| p.1.clone()).collect(),
        (Undo::Recycled(_), true) | (Undo::Made(_) | Undo::Copied(_), false) => Vec::new(),
    }
}

/// `u` reversed, as far as the files still allow (nothing put back over a newer file). Whether anything was.
fn reverse(u: Undo) -> bool {
    let gone = |p: &String| !fileops::exact(p).exists();
    match u {
        Undo::Renamed(now, was) => !gone(&now) && (gone(&was) || now.to_lowercase() == was.to_lowercase()) && std::fs::rename(fileops::exact(&now), fileops::exact(&was)).is_ok(),
        Undo::Recycled(paths) => fileops::restore(&paths) > 0,
        Undo::Made(paths) => {
            let there: Vec<String> = paths.into_iter().filter(|p| !gone(p)).collect();
            !there.is_empty() && fileops::delete_many(&there, true).is_ok()
        }
        Undo::Copied(pairs) => {
            // only what is still that copy: a cancelled paste leaves the name free for some other file (a file's
            // copy keeps its size and date; a folder's gets a new date, so only that it's a folder)
            let stamp = |p: &str| std::fs::metadata(p).ok().map(|m| if m.is_dir() { (0, None) } else { (m.len() + 1, m.modified().ok()) });
            let there: Vec<String> = pairs.into_iter().filter(|(c, o)| stamp(c).is_some() && stamp(c) == stamp(o)).map(|p| p.0).collect();
            !there.is_empty() && fileops::delete_many(&there, true).is_ok()
        }
        Undo::Moved(pairs) => {
            let back: Vec<(String, String)> = pairs.into_iter().filter(|(now, was)| !gone(now) && gone(was)).collect();
            !back.is_empty() && fileops::move_many(&back).is_ok()
        }
    }
}

/// `u` (undone before) done again, as far as the files still allow. Whether anything was.
fn again(u: &Undo) -> bool {
    let gone = |p: &String| !fileops::exact(p).exists();
    match u {
        Undo::Renamed(now, was) => !gone(was) && (gone(now) || now.to_lowercase() == was.to_lowercase()) && std::fs::rename(fileops::exact(was), fileops::exact(now)).is_ok(),
        Undo::Recycled(paths) => {
            let there: Vec<String> = paths.iter().filter(|p| !gone(p)).cloned().collect();
            !there.is_empty() && fileops::delete_many(&there, true).is_ok()
        }
        // undone to the Recycle Bin: back from it
        Undo::Made(paths) => fileops::restore(paths) > 0,
        Undo::Copied(pairs) => fileops::restore(&pairs.iter().map(|p| p.0.clone()).collect::<Vec<_>>()) > 0,
        Undo::Moved(pairs) => {
            let again: Vec<(String, String)> = pairs.iter().filter(|(now, was)| !gone(was) && gone(now)).map(|(now, was)| (was.clone(), now.clone())).collect();
            !again.is_empty() && fileops::move_many(&again).is_ok()
        }
    }
}

/// Operation `k` of the history (none: the newest) reversed in window `win`, whatever came after it; `then` hears
/// whether anything was (the files are moved off this thread).
pub(crate) fn undo_at(win: WinId, k: Option<usize>, then: impl FnOnce(bool) + 'static) {
    let mut h = history();
    let Some(k) = k.or(h.len().checked_sub(1)).filter(|&k| k < h.len()) else {
        super::actions::flash(win, t("status.nothing_undo").into());
        return then(false);
    };
    let op = h.remove(k).1;
    set_history(&h);
    super::preview::release(&touched(&op, true));
    let kept = op.clone();
    dlg::detach(async move {
        let ok = blocking(move || reverse(op)).await.unwrap_or(false);
        if ok {
            let said = told(true, &kept);
            REDO.with(|r| r.borrow_mut().entry(win).or_default().push(kept));
            pill(win, said.0, said.1);
        } else {
            super::actions::flash(win, t("status.nothing_undo").into());
        }
        super::search::relist_soon();
        then(ok);
    });
}

/// Ctrl+Y in window `win`: the last thing undone there done again, as far as the files still allow, and back in
/// the history.
pub(crate) fn redo(win: WinId) {
    let Some(op) = REDO.with(|r| r.borrow_mut().get_mut(&win).and_then(|v| v.pop())) else {
        return super::actions::flash(win, t("status.nothing_redo").into());
    };
    super::preview::release(&touched(&op, false));
    dlg::detach(async move {
        let (ok, op) = blocking(move || (again(&op), op)).await.unwrap_or((false, Undo::Made(Vec::new())));
        if ok {
            let said = told(false, &op);
            noted(op);
            pill(win, said.0, said.1);
        } else {
            super::actions::flash(win, t("status.nothing_redo").into());
        }
        super::search::relist_soon();
    });
}

/// The undo pill's words for `u` undone (else redone), and its kind's colour: "report.pdf moved back to Desktop",
/// "240 items moved back to Desktop" for many at once (named by the first one's folder).
fn told(undone: bool, u: &Undo) -> (String, u32) {
    let file = |p: &str| std::path::Path::new(p).file_name().map_or(p.to_string(), |n| n.to_string_lossy().into_owned());
    // a folder by its name (a drive by its letter), long names cut short
    let cut = |s: String| if s.chars().count() > 40 { s.chars().take(39).collect::<String>() + "\u{2026}" } else { s };
    let dir = |p: &str| cut(std::path::Path::new(p).parent().map_or(String::new(), |d| d.file_name().map_or(d.to_string_lossy().trim_end_matches('\\').to_string(), |n| n.to_string_lossy().into_owned())));
    let what = |v: &[&String]| if v.len() == 1 { cut(file(v[0])) } else { t_plural("item", v.len() as i64) };
    let say = |key: &str, what: &str, at: &str| t(key).replace("{what}", what).replace("{dir}", at);
    let first = |v: &[&String]| v.first().map_or(String::new(), |s| s.to_string());
    let s = match u {
        Undo::Moved(pairs) | Undo::Copied(pairs) => {
            let (now, was): (Vec<&String>, Vec<&String>) = pairs.iter().map(|m| (&m.0, &m.1)).unzip();
            let w = what(&now);
            match (matches!(u, Undo::Moved(_)), undone) {
                (true, true) => say("pill.moved_back", &w, &dir(&first(&was))),
                (true, false) => say("pill.moved", &w, &dir(&first(&now))),
                (false, true) => say(if now.len() == 1 { "pill.copy_removed" } else { "pill.copies_removed" }, &w, &dir(&first(&now))),
                (false, false) => say("pill.copied", &w, &dir(&first(&now))),
            }
        }
        Undo::Recycled(v) | Undo::Made(v) => {
            let v: Vec<&String> = v.iter().collect();
            let (w, at) = (what(&v), dir(&first(&v)));
            match (matches!(u, Undo::Recycled(_)), undone) {
                (true, true) | (false, false) => say("pill.restored", &w, &at),
                (true, false) => say("pill.recycled", &w, &at),
                (false, true) => say("pill.removed", &w, &at),
            }
        }
        Undo::Renamed(now, was) => say(if undone { "pill.renamed_back" } else { "pill.renamed" }, &cut(file(if undone { was } else { now })), ""),
    };
    (s, op(0, 0, u).kind.color())
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Moved,
    Copied,
    Renamed,
    Deleted,
    Added,
}

impl Kind {
    fn verb(self) -> &'static str {
        t(match self {
            Kind::Moved => "history.moved",
            Kind::Copied => "history.copied",
            Kind::Renamed => "history.renamed",
            Kind::Deleted => "history.deleted",
            Kind::Added => "history.added",
        })
    }
    /// Its badge's colour: the same in light and dark (white on it).
    fn color(self) -> u32 {
        match self {
            Kind::Moved => 0x3b82f6,
            Kind::Copied => 0x8b5cf6,
            Kind::Renamed => 0xd97706,
            Kind::Deleted => 0xdc2626,
            Kind::Added => 0x16a34a,
        }
    }
}

/// One operation as shown: what, to what, where from and to, and where the item is now (`gone`: in the Recycle Bin).
#[derive(Clone, PartialEq)]
struct Op {
    at: usize, // its place in the history file
    ts: i64,
    kind: Kind,
    title: String,
    detail: String,
    path: String,
    gone: bool,
}

fn op(at: usize, ts: i64, u: &Undo) -> Op {
    let path = |s: &str| std::path::Path::new(s).to_path_buf();
    let name = |s: &str| path(s).file_name().map_or(s.to_string(), |n| n.to_string_lossy().into_owned());
    let dir = |s: &str| path(s).parent().map_or(String::new(), |d| short(&d.to_string_lossy()));
    let what = |v: &[&String]| if v.len() == 1 { name(v[0]) } else { t_plural("item", v.len() as i64) };
    let first = |v: &[&String]| v.first().map_or(String::new(), |s| s.to_string());
    let (kind, title, detail, now) = match u {
        Undo::Renamed(now, was) => (Kind::Renamed, name(now), format!("{} \u{2192} {}   -   {}", name(was), name(now), dir(now)), now.clone()),
        Undo::Recycled(v) | Undo::Made(v) => {
            let v: Vec<&String> = v.iter().collect();
            let kind = if matches!(u, Undo::Made(_)) { Kind::Added } else { Kind::Deleted };
            (kind, what(&v), dir(&first(&v)), first(&v))
        }
        Undo::Copied(pairs) | Undo::Moved(pairs) => {
            let (now, was): (Vec<&String>, Vec<&String>) = pairs.iter().map(|m| (&m.0, &m.1)).unzip();
            let kind = if matches!(u, Undo::Moved(_)) { Kind::Moved } else { Kind::Copied };
            (kind, what(&now), format!("{} \u{2192} {}", dir(&first(&was)), dir(&first(&now))), first(&now))
        }
    };
    Op { at, ts, kind, title, detail, gone: kind == Kind::Deleted, path: now }
}

/// A long folder's middle left out, so both ends of a move fit on its line: `C:\…\Projects\notes`.
fn short(dir: &str) -> String {
    let parts: Vec<&str> = dir.split('\\').filter(|p| !p.is_empty()).collect();
    if dir.chars().count() <= 36 || parts.len() <= 3 {
        return dir.to_string();
    }
    let head = if dir.starts_with(r"\\") { format!(r"\\{}\{}", parts[0], parts[1]) } else { parts[0].to_string() };
    format!("{head}\\\u{2026}\\{}\\{}", parts[parts.len() - 2], parts[parts.len() - 1])
}

/// Newest first.
fn ops() -> Vec<Op> {
    history().iter().enumerate().rev().map(|(k, (ts, u))| op(k, *ts, u)).collect()
}

/// The sidebar's rows: the last `n` operations, as (label, where the item is now, its place in the history).
pub(crate) fn latest(n: usize) -> Vec<(String, String, usize)> {
    ops().into_iter().take(n).map(|o| (format!("{}  -  {}", o.kind.verb(), o.title), if o.gone { String::new() } else { o.path }, o.at)).collect()
}

fn local(ts: i64) -> Option<chrono::DateTime<chrono::Local>> {
    chrono::DateTime::from_timestamp(ts, 0).map(|d| d.with_timezone(&chrono::Local))
}
fn systemtime(d: &chrono::DateTime<chrono::Local>) -> windows_sys::Win32::Foundation::SYSTEMTIME {
    use chrono::{Datelike, Timelike};
    windows_sys::Win32::Foundation::SYSTEMTIME { wYear: d.year() as u16, wMonth: d.month() as u16, wDayOfWeek: d.weekday().num_days_from_sunday() as u16, wDay: d.day() as u16, wHour: d.hour() as u16, wMinute: d.minute() as u16, wSecond: 0, wMilliseconds: 0 }
}
/// The user's own time of day (no seconds).
fn time_of(ts: i64) -> String {
    let Some(d) = local(ts) else { return String::new() };
    let mut b = [0u16; 64];
    // SAFETY: a 64-unit buffer, its size given; TIME_NOSECONDS.
    let n = unsafe { windows_sys::Win32::Globalization::GetTimeFormatEx(std::ptr::null(), 2, &systemtime(&d), std::ptr::null(), b.as_mut_ptr(), 64) };
    String::from_utf16_lossy(&b[..(n.max(1) - 1) as usize])
}
/// Today, Yesterday, or the user's long date.
fn day_of(ts: i64) -> String {
    let Some(d) = local(ts) else { return String::new() };
    let today = chrono::Local::now().date_naive();
    match (today - d.date_naive()).num_days() {
        0 => t("help.today").into(),
        1 => t("help.yesterday").into(),
        _ => {
            let mut b = [0u16; 128];
            // SAFETY: a 128-unit buffer, its size given; DATE_LONGDATE.
            let n = unsafe { windows_sys::Win32::Globalization::GetDateFormatEx(std::ptr::null(), 2, &systemtime(&d), std::ptr::null(), b.as_mut_ptr(), 128, std::ptr::null()) };
            String::from_utf16_lossy(&b[..(n.max(1) - 1) as usize])
        }
    }
}

/// `path` in its folder, selected: in Mosaic when it browses folders, else in Explorer (`show_item`).
pub(crate) fn show_item(win: WinId, path: &str) {
    let dir = std::path::Path::new(path).parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let browse = state::store().with_untracked(|s| s.prefs.browse) > 0;
    if browse && !dir.is_empty() && state::focus_untracked(win).is_some() {
        super::rename::listed_soon(path, false);
        super::tabs::go_dir(win, &dir);
    } else {
        crate::shell::reveal(path);
    }
}

// ---- the pill (`Ui::pill`) --------------------------------------------------------------------------------------

/// The pill, in seconds: easing in, shown until, then fading for.
const PILL_IN: f32 = 0.15;
const PILL_SHOW: f32 = 2.2;
const PILL_FADE: f32 = 0.3;

/// Per pane: what Ctrl+Z / Ctrl+Y just did, over its list's foot (its kind's colour, which one, its opacity).
#[derive(Clone, Default, PartialEq)]
struct Pills(HashMap<PaneId, (String, u32, u64, f32)>);

/// Whether Ctrl+Z / Ctrl+Y say what they did in a pill (View > Undo and redo notices; off: in the status bar).
pub(crate) fn pills_on() -> bool {
    state::store().with_untracked(|s| s.prefs.rest.get("pills").is_none_or(|v| v != "0"))
}

/// View > Undo and redo notices flipped (the "pills" setting).
pub(crate) fn toggle_pills() {
    let on = !pills_on();
    state::update_prefs(|p| {
        p.rest.insert("pills".into(), (on as u8).to_string());
    });
    super::save();
}

/// The pill shown over window `win`'s focused pane: `s`, by a dot of colour `c`, for a moment.
fn pill(win: WinId, s: String, c: u32) {
    let Some(id) = state::focus_untracked(win).filter(|_| pills_on()) else {
        return super::actions::flash(win, s);
    };
    thread_local!(static GEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) });
    let g = GEN.with(|n| {
        n.set(n.get() + 1);
        n.get()
    });
    global::<Pills>().update(|p| {
        p.0.insert(id, (s, c, g, 0.0));
    });
    dlg::detach(async move {
        let born = Instant::now();
        loop {
            next_frame().await;
            let pills = global::<Pills>();
            if pills.with_untracked(|p| p.0.get(&id).map(|x| x.2)) != Some(g) {
                return; // another took its place
            }
            let t = born.elapsed().as_secs_f32();
            let a = if t < PILL_IN { t / PILL_IN } else { 1.0 - ((t - PILL_SHOW) / PILL_FADE).max(0.0) }.clamp(0.0, 1.0);
            if a <= 0.0 && t > PILL_IN {
                pills.update(|p| {
                    p.0.remove(&id);
                });
                return;
            }
            pills.update(|p| {
                if let Some(x) = p.0.get_mut(&id) {
                    x.3 = a;
                }
            });
            if (PILL_IN..PILL_SHOW).contains(&t) {
                timer(Duration::from_secs_f32(PILL_SHOW - t)).await; // held: nothing moves
            }
        }
    });
}

/// Pane `id`'s pill, over its list's foot (placed in the pane, `position: absolute`): a rounded card with its
/// kind's dot, rising in and fading.
pub(crate) fn pill_view(id: PaneId) -> impl IntoElement {
    let shown = computed(move || global::<Pills>().with(|p| p.0.get(&id).map(|x| (x.0.clone(), x.1, x.2))));
    let a = move || global::<Pills>().with(|p| p.0.get(&id).map_or(0.0, |x| x.3));
    dynamic(move || {
        let (s, k, _) = shown.get()?;
        let wd = untracked(|| state::list(id).w);
        let (h, dot, pad) = (30.0, 8.0, 12.0);
        let tw = super::metrics::width(&s).min(wd - 80.0).max(1.0);
        let w = pad + dot + 8.0 + tw + pad + 2.0;
        Some(
            view()
                .absolute()
                .left(px(((wd - w) / 2.0).floor()))
                .bottom(move || px(16.0 - ((1.0 - a()) * 6.0).trunc()))
                .w(px(w))
                .h(px(h))
                .rounded(px(h / 2.0))
                .border(px(1.0))
                .bg(c(|t| t.card))
                .border_color(c(|t| t.line))
                .opacity(a)
                .pointer_events(PointerEvents::None)
                .z_index(5)
                .child(view().absolute().left(px(pad - 1.0)).top(px((h - dot) / 2.0 - 1.0)).w(px(dot)).h(px(dot)).rounded(px(dot / 2.0)).bg(hex(k)))
                .child(view().absolute().left(px(pad + dot + 8.0 - 1.0)).top(px(((h - super::metrics::LH) / 2.0).floor() - 1.0)).w(px(tw)).child(super::metrics::label(s).text_color(c(|t| t.text))))
                .into_element(),
        )
    })
}

// ---- the window ----------------------------------------------------------------------------------------------

// the layout, in points from the top
const WIDTH: f32 = 660.0;
const PAD: f32 = 24.0;
const SEARCH_TOP: f32 = 62.0;
const LIST_TOP: f32 = 110.0;
const LIST_H: f32 = 460.0;
const ROW: f32 = 54.0;
const DAY: f32 = 32.0;
const FOOT_TOP: f32 = LIST_TOP + LIST_H + 32.0;
const HEIGHT: f32 = FOOT_TOP + 34.0 + PAD;

/// A line of the list: a day's heading (its first operation, in `ops`), or an operation (its place in `shown`),
/// with its top and height (the list's own points).
#[derive(Clone, Copy, PartialEq)]
enum Line {
    Day(usize),
    Op(usize),
}

/// What the list shows: the operations, those the search keeps (by their place in `ops`), and its lines.
#[derive(Clone, PartialEq, Default)]
struct Shown {
    ops: Vec<Op>,
    shown: Vec<usize>,
    lines: Vec<(Line, f32, f32)>,
}

impl Shown {
    fn content_h(&self) -> f32 {
        self.lines.last().map_or(0.0, |l| l.1 + l.2) + 4.0
    }
    fn max_scroll(&self) -> f32 {
        (self.content_h() - LIST_H).max(0.0)
    }
    /// Operation `k`'s line (in `shown`): its top and height.
    fn row(&self, k: usize) -> Option<(f32, f32)> {
        self.lines.iter().find(|l| matches!(l.0, Line::Op(j) if j == k)).map(|l| (l.1, l.2))
    }
}

/// The operations whose words have what's typed (each word, anywhere: name, folders, what was done), under their
/// days.
fn filter(ops: Vec<Op>, q: &str) -> Shown {
    let words: Vec<String> = q.to_lowercase().split_whitespace().map(String::from).collect();
    let shown: Vec<usize> = (0..ops.len())
        .filter(|&i| {
            let o = &ops[i];
            let hay = format!("{} {} {} {}", o.kind.verb(), o.title, o.detail, o.path).to_lowercase();
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .collect();
    let (mut y, mut last, mut lines) = (4.0, String::new(), Vec::new());
    for (k, &i) in shown.iter().enumerate() {
        let day = day_of(ops[i].ts);
        if day != last {
            lines.push((Line::Day(i), y, DAY));
            y += DAY;
            last = day;
        }
        lines.push((Line::Op(k), y, ROW));
        y += ROW;
    }
    Shown { ops, shown, lines }
}

#[derive(Clone, Copy)]
struct St {
    win: WinId,
    q: Signal<String>,
    view: Memo<Shown>,
    sel: Signal<Option<usize>>,
    note: Signal<Option<(String, bool)>>,
    icons: Signal<HashMap<String, ImageSrc>>,
    scroll: Signal<f32>,
}

impl St {
    fn scroll_by(&self, d: f32) {
        let max = self.view.with_untracked(|v| v.max_scroll());
        self.scroll.set((self.scroll.get_untracked() + d).clamp(0.0, max));
    }

    /// Operation `k` (in `shown`) scrolled into view (its day's heading too, when it's the first of the day), and
    /// picked.
    fn pick(&self, k: usize) {
        self.sel.set(Some(k));
        let Some((top, h, first)) = self.view.with_untracked(|v| v.row(k).map(|(top, h)| (top, h, v.lines.iter().any(|l| matches!(l.0, Line::Day(_)) && l.1 + l.2 == top)))) else { return };
        let above = if first { DAY } else { 0.0 };
        let s = self.scroll.get_untracked();
        if top - above < s {
            self.scroll.set(top - above);
        } else if top + h > s + LIST_H {
            self.scroll.set(top + h - LIST_H);
        }
        self.scroll_by(0.0);
    }
}

thread_local!(static ASKED: RefCell<HashSet<String>> = RefCell::new(HashSet::new()));

/// The shell helper draws the icons of the rows in view, once each (twice the size shown: sharper).
fn ask_icons(st: St) {
    let (s, size) = (st.scroll.get_untracked(), (64.0 * dlg::ratio()).round() as i32);
    let paths: Vec<String> = st.view.with_untracked(|v| {
        v.lines
            .iter()
            .filter(|l| l.1 + l.2 >= s && l.1 <= s + LIST_H)
            .filter_map(|l| match l.0 {
                Line::Op(k) => Some(v.ops[v.shown[k]].path.clone()),
                Line::Day(_) => None,
            })
            .collect()
    });
    for p in paths {
        if p.is_empty() || st.icons.with_untracked(|m| m.contains_key(&p)) || !ASKED.with(|a| a.borrow_mut().insert(p.clone())) {
            continue;
        }
        spawn(async move {
            let path = p.clone();
            let png = dlg::shell_job(move || if std::path::Path::new(&path).exists() { crate::shell::thumbnail(&path, size, true) } else { None }).await;
            ASKED.with(|a| a.borrow_mut().remove(&p));
            if let Some(img) = png.and_then(|b| dlg::png_image(&b, 32.0)) {
                st.icons.update(|m| {
                    m.insert(p, img);
                });
            }
        });
    }
}

/// The History window over window `win` (which waits until it closes); open already, brought forward.
pub(crate) fn open(win: WinId) {
    dlg::open(
        Dialog { kind: "history", owner: win, title: t("menu.history").to_string(), w: WIDTH, h: HEIGHT, place: Place::Parent, drag_h: 54.0, keep: true },
        |_| {},
        move |me| {
            let q = signal(String::new());
            let view = computed(move || {
                global::<Rev>().get();
                filter(ops(), &q.get())
            });
            let st = St { win, q, view, sel: signal(None), note: signal(None), icons: signal(HashMap::new()), scroll: signal(0.0) };
            // a new list (typed, undone, cleared): the pick and the scroll kept within it; the icons in view asked
            effect(move || {
                let n = view.with(|v| v.shown.len());
                st.scroll.get();
                untracked(|| {
                    if st.sel.get_untracked().is_some_and(|k| k >= n) {
                        st.sel.set(None);
                    }
                    st.scroll_by(0.0);
                    ask_icons(st);
                });
            });
            body(st, Rc::new(move || me.close()))
        },
    );
}

/// Operation `k` (in `shown`) reversed, and said so in the footer.
fn undo_row(st: St, k: usize) {
    let Some(at) = st.view.with_untracked(|v| v.shown.get(k).map(|&i| v.ops[i].at)) else { return };
    undo_at(st.win, Some(at), move |ok| {
        // (the window may have closed meanwhile)
        if !st.note.try_set(Some((t(if ok { "status.undone" } else { "status.nothing_undo" }).into(), ok))) {
            return;
        }
        let n = st.view.with_untracked(|v| v.shown.len());
        st.sel.set(st.sel.get_untracked().map(|s| s.min(n.saturating_sub(1))).filter(|_| n > 0));
    });
}

/// Operation `k` (in `shown`) shown where it is now, selected; the window closes.
fn show_row(st: St, k: usize, close: &dyn Fn()) {
    let Some((path, there)) = st.view.with_untracked(|v| v.shown.get(k).map(|&i| &v.ops[i]).map(|o| (o.path.clone(), !o.gone && std::path::Path::new(&o.path).exists()))) else { return };
    if !there {
        let name = std::path::Path::new(&path).file_name().map_or(path.clone(), |n| n.to_string_lossy().into_owned());
        st.note.set(Some((t("save.not_found").replace("{name}", &name), false)));
        return;
    }
    close();
    show_item(st.win, &path);
}

fn key(stroke: &str, f: impl Fn() + 'static) {
    on_key_with(stroke, KeyOptions { when: When::Always, repeat: true, ..Default::default() }, move |_| f());
}

fn body(st: St, close: Rc<dyn Fn()>) -> AnyElement {
    // the keys: Esc clears the search (then closes), ↑ ↓ pick, Enter shows the one picked (none: closes), Ctrl+Z
    // undoes the one picked (else the newest shown), Ctrl+H again closes
    {
        let c = close.clone();
        key("escape", move || if st.q.get_untracked().is_empty() { c() } else { st.q.set(String::new()) });
        for down in [true, false] {
            key(if down { "down" } else { "up" }, move || {
                let n = st.view.with_untracked(|v| v.shown.len());
                if n == 0 {
                    return;
                }
                let k = match (st.sel.get_untracked(), down) {
                    (None, true) => 0,
                    (None, false) => n - 1,
                    (Some(k), true) => (k + 1).min(n - 1),
                    (Some(k), false) => k.saturating_sub(1),
                };
                st.pick(k);
            });
        }
        let c = close.clone();
        key("enter", move || match st.sel.get_untracked() {
            Some(k) => show_row(st, k, &*c),
            None => c(),
        });
        key("ctrl+z", move || undo_row(st, st.sel.get_untracked().unwrap_or(0)));
        let c = close.clone();
        key("ctrl+h", move || c());
    }
    let (l, r) = (PAD, WIDTH - PAD);
    let mut v = view().absolute().inset(px(0.0)).on_wheel(move |e: &WheelEvent| st.scroll_by(dlg::notches(e) * ROW));
    // the title, and how many
    v = v.child(at(l, 22.0, r - l, lh(17.0)).child(line(t("menu.history"), 17.0, true).text_color(col(|t| t.text))));
    v = v.child(dynamic(move || {
        let n = st.view.with(|v| v.ops.len());
        (n > 0).then(|| {
            let s = t_plural("item", n as i64);
            let w = tw(&s, 12.0, false);
            at(r - w, 22.0 + ((lh(17.0) - lh(12.0)) / 2.0).trunc(), w, lh(12.0)).child(line(s, 12.0, false).text_color(col(|t| t.muted))).into_element()
        })
    }));
    // the search box: a magnifier, the text
    let b = Rect::new(l, SEARCH_TOP, r - l, 34.0);
    let s_hot = signal(false);
    v = v.child(
        at_r(b)
            .rounded(px(6.0))
            .border(px(1.0))
            .bg(c(|t| t.bg))
            .border_color(move || hex(if s_hot.get() { mix(now().line, now().accent, 0.5) } else { now().line }))
            .on_mouse_enter(move |_: &MouseEvent| s_hot.set(true))
            .on_mouse_leave(move |_: &MouseEvent| s_hot.set(false))
            .cursor(Cursor::Text)
            .child(
                canvas(move || {
                    let k = hex(now().muted);
                    let (mx, my) = (17.0 - 1.0, 34.0 / 2.0 - 1.5 - 1.0);
                    let p = dlg::circle_line(Painter::new(), mx, my, 5.0, k, 1.4);
                    dlg::lines(p, &[(mx + 3.6, my + 3.6), (mx + 7.0, my + 7.0)], k, 1.4)
                })
                .absolute()
                .inset(px(0.0))
                .pointer_events(PointerEvents::None),
            )
            .child(
                nsh_core::element::input()
                    .absolute()
                    .left(px(32.0 - 1.0))
                    .top(px(0.0))
                    .bottom(px(0.0))
                    .right(px(8.0))
                    .value(move || st.q.get())
                    .on_change(move |s: &str| st.q.set(s.to_string()))
                    .placeholder(t("menubar.search").to_string())
                    .placeholder_color(c(|t| t.muted))
                    .font_family(super::metrics::FONT)
                    .text_size(px(12.0))
                    .text_color(c(|t| t.text))
                    .caret_color(c(|t| t.accent))
                    .selection_color(move || hex(now().accent).opacity(0.35))
                    .auto_focus(true),
            ),
    );
    // the list
    let lr = Rect::new(l, LIST_TOP, r - l, LIST_H);
    v = v.child(at_r(lr).rounded(px(8.0)).border(px(1.0)).bg(c(|t| t.bg)).border_color(c(|t| t.line)));
    let close_rows = close.clone();
    v = v.child(
        at(lr.x + 1.0, lr.y + 1.0, lr.w - 2.0, lr.h - 2.0).overflow_hidden().child(dynamic(move || {
            let shown = st.view.get();
            if shown.shown.is_empty() {
                let msg = if shown.ops.is_empty() { t("status.nothing_undo") } else { t("side.empty") };
                return mid(Rect::new(-1.0, -1.0, lr.w, lr.h), line(msg, 12.0, false).text_color(col(|t| t.muted))).into_element();
            }
            let mut rows = view().absolute().left(px(-1.0)).top(px(-1.0)).w(px(lr.w)).h(px(shown.content_h())).translate_y(move || px(-st.scroll.get()));
            for &(ln, top, h) in &shown.lines {
                rows = rows.child(match ln {
                    Line::Day(i) => at(16.0, top + ((h - lh(12.0)) / 2.0).trunc() + 3.0, lr.w - 32.0, lh(12.0)).child(line(day_of(shown.ops[i].ts), 12.0, true).text_color(col(|t| t.muted))),
                    Line::Op(k) => row(st, k, shown.ops[shown.shown[k]].clone(), top, lr.w, close_rows.clone()),
                });
            }
            rows.into_element()
        })),
    );
    // a scroll mark, when there are more than fit
    v = v.child(
        canvas(move || {
            let max = st.view.with(|v| v.max_scroll());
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
    // footer: a rule, Clear history, what the last Undo did, Done
    let done_w = (tw(t("apps.done"), 12.0, true) + 32.0).max(104.0);
    let done = Rect::new(r - done_w, FOOT_TOP, done_w, 34.0);
    v = v.child(at(0.0, done.y - 18.0, WIDTH, 1.0).bg(c(|t| t.line)));
    let clear = Rect::new(l, FOOT_TOP, tw(t("help.clear"), 12.0, false) + 32.0, 34.0);
    let any = move || st.view.with(|v| !v.ops.is_empty());
    let c_hot = signal(false);
    v = v.child(
        at_r(clear)
            .rounded(px(6.0))
            .border(px(1.0))
            .bg(move || hex(if c_hot.get() && any() { now().hl } else { now().card }))
            .border_color(c(|t| t.line))
            .on_mouse_enter(move |_: &MouseEvent| c_hot.set(true))
            .on_mouse_leave(move |_: &MouseEvent| c_hot.set(false))
            .cursor(move || if any() { Cursor::Pointer } else { Cursor::Default })
            // no "are you sure": only the list goes, the files stay
            .on_press(move |_: &PressEvent| {
                if any() {
                    set_history(&[]);
                }
            }),
    );
    v = v.child(mid(clear, line(t("help.clear"), 12.0, false).text_color(move || hex(if any() { now().text } else { now().muted }))));
    let room = done.x - 16.0 - (clear.right() + 16.0);
    v = v.child(dynamic(move || {
        let (msg, ok) = st.note.get()?;
        let h = wrapped_h(&msg, 12.0, false, room).min(2.0 * lh(12.0));
        Some(
            at(clear.right() + 16.0, ((done.y + done.bottom() - h) / 2.0).trunc(), room, h)
                .overflow_hidden()
                .child(wrapped(msg, 12.0, false).text_color(move || hex(if ok { now().accent } else { now().muted })))
                .into_element(),
        )
    }));
    let c2 = close.clone();
    v = v.child(accent_button(done, t("apps.done"), || true, move || c2()).cursor(Cursor::Pointer));
    v.into_element()
}

/// Operation `k`'s row (in `shown`) at `top`: its icon with what was done as a badge, the verb and the name over
/// where, and its time at the right (Undo instead, while pointed at or picked).
fn row(st: St, k: usize, o: Op, top: f32, list_w: f32, close: Rc<dyn Fn()>) -> View {
    let rw = Rect::new(4.0, top, list_w - 8.0, ROW);
    let over = signal(false);
    let u_hot = signal(false);
    let picked = move || st.sel.get() == Some(k);
    let lit = move || over.get() || picked();
    // in the row's own coordinates
    let bw = tw(t("menu.undo"), 12.0, false) + 24.0;
    let btn = Rect::new(rw.w - 10.0 - bw, ((ROW - 28.0) / 2.0).trunc(), bw, 28.0);
    let ic = Rect::new(12.0, ((ROW - 32.0) / 2.0).trunc(), 32.0, 32.0);
    let time = time_of(o.ts);
    let time_w = tw(&time, 9.0, false);
    let tx = ic.right() + 16.0;
    let room = (btn.x.min(rw.w - 14.0 - time_w) - 12.0 - tx).max(0.0);
    let small_lh = lh(9.0);
    let ty = ((ROW - lh(12.0) - small_lh - 2.0) / 2.0).trunc();
    let verb = o.kind.verb();
    let vw = tw(verb, 12.0, true) + 6.0;
    let (kind, gone) = (o.kind, o.gone);
    // the item's icon (a letter on a tile when it has none to show: gone, or not drawn yet)
    let letter: String = o.title.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
    let path = o.path.clone();
    let icon = dynamic(move || match st.icons.with(|m| m.get(&path).cloned()) {
        Some(src) => at_r(ic).opacity(if gone { 0.5f32 } else { 1.0 }).child(image(src).w(px(32.0)).h(px(32.0))).into_element(),
        None => {
            let tile = Rect::new(ic.x + 2.0, ic.y + 2.0, ic.w - 4.0, ic.h - 4.0);
            at_r(tile)
                .rounded(px(6.0))
                .bg(move || hex(mix(now().bg, now().line, 0.8)))
                .flex_row()
                .items_center()
                .justify_center()
                .child(line(letter.clone(), 12.0, true).text_color(col(|t| t.muted)))
                .into_element()
        }
    });
    at_r(rw)
        .rounded(px(6.0))
        .bg(move || hex(now().hl).opacity(if lit() { 1.0 } else { 0.0 }))
        .cursor(Cursor::Pointer)
        .on_mouse_enter(move |_: &MouseEvent| over.set(true))
        .on_mouse_leave(move |_: &MouseEvent| over.set(false))
        .on_press(move |_: &PressEvent| show_row(st, k, &*close))
        // the one picked: outlined
        .child(
            view()
                .absolute()
                .inset(px(0.0))
                .rounded(px(6.0))
                .border(px(1.0))
                .border_color(move || hex(mix(now().hl, now().accent, 0.45)))
                .opacity(move || if picked() { 1.0f32 } else { 0.0 })
                .pointer_events(PointerEvents::None),
        )
        .child(icon)
        .child(canvas(move || badge(kind, ic.right() - 1.0, ic.bottom() - 1.0)).absolute().inset(px(0.0)).pointer_events(PointerEvents::None))
        // what was done to what, over where
        .child(at(tx, ty, vw.min(room), lh(12.0)).overflow_hidden().child(line(verb, 12.0, true).text_color(move || hex(mix(kind.color(), now().text, 0.25)))))
        .child(at(tx + vw, ty, (room - vw).max(0.0), lh(12.0)).child(line(o.title.clone(), 12.0, false).text_color(col(|t| t.text))))
        .child(at(tx, ty + lh(12.0) + 2.0, room, small_lh).child(line(o.detail.clone(), 9.0, false).text_color(col(|t| t.muted))))
        // its time, or Undo
        .child(at(rw.w - 14.0 - time_w, ((ROW - small_lh) / 2.0).trunc(), time_w, small_lh).opacity(move || if lit() { 0.0f32 } else { 1.0 }).child(line(time, 9.0, false).text_color(col(|t| t.muted))))
        .child(
            at_r(btn)
                .rounded(px(6.0))
                .border(px(1.0))
                .bg(move || hex(if u_hot.get() { now().accent } else { now().card }))
                .border_color(move || hex(if u_hot.get() { now().accent } else { now().line }))
                .opacity(move || if lit() { 1.0f32 } else { 0.0 })
                .pointer_events(move || if lit() { PointerEvents::Auto } else { PointerEvents::None })
                .flex_row()
                .items_center()
                .justify_center()
                .on_mouse_enter(move |_: &MouseEvent| u_hot.set(true))
                .on_mouse_leave(move |_: &MouseEvent| u_hot.set(false))
                .on_press(move |_: &PressEvent| undo_row(st, k))
                .child(line(t("menu.undo"), 12.0, false).text_color(move || hex(if u_hot.get() { ink(now().accent) } else { now().text }))),
        )
}

/// What it was: a white mark on a disc of its colour, at the icon's lower right.
fn badge(kind: Kind, cx: f32, cy: f32) -> Painter {
    let rad = 8.5;
    let p = dlg::circle(Painter::new(), cx, cy, rad + 1.5, hex(now().card));
    let p = dlg::circle(p, cx, cy, rad, hex(kind.color()));
    let (h, wd, white) = (3.6, 1.5, hex(0xffffff));
    match kind {
        Kind::Moved => {
            // an arrow pointing right
            let (tip, head) = (cx + h, h * 0.62);
            let p = dlg::lines(p, &[(cx - h, cy), (tip, cy)], white, wd);
            dlg::lines(p, &[(tip - head, cy - head), (tip, cy), (tip - head, cy + head)], white, wd)
        }
        Kind::Copied => {
            // two sheets, the front one over the back one's corner
            let k = 2.6f32.round();
            let (x, y) = (cx.round(), cy.round());
            let p = rrect(p, Rect::ltrb(x - k - 1.0, y - k - 1.0, x + k - 2.0, y + k - 2.0), 1.0, None, Some(white));
            rrect(p, Rect::ltrb(x - k + 2.0, y - k + 2.0, x + k + 1.0, y + k + 1.0), 1.0, Some(hex(kind.color())), Some(white))
        }
        Kind::Renamed => {
            // a text cursor: what was typed over
            let p = dlg::lines(p, &[(cx, cy - h), (cx, cy + h)], white, wd);
            let p = dlg::lines(p, &[(cx - h / 2.0, cy - h), (cx + h / 2.0, cy - h)], white, wd);
            dlg::lines(p, &[(cx - h / 2.0, cy + h), (cx + h / 2.0, cy + h)], white, wd)
        }
        Kind::Deleted => {
            let e = h * 0.8;
            let p = dlg::lines(p, &[(cx - e, cy - e), (cx + e, cy + e)], white, wd);
            dlg::lines(p, &[(cx - e, cy + e), (cx + e, cy - e)], white, wd)
        }
        Kind::Added => {
            let p = dlg::lines(p, &[(cx - h, cy), (cx + h, cy)], white, wd);
            dlg::lines(p, &[(cx, cy - h), (cx, cy + h)], white, wd)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A row names both ends of a move, and the history survives the trip to the file and back.
    #[test]
    fn rows_and_file() {
        let u = Undo::Moved(vec![(r"D:\Archive\a.txt".into(), r"C:\Docs\a.txt".into())]);
        let o = op(0, 1, &u);
        assert_eq!((o.kind, o.title.as_str(), o.path.as_str(), o.gone), (Kind::Moved, "a.txt", r"D:\Archive\a.txt", false));
        assert!(o.detail.contains(r"C:\Docs") && o.detail.contains(r"D:\Archive"), "{}", o.detail);
        let back: Vec<(i64, Undo)> = serde_json::from_slice(&serde_json::to_vec(&[(1i64, u)]).unwrap()).unwrap();
        assert!(matches!(&back[..], [(1, Undo::Moved(v))] if v[0].1 == r"C:\Docs\a.txt"));
        let del = op(0, 1, &Undo::Recycled(vec![r"C:\x\1".into(), r"C:\x\2".into()]));
        assert!(del.gone && del.title.contains('2') && del.detail == r"C:\x");
        assert_eq!(short(r"C:\Users\me\AppData\Local\Temp\scratch\demo"), "C:\\\u{2026}\\scratch\\demo");
        assert_eq!(short(r"\\nas\share\a\b\c\a long folder name here"), "\\\\nas\\share\\\u{2026}\\c\\a long folder name here");
    }

    /// The file's format is the old frontend's: an externally tagged enum after its time.
    #[test]
    fn file_format_is_upstreams() {
        let s = serde_json::to_string(&[(5i64, Undo::Renamed("b".into(), "a".into()))]).unwrap();
        assert_eq!(s, r#"[[5,{"Renamed":["b","a"]}]]"#);
    }

    /// The pill's words name the item and the folder it went back to.
    #[test]
    fn pill_words() {
        let u = Undo::Moved(vec![(r"D:\Archive\report.pdf".into(), r"C:\Users\me\Desktop\report.pdf".into())]);
        let (s, c) = told(true, &u);
        assert!(s.contains("report.pdf") && s.contains("Desktop"), "{s}");
        assert_eq!(c, Kind::Moved.color());
        assert!(told(false, &u).0.contains("Archive"));
    }
}
