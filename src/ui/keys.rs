//! The window's keys (`native.rs`: `dispatch`, `Ui::key`, `key_down`; `native_tabs.rs`: `tab_key`): one router,
//! [`on_key`], for every key the old window answered, wherever the keyboard focus is.
//!
//! NSH reports no raw keys from a focused text input, and a key a binding takes reaches no listener, so the keys
//! are window bindings ([`bindings`]) routed to [`on_key`] with the old meaning: those the search box sends on to
//! the list (↑ ↓ PgUp PgDn Enter Esc) take the key from it while it has the focus; those it edits with (Home, End,
//! Del, Ctrl+A/C/X/V/Z, ...) stay its own there and are the list's elsewhere. Keys no binding names reach
//! [`on_key`] through the window's root view (`on_key_down`), e.g. an open menu's.
//!
//! The keyboard focus is where the old window had it: the search box or the focused pane's list (a click anywhere
//! else leaves it there, `chrome::window`); Tab and Shift+Tab go between the two; the list follows the focused
//! pane (a tab switch, a closed pane, Alt+1…9, a split); a menu gives it back as it closes.

use std::cell::RefCell;
use std::collections::HashMap;

use nsh_core::keymap::{Keystroke, When};
use nsh_core::prelude::*;

use super::actions::{act, Act};
use super::state::{self, WinId};

/// The view sizes Ctrl+Shift+1…6 pick (`VIEWS`: extra large, large, medium, small icons; 0 the list).
pub(crate) const VIEWS: [(&str, i32); 5] = [("menu.icons_xl", state::MAX_SIZE), ("menu.icons_l", 160), ("menu.icons_m", 96), ("menu.icons_s", 48), ("menu.details", 0)];

// ---- the search box's focus ---------------------------------------------------------------------------------

/// Per window: whether the search box has the keyboard focus.
#[derive(Clone, Default, PartialEq)]
struct SearchFocus(HashMap<WinId, bool>);

thread_local! {
    /// Each window's search box (`chrome.rs` puts the ref on it).
    static SEARCH: RefCell<HashMap<WinId, ElementRef>> = RefCell::new(HashMap::new());
    /// Each window's search box selection (UTF-16 units) and the text it was in (`on_selection_change`).
    static SEARCH_SEL: RefCell<HashMap<WinId, (u32, u32, String)>> = RefCell::new(HashMap::new());
    /// Per window: the pane whose list has the keyboard focus (`GetFocus() == u.list`).
    static LIST_FOCUS: RefCell<HashMap<WinId, state::PaneId>> = RefCell::new(HashMap::new());
}

/// The search box's selection or caret moved (`chrome.rs`).
pub(crate) fn search_sel(win: WinId, start: u32, end: u32) {
    let q = super::address::box_text(win);
    SEARCH_SEL.with(|s| s.borrow_mut().insert(win, (start.min(end), start.max(end), q)));
}

/// The search box's text and its selection (UTF-16 units, ordered): a selection reported for another text is
/// gone (a text set from outside puts the caret at its end).
fn text_sel(win: WinId) -> (String, Vec<u16>, usize, usize) {
    let q = super::address::box_text(win); // the words after the folder's parts, or the address as text
    let u: Vec<u16> = q.encode_utf16().collect();
    let n = u.len();
    let (a, b) = SEARCH_SEL.with(|s| s.borrow().get(&win).filter(|x| x.2 == q).map_or((n, n), |x| (x.0 as usize, x.1 as usize)));
    (q, u, a.min(n), b.min(n))
}

/// Pane `id`'s list took (`true`) or lost the keyboard focus (`pane.rs`). Lost because its window focused another
/// pane (a tab switch, the pane closed): the focus goes on to that pane's list, as `switch_tab` / `close_pane` did.
/// Lost to a menu: kept, the menu gives it back ([`menu_closed`]).
pub(crate) fn list_focus(id: state::PaneId, on: bool) {
    let Some(win) = state::pane_untracked(id).map(|p| p.win) else { return };
    if on {
        LIST_FOCUS.with(|f| f.borrow_mut().insert(win, id));
        return;
    }
    if super::menu::is_open(win) || LIST_FOCUS.with(|f| f.borrow().get(&win) != Some(&id)) {
        return;
    }
    LIST_FOCUS.with(|f| f.borrow_mut().remove(&win));
    if state::focus_untracked(win).is_some_and(|p| p != id) {
        focus_list_soon(win);
    }
}

