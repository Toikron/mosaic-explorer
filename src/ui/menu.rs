//! Popup menus, drawn as the old ones (`native.rs`: `Menu`, `Level`, `MItem`, `cascade`, `open_level`, `place`,
//! `follow`, `menu_scroll`, `menu_char`, `search`, `menu_move`, `menu_up`, `settle`, `open_sub`, `menu_key`,
//! `menu_radius`, `paint_menu`): rounded, outlined, shadowed, a check column, submenus opening beside their entry
//! after a pause (or a click, or →), keys like a Win32 menu's, and a searchable kind (a search box over a list of 14
//! rows that scrolls).
//!
//! Each open level is an anchored NSH overlay, so it shows in a popup window of its own and may go past the Mosaic
//! window as the old `WS_POPUP` menus did. While a menu is open a transparent backdrop over the window takes the
//! clicks (one outside closes the menu and goes nowhere else, as the old capture did), the menu takes the keyboard
//! focus (given back to the search box on close when it had it), and every key is the menu's (`keys::on_key` routes
//! them here).
//!
//! API for the other modules: build [`Item`]s, then [`popup`] (a context menu at a window point) or [`show`] (any
//! anchor, minimum width, check column, search box, a callback when it closes). The menu bar is `menubar.rs`, the
//! list's and Explorer's menus and the dropdowns `context.rs`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use nsh_core::prelude::*;

use super::metrics::{label, width, FONT, LH, MENU_H};
use super::state::WinId;
use super::theme::{c, hex, mix, now};

// ---- entries ------------------------------------------------------------------------------------------------

/// One menu entry. `sub` non-empty: a submenu. `sep` (or an empty label): a separator line (the rest ignored).
#[derive(Clone, Default)]
pub(crate) struct Item {
    pub label: String,
    /// The key shown at the right ("Ctrl+C"), muted; a searchable menu finds an entry by it too.
    pub key: String,
    pub checked: bool,
    pub radio: bool,
    pub disabled: bool,
    pub sep: bool,
    /// Its label in the semibold face (Explorer's default verb).
    pub bold: bool,
    /// A 16 px icon in the check column: width, height, straight RGBA.
    pub icon: Option<(u32, u32, Arc<[u8]>)>,
    pub sub: Vec<Item>,
    pub act: Option<Rc<dyn Fn()>>,
}
impl Item {
    pub fn new(label: impl Into<String>, act: impl Fn() + 'static) -> Item {
        Item { label: label.into(), act: Some(Rc::new(act)), ..Default::default() }
    }
    pub fn sep() -> Item {
        Item { sep: true, ..Default::default() }
    }
    pub fn sub(label: impl Into<String>, items: Vec<Item>) -> Item {
        Item { label: label.into(), sub: items, ..Default::default() }
    }
    pub fn key(mut self, k: impl Into<String>) -> Item {
        self.key = k.into();
        self
    }
    pub fn checked(mut self, on: bool) -> Item {
        self.checked = on;
        self
    }
    #[allow(dead_code)]
    pub fn radio(mut self, on: bool) -> Item {
        self.radio = true;
        self.checked = on;
        self
    }
    pub fn disabled(mut self, off: bool) -> Item {
        self.disabled = off;
        self
    }
    #[allow(dead_code)]
    pub fn bold(mut self, on: bool) -> Item {
        self.bold = on;
        self
    }
    /// The icon from `w`×`h` premultiplied BGRA (the shell's menu bitmaps, `native_tabs.rs`' swatches).
    pub fn icon_bgra(mut self, w: i32, h: i32, px: &[u8]) -> Item {
        if w > 0 && h > 0 && px.len() == (w * h * 4) as usize {
            let mut v = Vec::with_capacity(px.len());
            for p in px.chunks_exact(4) {
                let a = p[3];
                let un = |c: u8| if a == 0 { 0 } else { ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8 };
                v.extend_from_slice(&[un(p[2]), un(p[1]), un(p[0]), a]);
            }
            self.icon = Some((w as u32, h as u32, v.into()));
        }
        self
    }
    fn is_sep(&self) -> bool {
        self.sep || self.label.is_empty()
    }
}

/// Where a menu opens.
#[derive(Clone, Copy)]
pub(crate) enum At {
    /// Its top-left at window point (x, y); where it doesn't fit below, it ends at `above` instead.
    Point { x: f32, y: f32, above: f32 },
    /// Under the element carrying the ref (a button), `gap` below it; over it, `gap` above, where there's no room.
    Under(ElementRef, f32),
}

/// How a menu shows and what happens when it closes ([`show`]).
#[derive(Default)]
pub(crate) struct Opts {
    /// At least this wide (a dropdown: its button's width).
    pub min_w: f32,
    /// A check column even when nothing is checked (the dropdowns, the View and Search menus).
    pub checks: bool,
    /// A search box: typing narrows it to the entries whose label or key text has what was typed (no submenus).
    pub find: bool,
    /// Opened from the keyboard: its first entry lit (else the checked one, as the old `cascade`).
    pub keys: bool,
    /// The menu-bar menu it is (`menubar.rs`): its button stays lit, pointing at another switches.
    pub bar: Option<usize>,
    /// Runs once it closes, after the picked entry's action (Explorer's menu lets its helper go there).
    pub done: Option<Box<dyn FnOnce()>>,
    /// The pointer moved over the window under it (window points): the address's parts switch menus so.
    pub over: Option<Rc<dyn Fn(f32, f32)>>,
}

// ---- the open menu ------------------------------------------------------------------------------------------

