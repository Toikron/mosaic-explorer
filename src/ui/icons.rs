//! The pictures a list draws (`native.rs`: `sys_icon`, `sys_pic`, `want_icon`, `got_icon`, `jumbo_pic`,
//! `kind_icon`, `icon_key`, `both`, `link_badge`, `want_kinds`, `got_kind`): the types' small shell icons, the
//! own icons of programs and shortcuts (from the shell helper threads), the types' jumbo icons, the shortcut
//! arrow, and what folders hold (to wear the Pictures / Videos ... folder's icon).
//!
//! Helper threads post their results to an inbox ([`post`]); a task on the engine thread takes them in and bumps
//! [`Pics`], which the views showing pictures read.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use nsh_core::element::ImageSrc;
use nsh_core::prelude::*;

use crate::support::Px;

/// Bumped whenever a picture lands: views that show pictures read it.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct Pics(pub u64);

/// The picture generation (tracked).
pub(crate) fn pics() -> u64 {
    global::<Pics>().get().0
}
/// Every picture on screen drawn again (a picture landed, or the shortcut arrow changed).
pub(crate) fn bump() {
    global::<Pics>().update(|p| p.0 += 1);
}

/// Straight RGBA, width, height: what crosses threads.
pub(crate) type Rgba = (Vec<u8>, u32, u32);

/// Premultiplied BGRA (the old pictures) as straight RGBA.
pub(crate) fn rgba((px, w, h): Px) -> Rgba {
    let mut out = px;
    for p in out.chunks_exact_mut(4) {
        let a = p[3] as u32;
        let un = |c: u8| if a == 0 { 0 } else { (c as u32 * 255 / a).min(255) as u8 };
        let (b, g, r) = (un(p[0]), un(p[1]), un(p[2]));
        p[0] = r;
        p[1] = g;
        p[2] = b;
    }
    (out, w.max(0) as u32, h.max(0) as u32)
}

/// Pixels as an image whose natural size is in points at `ratio` device pixels a point.
pub(crate) fn src((px, w, h): Rgba, ratio: f32) -> Option<ImageSrc> {
    if w == 0 || h == 0 || px.len() != (w * h * 4) as usize {
        return None;
    }
    let r = ratio.max(0.01);
    Some(ImageSrc::rgba(w, h, px).size(Size::new(Points(w as f32 / r), Points(h as f32 / r))))
}

/// Device pixels a point now.
pub(crate) fn ratio() -> f32 {
    untracked(pixel_ratio).max(0.5)
}

// ---- the inbox ----------------------------------------------------------------------------------------------

/// What helper threads hand back.
pub(crate) enum Msg {
    /// An item's own icon (its key) at the list's icon size.
    Own(String, Option<Rgba>),
    /// A tile's thumbnail (its key), made for tiles this size.
    Thumb(String, Option<Rgba>, i32),
    /// What a folder holds (`crate::folder_kind`), and its modified time.
    Kind(String, u8, u64),
    /// The helpers' queue dropped an own icon's request (newer ones came): asked again when next drawn.
    Dropped(String),
}

static INBOX: LazyLock<(Mutex<mpsc::Sender<Msg>>, Mutex<mpsc::Receiver<Msg>>)> = LazyLock::new(|| {
    let (tx, rx) = mpsc::channel();
    (Mutex::new(tx), Mutex::new(rx))
});
/// Taken off the channel, not yet applied (kept here so a cancelled task loses nothing).
static PENDING: Mutex<Vec<Msg>> = Mutex::new(Vec::new());
static RUNNING: AtomicBool = AtomicBool::new(false);

/// From any thread: `m` to the engine thread.
pub(crate) fn post(m: Msg) {
    let _ = INBOX.0.lock().unwrap_or_else(|e| e.into_inner()).send(m);
}

/// Start taking in the helpers' results (once; again if the task that did ended with its view).
pub(crate) fn start() {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    struct Stop;
    impl Drop for Stop {
        fn drop(&mut self) {
            RUNNING.store(false, Ordering::SeqCst);
        }
    }
    spawn(async move {
        let _stop = Stop;
        loop {
            let got = blocking(|| {
                let rx = INBOX.1.lock().unwrap_or_else(|e| e.into_inner());
                match rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(m) => {
                        let mut p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
                        p.push(m);
                        while let Ok(m) = rx.try_recv() {
                            p.push(m);
                        }
                        true
                    }
                    Err(_) => false,
                }
            })
            .await
            .unwrap_or(false);
            if got {
                take_in();
            }
        }
    });
}