/// Whether a list of window `win` has the keyboard focus.
fn list_focused(win: WinId) -> bool {
    LIST_FOCUS.with(|f| f.borrow().contains_key(&win))
}

/// The keyboard focus to window `win`'s focused pane's list once it is built (`SetFocus(u.list)` after a split,
/// Alt+1…9, Ctrl+Alt+arrows, a tab switch).
pub(crate) fn focus_list_soon(win: WinId) {
    spawn(async move {
        for _ in 0..2 {
            next_frame().await;
        }
        if let Some(p) = state::focus_untracked(win) {
            super::pane::focus_list(p);
        }
    });
}

/// A menu of window `win` closed (`menu.rs`): the list that had the keyboard focus has it again (a Win32 menu
/// never took it).
pub(crate) fn menu_closed(win: WinId) {
    let Some(p) = LIST_FOCUS.with(|f| f.borrow().get(&win).copied()) else { return };
    if state::focus_untracked(win) == Some(p) {
        super::pane::focus_list(p);
    } else {
        focus_list_soon(win);
    }
}

/// The search box of window `win` took (`true`) or lost the keyboard focus (`chrome.rs`).
pub(crate) fn search_focus(win: WinId, on: bool) {
    let s = global::<SearchFocus>();
    if s.with_untracked(|f| f.0.get(&win).copied().unwrap_or(false) != on) {
        s.update(|f| {
            f.0.insert(win, on);
        });
    }
}

/// Whether window `win`'s search box has the keyboard focus (untracked).
pub(crate) fn search_focused(win: WinId) -> bool {
    global::<SearchFocus>().with_untracked(|f| f.0.get(&win).copied().unwrap_or(false))
}

/// The ref `chrome.rs` puts on window `win`'s search box.
pub(crate) fn set_search_ref(win: WinId, r: ElementRef) {
    SEARCH.with(|s| s.borrow_mut().insert(win, r));
}

/// The keyboard focus to window `win`'s search box.
pub(crate) fn focus_search(win: WinId) {
    if let Some(r) = SEARCH.with(|s| s.borrow().get(&win).copied()) {
        r.focus();
    }
}

/// Ctrl+F / F3: to the search box, its words selected (`EM_SETSEL` 0, -1).
pub(crate) fn find(win: WinId) {
    if let Some(r) = SEARCH.with(|s| s.borrow().get(&win).copied()) {
        r.focus();
        r.set_selection(0, u32::MAX);
    }
}

/// Ctrl+Backspace in the search box (`delete_word`): the selection, or else the word before the caret with the
/// marks after it (`you\`, `.jpg"`), so a path goes a folder at a time; undoable, as the user's edit.
fn delete_word(win: WinId) {
    let Some(r) = SEARCH.with(|s| s.borrow().get(&win).copied()) else { return };
    let (_, u, a, b) = text_sel(win);
    let a = if a == b {
        let s = String::from_utf16_lossy(&u[..a]);
        s[..word_start(&s)].encode_utf16().count()
    } else {
        a
    };
    if a < b {
        r.set_selection(a as u32, b as u32);
        r.insert_text("");
    }
}

/// Where Ctrl+Backspace at the end of `s` deletes from: a word and the marks after it, marks alone on their own.
fn word_start(s: &str) -> usize {
    let p = s.trim_end().trim_end_matches(|c: char| !c.is_alphanumeric() && !c.is_whitespace());
    let w = p.trim_end_matches(char::is_alphanumeric);
    if w.len() < p.len() {
        w.len()
    } else {
        p.len()
    }
}