/// One open level: the first, or a submenu opened from the entry `from` of the one before it.
struct Level {
    items: Vec<Item>,
    hover: Option<usize>,
    from: usize,
    /// A searchable menu's first row shown in its list.
    first: usize,
    /// Room at the left for checkmarks and icons.
    gutter: f32,
    wd: f32,
    ht: f32,
    /// Bumped when it is made (a new overlay) and when its rows change (search, scroll).
    id: u64,
    rows: u64,
}

struct Menu {
    win: WinId,
    /// Commands belong to the view that opened the menu. The popup's rows
    /// are disposed on close, cancelling any tasks spawned under them.
    owner: Owner,
    at: At,
    levels: Vec<Level>,
    /// The entry the mouse came to: after a pause its submenu opens, or others close; `aim_n` counts the moves.
    aim: Option<(usize, usize)>,
    aim_n: u64,
    /// A searchable menu's search box, and all its entries.
    find: Option<(Field, Vec<Item>)>,
    bar: Option<usize>,
    /// The search box had the keyboard focus when it opened: it gets it back.
    restore: bool,
    done: Option<Box<dyn FnOnce()>>,
    over: Option<Rc<dyn Fn(f32, f32)>>,
}

thread_local! {
    static MENU: RefCell<Option<Menu>> = const { RefCell::new(None) };
    static IDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn next_id() -> u64 {
    IDS.with(|n| {
        n.set(n.get() + 1);
        n.get()
    })
}

/// What the overlays are made from: the window showing a menu, each level's ids (`Level::id`, `Level::rows`),
/// the menu-bar menu open.
#[derive(Clone, Default, PartialEq)]
struct Shape {
    win: Option<WinId>,
    levels: Vec<(u64, u64)>,
    bar: Option<usize>,
}
/// Each level's lit entry.
#[derive(Clone, Default, PartialEq)]
struct Lit(Vec<Option<usize>>);
/// A searchable menu's search text, caret and selection start.
#[derive(Clone, Default, PartialEq)]
struct Typed(String, usize, usize);

fn shape() -> Signal<Shape> {
    global::<Shape>()
}

/// The signals brought up to date with the menu (only the ones that changed notify).
fn publish() {
    let (s, l, t) = MENU.with(|m| match m.borrow().as_ref() {
        None => (Shape::default(), Lit::default(), Typed::default()),
        Some(m) => (
            Shape { win: Some(m.win), levels: m.levels.iter().map(|l| (l.id, l.rows)).collect(), bar: m.bar },
            Lit(m.levels.iter().map(|l| l.hover).collect()),
            m.find.as_ref().map_or(Typed::default(), |(f, _)| Typed(f.q.clone(), f.caret, f.anchor)),
        ),
    });
    fn put<T: PartialEq + 'static>(sig: Signal<T>, v: T) {
        if sig.with_untracked(|o| *o != v) {
            sig.set(v);
        }
    }
    put(shape(), s);
    put(global::<Lit>(), l);
    put(global::<Typed>(), t);
}

/// Whether a menu is open in window `win` (untracked).
pub(crate) fn is_open(win: WinId) -> bool {
    MENU.with(|m| m.borrow().as_ref().is_some_and(|m| m.win == win))
}

/// The menu-bar menu open in window `win` (tracked): its button stays lit.
pub(crate) fn bar_open(win: WinId) -> Option<usize> {
    shape().with(|s| if s.win == Some(win) { s.bar } else { None })
}

/// The open menu took the keyboard focus from window `win`'s search box (which then still looks focused).
pub(crate) fn took_focus(win: WinId) -> bool {
    MENU.with(|m| m.borrow().as_ref().is_some_and(|m| m.win == win && m.restore))
}

// ---- metrics (`open_level`) ---------------------------------------------------------------------------------

/// Padding inside the 1 px border: left and right, top and bottom.
const PAD: f32 = 4.0;
const TOP: f32 = 2.0;
/// Rows as tall as Windows' own menus' (22, 9 for a line).
const RH: f32 = 22.0;
const SEP_H: f32 = 9.0;
/// A searchable menu: its search box's band, and the rows its list shows at a time.
const HEAD: f32 = 34.0;
const CAP: usize = 14;
/// `menu_radius`.
const RADIUS: f32 = 6.0;

fn label_w(it: &Item) -> f32 {
    if it.bold {
        measure_text("600 12px 'Segoe UI'", &it.label).0.ceil()
    } else {
        width(&it.label)
    }
}

/// A level's gutter, width and height for `items` (`open_level`).
fn measure(items: &[Item], min_w: f32, checks: bool, find: bool) -> (f32, f32, f32) {
    let lw = items.iter().map(label_w).fold(0.0, f32::max);
    let kw = items.iter().map(|i| width(&i.key)).fold(0.0, f32::max);
    let arrow = if items.iter().any(|i| !i.sub.is_empty()) { 18.0 } else { 0.0 };
    let gutter = if checks || items.iter().any(|i| i.checked || i.icon.is_some()) { 24.0 } else { 0.0 };
    let pad = PAD + 1.0;
    let wd = min_w.max(210.0).max(2.0 * pad + 20.0 + gutter + lw + arrow + if kw > 0.0 { 28.0 + kw } else { 0.0 });
    let rows = if find { CAP as f32 * RH + HEAD } else { items.iter().map(|i| if i.is_sep() { SEP_H } else { RH }).sum() };
    (gutter, wd.ceil(), rows + 2.0 * (TOP + 1.0))
}

