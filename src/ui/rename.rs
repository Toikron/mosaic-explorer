//! Renaming in place (`native.rs`: `start_rename`, `end_rename`, `field` with `Look::Name` / `Look::Wrap`,
//! `fit`, `bad_name_tip`, `RENAMING`, `LISTED`, `NEW_IN`): a text field right over an item's name, the name
//! without its extension selected, as in Explorer. Enter or a click elsewhere keeps it, Esc doesn't. A renamed or
//! new item is selected once the list shows it (a new one then renamed).

use std::cell::RefCell;
use std::collections::HashSet;
use std::time::{Duration, Instant};

use nsh_core::prelude::*;

use super::actions::{self, Undo};
use super::metrics::{FONT, LH, REG};
use super::state::{self, PaneId, Rect};
use super::theme::{c, hex, now};
use crate::i18n::t;

/// What Windows refuses in a file's name.
pub(crate) const BAD_NAME: &str = "\\/:*?\"<>|";

/// The field open now: on which pane, renaming which path, where (the name's box, list coordinates), and
/// whether it wraps (a tile's name).
#[derive(Clone, PartialEq)]
struct Field {
    pane: PaneId,
    path: String,
    name: String,
    stem: u32,
    r: Rect,
    wrap: bool,
}
#[derive(Clone, Default, PartialEq)]
struct Renaming(Option<Field>);

