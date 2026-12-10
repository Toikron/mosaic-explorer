//! The colour themes, shared by both frontends while the UI moves to NSH (`docs/nsh-port.md`).
//! Colours are 0xRRGGBB.

#[derive(Clone, Copy, PartialEq)]
pub struct Theme {
    pub bg: u32,
    pub card: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    pub line: u32,
    pub hl: u32,
    pub row: u32,
    pub sel: u32,
    pub dark: bool,
}
#[allow(clippy::too_many_arguments)]
pub const fn th(bg: u32, card: u32, text: u32, muted: u32, accent: u32, line: u32, hl: u32, row: u32, sel: u32, dark: bool) -> Theme {
    Theme { bg, card, text, muted, accent, line, hl, row, sel, dark }
}
/// The themes the picker offers, dark ones then light ones: (settings key, name, palette). Each dark one is a
/// near-black tinted toward its accent, chrome (`card`) a step lighter; selection and hover are low tints of the
/// accent, so the content stands out rather than the chrome. The light ones are white or a faint tint of theirs.
/// Their accents come from the app icon's presets.
pub const THEMES: [(&str, &str, Theme); 16] = [
    ("dark", "Midnight", th(0x0f1216, 0x181c22, 0xe6e8eb, 0x8b93a0, 0x7aa2ff, 0x262b33, 0x1f2a44, 0x1c2129, 0x243257, true)),
    ("graphite", "Graphite", th(0x121315, 0x1b1c1f, 0xe7e8ea, 0x8e9299, 0xb4bccb, 0x2b2d31, 0x2a2c31, 0x202124, 0x373a41, true)),
    ("navy", "Navy", th(0x0a0f20, 0x111831, 0xe4ebfa, 0x8a97bd, 0x5b95ff, 0x1f2a4d, 0x182550, 0x141d3b, 0x1f3575, true)),
    ("ocean", "Ocean", th(0x071518, 0x0d2127, 0xdcf3f5, 0x7fa6ab, 0x3fd9e0, 0x18353d, 0x10343c, 0x102a30, 0x114a54, true)),
    ("forest", "Forest", th(0x09130f, 0x0f1f18, 0xdcf3e6, 0x7fa592, 0x3fe08a, 0x1b3328, 0x133325, 0x12291f, 0x164a31, true)),
    ("sunset", "Sunset", th(0x160b08, 0x21110c, 0xfbe6da, 0xb08f80, 0xff9a4a, 0x3a1f16, 0x3d1e12, 0x2b1610, 0x5c2a14, true)),
    ("rose", "Rose", th(0x140a11, 0x20101b, 0xfbe0ee, 0xb08aa0, 0xff7ab8, 0x3a1d31, 0x3c1631, 0x2a1323, 0x5c1d47, true)),
    ("amethyst", "Amethyst", th(0x0e0b1b, 0x17122b, 0xece4fa, 0x9a8fbd, 0xb07bff, 0x2b2148, 0x2b1e52, 0x1f1840, 0x3c2878, true)),
    ("light", "Daylight", th(0xffffff, 0xffffff, 0x1a1d21, 0x6b7280, 0x317dcf, 0xd6dae1, 0xe9f1fd, 0xf3f5f8, 0xd7e6fb, false)),
    ("fog", "Fog", th(0xf4f5f7, 0xfbfbfc, 0x1b1d21, 0x6a707a, 0x4f5868, 0xdcdfe4, 0xe7e9ed, 0xeceef1, 0xd8dce3, false)),
    ("mint", "Mint", th(0xf3faf6, 0xffffff, 0x14231c, 0x5f7a6c, 0x14996a, 0xd3e8dc, 0xdff4ea, 0xe9f5ef, 0xc6ecda, false)),
    ("lagoon", "Lagoon", th(0xf2f9fa, 0xffffff, 0x0f2226, 0x5b7a80, 0x138a96, 0xcfe5e8, 0xdcf1f3, 0xe8f4f5, 0xc4e8ec, false)),
    ("paper", "Paper", th(0xf8f5ef, 0xfffdf9, 0x2a251e, 0x7d7366, 0xb8640e, 0xe6dfd3, 0xf4e8d4, 0xf1ece3, 0xefd9b8, false)),
    ("sunrise", "Sunrise", th(0xfff6f1, 0xffffff, 0x2b1810, 0x8a6a5c, 0xe0541c, 0xf0dbd0, 0xfde7da, 0xfaefe8, 0xfad2bd, false)),
    ("blossom", "Blossom", th(0xfdf4f8, 0xffffff, 0x2a1020, 0x8a6478, 0xd6337f, 0xf0d9e4, 0xfbe0ee, 0xf8edf2, 0xf6cde0, false)),
    ("lavender", "Lavender", th(0xf7f5fd, 0xffffff, 0x1d1630, 0x6e6688, 0x7a4ae6, 0xe2ddf2, 0xece4fa, 0xf1eef9, 0xdccff7, false)),
];
impl Theme {
    pub fn by_name(name: &str) -> Theme {
        THEMES.iter().find(|t| t.0 == name).map_or(THEMES[0].2, |t| t.2) // "default" and unknown: Midnight
    }
    /// `self` blended `k` (0–1) of the way to `o`, colour by colour.
    pub fn mix(&self, o: &Theme, k: f64) -> Theme {
        let m = |a: u32, b: u32| {
            let ch = |s: u32| {
                let (x, y) = (((a >> s) & 0xff) as f64, ((b >> s) & 0xff) as f64);
                ((x + (y - x) * k).round() as u32) << s
            };
            ch(16) | ch(8) | ch(0)
        };
        th(m(self.bg, o.bg), m(self.card, o.card), m(self.text, o.text), m(self.muted, o.muted), m(self.accent, o.accent), m(self.line, o.line), m(self.hl, o.hl), m(self.row, o.row), m(self.sel, o.sel), if k < 0.5 { self.dark } else { o.dark })
    }
}