fn new_level(items: Vec<Item>, min_w: f32, checks: bool, find: bool, from: usize) -> Level {
    let (gutter, wd, ht) = measure(&items, min_w, checks, find);
    Level { items, hover: None, from, first: 0, gutter, wd, ht, id: next_id(), rows: 0 }
}

/// The first entry that isn't a separator.
fn first_entry(items: &[Item]) -> Option<usize> {
    items.iter().position(|it| !it.is_sep())
}

/// A searchable level's rows shown: from `first`, as many as fit (`place`); the lit one kept in view (`follow`).
fn follow(l: &mut Level, find: bool) {
    if !find {
        return;
    }
    if let Some(h) = l.hover {
        l.first = l.first.min(h).max((h + 1).saturating_sub(CAP));
    }
    l.first = l.first.min(l.items.len().saturating_sub(CAP));
}

// ---- opening and closing ------------------------------------------------------------------------------------

/// A context menu of `items` at window point (`x`, `y`) of window `win` (above it where there's no room below),
/// with the check column (as every old `cascade` but the file list's).
pub(crate) fn popup(win: WinId, x: f32, y: f32, items: Vec<Item>) {
    show(win, At::Point { x, y, above: y }, items, Opts { checks: true, ..Default::default() });
}

/// Show `items` as a menu of window `win` at `at` (`cascade`). A menu open already closes first.
pub(crate) fn show(win: WinId, at: At, items: Vec<Item>, o: Opts) {
    close(None);
    if items.is_empty() {
        if let Some(d) = o.done {
            d();
        }
        return;
    }
    let restore = super::keys::search_focused(win);
    let mut l = new_level(items.clone(), o.min_w, o.checks, o.find, 0);
    l.hover = if o.keys { l.items.iter().position(|i| i.checked).or_else(|| first_entry(&l.items)) } else { l.items.iter().position(|i| i.checked) };
    follow(&mut l, o.find);
    let find = o.find.then(|| (Field::default(), items));
    MENU.with(|m| *m.borrow_mut() = Some(Menu { win, owner: Owner::current(), at, levels: vec![l], aim: None, aim_n: 0, find, bar: o.bar, restore, done: o.done, over: o.over }));
    publish();
}

/// Close the open menu (the old `finish`), then run `act` (the picked entry's) and the menu's own `done`.
pub(crate) fn close(act: Option<Rc<dyn Fn()>>) {
    let Some(m) = MENU.with(|m| m.borrow_mut().take()) else { return };
    publish();
    if m.restore {
        super::keys::focus_search(m.win);
    } else {
        super::keys::menu_closed(m.win); // the list it was taken from
    }
    m.owner.run(|| {
        if let Some(a) = act {
            a();
        }
        if let Some(d) = m.done {
            d();
        }
    });
}

/// The entry `i` of level `k` picked: a submenu opens, a disabled entry does nothing, any other closes the menu
/// and runs.
fn pick(k: usize, i: usize) {
    let what = MENU.with(|m| {
        let g = m.borrow();
        let it = g.as_ref()?.levels.get(k)?.items.get(i)?;
        Some((!it.sub.is_empty(), it.disabled, it.act.clone()))
    });
    match what {
        Some((true, _, _)) => {
            MENU.with(|m| {
                if let Some(m) = m.borrow_mut().as_mut() {
                    m.aim = Some((k, i));
                }
            });
            settle(); // a click opens a submenu straight away
        }
        Some((false, false, act)) => close(Some(act.unwrap_or_else(|| Rc::new(|| {})))),
        _ => {}
    }
}

/// The mouse over entry `i` of level `k` (`menu_move`): lit, and after a pause its submenu opens (`settle`).
fn point(k: usize, i: usize) {
    let n = MENU.with(|m| {
        let mut g = m.borrow_mut();
        let m = g.as_mut().filter(|m| m.aim != Some((k, i)))?;
        let l = m.levels.get_mut(k)?;
        if l.items.get(i).is_none_or(|it| it.is_sep()) {
            return None;
        }
        l.hover = Some(i);
        m.aim = Some((k, i));
        m.aim_n += 1;
        Some(m.aim_n)
    });
    let Some(n) = n else { return };
    publish();
    spawn(async move {
        timer(Duration::from_millis(250)).await;
        if MENU.with(|m| m.borrow().as_ref().is_some_and(|m| m.aim_n == n)) {
            settle();
        }
    });
}

/// Where the mouse came to rest: the submenus that aren't that entry's close, its own opens.
fn settle() {
    let open = MENU.with(|m| {
        let mut g = m.borrow_mut();
        let m = g.as_mut()?;
        let (k, i) = m.aim.filter(|a| a.0 < m.levels.len())?;
        let keep = if m.levels.get(k + 1).is_some_and(|l| l.from == i) { k + 2 } else { k + 1 };
        m.levels.truncate(keep);
        let it = m.levels[k].items.get(i)?;
        (keep == k + 1 && !it.sub.is_empty() && !it.disabled).then_some((k, i))
    });
    match open {
        Some((k, i)) => open_sub(k, i, false),
        None => publish(),
    }
}

/// The submenu of entry `i` of level `k` (the deepest), its first entry lit when opened from the keyboard.
fn open_sub(k: usize, i: usize, keys: bool) {
    MENU.with(|m| {
        let mut g = m.borrow_mut();
        let Some(m) = g.as_mut() else { return };
        let Some(items) = m.levels.get(k).and_then(|l| l.items.get(i)).map(|it| it.sub.clone()) else { return };
        m.levels.truncate(k + 1);
        let mut l = new_level(items, 0.0, false, false, i);
        if keys {
            l.hover = first_entry(&l.items);
        }
        m.levels.push(l);
    });
    publish();
}

