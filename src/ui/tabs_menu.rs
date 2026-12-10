//! The tab menus and what their entries do (`native_tabs.rs`: `TA`, `tab_act`, `tab_menu`, `group_menu`,
//! `layout_menu`, `appearance_menu`, `tabs_menu`, `main_menu`, `tabs_bar_menu`, `tab_list_menu`, `copy_other`,
//! `pick_color`, `json_file`, `capture`). The same entries, keys and checks; each picks a `TA`, done by
//! [`tab_act`].

use nsh_core::prelude::*;

use super::menu::{self, At, Item, Opts};
use super::state::{self, Group, Node, PaneId, Session, TabOpts, TabPrefs, WinId};
use super::tabs::{self, binding, edit, fx_untracked, lay_memo, update_fx, AskFor, Hit, KEYS};
use super::tabs_drag;
use super::tabs_strip::{self as strip, Panel, EMOJI, PALETTE};
use crate::i18n::t;

/// What a tab menu entry or a tab key does (`native_tabs.rs` `TA`; another window is its id here).
#[derive(Clone)]
pub(crate) enum TA {
    Key(&'static str),
    Goto(usize),
    FocusN(usize),
    FocusDir(u8),
    MoveDir(u8),
    NewRight(usize),
    Duplicate(usize),
    Close(usize),
    CloseMany(usize, u8), // others, right, left
    Reopen(usize),
    Flag(usize, fn(&mut TabOpts) -> &mut bool),
    Scope(usize),
    Sleep(usize),
    Rename(usize),
    Color(usize, Option<u32>),
    ColorCustom(usize),
    ColorRule(usize),
    Icon(usize, Option<String>),
    IconCustom(usize),
    NewWindow(usize),
    ToWindow(usize, WinId),
    SplitWith(usize, u8),
    Unfuse(usize),
    Fuse(usize, bool),
    CopyPath(usize),
    Explorer(usize),
    Terminal(usize),
    Favorite(usize),
    Props(usize),
    GroupNew(usize),
    GroupJoin(usize, u64),
    GroupLeave(usize),
    GroupFold(u64),
    GroupRename(u64),
    GroupColor(u64, u32),
    GroupClose(u64),
    GroupWindow(u64),
    GroupTab(u64),
    Ungroup(u64),
    Swap(usize),
    Rotate(Option<usize>),
    Equalize,
    Half(usize),
    Zoom(PaneId),
    Fold(PaneId),
    Preset(u8),
    CopyOther(bool),
    PaneTab(PaneId),
    ClosePane(PaneId),
    Search,
    WsSave,
    WsOpen(usize, bool),
    WsExport(usize),
    WsDelete(usize),
    WsImport,
    Merge,
    Window(WinId),
    StartupSet,
    StartupClear,
    Pu(fn(&mut TabPrefs) -> &mut u8, u8), // a choice among a few
    Pb(fn(&mut TabPrefs) -> &mut bool),   // on / off
    Fused(u8),                            // a bit of `fused`
    SleepMax(usize),
    RuleDel(usize),
    Rebind(&'static str),
    KeysReset,
}

// ---- doing it ---------------------------------------------------------------------------------------------------

/// Tab `k`'s folder (none for a search or a list).
fn dir_of_tab(win: WinId, k: usize) -> Option<String> {
    state::store().with_untracked(|s| {
        let w = s.wins.iter().find(|w| w.id == win)?;
        (k < w.tabs.len()).then(|| super::search::listed_dir(&strip::focus_q(w, &s.panes, k))).flatten()
    })
}

/// The settings changed: written, and the tabs laid out again.
fn save_prefs() {
    super::save();
}

/// Do `a` in window `win`. Some ask first (a menu, a dialog, a name typed): they finish later.
pub(crate) fn tab_act(win: WinId, a: TA) {
    let Some((cur, focus, n)) = state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).map(|w| (w.cur, w.tabs.get(w.cur).map_or(usize::MAX, |t| t.focus), w.tabs.len()))) else {
        return;
    };
    if n == 0 {
        return;
    }
    match a {
        TA::Key(k) => match k {
            "new_tab" => tab_act(win, TA::NewRight(cur)),
            "close_tab" => tab_act(win, TA::Close(cur)),
            "close_pane" => {
                edit(win, |cx| cx.close_pane(focus));
            }
            "reopen" => {
                edit(win, |cx| cx.reopen(None));
            }
            "next" | "prev" => {
                if state::store().with_untracked(|s| s.prefs.tp.mru) {
                    strip::mru_open(win, k == "prev");
                    tabs::kick(win);
                    return;
                }
                edit(win, |cx| {
                    let n = cx.w.tabs.len();
                    let to = (cx.w.cur + if k == "next" { 1 } else { n - 1 }) % n;
                    cx.switch_tab(to);
                });
                strip::reveal_cur(win);
            }
            "move_left" | "move_right" => {
                edit(win, |cx| cx.move_tab(cx.w.cur, if k == "move_left" { -1 } else { 1 }));
            }
            "duplicate" => tab_act(win, TA::Duplicate(cur)),
            "unfuse" => tab_act(win, TA::Unfuse(cur)),
            "rename" => tab_act(win, TA::Rename(cur)),
            "search" => tab_act(win, TA::Search),
            "split_right" | "split_below" => {
                edit(win, |cx| cx.split_here(if k == "split_right" { 1 } else { 3 }));
                super::keys::focus_list_soon(win); // the new pane's list has the keyboard
            }
            "zoom" => tab_act(win, TA::Zoom(focus)),
            "copy_other" | "move_other" => tab_act(win, TA::CopyOther(k == "copy_other")),
            "result_tab" => {
                let Some(p) = super::search::sel_paths(focus).into_iter().next() else { return };
                if let Some(d) = std::path::Path::new(&p).parent().map(|d| d.to_string_lossy().into_owned()).filter(|d| !d.is_empty()) {
                    edit(win, |cx| cx.open_tab(&d));
                }
            }
            _ => {}
        },
        TA::Goto(k) => {
            edit(win, |cx| cx.switch_tab(k));
            strip::reveal_cur(win);
        }
        TA::FocusN(i) => {
            if edit(win, |cx| {
                if let Some(&p) = cx.visible().get(i) {
                    cx.activate(p);
                    true
                } else {
                    false
                }
            }) == Some(true)
            {
                super::keys::focus_list_soon(win); // and its list the keyboard (`SetFocus(u.list)`)
            }
        }
        TA::FocusDir(d) => {
            let areas = lay_memo(win).with_untracked(|l| l.leaves.clone());
            if edit(win, |cx| {
                if let Some(p) = cx.pane_toward(d, &areas) {
                    cx.activate(p);
                    true
                } else {
                    false
                }
            }) == Some(true)
            {
                super::keys::focus_list_soon(win);
            }
        }
        TA::MoveDir(d) => {
            let areas = lay_memo(win).with_untracked(|l| l.leaves.clone());
            edit(win, |cx| {
                if let Some(p) = cx.pane_toward(d, &areas) {
                    let me = cx.focus();
                    let c = cx.w.cur;
                    swap_leaves(&mut cx.w.tabs[c].root, me, p);
                }
            });
        }
        TA::NewRight(k) => {
            edit(win, |cx| {
                let g = cx.w.tabs[k].o.group;
                let at = g.and_then(|g| cx.w.tabs.iter().rposition(|t| t.o.group == Some(g))).map_or(k + 1, |i| i + 1).max(k + 1);
                cx.new_tab("home:", at);
                let c = cx.w.cur;
                cx.w.tabs[c].o.group = g;
                cx.order_tabs();
            });
            strip::reveal_cur(win);
        }
        TA::Duplicate(k) => {
            edit(win, |cx| cx.duplicate(k));
        }
        TA::Close(k) => {
            edit(win, |cx| cx.drop_tab(k, true));
        }
        TA::CloseMany(k, which) => {
            let ks: Vec<usize> = state::store().with_untracked(|s| {
                let w = s.wins.iter().find(|w| w.id == win);
                w.map_or(Vec::new(), |w| (0..w.tabs.len()).filter(|&j| j != k && !w.tabs[j].o.pinned && (which == 0 || which == 1 && j > k || which == 2 && j < k)).collect())
            });
            let close = move || {
                edit(win, |cx| {
                    let keep = cx.w.tabs[k].uid;
                    cx.switch_tab(k);
                    for &j in ks.iter().rev() {
                        cx.drop_tab(j, true);
                    }
                    if let Some(i) = cx.w.tabs.iter().position(|t| t.uid == keep) {
                        cx.switch_tab(i);
                    }
                });
                after(win);
            };
            let many = state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).map_or(0, |w| (0..w.tabs.len()).filter(|&j| j != k && !w.tabs[j].o.pinned && (which == 0 || which == 1 && j > k || which == 2 && j < k)).count()));
            if many > 10 {
                spawn(async move {
                    if super::dialogs::confirm(win, t("tabs.close_many").replace("{n}", &many.to_string())).await {
                        close();
                    }
                });
                return;
            }
            close();
            return;
        }
        TA::Reopen(i) => {
            edit(win, |cx| cx.reopen(Some(i)));
        }
        TA::Flag(k, f) => {
            edit(win, |cx| {
                let v = f(&mut cx.w.tabs[k].o);
                *v = !*v;
                cx.order_tabs();
            });
        }
        TA::Scope(k) => {
            let d = dir_of_tab(win, k);
            edit(win, |cx| {
                let o = &mut cx.w.tabs[k].o;
                o.scope = if o.scope.is_some() { None } else { d };
            });
            // the panes' searches with (or without) the scope
            for p in state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).and_then(|w| w.tabs.get(k)).map_or(Vec::new(), |t| t.root.leaves())) {
                super::search::run(p, 0, true);
            }
        }
        TA::Sleep(k) => {
            edit(win, |cx| cx.sleep_tab(k));
        }
        TA::Rename(k) => {
            // typed right on the tab, in its own font: the title just becomes editable
            let (name, title, font, semi) = state::store().with_untracked(|s| {
                let w = s.wins.iter().find(|w| w.id == win).unwrap();
                let name = strip::tab_name(w, &s.panes, &s.prefs.tp, k);
                (name.clone(), w.tabs[k].o.title.clone().unwrap_or(name), strip::tab_font(&s.prefs.tp).0, k == w.cur)
            });
            match tabs_drag::name_slot(win, k) {
                Some(r) => {
                    update_fx(win, |f| f.naming = Some(k));
                    tabs_drag::ask(win, r, title, name, AskFor::Title(uid_of(win, k)), Some(((font * 10.0) as u32, semi)));
                }
                None => {
                    // pinned, or not on screen: a box of its own over the search box
                    let r = tabs_drag::box_at(win, 240.0);
                    tabs_drag::ask(win, r, title, name, AskFor::Title(uid_of(win, k)), None);
                }
            }
            return;
        }
        TA::Color(k, c) => {
            edit(win, |cx| cx.w.tabs[k].o.color = c);
        }
        TA::ColorCustom(k) => {
            let init = tab_color(win, k);
            spawn(async move {
                if let Some(c) = pick_color(init).await {
                    tab_act(win, TA::Color(k, Some(c)));
                }
            });
            return;
        }
        TA::ColorRule(k) => {
            let Some(d) = dir_of_tab(win, k) else { return };
            let init = tab_color(win, k);
            spawn(async move {
                if let Some(c) = pick_color(init).await {
                    state::update_prefs(|p| {
                        p.tp.rules.retain(|r| !r.0.eq_ignore_ascii_case(&d));
                        p.tp.rules.push((d, c));
                    });
                    save_prefs();
                }
            });
            return;
        }
        TA::Icon(k, s) => {
            edit(win, |cx| cx.w.tabs[k].o.icon = s);
        }
        TA::IconCustom(k) => {
            let r = strip::slot(win, k);
            let r = if r.w > 0.0 { state::Rect { w: r.w.max(120.0), ..r } } else { tabs_drag::box_at(win, 240.0) };
            tabs_drag::ask(win, r, String::new(), t("tab.icon").to_string(), AskFor::Icon(uid_of(win, k)), None);
            return;
        }
        TA::NewWindow(k) => {
            let pt = super::windows::cursor_pos();
            super::windows::new_window(win, &[k], pt);
        }
        TA::ToWindow(k, to) => {
            super::windows::send_tabs(win, &[k], to);
        }
        TA::SplitWith(k, side) => {
            edit(win, |cx| {
                cx.switch_tab(k);
                cx.split_here(side);
            });
            super::keys::focus_list_soon(win);
        }
        TA::Unfuse(k) => {
            edit(win, |cx| cx.unfuse(k));
        }
        TA::Fuse(k, next) => {
            edit(win, |cx| cx.fuse(k, next));
        }
        TA::CopyPath(k) => {
            if let Some(d) = dir_of_tab(win, k) {
                // SAFETY: the clipboard written with this window's text, no owner needed.
                let ok = unsafe { crate::support::clip_text(std::ptr::null_mut(), &d) };
                super::actions::flash(win, t(if ok { "status.path_copied" } else { "status.clipboard_busy" }).to_string());
            }
        }
        TA::Explorer(k) => {
            if let Some(d) = dir_of_tab(win, k) {
                crate::shell::open(&d);
            }
        }
        TA::Terminal(k) => {
            if let Some(d) = dir_of_tab(win, k) {
                crate::shell::wt(&d);
            }
        }
        TA::Favorite(k) => {
            if let Some(d) = dir_of_tab(win, k) {
                crate::shell::item_verb(&d, "pintohome");
            }
        }
        TA::Props(k) => {
            if let Some(d) = dir_of_tab(win, k) {
                crate::shell::properties(d);
            }
        }
        TA::GroupNew(k) => {
            let g = edit(win, |cx| {
                let id = state::new_uid();
                let color = PALETTE[cx.w.groups.len() % PALETTE.len()].0;
                cx.w.groups.push(Group { id, name: String::new(), color, folded: false });
                cx.w.tabs[k].o.group = Some(id);
                cx.order_tabs();
                id
            });
            after(win);
            if let Some(g) = g {
                tab_act(win, TA::GroupRename(g));
            }
            return;
        }
        TA::GroupJoin(k, g) => {
            edit(win, |cx| {
                cx.w.tabs[k].o.group = Some(g);
                cx.order_tabs();
            });
        }
        TA::GroupLeave(k) => {
            edit(win, |cx| {
                cx.w.tabs[k].o.group = None;
                cx.order_tabs();
            });
        }
        TA::GroupFold(g) => {
            edit(win, |cx| {
                if let Some(x) = cx.w.groups.iter_mut().find(|x| x.id == g) {
                    x.folded = !x.folded;
                }
            });
        }
        TA::GroupRename(g) => {
            let r = lay_memo(win).with_untracked(|l| l.hits.iter().find(|h| h.1 == Hit::Group(g)).map(|h| h.0));
            let r = r.map_or_else(|| tabs_drag::box_at(win, 180.0), |r| state::Rect { w: 180.0, ..r });
            let name = state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).and_then(|w| w.groups.iter().find(|x| x.id == g)).map_or(String::new(), |x| x.name.clone()));
            tabs_drag::ask(win, r, name, t("tab.group_new").to_string(), AskFor::Group(g), None);
            return;
        }
        TA::GroupColor(g, c) => {
            edit(win, |cx| {
                if let Some(x) = cx.w.groups.iter_mut().find(|x| x.id == g) {
                    x.color = c;
                }
            });
        }
        TA::GroupClose(g) => {
            let n = state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).map_or(0, |w| w.tabs.iter().filter(|t| t.o.group == Some(g)).count()));
            let close = move || {
                edit(win, |cx| {
                    while let Some(k) = cx.w.tabs.iter().rposition(|t| t.o.group == Some(g)) {
                        let last = cx.w.tabs.len() == 1;
                        cx.drop_tab(k, true);
                        if last {
                            break;
                        }
                    }
                });
                after(win);
            };
            if n > 10 {
                spawn(async move {
                    if super::dialogs::confirm(win, t("tabs.close_many").replace("{n}", &n.to_string())).await {
                        close();
                    }
                });
            } else {
                close();
            }
            return;
        }
        TA::GroupWindow(g) => {
            let ks: Vec<usize> = state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).map_or(Vec::new(), |w| (0..w.tabs.len()).filter(|&k| w.tabs[k].o.group == Some(g)).collect()));
            let pt = super::windows::cursor_pos();
            super::windows::new_window(win, &ks, pt);
        }
        TA::GroupTab(g) => {
            edit(win, |cx| {
                let at = cx.w.tabs.iter().rposition(|t| t.o.group == Some(g)).map_or(cx.w.tabs.len(), |i| i + 1);
                cx.new_tab("home:", at);
                let c = cx.w.cur;
                cx.w.tabs[c].o.group = Some(g);
                cx.order_tabs();
            });
        }
        TA::Ungroup(g) => {
            edit(win, |cx| {
                for t in &mut cx.w.tabs {
                    if t.o.group == Some(g) {
                        t.o.group = None;
                    }
                }
                cx.order_tabs();
            });
        }
        TA::Swap(sid) => {
            edit(win, |cx| {
                let c = cx.w.cur;
                if let Some(Node::Split { ratio, shown, a, b, .. }) = split_by(&mut cx.w.tabs[c].root, sid) {
                    std::mem::swap(a, b);
                    (*ratio, *shown) = (1.0 - *ratio, 1.0 - *shown);
                }
            });
        }
        TA::Rotate(sid) => {
            edit(win, |cx| {
                let c = cx.w.cur;
                match sid {
                    Some(s) => {
                        if let Some(Node::Split { vert, .. }) = split_by(&mut cx.w.tabs[c].root, s) {
                            *vert = !*vert;
                        }
                    }
                    None => each_split(&mut cx.w.tabs[c].root, &mut |v, _| *v = !*v),
                }
            });
        }
        TA::Equalize => {
            edit(win, |cx| {
                let c = cx.w.cur;
                each_split(&mut cx.w.tabs[c].root, &mut |_, r| *r = 0.5);
            });
        }
        TA::Half(sid) => {
            edit(win, |cx| {
                let c = cx.w.cur;
                if let Some(Node::Split { ratio, .. }) = split_by(&mut cx.w.tabs[c].root, sid) {
                    *ratio = 0.5;
                }
            });
        }
        TA::Zoom(p) => {
            edit(win, |cx| {
                let c = cx.w.cur;
                let o = &mut cx.w.tabs[c].o;
                o.zoom = if o.zoom.is_some() { None } else { Some(p) };
                cx.activate(p);
            });
        }
        TA::Fold(p) => {
            edit(win, |cx| {
                let c = cx.w.cur;
                let f = &mut cx.w.tabs[c].o.folded;
                match f.iter().position(|&x| x == p) {
                    Some(i) => {
                        f.remove(i);
                    }
                    None => f.push(p),
                }
            });
        }
        TA::Preset(n) => {
            edit(win, |cx| cx.preset(n));
        }
        TA::CopyOther(copy) => copy_other(win, copy),
        TA::PaneTab(p) => {
            edit(win, |cx| cx.pane_tab(p));
        }
        TA::ClosePane(p) => {
            edit(win, |cx| cx.close_pane(p));
        }
        TA::Search => {
            let items = tab_list(win);
            let ww = lay_memo(win).with_untracked(|l| l.wd);
            let (x, y) = (((ww - 420.0) / 2.0).floor(), 74.0);
            menu::show(win, At::Point { x, y, above: y }, items, Opts { min_w: 420.0, checks: true, find: true, ..Default::default() });
            return;
        }
        TA::WsSave => {
            let r = tabs_drag::box_at(win, 260.0);
            tabs_drag::ask(win, r, String::new(), t("ws.name").to_string(), AskFor::Workspace, None);
            return;
        }
        TA::WsOpen(i, add) => {
            if let Some((_, s)) = super::session::load_workspaces().into_iter().nth(i) {
                edit(win, |cx| cx.load_session(s, !add));
            }
        }
        TA::WsExport(i) => {
            let v = super::session::load_workspaces();
            let Some(ws) = v.get(i).cloned() else { return };
            spawn(async move {
                if let Some(f) = json_file(true, ws.0.clone()).await {
                    let _ = std::fs::write(f, serde_json::to_string_pretty(&ws.1).unwrap_or_default());
                }
            });
            return;
        }
        TA::WsDelete(i) => {
            let mut v = super::session::load_workspaces();
            if i < v.len() {
                v.remove(i);
                super::session::save_workspaces(&v);
            }
        }
        TA::WsImport => {
            spawn(async move {
                let Some(f) = json_file(false, String::new()).await else { return };
                let Some(s) = std::fs::read_to_string(&f).ok().and_then(|s| serde_json::from_str::<Session>(&s).ok()) else { return };
                let name = std::path::Path::new(&f).file_stem().map_or("?".into(), |n| n.to_string_lossy().into_owned());
                let mut v = super::session::load_workspaces();
                v.retain(|w| w.0 != name);
                v.push((name, s));
                super::session::save_workspaces(&v);
            });
            return;
        }
        TA::Merge => super::windows::merge_into(win),
        TA::Window(w) => super::windows::focus(w),
        TA::StartupSet => {
            let dirs: Vec<String> = state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).map_or(Vec::new(), |w| (0..w.tabs.len()).filter_map(|k| super::search::listed_dir(&strip::focus_q(w, &s.panes, k))).collect()));
            state::update_prefs(|p| {
                p.tp.startup = dirs;
                p.tp.start = 4;
            });
            save_prefs();
        }
        TA::StartupClear => {
            state::update_prefs(|p| {
                p.tp.startup.clear();
                if p.tp.start == 4 {
                    p.tp.start = 3;
                }
            });
            save_prefs();
        }
        TA::Pu(f, v) => {
            state::update_prefs(|p| *f(&mut p.tp) = v);
            update_fx(win, |f| {
                f.slide.clear();
                f.scroll = 0.0;
            });
            save_prefs();
        }
        TA::Pb(f) => {
            state::update_prefs(|p| {
                let b = f(&mut p.tp);
                *b = !*b;
            });
            save_prefs();
        }
        TA::Fused(bit) => {
            state::update_prefs(|p| p.tp.fused ^= bit);
            save_prefs();
        }
        TA::SleepMax(n) => {
            state::update_prefs(|p| p.tp.sleep = n);
            for w in state::store().with_untracked(|s| s.wins.iter().map(|w| w.id).collect::<Vec<_>>()) {
                edit(w, |cx| cx.auto_sleep());
            }
            save_prefs();
        }
        TA::RuleDel(i) => {
            state::update_prefs(|p| {
                if i < p.tp.rules.len() {
                    p.tp.rules.remove(i);
                }
            });
            save_prefs();
        }
        TA::Rebind(k) => {
            let label = KEYS.iter().find(|x| x.0 == k).map_or("", |x| t(x.2));
            update_fx(win, |f| {
                f.card = Some(Panel::Note(t("tabs.press").replace("{name}", label)));
                f.card_for = None;
                f.ask = Some(tabs::Ask { r: state::Rect::default(), init: String::new(), hint: String::new(), what: AskFor::Key(k), bare: None });
            });
            CAPTURE_AT.set(Some(std::time::Instant::now()));
            return;
        }
        TA::KeysReset => {
            state::update_prefs(|p| p.tp.keys.clear());
            save_prefs();
        }
    }
    after(win);
}