/// Ctrl+C / Ctrl+X in the search box with text selected: the box's own copy / cut (the binding took the key).
/// False: nothing selected there.
fn clip_search(win: WinId, cut: bool) -> bool {
    let (_, u, a, b) = text_sel(win);
    if a == b {
        return false;
    }
    let s = String::from_utf16_lossy(&u[a..b]);
    spawn(async move {
        let _ = run_on_main_thread(move || super::actions::clip_put(std::ptr::null_mut(), &s)).await;
    });
    if cut {
        if let Some(r) = SEARCH.with(|s| s.borrow().get(&win).copied()) {
            r.set_selection(a as u32, b as u32);
            r.insert_text("");
        }
    }
    true
}

// ---- the router ---------------------------------------------------------------------------------------------

/// A key down in window `win`: an open menu's keys first, then the tabs' (`tab_key`), the window's (`dispatch`)
/// and the list's (`Ui::key`). True when it did something.
pub(crate) fn on_key(win: WinId, e: &KeyEvent) -> bool {
    if super::menu::is_open(win) {
        return super::menu::key(e);
    }
    let m = e.modifiers;
    let (ctrl, shift, alt) = (m.ctrl, m.shift, m.alt);
    let k = e.key.as_str();
    let code = e.code.as_str();
    // a rename field has the keys (`dispatch` only gave the search box and the list theirs; Enter and Esc are the
    // field's own)
    if super::rename::active() {
        return true;
    }
    if super::tabs::key(win, e) {
        return true;
    }
    // a name typed over a tab (the ask): its own keys only
    if super::tabs_strip::effects(win).ask.is_some() {
        return true;
    }
    let pane = state::focus_untracked(win);
    let in_search = search_focused(win);
    // Tab / Shift+Tab: between the search box and the list, as in Explorer (no other way there without a mouse)
    if k == "Tab" && !ctrl && !alt {
        if in_search {
            if let Some(p) = pane {
                super::pane::focus_list(p);
            }
        } else if list_focused(win) {
            focus_search(win);
        }
        return true;
    }
    let sel = pane.map_or(0, |p| state::list_untracked(p).count());
    // Alt + key: the window's
    if alt && !ctrl {
        match (k, code) {
            ("ArrowUp", _) => return pane.is_some_and(super::search::go_up), // one folder up, as in Explorer
            ("ArrowLeft" | "ArrowRight", _) => {
                if let Some(p) = pane {
                    super::search::go_hist(p, k == "ArrowLeft");
                }
                return true;
            }
            (_, "KeyB") => return toggled(super::menubar::toggle_side),
            (_, "KeyP") => return toggled(super::menubar::toggle_preview),
            (_, "KeyM") => return toggled(|| super::chrome::flip(win, 2)),
            (_, "KeyW") => return toggled(|| super::chrome::flip(win, 3)),
            (_, "KeyE") => return toggled(|| super::chrome::flip(win, 4)),
            (_, "KeyD") => return toggled(|| super::chrome::flip(win, 5)),
            (_, "KeyT") => return toggled(|| super::chrome::flip(win, 6)),
            // Properties, of the selection or else the folder on screen
            ("Enter", _) => return toggled(|| act(win, if sel > 0 { Act::Props } else { Act::HereProps })),
            _ => {}
        }
        return false;
    }
    if k == "F10" && !ctrl && !shift {
        super::menubar::open(win, 0, true); // the menu bar from the keyboard
        return true;
    }
    let Some(p) = pane else { return false };
    let grid = state::pane_untracked(p).is_some_and(|p| p.grid);
    match k {
        "ArrowDown" | "ArrowUp" | "PageDown" | "PageUp" => super::pane::key(p, e),
        "Home" | "End" if !in_search => super::pane::key(p, e),
        "ArrowLeft" | "ArrowRight" if grid && !in_search => super::pane::key(p, e),
        // the address shown as text: Enter goes there, Esc puts the parts back (`cook_box`)
        "Enter" | "Escape" if in_search && !ctrl && super::address::cook(win, k == "Enter") => {}
        "Enter" => {
            if ctrl {
                // Ctrl+Enter: where it is, as in Everything
                if sel == 0 {
                    select_focus(p);
                }
                act(win, Act::Reveal);
            } else {
                super::pane::key(p, e);
            }
        }
        "F2" if !in_search && sel > 0 && !ctrl => act(win, Act::Rename),
        "F5" => act(win, Act::Refresh),
        "F3" => find(win),
        // the whole address as text (Explorer's F4 / Ctrl+L)
        "F4" if !shift => super::address::raw_box(win),
        "Backspace" if in_search && ctrl => delete_word(win),
        "Backspace" if !in_search => {
            super::search::go_up(p); // as in Explorer
        }
        // autoscroll stops first, else the selection clears (`pane::key`)
        "Escape" => super::pane::key(p, e),
        "Delete" if !in_search && !ctrl => act(win, if shift { Act::DelNow } else { Act::Del }),
        _ if !ctrl => return false,
        // Ctrl + key
        _ => match code {
            "KeyF" => find(win),
            "KeyL" => super::address::raw_box(win),
            // in the search box: its words, or with a folder listed the path too, as text
            "KeyA" if in_search && !shift => match super::address::has_parts(win) {
                true => super::address::raw_box(win),
                false => find(win),
            },
            "KeyV" if !in_search => act(win, Act::Paste),
            "KeyN" if shift => act(win, Act::NewFolder),
            "KeyC" if shift && sel > 0 && !in_search => act(win, Act::Path),
            "Equal" | "NumpadAdd" => super::pane::zoom(p, true),
            "Minus" | "NumpadSubtract" => super::pane::zoom(p, false),
            "KeyA" if !in_search && !shift => act(win, Act::SelectAll),
            // as in Explorer: Ctrl+D deletes, Ctrl+Z undoes, Ctrl+Shift+1…6 pick a view (1–4 icon sizes, 5 List and
            // 6 Details: the list)
            "KeyD" if !in_search && !shift => act(win, Act::Del),
            "KeyZ" if !in_search => act(win, Act::Undo),
            "KeyY" => act(win, Act::Redo), // (an edit box has no redo)
            "KeyH" => act(win, Act::History),
            "Digit1" | "Digit2" | "Digit3" | "Digit4" | "Digit5" | "Digit6" if shift => {
                let n = code.as_bytes()[5] - b'1';
                act(win, Act::View(VIEWS[(n as usize).min(4)].1));
            }
            // the files, unless text is selected in the search box (then its own copy and cut)
            "KeyC" | "KeyX" => {
                let cut = code == "KeyX";
                if !(in_search && clip_search(win, cut)) && sel > 0 {
                    act(win, if cut { Act::Cut } else { Act::Copy });
                }
            }
            _ => return false,
        },
    }
    true
}

