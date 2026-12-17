//! The window around the panes (`native.rs` `layout_at` / `paint_band`): the menu strip, the toolbar (back,
//! forward, up, the search box, the search toggles, the filter dropdown) and the status bar with its view
//! controls. Every rectangle is the old one: computed from the window's width with the same numbers.

use nsh_core::prelude::*;

use super::metrics::{label, width, BAR_H, BOX_H, CTL_H, FONT, LH, TOOL_H};
use super::paint;
use super::search;
use super::state::{self, PaneId, WinId};
use super::theme::{c, hex, now};

/// The focused pane of window `win` (tracked).
fn focus(win: WinId) -> Option<PaneId> {
    state::focus_of(win)
}

/// A field of the focused pane's search arguments (tracked).
fn arg<R: Default>(win: WinId, f: impl FnOnce(&crate::SearchArgs) -> R) -> R {
    focus(win).and_then(state::pane).map(|p| f(&p.args)).unwrap_or_default()
}

/// The status bar's switches (prefs, and the focused pane's view), as the old `Ui` fields.
#[derive(Clone, Copy, PartialEq)]
struct Bar {
    folded: bool,
    grid: bool,
    windows: bool,
    preview: bool,
    smooth: bool,
    browse: u8,
    side: bool,
    timestamps: bool,
}
fn bar(win: WinId) -> Bar {
    let grid = focus(win).and_then(state::pane).is_some_and(|p| p.grid);
    state::store().with(|s| {
        let p = &s.prefs;
        Bar { folded: p.folded, grid, windows: p.windows, preview: p.show_pv, smooth: p.smooth, browse: p.browse, side: p.show_side, timestamps: p.timestamps }
    })
}

/// Window `win`'s width (tracked).
fn win_w(win: WinId) -> f32 {
    state::store().with(|s| s.wins.iter().find(|w| w.id == win).map_or(0.0, |w| w.size.0))
}

/// Window `win`'s content.
pub(crate) fn window(win: WinId) -> impl IntoElement {
    super::dialogs::track(win); // where its dialogs open
    // a Save/Open window: the status bar right under the toolbar, its own bar along the bottom (`save.rs`)
    let saving = super::save::active();
    view()
        .size_full()
        .flex_col()
        .bg(c(|t| t.bg))
        // only a real change is written: everything laid out from the size would lay out again, and call this again
        .on_layout(move |r: &Bounds<Points>| {
            let size = (r.size.width.0, r.size.height.0);
            if state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).is_some_and(|w| w.size != size)) {
                state::update_win(win, |w| w.size = size);
            }
        })
        // a press on no field or list leaves the keyboard focus where it is (a click on the toolbar, a tab, the
        // sidebar or the status bar never took it from the search box or the list: Win32 child windows that don't
        // ask for it), so Enter, Space and the typed letters still go there
        .focusable(false)
        // the window's keys (`keys.rs`): bindings wherever the focus is, and what reaches the window unbound
        .on_key_down(move |e: &KeyEvent| super::keys::on_raw_key(win, e))
        // the mouse's back / forward buttons, anywhere in the window (`WM_APPCOMMAND`): the focused pane's history
        // (a click let go outside the search box: the address shown as text gives way to its parts again)
        .on_mouse_up(move |e: &MouseEvent| {
            let back = match e.button {
                Some(MouseButton::Back) => true,
                Some(MouseButton::Forward) => false,
                Some(MouseButton::Left | MouseButton::Right) => return super::address::clicked(win, e.page_position.x.0, e.page_position.y.0),
                _ => return,
            };
            if let Some(p) = state::focus_untracked(win) {
                search::go_hist(p, back);
            }
        })
        .child(super::keys::bindings(win))
        // the open menu's levels and the backdrop under them (`menu.rs`)
        .child(super::menu::layer(win))
        // the menu bar, and the tab strip along the rest of the row when it's at the top (`tabs::menu_row`)
        .child(view().relative().child(super::tabs::menu_row(win)).child(update_icon(win)))
        .child(toolbar(win))
        .child(saving.then(|| status_bar(win)))
        // the panes (8 below the toolbar: `lh_y`), the tab strip, the sidebar and the preview, down to the status bar
        .child(view().flex_1().relative().child(super::tabs::body(win)))
        .child((!saving).then(|| status_bar(win)))
        .child(super::save::bar(win))
}