fn take_in() {
    let msgs = std::mem::take(&mut *PENDING.lock().unwrap_or_else(|e| e.into_inner()));
    if msgs.is_empty() {
        return;
    }
    let r = ratio();
    let mut kinds = false;
    for m in msgs {
        match m {
            Msg::Own(key, px) => OWN.with(|o| {
                let mut o = o.borrow_mut();
                o.pending.remove(&key);
                if o.map.len() > 3000 {
                    o.map.clear();
                }
                o.map.insert(key, px.and_then(|p| src(p, r)));
            }),
            Msg::Thumb(key, px, tile) => super::thumbs::got(key, px, tile, r),
            Msg::Kind(p, k, m) => kinds |= got_kind(p, k, m),
            Msg::Dropped(p) => OWN.with(|o| {
                o.borrow_mut().pending.remove(&p);
            }),
        }
    }
    bump();
    if kinds {
        super::thumbs::want_all();
    }
}

// ---- the types' small icons (`sys_icon`, `sys_pic`) ---------------------------------------------------------

/// The list's icon size in device pixels.
fn isz() -> i32 {
    (16.0 * ratio()).round() as i32
}

thread_local! {
    /// By type key (an extension, or `"\0dir"`), at a ratio: the type's small shell icon.
    static SYS: RefCell<HashMap<(String, u32), Option<ImageSrc>>> = RefCell::new(HashMap::new());
    static OWN: RefCell<Own> = RefCell::new(Own::default());
    static JUMBO: RefCell<(HashMap<String, Vec<u8>>, HashMap<(String, i32), Option<(ImageSrc, u32, u32)>>)> = RefCell::new((HashMap::new(), HashMap::new()));
    static BADGE: RefCell<HashMap<(u8, i32), Option<ImageSrc>>> = RefCell::new(HashMap::new());
}

#[derive(Default)]
struct Own {
    map: HashMap<String, Option<ImageSrc>>,
    pending: HashSet<String>,
}

/// A row's type key: its extension, or `"\0dir"` for a folder.
pub(crate) fn type_key(name: &str, is_dir: bool) -> String {
    if is_dir {
        "\0dir".into()
    } else {
        crate::ext_of(name).unwrap_or_default()
    }
}

/// The type's small icon from the system image list (registry only, never the disk).
pub(crate) fn sys(key: &str) -> Option<ImageSrc> {
    let r = ratio();
    let k = (key.to_string(), r.to_bits());
    if let Some(p) = SYS.with(|s| s.borrow().get(&k).cloned()) {
        return p;
    }
    let dir = key == "\0dir";
    let pic = unsafe { sys_pixels(key, dir, isz()) }.and_then(|p| src(p, r));
    // a failed look-up is asked again, not kept
    if pic.is_some() {
        SYS.with(|s| s.borrow_mut().insert(k, pic.clone()));
    }
    pic
}

unsafe fn sys_pixels(key: &str, dir: bool, isz: i32) -> Option<Rgba> {
    use windows_sys::Win32::UI::Controls::ImageList_GetIcon;
    use windows_sys::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon;
    com();
    let name: Vec<u16> = if dir { "folder".to_string() } else { format!("x.{}", if key.is_empty() { "dat" } else { key }) }.encode_utf16().chain([0]).collect();
    let mut info: SHFILEINFOW = std::mem::zeroed();
    // SYSICONINDEX | SMALLICON | USEFILEATTRIBUTES
    let himl = SHGetFileInfoW(name.as_ptr(), if dir { 0x10 } else { 0x80 }, &mut info, std::mem::size_of::<SHFILEINFOW>() as u32, 0x4000 | 0x1 | 0x10);
    if himl == 0 {
        return None;
    }
    let h = ImageList_GetIcon(himl as _, info.iIcon, 1); // ILD_TRANSPARENT
    if h.is_null() {
        return None;
    }
    let px = crate::infrastructure::icons::icon_rgba(h);
    DestroyIcon(h);
    let (px, w, h) = px?;
    Some(rgba(crate::support::pixels(&px, w as usize, h as usize, isz as usize)))
}

