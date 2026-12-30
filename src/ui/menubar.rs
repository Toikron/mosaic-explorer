//! The menu bar: File, Edit, View, Tabs, Search, Tools, Help (`native.rs`: `menu_bar_labels`, `menu_bar_popup`,
//! `menu_bar_once`; the Tabs menu is `native_tabs.rs`' `tabs_bar_menu`, built by `tabs::bar_menu`). A press on a
//! label opens its menu under it; while one is open, pointing at another label switches to its menu, and ← / →
//! walk the bar. F10 opens File from the keyboard.

use std::cell::RefCell;
use std::collections::HashMap;

use nsh_core::prelude::*;

use super::actions::{act, Act};
use super::menu::{self, At, Item, Opts};
use super::metrics::{label, width, LH, MENU_H};
use super::state::{self, WinId};
use super::theme::{c, hex, now};
use crate::i18n::t;

/// The menus on the bar.
pub(crate) const COUNT: usize = 7;

/// The classic File/Edit/View/Tabs/Search/Tools/Help strip above the tab row (`menu_bar_labels`), in the language
/// now.
pub(crate) fn labels() -> [&'static str; COUNT] {
    [t("menubar.file"), t("menubar.edit"), t("menubar.view"), t("menubar.tabs"), t("menubar.search"), t("menubar.tools"), t("menubar.help")]
}

thread_local! {
    /// Each window's bar buttons.
    static BUTTONS: RefCell<HashMap<WinId, Vec<ElementRef>>> = RefCell::new(HashMap::new());
}

/// A label's box in the window (`layout_at`'s `Hit::Menu`): from x 8 on, each as wide as its text + 20, from 6
/// down to `lh + 16`.
fn boxes() -> Vec<(f32, f32)> {
    let mut x = 8.0;
    labels()
        .iter()
        .map(|l| {
            let w = width(l) + 20.0;
            x += w;
            (x - w, w)
        })
        .collect()
}

/// The menu-bar label at window point (x, y), if any.
pub(crate) fn hit(win: WinId, x: f32, y: f32) -> Option<usize> {
    let _ = win;
    if !(6.0..LH + 16.0).contains(&y) {
        return None;
    }
    boxes().iter().position(|&(l, w)| x >= l && x < l + w)
}

/// The strip: the labels, lit under the pointer and while their menu is open.
pub(crate) fn strip(win: WinId) -> impl IntoElement {
    // the labels follow the language (`context::set_lang`)
    let lang = computed(|| global::<super::context::LangTick>().get());
    view().h(px(MENU_H)).flex_row().pl(px(8.0)).pt(px(6.0)).child(dynamic(move || {
        lang.get();
        let refs: Vec<ElementRef> = (0..COUNT).map(|_| element_ref()).collect();
        BUTTONS.with(|b| b.borrow_mut().insert(win, refs.clone()));
        labels()
            .into_iter()
            .enumerate()
            .map(|(i, name)| {
                let hot = signal(false);
                view()
                    .element_ref(&refs[i])
                    .h(px(LH + 10.0))
                    .px(px(10.0))
                    .justify_center()
                    .rounded(px(4.0))
                    .bg(move || hex(now().hl).opacity(if hot.get() || menu::bar_open(win) == Some(i) { 1.0 } else { 0.0 }))
                    .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
                    .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
                    .on_press_down(move |_: &PressEvent| open(win, i, false))
                    // the old toolbar tip names the menu (`tip_text`'s `Hit::Menu`)
                    .tooltip(tip(name))
                    .child(label(name).text_color(c(|t| t.text)))
                    .into_element()
            })
            .collect::<Vec<_>>()
    }))
}

/// A tooltip's look (as the list's): the card, its line, the 12 px text.
fn tip(s: &str) -> AnyElement {
    view()
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(4.0))
        .border(px(1.0))
        .bg(c(|t| t.card))
        .border_color(c(|t| t.line))
        .child(label(s.to_string()).text_color(c(|t| t.text)))
        .into_element()
}