/// A newer Mosaic: a green download arrow ends the menu row (lighter pointed at); pressed, the update window.
fn update_icon(win: WinId) -> impl IntoElement {
    let hot = signal(false);
    let sz = LH + 10.0;
    let on = move || super::dialogs::update_pending();
    view()
        .absolute()
        .top(px(6.0))
        .right(px(10.0))
        .w(px(sz))
        .h(px(sz))
        .z_index(3)
        .opacity(move || if on() { 1.0_f32 } else { 0.0 })
        .pointer_events(move || if on() { PointerEvents::Auto } else { PointerEvents::None })
        .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
        .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
        .on_press(move |_: &PressEvent| super::dialogs::update(win))
        .cursor(Cursor::Pointer)
        .tooltip(tip_of(|| crate::i18n::t("update.tip").replace("{v}", &crate::update::pending().map_or(String::new(), |i| i.version))))
        .child(
            canvas(move || {
                let g = crate::update::GREEN;
                let col = hex(if hot.get() { super::theme::mix(g, 0xffffff, 0.3) } else { g });
                let (cx, cy) = (sz / 2.0, sz / 2.0);
                paint::strokes(
                    &[&[(cx, cy - 6.0), (cx, cy + 3.5)], &[(cx - 4.5, cy - 1.0), (cx, cy + 3.5), (cx + 4.5, cy - 1.0)], &[(cx - 6.0, cy + 7.0), (cx + 6.0, cy + 7.0)]],
                    col,
                    2.0,
                )
            })
            .absolute()
            .inset(px(0.0))
            .pointer_events(PointerEvents::None),
        )
}

// ---- toolbar ------------------------------------------------------------------------------------------------

/// What the toolbar's boxes cover, left to right: the search box and the filter; the toggles shown (index into
/// `TOGGLES`, left, width).
#[derive(Clone, PartialEq)]
struct Tools {
    search: (f32, f32),
    filter: (f32, f32),
    toggles: Vec<(usize, f32, f32)>,
}

const TOGGLES: [&str; 7] = ["toolbar.content", "toolbar.metadata", "toolbar.match_case", "toolbar.whole_word", "toolbar.regex", "toolbar.diacritics", "toolbar.timestamps"];
/// Their hover tooltips (`tip_text`): what each does, more fully than its label.
const TOGGLE_TIPS: [&str; 7] = ["tip.content", "tip.tags", "tip.match_case", "tip.whole_word", "tip.regex", "tip.diacritics", "tip.timestamps"];

fn tools(wd: f32) -> Tools {
    let side = 10.0;
    let mut x = side;
    for _ in 0..3 {
        x += BOX_H + 8.0;
    }
    let widest = crate::support::filters().iter().map(|f| width(f.0)).fold(0.0, f32::max);
    let fw = (widest + 8.0 + 26.0 + 2.0).max(150.0);
    let filter = (wd - side - fw, fw);
    let search_left = x - 4.0 + 16.0;
    let min_search = 120.0;
    let mut right = filter.0 - 6.0;
    let mut toggles = Vec::new();
    for (k, key) in TOGGLES.iter().enumerate() {
        let w = width(crate::i18n::t(key)) + 20.0;
        let left = right - w;
        if left < search_left + min_search + 6.0 {
            break;
        }
        toggles.push((k, left, w));
        right = left - 6.0;
    }
    let sr = right.max(search_left + min_search);
    Tools { search: (search_left, sr - search_left), filter, toggles }
}

