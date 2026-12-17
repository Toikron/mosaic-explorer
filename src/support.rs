//! Helpers the NSH window (`ui/`) and the one-shot commands share: settings and folder views on disk, folder kinds,
//! the exe copies with their own names and icons, icon pixels, number/date formatting, search-term highlighting,
//! folder change watching and the clipboard. The Save/Open dialog watcher is `support_save.rs`.

#[path = "support_save.rs"]
pub mod save;

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Globalization::{GetDateFormatEx, GetLocaleInfoEx, GetTimeFormatEx};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::shell;

/// The shortcut arrows View > Icons… offers (`Ui::link_arrow`): Windows 11's, a dark one, Windows 7's, a bare arrow, a round
/// badge, a box, a chain, a folded corner, macOS's, Windows 95's.
pub(crate) const ARROWS: [&[u8]; 10] = [
    include_bytes!("../icons/link-windows.png"),
    include_bytes!("../icons/link-dark.png"),
    include_bytes!("../icons/link-classic.png"),
    include_bytes!("../icons/link-arrow.png"),
    include_bytes!("../icons/link-badge.png"),
    include_bytes!("../icons/link-box.png"),
    include_bytes!("../icons/link-chain.png"),
    include_bytes!("../icons/link-corner.png"),
    include_bytes!("../icons/link-mac.png"),
    include_bytes!("../icons/link-win95.png"),
];
const MIN_SIZE: i32 = 32; // grid: smallest tile (CSS px)
const MAX_SIZE: i32 = 256; // and biggest: the shell's largest thumbnail
const ZOOM: f64 = 1.05; // tile size change per wheel notch or Ctrl +/−: smallest to biggest in ~43 steps

use crate::i18n::t;

/// The filter dropdown right of the search box, named and ordered like Everything's. A fn (not a
/// const) since the labels are resolved through `t()` against the active language at call time.
pub(crate) fn filters() -> [(&'static str, &'static str); 9] {
    [
        (t("filter.everything"), ""),
        (t("filter.audio"), "audio"),
        (t("filter.code"), "code"),
        (t("filter.compressed"), "archives"),
        (t("filter.document"), "documents"),
        (t("filter.executable"), "executables"),
        (t("filter.folder"), "folders"),
        (t("filter.image"), "images"),
        (t("filter.video"), "video"),
    ]
}
/// The list's columns: Name, Path, then the fixed-width ones.
pub(crate) const NCOL: usize = 8;
pub(crate) fn col_defs() -> [(&'static str, &'static str); NCOL] {
    [
        (t("col.name"), "name"),
        (t("col.path"), "path"),
        (t("col.size"), "size"),
        (t("col.type"), "type"),
        (t("col.modified"), "mtime"),
        (t("col.created"), "created"),
        (t("col.accessed"), "accessed"),
        (t("col.attributes"), "attributes"),
    ]
}
/// Columns' default widths: Name's share of what Name and Path have together, then Size, Type, Modified, Created,
/// Accessed, Attributes (CSS px).
pub(crate) const COLS_DEFAULT: (f64, [i32; NCOL - 2]) = (0.7539, [71, 76, 70, 70, 70, 60]);
/// Columns hidden at first (a bit each): Created, Accessed and Attributes, as in Explorer.
pub(crate) const COLS_OFF: u8 = 0b1110_0000;
/// The "cols" setting ("share,size,type,modified[,created,accessed,attributes]"); the defaults for what's missing,
/// all of them if it's garbled.
pub(crate) fn parse_cols(s: &str) -> (f64, [i32; NCOL - 2]) {
    let v: Vec<f64> = s.split(',').filter_map(|x| x.parse().ok()).collect();
    let (f, ws) = match v.split_first() {
        Some((&f, ws)) if (0.05..=0.95).contains(&f) && (ws.len() == 3 || ws.len() == NCOL - 2) && ws.iter().all(|x| (20.0..2000.0).contains(x)) => (f, ws),
        _ => return COLS_DEFAULT,
    };
    let mut out = COLS_DEFAULT.1;
    out.iter_mut().zip(ws).for_each(|(o, &w)| *o = w as i32);
    (f, out)
}
/// Column widths `w` with the edge between columns `k` and `j` (the next one shown) moved `d` px: k grows as j
/// shrinks, neither below `min`.
pub(crate) fn col_resize(mut w: [i32; NCOL], k: usize, j: usize, d: i32, min: i32) -> [i32; NCOL] {
    let d = d.clamp((min - w[k]).min(0), (w[j] - min).max(0));
    w[k] += d;
    w[j] -= d;
    w
}
/// A file's name without its extension, for View > File name extensions off: `report` for `report.pdf`;
/// `.gitignore` and `notes.` stay whole.
pub(crate) fn stem(name: &str) -> &str {
    match name.rfind('.') {
        Some(p) if p > 0 && p + 1 < name.len() => &name[..p],
        _ => name,
    }
}
/// A file's attributes as Explorer's Attributes column shows them: "RHSA" for read-only, hidden, system, archive…
pub(crate) fn attr_letters(a: u32) -> String {
    [(0x1, 'R'), (0x2, 'H'), (0x4, 'S'), (0x20, 'A'), (0x800, 'C'), (0x4000, 'E'), (0x400, 'L'), (0x1000, 'O')].iter().filter(|f| a & f.0 != 0).map(|f| f.1).collect()
}

/// What Group by can group by: these columns.
pub(crate) const GROUPS: [&str; 4] = ["name", "type", "size", "mtime"];

/// The group item `h` goes in, grouped by column `by`, as Explorer names them. Folders are a group of their own
/// (they're listed first) but by type, where they're "File folder" anyway.
pub(crate) fn group_label(by: &str, h: &crate::application::index::Hit) -> String {
    if h.is_dir && by != "type" {
        return t("group.folders").into();
    }
    match by {
        "type" => crate::type_cache(&crate::ext_of(&h.name), h.is_dir),
        // Explorer's size groups, by their ranges (its Tiny, Small… names left out)
        "size" => match h.size.max(0) as u64 {
            0 => "0 KB",
            n if n < 16 << 10 => "0 - 16 KB",
            n if n < 1 << 20 => "16 KB - 1 MB",
            n if n < 128 << 20 => "1 - 128 MB",
            n if n < 1 << 30 => "128 MB - 1 GB",
            n if n < 4 << 30 => "1 - 4 GB",
            _ => "> 4 GB",
        }
        .into(),
        "mtime" => t(date_group(h.modified, chrono::Local::now())).into(),
        _ => match h.name.chars().next().map(|c| c.to_ascii_uppercase()) {
            Some('A'..='H') => "A - H".into(),
            Some('I'..='P') => "I - P".into(),
            Some('Q'..='Z') => "Q - Z".into(),
            Some('0'..='9') => "0 - 9".into(),
            _ => "#".into(),
        },
    }
}
/// The date group (a key) a time `ms` falls in, seen from `now`: today, yesterday, this week…
pub(crate) fn date_group(ms: i64, now: chrono::DateTime<chrono::Local>) -> &'static str {
    use chrono::Datelike;
    let Some(d) = chrono::DateTime::from_timestamp_millis(ms).filter(|_| ms > 0).map(|t| t.with_timezone(&chrono::Local).date_naive()) else { return "group.older" };
    let today = now.date_naive();
    let monday = |d: chrono::NaiveDate| d - chrono::Days::new(d.weekday().num_days_from_monday() as u64);
    let month = |d: chrono::NaiveDate| (d.year(), d.month());
    let last_month = if today.month() == 1 { (today.year() - 1, 12) } else { (today.year(), today.month() - 1) };
    if d >= today {
        "help.today"
    } else if d == today - chrono::Days::new(1) {
        "help.yesterday"
    } else if d >= monday(today) {
        "help.this_week"
    } else if d >= monday(today) - chrono::Days::new(7) {
        "help.last_week"
    } else if month(d) == month(today) {
        "help.this_month"
    } else if month(d) == last_month {
        "help.last_month"
    } else if d.year() == today.year() {
        "help.this_year"
    } else if d.year() == today.year() - 1 {
        "help.last_year"
    } else {
        "group.older"
    }
}
/// Row `d` of a list with headings on rows `heads` as the result's own index: `Ok(i)` an item, `Err(k)` heading `k`.
pub(crate) fn back(heads: &[usize], d: usize) -> Result<usize, usize> {
    let k = heads.partition_point(|&h| h <= d);
    if k > 0 && heads[k - 1] == d {
        Err(k - 1)
    } else {
        Ok(d - k)
    }
}
/// The result's items in rows `a..=b` (headings left out), as a range of its own indices.
pub(crate) fn back_range(heads: &[usize], a: usize, b: usize) -> Option<(usize, usize)> {
    let lo = a - heads.partition_point(|&h| h < a);
    let hi = (b + 1).checked_sub(heads.partition_point(|&h| h <= b))?.checked_sub(1)?;
    (lo <= hi).then_some((lo, hi))
}
/// The new names of `paths` renamed together to `name` (a selection renamed at once: `name (1)`, `name (2)`… in
/// list order from the one typed over, each keeping its own extension, as Explorer does), skipping names `taken`
/// says are in use.
pub(crate) fn numbered(name: &str, paths: &[String], taken: impl Fn(&str) -> bool) -> Vec<String> {
    let path = std::path::Path::new;
    let ext = |p: &str| if path(p).is_dir() { String::new() } else { path(p).extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default() };
    // the typed name with the first one's extension still on: the base is without it
    let first = ext(&paths[0]);
    let base = name.strip_suffix(first.as_str()).filter(|b| !first.is_empty() && !b.is_empty()).unwrap_or(name);
    let mut n = 1;
    paths
        .iter()
        .map(|p| loop {
            let to = path(p).with_file_name(format!("{base} ({n}){}", ext(p))).to_string_lossy().into_owned();
            n += 1;
            if !taken(&to) || to.eq_ignore_ascii_case(p) {
                break to;
            }
        })
        .collect()
}
/// A shortcut in `dest` to each of `files`, named "x - Shortcut" (a free name, as Explorer picks one: saving over a
/// shortcut already there would lose it, and undo would then delete it). The ones made.
pub(crate) fn make_links(files: &[String], dest: &str) -> Vec<String> {
    files
        .iter()
        .filter_map(|f| {
            let name = std::path::Path::new(f).file_stem()?.to_string_lossy().into_owned();
            let base = format!("{}\\{name} - Shortcut", dest.trim_end_matches('\\'));
            let lnk = (1..).map(|i| if i == 1 { format!("{base}.lnk") } else { format!("{base} ({i}).lnk") }).find(|l| !std::path::Path::new(l).exists())?;
            shell::make_link(f, &lnk).then_some(lnk)
        })
        .collect()
}
/// The classic File/Edit/View/Search/Tools/Help strip above the tab row, like a conventional desktop app's.
pub(crate) fn menu_bar_labels() -> [&'static str; 7] {
    [t("menubar.file"), t("menubar.edit"), t("menubar.view"), t("menubar.tabs"), t("menubar.search"), t("menubar.tools"), t("menubar.help")]
}