/// The wheel over a searchable menu: `d` rows on (`menu_scroll`).
fn scroll(d: isize) {
    MENU.with(|m| {
        let mut g = m.borrow_mut();
        let Some(m) = g.as_mut().filter(|m| m.find.is_some()) else { return };
        let l = &mut m.levels[0];
        l.first = l.first.saturating_add_signed(d).min(l.items.len().saturating_sub(CAP));
        l.rows += 1;
        m.aim = None;
    });
    publish();
}

/// Change a searchable menu's search text; on a change only the entries that match show, the first one lit
/// (`search`).
fn search(edit: impl FnOnce(&mut Field)) {
    MENU.with(|m| {
        let mut g = m.borrow_mut();
        let Some(m) = g.as_mut() else { return };
        let Some((f, all)) = m.find.as_mut() else { return };
        let was = f.q.clone();
        edit(f);
        if f.q == was {
            return; // the caret moved, or a selection: the same list
        }
        let q = f.q.to_lowercase();
        let l = &mut m.levels[0];
        l.items = all.iter().filter(|i| i.label.to_lowercase().contains(&q) || i.key.to_lowercase().contains(&q)).cloned().collect();
        l.first = 0;
        l.hover = (!l.items.is_empty()).then_some(0);
        l.rows += 1;
        m.aim = None;
    });
    publish();
}

/// Text typed into a searchable menu (`menu_char`).
pub(crate) fn type_text(s: &str) {
    let s: String = s.chars().filter(|c| !c.is_control()).collect();
    if !s.is_empty() {
        search(|f| f.insert(&s));
    }
}

// ---- keys (`menu_key`) --------------------------------------------------------------------------------------

/// A key while a menu is open: every key is the menu's. True (handled) while one is open.
pub(crate) fn key(e: &KeyEvent) -> bool {
    let Some((find_empty, depth, bar)) = MENU.with(|m| m.borrow().as_ref().map(|m| (m.find.as_ref().map(|f| f.0.q.is_empty()), m.levels.len(), m.bar))) else {
        return false;
    };
    let k = e.key.as_str();
    let (ctrl, shift, alt) = (e.modifiers.ctrl, e.modifiers.shift, e.modifiers.alt);
    // a searchable menu: Space types, Esc clears what was typed before it closes the menu, and a text box's keys
    // (the caret, selecting, Ctrl+Backspace a word, Ctrl+A/C/X/V)
    match (find_empty, k) {
        (Some(_), " ") if !ctrl && !alt => {
            search(|f| f.insert(" "));
            return true;
        }
        (Some(false), "Escape") => {
            search(|f| *f = Field::default());
            return true;
        }
        (Some(_), _) => {
            let (mut clip, mut mine) = (None, false);
            search(|f| mine = f.key(e, &mut clip));
            match clip {
                Some(Clip::Copy(s)) => _ = super::actions::clip_put(std::ptr::null_mut(), &s),
                Some(Clip::Paste) => {
                    let s = super::actions::clip_read().unwrap_or_default();
                    let line = s.lines().next().unwrap_or("").to_string();
                    search(|f| f.insert(&line));
                }
                None => {}
            }
            if mine {
                return true;
            }
        }
        _ => {}
    }
    enum Then {
        Stay,
        Open(usize, usize),
        Back,
        Pick(usize, usize),
        Close,
        Bar(usize),
    }
    let then = MENU.with(|m| {
        let mut g = m.borrow_mut();
        let Some(m) = g.as_mut() else { return Then::Stay };
        m.aim = None; // the keys lead now, not where the mouse last was
        let find = m.find.is_some();
        let l = &mut m.levels[depth - 1];
        let n = l.items.len() as isize;
        let items = &l.items;
        let step = |from: isize, d: isize| -> Option<usize> { (1..=n).map(|k| (from + d * k).rem_euclid(n.max(1)) as usize).find(|&i| !items[i].is_sep()) };
        match k {
            "ArrowDown" => l.hover = step(l.hover.map_or(-1, |h| h as isize), 1),
            "ArrowUp" => l.hover = step(l.hover.map_or(n, |h| h as isize), -1),
            "Home" => l.hover = step(-1, 1),
            "End" => l.hover = step(n, -1),
            "ArrowRight" | "Enter" | " " => {
                let lit = l.hover.and_then(|i| l.items.get(i).map(|it| (i, it)));
                match lit {
                    Some((i, it)) if !it.sub.is_empty() && !it.disabled => return Then::Open(depth - 1, i),
                    Some((i, it)) if k != "ArrowRight" && it.sub.is_empty() && !it.disabled => return Then::Pick(depth - 1, i),
                    // the menu bar's: → goes on to the next menu
                    _ if k == "ArrowRight" && depth == 1 => {
                        if let Some(b) = bar {
                            return Then::Bar((b + 1) % super::menubar::COUNT);
                        }
                    }
                    _ => {}
                }
            }
            "ArrowLeft" | "Escape" if depth > 1 => return Then::Back,
            "ArrowLeft" if !shift => {
                if let Some(b) = bar {
                    return Then::Bar((b + super::menubar::COUNT - 1) % super::menubar::COUNT);
                }
            }
            "Escape" | "Alt" | "F10" | "Tab" => return Then::Close,
            _ => {}
        }
        follow(l, find && depth == 1);
        if find && depth == 1 {
            l.rows += 1;
        }
        Then::Stay
    });
    match then {
        Then::Open(k, i) => open_sub(k, i, true),
        Then::Back => {
            MENU.with(|m| {
                if let Some(m) = m.borrow_mut().as_mut() {
                    m.levels.pop();
                }
            });
            publish();
        }
        Then::Pick(k, i) => pick(k, i),
        Then::Close => close(None),
        Then::Bar(b) => {
            let win = MENU.with(|m| m.borrow().as_ref().map(|m| m.win));
            if let Some(win) = win {
                super::menubar::open(win, b, true);
            }
        }
        Then::Stay => publish(),
    }
    true
}

