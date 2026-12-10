//! The old frontend's metrics (CSS px; NSH applies the DPI scale) and its fonts (`native_gfx.rs` `Fonts`):
//! Segoe UI, line height 1.4.

use nsh_core::prelude::*;

/// The 12 px line: `round(12 × 1.4)`.
pub(super) const LH: f32 = 17.0;
/// Search box, filter, toggles: `lh + 10`.
pub(super) const BOX_H: f32 = LH + 10.0;
/// The menu strip above the toolbar: `lh + 20` (taller when the tab strip in it is).
pub(super) const MENU_H: f32 = LH + 20.0;
/// The toolbar card's height including its bottom hairline: `tab_h + 12 + 1`.
pub(super) const TOOL_H: f32 = LH + 12.0 + 12.0 + 1.0;
/// Status bar: `lh + 12`, its controls `lh + 4`.
pub(super) const BAR_H: f32 = LH + 12.0;
pub(super) const CTL_H: f32 = LH + 4.0;
/// A list row.
pub(super) const ROW_H: f32 = 28.0;
/// Column header (list view).
pub(super) const HEAD_H: f32 = 30.0;
/// Room kept for the scrollbar at a list's right edge.
pub(super) const SB: f32 = 12.0;

pub(super) const FONT: &str = "Segoe UI";
/// The CSS `font` of the 12 px regular face, for measuring.
pub(super) const REG: &str = "12px 'Segoe UI'";

/// Width of `s` in the 12 px regular face, rounded as DirectWrite's layout width was.
pub(super) fn width(s: &str) -> f32 {
    measure_text(REG, s).0.ceil()
}

/// Text in the 12 px face, on one line, cut with "…".
pub(super) fn label(s: impl IntoReactive<SharedString>) -> Text {
    text(s).font_family(FONT).text_size(px(12.0)).line_height(nsh_core::LineHeight::Points(Points(LH))).whitespace_nowrap().truncate()
}