thread_local! {
    /// What the field holds now.
    static TEXT: RefCell<String> = const { RefCell::new(String::new()) };
    /// An item to select once the list shows it (a rename's new name, a new folder), whether to rename it then,
    /// and until when to keep looking.
    static LISTED: RefCell<Option<(String, bool, Instant)>> = const { RefCell::new(None) };
    /// Explorer's New > … just picked: the folder, the names in it before (lowercased), until when to look for
    /// the new one.
    static NEW_IN: RefCell<Option<(String, HashSet<String>, Instant)>> = const { RefCell::new(None) };
    /// The rest of a selection renamed with it: each to the typed name and a number, as Explorer's.
    static RENAME_ALL: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// The path being renamed in pane `id`, if any (tracked).
pub(crate) fn renaming(id: PaneId) -> Option<String> {
    global::<Renaming>().with(|r| r.0.as_ref().filter(|f| f.pane == id).map(|f| f.path.clone()))
}

/// Whether a rename field is open (it has the keyboard focus while it is).
pub(crate) fn active() -> bool {
    global::<Renaming>().with_untracked(|r| r.0.is_some())
}

/// F2: a field over the focused item's name in pane `id` (`start_rename`).
pub(crate) fn start(id: PaneId) {
    end(true);
    let l = state::list_untracked(id);
    let Some(i) = l.focus.filter(|&i| super::pane::sel_has(&l.sel, i)).or_else(|| l.sel.first().map(|s| s.0)) else { return };
    super::pane::show_row(id, i);
    let Some(row) = super::search::row_at(id, i).filter(|r| !r.head) else { return };
    let rest = if l.count() > 1 { super::search::sel_paths(id).into_iter().filter(|p| *p != row.path).collect() } else { Vec::new() };
    RENAME_ALL.with(|r| *r.borrow_mut() = rest);
    let name = std::path::Path::new(&row.path).file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
    let stem = if row.is_dir { name.len() } else { name.rfind('.').filter(|&k| k > 0).unwrap_or(name.len()) };
    let wrap = state::pane_untracked(id).is_some_and(|p| p.grid);
    let r = super::pane::name_box(id, i);
    TEXT.with(|t| *t.borrow_mut() = name.clone());
    let stem = name[..stem].encode_utf16().count() as u32;
    global::<Renaming>().set(Renaming(Some(Field { pane: id, path: row.path, name, stem, r, wrap })));
}

/// The field closes (`end_rename`): with `keep`, the item renamed to what it holds (trimmed, and without
/// trailing dots, as Windows drops them), never over another file.
pub(crate) fn end(keep: bool) {
    let s = global::<Renaming>();
    let Some(f) = s.with_untracked(|r| r.0.clone()) else { return };
    s.set(Renaming(None));
    let rest = RENAME_ALL.with(|r| std::mem::take(&mut *r.borrow_mut()));
    super::pane::focus_list(f.pane);
    let typed = TEXT.with(|t| t.borrow().clone());
    let name = typed.trim().trim_end_matches(['.', ' ']).to_string();
    let from = std::path::Path::new(&f.path);
    if !keep || name.is_empty() || from.file_name().is_some_and(|n| n.to_string_lossy() == name) {
        return;
    }
    if !rest.is_empty() {
        return rename_all(f.pane, &name, std::iter::once(f.path).chain(rest).collect());
    }
    let to = from.with_file_name(&name).to_string_lossy().into_owned();
    // never over another file (Windows' rename replaces it, unrecoverably); a change of case only is the same file
    let exact = crate::infrastructure::fileops::exact;
    let taken = exact(&to).exists() && to.to_lowercase() != f.path.to_lowercase();
    super::preview::release(std::slice::from_ref(&f.path));
    let msg = match if taken { Err(std::io::Error::from_raw_os_error(183)) } else { std::fs::rename(exact(&f.path), exact(&to)) } {
        Ok(()) => {
            actions::did(Undo::Renamed(to.clone(), f.path.clone()));
            listed_soon(&to, false);
            t("status.renamed").replace("{name}", &name)
        }
        Err(e) => t("status.failed").replace("{e}", &e.to_string()),
    };
    if let Some(win) = state::pane_untracked(f.pane).map(|p| p.win) {
        actions::flash(win, msg);
    }
    super::search::relist_soon();
}

/// A selection renamed together: `name (1)`, `name (2)`… in list order from the one typed over, each keeping its
/// own extension, as Explorer does. A number already taken is skipped (`rename_all`).
fn rename_all(pane: PaneId, name: &str, paths: Vec<String>) {
    let exact = crate::infrastructure::fileops::exact;
    let to = crate::support::numbered(name, &paths, |p| exact(p).exists());
    super::preview::release(&paths);
    let (mut done, mut err) = (Vec::new(), None);
    for (p, to) in paths.iter().zip(to) {
        match std::fs::rename(exact(p), exact(&to)) {
            Ok(()) => done.push((to, p.clone())),
            Err(e) => err = Some(e),
        }
    }
    let msg = match err {
        Some(e) => t("status.failed").replace("{e}", &e.to_string()),
        None => t("status.renamed").replace("{name}", &done.first().map_or(String::new(), |d| d.0.rsplit('\\').next().unwrap_or("").to_string())),
    };
    if let Some((first, _)) = done.first() {
        listed_soon(first, false);
        actions::did(Undo::Moved(done));
    }
    if let Some(win) = state::pane_untracked(pane).map(|p| p.win) {
        actions::flash(win, msg);
    }
    super::search::relist_soon();
}

/// `path` to be selected once listed (within 10 s), and renamed then with `rename`.
pub(crate) fn listed_soon(path: &str, rename: bool) {
    LISTED.with(|l| *l.borrow_mut() = Some((path.to_string(), rename, Instant::now() + Duration::from_secs(10))));
}

/// Explorer's New ▸ was picked on folder `dir`'s empty space: the item that shows up there in the next 10 s opens
/// in rename (`NEW_IN`).
pub(crate) fn expect_new(dir: &str) {
    let names = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().to_lowercase()).collect();
    NEW_IN.with(|n| *n.borrow_mut() = Some((dir.to_string(), names, Instant::now() + Duration::from_secs(10))));
}

/// Pane `id`'s search answered: the item Explorer's New made, or one renamed or made here, selected if it's
/// listed now (`done`'s end).
pub(crate) fn listed(id: PaneId) {
    if let Some((dir, had, until)) = NEW_IN.with(|n| n.borrow_mut().take()) {
        let made = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).find(|p| !had.contains(&p.file_name().unwrap_or_default().to_string_lossy().to_lowercase()));
        match made {
            Some(p) => LISTED.with(|l| *l.borrow_mut() = Some((p.to_string_lossy().into_owned(), true, until))),
            None if Instant::now() < until => NEW_IN.with(|n| *n.borrow_mut() = Some((dir, had, until))),
            None => {}
        }
    }
    let Some((p, rename, until)) = LISTED.with(|l| l.borrow().clone()) else { return };
    if Instant::now() > until {
        LISTED.with(|l| *l.borrow_mut() = None);
        return;
    }
    let r = state::results().with_untracked(|r| r.0.get(&id).cloned().unwrap_or_default());
    let Some(args) = r.shown else { return };
    let hits = crate::find(&args, 0, r.matches.min(5000), &super::search::backend().handle()).hits;
    if let Some(k) = hits.iter().position(|h| h.path.eq_ignore_ascii_case(&p)) {
        let k = super::search::row_of(id, k);
        LISTED.with(|l| *l.borrow_mut() = None);
        super::pane::set_sel(id, vec![(k, k)], Some(k), Some(Some(k)));
        super::pane::show_row(id, k);
        if rename {
            start(id);
        }
    }
}

