//! A pane's list geometry, list and grid alike (`native.rs`: `rh`, `ncols`, `cw`, `tile`, `tsize`, `cell_x`,
//! `fit_per`, `content_h`, `on_screen`, `spot`, `item_at`, `name_box`, `zoom_step`). Points, as the old code's
//! CSS px: an old `px(v)` is `v` here.

use super::metrics::{LH, ROW_H, SB};
use super::state::Rect;

/// Grid: the gutter between a cell's edge and its clickable box.
pub(crate) const G: f32 = 6.0;

/// What the list's geometry follows: the view, the tile size, the list's size, the item count.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub(crate) struct Geom {
    pub grid: bool,
    /// The grid's tile size (the zoom level).
    pub size: i32,
    pub w: f32,
    pub h: f32,
    pub matches: usize,
}

impl Geom {
    /// Width of the list's content: everything left of the scrollbar.
    pub fn cw(&self) -> f32 {
        (self.w - SB).max(1.0)
    }
    /// Grid preview size: the zoom level, fixed whatever the window's width (unless the window is narrower).
    pub fn tile(&self) -> f32 {
        (self.size as f32).min(self.cw() - (2.0 * G + 10.0)).max(16.0)
    }
    /// How many tiles of the chosen size fit across the list (`fit_per`).
    pub fn per(&self) -> usize {
        ((self.cw() as i32) / (self.tile() as i32 + (2.0 * G + 10.0) as i32)).max(1) as usize
    }
    /// Items per row: tiles across in the grid, one in the list.
    pub fn ncols(&self) -> usize {
        if self.grid {
            self.per()
        } else {
            1
        }
    }
    /// A row's height: a tile and its two-line label, or a list row.
    pub fn rh(&self) -> f32 {
        if self.grid {
            self.tile() + 2.0 * G + 50.0
        } else {
            ROW_H
        }
    }
    /// x range of grid column `c`: a tile-sized cell centered in its share of the row, so spare width goes into
    /// the gaps, never into the tiles.
    pub fn cell_x(&self, c: usize) -> (f32, f32) {
        let slot = self.cw() as f64 / self.per().max(1) as f64;
        let w = self.tile() + 2.0 * G + 10.0;
        let a = (c as f64 * slot + (slot - w as f64) / 2.0).round() as f32;
        (a, a + w)
    }
    pub fn content_h(&self) -> f64 {
        self.matches.div_ceil(self.ncols()) as f64 * self.rh() as f64
    }
    /// The furthest the list scrolls.
    pub fn max_y(&self) -> f64 {
        (self.content_h() - self.h as f64).max(0.0)
    }
    /// Items on screen at scroll `y`, by index.
    pub fn on_screen(&self, y: f64) -> std::ops::Range<usize> {
        let rh = self.rh() as f64;
        let (r0, r1) = ((y / rh).floor().max(0.0) as usize, ((y + self.h as f64) / rh).floor().max(0.0) as usize);
        let n = self.ncols();
        (r0 * n).min(self.matches)..((r1 + 1) * n).min(self.matches)
    }
    /// Where item `i`'s box is drawn in the list at scroll `y`: its left and top.
    pub fn spot(&self, i: usize, y: f64) -> (f64, f64) {
        let n = self.ncols();
        (if self.grid { self.cell_x(i % n).0 as f64 } else { 0.0 }, (i / n) as f64 * self.rh() as f64 - y)
    }
    /// The item whose clickable box is at (x, y) (list coordinates) at scroll `sy`; the gaps around boxes start a
    /// selection band instead.
    pub fn item_at(&self, x: f32, y: f32, sy: f64) -> Option<usize> {
        if x < 0.0 || x >= self.cw() {
            return None;
        }
        let rh = self.rh() as f64;
        let pad = if self.grid { G } else { 2.0 } as f64;
        let d = y as f64 + sy;
        let r = (d / rh).floor();
        if d < 0.0 || d < r * rh + pad || d >= (r + 1.0) * rh - pad {
            return None;
        }
        let mut i = r as usize * self.ncols();
        if self.grid {
            let c = (0..self.per()).find(|&c| {
                let (a, b) = self.cell_x(c);
                x >= a + G && x < b - G
            })?;
            i += c;
        }
        (i < self.matches).then_some(i)
    }
    /// Where item `i`'s name is drawn at scroll `y` (as `paint_list` puts it), which its rename field covers.
    /// `name_col`: the Name column's edges (list).
    pub fn name_box(&self, i: usize, y: f64, name_col: (i32, i32), rtl: bool) -> Rect {
        let (x, top) = self.spot(i, y);
        let (x, top) = (x as f32, top.round() as f32);
        if self.grid {
            let left = x + G + 5.0;
            let top = top + G + 5.0 + self.tile() + 6.0;
            Rect::ltrb(left, top, left + self.tile(), top + 2.0 * LH)
        } else {
            let c = name_col;
            let top = top + 2.0 + ((self.rh() - 4.0 - LH) / 2.0).floor();
            let (left, right) = if rtl { (c.0 as f32, (c.1 - 26) as f32) } else { ((c.0 + 26) as f32, c.1 as f32) };
            Rect::ltrb(left, top, right, top + LH)
        }
    }
    /// Scroll position keeping item `first` at the top after the geometry changed.
    pub fn y_for(&self, first: usize) -> f64 {
        (first / self.ncols()) as f64 * self.rh() as f64
    }
}