/// A key no binding took, reaching the window's root view from the view with the focus (`chrome::window`): an
/// open menu's (Space, letters, Alt, Tab, ...) and the tabs'. The focused list handled its own keys already.
pub(crate) fn on_raw_key(win: WinId, e: &KeyEvent) {
    if super::menu::is_open(win) {
        super::menu::key(e);
    } else {
        super::tabs::key(win, e);
    }
}

fn toggled(f: impl FnOnce()) -> bool {
    f();
    true
}

/// No selection: the focused row (or the first) selected, as Enter does before it acts.
fn select_focus(p: state::PaneId) {
    let n = state::results().with_untracked(|r| r.0.get(&p).map_or(0, |r| r.matches));
    if n > 0 {
        let i = state::list_untracked(p).focus.unwrap_or(0).min(n - 1);
        super::pane::select(p, i, false, false);
    }
}

// ---- the bindings -------------------------------------------------------------------------------------------

/// The keys the search box keeps for itself while it has the focus (`Ui::key` with `in_search` gave them back);
/// every other window key is taken from it then, as `dispatch` and `tab_key` took them before the box saw them.
const EDIT_OWNED: &[&str] = &[
    "home", "end", "shift+home", "shift+end", "left", "right", "shift+left", "shift+right", "backspace", "delete", "shift+delete",
    "ctrl+home", "ctrl+end", "ctrl+shift+home", "ctrl+shift+end", "ctrl+left", "ctrl+right", "ctrl+shift+left", "ctrl+shift+right",
    "ctrl+v", "ctrl+shift+v", "ctrl+z", "ctrl+shift+z", "ctrl+d",
];

