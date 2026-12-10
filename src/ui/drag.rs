//! Files dragged out of a list to Explorer, the desktop or another program (`native.rs` `WM_MOUSEMOVE`'s drag:
//! `shell::drag_out`, under the first item's thumbnail).

use std::time::Duration;

use nsh_core::prelude::*;

use super::search;
use super::state::PaneId;

/// The selection of pane `id` dragged out, as Explorer does: moved, copied or linked as the target says. The first
/// item's thumbnail at the grid's tile size (in the list too) shows under the pointer, from a shell worker (its
/// helper already running), not long waited for.
pub(crate) fn out(id: PaneId) {
    let paths = search::sel_paths(id);
    if paths.is_empty() {
        return;
    }
    let size = (super::pane::geom_untracked(id).tile() * pixel_ratio()).round() as i32;
    spawn(async move {
        let first = paths[0].clone();
        let image = blocking(move || {
            let (tx, rx) = std::sync::mpsc::channel();
            crate::shell::shell_spawn(Box::new(move |skip| {
                let _ = tx.send(if skip { None } else { crate::shell::thumbnail(&first, 256, false) });
            }));
            rx.recv_timeout(Duration::from_millis(400)).ok().flatten().and_then(|png| crate::support::png_pixels(&png, size))
        })
        .await
        .ok()
        .flatten();
        // a playing preview would hold the file: the move would wait on it ("File In Use")
        let had = super::preview::release(&paths);
        let dropped = run_on_main_thread(move || {
            let host = nsh_platform_windows::presenting_window().map_or(0, |h| h.0 as isize);
            crate::shell::drag_out(&paths.iter().map(String::as_str).collect::<Vec<_>>(), host, image)
        })
        .await
        .unwrap_or(false);
        if dropped {
            search::relist_soon(); // moved by Explorer, maybe: shown as soon as it lands
        } else if had {
            // cancelled: shown again
            if let Some(win) = super::state::pane_untracked(id).map(|p| p.win) {
                super::preview::reshow(win);
            }
        }
    });
}