// ---- the search box (`Field`) -------------------------------------------------------------------------------

/// A one-line text box drawn by hand (a searchable menu's): its text, the caret, and where a selection started
/// (byte offsets); edited with Windows' keys.
#[derive(Default, Clone, PartialEq, Debug)]
pub(crate) struct Field {
    pub q: String,
    pub caret: usize,
    pub anchor: usize,
}

/// What a key did to a [`Field`] that reaches outside it.
#[derive(PartialEq, Debug)]
pub(crate) enum Clip {
    Copy(String),
    Paste,
}

impl Field {
    fn sel(&self) -> (usize, usize) {
        (self.caret.min(self.anchor), self.caret.max(self.anchor))
    }
    fn cut(&mut self) -> String {
        let (a, b) = self.sel();
        let s = self.q[a..b].to_string();
        self.q.replace_range(a..b, "");
        (self.caret, self.anchor) = (a, a);
        s
    }
    fn insert(&mut self, s: &str) {
        self.cut();
        self.q.insert_str(self.caret, s);
        self.caret += s.len();
        self.anchor = self.caret;
    }
    /// The caret's place one character, or one word (Ctrl), to the left of `i`: a word's start, as Windows'.
    fn back(&self, i: usize, word: bool) -> usize {
        let mut it = self.q[..i].char_indices().rev().peekable();
        if !word {
            return it.next().map_or(0, |c| c.0);
        }
        while it.next_if(|c| c.1.is_whitespace()).is_some() {}
        let alnum = it.peek().is_some_and(|c| c.1.is_alphanumeric());
        let mut at = it.peek().map_or(0, |c| c.0);
        while let Some(c) = it.next_if(|c| !c.1.is_whitespace() && (c.1.is_alphanumeric() == alnum)) {
            at = c.0;
        }
        at
    }
    /// … to the right: the next word's start.
    fn fwd(&self, i: usize, word: bool) -> usize {
        let mut it = self.q[i..].char_indices().map(|(k, c)| (k + i, c)).peekable();
        if !word {
            return it.nth(1).map_or(self.q.len(), |c| c.0);
        }
        let alnum = it.peek().is_some_and(|c| c.1.is_alphanumeric());
        while it.next_if(|c| !c.1.is_whitespace() && (c.1.is_alphanumeric() == alnum)).is_some() {}
        while it.next_if(|c| c.1.is_whitespace()).is_some() {}
        it.peek().map_or(self.q.len(), |c| c.0)
    }
    /// Key `e`: true when it was the field's (what to copy or paste is put in `clip`).
    fn key(&mut self, e: &KeyEvent, clip: &mut Option<Clip>) -> bool {
        let (ctrl, shift) = (e.modifiers.ctrl, e.modifiers.shift);
        let to = |f: &mut Field, at: usize| {
            f.caret = at;
            if !shift {
                f.anchor = at;
            }
        };
        let (a, b) = self.sel();
        let letter = |c: &str| e.code == c;
        match e.key.as_str() {
            "ArrowLeft" if !shift && !ctrl && a != b => to(self, a),
            "ArrowRight" if !shift && !ctrl && a != b => to(self, b),
            "ArrowLeft" => to(self, self.back(self.caret, ctrl)),
            "ArrowRight" => to(self, self.fwd(self.caret, ctrl)),
            "Home" => to(self, 0),
            "End" => to(self, self.q.len()),
            "Backspace" | "Delete" if a != b => {
                let s = self.cut();
                if e.key == "Delete" && shift {
                    *clip = Some(Clip::Copy(s)); // Shift+Delete: cut
                }
            }
            "Backspace" => {
                self.anchor = self.back(self.caret, ctrl);
                self.cut();
            }
            "Delete" => {
                self.anchor = self.fwd(self.caret, ctrl);
                self.cut();
            }
            _ if ctrl && letter("KeyA") => (self.anchor, self.caret) = (0, self.q.len()),
            _ if ctrl && letter("KeyC") && a != b => *clip = Some(Clip::Copy(self.q[a..b].to_string())),
            "Insert" if ctrl && a != b => *clip = Some(Clip::Copy(self.q[a..b].to_string())),
            _ if ctrl && letter("KeyX") && a != b => *clip = Some(Clip::Copy(self.cut())),
            _ if ctrl && letter("KeyV") => *clip = Some(Clip::Paste),
            "Insert" if shift => *clip = Some(Clip::Paste),
            _ if (ctrl || shift) && (letter("KeyA") || letter("KeyC") || letter("KeyX") || e.key == "Insert") => {}
            _ => return false,
        }
        true
    }
}

// ---- drawing (`paint_menu`) ---------------------------------------------------------------------------------