/// The window's keys. A text box (a rename field, a tab's name) keeps those it edits with; the search box keeps
/// [`EDIT_OWNED`].
const KEYS: &[&str] = &[
    // the list's, also from the search box
    "up", "down", "shift+up", "shift+down", "ctrl+up", "ctrl+down", "pageup", "pagedown", "shift+pageup", "shift+pagedown",
    "enter", "ctrl+enter", "shift+enter", "escape", "tab", "shift+tab",
    // the list's, outside the search box (Ctrl is ignored on the moving keys, as `Ui::key` did)
    "home", "end", "shift+home", "shift+end", "left", "right", "shift+left", "shift+right", "backspace", "ctrl+backspace", "delete", "shift+delete",
    "ctrl+home", "ctrl+end", "ctrl+shift+home", "ctrl+shift+end", "ctrl+left", "ctrl+right",
    "ctrl+a", "ctrl+c", "ctrl+x", "ctrl+shift+x", "ctrl+v", "ctrl+shift+v", "ctrl+z", "ctrl+shift+z", "ctrl+d", "ctrl+shift+c",
    // the window's, also from the search box: Redo, History
    "ctrl+y", "ctrl+h",
    // the window's (Ctrl+Shift+= is the keypad's Ctrl++)
    "f2", "f3", "f4", "f5", "ctrl+f5", "f10", "ctrl+f", "ctrl+l", "ctrl+shift+f", "ctrl+shift+l", "ctrl+shift+n",
    "ctrl+=", "ctrl+shift+=", "ctrl+minus", "ctrl+shift+minus",
    "ctrl+shift+1", "ctrl+shift+2", "ctrl+shift+3", "ctrl+shift+4", "ctrl+shift+5", "ctrl+shift+6",
    "alt+up", "alt+left", "alt+right", "alt+b", "alt+p", "alt+m", "alt+w", "alt+e", "alt+d", "alt+t", "alt+enter",
    // the tabs' fixed ones (`tab_key`)
    "ctrl+pageup", "ctrl+pagedown",
    "ctrl+1", "ctrl+2", "ctrl+3", "ctrl+4", "ctrl+5", "ctrl+6", "ctrl+7", "ctrl+8", "ctrl+9",
    "alt+1", "alt+2", "alt+3", "alt+4", "alt+5", "alt+6", "alt+7", "alt+8", "alt+9",
    "ctrl+alt+left", "ctrl+alt+right", "ctrl+alt+up", "ctrl+alt+down",
    "ctrl+shift+left", "ctrl+shift+right", "ctrl+shift+up", "ctrl+shift+down",
];

/// The tab commands' default shortcuts (`native_tabs.rs` `KEYS`), as the settings write them.
const TAB_KEYS: [(&str, &str); 18] = [
    ("new_tab", "Ctrl+T"),
    ("close_tab", "Ctrl+Shift+W"),
    ("close_pane", "Ctrl+W"),
    ("reopen", "Ctrl+Shift+T"),
    ("next", "Ctrl+Tab"),
    ("prev", "Ctrl+Shift+Tab"),
    ("move_left", "Ctrl+Shift+PgUp"),
    ("move_right", "Ctrl+Shift+PgDn"),
    ("duplicate", "Ctrl+Shift+D"),
    ("unfuse", "Ctrl+Shift+U"),
    ("rename", "Ctrl+F2"),
    ("search", "Ctrl+Shift+A"),
    ("split_right", "Ctrl+\\"),
    ("split_below", "Ctrl+Shift+\\"),
    ("zoom", "Ctrl+Shift+M"),
    ("copy_other", "Shift+F5"),
    ("move_other", "Shift+F6"),
    ("result_tab", "Ctrl+Shift+Enter"),
];

