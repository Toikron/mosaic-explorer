//! What the preview reads from a file (`native_preview.rs`: `folder_listing`, `capped`, `archive_listing`,
//! `load_text`, `load_office_text`, `load_gif`, `decode`, `clock`, `markdown`, `font_sample`, `pdf_pages`),
//! unchanged. Everything here blocks: the preview runs it off the engine (`blocking`, or a thread of its own).

pub(crate) const VIDEO: &[&str] = &["mp4", "m4v", "mkv", "webm", "avi", "wmv", "asf", "mov", "mpg", "mpeg", "m2ts", "mts", "3gp", "3g2"];
pub(crate) const AUDIO: &[&str] = &["mp3", "m4a", "aac", "wav", "flac", "wma", "ogg", "oga", "opus", "aif", "aiff", "amr", "ac3"];
pub(crate) const IMAGES: &[&str] = &["jpg", "jpeg", "jfif", "png", "bmp", "webp", "tif", "tiff", "ico", "heic", "heif", "avif", "jxr", "dds", "tga", "psd",
    "cr2", "cr3", "nef", "arw", "dng", "orf", "rw2", "raf", "srw", "pef"]; // camera RAW: the shell's codec (Raw Image Extension)
/// Shown as text even when Windows has a (white, plain) preview handler for them.
pub(crate) use crate::extract::{OFFICE, TEXTS};
/// Text past this is cut, so opening a huge log stays instant.
pub(crate) const TEXT_MAX: usize = 256 * 1024;
/// Folder and archive listings are cut after this many entries.
const LIST_MAX: usize = 2000;
pub(crate) const ARCHIVES: &[&str] = &["zip", "jar", "war", "apk", "vsix", "nupkg", "whl", "7z", "rar", "tar", "gz", "tgz", "bz2", "xz", "zst", "iso", "cab"];

/// A decoded GIF frame: straight RGBA, width, height, delay (ms).
pub(crate) type GifFrame = (Vec<u8>, u32, u32, u32);

/// One row of a folder's listing.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Entry {
    pub name: String,
    pub path: String,
    pub dir: bool,
    pub size: u64,
}

impl Entry {
    /// What the icon is cached under: one per folder/extension, except types whose icon is the file's own.
    pub fn key(&self) -> String {
        let ext = std::path::Path::new(&self.name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if self.dir {
            "\\dir".into()
        } else if matches!(ext.as_str(), "" | "exe" | "lnk" | "ico" | "url" | "scr" | "msi" | "cur" | "appx") {
            self.path.clone()
        } else {
            format!(".{ext}")
        }
    }
}

pub(crate) fn clock(s: f64) -> String {
    let s = s.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// Folders first, then files, each sorted by name (the first `LIST_MAX`).
pub(crate) fn folder_listing(path: &str) -> Option<Vec<Entry>> {
    let mut v: Vec<Entry> = std::fs::read_dir(path)
        .ok()?
        .flatten()
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let (dir, size) = e.metadata().map_or((false, 0), |m| (m.is_dir(), m.len()));
            Entry { path: e.path().to_string_lossy().into_owned(), name, dir, size }
        })
        .collect();
    v.sort_by_cached_key(|e| (!e.dir, crate::application::index::NameKey(e.name.to_lowercase())));
    v.truncate(LIST_MAX);
    Some(v)
}

/// The first `LIST_MAX` lines, then how many were left out ("(empty)" for none).
fn capped(lines: impl Iterator<Item = String>, total: usize, exact: bool) -> String {
    if total == 0 {
        return "(empty)".into();
    }
    let mut out: String = lines.take(LIST_MAX).map(|l| l + "\n").collect();
    if total > LIST_MAX {
        out.push_str(&if exact { format!("… and {} more\n", total - LIST_MAX) } else { "… and more\n".into() });
    }
    out
}