/// After a tab action: the session kept, the strip and the panes moving to their new places.
fn after(win: WinId) {
    tabs::kick(win);
    tabs::changed(win);
}

fn uid_of(win: WinId, k: usize) -> u64 {
    state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).and_then(|w| w.tabs.get(k)).map_or(0, |t| t.uid))
}
fn tab_color(win: WinId, k: usize) -> Option<u32> {
    state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).and_then(|w| strip::tab_color(w, &s.panes, &s.prefs.tp, k)))
}

/// What was typed in the ask (None: let go of, Esc): the tab's title, its icon, the group's name, the workspace.
pub(crate) fn ask_done(win: WinId, got: Option<String>) {
    let Some(a) = fx_untracked(win, |f| f.ask.clone()) else { return };
    update_fx(win, |f| {
        f.ask = None;
        f.naming = None;
    });
    let Some(s) = got else { return };
    match a.what {
        AskFor::Title(uid) => {
            edit(win, |cx| {
                if let Some(t) = cx.w.tabs.iter_mut().find(|t| t.uid == uid) {
                    t.o.title = (!s.is_empty()).then_some(s);
                }
            });
        }
        AskFor::Icon(uid) => {
            edit(win, |cx| {
                if let Some(t) = cx.w.tabs.iter_mut().find(|t| t.uid == uid) {
                    t.o.icon = (!s.is_empty()).then_some(s);
                }
            });
        }
        AskFor::Group(g) => {
            edit(win, |cx| {
                if let Some(x) = cx.w.groups.iter_mut().find(|x| x.id == g) {
                    x.name = s;
                }
            });
        }
        AskFor::Workspace => {
            if s.is_empty() {
                return;
            }
            let Some(ses) = edit(win, |cx| {
                let all = cx.all();
                cx.session_of(&all)
            }) else {
                return;
            };
            let mut v = super::session::load_workspaces();
            v.retain(|w| w.0 != s);
            v.push((s, ses));
            super::session::save_workspaces(&v);
        }
        AskFor::Key(_) => {}
    }
    after(win);
}

