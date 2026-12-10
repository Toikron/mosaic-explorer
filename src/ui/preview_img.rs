//! Pictures for the sidebar and the preview (`native.rs`: `png_pixels`, `pixels`): the shell helper's PNGs,
//! box-filtered down to the size they are drawn at, as NSH images (straight RGBA).

use nsh_core::prelude::*;
use nsh_core::element::ImageSrc;

/// Straight RGBA pixels, width, height.
pub(crate) type Rgba = (Vec<u8>, u32, u32);

/// RGBA (straight alpha) box-filtered down to at most `size` px on the longer side (area-weighted, alpha
/// premultiplied while filtering, as the old `pixels`). Smaller images are kept as they are.
pub(crate) fn fit(px: &[u8], sw: usize, sh: usize, size: usize) -> Rgba {
    let m = sw.max(sh).max(1);
    let (dw, dh) = if m > size { ((sw * size / m).max(1), (sh * size / m).max(1)) } else { (sw, sh) };
    if (dw, dh) == (sw, sh) {
        return (px.to_vec(), sw as u32, sh as u32);
    }
    let axis = |n: usize, d: usize| -> Vec<Vec<(usize, f32)>> {
        (0..d)
            .map(|i| {
                let (a, b) = (i as f32 * n as f32 / d as f32, (i + 1) as f32 * n as f32 / d as f32);
                (a.floor() as usize..(b.ceil() as usize).min(n)).map(|k| (k, ((k + 1) as f32).min(b) - (k as f32).max(a))).filter(|w| w.1 > 0.0).collect()
            })
            .collect()
    };
    let (wx, wy) = (axis(sw, dw), axis(sh, dh));
    let mut mid = vec![0f32; dw * sh * 4];
    for y in 0..sh {
        for (x, taps) in wx.iter().enumerate() {
            let (mut acc, mut wsum) = ([0f32; 4], 0f32);
            for &(k, w) in taps {
                let p = &px[(y * sw + k) * 4..][..4];
                let a = p[3] as f32 / 255.0;
                acc[0] += p[0] as f32 * a * w;
                acc[1] += p[1] as f32 * a * w;
                acc[2] += p[2] as f32 * a * w;
                acc[3] += a * w * 255.0;
                wsum += w;
            }
            for c in 0..4 {
                mid[(y * dw + x) * 4 + c] = acc[c] / wsum;
            }
        }
    }
    let mut out = vec![0u8; dw * dh * 4];
    for (y, taps) in wy.iter().enumerate() {
        for x in 0..dw {
            let (mut acc, mut wsum) = ([0f32; 4], 0f32);
            for &(k, w) in taps {
                for c in 0..4 {
                    acc[c] += mid[(k * dw + x) * 4 + c] * w;
                }
                wsum += w;
            }
            let a = acc[3] / wsum;
            let o = (y * dw + x) * 4;
            // back to straight alpha
            let un = |v: f32| if a <= 0.0 { 0 } else { (v / wsum * 255.0 / a + 0.5).min(255.0) as u8 };
            out[o] = un(acc[0]);
            out[o + 1] = un(acc[1]);
            out[o + 2] = un(acc[2]);
            out[o + 3] = (a + 0.5) as u8;
        }
    }
    (out, dw as u32, dh as u32)
}

/// A shell helper's PNG as straight RGBA of at most `size` px.
pub(crate) fn png_rgba(png: &[u8], size: i32) -> Option<Rgba> {
    let mut r = png::Decoder::new(png).read_info().ok()?;
    let mut px = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut px).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight || info.width == 0 || info.height == 0 {
        return None;
    }
    Some(fit(&px, info.width as usize, info.height as usize, size.max(1) as usize))
}

/// `(pixels, w, h)` as an image source whose natural size is in points at `ratio` device pixels per point.
pub(crate) fn src(px: Rgba, ratio: f32) -> ImageSrc {
    let (p, w, h) = px;
    let r = ratio.max(0.01);
    ImageSrc::rgba(w, h, p).size(Size::new(Points(w as f32 / r), Points(h as f32 / r)))
}

/// The shell's picture of `path` at `size` device px (`shell::thumbnail`, through its queue of helper threads):
/// `Some(None)` when it has none, `None` when the queue dropped the request (ask again later).
pub(crate) async fn shell_thumb(path: String, size: i32, icon_only: bool) -> Option<Option<Vec<u8>>> {
    blocking(move || {
        let (tx, rx) = std::sync::mpsc::channel();
        crate::shell::shell_spawn(Box::new(move |dropped| {
            let _ = tx.send(if dropped { None } else { Some(crate::shell::thumbnail(&path, size, icon_only)) });
        }));
        rx.recv().ok().flatten()
    })
    .await
    .ok()
    .flatten()
}