thread_local! {
    /// Each window's toggle buttons (`toggle_ref`).
    static TOGGLE_REFS: std::cell::RefCell<std::collections::HashMap<(WinId, usize), ElementRef>> = std::cell::RefCell::new(std::collections::HashMap::new());
    /// Each window's toolbar top, in window points (`search_rect`).
    static TOOL_Y: std::cell::RefCell<std::collections::HashMap<WinId, f32>> = std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Where the toolbar's boxes sit in it: centred in the card, (head_h - 1 - menu_h - box_h) / 2 below its top.
fn box_top() -> f32 {
    ((TOOL_H - 1.0 - BOX_H) / 2.0).floor()
}

/// Window `win`'s search box, in window points (the address's parts are hit there: drops, menus switching).
pub(crate) fn search_rect(win: WinId) -> Option<state::Rect> {
    let y = TOOL_Y.with(|t| t.borrow().get(&win).copied())?;
    let l = untracked(|| tools(win_w(win)));
    Some(state::Rect::new(l.search.0, y + box_top(), l.search.1, BOX_H))
}

/// The toolbar's toggle `k` of window `win` (`TOGGLES`' index; 6 = Timestamps), when it is shown (not dropped for
/// room): `--switch-help=N` opens its help under it (`dialogs::track`).
pub(crate) fn toggle_ref(win: WinId, k: usize) -> Option<ElementRef> {
    untracked(|| tools(win_w(win))).toggles.iter().any(|t| t.0 == k).then(|| TOGGLE_REFS.with(|m| m.borrow().get(&(win, k)).copied())).flatten()
}

fn toggle_on(win: WinId, k: usize) -> bool {
    if k == 6 {
        return state::store().with(|s| s.prefs.timestamps);
    }
    arg(win, |a| match k {
        0 => a.content,
        1 => a.tags,
        2 => a.match_case,
        3 => a.whole_word,
        4 => a.regex,
        _ => a.diacritics,
    })
}

fn toggle_field(a: &mut crate::SearchArgs, k: usize) -> &mut bool {
    match k {
        0 => &mut a.content,
        1 => &mut a.tags,
        2 => &mut a.match_case,
        3 => &mut a.whole_word,
        4 => &mut a.regex,
        _ => &mut a.diacritics,
    }
}

/// A search toggle pressed (`flip`): the focused pane searches again, and new panes start with it.
pub(crate) fn flip(win: WinId, k: usize) {
    let Some(id) = state::focus_untracked(win) else { return };
    if k == 6 {
        state::update_prefs(|p| p.timestamps = !p.timestamps);
        crate::datestore::set_enabled(state::store().with_untracked(|s| s.prefs.timestamps));
    } else {
        let mut v = false;
        state::update_pane(id, |p| {
            let f = toggle_field(&mut p.args, k);
            *f = !*f;
            v = *f;
        });
        state::update_prefs(|p| *toggle_field(&mut p.toggles, k) = v);
    }
    super::save();
    search::run(id, 0, false);
}

fn toolbar(win: WinId) -> impl IntoElement {
    let lay = computed(move || tools(win_w(win)));
    let top = box_top();
    let mut v = view()
        .relative()
        .h(px(TOOL_H))
        // a child of the window's root: its top is the window's
        .on_layout(move |r: &Bounds<Points>| TOOL_Y.with(|t| _ = t.borrow_mut().insert(win, r.origin.y.0)))
        .bg(c(|t| t.card))
        .child(view().absolute().top(px(0.0)).left(px(0.0)).right(px(0.0)).h(px(1.0)).bg(c(|t| t.line)))
        .child(view().absolute().bottom(px(0.0)).left(px(0.0)).right(px(0.0)).h(px(1.0)).bg(c(|t| t.line)));
    for (k, dir) in [Nav::Back, Nav::Fwd, Nav::Up].into_iter().enumerate() {
        v = v.child(nav_button(win, dir, 10.0 + k as f32 * (BOX_H + 8.0), top));
    }
    v = v.child(search_box(win, lay, top));
    for slot in 0..TOGGLES.len() {
        let place = move || lay.with(|l| l.toggles.iter().find(|t| t.0 == slot).map(|t| (t.1, t.2)));
        let on = move || toggle_on(win, slot);
        let r = element_ref();
        TOGGLE_REFS.with(|m| m.borrow_mut().insert((win, slot), r));
        v = v.child(
            view()
                .element_ref(&r)
                .absolute()
                .top(px(top))
                .h(px(BOX_H))
                .left(move || px(place().map_or(-1000.0, |p| p.0)))
                .w(move || px(place().map_or(0.0, |p| p.1)))
                .rounded(px(4.0))
                .border(px(1.0))
                .items_center()
                .justify_center()
                .bg(move || hex(if on() { now().hl } else { now().card }))
                .border_color(move || hex(if on() { now().accent } else { now().line }))
                .group()
                .child(label(crate::i18n::t(TOGGLES[slot])).text_color(move || hex(if on() { now().accent } else { now().muted })).group_hover(move |s| s.text_color(move || hex(if on() { now().accent } else { now().text }))))
                .on_press(move |_: &PressEvent| flip(win, slot))
                .cursor(Cursor::Pointer)
                .tooltip(tip_of(move || crate::i18n::t(TOGGLE_TIPS[slot]).to_string()))
                // right-clicked: what it does (Timestamps: the date filter), under it (`dialogs::help`)
                .on_context_menu(move |e: &ContextMenuEvent| {
                    let (x, y) = (e.page_position.x.0 - e.position.x.0, e.page_position.y.0 - e.position.y.0);
                    let w = untracked(place).map_or(0.0, |p| p.1);
                    super::dialogs::help(win, slot, state::Rect::new(x, y, w, BOX_H));
                }),
        );
    }
    v.child(filter_box(win, lay, top))
}

#[derive(Clone, Copy, PartialEq)]
enum Nav {
    Back,
    Fwd,
    Up,
}

fn nav_button(win: WinId, dir: Nav, x: f32, top: f32) -> impl IntoElement {
    let hot = signal(false);
    let on = move || match (dir, focus(win)) {
        (_, None) => false,
        (Nav::Up, Some(p)) => state::pane(p).is_some_and(|p| search::up_dir(&p.args.q).is_some()),
        (Nav::Back, Some(p)) => search::can_go(p, true),
        (Nav::Fwd, Some(p)) => search::can_go(p, false),
    };
    let (w, h) = (BOX_H + 6.0, BOX_H);
    view()
        .absolute()
        .left(px(x))
        .top(px(top))
        .w(px(w))
        .h(px(h))
        .rounded(px(6.0))
        .bg(move || hex(now().hl).opacity(if hot.get() && on() { 1.0 } else { 0.0 }))
        .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
        .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
        .on_press(move |_: &PressEvent| {
            let Some(p) = state::focus_untracked(win) else { return };
            match dir {
                Nav::Up => {
                    search::go_up(p);
                }
                Nav::Back => search::go_hist(p, true),
                Nav::Fwd => search::go_hist(p, false),
            }
        })
        // right-clicked, Back / Forward: the places it goes to, nearest first, as Explorer's (`hist_menu`)
        .on_context_menu(move |e: &ContextMenuEvent| {
            if dir != Nav::Up {
                hist_menu(win, dir == Nav::Back, e.page_position.x.0, e.page_position.y.0);
            }
        })
        // hot (a hand) even while it can't go, as the old toolbar
        .cursor(Cursor::Pointer)
        .tooltip(tip_of(move || {
            crate::i18n::t(match dir {
                Nav::Back => "tip.back",
                Nav::Fwd => "tip.forward",
                Nav::Up => "tip.up",
            })
            .to_string()
        }))
        .child(
            canvas(move || {
                let t = now();
                let col = hex(if !on() { t.line } else if hot.get() { t.accent } else { t.text });
                let (cx, cy) = (w / 2.0, h / 2.0);
                match dir {
                    Nav::Up => paint::arrow_up(cx, cy, 8.0, col, 2.0),
                    _ => paint::arrow(cx, cy, 8.0, dir == Nav::Fwd, col, 2.0),
                }
            })
            .absolute()
            .inset(px(0.0))
            .pointer_events(PointerEvents::None),
        )
}

/// Back's (or Forward's) right-click: the places it goes to, nearest first. ponytail: the last 15.
fn hist_menu(win: WinId, back: bool, x: f32, y: f32) {
    let Some(p) = state::focus_untracked(win) else { return };
    let items: Vec<super::menu::Item> = search::hist_steps(p, back)
        .iter()
        .take(15)
        .enumerate()
        .map(|(k, q)| super::menu::Item::new(super::tabs::place_name(q), move || search::go_hist_by(p, back, k + 1)))
        .collect();
    super::menu::show(win, super::menu::At::Point { x, y, above: y }, items, super::menu::Opts::default());
}

fn search_box(win: WinId, lay: Memo<Tools>, top: f32) -> impl IntoElement {
    let focused = signal(false);
    let field = element_ref();
    super::keys::set_search_ref(win, field);
    super::address::follow(win);
    let box_w = computed(move || lay.with(|l| l.search.1));
    view()
        .absolute()
        .top(px(top))
        .h(px(BOX_H))
        .left(move || px(lay.with(|l| l.search.0)))
        .w(move || px(lay.with(|l| l.search.1)))
        .rounded(px(4.0))
        .border(px(1.0))
        .bg(c(|t| t.bg))
        .border_color(move || hex(if focused.get() { now().accent } else { now().line }))
        // its frame around the field (`Hit::Search`): the field takes the keyboard
        .on_press(move |_: &PressEvent| super::keys::focus_search(win))
        .child(
            nsh_core::element::input()
                .absolute()
                // the old edit: right of the folder's parts (else 8 in), up to the copy button (in the
                // border-inset box: 5 + its width from the right)
                .left(move || px(super::address::text_left(win, box_w.get())))
                .top(px(0.0))
                .bottom(px(0.0))
                .right(move || px(5.0 + super::address::copy_w(win)))
                .value(move || super::address::shown(win))
                .on_change(move |v: &str| super::address::typed(win, v))
                // a double-click in the empty box, a folder listed: its path as text
                .on_press(move |e: &PressEvent| {
                    if e.clicks == 2 && super::address::box_text(win).is_empty() && super::address::has_parts(win) {
                        super::address::raw_box(win);
                    }
                })
                .font_family(super::metrics::FONT)
                .text_size(px(12.0))
                .text_color(c(|t| t.text))
                .caret_color(c(|t| t.text))
                .auto_focus(true)
                .element_ref(&field)
                .on_selection_change(move |s: &Selection| super::keys::search_sel(win, s.start, s.end))
                .on_focus(move || {
                    focused.set(true);
                    super::keys::search_focus(win, true);
                })
                .on_blur(move || {
                    super::keys::search_focus(win, false);
                    // a menu took the keyboard for a while: the box still has it, as a Win32 menu left it
                    let menu = super::menu::took_focus(win);
                    focused.set(menu);
                    if !menu {
                        super::address::cook(win, false); // left: the path's parts again
                    }
                }),
        )
        // the folder it searches in: its path's parts, left of the words
        .child(super::address::parts(win, box_w))
        .child(copy_path(win, lay))
}

/// The copy button at the search box's right end, shown while a folder is listed (`Hit::CopyPath`): two sheets,
/// the front one over the back one's corner. Its room is always kept, so nothing moves when it comes and goes.
fn copy_path(win: WinId, lay: Memo<Tools>) -> impl IntoElement {
    let hot = signal(false);
    let cs = BOX_H - 6.0;
    let here = move || focus(win).and_then(search::here);
    let copied = move || super::address::copied(win);
    let (s, o) = (9.0, 3.0);
    let x0 = ((cs - s - o) / 2.0).floor();
    let col = move || hex(if hot.get() { now().text } else { now().muted });
    let sheet = move |d: f32, front: bool| {
        view()
            .absolute()
            .left(px(x0 + d))
            .top(px(x0 + d))
            .w(px(s))
            .h(px(s))
            .rounded(px(1.5))
            .border(px(1.0))
            .border_color(col)
            .bg(move || if front { hex(if hot.get() { now().hl } else { now().bg }) } else { hex(now().bg).opacity(0.0) })
    };
    view()
        .absolute()
        // in the box's border-inset coordinates: 3 from its right end and top
        .left(move || px(lay.with(|l| l.search.1) - 3.0 - super::address::copy_w(win) - 1.0))
        .top(px(2.0))
        .w(move || px(super::address::copy_w(win)))
        .h(px(cs))
        .rounded(px(4.0))
        .bg(move || hex(now().hl).opacity(if hot.get() || copied() { 1.0 } else { 0.0 }))
        .opacity(move || if here().is_some() { 1.0_f32 } else { 0.0 })
        .pointer_events(move || if here().is_some() { PointerEvents::Auto } else { PointerEvents::None })
        .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
        .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
        .cursor(Cursor::Pointer)
        .tooltip(tip_of(|| crate::i18n::t("menu.copy_path").to_string()))
        .on_press(move |_: &PressEvent| {
            let Some(d) = untracked(here) else { return };
            spawn(async move {
                // SAFETY: the clipboard opened and closed on the UI thread, with no owner window, as the old code
                let ok = run_on_main_thread(move || unsafe { crate::support::clip_text(std::ptr::null_mut(), &d) }).await.unwrap_or(false);
                if ok {
                    super::actions::flash(win, crate::i18n::t("status.path_copied").into());
                    super::address::note_copied(win);
                }
            });
        })
        // just clicked: "Copied" in its place for a moment
        .child(
            view()
                .absolute()
                .inset(px(0.0))
                .items_center()
                .justify_center()
                .opacity(move || if copied() { 1.0_f32 } else { 0.0 })
                .pointer_events(PointerEvents::None)
                .child(label(|| SharedString::from(crate::i18n::t("history.copied"))).text_color(c(|t| t.text))),
        )
        .child(sheet(0.0, false).opacity(move || if copied() { 0.0_f32 } else { 1.0 }))
        .child(sheet(o, true).opacity(move || if copied() { 0.0_f32 } else { 1.0 }))
}

fn filter_box(win: WinId, lay: Memo<Tools>, top: f32) -> impl IntoElement {
    let hot = signal(false);
    let name = move || {
        let cat = arg(win, |a| a.cat.clone());
        crate::support::filters().iter().find(|m| m.1 == cat).map_or(crate::i18n::t("filter.everything"), |m| m.0)
    };
    let button = element_ref();
    super::context::set_button(win, super::context::Drop::Filter, button);
    view()
        .element_ref(&button)
        .on_press_down(move |_: &PressEvent| super::context::drop_menu(win, super::context::Drop::Filter))
        .absolute()
        .top(px(top))
        .h(px(BOX_H))
        .left(move || px(lay.with(|l| l.filter.0)))
        .w(move || px(lay.with(|l| l.filter.1)))
        .rounded(px(4.0))
        .border(px(1.0))
        .bg(c(|t| t.bg))
        .border_color(move || hex(if hot.get() { now().muted } else { now().line }))
        .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
        .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
        .tooltip(tip_of(|| crate::i18n::t("tip.filter").to_string()))
        .child(label(move || SharedString::from(name())).absolute().left(px(8.0)).top(px((BOX_H - 2.0 - LH) / 2.0)).text_color(c(|t| t.text)))
        .child(
            // at the box's right end − 13, mid-height (in the box's border-inset coordinates)
            canvas(move || paint::chevron(lay.with(|l| l.filter.1) - 13.0 - 1.0, BOX_H / 2.0 - 1.0, 3.5, true, hex(now().text), 1.25))
                .absolute()
                .inset(px(0.0))
                .pointer_events(PointerEvents::None),
        )
}

// ---- status bar ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Ctl {
    Fold,
    Grid,
    List,
    Windows,
    Preview,
    Smooth,
    Subfolders,
    Browse,
    Side,
    /// Grid view: ▲ / ▼ and the sort dropdown; the active filter's name (double-click clears it).
    Dir,
    Sort,
    Tag,
}