/// A key while a shortcut is being asked for (`capture`): the next one pressed is it (Backspace: back to the
/// default; Esc: none). True: taken.
pub(crate) fn capture_key(win: WinId, e: &KeyEvent) -> bool {
    let Some(tabs::Ask { what: AskFor::Key(id), .. }) = fx_untracked(win, |f| f.ask.clone()) else { return false };
    let close = || {
        update_fx(win, |f| {
            f.ask = None;
            f.card = None;
        });
    };
    match e.code.as_ref() {
        "Escape" => close(),
        "Backspace" => {
            close();
            state::update_prefs(|p| {
                p.tp.keys.remove(id);
            });
            save_prefs();
        }
        "ShiftLeft" | "ShiftRight" | "ControlLeft" | "ControlRight" | "AltLeft" | "AltRight" | "MetaLeft" | "MetaRight" => {}
        code => {
            let Some(name) = tabs::key_name(code) else { return true };
            close();
            let m = e.modifiers;
            let c = tabs::combo_of(m.ctrl, m.shift, m.alt, &name);
            state::update_prefs(|p| {
                p.tp.keys.insert(id.into(), c);
            });
            save_prefs();
        }
    }
    true
}

thread_local!(static CAPTURE_AT: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) });

/// A click while a shortcut is asked for: none taken (`capture`). Not the release of the click on the menu entry
/// that asked.
pub(crate) fn capture_cancel(win: WinId) {
    if CAPTURE_AT.get().is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(300)) {
        return;
    }
    if fx_untracked(win, |f| matches!(f.ask, Some(tabs::Ask { what: AskFor::Key(_), .. }))) {
        update_fx(win, |f| {
            f.ask = None;
            f.card = None;
        });
    }
}