/// Pane `id`'s rename field, when it has one: over the name, in the list's font, a thin square accent border
/// hugging the text, widening as it's typed into (a tile's: as wide as the tile, growing down, up to five lines).
pub(crate) fn field(id: PaneId) -> Option<AnyElement> {
    let f = global::<Renaming>().with(|r| r.0.clone()).filter(|f| f.pane == id)?;
    let (pad, padv) = (4.0_f32, 2.0_f32);
    let th = 16.0_f32; // the 12 px face's line, as GDI measured it
    let txt = signal(f.name.clone());
    let lines = signal(1.0_f32);
    let tip = signal(false);
    let list_w = move || state::lists().with(|l| l.0.get(&id).map_or(0.0, |l| l.w));
    let width = move || {
        if f.wrap {
            f.r.w + 2.0 * pad
        } else {
            let w = measure_text(REG, &txt.get()).0.ceil() + 2.0 * pad + (th / 3.0).floor();
            w.min(list_w() - (f.r.x - pad) - 2.0).max(28.0)
        }
    };
    let height = move || if f.wrap { lines.get().clamp(1.0, 5.0) * th + 2.0 * padv } else { f.r.h + 2.0 * padv };
    let wrap = f.wrap;
    let input = nsh_core::element::input()
        .absolute()
        .left(px(pad))
        .right(px(pad))
        .top(px(padv))
        .bottom(px(padv))
        .value(move || txt.get())
        .multiline(wrap)
        .selected_range((0, f.stem))
        .auto_focus(true)
        .font_family(FONT)
        .text_size(px(12.0))
        .line_height(nsh_core::LineHeight::Points(Points(LH)))
        .text_color(c(|t| t.text))
        .caret_color(c(|t| t.text))
        .on_change(move |v: &str| {
            // what a name can't have goes (typed or pasted), with a tip saying what that is; a name is one line,
            // however it wraps
            let clean: String = v.chars().filter(|&ch| !BAD_NAME.contains(ch) && ch >= ' ').collect();
            if clean != v {
                tip.set(true);
                spawn(async move {
                    timer(Duration::from_secs(4)).await;
                    tip.set(false);
                });
            }
            TEXT.with(|t| *t.borrow_mut() = clean.clone());
            txt.set(clean);
        })
        .on_submit(move |_: &str| end(true))
        .on_key_press(move |k: &str| {
            if k == "Escape" {
                end(false);
            } else if k == "Enter" {
                end(true);
            }
        })
        .on_blur(move || end(true))
        .on_content_size_change(move |s: &Size<Points>| lines.set((s.height.0 / LH).round().max(1.0)));
    let input = if wrap { input.text_center() } else { input };
    let bad = BAD_NAME.chars().map(String::from).collect::<Vec<_>>().join("  ");
    Some(
        view()
            .absolute()
            .left(px(f.r.x - pad))
            .top(px(f.r.y - padv))
            .w(move || px(width()))
            .h(move || px(height()))
            .border(px(1.0))
            .bg(c(|t| t.bg))
            .border_color(c(|t| t.accent))
            .child(input)
            .child(
                view()
                    .absolute()
                    .left(px(0.0))
                    .top(move || px(height() + 4.0))
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(4.0))
                    .border(px(1.0))
                    .bg(c(|t| t.card))
                    .border_color(c(|t| t.line))
                    .opacity(move || if tip.get() { 1.0_f32 } else { 0.0 })
                    .pointer_events(PointerEvents::None)
                    .child(text(bad).font_family(FONT).text_size(px(12.0)).whitespace_nowrap().text_color(move || hex(now().text))),
            )
            .into_element(),
    )
}