fn ctl_label(k: Ctl) -> &'static str {
    use crate::i18n::t;
    match k {
        Ctl::Fold => "",
        Ctl::Grid => t("toolbar.grid"),
        Ctl::List => t("toolbar.list"),
        Ctl::Windows => "Windows",
        Ctl::Preview => t("toolbar.preview"),
        Ctl::Smooth => t("toolbar.smooth"),
        Ctl::Subfolders => t("toolbar.subfolders"),
        Ctl::Browse => t("toolbar.browse"),
        Ctl::Side => t("toolbar.sidebar"),
        Ctl::Dir | Ctl::Sort | Ctl::Tag => "",
    }
}

/// The controls, right to left from the bar's right end: (control, left, width). `cat`: the filter on.
fn controls(wd: f32, b: Bar, cat: &str) -> Vec<(Ctl, f32, f32)> {
    let mut out = Vec::new();
    let mut x = wd - 10.0;
    let mut push = |k: Ctl, w: f32, gap: f32| {
        out.push((k, x - w, w));
        x = x - w - gap;
    };
    let seg = |k: Ctl| width(ctl_label(k)) + 20.0;
    push(Ctl::Fold, CTL_H, 6.0);
    if !b.folded {
        push(Ctl::Grid, seg(Ctl::Grid), -1.0);
        push(Ctl::List, seg(Ctl::List), -1.0);
        push(Ctl::Windows, seg(Ctl::Windows), 10.0);
        push(Ctl::Preview, seg(Ctl::Preview), 6.0);
        push(Ctl::Smooth, seg(Ctl::Smooth), 6.0);
        push(Ctl::Subfolders, seg(Ctl::Subfolders), -1.0);
        push(Ctl::Browse, seg(Ctl::Browse), 6.0);
        push(Ctl::Side, seg(Ctl::Side), 10.0);
        if b.grid {
            push(Ctl::Dir, width("▲") + 20.0, 6.0);
            let widest = crate::support::col_defs().iter().map(|o| width(o.0)).fold(0.0, f32::max);
            push(Ctl::Sort, widest + 8.0 + 26.0 + 2.0, 6.0);
        }
        if let Some(f) = crate::support::filters().iter().find(|f| !f.1.is_empty() && f.1 == cat) {
            push(Ctl::Tag, width(f.0) + 16.0, 0.0);
        }
    }
    out
}