/// An archive's entries: zip files are read in-process, everything else (7z, rar, tar.*, iso, cab…) by the `tar`
/// that ships with Windows 10+, which reads them all. Names only, as stored.
pub(crate) fn archive_listing(path: &str, ext: &str) -> Option<String> {
    use std::io::BufRead;
    let mut names: Vec<String> = Vec::new();
    let (mut total, mut exact) = (0, true);
    if matches!(ext, "zip" | "jar" | "war" | "apk" | "vsix" | "nupkg" | "whl") {
        if let Ok(mut z) = std::fs::File::open(path).map_err(|_| ()).and_then(|f| zip::ZipArchive::new(f).map_err(|_| ())) {
            total = z.len();
            names = (0..z.len().min(LIST_MAX)).filter_map(|i| Some(z.by_index_raw(i).ok()?.name().ok()?.to_string())).collect();
        }
    }
    if names.is_empty() {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        let mut child = Command::new("tar").args(["-tf", path]).creation_flags(0x0800_0000).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
        for line in std::io::BufReader::new(child.stdout.take()?).lines().map_while(Result::ok) {
            total += 1;
            if names.len() < LIST_MAX {
                names.push(line);
            } else {
                exact = false; // ponytail: past the cap the count is only "more than"; reading a huge archive to the end isn't worth it
                break;
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    if names.is_empty() {
        return None;
    }
    let count = if exact { total.to_string() } else { format!("{}+", LIST_MAX) };
    Some(format!("{count} {}\n\n{}", if count == "1" { "entry" } else { "entries" }, capped(names.into_iter(), total, exact)))
}

/// A text file's first `TEXT_MAX` bytes, decoded, and whether it was cut; `None` when it can't be read, or (unless
/// `force`) doesn't look like text.
pub(crate) fn load_text(path: &str, force: bool) -> Option<(String, bool)> {
    use std::io::Read;
    let mut b = Vec::new();
    let f = std::fs::File::open(path).ok()?;
    if f.take(TEXT_MAX as u64 + 1).read_to_end(&mut b).is_err() || (!force && !crate::extract::looks_text(&b)) {
        return None;
    }
    let cut = b.len() > TEXT_MAX;
    b.truncate(TEXT_MAX);
    Some((crate::extract::decode_str(&b, cut), cut))
}

/// Plain text pulled out of an Office/OpenDocument zip, when Windows has no real preview handler for it registered
/// (no Office or LibreOffice installed): a rough read beats "no preview".
pub(crate) fn office_text(path: &str, ext: &str) -> Option<String> {
    crate::extract::office_text(path, ext)
}

/// Plays a GIF from a decoding thread that stays a few frames ahead (a bounded channel), looping by decoding the
/// file again: memory is a handful of frames whatever the length. Decoding every frame up front held 1.5 GB for a
/// 1800-frame 480x432 GIF and froze the window until it was done. `image` composites each frame per its disposal
/// method, so each is a full frame at the GIF's own size. The first frame (waited for up to 3 s) and the rest.
pub(crate) fn load_gif(path: &str) -> Option<(GifFrame, std::sync::mpsc::Receiver<GifFrame>)> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<GifFrame>(3);
    let path = path.to_string();
    std::thread::spawn(move || loop {
        let Ok(f) = std::fs::File::open(&path) else { return };
        let Ok(dec) = image::codecs::gif::GifDecoder::new(std::io::BufReader::new(f)) else { return };
        let mut n = 0;
        for fr in image::AnimationDecoder::into_frames(dec) {
            let Ok(fr) = fr else { break };
            let (num, den) = fr.delay().numer_denom_ms();
            // GIF delay is stored in centiseconds; 0 (and, by the convention every major browser follows, any value
            // under ~2 cs) means "as fast as the format allows" and is shown at a 10 fps default instead
            let ms = if den == 0 { 0 } else { num / den };
            let buf = fr.into_buffer();
            let (w, h) = (buf.width(), buf.height());
            if w == 0 || h == 0 {
                continue;
            }
            if tx.send((buf.into_raw(), w, h, if ms < 20 { 100 } else { ms })).is_err() {
                return; // preview moved on
            }
            n += 1;
        }
        if n <= 1 {
            return; // a still (or broken) GIF: nothing to loop
        }
    });
    let first = rx.recv_timeout(std::time::Duration::from_secs(3)).ok()?;
    Some((first, rx))
}

/// A PDF's pages past this aren't drawn (a note says how many there are).
pub(crate) const PDF_MAX: u32 = 50;
/// From the PDF thread: pages in the file (0: couldn't open it), page, its PNG (8-bit RGBA).
pub(crate) type Page = (u32, usize, Option<Vec<u8>>);

/// Draw a PDF's pages `width` px wide, one by one, on a thread of its own (Windows.Data.Pdf), from `first` on (then
/// the ones before it), each sent back; it stops once `stop` is set or the receiver is gone.
pub(crate) fn pdf_pages(path: String, width: u32, first: u32, stop: std::sync::Arc<std::sync::atomic::AtomicBool>) -> std::sync::mpsc::Receiver<Page> {
    use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
    use windows::Storage::Streams::{Buffer, DataReader, InMemoryRandomAccessStream, InputStreamOptions};
    let (tx, rx) = std::sync::mpsc::channel::<Page>();
    std::thread::spawn(move || {
        // SAFETY: COM for this thread of ours (WinRT's calls are made in it).
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
        let open = || -> windows::core::Result<PdfDocument> {
            let f = windows::Storage::StorageFile::GetFileFromPathAsync(&windows::core::HSTRING::from(path.as_str()))?.get()?;
            PdfDocument::LoadFromFileAsync(&f)?.get()
        };
        let Ok(doc) = open() else {
            let _ = tx.send((0, 0, None));
            return;
        };
        let n = doc.PageCount().unwrap_or(0);
        if n == 0 {
            let _ = tx.send((0, 0, None));
            return;
        }
        for i in (first..n.min(PDF_MAX)).chain(0..first.min(n)) {
            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            let draw = || -> windows::core::Result<Vec<u8>> {
                let o = PdfPageRenderOptions::new()?;
                o.SetDestinationWidth(width)?;
                let st = InMemoryRandomAccessStream::new()?;
                doc.GetPage(i)?.RenderWithOptionsToStreamAsync(&st, &o)?.get()?;
                let len = st.Size()? as u32;
                st.Seek(0)?;
                let buf = st.ReadAsync(&Buffer::Create(len)?, len, InputStreamOptions::None)?.get()?;
                let mut b = vec![0; buf.Length()? as usize];
                DataReader::FromBuffer(&buf)?.ReadBytes(&mut b)?;
                Ok(b)
            };
            if tx.send((n, i as usize, draw().ok().and_then(|b| rgba_png(&b)))).is_err() {
                return;
            }
        }
    });
    rx
}

/// `png` as 8-bit RGBA, which the pane's decoder takes (Windows may write a page as RGB).
pub(crate) fn rgba_png(png: &[u8]) -> Option<Vec<u8>> {
    let mut d = png::Decoder::new(png);
    d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = d.read_info().ok()?;
    let mut px = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut px).ok()?;
    if info.color_type == png::ColorType::Rgba && info.bit_depth == png::BitDepth::Eight {
        return Some(png.to_vec());
    }
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => px[..info.buffer_size()].to_vec(),
        png::ColorType::Rgb => px[..info.buffer_size()].chunks(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
        png::ColorType::Grayscale => px[..info.buffer_size()].iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => px[..info.buffer_size()].chunks(2).flat_map(|c| [c[0], c[0], c[0], c[1]]).collect(),
        _ => return None,
    };
    crate::infrastructure::icons::encode_png(&rgba, info.width, info.height)
}

/// A page's height per unit of width, from its PNG's header (A4 when it has none).
pub(crate) fn page_aspect(png: Option<&[u8]>) -> f32 {
    png.filter(|p| p.len() > 24).map_or(1.414, |p| {
        let be = |o: usize| u32::from_be_bytes([p[o], p[o + 1], p[o + 2], p[o + 3]]) as f32;
        be(20) / be(16).max(1.0)
    })
}

/// How a part of a formatted text looks (`Span`).
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Span {
    H(u8), // a heading, level 1–6
    Bold,
    Italic,
    Code,
    Strike,
    Link,
    Size(f32), // px
}

/// Markdown as text to show: its marks taken out, what they meant as spans (UTF-16 offsets into the text).
/// Headings, emphasis, code, links, lists, quotes and rules; HTML and tables are left as they are.
pub(crate) fn markdown(src: &str) -> (String, Vec<(u32, u32, Span)>) {
    let (mut out, mut spans, mut fence) = (String::new(), Vec::new(), false);
    for line in src.lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            fence = !fence;
            continue;
        }
        let at = n16(&out);
        let indent = &line[..line.len() - t.len()];
        let rule = t.replace(' ', "");
        if fence {
            out.push_str(line);
            spans.push((at, n16(&out) - at, Span::Code));
        } else if let Some((level, rest)) = heading(t) {
            inline(rest, &mut out, &mut spans);
            spans.push((at, n16(&out) - at, Span::H(level)));
        } else if rule.len() >= 3 && ['-', '*', '_'].iter().any(|&c| rule.chars().all(|r| r == c)) {
            out.push_str("────────────────────────");
        } else if let Some(q) = t.strip_prefix('>') {
            out.push_str("┃ ");
            let from = n16(&out);
            inline(q.trim_start(), &mut out, &mut spans);
            spans.push((from, n16(&out) - from, Span::Italic));
        } else if let Some(item) = ["- ", "* ", "+ "].iter().find_map(|m| t.strip_prefix(m)) {
            out.push_str(indent);
            let (mark, item) = match item {
                _ if item.starts_with("[ ] ") => ("☐ ", &item[4..]),
                _ if item.starts_with("[x] ") || item.starts_with("[X] ") => ("☑ ", &item[4..]),
                _ => ("• ", item),
            };
            out.push_str(mark);
            inline(item, &mut out, &mut spans);
        } else {
            inline(line, &mut out, &mut spans);
        }
        out.push('\n');
    }
    (out, spans)
}