/// Window `win`'s menus: a backdrop taking the window's clicks while one is open, and the levels over it. One child
/// of the window's root view (`chrome::window`).
pub(crate) fn layer(win: WinId) -> impl IntoElement {
    let open = computed(move || shape().with(|s| s.win == Some(win)));
    dynamic(move || if open.get() { vec![backdrop(win).into_element(), level(win, 0, None)] } else { Vec::new() })
}

/// The window under the menu: a press (either button) or the wheel anywhere on it closes the menu and goes no
/// further; the pointer over another menu-bar button switches to its menu (`menu_move`'s `BAR`).
fn backdrop(win: WinId) -> impl IntoElement {
    overlay()
        .absolute()
        .inset(px(0.0))
        .on_press_down(move |_: &PressEvent| close(None))
        .on_context_menu(move |_: &ContextMenuEvent| close(None))
        .on_wheel(move |_: &WheelEvent| close(None))
        .on_mouse_move(move |e: &MouseEvent| {
            if let Some(f) = MENU.with(|m| m.borrow().as_ref().and_then(|m| m.over.clone())) {
                return f(e.page_position.x.0, e.page_position.y.0);
            }
            let bar = MENU.with(|m| m.borrow().as_ref().and_then(|m| m.bar));
            if let (Some(b), Some(j)) = (bar, super::menubar::hit(win, e.page_position.x.0, e.page_position.y.0)) {
                if j != b {
                    super::menubar::open(win, j, false);
                }
            }
        })
}

/// Level `k` (its overlay, while it is open), and inside it the level after it. `parent`: the rows of the level
/// before and its box, for a submenu placed beside its entry.
fn level(win: WinId, k: usize, parent: Option<(Rc<Vec<ElementRef>>, ElementRef)>) -> AnyElement {
    let id = computed(move || shape().with(|s| s.levels.get(k).map(|l| l.0)));
    dynamic(move || id.get().and_then(|_| build_level(win, k, parent.clone())))
}

fn build_level(win: WinId, k: usize, parent: Option<(Rc<Vec<ElementRef>>, ElementRef)>) -> Option<AnyElement> {
    let (at, from, gutter, wd, ht, find) = MENU.with(|m| {
        let g = m.borrow();
        let m = g.as_ref()?;
        let l = m.levels.get(k)?;
        Some((m.at, l.from, l.gutter, l.wd, l.ht, m.find.is_some() && k == 0))
    })?;
    let edges = element_ref();
    let shadow = BoxShadow { offset_x: Points(2.0), offset_y: Points(2.0), blur: Points(8.0), spread: Points(0.0), color: nsh_core::Color::rgba(0, 0, 0, 90), inset: false };
    let mut o = match (&parent, at) {
        (Some((rows, edge)), _) => match rows.get(from) {
            Some(row) => overlay().anchor_beside(row, edge).placement(Placement::Right).align(Align::Start),
            None => overlay(),
        },
        (None, At::Point { x, y, above }) => overlay()
            .anchor_bounds(move || bounds(nsh_core::prelude::point(px(x), px(above)), size(px(0.0), px((y - above).max(0.0)))))
            .placement(Placement::Bottom)
            .align(Align::Start)
            .margin(px(4.0)),
        (None, At::Under(r, gap)) => overlay().anchor(&r).placement(Placement::Bottom).align(Align::Start).offset(px(gap)).margin(px(4.0)),
    };
    o = o
        .element_ref(&edges)
        .w(px(wd))
        .h(px(ht))
        .flex_col()
        .pt(px(TOP))
        .pb(px(TOP))
        .px(px(PAD))
        .rounded(px(RADIUS))
        .border(px(1.0))
        .bg(c(|t| t.card))
        .border_color(move || {
            let t = now();
            hex(mix(t.line, t.muted, 0.35))
        })
        .shadow([shadow]);
    if k == 0 {
        // the keyboard is the menu's while it is open: its keys reach `keys::on_key` through the window
        let focused = std::cell::Cell::new(false);
        o = o
            .focusable(true)
            .on_layout(move |_: &Bounds<Points>| {
                if !focused.replace(true) {
                    edges.focus();
                }
            })
            .on_press_outside(move |_: &Point<Points>| close(None));
    }
    if find {
        on_key_char(KeyOptions::default(), |s: &str| type_text(s));
        o = o
            .on_wheel(move |e: &WheelEvent| {
                // a notch is 3 rows; a touchpad's smaller steps a row each
                let lines = match e.delta {
                    WheelDelta::Lines(p) => p.y,
                    WheelDelta::Points(p) => p.y.0 / 16.0,
                };
                let d = if lines.abs() >= 1.0 { (lines * 3.0).round() } else { lines.signum() };
                scroll(d as isize);
            })
            .child(search_box());
    }
    let rows_gen = computed(move || shape().with(|s| s.levels.get(k).map(|l| l.1)));
    o.child(dynamic(move || {
        rows_gen.get();
        rows(win, k, gutter, edges)
    }))
    .into_element()
    .into()
}