/// Window `win`'s key bindings, made in its content (`chrome::window`): they last as long as it. Rebound when the
/// search box takes or loses the focus, and when the tabs' shortcuts change.
pub(crate) fn bindings(win: WinId) -> impl IntoElement {
    follow(win);
    let in_search = computed(move || global::<SearchFocus>().with(|f| f.0.get(&win).copied().unwrap_or(false)));
    let tab_keys = computed(move || state::store().with(|s| s.prefs.tp.keys.clone()));
    dynamic(move || {
        let search = in_search.get();
        let when = |s: &str| if search && !EDIT_OWNED.contains(&s) { When::Always } else { When::Auto };
        let mut seen = std::collections::HashSet::new();
        // the tabs' first, as `tab_key` came first (a shortcut set to a key the box edits with is the tabs')
        let custom = tab_keys.get();
        for (id, def) in TAB_KEYS {
            let c = custom.get(id).map_or(def, |s| s.as_str());
            if let Some(s) = stroke_of(c) {
                bind(win, &s, if search { When::Always } else { When::Auto }, &mut seen);
            }
        }
        for s in KEYS {
            bind(win, s, when(s), &mut seen);
        }
    })
}

/// The list follows window `win`'s focused pane: when another pane is focused while a list has the keyboard
/// focus, that pane's list takes it (`switch_tab`, `close_pane`: `if had { SetFocus(self.list) }`).
fn follow(win: WinId) {
    let cur = computed(move || state::focus_of(win));
    effect(move || {
        let p = cur.get();
        let had = LIST_FOCUS.with(|f| f.borrow().get(&win).copied());
        if had.is_some() && had != p {
            focus_list_soon(win);
        }
    });
}

/// `stroke` (NSH's spelling) routed to [`on_key`]; skipped if bound already, or not a keystroke NSH can bind.
fn bind(win: WinId, stroke: &str, when: When, seen: &mut std::collections::HashSet<String>) {
    let Ok(parsed) = Keystroke::parse_with(stroke, false) else { return };
    if parsed.reserved(nsh_core::platform::Os::Windows).is_some() || !seen.insert(stroke.to_string()) {
        return;
    }
    let e = synth(stroke);
    on_key_with(stroke, KeyOptions { when, repeat: true, ..Default::default() }, move |_| {
        on_key(win, &e);
    });
}

/// The key event a binding of `stroke` stands for: the DOM's names, as a key down reports them.
fn synth(stroke: &str) -> KeyEvent {
    let mut e = KeyEvent::default();
    let (mods, key) = stroke.rsplit_once('+').filter(|(_, k)| !k.is_empty()).unwrap_or(("", stroke));
    for m in mods.split('+') {
        match m {
            "ctrl" => e.modifiers.ctrl = true,
            "shift" => e.modifiers.shift = true,
            "alt" => e.modifiers.alt = true,
            _ => {}
        }
    }
    let named = |k: &str| -> Option<(&'static str, &'static str)> {
        Some(match k {
            "up" => ("ArrowUp", "ArrowUp"),
            "down" => ("ArrowDown", "ArrowDown"),
            "left" => ("ArrowLeft", "ArrowLeft"),
            "right" => ("ArrowRight", "ArrowRight"),
            "pageup" => ("PageUp", "PageUp"),
            "pagedown" => ("PageDown", "PageDown"),
            "home" => ("Home", "Home"),
            "end" => ("End", "End"),
            "enter" => ("Enter", "Enter"),
            "escape" => ("Escape", "Escape"),
            "tab" => ("Tab", "Tab"),
            "space" => (" ", "Space"),
            "backspace" => ("Backspace", "Backspace"),
            "delete" => ("Delete", "Delete"),
            "insert" => ("Insert", "Insert"),
            "=" => ("=", "Equal"),
            "minus" => ("-", "Minus"),
            "\\" => ("\\", "Backslash"),
            "," => (",", "Comma"),
            "." => (".", "Period"),
            "/" => ("/", "Slash"),
            ";" => (";", "Semicolon"),
            "[" => ("[", "BracketLeft"),
            "]" => ("]", "BracketRight"),
            "'" => ("'", "Quote"),
            "`" => ("`", "Backquote"),
            _ => return None,
        })
    };
    if let Some((k, c)) = named(key) {
        e.key = k.into();
        e.code = c.into();
    } else if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
        e.key = format!("F{n}").into();
        e.code = format!("F{n}").into();
    } else if let Some(ch) = key.chars().next().filter(|_| key.chars().count() == 1) {
        e.key = ch.to_string().into();
        e.code = if ch.is_ascii_digit() { format!("Digit{ch}") } else { format!("Key{}", ch.to_ascii_uppercase()) }.into();
    }
    e
}