fn n16(s: &str) -> u32 {
    s.encode_utf16().count() as u32
}

/// `## Title ##` → (2, "Title").
fn heading(t: &str) -> Option<(u8, &str)> {
    let level = t.bytes().take_while(|&c| c == b'#').count();
    let rest = t[level..].strip_prefix(' ').or_else(|| t[level..].is_empty().then_some(""))?;
    (1..=6).contains(&level).then(|| (level as u8, rest.trim().trim_end_matches('#').trim_end()))
}

/// A line's inline marks: `**bold**` `__bold__` `*italic*` `_italic_` `~~struck~~` `` `code` `` `[link](url)`
/// `![picture](src)`, `\` escapes; a mark with no closing one is plain text.
fn inline(s: &str, out: &mut String, spans: &mut Vec<(u32, u32, Span)>) {
    const MARKS: [(&str, Span); 6] = [("**", Span::Bold), ("__", Span::Bold), ("~~", Span::Strike), ("`", Span::Code), ("*", Span::Italic), ("_", Span::Italic)];
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        if c == '\\' {
            if let Some(e) = rest[1..].chars().next().filter(|e| e.is_ascii_punctuation()) {
                out.push(e);
                rest = &rest[1 + e.len_utf8()..];
                continue;
            }
        }
        let img = rest.starts_with("![");
        if let Some(r) = rest.strip_prefix(if img { "![" } else { "[" }) {
            if let Some((text, after)) = r.split_once("](").and_then(|(t, a)| Some((t, &a[a.find(')')? + 1..]))) {
                let at = n16(out);
                inline(text, out, spans);
                spans.push((at, n16(out) - at, if img { Span::Italic } else { Span::Link }));
                rest = after;
                continue;
            }
        }
        // a `_` inside a word (snake_case) isn't a mark
        let word = out.chars().last().is_some_and(|p| p.is_alphanumeric());
        let found = MARKS.iter().filter(|(m, _)| !(m.starts_with('_') && word)).find_map(|(m, sp)| {
            let r = rest.strip_prefix(m)?;
            let k = r.find(m).filter(|&k| k > 0 && !r.starts_with(' '))?;
            Some((*sp, &r[..k], &r[k + m.len()..]))
        });
        if let Some((sp, inner, after)) = found {
            let at = n16(out);
            if sp == Span::Code {
                out.push_str(inner);
            } else {
                inline(inner, out, spans);
            }
            spans.push((at, n16(out) - at, sp));
            rest = after;
            continue;
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
}

/// What a font is shown with: its name, the alphabet, digits, then a sentence at growing sizes.
pub(crate) fn font_sample(name: &str) -> (String, Vec<(u32, u32, Span)>) {
    let mut out = String::new();
    let mut spans = Vec::new();
    let mut line = |t: &str, px: f32| {
        let at = n16(&out);
        out.push_str(t);
        spans.push((at, n16(t), Span::Size(px)));
        out.push('\n');
    };
    line(name, 32.0);
    line("", 12.0);
    for t in ["ABCDEFGHIJKLMNOPQRSTUVWXYZ", "abcdefghijklmnopqrstuvwxyz", "0123456789 .,;:!?&@#%*()[]{}"] {
        line(t, 20.0);
    }
    line("", 12.0);
    for px in [12.0, 16.0, 24.0, 32.0, 48.0, 72.0] {
        line("The quick brown fox jumps over the lazy dog.", px);
    }
    (out, spans)
}

/// How a run of a formatted text looks: every span over it at once (the old text layout set each span's range on
/// the same layout, so they add up; a later size wins).
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub(crate) struct Look {
    pub heading: u8,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
    pub link: bool,
    pub size: Option<f32>,
}

/// `text` cut where its spans start and end, each run with how it looks (NSH texts take runs, not ranges).
pub(crate) fn runs(text: &str, spans: &[(u32, u32, Span)]) -> Vec<(String, Look)> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let n = units.len() as u32;
    let mut cuts: Vec<u32> = vec![0, n];
    for &(at, len, _) in spans {
        cuts.push(at.min(n));
        cuts.push((at + len).min(n));
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut out: Vec<(String, Look)> = Vec::new();
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        if a >= b {
            continue;
        }
        let mut look = Look::default();
        for &(at, len, sp) in spans {
            if at <= a && b <= at + len {
                match sp {
                    Span::H(l) => look.heading = l,
                    Span::Bold => look.bold = true,
                    Span::Italic => look.italic = true,
                    Span::Code => look.code = true,
                    Span::Strike => look.strike = true,
                    Span::Link => look.link = true,
                    Span::Size(px) => look.size = Some(px),
                }
            }
        }
        let s = String::from_utf16_lossy(&units[a as usize..b as usize]);
        match out.last_mut() {
            Some(last) if last.1 == look => last.0.push_str(&s),
            _ => out.push((s, look)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_reads_as_minutes_or_hours() {
        assert_eq!(clock(75.0), "1:15");
        assert_eq!(clock(3725.0), "1:02:05");
    }

    #[test]
    fn markdown_marks_become_spans() {
        let (t, s) = markdown("# Title #\n**bold** and `a*b` in snake_case_name\n- [x] done\n> said\n```\n*raw*\n```\n[link](http://x) \\*lit\\*");
        assert_eq!(t, "Title\nbold and a*b in snake_case_name\n☑ done\n┃ said\n*raw*\nlink *lit*\n");
        let at = |w: &str| t.encode_utf16().collect::<Vec<_>>().windows(w.len()).position(|x| String::from_utf16_lossy(x) == w).unwrap() as u32;
        assert!(s.contains(&(0, 5, Span::H(1))));
        assert!(s.contains(&(at("bold"), 4, Span::Bold)));
        assert!(s.contains(&(at("a*b"), 3, Span::Code)));
        assert!(s.contains(&(at("said"), 4, Span::Italic)));
        assert!(s.contains(&(at("*raw*"), 5, Span::Code)));
        assert!(s.contains(&(at("link"), 4, Span::Link)));
        assert_eq!(s.len(), 6); // nothing in snake_case_name, the code or the escapes
    }

    #[test]
    fn runs_cut_where_spans_start_and_end() {
        let (t, s) = markdown("# A **b**\nplain");
        let r = runs(&t, &s);
        let h = Look { heading: 1, ..Look::default() };
        assert_eq!(r, vec![("A ".to_string(), h), ("b".to_string(), Look { bold: true, ..h }), ("\nplain\n".to_string(), Look::default())]);
        assert_eq!(runs("é", &[]), vec![("é".to_string(), Look::default())]);
    }

    #[test]
    fn pages_come_out_rgba() {
        let rgb = {
            let mut out = Vec::new();
            let mut e = png::Encoder::new(&mut out, 1, 2);
            e.set_color(png::ColorType::Rgb);
            e.write_header().unwrap().write_image_data(&[1, 2, 3, 4, 5, 6]).unwrap();
            out
        };
        let png = rgba_png(&rgb).unwrap();
        assert_eq!(page_aspect(Some(&png)), 2.0);
        let (px, _, _) = super::super::preview_img::png_rgba(&png, 2).unwrap();
        assert_eq!(px, [1, 2, 3, 255, 4, 5, 6, 255]);
    }
}