pub(crate) fn settings_path() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Mosaic").join("native.json")
}
/// Each folder's own view and sort, as last set there. In `views.txt`
/// beside the settings, the 1000 set last; read once, written only after a change.
/// A folder's own view: grid, tile size, sorted by, descending; and when it was set.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct FolderView {
    pub(crate) grid: bool,
    pub(crate) size: i32,
    pub(crate) sort: String,
    pub(crate) desc: bool,
    pub(crate) n: u64, // when set: seconds since 1970, to weigh against Explorer's own
}
pub(crate) type Views = HashMap<String, FolderView>; // by lowercased path
static FOLDER_VIEWS: std::sync::Mutex<Option<(Views, bool)>> = std::sync::Mutex::new(None); // … and changed since written
pub(crate) const MAX_VIEWS: usize = 1000;

fn views_path() -> std::path::PathBuf {
    settings_path().with_file_name("views.txt")
}
fn parse_views(s: &str) -> Views {
    s.lines()
        .filter_map(|l| {
            let mut it = l.splitn(6, '\t');
            let (v, size, sort, dir) = (it.next()?, it.next()?.parse().ok()?, it.next()?, it.next()?);
            let (n, p) = (it.next()?.parse().ok()?, it.next()?);
            Some((p.to_string(), FolderView { grid: v == "grid", size, sort: sort.into(), desc: dir == "desc", n }))
        })
        .collect()
}
pub(crate) fn folder_views<R>(f: impl FnOnce(&mut Views, &mut bool) -> R) -> R {
    let mut g = FOLDER_VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    let (m, dirty) = g.get_or_insert_with(|| (parse_views(&std::fs::read_to_string(views_path()).unwrap_or_default()), false));
    f(m, dirty)
}
pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}
fn places() -> &'static crate::shellbags::Places {
    static PLACES: std::sync::OnceLock<crate::shellbags::Places> = std::sync::OnceLock::new();
    PLACES.get_or_init(crate::shellbags::places)
}
/// Explorer's view of `dir`, if it has one, as a folder's view.
pub(crate) fn bag_view(dir: &str) -> Option<FolderView> {
    let at = places();
    let b = crate::shellbags::read(crate::shellbags::BASE, dir, at)?;
    let (sort, desc) = b.sort.unwrap_or(("name", false));
    Some(FolderView { grid: b.grid, size: if b.grid { crate::shellbags::tile_of(b.icon) } else { 0 }, sort: sort.into(), desc, n: b.when })
}
/// The folders whose view Explorer is to be told, with their folder type: at the next write.
pub(crate) static BAGS_DUE: std::sync::Mutex<Vec<(String, &'static str, FolderView)>> = std::sync::Mutex::new(Vec::new());
/// Explorer told each view set since: into the bags it keeps; a folder it never kept, by a helper (the shell parses its path).
pub(crate) fn write_bags() {
    let at = places();
    for (dir, kind, v) in std::mem::take(&mut *BAGS_DUE.lock().unwrap_or_else(|e| e.into_inner())) {
        let set = crate::shellbags::Set { grid: v.grid, icon: if v.grid { crate::shellbags::icon_of(v.size) } else { 16 }, sort: v.sort, desc: v.desc, kind: kind.into() };
        if !crate::shellbags::update(crate::shellbags::BASE, &dir, at, &set) {
            if let Ok(exe) = std::env::current_exe() {
                use std::os::windows::process::CommandExt;
                let (g, i, d) = (if set.grid { "grid" } else { "list" }, set.icon.to_string(), if set.desc { "desc" } else { "asc" });
                let _ = std::process::Command::new(exe).args(["--bag-write", g, &i, &set.sort, d, kind, &dir]).creation_flags(0x0800_0000).spawn();
            }
        }
    }
}
pub(crate) fn write_views() {
    folder_views(|m, dirty| {
        if std::mem::take(dirty) {
            let mut v: Vec<_> = m.iter().collect();
            v.sort_by_key(|e| e.1.n);
            let s: String = v
                .iter()
                .map(|(p, f)| format!("{}\t{}\t{}\t{}\t{}\t{p}\n", if f.grid { "grid" } else { "list" }, f.size, f.sort, if f.desc { "desc" } else { "asc" }, f.n))
                .collect();
            if crate::write_safe(views_path(), s).is_err() {
                *dirty = true; // tried again next time
            }
        }
    });
}

fn legacy_settings_path() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Mosaic").join("native.txt")
}
pub(crate) fn load_settings() -> HashMap<String, String> {
    if let Ok(s) = std::fs::read_to_string(settings_path()) {
        if let Ok(m) = serde_json::from_str(&s) {
            return m;
        }
        // unreadable: kept aside (the next save would write over it with the defaults)
        let mut bad = settings_path().into_os_string();
        bad.push(".bad");
        let _ = std::fs::copy(settings_path(), bad);
    }
    std::fs::read_to_string(legacy_settings_path()).unwrap_or_default().lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}