/// A key while a name is typed in the ask: Esc lets it go, Enter keeps it. True: taken.
pub(crate) fn ask_key(win: WinId, e: &KeyEvent) -> bool {
    if capture_key(win, e) {
        return true;
    }
    if fx_untracked(win, |f| f.ask.is_none()) {
        return false;
    }
    match e.code.as_ref() {
        "Escape" => {
            ask_done(win, None);
            true
        }
        _ => false,
    }
}

/// Every split of `n` through `f` (side by side?, ratio).
fn each_split(n: &mut Node, f: &mut impl FnMut(&mut bool, &mut f64)) {
    if let Node::Split { vert, ratio, a, b, .. } = n {
        f(vert, ratio);
        each_split(a, f);
        each_split(b, f);
    }
}
fn swap_leaves(n: &mut Node, x: PaneId, y: PaneId) {
    match n {
        Node::Leaf(p) if *p == x => *p = y,
        Node::Leaf(p) if *p == y => *p = x,
        Node::Leaf(_) => {}
        Node::Split { a, b, .. } => {
            swap_leaves(a, x, y);
            swap_leaves(b, x, y);
        }
    }
}
fn split_by(n: &mut Node, sid: usize) -> Option<&mut Node> {
    match n {
        Node::Split { id, .. } if *id == sid => Some(n),
        Node::Split { a, b, .. } => match split_by(a, sid) {
            Some(x) => Some(x),
            None => split_by(b, sid),
        },
        Node::Leaf(_) => None,
    }
}