fn ctl_on(k: Ctl, b: Bar) -> bool {
    match k {
        Ctl::Fold => false,
        Ctl::Grid => !b.windows && b.grid,
        Ctl::List => !b.windows && !b.grid,
        Ctl::Windows => b.windows,
        Ctl::Preview => b.preview,
        Ctl::Smooth => b.smooth,
        Ctl::Subfolders => b.browse == 2,
        Ctl::Browse => b.browse == 1,
        Ctl::Side => b.side,
        Ctl::Dir | Ctl::Sort | Ctl::Tag => false,
    }
}

fn press_ctl(win: WinId, k: Ctl) {
    let pane = state::focus_untracked(win);
    match k {
        Ctl::Dir => {
            if let Some(id) = pane {
                state::update_pane(id, |p| p.args.dir = if p.args.dir == "desc" { "asc" } else { "desc" }.into());
                search::resort(id);
            }
            return;
        }
        // opens on the button going down (`on_press_down`), as the filter
        Ctl::Sort => return,
        Ctl::Tag => return,
        Ctl::Grid | Ctl::List => {
            let grid = k == Ctl::Grid;
            state::update_prefs(|p| {
                p.windows = false;
                p.def_view.0 = grid;
            });
            if let Some(id) = pane {
                state::update_pane(id, |p| p.grid = grid);
            }
        }
        // as the View menu and Alt+P / Alt+B do
        Ctl::Preview => return super::menubar::toggle_preview(),
        Ctl::Side => return super::menubar::toggle_side(),
        Ctl::Windows => {
            if state::store().with_untracked(|s| s.prefs.windows) {
                return;
            }
            state::update_prefs(|b| b.windows = true);
            super::save();
            // this folder's own view and sort
            if let Some(id) = pane {
                search::run(id, 0, false);
            }
            return;
        }
        _ => state::update_prefs(|b| match k {
            Ctl::Fold => b.folded = !b.folded,
            Ctl::Smooth => b.smooth = !b.smooth,
            Ctl::Subfolders => b.browse = if b.browse == 2 { 0 } else { 2 },
            Ctl::Browse => b.browse = if b.browse == 1 { 0 } else { 1 },
            _ => {}
        }),
    }
    // a folder listing on screen is redone under the new browse mode (`set_browse`)
    if matches!(k, Ctl::Subfolders | Ctl::Browse) {
        if let Some(id) = pane {
            let q = state::pane_untracked(id).map(|p| p.args.q).unwrap_or_default();
            if let Some(d) = search::listed_dir(&q) {
                if state::store().with_untracked(|s| s.prefs.browse) > 0 {
                    search::go(id, &search::browse_q(&d));
                }
            }
        }
    }
    super::save();
}