fn wz(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
fn lc(c: u16) -> u16 {
    if c < 128 {
        (c as u8).to_ascii_lowercase() as u16
    } else {
        char::from_u32(c as u32).and_then(|ch| ch.to_lowercase().next()).filter(|l| (*l as u32) < 0x10000).map_or(c, |l| l as u16)
    }
}

/// The lists Mosaic makes itself rather than reading a folder: (search, name's key, Explorer's own place for it).
const LISTS: [(&str, &str, &str); 6] = [
    ("home:", "side.home", "shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}"),
    ("recent:", "side.recent_files", "shell:recent"),
    ("recent-dirs:", "side.recent_folders", "shell:::{22877a6d-37a1-461a-91b0-dbda5aaebc99}"),
    ("pc:", "side.this_pc", "shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
    ("net:", "side.network", "shell:::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}"),
    ("linux:", "side.linux", "shell:::{B2B4A4D1-2754-4140-A2EB-9A76D9D7CDC6}"),
];
pub(crate) fn list_of(q: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    LISTS.iter().find(|l| l.0 == q.trim())
}

/// What a tab is called: the folder it lists (and any words narrowing it), All, Home, or its search.
pub(crate) fn place_name(q: &str) -> String {
    let q = q.trim();
    match q {
        "" => return t("side.all").into(),
        _ => {}
    }
    if let Some(l) = list_of(q) {
        return t(l.1).into();
    }
    let Some(d) = listed_dir(q) else { return q.into() };
    // a share's top (`\\wsl.localhost\Ubuntu`) has no file name to Rust: its last part, as for any folder
    let name = std::path::Path::new(&d).file_name().map_or_else(|| d.trim_end_matches('\\').rsplit('\\').next().unwrap_or(&d).to_string(), |n| n.to_string_lossy().into_owned());
    match q.splitn(3, '"').nth(2).map(str::trim).filter(|r| !r.is_empty()) {
        Some(rest) => format!("{name} › {rest}"),
        None => name,
    }
}

// ---- window identity: the two UIs get their own name, icon and taskbar button ---------------------------------
macro_rules! icon_set {
    ($dir:literal, $n:literal) => {
        [
            (16, &include_bytes!(concat!($dir, $n, "-16.png"))[..]),
            (20, include_bytes!(concat!($dir, $n, "-20.png"))),
            (24, include_bytes!(concat!($dir, $n, "-24.png"))),
            (32, include_bytes!(concat!($dir, $n, "-32.png"))),
            (40, include_bytes!(concat!($dir, $n, "-40.png"))),
            (48, include_bytes!(concat!($dir, $n, "-48.png"))),
            (64, include_bytes!(concat!($dir, $n, "-64.png"))),
            (256, include_bytes!(concat!($dir, $n, "-256.png"))),
        ]
    };
}

/// Separate taskbar group for this process (both UIs are the same exe). Call before any window exists.
pub fn app_id(id: &str) {
    unsafe { windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(wz(id).as_ptr()) };
}

/// The installer's icon presets (icons/presets-src/*.svg, rendered by tools/gen-presets.ps1), picked per process type.
macro_rules! presets {
    ($($n:literal),*) => {
        fn preset_set(name: &str) -> Option<[(i32, &'static [u8]); 8]> {
            match name {
                $($n => Some(icon_set!("../icons/presets/", $n)),)*
                _ => None,
            }
        }
    };
}
presets!(
    "crimson",
    "crimson-bis",
    "gold",
    "gold-bis",
    "graphite",
    "graphite-bis",
    "green",
    "green-bis",
    "light",
    "light-bis",
    "mint",
    "mint-bis",
    "navy",
    "navy-bis",
    "ocean",
    "ocean-bis",
    "purple",
    "purple-bis",
    "rose",
    "rose-bis",
    "sunset",
    "sunset-bis"
);

/// `mosaic.exe`: this exe with its own name and icon. Started without arguments it opens the window. A dev build
/// (cargo's `mosaic-wrapper.exe`) makes or refreshes it beside itself on start.
pub fn native_exe() -> std::io::Result<std::path::PathBuf> {
    stamped_helper("mosaic.exe", "Mosaic", default_set("main"))
}

/// Copy `src` to `out` with `name` as its description and its own icons (via a temp file, so a failed update
/// never leaves a half-written exe).
pub fn stamp(src: &std::path::Path, out: &std::path::Path, name: &str, set: [(i32, &[u8]); 8]) -> std::io::Result<()> {
    use windows_sys::Win32::System::LibraryLoader::*;
    let me = src;
    let tmp = out.with_extension("exe.tmp");
    std::fs::copy(me, &tmp)?;
    let err = || std::io::Error::last_os_error();
    unsafe {
        // our manifest (common controls v6, asInvoker, long paths, segment heap) in place of any the linker added;
        // version and icons are replaced too
        let h = windows_sys::Win32::System::LibraryLoader::BeginUpdateResourceW(wz(&tmp.to_string_lossy()).as_ptr(), 1);
        if h.is_null() {
            return Err(err());
        }
        let put = |ty: u16, id: u16, data: &[u8]| UpdateResourceW(h, ty as _, id as _, 0, data.as_ptr() as _, data.len() as u32);
        put(24, 1, include_bytes!("../mosaic.manifest")); // RT_MANIFEST #1
        put(16, 1, &version_info(name)); // RT_VERSION
        let mut group = vec![0u8, 0, 1, 0, set.len() as u8, 0]; // GRPICONDIR: reserved, type 1 (icon), count
        for (k, (s, png)) in set.iter().enumerate() {
            put(3, k as u16 + 1, png); // RT_ICON (PNG-compressed, Vista+)
            group.extend_from_slice(&[(*s % 256) as u8, (*s % 256) as u8, 0, 0, 1, 0, 32, 0]);
            group.extend_from_slice(&(png.len() as u32).to_le_bytes());
            group.extend_from_slice(&(k as u16 + 1).to_le_bytes());
        }
        put(14, 32512, &group); // RT_GROUP_ICON: the id the window class loads
        if EndUpdateResourceW(h, 0) == 0 {
            return Err(err());
        }
    }
    std::fs::rename(&tmp, out) // fails while `out` is running: the caller retries or refreshes later
}

/// `--dist <dir> [role=preset ...]`: the named, iconed exes an installer ships, with the icon chosen for each process
/// type (roles main / index / content / thumbs; anything else or unnamed = its default icon). The choices are kept in
/// `<dir>\icons.txt` for the service's `mosaic-index.exe`, which is made later, at service install.
/// The preset each process type wears unless another is chosen (the installer preselects the same ones).
fn default_set(role: &str) -> [(i32, &'static [u8]); 8] {
    let name = match role {
        "main" => "light-bis",
        "index" => "sunset-bis",
        "content" => "purple-bis",
        _ => "green-bis",
    };
    preset_set(name).expect("built-in preset")
}

pub fn dist(dir: &std::path::Path, choice: &[(String, String)]) -> std::io::Result<()> {
    let me = std::env::current_exe()?;
    std::fs::create_dir_all(dir)?;
    let pick = |role: &str, default: [(i32, &'static [u8]); 8]| choice.iter().find(|(r, _)| r == role).and_then(|(_, n)| preset_set(n)).unwrap_or(default);
    // helpers last: an exe older than its helpers is never "refreshed" at run time (a read-only Program Files can't)
    stamp(&me, &dir.join("mosaic.exe"), "Mosaic", pick("main", default_set("main")))?;
    stamp(&me, &dir.join("mosaic-content.exe"), "Mosaic Content Index", pick("content", default_set("content")))?;
    stamp(&me, &dir.join("mosaic-thumbs.exe"), "Mosaic Thumbnails", pick("thumbs", default_set("thumbs")))?;
    stamp(&me, &dir.join("mosaic-dialogs.exe"), "Mosaic Save Window", pick("thumbs", default_set("thumbs")))?;
    std::fs::write(dir.join("icons.txt"), choice.iter().map(|(r, n)| format!("{r}={n}
")).collect::<String>())
}

/// The service exe's icons: the preset chosen for `index` in `<dir>\icons.txt`, else the default.
pub fn index_icons(dir: &std::path::Path) -> [(i32, &'static [u8]); 8] {
    let txt = std::fs::read_to_string(dir.join("icons.txt")).unwrap_or_default();
    txt.lines().find_map(|l| l.strip_prefix("index=")).and_then(|n| preset_set(n.trim())).unwrap_or(default_set("index"))
}

/// `mosaic-content.exe`: the `--extract` IFilter helper, stamped with its own name and icon so a
/// burst of short-lived extraction subprocesses reads as "Mosaic Content Index" in Task Manager
/// instead of flickering under whatever launched it.
pub fn content_exe() -> std::io::Result<std::path::PathBuf> {
    stamped_helper("mosaic-content.exe", "Mosaic Content Index", default_set("content"))
}

/// `mosaic-dialogs.exe`: the `--dialogs` watcher that puts Mosaic in place of Firefox's Save window (native_save.rs).
pub fn dialogs_exe() -> std::io::Result<std::path::PathBuf> {
    stamped_helper("mosaic-dialogs.exe", "Mosaic Save Window", default_set("thumbs"))
}

/// `mosaic-thumbs.exe`: the `--shell-helper` thumbnail/icon workers (up to 4, one per worker
/// thread), stamped so they read as "Mosaic Thumbnails" instead of duplicating the GUI's name.
pub fn thumbs_exe() -> std::io::Result<std::path::PathBuf> {
    stamped_helper("mosaic-thumbs.exe", "Mosaic Thumbnails", default_set("thumbs"))
}

fn stamped_helper(file_name: &str, name: &str, set: [(i32, &[u8]); 8]) -> std::io::Result<std::path::PathBuf> {
    let me = std::env::current_exe()?;
    let out = me.with_file_name(file_name);
    let newer = |a: &std::path::Path, b: &std::path::Path| -> bool {
        let t = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        t(a).zip(t(b)).is_none_or(|(a, b)| a > b)
    };
    if !out.exists() || newer(&me, &out) {
        stamp(&me, &out, name, set)?;
    }
    Ok(out)
}

/// A VS_VERSIONINFO resource: Task Manager and Explorer show `FileDescription`.
fn version_info(name: &str) -> Vec<u8> {
    fn node(key: &str, value: &[u8], value_len: u16, text: bool, children: &[u8]) -> Vec<u8> {
        let mut b = vec![0u8; 2];
        b.extend_from_slice(&value_len.to_le_bytes());
        b.extend_from_slice(&(text as u16).to_le_bytes());
        b.extend(wz(key).iter().flat_map(|c| c.to_le_bytes()));
        let pad = |b: &mut Vec<u8>| b.resize(b.len().next_multiple_of(4), 0);
        pad(&mut b);
        b.extend_from_slice(value);
        if !children.is_empty() {
            pad(&mut b);
            b.extend_from_slice(children);
        }
        let n = b.len() as u16;
        b[..2].copy_from_slice(&n.to_le_bytes());
        pad(&mut b);
        b
    }
    let s = |k: &str, v: &str| {
        let v = wz(v);
        node(k, &v.iter().flat_map(|c| c.to_le_bytes()).collect::<Vec<_>>(), v.len() as u16, true, &[])
    };
    let v = env!("CARGO_PKG_VERSION");
    let strings: Vec<u8> = [s("CompanyName", "mosaic"), s("FileDescription", name), s("FileVersion", v), s("ProductName", name), s("ProductVersion", v)].concat();
    let table = node("000004b0", &[], 0, true, &strings);
    let sfi = node("StringFileInfo", &[], 0, true, &table);
    let vfi = node("VarFileInfo", &[], 0, true, &node("Translation", &[0, 0, 0xb0, 0x04], 4, false, &[]));
    let (maj, min, pat) = (env!("CARGO_PKG_VERSION_MAJOR").parse::<u32>().unwrap(), env!("CARGO_PKG_VERSION_MINOR").parse::<u32>().unwrap(), env!("CARGO_PKG_VERSION_PATCH").parse::<u32>().unwrap());
    let fixed: Vec<u8> = [0xFEEF04BD, 0x0001_0000, maj << 16 | min, pat << 16, maj << 16 | min, pat << 16, 0x3f, 0, 0x40004, 1, 0, 0, 0].iter().flat_map(|x: &u32| x.to_le_bytes()).collect();
    node("VS_VERSION_INFO", &fixed, fixed.len() as u16, false, &[sfi, vfi].concat())
}

/// RGBA (straight alpha) → premultiplied BGRA, box-filtered down to at most `size` px on the longer side.
pub(crate) fn pixels(px: &[u8], sw: usize, sh: usize, size: usize) -> (Vec<u8>, i32, i32) {
    let m = sw.max(sh).max(1);
    let (dw, dh) = if m > size { ((sw * size / m).max(1), (sh * size / m).max(1)) } else { (sw, sh) };
    if (dw, dh) == (sw, sh) {
        // no resize (GIF frames, small icons): only premultiply and swap to BGRA
        let mut out = vec![0u8; sw * sh * 4];
        for (o, p) in out.chunks_exact_mut(4).zip(px.chunks_exact(4)) {
            let a = p[3] as u32;
            o.copy_from_slice(&[(p[2] as u32 * a / 255) as u8, (p[1] as u32 * a / 255) as u8, (p[0] as u32 * a / 255) as u8, p[3]]);
        }
        return (out, sw as i32, sh as i32);
    }
    // area-weighted (every source pixel counts by the fraction of it inside the destination pixel), alpha
    // premultiplied, done as two separable passes in f32: no integer-rounded footprints, so no staircasing
    let axis = |n: usize, d: usize| -> Vec<Vec<(usize, f32)>> {
        (0..d)
            .map(|i| {
                let (a, b) = (i as f32 * n as f32 / d as f32, (i + 1) as f32 * n as f32 / d as f32);
                (a.floor() as usize..(b.ceil() as usize).min(n)).map(|k| (k, ((k + 1) as f32).min(b) - (k as f32).max(a))).filter(|w| w.1 > 0.0).collect()
            })
            .collect()
    };
    let (wx, wy) = (axis(sw, dw), axis(sh, dh));
    let mut mid = vec![0f32; dw * sh * 4]; // horizontal pass: dw x sh, premultiplied RGBA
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
            let o = (y * dw + x) * 4;
            out[o] = (acc[2] / wsum + 0.5) as u8; // B
            out[o + 1] = (acc[1] / wsum + 0.5) as u8; // G
            out[o + 2] = (acc[0] / wsum + 0.5) as u8; // R
            out[o + 3] = (acc[3] / wsum + 0.5) as u8;
        }
    }
    (out, dw as i32, dh as i32)
}

/// Premultiplied BGRA pixels, width, height.
pub(crate) type Px = (Vec<u8>, i32, i32);

/// A thumbnail key for View > Icons… Both: this, then the folder's path.
pub(crate) const BOTH: &str = "\0both:";

/// The file directly in `dir` of `kind` (see [`crate::kind_of`]) that Windows previews on the folder: the last
/// modified, the first by name among those modified at once.
pub(crate) fn newest_of_kind(dir: &str, kind: u8) -> Option<std::path::PathBuf> {
    let (_, _, name) = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| e.metadata().ok().filter(|m| m.is_file()).map(|m| (m.modified().ok(), e.file_name().to_string_lossy().into_owned())))
        .filter(|(_, n)| crate::kind_of(n) == kind)
        .map(|(t, n)| (t, std::cmp::Reverse(n.to_lowercase()), n))
        .max()?;
    Some(std::path::Path::new(dir).join(name))
}

/// View > Icons… Both: the kind's Windows folder (Videos purple, Pictures blue...) holding a preview of a file
/// inside, laid out as Windows lays out a plain folder holding pictures (measured at 256 px): the front panel moved
/// down 66/256 with its tab shape, the preview cropped to fill the folder's width less 7/224 a side, its top just
/// under the back's top edge. The kind's symbol is kept, shrunk onto the shorter front. Colours are read off `folder`
/// itself, so whatever Windows' icons look like. `folder` is premultiplied BGRA; `inner` the preview's PNG, `icon`
/// when it is the file's icon (no preview). None when `folder` doesn't look like a folder.
pub(crate) fn fold_in(folder: &Px, inner: &[u8], icon: bool) -> Option<Px> {
    let (src, w, h) = (&folder.0, folder.1 as usize, folder.2 as usize);
    if w < 16 || h < 16 {
        return None;
    }
    let at = |x: usize, y: usize| -> [f32; 4] {
        let i = (y.min(h - 1) * w + x.min(w - 1)) * 4;
        [src[i] as f32, src[i + 1] as f32, src[i + 2] as f32, src[i + 3] as f32]
    };
    let un = |c: [f32; 4]| if c[3] > 0.0 { [c[0] * 255.0 / c[3], c[1] * 255.0 / c[3], c[2] * 255.0 / c[3], 255.0] } else { c };
    let dist = |a: [f32; 4], b: [f32; 4]| (0..3).map(|k| (a[k] - b[k]).abs()).sum::<f32>();
    // the folder: its sides across its body, its bottom down its middle
    let row = h * 6 / 10;
    let left = (0..w).find(|&x| at(x, row)[3] > 128.0)?;
    let right = (0..w).rev().find(|&x| at(x, row)[3] > 128.0)? + 1;
    let bottom = (0..h).rev().find(|&y| at(w / 2, y)[3] > 128.0)? + 1;
    // each column's front edge: the first step in colour down from the folder's top (the tab's dip included, below
    // the rest); the outline's half-covered columns and the back's rounded corner take their neighbour's
    let edge_at = |x: usize| {
        let top = (0..bottom).find(|&y| at(x, y)[3] > 200.0)?;
        (top + 1..bottom).find(|&y| at(x, y)[3] > 200.0 && dist(at(x, y), at(x, y - 1)) > 40.0)
    };
    let mid = edge_at(w * 7 / 10)?;
    let found: Vec<Option<usize>> = (0..w).map(|x| edge_at(x).filter(|&e| e + h / 128 >= mid && e < mid + h / 8)).collect();
    let mut last = found.iter().flatten().next().copied()?;
    let edge: Vec<usize> = found.iter().map(|e| { last = e.unwrap_or(last); last }).collect();
    let d = h * 66 / 256; // how far down Windows moves the front
    let band = (h * 8 / 256).max(1); // the front's top edge (clear of the symbol): moved as it is
    let rim = bottom - (h / 90).max(1); // the folder's bottom rim: kept as it is
    if mid + d + 3 * band >= rim {
        return None;
    }
    let mut out = src.clone();
    let put = |out: &mut [u8], x: usize, y: usize, c: [f32; 4], a: f32| {
        // premultiplied `c` over the pixel, at coverage `a`
        let i = (y * w + x) * 4;
        let k = 1.0 - c[3] / 255.0 * a;
        for j in 0..4 {
            out[i + j] = (c[j] * a + out[i + j] as f32 * k).round().clamp(0.0, 255.0) as u8;
        }
    };
    // the back, where the front was: each column the back's colour just above its edge, inside the outline (the
    // back is narrower than the front: its last column's colour on out, as Windows draws it)
    let mut last = [0f32; 4];
    let back: Vec<[f32; 4]> = (0..w)
        .map(|x| {
            let c = at(x, edge[x].saturating_sub(band / 2 + 1));
            if c[3] > 250.0 || last[3] == 0.0 {
                last = un(c);
            }
            last
        })
        .collect();
    let first = back.iter().position(|c| c[3] > 0.0).unwrap_or(0);
    let back = |x: usize| back[x.max(first)];
    for x in left..right {
        let c = back(x);
        for y in edge[x].saturating_sub(3)..(edge[x] + d + band).min(rim) {
            let i = (y * w + x) * 4;
            let a = src[i + 3] as f32 / 255.0;
            for j in 0..4 {
                out[i + j] = (c[j] * a).round() as u8;
            }
        }
    }
    // the preview, cropped to fill its card (centred), down under the front; one with see-through parts (an icon,
    // a logo) whole on a white card instead, in the card's open part
    let inset = ((right - left) * 7 / 224).max(1);
    let (x0, y0) = (left + inset, mid + (h / 64).max(1));
    let (cw, ch) = (right - left - 2 * inset, edge[left..right].iter().max()? + d + band - y0);
    // (as Windows: a picture with see-through parts, or an icon, on a pale card, the back's colour lightened; an icon
    // at half the folder's size, centred, its top 4/256 under the card's)
    let pic = png_pixels(inner, if icon { (h / 2) as i32 } else { i32::MAX })?;
    let pale = icon || pic.0.chunks_exact(4).filter(|p| p[3] < 250).count() * 50 > pic.0.len() / 4; // over 2% see-through
    // a picture fills the box Windows crops to: the card down to 13/256 above the folder's bottom (more than shows)
    let bh = (bottom - h * 13 / 256).saturating_sub(y0).max(ch) as f32;
    let fill = (cw as f32 / pic.1 as f32).max(bh / pic.2 as f32);
    let pic = if !icon && fill < 1.0 { png_pixels(inner, (pic.1.max(pic.2) as f32 * fill).ceil() as i32)? } else { pic };
    let (pw, ph) = (pic.1 as usize, pic.2 as usize);
    let k = if icon { 1.0 } else { (cw as f32 / pw as f32).max(bh / ph as f32) };
    let (ox, oy) = if icon {
        (((pw as f32 - cw as f32) / 2.0).floor(), -((h * 4 / 256) as f32))
    } else {
        ((pw as f32 * k - cw as f32) / 2.0, (ph as f32 * k - bh) / 2.0)
    };
    let sample = |sx: f32, sy: f32| -> [f32; 4] {
        // bilinear, premultiplied
        if sx < 0.0 || sy < 0.0 || sx >= pw as f32 || sy >= ph as f32 {
            return [0.0; 4]; // beside an icon
        }
        let (sx, sy) = ((sx - 0.5).clamp(0.0, (pw - 1) as f32), (sy - 0.5).clamp(0.0, (ph - 1) as f32));
        let (ax, ay) = (sx as usize, sy as usize);
        let (bx, by, tx, ty) = ((ax + 1).min(pw - 1), (ay + 1).min(ph - 1), sx.fract(), sy.fract());
        let p = |x: usize, y: usize, j: usize| pic.0[(y * pw + x) * 4 + j] as f32;
        std::array::from_fn(|j| (p(ax, ay, j) * (1.0 - tx) + p(bx, ay, j) * tx) * (1.0 - ty) + (p(ax, by, j) * (1.0 - tx) + p(bx, by, j) * tx) * ty)
    };
    let r = (h as f32 * 3.0 / 256.0).max(1.0);
    for y in 0..ch.min(h - y0) {
        for x in 0..cw {
            let (dx, dy) = ((r - x as f32 - 0.5).max(x as f32 + 0.5 - (cw as f32 - r)).max(0.0), (r - y as f32 - 0.5).max(0.0));
            let a = (r - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0); // rounded top corners
            if pale {
                let b = back(x0 + x);
                put(&mut out, x0 + x, y0 + y, std::array::from_fn(|j| b[j] * 0.45 + 255.0 * 0.55), a);
            }
            put(&mut out, x0 + x, y0 + y, sample((x as f32 + 0.5 + ox) / k, (y as f32 + 0.5 + oy) / k), a);
        }
    }
    // the shadow the front casts on the preview
    let sh = (h * 12 / 256).max(2);
    for x in x0..x0 + cw {
        let low = (edge[x] + d).min(h); // (an icon whose front sits low: kept inside it)
        for y in low.saturating_sub(sh)..low {
            let t = 1.0 - (low - y) as f32 / (sh + 1) as f32;
            put(&mut out, x, y, [0.0, 0.0, 0.0, 255.0], 0.08 * t * t);
        }
    }
    // the front: its top edge moved down as it is; below it the icon's own shading (each column's top colour down to
    // its bottom corners'), with the symbol drawn smaller on it; the rim the icon's own
    let (yb, xl, xr) = (rim - 1 - h / 40, left + w * 3 / 100, right - 1 - w * 3 / 100);
    let (bl, br) = (un(at(xl, yb)), un(at(xr, yb)));
    let shade = |x: usize, y: f32, top: f32| -> [f32; 4] {
        // the front's shading at (x, y), its top `top` (the original's or the moved one)
        let (u, v) = ((x - left) as f32 / (right - left) as f32, ((y - top) / (yb as f32 - top)).clamp(0.0, 1.0));
        let t = un(at(x, edge[x] + band));
        std::array::from_fn(|j| t[j] * (1.0 - v) + (bl[j] * (1.0 - u) + br[j] * u) * v)
    };
    let (to, tn) = ((mid + band) as f32, (mid + d + band) as f32); // the body's top, before and after
    let f = (rim as f32 - tn) / (rim as f32 - to); // how much smaller the symbol gets
    let cx = (left + right) as f32 / 2.0;
    for x in left..right {
        let low = edge[x] + d;
        // the front's top edge, moved: each pixel as much front as it was (the curve's soft pixels, mixed with the
        // back, are unmixed: the front's own colour laid over the preview at that much)
        let (b, solid) = (back(x), un(at(x, edge[x] + band)));
        for y in edge[x].saturating_sub(3)..edge[x] + band {
            let (ny, p) = (y + d, at(x, y));
            if ny >= rim {
                break;
            }
            let i = (ny * w + x) * 4;
            if p[3] < 250.0 {
                // the outline's edge (as see-through there as here), or the front's corner beyond the back
                if p[3] >= src[i + 3] as f32 {
                    out[i..i + 4].copy_from_slice(&src[(y * w + x) * 4..][..4]);
                } else {
                    put(&mut out, x, ny, p, 1.0);
                }
                continue;
            }
            let cov = if y > edge[x] { 1.0 } else { (dist(p, b) / dist(solid, b).max(1.0)).clamp(0.0, 1.0) };
            if cov < 0.1 {
                continue;
            }
            let c: [f32; 4] = if cov > 0.25 { std::array::from_fn(|j| ((p[j] - b[j] * (1.0 - cov)) / cov).clamp(0.0, 255.0)) } else { solid };
            put(&mut out, x, ny, [c[0], c[1], c[2], 255.0], cov * src[i + 3] as f32 / 255.0);
        }
        for y in low + band..bottom {
            let i = (y * w + x) * 4;
            if y >= rim {
                out[i..i + 4].copy_from_slice(&src[i..i + 4]);
                continue;
            }
            let mut c = shade(x, y as f32, (low + band) as f32);
            // the symbol: what the original front holds over its shading, sampled 3x3 over the shrunk footprint
            let mut sym = [0f32; 3];
            let mut n = 0.0;
            for sy in 0..3 {
                for sx in 0..3 {
                    let px = cx + (x as f32 + (sx as f32 + 0.5) / 3.0 - cx) / f;
                    let py = to + (y as f32 + (sy as f32 + 0.5) / 3.0 - tn) / f;
                    if px < xl as f32 || px > xr as f32 || py >= yb as f32 { // the front's own edge shading left out
                        continue;
                    }
                    let (qx, qy) = (px as usize, py as usize);
                    let p = at(qx, qy);
                    if p[3] < 250.0 || qy < edge[qx] + band {
                        continue;
                    }
                    let g = shade(qx, py, (edge[qx] + band) as f32);
                    for j in 0..3 {
                        sym[j] += un(p)[j] - g[j];
                    }
                    n += 1.0;
                }
            }
            if n > 0.0 {
                let m = sym.iter().map(|s| (s / n).abs()).sum::<f32>();
                let keep = ((m - 24.0) / 24.0).clamp(0.0, 1.0); // the shading's own small drift left out
                for j in 0..3 {
                    c[j] += sym[j] / n * keep;
                }
            }
            put(&mut out, x, y, c, src[i + 3] as f32 / 255.0);
        }
    }
    Some((out, folder.1, folder.2))
}

/// Premultiplied BGRA made at most `size` px, as [`pixels`] makes a PNG's.
pub(crate) fn shrink((px, w, h): Px, size: i32) -> Px {
    let rgba: Vec<u8> = px
        .chunks_exact(4)
        .flat_map(|p| {
            let a = p[3] as u32;
            let un = |c: u8| if a == 0 { 0 } else { (c as u32 * 255 / a).min(255) as u8 };
            [un(p[2]), un(p[1]), un(p[0]), p[3]]
        })
        .collect();
    pixels(&rgba, w as usize, h as usize, size.max(1) as usize)
}

/// A shell helper's PNG as premultiplied BGRA of at most `size` px.
pub(crate) fn png_pixels(png: &[u8], size: i32) -> Option<Px> {
    let mut r = png::Decoder::new(png).read_info().ok()?;
    let mut px = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut px).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    Some(pixels(&px, info.width as usize, info.height as usize, size.max(1) as usize))
}

pub(crate) unsafe fn thousands() -> Vec<u16> {
    let mut b = [0u16; 8];
    let n = GetLocaleInfoEx(null(), 0x0F, b.as_mut_ptr(), 8); // LOCALE_STHOUSAND
    if n > 1 {
        b[..n as usize - 1].to_vec()
    } else {
        w(",")
    }
}

/// Left/right edges of the columns ([`col_defs`]) in a row `width` wide, packed left-to-right with `pad` on each side
/// and `gap` between columns: Name takes `share` of what the `fixed`-width others leave, Path the rest. Columns with
/// their bit in `off` are out. Short of room, the name comes first: Path gives way, down to `path_min` and then out,
/// then Attributes, Accessed, Created, Type, Size and Modified drop out in that order, before Name goes under
/// `name_min`. A column out is an empty box where it would be. In RTL, the whole row mirrors (column 0 ends up flush
/// against the right edge) while keeping each column's own width and reading-order index — callers that already
/// treat `out[k].0` as "column k's near edge" don't need a separate RTL branch.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fit_cols(width: i32, pad: i32, gap: i32, share: f64, fixed: [i32; NCOL - 2], off: u8, name_min: i32, path_min: i32, rtl: bool) -> [(i32, i32); NCOL] {
    let mut w = [0; NCOL];
    w[2..].copy_from_slice(&fixed);
    let mut on: [bool; NCOL] = std::array::from_fn(|k| k == 0 || off & (1 << k) == 0);
    for out in [1, 7, 6, 5, 3, 2, 4, usize::MAX] {
        let n = on.iter().filter(|&&o| o).count() as i32;
        let fixed_w: i32 = (2..NCOL).filter(|&k| on[k]).map(|k| w[k]).sum();
        let room = (width - 2 * pad - (n - 1) * gap - fixed_w).max(0);
        (w[0], w[1]) = if on[1] {
            let name = ((room as f64 * share).round() as i32).max(name_min.min(room));
            (name, room - name)
        } else {
            (room, 0)
        };
        let short = if out == 1 { w[1] < path_min } else { w[0] < name_min };
        if !short || out == usize::MAX {
            break;
        }
        on[out] = false;
    }
    let mut x = pad;
    let mut cols = [(0, 0); NCOL];
    for k in 0..NCOL {
        if on[k] {
            cols[k] = (x, x + w[k]);
            x += w[k] + gap;
        } else {
            cols[k] = (x, x);
        }
    }
    if rtl {
        let right = (x - gap).max(pad); // the row's far edge (last column's own right edge)
        cols = cols.map(|(a, b)| (pad + right - b, pad + right - a));
    }
    cols
}

pub(crate) fn fmt_size(n: i64) -> String {
    let mut v = n as f64;
    for u in ["B", "KB", "MB", "GB", "TB"] {
        if v < 1024.0 || u == "TB" {
            return match u {
                "B" => format!("{n} B"),
                "KB" => format!("{v:.0} KB"),
                _ => format!("{v:.1} {u}"),
            };
        }
        v /= 1024.0;
    }
    unreachable!()
}

/// The user's short date + time, like Explorer and Everything show it.
pub(crate) fn fmt_date(ms: i64) -> Vec<u16> {
    use chrono::{Datelike, Timelike};
    let Some(t) = chrono::DateTime::from_timestamp_millis(ms).filter(|_| ms > 0) else { return Vec::new() };
    let t = t.with_timezone(&chrono::Local);
    let st = SYSTEMTIME { wYear: t.year() as u16, wMonth: t.month() as u16, wDayOfWeek: t.weekday().num_days_from_sunday() as u16, wDay: t.day() as u16, wHour: t.hour() as u16, wMinute: t.minute() as u16, wSecond: 0, wMilliseconds: 0 };
    let mut out = Vec::with_capacity(20);
    unsafe {
        let mut b = [0u16; 64];
        let n = GetDateFormatEx(null(), 1, &st, null(), b.as_mut_ptr(), 64, null()); // DATE_SHORTDATE
        out.extend_from_slice(&b[..(n.max(1) - 1) as usize]);
        out.push(b' ' as u16);
        let n = GetTimeFormatEx(null(), 2, &st, null(), b.as_mut_ptr(), 64); // TIME_NOSECONDS
        out.extend_from_slice(&b[..(n.max(1) - 1) as usize]);
    }
    out
}

/// The typed words to bold in names and paths (the web UI's S.terms).
pub(crate) fn terms(q: &str) -> Vec<Vec<u16>> {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r#""[^"]*"|\S+"#).unwrap());
    RE.find_iter(q)
        .map(|m| m.as_str())
        .filter(|t| !["ext:", "size:", "dm:", "date:"].iter().any(|p| t.to_lowercase().starts_with(p)))
        .map(|t| t.trim_matches('"'))
        .filter(|t| !t.is_empty())
        .map(|t| t.encode_utf16().map(lc).collect())
        .collect()
}

/// `s` split into (start, end, matched) runs.
pub(crate) fn runs(s: &[u16], terms: &[Vec<u16>]) -> Vec<(usize, usize, bool)> {
    let (mut out, mut i, mut start) = (Vec::new(), 0, 0);
    while i < s.len() {
        if let Some(t) = terms.iter().find(|t| i + t.len() <= s.len() && t.iter().zip(&s[i..]).all(|(a, b)| *a == lc(*b))) {
            if start < i {
                out.push((start, i, false));
            }
            out.push((i, i + t.len(), true));
            i += t.len();
            start = i;
        } else {
            i += 1;
        }
    }
    if start < s.len() {
        out.push((start, s.len(), false));
    }
    out
}

/// The view (grid?, tile size) one zoom step from `(grid, size)`.
pub(crate) fn zoom_step(grid: bool, size: i32, bigger: bool) -> (bool, i32) {
    match (grid, bigger) {
        (false, true) => (true, MIN_SIZE),
        (false, false) => (false, size),
        (true, false) if size <= MIN_SIZE => (false, size),
        (true, false) => (true, ((size as f64 / ZOOM).round() as i32).min(size - 1).max(MIN_SIZE)),
        (true, true) => (true, ((size as f64 * ZOOM).round() as i32).max(size + 1).min(MAX_SIZE)),
    }
}

thread_local!(static WATCH: RefCell<Option<(String, isize)>> = const { RefCell::new(None) });

/// The focused pane lists a folder outside the index (a USB stick, an exFAT drive): `true` when its files changed
/// since last asked, as the index tells of the folders it sees. One change handle, for that folder only; local
/// drives only (a share's could block).
pub(crate) fn watch(q: &str) -> bool {
    use windows_sys::Win32::Storage::FileSystem::{FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification, GetDriveTypeW, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE};
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    let want = listed_dir(q).filter(|d| d.as_bytes().get(1) == Some(&b':') && d.is_char_boundary(3) && crate::direct::outside(d) && matches!(unsafe { GetDriveTypeW(wz(&d[..3]).as_ptr()) }, 2 | 3));
    WATCH.with(|w| unsafe {
        let mut w = w.borrow_mut();
        if w.as_ref().map(|x| &x.0) != want.as_ref() {
            if let Some((_, h)) = w.take().filter(|x| x.1 != 0) {
                FindCloseChangeNotification(h as _);
            }
            *w = want.map(|d| {
                let h = FindFirstChangeNotificationW(wz(&d).as_ptr(), 0, FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE);
                (d, if h == INVALID_HANDLE_VALUE { 0 } else { h as isize }) // 0: not asked again until the folder changes
            });
            return false;
        }
        match *w {
            Some((_, h)) if h != 0 && WaitForSingleObject(h as _, 0) == 0 => FindNextChangeNotification(h as _) != 0,
            _ => false,
        }
    })
}

/// The folder a query lists: `child:"C:\dir"` / `descendant:"C:\dir"`, maybe followed by more words.
fn listed_dir(q: &str) -> Option<String> {
    let q = q.trim();
    let (d, _) = ["child:\"", "descendant:\""].iter().find_map(|p| q.strip_prefix(p))?.split_once('"')?;
    Some(if d.ends_with(':') { format!("{d}\\") } else { d.to_string() })
}
fn key_down(vk: u16) -> bool {
    unsafe { GetKeyState(vk as i32) < 0 }
}

pub(crate) unsafe fn clip_text(owner: HWND, s: &str) -> bool {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    let bytes: Vec<u8> = s.encode_utf16().chain(std::iter::once(0)).flat_map(|c| c.to_le_bytes()).collect();
    if OpenClipboard(owner) == 0 {
        return false;
    }
    EmptyClipboard();
    let h = shell::global(&bytes);
    let ok = !SetClipboardData(13, h as _).is_null(); // CF_UNICODETEXT
    if !ok {
        GlobalFree(h as _);
    }
    CloseClipboard();
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_views_read_back_as_written() {
        let m = parse_views("grid\t160\tmtime\tdesc\t3\tc:\\users\\me\\pictures\nlist\t128\tname\tasc\t4\td:\\a\tb\ngrid\t160\t3\tc:\\old\n");
        let v = |grid, size, sort: &str, desc, n| Some(FolderView { grid, size, sort: sort.into(), desc, n });
        assert_eq!(m.get("c:\\users\\me\\pictures").cloned(), v(true, 160, "mtime", true, 3));
        assert_eq!(m.get("d:\\a\tb").cloned(), v(false, 128, "name", false, 4)); // a tab in a name: the path is the rest
        assert_eq!(m.len(), 2); // a line of the old kind, dropped
    }

    #[test]
    fn the_folder_preview_is_the_newest_file_of_its_kind() {
        let d = std::env::temp_dir().join(format!("mosaic-newest-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let t = std::time::SystemTime::now();
        let at = |n: &str, secs: u64| {
            let f = std::fs::File::create(d.join(n)).unwrap();
            f.set_modified(t - std::time::Duration::from_secs(secs)).unwrap();
        };
        at("a.mp4", 300);
        at("z.mp4", 10); // newest video, last by name
        at("m.txt", 1); // newer, but not a video
        let kind = crate::kind_of("x.mp4");
        let pick = || newest_of_kind(d.to_str().unwrap(), kind).map(|p| p.file_name().unwrap().to_string_lossy().into_owned());
        assert_eq!(pick().as_deref(), Some("z.mp4"));
        at("b.mp4", 10);
        at("z.mp4", 10); // a tie: the first by name
        assert_eq!(pick().as_deref(), Some("b.mp4"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn both_puts_the_preview_in_the_kind_folder() {
        // a 64 px folder: dark back from row 10, light front from row 20 (BGRA, opaque)
        let (back, front) = ([90u8, 60, 120, 255], [230u8, 180, 250, 255]);
        let mut px = vec![0u8; 64 * 64 * 4];
        for y in 10..54 {
            for x in 4..60 {
                px[(y * 64 + x) * 4..][..4].copy_from_slice(if y < 20 { &back } else { &front });
            }
        }
        // a red picture
        let mut png = Vec::new();
        let mut e = png::Encoder::new(&mut png, 8, 8);
        e.set_color(png::ColorType::Rgba);
        e.write_header().unwrap().write_image_data(&[255, 0, 0, 255].repeat(64)).unwrap();
        let (out, ..) = fold_in(&(px, 64, 64), &png, false).unwrap();
        let at = |x: usize, y: usize| out[(y * 64 + x) * 4..][..4].to_vec();
        // Windows' layout: the front down 66/256 (16 px), the picture from just under the back's edge, 1 px in
        assert_eq!(at(32, 25), [0, 0, 255, 255]); // the picture, over the back
        assert_eq!(at(32, 50), front); // the front, over the picture's bottom
        assert_eq!(at(4, 30), back); // where the front was, beside the picture: the back now
        assert_eq!(at(2, 30)[3], 0); // outside the folder: still nothing
    }

    #[test]
    fn the_folder_on_screen_comes_from_a_folder_listing_query() {
        assert_eq!(listed_dir(r#"child:"C:\Users\ann\Docs""#).as_deref(), Some(r"C:\Users\ann\Docs"));
        assert_eq!(listed_dir(r#" descendant:"D:\Photos" beach "#).as_deref(), Some(r"D:\Photos")); // narrowed by a word
        assert_eq!(listed_dir(r#"child:"E:""#).as_deref(), Some(r"E:\")); // a drive's top
        assert_eq!(listed_dir("holiday photos"), None);
        assert_eq!(listed_dir(r#"child:"C:\unclosed"#), None);
    }

    #[test]
    fn highlight_runs_are_case_insensitive() {
        let t = terms("Foo ext:txt \"bar\"");
        let s = w("xFOOybarz");
        let r: Vec<_> = runs(&s, &t).into_iter().map(|(a, b, m)| (String::from_utf16_lossy(&s[a..b]), m)).collect();
        assert_eq!(r, [("x".into(), false), ("FOO".into(), true), ("y".into(), false), ("bar".into(), true), ("z".into(), false)]);
    }

    #[test]
    fn zoom_steps_through_grid_sizes_and_into_the_list() {
        let mut v = (false, 100);
        let mut seen = vec![];
        for _ in 0..100 {
            v = zoom_step(v.0, v.1, true);
            seen.push(v.1);
        }
        assert_eq!(seen[0], MIN_SIZE, "list → smallest tiles");
        assert!(seen.windows(2).all(|w| w[1] > w[0] || w[1] == MAX_SIZE), "every step in is bigger, until the biggest");
        assert_eq!(v, (true, MAX_SIZE));
        for _ in 0..100 {
            v = zoom_step(v.0, v.1, false);
        }
        assert!(!v.0, "zooming out past the smallest tiles returns to the list");
    }

    #[test]
    fn pixels_premultiply_and_shrink() {
        // 2×2: opaque red, transparent, opaque white, half-transparent white → one pixel, averaged, premultiplied
        let px = [255, 0, 0, 255, 0, 0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 128];
        let (out, w, h) = pixels(&px, 2, 2, 1);
        assert_eq!((w, h), (1, 1));
        assert_eq!(out, [96, 96, 160, 160]); // B, G: (0+0+255+128)/4; R, A: (255+0+255+128)/4
        assert_eq!(pixels(&px, 2, 2, 8).1, 2); // never enlarged
    }

    /// The widths for Size, Type, Modified, with Created, Accessed and Attributes hidden (as at first).
    fn three(s: i32, t: i32, m: i32) -> [i32; NCOL - 2] {
        [s, t, m, 70, 70, 60]
    }

    #[test]
    fn fit_cols_packs_flex_then_fixed_left_to_right() {
        // width 1000, pad 10, gap 10, fixed 150/100/100: content = 1000-20-40 = 940; Name and Path split 940-350
        let v = fit_cols(1000, 10, 10, 0.5, three(150, 100, 100), COLS_OFF, 100, 50, false);
        assert_eq!(v[..5], [(10, 305), (315, 610), (620, 770), (780, 880), (890, 990)]);
        assert!(v[5..].iter().all(|c| c.0 == c.1), "the hidden ones are out: {v:?}");
        // columns are contiguous, gapped by exactly `gap`, and stay inside [pad, width-pad]
        for w in v[..5].windows(2) {
            assert_eq!(w[1].0 - w[0].1, 10);
        }
    }

    #[test]
    fn fit_cols_shows_the_columns_switched_on_and_drops_them_first() {
        let fit = |width, off| fit_cols(width, 10, 10, 0.5, [85, 150, 150, 150, 150, 60], off, 180, 60, false);
        let w = |v: [(i32, i32); NCOL]| v.map(|(a, b)| b - a);
        // everything on and room for it: Created, Accessed, Attributes after Modified
        assert_eq!(w(fit(1600, 0))[2..], [85, 150, 150, 150, 150, 60]);
        // Path off: Name takes its room
        assert_eq!(w(fit(1000, 0b10 | COLS_OFF)), [565, 0, 85, 150, 150, 0, 0, 0]);
        // short of room, Attributes, Accessed and Created go before Type, Size and Modified
        assert_eq!(w(fit(700, 0))[2..], [85, 150, 150, 0, 0, 0]);
    }

    #[test]
    fn fit_cols_rtl_mirrors_the_row_keeping_each_columns_width_and_index() {
        for width in [1000, 400] {
            let ltr = fit_cols(width, 10, 10, 0.5, three(85, 150, 150), COLS_OFF, 180, 60, false);
            let rtl = fit_cols(width, 10, 10, 0.5, three(85, 150, 150), COLS_OFF, 180, 60, true);
            // same widths, same reading-order (column 0 first), but the row is flush against the right edge
            for (&(a, b), &(c, d)) in ltr.iter().zip(&rtl) {
                assert_eq!(b - a, d - c, "column width preserved under mirroring");
            }
            assert_eq!(rtl[0].1, width - 10); // column 0 (reading order) is flush against the row's right edge
        }
    }

    #[test]
    fn fit_cols_gives_way_to_the_name_when_narrow() {
        let fit = |width| fit_cols(width, 10, 10, 0.5, three(85, 150, 150), COLS_OFF, 180, 60, false);
        let w = |v: [(i32, i32); NCOL]| v.map(|(a, b)| b - a);
        // Path shrinks first, then goes; Type, then Size go; Modified stays while Name has its minimum
        assert_eq!(w(fit(1000))[..5], [278, 277, 85, 150, 150]);
        assert_eq!(w(fit(685))[..5], [180, 60, 85, 150, 150]);
        assert_eq!(w(fit(684))[..5], [249, 0, 85, 150, 150]);
        assert_eq!(w(fit(400))[..5], [220, 0, 0, 0, 150]);
        assert_eq!(fit(400)[4], (240, 390));
        // nothing left but the name, which takes the whole row
        assert_eq!(w(fit(150)), [130, 0, 0, 0, 0, 0, 0, 0]);
        // never overlapping, whatever the width
        for width in (0..1200).step_by(7) {
            let v = fit(width);
            for k in 0..NCOL - 1 {
                assert!(v[k].1 <= v[k + 1].0, "{width}: {v:?}");
            }
        }
    }

    #[test]
    fn column_resizing_trades_width_between_neighbours_and_keeps_a_minimum() {
        let w = [300, 300, 85, 150, 150, 0, 0, 0];
        assert_eq!(col_resize(w, 0, 1, 50, 40), [350, 250, 85, 150, 150, 0, 0, 0]);
        assert_eq!(col_resize(w, 2, 3, 500, 40), [300, 300, 195, 40, 150, 0, 0, 0]); // Type stops at the minimum
        assert_eq!(col_resize(w, 2, 3, -500, 40), [300, 300, 40, 195, 150, 0, 0, 0]);
        // across a hidden column: with the next one shown
        assert_eq!(col_resize([300, 0, 85, 150, 150, 0, 0, 0], 0, 2, 20, 40), [320, 0, 65, 150, 150, 0, 0, 0]);
        // uneven shares: the flexible pair splits the room by it, the last one taking the rounding
        let v = fit_cols(1000, 10, 10, 0.3, three(150, 100, 0), COLS_OFF, 100, 50, false);
        assert_eq!((v[0].1 - v[0].0, v[1].1 - v[1].0), (207, 483));
        assert_eq!(parse_cols("0.3,90,140,160"), (0.3, [90, 140, 160, 70, 70, 60]));
        assert_eq!(parse_cols("0.3,90,140,160,1,2,3"), COLS_DEFAULT); // a width out of range: all the defaults
        assert_eq!(parse_cols("0.3,90,140,160,80,81,82"), (0.3, [90, 140, 160, 80, 81, 82]));
        assert_eq!(attr_letters(0x23), "RHA");
        assert_eq!(parse_cols("junk"), COLS_DEFAULT);
    }

    #[test]
    fn stem_drops_only_a_real_extension() {
        assert_eq!(stem("report.pdf"), "report");
        assert_eq!(stem("archive.tar.gz"), "archive.tar");
        assert_eq!(stem(".gitignore"), ".gitignore");
        assert_eq!(stem("notes."), "notes.");
        assert_eq!(stem("README"), "README");
    }

    #[test]
    fn a_selection_renamed_together_is_numbered_keeping_each_extension() {
        let paths: Vec<String> = [r"C:\x\a.jpg", r"C:\x\b.png", r"C:\x\c"].map(String::from).to_vec();
        let taken = |p: &str| p == r"C:\x\Trip (2).png";
        assert_eq!(numbered("Trip.jpg", &paths, taken), [r"C:\x\Trip (1).jpg", r"C:\x\Trip (3).png", r"C:\x\Trip (4)"]);
        assert_eq!(numbered("Trip", &paths, |_| false), [r"C:\x\Trip (1).jpg", r"C:\x\Trip (2).png", r"C:\x\Trip (3)"]);
    }

    #[test]
    fn group_headings_sit_between_the_items() {
        // groups starting at items 0 and 3: rows H a b c H d e
        let heads = [0, 4];
        let rows: Vec<_> = (0..7).map(|d| back(&heads, d)).collect();
        assert_eq!(rows, [Err(0), Ok(0), Ok(1), Ok(2), Err(1), Ok(3), Ok(4)]);
        assert_eq!(back_range(&heads, 0, 6), Some((0, 4)));
        assert_eq!(back_range(&heads, 3, 5), Some((2, 3)));
        assert_eq!(back_range(&heads, 4, 4), None);
        assert_eq!(back_range(&heads, 0, 0), None);
    }

    #[test]
    fn dates_group_as_explorer_names_them() {
        use chrono::TimeZone;
        let now = chrono::Local.with_ymd_and_hms(2026, 12, 10, 15, 0, 0).unwrap(); // a Thursday
        let at = |y, m, d| chrono::Local.with_ymd_and_hms(y, m, d, 12, 0, 0).unwrap().timestamp_millis();
        let g = |ms| date_group(ms, now);
        assert_eq!(g(at(2026, 12, 10)), "help.today");
        assert_eq!(g(at(2026, 12, 9)), "help.yesterday");
        assert_eq!(g(at(2026, 12, 7)), "help.this_week");
        assert_eq!(g(at(2026, 11, 30)), "help.last_week");
        assert_eq!(g(at(2026, 12, 1)), "help.last_week");
        assert_eq!(g(at(2026, 11, 20)), "help.last_month");
        assert_eq!(g(at(2026, 3, 1)), "help.this_year");
        assert_eq!(g(at(2025, 3, 1)), "help.last_year");
        assert_eq!(g(at(2020, 3, 1)), "group.older");
        assert_eq!(g(0), "group.older");
    }
}
