//! What the preview reads from a file (`native_preview.rs`: `folder_listing`, `capped`, `archive_listing`,
//! `load_text`, `load_office_text`, `load_gif`, `decode`, `clock`), unchanged. Everything here blocks: the preview
//! runs it off the engine (`blocking`).

pub(crate) const VIDEO: &[&str] = &["mp4", "m4v", "mkv", "webm", "avi", "wmv", "asf", "mov", "mpg", "mpeg", "m2ts", "mts", "3gp", "3g2"];
pub(crate) const AUDIO: &[&str] = &["mp3", "m4a", "aac", "wav", "flac", "wma", "ogg", "oga", "opus", "aif", "aiff", "amr", "ac3"];
pub(crate) const IMAGES: &[&str] = &["jpg", "jpeg", "jfif", "png", "bmp", "webp", "tif", "tiff", "ico", "heic", "heif", "avif", "jxr", "dds", "tga", "psd"];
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
            names = (0..z.len().min(LIST_MAX)).filter_map(|i| Some(z.by_index_raw(i).ok()?.name().to_string())).collect();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_reads_as_minutes_or_hours() {
        assert_eq!(clock(75.0), "1:15");
        assert_eq!(clock(3725.0), "1:02:05");
    }
}