/// A status bar control's hover tooltip (`tip_text`).
fn ctl_tip(k: Ctl, folded: bool) -> String {
    crate::i18n::t(match k {
        Ctl::Fold if folded => "tip.unfold_bar",
        Ctl::Fold => "tip.fold_bar",
        Ctl::Grid => "tip.grid_view",
        Ctl::List => "tip.list_view",
        Ctl::Windows => "tip.windows_view",
        Ctl::Preview => "tip.preview",
        Ctl::Smooth => "tip.smooth",
        Ctl::Subfolders | Ctl::Browse => "tip.browse",
        Ctl::Side => "tip.sidebar",
        Ctl::Dir => "tip.dir",
        Ctl::Sort => "tip.sort",
        Ctl::Tag => "tip.tag",
    })
    .to_string()
}

/// A tooltip's look (as the list's): the card, its line, the 12 px text.
fn tip(s: String) -> AnyElement {
    view()
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(4.0))
        .border(px(1.0))
        .bg(c(|t| t.card))
        .border_color(c(|t| t.line))
        .child(text(s).font_family(FONT).text_size(px(12.0)).line_height(nsh_core::LineHeight::Points(Points(LH))).text_color(c(|t| t.text)))
        .into_element()
}

/// A tooltip whose text follows what `f` reads (the language, a state).
fn tip_of(f: impl Fn() -> String + 'static) -> AnyElement {
    dynamic(move || tip(f())).into_element()
}

