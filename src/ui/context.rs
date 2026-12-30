//! The list's context menu and the dropdowns (`native.rs`: `context_menu`, `explorer_menu` with `verbless`,
//! `item_extras`, `bg_extras`, `entry`, `shell_entries`, `merge`, `tidy`, `drop_menu`).
//!
//! Right-click: Explorer's own menu (IContextMenu, in the `--shell-menu` helper: `crate::shell::menu_items`), with
//! its submenus and every shell extension's entries, drawn as Mosaic's menus are. On items, theirs plus what only
//! Mosaic does; on empty space, the folder on screen's (Paste, New ▸, Open in Terminal…) after View ▸, Sort by ▸
//! and Refresh, as in Explorer. What was picked runs in the helper (`menu_pick`), or in Mosaic for its own entries.

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use nsh_core::prelude::*;

use super::actions::{act, Act};
use super::keys::VIEWS;
use super::menu::{self, At, Item, Opts};
use super::state::{self, PaneId, WinId};
use crate::i18n::t;
use crate::shell;

/// The language changed (`set_lang`): what shows text made at build time reads it to be made again.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct LangTick(pub u64);

/// What an Explorer menu's pick turned out to be.
#[derive(Clone, Copy)]
enum Pick {
    Shell(u32),
    Rename,
    Delete,
    Mine(Act),
}

/// An entry of Mosaic's own in Explorer's menu (`entry`).
fn entry(label: &str, on: bool, a: Act, pick: &Rc<Cell<Option<Pick>>>) -> Item {
    let pick = pick.clone();
    Item::new(label, move || pick.set(Some(Pick::Mine(a)))).checked(on)
}

/// What Mosaic adds to Explorer's menu on items (after its Open group): what only Mosaic does with them.
fn item_extras(dir: bool, pick: &Rc<Cell<Option<Pick>>>) -> Vec<Item> {
    let mut v = Vec::new();
    if dir {
        v.push(entry(t("menu.open_here"), false, Act::OpenHere, pick));
        v.push(entry(t("menu.open_tab"), false, Act::OpenTab, pick));
    }
    v.push(entry(t("menu.open_folder"), false, Act::Reveal, pick));
    v.push(entry(t("menu.search_in"), false, Act::SearchIn, pick));
    if dir {
        v.push(entry(t("menu.find_dupes"), false, Act::Dupes, pick));
    }
    v
}

/// What Mosaic adds to Explorer's menu on empty space (first, as Explorer has them): View ▸, Sort by ▸, Refresh.
fn bg_extras(p: &state::Pane, pick: &Rc<Cell<Option<Pick>>>) -> Vec<Item> {
    // the View size nearest the tiles' own (Ctrl+wheel sizes them in between)
    let near = VIEWS.iter().filter(|v| v.1 > 0).min_by_key(|v| (v.1 - p.size).abs()).map_or(0, |v| v.1);
    let view: Vec<Item> = VIEWS.iter().map(|&(k, s)| entry(t(k), if p.grid { s == near } else { s == 0 }, Act::View(s), pick)).collect();
    let mut sort: Vec<Item> = col_defs().into_iter().map(|(l, k)| entry(l, p.args.sort == k, Act::Sort(k), pick)).collect();
    sort.push(Item::sep());
    sort.push(entry(t("menu.ascending"), p.args.dir != "desc", Act::Desc(false), pick));
    sort.push(entry(t("menu.descending"), p.args.dir == "desc", Act::Desc(true), pick));
    // Paste is Explorer's view's, not the folder's menu's: here too, greyed with no files on the clipboard
    let off = unsafe { windows_sys::Win32::System::DataExchange::IsClipboardFormatAvailable(15) } == 0; // CF_HDROP
    let paste = entry(t("menu.paste"), false, Act::Paste, pick).key("Ctrl+V").disabled(off);
    let link = entry(t("menu.paste_link"), false, Act::PasteLink, pick).disabled(off);
    let grouped = state::store().with_untracked(|s| s.prefs.grouped);
    let mut group: Vec<Item> = col_defs().into_iter().filter(|c| crate::support::GROUPS.contains(&c.1)).map(|(l, k)| entry(l, grouped && p.args.sort == k, Act::Group(k), pick)).collect();
    group.push(Item::sep());
    group.push(entry(t("group.none"), !grouped, Act::Group(""), pick));
    vec![
        Item::sub(t("menubar.view"), view),
        Item::sub(t("menu.sort_by"), sort),
        Item::sub(t("menu.group_by"), group),
        entry(t("menu.refresh"), false, Act::Refresh, pick),
        entry(t("menu.find_dupes"), false, Act::HereDupes, pick),
        Item::sep(),
        paste,
        link,
    ]
}