/// Open menu `i` of window `win`'s bar under its label (`menu_bar_once`); `keys`: from the keyboard, its first
/// entry lit.
pub(crate) fn open(win: WinId, i: usize, keys: bool) {
    let Some(r) = BUTTONS.with(|b| b.borrow().get(&win).and_then(|v| v.get(i).copied())) else { return };
    let bw = boxes().get(i).map_or(0.0, |b| b.1);
    let o = |checks: bool| Opts { min_w: bw, checks, keys, bar: Some(i), ..Default::default() };
    if i == 3 {
        return menu::show(win, At::Under(r, 4.0), super::tabs::bar_menu(win), o(true));
    }
    let m = if i > 3 { i - 1 } else { i }; // the ones after Tabs, as numbered before it came
    let items = items(win, m);
    menu::show(win, At::Under(r, 4.0), items, o(matches!(m, 2..=5)));
}

fn items(win: WinId, menu: usize) -> Vec<Item> {
    let pane = state::focus_untracked(win);
    let p = pane.and_then(state::pane_untracked);
    let prefs = state::store().with_untracked(|s| s.prefs.clone());
    let a = move |x: Act| move || act(win, x);
    match menu {
        0 => vec![
            Item::new(t("menu.open"), a(Act::Open)).key("Enter"),
            Item::new(t("menu.open_folder"), a(Act::Reveal)),
            Item::sep(),
            Item::new(t("new.folder"), a(Act::NewFolder)).key("Ctrl+Shift+N"),
            Item::sep(),
            Item::new(t("menu.copy_path"), a(Act::Path)),
            Item::new(t("menu.properties"), a(Act::Props)),
            Item::sep(),
            Item::new(t("menu.delete"), a(Act::Del)).key("Del"),
            Item::sep(),
            Item::new(t("menu.exit"), move || super::tabs::close_window(win)).key("Alt+F4"),
        ],
        1 => vec![
            Item::new(t("menu.undo"), a(Act::Undo)).key("Ctrl+Z"),
            Item::new(t("menu.redo"), a(Act::Redo)).key("Ctrl+Y"),
            Item::new(format!("{}…", t("menu.history")), a(Act::History)).key("Ctrl+H"),
            Item::sep(),
            Item::new(t("menu.copy"), a(Act::Copy)).key("Ctrl+C"),
            Item::new(t("menu.cut"), a(Act::Cut)).key("Ctrl+X"),
            Item::sep(),
            Item::new(t("menu.select_all"), a(Act::SelectAll)).key("Ctrl+A"),
            Item::new(t("menu.select_none"), move || select(win, false)),
            Item::new(t("menu.invert_sel"), move || select(win, true)),
        ],
        2 => {
            let grid = p.as_ref().is_some_and(|p| p.grid);
            let size = p.as_ref().map_or(prefs.def_view.1, |p| p.size);
            let args = p.as_ref().map(|p| p.args.clone()).unwrap_or_default();
            vec![
                Item::new(t("menu.view_list"), a(Act::View(0))).checked(!grid),
                Item::new(t("menu.view_grid"), a(Act::View(size))).checked(grid),
                Item::sep(),
                Item::new(t("toolbar.preview"), toggle_preview).key("Alt+P").checked(prefs.show_pv),
                Item::new(t("toolbar.smooth"), || {
                    state::update_prefs(|p| p.smooth = !p.smooth);
                    super::save();
                })
                .checked(prefs.smooth),
                Item::new(t("toolbar.sidebar"), toggle_side).key("Alt+B").checked(prefs.show_side),
                Item::sep(),
                Item::new(t("menu.zoom_in"), move || zoom(win, true)).key("Ctrl++"),
                Item::new(t("menu.zoom_out"), move || zoom(win, false)).key("Ctrl+-"),
                Item::sep(),
                Item::new(format!("{}…", t("menu.theme")), move || super::dialogs::themes(win)),
                Item::new(format!("{}…", t("icons.title")), move || super::dialogs::folder_icons(win)),
                Item::sep(),
                Item::new(t("menu.show_hidden"), move || flip_arg(win, |a| &mut a.hidden)).checked(args.hidden),
                Item::new(t("menu.show_ext"), || flip_pref(|p| &mut p.show_ext)).checked(prefs.show_ext),
                Item::new(t("menu.folder_color"), || {
                    state::update_prefs(|p| p.folder_color = !p.folder_color);
                    super::save();
                })
                .checked(prefs.folder_color),
                Item::new(t("menu.show_system"), move || flip_arg(win, |a| &mut a.system)).checked(args.system),
                Item::new(t("menu.checks"), || flip_pref(|p| &mut p.checks)).checked(prefs.checks),
                Item::new(t("menu.pills"), super::history::toggle_pills).checked(super::history::pills_on()),
            ]
        }
        3 => {
            let args = p.as_ref().map(|p| p.args.clone()).unwrap_or_default();
            let flip = move |k: usize| move || super::chrome::flip(win, k);
            vec![
                Item::new(t("toolbar.match_case"), flip(2)).key("Alt+M").checked(args.match_case),
                Item::new(t("toolbar.whole_word"), flip(3)).key("Alt+W").checked(args.whole_word),
                Item::new(t("toolbar.regex"), flip(4)).key("Alt+E").checked(args.regex),
                Item::new(t("toolbar.diacritics"), flip(5)).key("Alt+D").checked(args.diacritics),
                Item::sep(),
                Item::new(t("toolbar.metadata"), flip(1)).checked(args.tags),
                Item::new(t("toolbar.content"), flip(0)).checked(args.content),
                Item::sep(),
                Item::new(t("toolbar.timestamps"), flip(6)).key("Alt+T").checked(prefs.timestamps),
                Item::sep(),
                Item::new(t("menu.type_search"), || flip_pref(|p| &mut p.type_search)).checked(prefs.type_search),
            ]
        }
        4 => vec![
            Item::new(t("menu.language"), move || super::context::drop_menu(win, super::context::Drop::Lang)),
            Item::sep(),
            Item::new(t("menu.explorer"), || {
                let save = crate::support::save::explorer_on;
                crate::support::save::set_explorer(!save());
                keep("explorer", save()); // turned off, it stays off
            })
            .checked(crate::support::save::explorer_on()),
            Item::new(t("menu.file_windows"), || {
                crate::support::save::set_on(!crate::support::save::on());
                keep("save_dialog", crate::support::save::on());
            })
            .checked(crate::support::save::on()),
            Item::new(format!("{}…", t("apps.title")), move || super::dialogs::apps(win)),
        ],
        _ => vec![
            Item::new(t("menu.about"), move || super::dialogs::about(win)),
            Item::new(format!("{}…", t("menu.check_updates")), move || super::dialogs::check_updates(win)),
            Item::new(t("menu.auto_updates"), move || {
                // a toggle: off, no look and no icon; on, a look now
                if crate::update::prefs().check {
                    crate::update::set_prefs(|p| p.check = false);
                    super::dialogs::refresh_update(); // the icon goes at once
                } else {
                    super::dialogs::check_updates(win);
                }
            })
            .checked(crate::update::prefs().check),
        ],
    }
}