/// The search box of a searchable menu (the language list's, a long folder list's), with its placeholder,
/// selection and caret.
fn search_box() -> impl IntoElement {
    let typed = move || global::<Typed>().get();
    let at = move |i: usize| typed().0.get(..i).map_or(0.0, width);
    // text x in the box (inside its 1 px border): 8 − 1
    let x = 7.0;
    let ty = ((26.0 - 2.0 - LH) / 2.0).floor();
    view().h(px(HEAD)).flex_shrink_0().child(
        view()
            .relative()
            .mt(px(2.0))
            .h(px(26.0))
            .rounded(px(4.0))
            .border(px(1.0))
            .bg(c(|t| t.bg))
            .border_color(move || {
                let t = now();
                hex(mix(t.line, t.accent, 0.5))
            })
            .child(
                view()
                    .absolute()
                    .top(px(ty))
                    .h(px(LH))
                    .left(move || {
                        let t = typed();
                        px(x + at(t.1.min(t.2)))
                    })
                    .w(move || {
                        let t = typed();
                        px(at(t.1.max(t.2)) - at(t.1.min(t.2)))
                    })
                    .bg(move || hex(now().accent).opacity(0.35)),
            )
            .child(
                label(move || {
                    let t = typed();
                    SharedString::from(if t.0.is_empty() { crate::i18n::t("menubar.search").to_string() } else { t.0 })
                })
                .absolute()
                .top(px(ty))
                .left(move || px(if typed().0.is_empty() { x + 2.0 } else { x }))
                .text_color(move || hex(if typed().0.is_empty() { now().muted } else { now().text })),
            )
            .child(view().absolute().top(px(ty)).h(px(LH)).w(px(1.0)).left(move || px(x + at(typed().1))).bg(c(|t| t.accent))),
    )
}

/// Level `k`'s rows (a searchable one's: those from its first that fit), and the level after it.
fn rows(win: WinId, k: usize, gutter: f32, edges: ElementRef) -> Vec<AnyElement> {
    let Some((items, first, find)) = MENU.with(|m| {
        let g = m.borrow();
        let m = g.as_ref()?;
        let l = m.levels.get(k)?;
        let find = m.find.is_some() && k == 0;
        Some((l.items.clone(), l.first, find))
    }) else {
        return Vec::new();
    };
    let shown = if find { first..(first + CAP).min(items.len()) } else { 0..items.len() };
    let refs: Vec<ElementRef> = items.iter().map(|_| element_ref()).collect();
    let mut out: Vec<AnyElement> = shown.map(|i| row(k, i, &items[i], gutter, refs[i])).collect();
    out.push(level(win, k + 1, Some((Rc::new(refs), edges))));
    out
}

fn row(k: usize, i: usize, it: &Item, gutter: f32, r: ElementRef) -> AnyElement {
    if it.is_sep() {
        return view()
            .h(px(SEP_H))
            .flex_shrink_0()
            .relative()
            .child(view().absolute().left(px(6.0)).right(px(6.0)).top(px(4.0)).h(px(1.0)).bg(c(|t| t.line)))
            .into_element();
    }
    let lit = move || global::<Lit>().with(|l| l.0.get(k).copied().flatten() == Some(i));
    let off = it.disabled;
    let ty = ((RH - LH) / 2.0).floor();
    let mut v = view()
        .element_ref(&r)
        .relative()
        .h(px(RH))
        .flex_shrink_0()
        .on_mouse_enter(move |_: &MouseEvent| point(k, i))
        .on_mouse_move(move |_: &MouseEvent| point(k, i))
        .on_mouse_up(move |e: &MouseEvent| {
            if matches!(e.button, None | Some(MouseButton::Left) | Some(MouseButton::Right)) {
                pick(k, i)
            }
        })
        .child(
            view()
                .absolute()
                .inset(px(0.0))
                .rounded(px(3.0))
                .border(px(1.0))
                .bg(move || hex(now().hl).opacity(if lit() { 1.0 } else { 0.0 }))
                .border_color(move || {
                    let t = now();
                    hex(mix(t.hl, t.accent, 0.35)).opacity(if lit() { 1.0 } else { 0.0 })
                }),
        );
    if let Some((w, h, px_)) = &it.icon {
        let top = ((RH - 16.0) / 2.0).floor();
        v = v.child(image(nsh_core::element::ImageSrc::rgba(*w, *h, px_.clone())).absolute().left(px(6.0)).top(px(top)).w(px(16.0)).h(px(16.0)).opacity(if off { 0.4 } else { 1.0 }));
    } else if it.checked {
        // in its own column: never over a shortcut
        v = v.child(label("✓").absolute().left(px(8.0)).top(px(ty)).text_color(c(|t| t.accent)));
    }
    let mut name = label(SharedString::from(it.label.clone())).absolute().left(px(10.0 + gutter)).top(px(ty)).text_color(move || hex(if off { now().muted } else { now().text }));
    if it.bold {
        name = name.font_weight(FontWeight::SEMIBOLD);
    }
    v = v.child(name);
    let mut right = 10.0;
    if !it.sub.is_empty() {
        v = v.child(label("›").absolute().right(px(right)).top(px(ty)).text_color(move || hex(if off { now().muted } else { now().text })));
        right += 18.0;
    }
    if !it.key.is_empty() {
        v = v.child(label(SharedString::from(it.key.clone())).absolute().right(px(right)).top(px(ty)).text_color(c(|t| t.muted)));
    }
    v.into_element()
}

// ---- the menu strip -----------------------------------------------------------------------------------------