/// Corner radii of a segment: the outer corners of a joined group are round.
fn radii(k: Ctl) -> [f32; 4] {
    match k {
        Ctl::Windows | Ctl::Browse => [4.0, 0.0, 0.0, 4.0],
        Ctl::Grid | Ctl::Subfolders => [0.0, 4.0, 4.0, 0.0],
        Ctl::List => [0.0; 4],
        _ => [4.0; 4],
    }
}

fn status_text(win: WinId) -> String {
    super::actions::status_text(win)
}

fn status_bar(win: WinId) -> impl IntoElement {
    let lay = computed(move || controls(win_w(win), bar(win), &arg(win, |a| a.cat.clone())));
    let y = (1.0 + (BAR_H - 1.0 - CTL_H) / 2.0).floor();
    let stop = move || lay.with(|l| l.iter().map(|c| c.1).fold(f32::MAX, f32::min));
    let mut v = view()
        .relative()
        .h(px(BAR_H))
        .bg(c(|t| t.card))
        .child(view().absolute().top(px(0.0)).left(px(0.0)).right(px(0.0)).h(px(1.0)).bg(c(|t| t.line)))
        .child(
            label(move || SharedString::from(status_text(win)))
                .absolute()
                .left(px(10.0))
                .top(px(1.0 + ((BAR_H - 1.0 - LH) / 2.0).floor()))
                .w(move || px((stop() - 20.0 - 10.0).max(0.0)))
                .text_color(c(|t| t.muted)),
        );
    for k in [Ctl::Fold, Ctl::Grid, Ctl::List, Ctl::Windows, Ctl::Preview, Ctl::Smooth, Ctl::Subfolders, Ctl::Browse, Ctl::Side, Ctl::Dir, Ctl::Sort, Ctl::Tag] {
        let place = move || lay.with(|l| l.iter().find(|c| c.0 == k).map(|c| (c.1, c.2)));
        let on = move || ctl_on(k, bar(win));
        let hot = signal(false);
        let r = radii(k);
        let mut b = view()
            .absolute()
            .top(px(y))
            .h(px(CTL_H))
            .left(move || px(place().map_or(-1000.0, |p| p.0)))
            .w(move || px(place().map_or(0.0, |p| p.1)))
            .items_center()
            .justify_center()
            .z_index(move || on() as i32)
            .on_mouse_enter(move |_: &MouseEvent| hot.set(true))
            .on_mouse_leave(move |_: &MouseEvent| hot.set(false))
            .on_press(move |_: &PressEvent| press_ctl(win, k))
            .tooltip(tip_of(move || ctl_tip(k, bar(win).folded)));
        // a hand over the buttons; the dropdown and the filter's name keep the arrow
        if !matches!(k, Ctl::Sort | Ctl::Tag) {
            b = b.cursor(Cursor::Pointer);
        }
        if k == Ctl::Sort {
            let button = element_ref();
            super::context::set_button(win, super::context::Drop::Sort, button);
            let name = move || {
                let key = arg(win, |a| a.sort.clone());
                crate::support::col_defs().iter().find(|m| m.1 == key).map_or(crate::i18n::t("col.name"), |m| m.0)
            };
            b = b
                .element_ref(&button)
                .on_press_down(move |_: &PressEvent| super::context::drop_menu(win, super::context::Drop::Sort))
                .justify_start()
                .rounded(px(4.0))
                .border(px(1.0))
                .bg(c(|t| t.bg))
                .border_color(move || hex(if hot.get() { now().muted } else { now().line }))
                .child(label(move || SharedString::from(name())).absolute().left(px(8.0)).top(px((CTL_H - 2.0 - LH) / 2.0)).text_color(c(|t| t.text)))
                .child(
                    canvas(move || paint::chevron(place().map_or(0.0, |p| p.1) - 13.0 - 1.0, CTL_H / 2.0 - 1.0, 3.5, true, hex(now().text), 1.25))
                        .absolute()
                        .inset(px(0.0))
                        .pointer_events(PointerEvents::None),
                );
        } else if k == Ctl::Dir {
            b = b
                .rounded(px(4.0))
                .border(px(1.0))
                .bg(c(|t| t.card))
                .border_color(c(|t| t.line))
                .child(label(move || SharedString::from(if arg(win, |a| a.dir == "desc") { "▼" } else { "▲" })).text_color(move || hex(if hot.get() { now().text } else { now().muted })));
        } else if k == Ctl::Tag {
            let name = move || {
                let cat = arg(win, |a| a.cat.clone());
                crate::support::filters().iter().find(|m| m.1 == cat).map_or("", |m| m.0)
            };
            b = b
                .rounded(px(4.0))
                .bg(move || hex(now().hl).opacity(if hot.get() { 1.0 } else { 0.0 }))
                // double-click turns the filter off, as in Everything
                .on_press(move |e: &PressEvent| {
                    if e.clicks >= 2 {
                        if let Some(id) = state::focus_untracked(win) {
                            state::update_pane(id, |p| p.args.cat.clear());
                            search::run(id, 0, false);
                        }
                    }
                })
                .child(label(move || SharedString::from(name())).text_color(c(|t| t.accent)));
        } else if k == Ctl::Fold {
            b = b
                .rounded(px(4.0))
                .bg(move || hex(now().hl).opacity(if hot.get() { 1.0 } else { 0.0 }))
                .child(
                    canvas(move || {
                        let t = now();
                        let col = hex(if hot.get() { t.text } else { t.muted });
                        let (cx, cy, d) = (CTL_H / 2.0, CTL_H / 2.0, 3.5);
                        let s = if bar(win).folded { -1.0 } else { 1.0 };
                        paint::strokes(&[&[(cx - s * d / 2.0, cy - d), (cx + s * d / 2.0, cy), (cx - s * d / 2.0, cy + d)]], col, 1.4)
                    })
                    .absolute()
                    .inset(px(0.0))
                    .pointer_events(PointerEvents::None),
                );
        } else {
            b = b
                .rounded_tl(px(r[0]))
                .rounded_tr(px(r[1]))
                .rounded_br(px(r[2]))
                .rounded_bl(px(r[3]))
                .border(px(1.0))
                .bg(move || hex(if on() { now().hl } else { now().card }))
                .border_color(move || hex(if on() { now().accent } else { now().line }))
                .child(label(ctl_label(k)).text_color(move || {
                    let t = now();
                    hex(if on() { t.accent } else if hot.get() { t.text } else { t.muted })
                }));
        }
        v = v.child(b);
    }
    v
}