/// Shift+F5 / F6: the selection copied (moved) into the next pane's folder, the way a drop does it.
fn copy_other(win: WinId, copy: bool) {
    let got = state::store().with_untracked(|s| {
        let w = s.wins.iter().find(|w| w.id == win)?;
        let t = w.tabs.get(w.cur)?;
        let v = t.root.leaves();
        let me = v.iter().position(|&p| p == t.focus)?;
        let other = v[(me + 1) % v.len()];
        let dir = super::search::listed_dir(&s.panes.get(&other)?.args.q)?;
        Some((t.focus, other, dir))
    });
    let Some((me, other, dir)) = got else {
        super::actions::flash(win, t("status.no_folder").to_string());
        return;
    };
    let paths = super::search::sel_paths(me);
    if paths.is_empty() {
        return;
    }
    // what lands where, for Ctrl+Z (the ones not over a name already there)
    let to = |p: &String| std::path::Path::new(&dir).join(std::path::Path::new(p).file_name().unwrap_or_default()).to_string_lossy().into_owned();
    let pairs: Vec<(String, String)> = paths.iter().filter(|p| !std::path::Path::new(&to(p)).exists()).map(|p| (to(p), p.clone())).collect();
    if !copy {
        super::preview::release(&paths);
    }
    spawn(async move {
        let n = paths.len();
        let r = run_on_main_thread(move || {
            let owner = nsh_platform_windows::presenting_window().map_or(0, |h| h.0 as isize);
            crate::infrastructure::fileops::transfer(&paths, &dir, copy, owner)
        })
        .await;
        match r {
            Ok(Ok(())) => {
                if !pairs.is_empty() {
                    use super::actions::{did, Undo};
                    did(if copy { Undo::Made(pairs.into_iter().map(|p| p.0).collect()) } else { Undo::Moved(pairs) });
                }
                super::search::relist_soon();
                for p in [me, other] {
                    super::search::run(p, 0, true);
                }
                super::actions::flash(win, t(if copy { "status.copied" } else { "status.cut" }).replace("{n}", &crate::i18n::t_plural("item", n as i64)));
            }
            Ok(Err(e)) if e == "cancelled" => {}
            Ok(Err(e)) => super::actions::flash(win, t("status.failed").replace("{e}", &e)),
            Err(_) => {}
        }
    });
}

// ---- dialogs (on the UI thread, over the window the user is in) --------------------------------------------

/// Windows' colour picker, starting on `init` (0xRRGGBB).
async fn pick_color(init: Option<u32>) -> Option<u32> {
    run_on_main_thread(move || {
        use windows_sys::Win32::UI::Controls::Dialogs::{ChooseColorW, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW};
        let swap = |c: u32| ((c & 0xff) << 16) | (c & 0xff00) | ((c >> 16) & 0xff);
        thread_local!(static CUSTOM: std::cell::RefCell<[u32; 16]> = const { std::cell::RefCell::new([0xffffff; 16]) });
        let owner = nsh_platform_windows::presenting_window().map_or(std::ptr::null_mut(), |h| h.0 as _);
        CUSTOM.with(|cu| {
            let mut cu = cu.borrow_mut();
            // SAFETY: the structure is filled as ChooseColorW wants; the custom colours outlive the call.
            unsafe {
                let mut cc: CHOOSECOLORW = std::mem::zeroed();
                cc.lStructSize = std::mem::size_of::<CHOOSECOLORW>() as u32;
                cc.hwndOwner = owner;
                cc.rgbResult = swap(init.unwrap_or(0x4C8DF6));
                cc.lpCustColors = cu.as_mut_ptr();
                cc.Flags = CC_RGBINIT | CC_FULLOPEN;
                (ChooseColorW(&mut cc) != 0).then(|| swap(cc.rgbResult))
            }
        })
    })
    .await
    .ok()
    .flatten()
}

/// A JSON file to save to (`save`) or open.
async fn json_file(save: bool, name: String) -> Option<String> {
    run_on_main_thread(move || {
        use windows_sys::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_OVERWRITEPROMPT, OPENFILENAMEW};
        let mut buf = [0u16; 1024];
        for (i, c) in name.encode_utf16().take(200).enumerate() {
            buf[i] = c;
        }
        let filter: Vec<u16> = "JSON\0*.json\0\0".encode_utf16().collect();
        let ext: Vec<u16> = "json\0".encode_utf16().collect();
        let owner = nsh_platform_windows::presenting_window().map_or(std::ptr::null_mut(), |h| h.0 as _);
        // SAFETY: the buffers outlive the call; the structure is filled as the dialogs want.
        unsafe {
            let mut o: OPENFILENAMEW = std::mem::zeroed();
            o.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
            o.hwndOwner = owner;
            o.lpstrFilter = filter.as_ptr();
            o.lpstrFile = buf.as_mut_ptr();
            o.nMaxFile = buf.len() as u32;
            o.lpstrDefExt = ext.as_ptr();
            o.Flags = if save { OFN_OVERWRITEPROMPT } else { OFN_FILEMUSTEXIST };
            let ok = if save { GetSaveFileNameW(&mut o) } else { GetOpenFileNameW(&mut o) };
            let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
            (ok != 0).then(|| String::from_utf16_lossy(&buf[..n]))
        }
    })
    .await
    .ok()
    .flatten()
}

// ---- the menus ----------------------------------------------------------------------------------------------