/// Explorer's menu as entries: picking one notes its command id (Rename, Delete, Cut and Copy on items are
/// Mosaic's own so multi-folder selections, undo/history and preview release all work).
fn shell_entries(v: Vec<shell::MenuItem>, bg: bool, pick: &Rc<Cell<Option<Pick>>>) -> Vec<Item> {
    tidy(
        v.into_iter()
            .map(|s| {
                if s.label.is_empty() {
                    return Item::sep();
                }
                let p = pick.clone();
                let what = if !bg {
                    match s.verb.to_ascii_lowercase().as_str() {
                        "rename" => Pick::Rename,
                        "delete" => Pick::Delete,
                        "cut" => Pick::Mine(Act::Cut),
                        "copy" => Pick::Mine(Act::Copy),
                        _ => Pick::Shell(s.id),
                    }
                } else {
                    Pick::Shell(s.id)
                };
                let mut it = Item::new(s.label, move || p.set(Some(what))).key(s.keys).checked(s.on).disabled(s.off).bold(s.bold).icon_bgra(s.w, s.h, &s.px);
                if !s.sub.is_empty() {
                    it.sub = shell_entries(s.sub, bg, pick);
                    it.act = None;
                }
                it
            })
            .collect(),
    )
}

/// Mosaic's entries into Explorer's: first on empty space, after the Open group on items, set apart by lines.
fn merge(mut shell: Vec<Item>, extras: Vec<Item>, bg: bool) -> Vec<Item> {
    let at = if bg { 0 } else { shell.iter().position(is_sep).map_or(shell.len(), |k| k + 1) };
    shell.splice(at..at, std::iter::once(Item::sep()).chain(extras).chain([Item::sep()]));
    tidy(shell)
}

fn is_sep(i: &Item) -> bool {
    i.sep || i.label.is_empty()
}

/// No separator first, last, or twice in a row; no entry twice (PowerToys adds some both ways).
fn tidy(v: Vec<Item>) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::new();
    let mut seen = HashSet::new();
    for it in v {
        if !is_sep(&it) && !seen.insert(it.label.clone()) {
            continue;
        }
        if !(is_sep(&it) && out.last().is_none_or(is_sep)) {
            out.push(it);
        }
    }
    if out.last().is_some_and(is_sep) {
        out.pop();
    }
    out
}

/// "New" told apart as a verb-less entry of a submenu (its entries report no verb).
fn verbless(v: &[shell::MenuItem], deep: bool, out: &mut Vec<u32>) {
    for i in v {
        if deep && i.verb.is_empty() && i.sub.is_empty() {
            out.push(i.id);
        }
        verbless(&i.sub, true, out);
    }
}

/// Where the mouse is on the screen (where the helper shows what it opens: a copy's questions, Properties).
fn cursor() -> (i32, i32) {
    let mut p = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) };
    (p.x, p.y)
}

/// Explorer's menu at window point (`x`, `y`) of window `win` for `paths` (with `bg`, the folder `paths[0]`'s empty
/// space; none: only `extras`), then what was picked: by Explorer, or by Mosaic for its own entries.
fn explorer_menu(win: WinId, pane: PaneId, paths: Vec<String>, bg: bool, extras: Vec<Item>, pick: Rc<Cell<Option<Pick>>>, x: f32, y: f32) {
    spawn(async move {
        let asked = paths.clone();
        let got = if paths.is_empty() { None } else { blocking(move || shell::menu_items(&asked, bg)).await.ok().flatten() };
        let had = got.is_some();
        let mut news = Vec::new();
        verbless(got.as_deref().unwrap_or_default(), false, &mut news);
        let items = merge(shell_entries(got.unwrap_or_default(), bg, &pick), extras, bg);
        let p = pick.clone();
        let done = move || {
            let picked = p.take();
            if let (Some(dir), Some(Pick::Shell(id))) = (paths.first().filter(|_| bg), picked) {
                if news.contains(&id) {
                    super::actions::expect_new(dir);
                }
            }
            if had {
                let (sx, sy) = cursor();
                let id = match picked {
                    Some(Pick::Shell(id)) => Some(id),
                    _ => None,
                };
                // runs it, or lets the menu go
                std::thread::spawn(move || shell::menu_pick(id, sx, sy));
            }
            match picked {
                Some(Pick::Rename) => act(win, Act::Rename),
                Some(Pick::Delete) => {
                    let shift = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT as i32) } < 0;
                    super::actions::delete(win, pane, paths, !shift);
                }
                Some(Pick::Mine(a)) => mine(win, a),
                _ => {}
            }
        };
        menu::show(win, At::Point { x, y, above: y }, items, Opts { done: Some(Box::new(done)), ..Default::default() });
    });
}

