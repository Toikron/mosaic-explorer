//! The NSH frontend (`docs/nsh-port.md`): the same windows as `native.rs` draws by hand, built from NSH views.
//! Runs with `--nsh` while the port is under way.
//!
//! Modules: `state` (windows → tabs → panes, settings), `search` (per pane: its search, rows, history),
//! `chrome` (menu strip, toolbar, status bar around the panes), `tabs` (tab strip, split panes, docking, windows,
//! sessions), `pane` (a pane's header and list / grid), `menu` (popup menus, menu bar, context menus), `side`
//! (sidebar), `preview` (preview panel), `dialogs` (the dialog windows), `theme`, `metrics`, `paint`.

mod actions;
mod address;
mod chrome;
mod context;
mod dialogs;
mod drag;
mod drop;
mod grid;
mod history;
mod icons;
mod keys;
mod kinds;
mod menu;
mod menubar;
mod metrics;
mod paint;
mod pane;
mod preview;
mod preview_img;
mod preview_load;
mod preview_native;
mod rename;
mod save;
mod search;
mod session;
mod side;
mod side_data;
pub(crate) use side_data::quick_access_paths;
mod state;
mod tabs;
mod tabs_drag;
mod tabs_follow;
mod tabs_menu;
mod tabs_strip;
mod theme;
mod thumbs;
mod windows;

use nsh_core::{element::desktop::window as app_window, prelude::*};
use nsh_platform_windows as platform;

/// The process's command line, for the first window.
static ARGS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// The app's root: the first Mosaic window (others open with `tabs::open_window`, and from later launches).
#[component]
pub fn App() -> impl IntoElement {
    theme::install();
    theme::follow_titlebar();
    // every Mosaic window is equal: the app ends with the last one, whichever it is
    nsh_core::desktop::set_quit_mode(nsh_core::desktop::QuitMode::LastWindowClosed);
    windows::listen_second_instances();
    let args = ARGS.get().cloned().unwrap_or_default();
    let win = tabs::first_window(args.clone());
    if !save::active() {
        return windows::build(win, &args);
    }
    let w = app_window()
        .id(format!("w{win}"))
        .title(save::title().unwrap_or_else(|| "Mosaic".into()))
        .default_size(Size::new(Points(1400.0), Points(900.0)));
    // a Save/Open window: where the last one was left, else 80 % of the app's screen (`save::place`)
    let w = match save::place() {
        Some((x, y, wd, ht)) => w.default_size(Size::new(Points(wd), Points(ht))).default_position(nsh_core::desktop::WindowPosition::At(point(px(x), px(y)))),
        None => w,
    };
    w.content(move || chrome::window(win))
}

/// Opens the NSH window and runs until it closes (never returns).
pub fn run(args: Vec<String>) {
    // a panic anywhere (the engine's thread included) lands in the debug log, when one is set
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        dbg(&format!("panic: {info}\n{}", std::backtrace::Backtrace::force_capture()));
        prev(info);
    }));
    let st = crate::support::load_settings();
    let get = |k: &str| st.get(k).cloned().unwrap_or_default();
    if !get("lang").is_empty() {
        crate::i18n::set_lang(&get("lang"));
    }
    crate::datestore::set_enabled(get("timestamps") == "1");
    theme::preset(&get("theme"));
    // the Save/Open windows' settings (and their watcher started, as the old frontend did); `--save`: this window
    // answers a Save dialog
    crate::support::save::load(&st);
    save::begin();
    search::warm();
    let _ = ARGS.set(args);
    // the preview's host window for shell preview handlers and video
    platform::set_components(preview_native::register);
    let _ = platform::run_app(
        platform::AppSource::Rust(platform::Root::of::<App>()),
        platform::AppOptions {
            title: "Mosaic".to_owned(),
            app_id: "local.mosaic.native".to_owned(),
            size: (1400, 900),
            // a plain window's command line goes to the Mosaic already running, which opens it (`hostable`)
            single_instance: windows::hostable(ARGS.get().map_or(&[][..], |a| a.get(1..).unwrap_or(&[]))),
            ..Default::default()
        },
    );
}

/// Write the settings (`native.json`) as they are now.
pub(crate) fn save() {
    state::store().with_untracked(|s| s.prefs.save(&[]));
}

/// Development log: appended to the file `MOSAIC_DEBUG` names, when set.
#[allow(dead_code)]
pub(crate) fn dbg(line: &str) {
    if let Some(p) = std::env::var_os("MOSAIC_DEBUG") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            let _ = writeln!(f, "{line}");
        }
    }
}