/// An entry doing `a` in window `win`.
fn it(win: WinId, label: &str, keys: &str, on: bool, a: TA) -> Item {
    Item::new(label.to_string(), move || tab_act(win, a.clone())).key(keys.to_string()).checked(on)
}
fn off(i: Item, off: bool) -> Item {
    i.disabled(off)
}
fn sub(label: &str, items: Vec<Item>) -> Item {
    Item::sub(label.to_string(), items)
}
fn sep() -> Item {
    Item::sep()
}
/// A colour's round swatch for a menu entry (`swatch`).
fn swatch(i: Item, c: u32) -> Item {
    let n = 32usize;
    let mut v = vec![0u8; n * n * 4];
    for y in 0..n {
        for x in 0..n {
            let (dx, dy) = (x as f32 + 0.5 - 16.0, y as f32 + 0.5 - 16.0);
            let a = (13.0 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            let k = (y * n + x) * 4;
            let ch = |s: u32| (((c >> s) & 0xff) as f32 * a).round() as u8;
            v[k..k + 4].copy_from_slice(&[ch(0), ch(8), ch(16), (255.0 * a).round() as u8]);
        }
    }
    i.icon_bgra(32, 32, &v)
}

/// Everything a menu needs to know of window `win`.
struct M {
    win: WinId,
    cur: usize,
    focus: PaneId,
    n: usize,
    groups: Vec<Group>,
    closed: Vec<(String, usize)>,
    visible: usize,
    o: TabOpts,
    tp: TabPrefs,
}
fn m_of(win: WinId) -> Option<M> {
    state::store().with_untracked(|s| {
        let w = s.wins.iter().find(|w| w.id == win)?;
        let t = w.tabs.get(w.cur)?;
        let closed = w
            .closed
            .iter()
            .enumerate()
            .map(|(i, (sp, _))| {
                let q = sp.root.leaves().get(sp.focus).or(sp.root.leaves().first()).map_or(String::new(), |p| p.q.clone());
                (sp.o.title.clone().unwrap_or_else(|| strip::qname(&s.prefs.tp, &q)), i)
            })
            .collect();
        Some(M { win, cur: w.cur, focus: t.focus, n: w.tabs.len(), groups: w.groups.clone(), closed, visible: t.root.leaves().len(), o: t.o.clone(), tp: s.prefs.tp.clone() })
    })
}

/// Every tab, to pick one (the ▾, Ctrl+Shift+A).
fn tab_list(win: WinId) -> Vec<Item> {
    state::store().with_untracked(|s| {
        let Some(w) = s.wins.iter().find(|w| w.id == win) else { return Vec::new() };
        (0..w.tabs.len())
            .map(|k| {
                let f = strip::face_of(w, &s.panes, &s.prefs, None, k);
                let label = format!("{}{}", f.icon.map_or(String::new(), |i| format!("{i} ")), strip::tab_name(w, &s.panes, &s.prefs.tp, k));
                let dir = super::search::listed_dir(&strip::focus_q(w, &s.panes, k)).unwrap_or_default();
                it(win, &label, &dir, k == w.cur, TA::Goto(k)).bold(k == w.cur)
            })
            .collect()
    })
}
fn closed_items(m: &M) -> Vec<Item> {
    m.closed.iter().rev().take(15).map(|(name, i)| it(m.win, name, "", false, TA::Reopen(*i))).collect()
}
fn color_items(win: WinId, cur: Option<u32>, f: impl Fn(Option<u32>) -> TA) -> Vec<Item> {
    let mut v = vec![it(win, t("tab.no_color"), "", cur.is_none(), f(None))];
    for (c, key) in PALETTE {
        v.push(swatch(it(win, t(key), "", cur == Some(c), f(Some(c))), c));
    }
    v
}

/// Tab `k`'s menu.
pub(crate) fn tab_menu(win: WinId, k: usize) -> Vec<Item> {
    let Some(m) = m_of(win) else { return Vec::new() };
    let Some((o, multi)) = state::store().with_untracked(|s| {
        let tb = s.wins.iter().find(|w| w.id == win)?.tabs.get(k)?;
        Some((tb.o.clone(), tb.o.asleep.as_ref().map_or(tb.root.leaves().len(), |a| a.0.leaves().len()) > 1))
    }) else {
        return Vec::new();
    };
    let n = m.n;
    let has_dir = dir_of_tab(win, k).is_some();
    let key = |id: &str| binding(id);
    let mut colors = color_items(win, o.color, move |c| TA::Color(k, c));
    colors.push(sep());
    colors.push(it(win, &format!("{}…", t("tab.custom")), "", false, TA::ColorCustom(k)));
    colors.push(off(it(win, &format!("{}…", t("tab.color_rule")), "", false, TA::ColorRule(k)), !has_dir));
    let mut icons = vec![it(win, t("tab.no_color"), "", o.icon.is_none(), TA::Icon(k, None))];
    for e in EMOJI {
        icons.push(it(win, e, "", o.icon.as_deref() == Some(e), TA::Icon(k, Some(e.into()))));
    }
    icons.push(sep());
    icons.push(it(win, &format!("{}…", t("tab.custom")), "", false, TA::IconCustom(k)));
    let mut groups = vec![it(win, t("tab.group_new"), "", false, TA::GroupNew(k))];
    if !m.groups.is_empty() {
        groups.push(sep());
    }
    for g in &m.groups {
        groups.push(swatch(it(win, if g.name.is_empty() { "•" } else { &g.name }, "", o.group == Some(g.id), TA::GroupJoin(k, g.id)), g.color));
    }
    if o.group.is_some() {
        groups.push(sep());
        groups.push(it(win, t("tab.group_leave"), "", false, TA::GroupLeave(k)));
    }
    let wins: Vec<Item> = super::windows::others(win).into_iter().map(|(w, title)| it(win, &title, "", false, TA::ToWindow(k, w))).collect();
    vec![
        it(win, t("tab.new_right"), &key("new_tab"), false, TA::NewRight(k)),
        it(win, t("tab.duplicate"), &key("duplicate"), false, TA::Duplicate(k)),
        off(it(win, t("tab.reopen"), &key("reopen"), false, TA::Reopen(m.closed.len().wrapping_sub(1))), m.closed.is_empty()),
        sub(t("tab.recent"), closed_items(&m)),
        sep(),
        it(win, t("tab.pin"), "", o.pinned, TA::Flag(k, |o| &mut o.pinned)),
        it(win, t("tab.lock"), "", o.locked, TA::Flag(k, |o| &mut o.locked)),
        it(win, t("tab.mute"), "", o.muted, TA::Flag(k, |o| &mut o.muted)),
        it(win, t("tab.live"), "", o.live, TA::Flag(k, |o| &mut o.live)),
        off(it(win, t("tab.scope"), "", o.scope.is_some(), TA::Scope(k)), !has_dir && o.scope.is_none()),
        sep(),
        it(win, &format!("{}…", t("tab.rename")), &key("rename"), false, TA::Rename(k)),
        sub(t("tab.color"), colors),
        sub(t("tab.icon"), icons),
        sub(t("tab.group"), groups),
        sep(),
        it(win, t("tab.split_right"), &key("split_right"), false, TA::SplitWith(k, 1)),
        it(win, t("tab.split_below"), &key("split_below"), false, TA::SplitWith(k, 3)),
        off(it(win, t("tab.unfuse"), &key("unfuse"), false, TA::Unfuse(k)), !multi),
        off(it(win, t("tab.fuse_next"), "", false, TA::Fuse(k, true)), k + 1 >= n),
        off(it(win, t("tab.fuse_prev"), "", false, TA::Fuse(k, false)), k == 0),
        sep(),
        off(it(win, t("tab.copy_path"), "", false, TA::CopyPath(k)), !has_dir),
        off(it(win, t("tab.explorer"), "", false, TA::Explorer(k)), !has_dir),
        off(it(win, t("tab.terminal"), "", false, TA::Terminal(k)), !has_dir),
        off(it(win, t("tab.favorite"), "", false, TA::Favorite(k)), !has_dir),
        off(it(win, t("tab.properties"), "", false, TA::Props(k)), !has_dir),
        sep(),
        off(it(win, t("tab.sleep"), "", o.asleep.is_some(), TA::Sleep(k)), k == m.cur || o.asleep.is_some()),
        off(it(win, t("tab.new_window"), "", false, TA::NewWindow(k)), n < 2),
        off(sub(t("tab.to_window"), wins), n < 2),
        sep(),
        it(win, t("tab.close"), &key("close_tab"), false, TA::Close(k)),
        off(it(win, t("tab.close_others"), "", false, TA::CloseMany(k, 0)), n < 2),
        off(it(win, t("tab.close_right"), "", false, TA::CloseMany(k, 1)), k + 1 >= n),
        off(it(win, t("tab.close_left"), "", false, TA::CloseMany(k, 2)), k == 0),
    ]
}

/// Group `g`'s menu.
pub(crate) fn group_menu(win: WinId, g: u64) -> Vec<Item> {
    let gr = state::store().with_untracked(|s| s.wins.iter().find(|w| w.id == win).and_then(|w| w.groups.iter().find(|x| x.id == g).cloned()));
    let folded = gr.as_ref().is_some_and(|x| x.folded);
    let colors = PALETTE.iter().map(|&(c, key)| swatch(it(win, t(key), "", gr.as_ref().is_some_and(|x| x.color == c), TA::GroupColor(g, c)), c)).collect();
    vec![
        it(win, &format!("{}…", t("group.rename")), "", false, TA::GroupRename(g)),
        sub(t("group.color"), colors),
        it(win, t(if folded { "group.unfold" } else { "group.fold" }), "", false, TA::GroupFold(g)),
        sep(),
        it(win, t("group.new_tab"), "", false, TA::GroupTab(g)),
        it(win, t("group.window"), "", false, TA::GroupWindow(g)),
        sep(),
        it(win, t("group.ungroup"), "", false, TA::Ungroup(g)),
        it(win, t("group.close"), "", false, TA::GroupClose(g)),
    ]
}

/// The tab shown's split tools: on a gap (`sid`), a caption (`pane`), or from the menu bar.
pub(crate) fn layout_menu(win: WinId, sid: Option<usize>, pane: Option<PaneId>) -> Vec<Item> {
    let Some(m) = m_of(win) else { return Vec::new() };
    let o = &m.o;
    let split = m.visible > 1;
    let presets = vec![
        it(win, t("layout.cols"), "", false, TA::Preset(0)),
        it(win, t("layout.rows"), "", false, TA::Preset(1)),
        it(win, t("layout.grid"), "", false, TA::Preset(2)),
        it(win, t("layout.one_two"), "", false, TA::Preset(3)),
    ];
    let mut v = Vec::new();
    if let Some(p) = pane {
        v.push(it(win, t("layout.zoom"), &binding("zoom"), o.zoom == Some(p), TA::Zoom(p)));
        v.push(off(it(win, t("layout.fold"), "", o.folded.contains(&p), TA::Fold(p)), !split));
        v.push(off(it(win, t("layout.own_tab"), "", false, TA::PaneTab(p)), !split));
        v.push(it(win, t("layout.close_pane"), &binding("close_pane"), false, TA::ClosePane(p)));
        v.push(sep());
    }
    if let Some(s) = sid {
        v.push(it(win, t("layout.swap"), "", false, TA::Swap(s)));
        v.push(it(win, t("layout.rotate"), "", false, TA::Rotate(Some(s))));
        v.push(it(win, t("layout.half"), "", false, TA::Half(s)));
    }
    v.push(off(it(win, t("layout.rotate_all"), "", false, TA::Rotate(None)), !split));
    v.push(off(it(win, t("layout.equalize"), "", false, TA::Equalize), !split));
    v.push(sub(t("layout.presets"), presets));
    v.push(sep());
    let k = m.cur;
    v.push(off(it(win, t("layout.sync"), "", o.sync, TA::Flag(k, |o| &mut o.sync)), !split));
    v.push(off(it(win, t("layout.navsync"), "", o.navsync, TA::Flag(k, |o| &mut o.navsync)), !split));
    v.push(off(it(win, t("layout.link"), "", o.link, TA::Flag(k, |o| &mut o.link)), !split));
    v.push(off(it(win, t("layout.compare"), "", o.compare, TA::Flag(k, |o| &mut o.compare)), m.visible != 2));
    v.push(sep());
    v.push(off(it(win, t("layout.copy_other"), &binding("copy_other"), false, TA::CopyOther(true)), !split));
    v.push(off(it(win, t("layout.move_other"), &binding("move_other"), false, TA::CopyOther(false)), !split));
    v
}

fn appearance_menu(win: WinId, p: &TabPrefs) -> Vec<Item> {
    macro_rules! choice {
        ($f:ident, [$($v:expr => $k:expr),*]) => {
            vec![$(it(win, t($k), "", p.$f == $v, TA::Pu(|p| &mut p.$f, $v))),*]
        };
    }
    macro_rules! check {
        ($f:ident, $k:expr) => {
            it(win, t($k), "", p.$f, TA::Pb(|p| &mut p.$f))
        };
    }
    let fused = [(1u8, "ap.f_layout"), (2, "ap.f_names"), (4, "ap.f_count"), (8, "ap.f_line")].iter().map(|&(b, k)| it(win, t(k), "", p.fused & b != 0, TA::Fused(b))).collect();
    let rules: Vec<Item> = p.rules.iter().enumerate().map(|(i, (d, c))| swatch(it(win, &format!("{d}  ✕"), "", false, TA::RuleDel(i)), *c)).collect();
    let anim = it(win, t("ap.animations"), "", !p.still, TA::Pb(|p| &mut p.still));
    vec![
        sub(t("ap.position"), choice!(pos, [0 => "ap.top", 1 => "ap.bottom", 2 => "ap.left"])),
        sub(t("ap.width"), choice!(width, [0 => "ap.compact", 1 => "ap.normal", 2 => "ap.wide"])),
        sub(t("ap.fit"), choice!(fit, [0 => "ap.shrink", 1 => "ap.scroll", 2 => "ap.rows"])),
        sub(t("ap.close"), choice!(close, [0 => "ap.hover", 1 => "ap.always", 2 => "tabs.never"])),
        sub(t("ap.font"), choice!(font, [0 => "ap.small", 1 => "ap.normal", 2 => "ap.large"])),
        sub(t("ap.color_style"), choice!(color_style, [0 => "ap.stripe", 1 => "ap.tint", 2 => "ap.dot"])),
        sub(t("ap.fused"), fused),
        sep(),
        check!(icons, "ap.icons"),
        check!(path, "ap.path"),
        check!(count, "ap.count"),
        check!(busy, "ap.busy"),
        check!(dots, "ap.dots"),
        check!(captions, "ap.captions"),
        check!(cards, "ap.cards"),
        check!(drive_color, "ap.drive"),
        sub(t("ap.rules"), rules),
        sep(),
        anim,
        check!(sounds, "ap.sounds"),
    ]
}

/// Everything about tabs: the menu bar's Tabs, and a right-click on the strip's empty part.
pub(crate) fn tabs_menu(win: WinId) -> Vec<Item> {
    let Some(m) = m_of(win) else { return Vec::new() };
    let p = &m.tp;
    let ws = super::session::load_workspaces();
    let mut wsi = vec![it(win, &format!("{}…", t("ws.save")), "", false, TA::WsSave)];
    if !ws.is_empty() {
        wsi.push(sep());
    }
    for (i, (name, s)) in ws.iter().enumerate() {
        let items = vec![
            it(win, t("ws.open"), "", false, TA::WsOpen(i, false)),
            it(win, t("ws.add"), "", false, TA::WsOpen(i, true)),
            it(win, &format!("{}…", t("ws.export")), "", false, TA::WsExport(i)),
            it(win, t("ws.delete"), "", false, TA::WsDelete(i)),
        ];
        wsi.push(sub(&format!("{name} ({})", s.tabs.len()), items));
    }
    wsi.push(sep());
    wsi.push(it(win, &format!("{}…", t("ws.import")), "", false, TA::WsImport));
    let others = super::windows::others(win);
    let mut wins: Vec<Item> = others.iter().map(|(w, title)| it(win, title, "", false, TA::Window(*w))).collect();
    if !wins.is_empty() {
        wins.push(sep());
    }
    wins.push(off(it(win, t("tabs.merge"), "", false, TA::Merge), others.is_empty()));
    let startup = vec![
        it(win, t("st.restore"), "", p.start == 0, TA::Pu(|p| &mut p.start, 0)),
        it(win, t("side.desktop"), "", p.start == 1, TA::Pu(|p| &mut p.start, 1)),
        it(win, t("side.home"), "", p.start == 2, TA::Pu(|p| &mut p.start, 2)),
        it(win, t("side.all"), "", p.start == 3, TA::Pu(|p| &mut p.start, 3)),
        sep(),
        it(win, t("st.use"), "", p.start == 4 && !p.startup.is_empty(), TA::StartupSet),
        off(it(win, t("st.clear"), "", false, TA::StartupClear), p.startup.is_empty()),
    ];
    let sleep = [0usize, 3, 5, 10, 20].iter().map(|&n| it(win, &if n == 0 { t("tabs.never").to_string() } else { t("tabs.keep").replace("{n}", &n.to_string()) }, "", p.sleep == n, TA::SleepMax(n))).collect();
    let mut keys: Vec<Item> = KEYS.iter().map(|&(id, _, label)| it(win, &format!("{}…", t(label)), &binding(id), false, TA::Rebind(id))).collect();
    keys.push(sep());
    keys.push(it(win, t("tabs.keys_reset"), "", false, TA::KeysReset));
    let groups: Vec<Item> = m.groups.iter().map(|g| swatch(sub(if g.name.is_empty() { "•" } else { &g.name }, group_menu(win, g.id)), g.color)).collect();
    vec![
        it(win, t("tab.new"), &binding("new_tab"), false, TA::NewRight(m.cur)),
        off(it(win, t("tab.reopen"), &binding("reopen"), false, TA::Reopen(m.closed.len().wrapping_sub(1))), m.closed.is_empty()),
        sub(t("tab.recent"), closed_items(&m)),
        it(win, &format!("{}…", t("tabs.search")), &binding("search"), false, TA::Search),
        sep(),
        sub(t("tabs.this"), tab_menu(win, m.cur)),
        sub(t("tabs.layout"), layout_menu(win, None, Some(m.focus))),
        sub(t("tabs.groups"), groups),
        sep(),
        sub(t("tabs.workspaces"), wsi),
        sub(t("tabs.windows"), wins),
        sub(t("tabs.startup"), startup),
        sep(),
        sub(t("tabs.appearance"), appearance_menu(win, p)),
        it(win, t("tabs.mru"), "", p.mru, TA::Pb(|p| &mut p.mru)),
        sub(t("tabs.sleep"), sleep),
        sub(t("tabs.keys"), keys),
    ]
}

/// A right-click at (x, y) (window points): a tab's menu, a group's, a gap's, a caption's, the strip's.
pub(crate) fn main_menu(win: WinId, x: f32, y: f32) {
    let hit = tabs::hit_at(win, x, y);
    let items = match hit {
        Some(Hit::Tab(k) | Hit::TabClose(k)) => tab_menu(win, k),
        Some(Hit::Group(g)) => group_menu(win, g),
        Some(Hit::Gutter(s)) => layout_menu(win, Some(s), None),
        Some(Hit::Pane(p) | Hit::PaneClose(p)) => {
            tabs::activate(win, p);
            layout_menu(win, None, Some(p))
        }
        Some(Hit::TreePane(k, p)) => {
            edit(win, |cx| {
                cx.switch_tab(k);
                cx.activate(p);
            });
            layout_menu(win, None, Some(p))
        }
        Some(Hit::NewTab | Hit::TabList | Hit::Scroll(_)) => tabs_menu(win),
        None if lay_memo(win).with_untracked(|l| strip::on_strip(l, x, y)) => tabs_menu(win),
        _ => return,
    };
    strip::card_close(win);
    menu::popup(win, x, y, items);
}

/// ▾: every tab, to pick one; typing narrows them.
pub(crate) fn tab_list_menu(win: WinId) {
    let Some(r) = lay_memo(win).with_untracked(|l| l.flow.list) else { return };
    let items = tab_list(win);
    let w = 320.0;
    menu::show(win, At::Point { x: r.right() - w, y: r.bottom(), above: r.bottom() }, items, Opts { min_w: w, checks: true, find: true, ..Default::default() });
}