/// COM on this thread (the shell's icon calls want it), once.
fn com() {
    thread_local!(static ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if !ON.get() {
        ON.set(true);
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
    }
}

// ---- own icons (`want_icon`, `got_icon`) --------------------------------------------------------------------

/// The own icon of `key` (an exe/lnk, a special folder, a kind's Windows folder), asked of a shell helper when
/// missing; `None` until it lands, `Some(None)` when it has none.
pub(crate) fn own(key: &str) -> Option<Option<ImageSrc>> {
    if let Some(p) = OWN.with(|o| o.borrow().map.get(key).cloned()) {
        return Some(p);
    }
    want_icon(key);
    None
}

fn want_icon(key: &str) {
    if !OWN.with(|o| o.borrow_mut().pending.insert(key.to_string())) {
        return;
    }
    let (p, size) = (key.to_string(), isz());
    crate::shell::shell_spawn(Box::new(move |dropped| {
        if dropped {
            post(Msg::Dropped(p)); // asked again when next drawn
        } else {
            let px = crate::shell::thumbnail(&p, size, true).and_then(|b| crate::support::png_pixels(&b, size)).map(rgba);
            post(Msg::Own(p, px));
        }
    }));
}

/// View > Icons… changed (or the DPI did): every picture made again.
#[allow(dead_code)]
pub(crate) fn forget() {
    crate::folders10::STYLE.store(super::state::store().with_untracked(|s| s.prefs.folder_style), Ordering::Relaxed);
    SYS.with(|s| s.borrow_mut().clear());
    OWN.with(|o| o.borrow_mut().map.clear());
    JUMBO.with(|j| {
        let mut j = j.borrow_mut();
        j.0.remove("\0dir");
        j.1.clear();
    });
    BADGE.with(|b| b.borrow_mut().clear());
    super::thumbs::forget();
    bump();
}

// ---- jumbo icons and the shortcut arrow ---------------------------------------------------------------------

/// The type's 256 px shell icon at `px` device pixels: a tile's picture until (or instead of) its thumbnail, with
/// its size in device pixels (an icon with nothing that big, a 48 px .ahk's, comes at its own size).
pub(crate) fn jumbo(key: &str, px: i32) -> Option<(ImageSrc, u32, u32)> {
    let k = (key.to_string(), px);
    if let Some(p) = JUMBO.with(|j| j.borrow().1.get(&k).cloned()) {
        return p;
    }
    let pic = JUMBO.with(|j| {
        let mut j = j.borrow_mut();
        if !j.0.contains_key(key) {
            let dir = key == "\0dir";
            let png = crate::infrastructure::icons::jumbo_png((!dir && !key.is_empty()).then_some(key), dir).unwrap_or_default();
            j.0.insert(key.to_string(), png);
        }
        crate::support::png_pixels(&j.0[key], px).map(rgba).and_then(|p| {
            let (w, h) = (p.1, p.2);
            src(p, ratio()).map(|s| (s, w, h))
        })
    });
    JUMBO.with(|j| j.borrow_mut().1.insert(k, pic.clone()));
    pic
}

/// The shortcut arrow over an icon `w` × `h` points: its size in points and its picture, at the bottom-left
/// corner, as big as Windows draws its own at 100 % (100 px on a 256 icon, 40 on 96, 20 on 48, 13 on 32, 8 on 16).
pub(crate) fn badge(w: f32, h: f32) -> Option<(f32, ImageSrc)> {
    let (arrow, size) = super::state::store().with_untracked(|s| (s.prefs.link_arrow, s.prefs.link_size));
    let r = ratio();
    let n = (w.max(h) * r).round() as i32;
    let s = ((n as f64 * 0.39 + 1.5) * size as f64 / 100.0).round().clamp(4.0, n.max(4) as f64) as i32;
    let k = (arrow, s);
    let pic = match BADGE.with(|b| b.borrow().get(&k).cloned()) {
        Some(p) => p,
        None => {
            let p = crate::support::png_pixels(crate::support::ARROWS[(arrow as usize).min(9)], s).map(rgba).and_then(|p| src(p, r));
            BADGE.with(|b| b.borrow_mut().insert(k, p.clone()));
            p
        }
    }?;
    Some((s as f32 / r, pic))
}

// ---- folder kinds (`kind_icon`, `icon_key`, `both`, `want_kinds`, `got_kind`) -------------------------------

/// The Windows folders whose icons each kind wears (index 1 Pictures, 2 Videos, 3 Music, 4 Documents), and the
/// special folders that keep their own icon (Desktop, Downloads, Documents, Pictures, Music, Videos).
struct Known {
    kind_dirs: Vec<Option<String>>,
    special: HashSet<String>,
}
fn known() -> &'static Known {
    static K: LazyLock<Known> = LazyLock::new(|| {
        use windows::Win32::UI::Shell::*;
        let get = |id: &windows::core::GUID| unsafe {
            let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
            let s = p.to_string().ok();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
            s
        };
        let kind_dirs = vec![None, get(&FOLDERID_Pictures), get(&FOLDERID_Videos), get(&FOLDERID_Music), get(&FOLDERID_Documents)];
        let special = [&FOLDERID_Desktop, &FOLDERID_Downloads, &FOLDERID_Documents, &FOLDERID_Pictures, &FOLDERID_Music, &FOLDERID_Videos].into_iter().filter_map(get).map(|s| s.to_lowercase()).collect();
        Known { kind_dirs, special }
    });
    &K
}