/// One of Mosaic's own entries: the ones on the view done here, the rest by `act`.
fn mine(win: WinId, a: Act) {
    match a {
        Act::Refresh => {
            if let Some(p) = state::focus_untracked(win) {
                super::search::run(p, 0, true);
            }
        }
        a => act(win, a),
    }
}

/// A right-click on pane `id`'s list (`context_menu`): at `e`'s point, or from the keyboard (Shift+F10, the
/// Menu key) at the focused item. An item not selected is selected first; empty space clears the selection and
/// shows the folder's menu.
pub(crate) fn list_menu(id: PaneId, e: &ContextMenuEvent) {
    let Some(p) = state::pane_untracked(id) else { return };
    let win = p.win;
    // the list's top-left in the window
    let (ox, oy) = (e.page_position.x.0 - e.position.x.0, e.page_position.y.0 - e.position.y.0);
    let (x, y) = if e.pointer_type.is_none() {
        // at the focused item, or the list's corner
        let l = state::list_untracked(id);
        let i = l.focus.filter(|_| l.count() > 0).unwrap_or(0);
        let (bx, by) = super::pane::item_spot(id, i);
        let y0 = if l.count() > 0 { by } else { 20.0 };
        (ox + bx + 40.0, oy + y0)
    } else {
        match super::pane::item_at(id, e.position.x.0, e.position.y.0) {
            Some(i) if !state::list_untracked(id).has(i) => super::pane::select(id, i, false, false),
            Some(_) => {}
            // empty space: the folder's menu, not the items'
            None => state::update_list(id, |l| {
                l.sel.clear();
                l.focus = None;
                l.anchor = None;
            }),
        }
        (e.page_position.x.0, e.page_position.y.0)
    };
    let pick: Rc<Cell<Option<Pick>>> = Rc::new(Cell::new(None));
    let l = state::list_untracked(id);
    if l.count() == 0 {
        let here = super::search::listed_dir(&p.args.q);
        let extras = bg_extras(&p, &pick);
        return explorer_menu(win, id, here.into_iter().collect(), true, extras, pick, x, y);
    }
    let one_dir = l.count() == 1 && l.sel.first().and_then(|s| super::search::row_at(id, s.0)).is_some_and(|r| r.is_dir);
    let paths = super::search::sel_paths(id);
    let extras = item_extras(one_dir, &pick);
    explorer_menu(win, id, paths, false, extras, pick, x, y);
}

// ---- dropdowns (`drop_menu`) --------------------------------------------------------------------------------

/// The filter dropdown right of the search box, named and ordered like Everything's (`filters`): (label, the
/// search's `cat`). Labels in the language now.
pub(crate) fn filters() -> [(&'static str, &'static str); 9] {
    [
        (t("filter.everything"), ""),
        (t("filter.audio"), "audio"),
        (t("filter.code"), "code"),
        (t("filter.compressed"), "archives"),
        (t("filter.document"), "documents"),
        (t("filter.executable"), "executables"),
        (t("filter.folder"), "folders"),
        (t("filter.image"), "images"),
        (t("filter.video"), "video"),
    ]
}

/// The columns, as the sort dropdown and Sort by ▸ name them (`col_defs`): (label, the search's `sort`).
pub(crate) fn col_defs() -> [(&'static str, &'static str); crate::support::NCOL] {
    crate::support::col_defs()
}

/// The dropdowns: the toolbar's filter, the status bar's sort (grid view), and the language list (Tools).
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Drop {
    Filter,
    Sort,
    Lang,
}

thread_local! {
    /// Each window's dropdown buttons (`set_button`).
    static BUTTONS: std::cell::RefCell<std::collections::HashMap<(WinId, u8), ElementRef>> = std::cell::RefCell::new(std::collections::HashMap::new());
}