/// The menu bar under the title bar (`menubar.rs`).
pub(crate) fn menu_strip(win: WinId) -> impl IntoElement {
    let _ = (MENU_H, FONT);
    super::menubar::strip(win)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_confirmation_survives_popup_disposal() {
        use nsh_core::element::{create_root, RustCall, RustOp, ToJs};
        use nsh_core::{ApproxTextEngine, Core, Op};

        for n in [1, 3] {
            let mut core = Core::new(ApproxTextEngine, size(px(800.0), px(600.0)));
            core.apply(Op::Rust(RustOp {
                call: 0,
                run: RustCall::Op(Box::new(move |_| {
                    let paths = (0..n).map(|i| format!("test-{i}.txt")).collect();
                    let picked = Rc::new(std::cell::Cell::new(false));
                    let flag = picked.clone();
                    let item = Item::new("Delete", move || flag.set(true));
                    let done = move || {
                        assert!(picked.get());
                        super::super::actions::delete(1, 1, paths, true);
                    };
                    show(1, At::Point { x: 0.0, y: 0.0, above: 0.0 }, vec![item], Opts { done: Some(Box::new(done)), ..Default::default() });
                    let (popup, ()) = create_root(|| pick(0, 0));
                    popup.dispose();
                    Ok(Box::new(()) as Box<dyn ToJs>)
                })),
            }))
            .unwrap();
            core.run_component_tasks();
            // Inspect the queued confirmation without showing a dialog or touching files.
            assert_eq!(core.take_main_thread_tasks().len(), 1);
        }
    }

    /// No desktop automation. Simulate the modal answer on NSH's main thread,
    /// dispose the list, then exercise the real Windows worker and restore.
    #[test]
    #[ignore = "moves temporary files into the Windows Recycle Bin and restores them"]
    fn confirmed_delete_recycles_and_restores_after_list_disposal() {
        use crate::infrastructure::fileops;
        use nsh_core::element::{create_root, RustCall, RustOp, ToJs};
        use nsh_core::{ApproxTextEngine, Core, Op};
        use std::fs;
        use std::os::windows::fs::OpenOptionsExt;
        use std::time::{Instant, SystemTime};

        let tag = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("MosaicQA-{tag}"));
        fs::create_dir(&dir).unwrap();
        let sub = dir.join("sub");
        fs::create_dir(&sub).unwrap();
        let path = |p: std::path::PathBuf| p.to_str().unwrap().to_owned();
        let first = path(dir.join("one.txt"));
        let second = path(sub.join("two.txt"));
        let locked = path(dir.join("busy.txt"));
        let missing = path(dir.join("missing.txt"));
        for p in [&first, &second, &locked] {
            fs::write(p, p.as_bytes()).unwrap();
        }
        let lock = fs::OpenOptions::new().read(true).share_mode(0).open(&locked).unwrap();
        for (accept, paths) in [
            (false, vec![first.clone()]),
            (true, vec![first.clone()]),
            (true, vec![missing.clone(), locked.clone(), first.clone(), second.clone()]),
        ] {
            let multi = paths.len() > 1;
            let (tx, rx) = std::sync::mpsc::channel();
            let mut core = Core::new(ApproxTextEngine, size(px(800.0), px(600.0)));
            core.apply(Op::Rust(RustOp {
                call: 0,
                run: RustCall::Op(Box::new(move |_| {
                    let (list, ()) = create_root(|| {
                        let confirm = async move { run_on_main_thread(move || accept).await.unwrap() };
                        super::super::actions::start_delete(1, paths, true, confirm, move |r| tx.send(r).unwrap());
                    });
                    list.dispose();
                    Ok(Box::new(()) as Box<dyn ToJs>)
                })),
            })).unwrap();
            core.run_component_tasks();
            let tasks = core.take_main_thread_tasks();
            assert_eq!(tasks.len(), 1);
            for task in tasks {
                task.run();
            }
            core.run_component_tasks();
            if !accept {
                assert!(matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
                assert!(std::path::Path::new(&first).exists());
                continue;
            }
            let start = Instant::now();
            let report = loop {
                core.run_component_tasks();
                if let Ok(result) = rx.try_recv() {
                    break result.unwrap();
                }
                assert!(start.elapsed() < Duration::from_secs(30), "delete never completed");
                std::thread::sleep(Duration::from_millis(10));
            };
            let restored = fileops::restore(&report.gone);
            assert_eq!(restored, report.gone.len(), "{report:?}");
            assert_eq!(report.gone.len(), if multi { 2 } else { 1 }, "{report:?}");
            assert_eq!(report.failed.len(), if multi { 2 } else { 0 }, "{report:?}");
            assert!(report.failed.iter().all(|(_, reason)| !reason.is_empty()), "{report:?}");
            for p in [&first, &second] {
                assert_eq!(fs::read(p).unwrap(), p.as_bytes());
            }
        }
        drop(lock);
        for p in [first, second, locked] {
            fs::remove_file(p).unwrap();
        }
        fs::remove_dir(sub).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    fn f(q: &str, caret: usize) -> Field {
        Field { q: q.into(), caret, anchor: caret }
    }

    #[test]
    fn a_search_box_moves_by_words_as_windows_does() {
        let x = f("foo bar.baz  qux", 16);
        assert_eq!(x.back(16, true), 13);
        assert_eq!(x.back(13, true), 8);
        assert_eq!(x.back(8, true), 7);
        assert_eq!(x.back(7, true), 4);
        assert_eq!(x.fwd(0, true), 4);
        assert_eq!(x.fwd(4, true), 7);
        let mut y = f("ab", 2);
        y.insert("é");
        assert_eq!((y.q.as_str(), y.caret), ("abé", 4));
        assert_eq!(y.back(4, false), 2);
    }

    #[test]
    fn levels_are_as_wide_as_their_widest_entry_and_never_under_210() {
        let (_, w, h) = measure(&[], 0.0, false, false);
        assert_eq!((w, h), (210.0, 6.0));
        let (_, _, h) = measure(&[], 0.0, false, true);
        assert_eq!(h, CAP as f32 * RH + HEAD + 6.0);
    }
}