/// A setting the old frontend wrote from elsewhere (the Save window's, Explorer's), written now.
fn keep(key: &str, on: bool) {
    state::update_prefs(|p| {
        p.rest.insert(key.to_string(), (on as u8).to_string());
    });
    super::save();
}

/// A setting on or off (View > Show file name extensions, Item check boxes; Search > Type in the list to search).
fn flip_pref(f: fn(&mut state::Prefs) -> &mut bool) {
    state::update_prefs(|p| {
        let x = f(p);
        *x = !*x;
    });
    super::save();
}

/// Edit > Select none, Invert selection (every item not selected, and none of those that were).
fn select(win: WinId, invert: bool) {
    if let Some(p) = state::focus_untracked(win) {
        super::pane::select_some(p, invert);
    }
}

/// Show hidden / Show system files: the focused pane's search, and the one new panes start with.
fn flip_arg(win: WinId, f: fn(&mut crate::SearchArgs) -> &mut bool) {
    let Some(id) = state::focus_untracked(win) else { return };
    let mut v = false;
    state::update_pane(id, |p| {
        let x = f(&mut p.args);
        *x = !*x;
        v = *x;
    });
    state::update_prefs(|p| *f(&mut p.toggles) = v);
    super::save();
    super::search::run(id, 0, false);
}

fn zoom(win: WinId, bigger: bool) {
    if let Some(p) = state::focus_untracked(win) {
        super::pane::zoom(p, bigger);
    }
}

/// The sidebar on / off (status bar button, View menu, Alt+B: `toggle_side`).
pub(crate) fn toggle_side() {
    state::update_prefs(|p| p.show_side = !p.show_side);
    super::save();
}

/// The preview pane on / off (status bar button, View menu, Alt+P: `toggle_preview`).
pub(crate) fn toggle_preview() {
    state::update_prefs(|p| p.show_pv = !p.show_pv);
    super::save();
}