/// The ref the button opening dropdown `d` carries in window `win` (`chrome.rs`: the filter box).
pub(crate) fn set_button(win: WinId, d: Drop, r: ElementRef) {
    BUTTONS.with(|b| b.borrow_mut().insert((win, d as u8), r));
}

/// Dropdown `d` of window `win`: the options under its button (over it, where there's no room below), the current
/// one checked; the language list centred over the window, with a search box.
pub(crate) fn drop_menu(win: WinId, d: Drop) {
    let pane = state::focus_untracked(win);
    let p = pane.and_then(state::pane_untracked);
    // (label, value, a second name shown muted at the right: a language's English one, to find it by either)
    let opts: Vec<(&'static str, &'static str, &'static str)> = match d {
        Drop::Filter => filters().iter().map(|o| (o.0, o.1, "")).collect(),
        Drop::Lang => crate::i18n::LANGS.iter().map(|l| (l.name, l.code, if l.english == l.name { "" } else { l.english })).collect(),
        Drop::Sort => col_defs().iter().map(|o| (o.0, o.1, "")).collect(),
    };
    let cur = match d {
        Drop::Filter => p.as_ref().map(|p| p.args.cat.clone()).unwrap_or_default(),
        Drop::Lang => crate::i18n::lang(),
        Drop::Sort => p.as_ref().map(|p| p.args.sort.clone()).unwrap_or_default(),
    };
    let items = opts
        .iter()
        .map(|&(l, v, e)| {
            Item::new(l, move || match d {
                Drop::Lang => set_lang(v),
                _ => {
                    let Some(id) = pane else { return };
                    state::update_pane(id, |p| match d {
                        Drop::Filter => p.args.cat = v.into(),
                        _ => p.args.sort = v.into(),
                    });
                    match d {
                        // the status bar shows the filter
                        Drop::Filter => super::search::run(id, 0, false),
                        // the user's sort: kept as the folder's own, and listed again
                        _ => super::search::resort(id),
                    }
                }
            })
            .key(e)
            .checked(v == cur)
        })
        .collect();
    let (at, min_w) = if d == Drop::Lang {
        // too many options to read as a flyout under a small button: centred over the window, like a little dialog
        // with a search box
        let (w, h) = state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).map_or((0.0, 0.0), |w| w.size));
        let dialog_w = 260.0;
        let (x, y) = (w / 2.0 - dialog_w * 3.0 / 4.0, h / 2.0 - dialog_w);
        (At::Point { x, y, above: y }, dialog_w * 3.0 / 2.0)
    } else {
        let Some(r) = BUTTONS.with(|b| b.borrow().get(&(win, d as u8)).copied()) else { return };
        (At::Under(r, 4.0), button_w(win, d))
    };
    menu::show(win, at, items, Opts { min_w, checks: true, find: d == Drop::Lang, ..Default::default() });
}

/// The width of dropdown `d`'s button: the filter's as `chrome.rs` lays it out (`tools`), the sort's as its text.
fn button_w(win: WinId, d: Drop) -> f32 {
    let _ = win;
    let widest = |o: &[(&str, &str)]| o.iter().map(|f| super::metrics::width(f.0)).fold(0.0, f32::max);
    match d {
        Drop::Filter => (widest(&filters()) + 8.0 + 26.0 + 2.0).max(150.0),
        _ => widest(&col_defs()) + 8.0 + 26.0 + 2.0,
    }
}

/// The UI's language, live (`set_lang`).
pub(crate) fn set_lang(code: &str) {
    crate::i18n::set_lang(code);
    super::side::relabel(); // the sidebar's rows (`retranslate`)
    super::save();
    global::<LangTick>().update(|t| t.0 += 1);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn it(l: &str) -> Item {
        Item::new(l, || {})
    }

    #[test]
    fn mosaic_entries_go_after_explorers_open_group_with_tidy_lines() {
        let shell = vec![it("Open"), Item::sep(), it("Cut"), it("Copy"), Item::sep()];
        let v = merge(shell, vec![it("Open here"), it("Open")], false);
        let names: Vec<&str> = v.iter().map(|i| if is_sep(i) { "-" } else { i.label.as_str() }).collect();
        assert_eq!(names, ["Open", "-", "Open here", "-", "Cut", "Copy"]);
        let v = merge(Vec::new(), vec![it("View")], true);
        assert_eq!(v.len(), 1);
    }
}