/// A shortcut as the settings write it ("Ctrl+Shift+PgUp") in NSH's spelling ("ctrl+shift+pageup").
fn stroke_of(combo: &str) -> Option<String> {
    let mut parts: Vec<&str> = combo.split('+').collect();
    // "Ctrl++" never comes ("=" is the plus key), but "Ctrl+\\" ends in a key that is no modifier
    let key = parts.pop()?;
    let key = match key {
        "PgUp" => "pageup".to_string(),
        "PgDn" => "pagedown".to_string(),
        "Del" => "delete".to_string(),
        "Ins" => "insert".to_string(),
        "-" => "minus".to_string(),
        k if k.starts_with('#') => return None,
        k => k.to_ascii_lowercase(),
    };
    let mut s = String::new();
    for m in parts {
        s += &m.to_ascii_lowercase();
        s.push('+');
    }
    Some(s + &key)
}

/// Key `e` as the tab shortcuts are written ("Ctrl+Shift+T": `combo_of`), for `tabs::key`.
#[allow(dead_code)]
pub(crate) fn combo(e: &KeyEvent) -> String {
    let mut s = String::new();
    for (on, m) in [(e.modifiers.ctrl, "Ctrl+"), (e.modifiers.shift, "Shift+"), (e.modifiers.alt, "Alt+")] {
        if on {
            s += m;
        }
    }
    let k = match e.key.as_str() {
        "PageUp" => "PgUp".to_string(),
        "PageDown" => "PgDn".to_string(),
        "ArrowLeft" => "Left".to_string(),
        "ArrowRight" => "Right".to_string(),
        "ArrowUp" => "Up".to_string(),
        "ArrowDown" => "Down".to_string(),
        "Delete" => "Del".to_string(),
        "Insert" => "Ins".to_string(),
        " " => "Space".to_string(),
        k if k.chars().count() == 1 => match e.code.as_str() {
            c if c.starts_with("Key") || c.starts_with("Digit") => c.trim_start_matches("Key").trim_start_matches("Digit").to_string(),
            "Equal" => "=".into(),
            "Minus" => "-".into(),
            _ => k.to_uppercase(),
        },
        k => k.to_string(),
    };
    s + &k
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_shortcuts_read_in_nsh_spelling() {
        assert_eq!(stroke_of("Ctrl+Shift+PgUp").as_deref(), Some("ctrl+shift+pageup"));
        assert_eq!(stroke_of("Ctrl+\\").as_deref(), Some("ctrl+\\"));
        assert_eq!(stroke_of("Shift+F5").as_deref(), Some("shift+f5"));
        assert_eq!(stroke_of("#200"), None);
        let e = synth("ctrl+shift+1");
        assert_eq!((e.key.as_ref(), e.code.as_ref(), e.modifiers.ctrl, e.modifiers.shift), ("1", "Digit1", true, true));
        assert_eq!(combo(&synth("ctrl+shift+pageup")), "Ctrl+Shift+PgUp");
        assert_eq!(combo(&synth("ctrl+t")), "Ctrl+T");
    }
}