/// The kind folders (Pictures, Videos, Music, Documents) by kind.
pub(crate) fn kind_dirs() -> &'static [Option<String>] {
    &known().kind_dirs
}

/// A row that wears its own shell icon: programs, shortcuts, icons, installers, screen savers; and in Home's lists
/// and for the special folders, the folder's own (`row`'s `own`).
pub(crate) fn is_own(path: &str, name: &str, is_dir: bool, in_list: bool) -> bool {
    if is_dir {
        in_list || known().special.contains(&path.to_lowercase())
    } else {
        matches!(crate::ext_of(name).as_deref(), Some("exe" | "lnk" | "ico" | "msi" | "scr"))
    }
}

/// The Windows folder (Videos, Pictures...) matching what a folder holds, when it holds one kind of file.
fn kind_icon(path: &str, is_dir: bool, in_list: bool) -> Option<String> {
    if !is_dir || in_list || known().special.contains(&path.to_lowercase()) {
        return None;
    }
    super::kinds::kind_of(path).and_then(|(k, _)| known().kind_dirs.get(k as usize)).cloned().flatten()
}

/// Both, on a tile: the kind's Windows folder and its kind.
pub(crate) fn both(path: &str, is_dir: bool, grid: bool, in_list: bool) -> Option<(String, u8)> {
    let fi = super::state::store().with_untracked(|s| s.prefs.folder_icons);
    if !grid || fi != 2 {
        return None;
    }
    Some((kind_icon(path, is_dir, in_list)?, super::kinds::kind_of(path)?.0))
}

/// The path whose shell icon a row wears: its own, or the Windows folder matching what the folder holds (a tile
/// shows what's inside instead, or both, as View > Icons… says).
pub(crate) fn icon_key(path: &str, is_dir: bool, grid: bool, in_list: bool) -> String {
    if both(path, is_dir, grid, in_list).is_some() {
        return format!("{}{path}", crate::support::BOTH);
    }
    let fi = super::state::store().with_untracked(|s| s.prefs.folder_icons);
    let kind = if grid { fi == 0 } else { fi != 1 };
    kind.then(|| kind_icon(path, is_dir, in_list)).flatten().unwrap_or_else(|| path.to_string())
}

thread_local! {
    /// Folders looked into this run (`kind_checked`), and those being looked into (`kind_pending`).
    static KIND: RefCell<(HashSet<String>, HashSet<String>)> = RefCell::new((HashSet::new(), HashSet::new()));
}

/// Look into the folders `dirs` (on screen) for what they hold, on a thread; the cached answer stands while the
/// folder's modified time is unchanged.
pub(crate) fn want_kinds(dirs: Vec<String>) {
    let todo: Vec<(String, Option<(u8, u64)>)> = KIND.with(|k| {
        let mut k = k.borrow_mut();
        let new: Vec<String> = dirs.into_iter().filter(|p| k.0.insert(p.clone())).collect();
        new.into_iter()
            .map(|p| {
                k.1.insert(p.clone());
                let c = super::kinds::kind_of(&p);
                (p, c)
            })
            .collect()
    });
    if todo.is_empty() {
        return;
    }
    let h = super::search::backend().handle();
    std::thread::spawn(move || {
        for (p, cached) in todo {
            let m = super::kinds::mtime_secs(&p);
            let k = match cached {
                Some((k, cm)) if cm == m => k,
                _ => crate::folder_kind(&h, &p),
            };
            post(Msg::Kind(p, k, m));
        }
    });
}

/// A folder's kind came in: kept (saved at most every 5 minutes while browsing). True when it wears a kind.
fn got_kind(p: String, k: u8, m: u64) -> bool {
    let empty = KIND.with(|kk| {
        let mut kk = kk.borrow_mut();
        kk.1.remove(&p);
        kk.1.is_empty()
    });
    let due = {
        let g = &mut *super::kinds::kinds();
        if g.map.len() > 200_000 {
            let all: Vec<String> = g.map.drain().map(|(p, _)| p).collect();
            g.changed.extend(all);
        }
        if g.map.insert(p.clone(), (k, m)) != Some((k, m)) {
            g.changed.push(p);
        }
        g.saved.elapsed() > Duration::from_secs(300)
    };
    if empty && due {
        std::thread::spawn(super::kinds::save);
    }
    k != 0
}
