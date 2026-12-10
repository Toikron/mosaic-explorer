//! The old canvas's stroked shapes (`native_gfx.rs`: `lines`, `arrow`, `chevron`, `cross`, `check`) as NSH
//! drawings: round caps and joins, coordinates in the view that draws them.

use nsh_core::canvas::{LineCap, LineJoin};
use nsh_core::prelude::*;

/// Open polylines (each a list of points), stroked `width` wide in `color`.
pub(super) fn strokes(figures: &[&[(f32, f32)]], color: Hsla, width: f32) -> Painter {
    let mut p = Painter::new().stroke_color(color).line_width(width).line_cap(LineCap::Round).line_join(LineJoin::Round).begin_path();
    for f in figures {
        let Some(&(x0, y0)) = f.first() else { continue };
        p = p.move_to(x0, y0);
        for &(x, y) in &f[1..] {
            p = p.line_to(x, y);
        }
    }
    p.stroke()
}

/// A horizontal arrow centred on (x, y), `half` from the middle to either end.
pub(super) fn arrow(x: f32, y: f32, half: f32, right: bool, color: Hsla, width: f32) -> Painter {
    let k = if right { 1.0 } else { -1.0 };
    let (tip, head) = (x + k * half, half * 0.62);
    strokes(&[&[(x - k * half, y), (tip, y)], &[(tip - k * head, y - head), (tip, y), (tip - k * head, y + head)]], color, width)
}

/// The same arrow turned upward.
pub(super) fn arrow_up(x: f32, y: f32, half: f32, color: Hsla, width: f32) -> Painter {
    let head = half * 0.62;
    strokes(&[&[(x, y + half), (x, y - half)], &[(x - head, y - half + head), (x, y - half), (x + head, y - half + head)]], color, width)
}

/// A ∨ (or ∧) centred on (x, y).
pub(super) fn chevron(x: f32, y: f32, half: f32, down: bool, color: Hsla, width: f32) -> Painter {
    let d = if down { half / 2.0 } else { -half / 2.0 };
    strokes(&[&[(x - half, y - d), (x, y + d), (x + half, y - d)]], color, width)
}

/// A × centred on (x, y).
#[allow(dead_code)]
pub(super) fn cross(x: f32, y: f32, half: f32, color: Hsla, width: f32) -> Painter {
    strokes(&[&[(x - half, y - half), (x + half, y + half)], &[(x - half, y + half), (x + half, y - half)]], color, width)
}

/// A check mark centred on (x, y).
#[allow(dead_code)]
pub(super) fn check(x: f32, y: f32, half: f32, color: Hsla, width: f32) -> Painter {
    strokes(&[&[(x - half, y), (x - half * 0.3, y + half * 0.7), (x + half, y - half * 0.7)]], color, width)
}
