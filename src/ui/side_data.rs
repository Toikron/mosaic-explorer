//! What the sidebar lists (`native_side.rs`: `Kind`, `Prefs`, `Item`, `build`, `known`, `drives`, `space`,
//! `usage_color`, `base`, `explorer_pins`, `quick_access`, `watch_pins`), unchanged: Explorer's places, Quick
//! access's pins, Bookmarks, the recent lists, the user's folders, This PC / Network / Linux, terminals, drives.

use std::collections::{HashMap, HashSet};
use std::ptr::null_mut;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{SHGetKnownFolderPath, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Profile, FOLDERID_Screenshots, FOLDERID_Videos, KF_FLAG_DEFAULT};
use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};

use crate::i18n::t;

/// Width (CSS px) of the panel, until its right edge is dragged; and how far it can be.
pub(crate) const WIDTH: i32 = 186;
pub(crate) const WIDTHS: (i32, i32) = (150, 480);

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Kind {
    Place,
    Pin,      // a folder pinned to Explorer's Quick access
    Head(u8), // Recent files (0) / folders (1), Bookmarks (2), This PC (3), Network (4), Linux (5), History (6): its
    // chevron folds the rows below (Bookmarks' whole row); the rest opens the place
    Child, // a recent file or folder, a place's drive or server, under its header
    Mark,  // a bookmarked file or folder, under Bookmarks; dropped there (never into it)
    Hist(usize), // one of the last operations, under History: its place in the history (for Undo)
    Drive, // at the bottom, with how full it is
    Sep,
}

/// What the panel shows: its right-click menu's choices, kept in the settings ("sidebar"), field for field.
#[derive(Clone, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct Prefs {
    pub recent_files: bool,
    pub recent_dirs: bool,
    pub open_files: bool, // unfolded
    pub open_dirs: bool,
    pub recent_n: usize,
    pub folders: bool,
    pub places: bool, // This PC, Network, Linux
    pub terminals: bool,
    pub drives: bool,
    pub bars: bool,
    pub compact: bool,
    pub hidden: Vec<String>, // targets, lowercased
    pub pins: Vec<String>,   // Mosaic's own pins, from before it used Quick access's: moved there once
    pub marks: bool,
    pub open_marks: bool,
    pub bookmarks: Vec<String>,
    pub open_places: [bool; 3], // This PC, Network, Linux unfolded
    pub history: bool,
    pub open_history: bool,
    pub width: i32,             // CSS px, as dragged
}
impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            recent_files: true,
            recent_dirs: true,
            open_files: false,
            open_dirs: false,
            recent_n: 5,
            folders: true,
            places: true,
            terminals: true,
            drives: true,
            bars: true,
            compact: false,
            hidden: Vec::new(),
            pins: Vec::new(),
            marks: false,
            open_marks: true,
            bookmarks: Vec::new(),
            open_places: [false; 3],
            history: true,
            open_history: true,
            width: WIDTH,
        }
    }
}
impl Prefs {
    /// The "Show" submenu's switches, by number.
    pub fn flag(&mut self, k: u8) -> &mut bool {
        match k {
            0 => &mut self.recent_files,
            1 => &mut self.recent_dirs,
            2 => &mut self.folders,
            3 => &mut self.places,
            4 => &mut self.terminals,
            5 => &mut self.drives,
            6 => &mut self.bars,
            8 => &mut self.history,
            _ => &mut self.marks,
        }
    }
    /// Header `k`'s rows unfolded (see [`Kind::Head`]).
    pub fn open(&mut self, k: u8) -> &mut bool {
        match k {
            0 => &mut self.open_files,
            1 => &mut self.open_dirs,
            2 => &mut self.open_marks,
            6 => &mut self.open_history,
            k => &mut self.open_places[(k as usize - 3).min(2)],
        }
    }
    pub fn is_open(&self, k: u8) -> bool {
        match k {
            0 => self.open_files,
            1 => self.open_dirs,
            2 => self.open_marks,
            6 => self.open_history,
            k => self.open_places[(k as usize - 3).min(2)],
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Item {
    pub kind: Kind,
    pub label: String,
    pub target: String,
    pub mosaic: bool,                 // a real folder: can be listed in Mosaic (else always Explorer's)
    pub icon: String,                 // what to take the icon from, when not `target`
    pub space: Option<(u64, u64)>,    // a drive's free and total bytes
}
impl Item {
    /// What its icon is kept under: where it comes from (Gallery and Pictures can open the same folder).
    pub fn ikey(&self) -> &str {
        if self.icon.is_empty() {
            &self.target
        } else {
            &self.icon
        }
    }
}

fn wz(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn special(label: &str, guid: &str) -> Item {
    Item { space: None, kind: Kind::Place, label: label.into(), target: format!("shell:::{{{guid}}}"), mosaic: false, icon: String::new() }
}

fn known(id: &windows::core::GUID, label: &str) -> Option<Item> {
    // SAFETY: the shell's string is freed once copied.
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        Some(Item { space: None, kind: Kind::Place, label: label.into(), target: path?, mosaic: true, icon: String::new() })
    }
}

/// Folders with a unique Windows icon of their own (lowercased paths), wherever they are listed.
fn special_dirs() -> HashSet<String> {
    [&FOLDERID_Desktop, &FOLDERID_Downloads, &FOLDERID_Documents, &FOLDERID_Pictures, &FOLDERID_Music, &FOLDERID_Videos].into_iter().filter_map(|id| known(id, "")).map(|i| i.target.to_lowercase()).collect()
}

/// A shell item's name, as `how` spells it.
unsafe fn item_name(it: &windows::Win32::UI::Shell::IShellItem, how: windows::Win32::UI::Shell::SIGDN) -> Option<String> {
    let p = it.GetDisplayName(how).ok()?;
    let s = p.to_string().ok();
    CoTaskMemFree(Some(p.0 as _));
    s
}

/// Explorer's Quick access entries that are folders pinned there (not its frequent ones), with their paths, in its
/// order. COM must be up on this thread.
unsafe fn qa_pinned() -> Vec<(windows::Win32::UI::Shell::IShellItem, String)> {
    qa_items(true)
}

/// Everything in Quick access that has a path (pinned, frequent and recent, or `pinned_only`), in its order.
unsafe fn qa_items(pinned_only: bool) -> Vec<(windows::Win32::UI::Shell::IShellItem, String)> {
    use windows::core::{w, Interface};
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::UI::Shell::PropertiesSystem::PSGetPropertyKeyFromName;
    use windows::Win32::UI::Shell::{BHID_EnumItems, IEnumShellItems, IShellItem, IShellItem2, SHCreateItemFromParsingName, SIGDN_FILESYSPATH};
    let mut out = Vec::new();
    let mut pinned = PROPERTYKEY::default();
    let Ok(qa) = PSGetPropertyKeyFromName(w!("System.Home.IsPinned"), &mut pinned).and_then(|_| SHCreateItemFromParsingName::<_, _, IShellItem>(w!("shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}"), None)) else { return out };
    let Ok(items) = qa.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) else { return out };
    loop {
        let mut one = [None];
        let Some(it) = items.Next(&mut one, None).ok().and(one[0].take()) else { break };
        let pin = !pinned_only || it.cast::<IShellItem2>().and_then(|i2| i2.GetBool(&pinned)).is_ok_and(|b| b.as_bool());
        // real folders only (not a library or the Recycle Bin)
        if let (true, Some(path)) = (pin, item_name(&it, SIGDN_FILESYSPATH)) {
            out.push((it, path));
        }
    }
    out
}

/// The paths in Quick access, for Home: asked of the shell directly (a PowerShell run for it took about a second).
pub(crate) fn quick_access_paths() -> Vec<String> {
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    // SAFETY: COM entered on this thread first.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        qa_items(false).into_iter().map(|(_, path)| path).collect()
    }
}

/// The folders pinned to Explorer's Quick access (its name, path): the sidebar's pins. Blocks (the shell can take a
/// moment): run it off the engine.
pub(crate) fn explorer_pins() -> Vec<(String, String)> {
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    // SAFETY: COM entered on this (pool) thread first.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        qa_pinned().into_iter().filter_map(|(it, path)| Some((item_name(&it, windows::Win32::UI::Shell::SIGDN_NORMALDISPLAY)?, path))).collect()
    }
}

/// Pin `dirs` to Explorer's Quick access (or unpin them) with its own menu's commands, off this thread (the shell
/// can take a moment); [`wait_pins`] hears of it.
pub(crate) fn quick_access(dirs: Vec<String>, pin: bool) {
    use windows::core::{s, PCWSTR};
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{BHID_SFUIObject, IContextMenu, IShellItem, SHCreateItemFromParsingName, CMF_NORMAL, CMINVOKECOMMANDINFO};
    use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL};
    // SAFETY: COM entered on the new thread; the menu is made and destroyed there.
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let qa = if pin { Vec::new() } else { qa_pinned() };
        for d in dirs {
            // unpinning is on Quick access's entry for the folder: the folder's own menu doesn't offer it
            let item = if pin { SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wz(&d).as_ptr()), None).ok() } else { qa.iter().find(|x| x.1.eq_ignore_ascii_case(&d)).map(|x| x.0.clone()) };
            let Some(cm) = item.and_then(|i| i.BindToHandler::<_, IContextMenu>(None, &BHID_SFUIObject).ok()) else { continue };
            let Ok(menu) = CreatePopupMenu() else { continue };
            if cm.QueryContextMenu(menu, 0, 1, 0x7fff, CMF_NORMAL).is_ok() {
                let ci = CMINVOKECOMMANDINFO { cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32, lpVerb: if pin { s!("pintohome") } else { s!("unpinfromhome") }, nShow: SW_SHOWNORMAL.0, ..Default::default() };
                let _ = cm.InvokeCommand(&ci);
            }
            let _ = DestroyMenu(menu);
        }
    });
}

/// Blocks until Explorer saves its Quick access list again (pins and frequent folders): its jump list's file
/// changed. False if the folder can't be watched.
pub(crate) fn wait_pins() -> bool {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification, FILE_NOTIFY_CHANGE_LAST_WRITE};
    use windows_sys::Win32::System::Threading::{WaitForSingleObject, INFINITE};
    let dir = recent_dir() + r"\AutomaticDestinations";
    let file = std::path::Path::new(&dir).join("f01b4d95cf55d32a.automaticDestinations-ms"); // Explorer's own jump list
    // SAFETY: a change handle waited on and closed on this thread.
    unsafe {
        let h = FindFirstChangeNotificationW(wz(&dir).as_ptr(), 0, FILE_NOTIFY_CHANGE_LAST_WRITE);
        if h == INVALID_HANDLE_VALUE {
            return false;
        }
        // other apps' lists live there too: only Explorer's counts
        let stamp = || std::fs::metadata(&file).and_then(|m| m.modified()).ok();
        let last = stamp();
        let mut ok = false;
        while WaitForSingleObject(h, INFINITE) == 0 && FindNextChangeNotification(h) != 0 {
            if stamp() != last {
                ok = true;
                break;
            }
        }
        FindCloseChangeNotification(h);
        ok
    }
}

/// Windows' Recent folder: its clock icon is the Recent lists'.
pub(crate) fn recent_dir() -> String {
    std::path::PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join(r"Microsoft\Windows\Recent").to_string_lossy().into_owned()
}

/// Fixed and removable drives, as "Label (C:)"; the label is the volume's, else "Local Disk". Can block on a
/// sleeping disk: run it off the engine.
pub(crate) fn drives() -> Vec<Item> {
    // SAFETY: plain calls with buffers of the sizes given.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u32)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let root = format!("{}:\\", (b'A' + i as u8) as char);
            let w = wz(&root);
            if !matches!(unsafe { GetDriveTypeW(w.as_ptr()) }, 2 | 3) {
                return None; // removable, fixed: the others (network, optical) can block on a dead share or empty tray
            }
            let mut name = [0u16; 261];
            let ok = unsafe { GetVolumeInformationW(w.as_ptr(), name.as_mut_ptr(), 261, null_mut(), null_mut(), null_mut(), null_mut(), 0) };
            let n = name.iter().position(|&c| c == 0).unwrap_or(0);
            let vol = if ok != 0 && n > 0 { String::from_utf16_lossy(&name[..n]) } else { t("side.local_disk").to_string() };
            Some(Item { kind: Kind::Drive, label: format!("{vol} ({}:)", &root[..1]), space: space(&root), target: root, mosaic: true, icon: String::new() })
        })
        .collect()
}

/// A drive's free and total bytes.
pub(crate) fn space(root: &str) -> Option<(u64, u64)> {
    let (mut free, mut total) = (0u64, 0u64);
    // SAFETY: out-pointers to locals.
    (unsafe { GetDiskFreeSpaceExW(wz(root).as_ptr(), &mut free, &mut total, null_mut()) } != 0 && total > 0).then_some((free, total))
}

/// Whether drive `root` is removable (it can be ejected).
pub(crate) fn removable(root: &str) -> bool {
    // SAFETY: a plain call with a terminated string.
    unsafe { GetDriveTypeW(wz(root).as_ptr()) == 2 }
}

/// A usage bar's colour for a drive `used` full (0..1): green, through yellow and orange, to red when nearly full.
pub(crate) fn usage_color(used: f32) -> u32 {
    const STOPS: [(f32, u32); 4] = [(0.0, 0x2EA043), (0.65, 0xD4A72C), (0.82, 0xE8803A), (0.95, 0xE5534B)];
    let k = STOPS.iter().rposition(|s| used >= s.0).unwrap_or(0);
    match STOPS.get(k + 1) {
        Some(&(b, cb)) => super::theme::mix(STOPS[k].1, cb, ((used - STOPS[k].0) / (b - STOPS[k].0)) as f64),
        None => STOPS[k].1,
    }
}

fn sep() -> Item {
    Item { space: None, kind: Kind::Sep, label: String::new(), target: String::new(), mosaic: false, icon: String::new() }
}

/// A path's last part; a drive's or a share's top whole.
pub(crate) fn base(p: &str) -> String {
    let t = p.trim_end_matches('\\');
    let share_top = t.starts_with(r"\\") && t.matches('\\').count() <= 3;
    match t.rsplit_once('\\') {
        Some((_, b)) if !b.is_empty() && !share_top => b.to_string(),
        _ => p.to_string(),
    }
}

/// Every row, top to bottom: the places, then the groups the settings switch on, the drives last.
pub(crate) fn build(p: &Prefs, drv: &[Item], kids: &HashMap<String, Vec<(String, String)>>) -> Vec<Item> {
    // Home and Gallery are virtual shell folders; browse their real folders (profile, Pictures) but keep Explorer's icons
    let place = |label: &str, guid: &str, id: &windows::core::GUID| {
        let mut it = known(id, label).unwrap_or_else(|| special(label, guid));
        it.icon = format!("shell:::{{{guid}}}");
        it
    };
    let all = Item { space: None, kind: Kind::Place, label: t("side.all").into(), target: "all:".into(), mosaic: true, icon: "shell:::{031E4825-7B94-4dc3-B131-E946B44C8DD5}".into() };
    let mut v = vec![all, place(t("side.home"), "F874310E-B6B7-47DC-BC84-B9E6B38F5903", &FOLDERID_Profile), place(t("side.gallery"), "E88865EA-0E1C-4E20-9AA6-EDCD0212C87C", &FOLDERID_Pictures)];
    v[1].target = "home:".into(); // Explorer's Home is the Quick access list, not the profile folder
    // Gallery opens on the screenshots, the pictures most looked for
    if let Some(sc) = known(&FOLDERID_Screenshots, "").filter(|i| std::path::Path::new(&i.target).is_dir()) {
        v[2].target = sc.target;
    }
    // the folders pinned to Explorer's Quick access (but those shown below anyway)
    let below = if p.folders { special_dirs() } else { HashSet::new() };
    let qa = kids.get("qa:").into_iter().flatten().filter(|(_, d)| !below.contains(&d.to_lowercase()));
    v.extend(qa.map(|(label, d)| Item { space: None, kind: Kind::Pin, label: label.clone(), target: d.clone(), mosaic: true, icon: String::new() }));
    if p.marks {
        // the star of Explorer's Favorites
        let star = "shell:::{323CA680-C24D-4099-B94D-446DD2D7249E}".into();
        v.push(Item { space: None, kind: Kind::Head(2), label: t("side.bookmarks").into(), target: "marks:".into(), mosaic: false, icon: star });
        if p.open_marks {
            v.extend(p.bookmarks.iter().map(|f| Item { space: None, kind: Kind::Mark, label: base(f), target: f.clone(), mosaic: std::path::Path::new(f).is_dir(), icon: String::new() }));
            if p.bookmarks.is_empty() {
                v.push(Item { space: None, kind: Kind::Mark, label: t("side.marks_empty").into(), target: String::new(), mosaic: false, icon: String::new() });
            }
        }
    }
    for (dirs, on, open, label, q) in [(false, p.recent_files, p.open_files, "side.recent_files", "recent:"), (true, p.recent_dirs, p.open_dirs, "side.recent_folders", "recent-dirs:")] {
        if !on {
            continue;
        }
        // the shell has no icon for Recent folders: the Recent folder's clock, for both
        v.push(Item { space: None, kind: Kind::Head(dirs as u8), label: t(label).into(), target: q.into(), mosaic: true, icon: recent_dir() });
        if open {
            let n = v.len();
            v.extend(crate::recent::list(dirs, p.recent_n).into_iter().map(|f| Item { space: None, kind: Kind::Child, label: base(&f), target: f, mosaic: dirs, icon: String::new() }));
            if v.len() == n {
                // a row that does nothing, so an open header doesn't look broken
                v.push(Item { space: None, kind: Kind::Child, label: t("side.none_yet").into(), target: String::new(), mosaic: false, icon: String::new() });
            }
        }
    }
    // what was done last: each shown where it is now (a deleted one: the History window), the header opens it
    if p.history {
        v.push(Item { space: None, kind: Kind::Head(6), label: t("menu.history").into(), target: "history:".into(), mosaic: true, icon: recent_dir() });
        if p.open_history {
            let n = v.len();
            v.extend(super::history::latest(p.recent_n).into_iter().map(|(label, path, at)| {
                let target = if path.is_empty() { "history:".into() } else { format!("hist:{path}") };
                Item { space: None, kind: Kind::Hist(at), label, target, mosaic: true, icon: if path.is_empty() { recent_dir() } else { path } }
            }));
            if v.len() == n {
                v.push(Item { space: None, kind: Kind::Child, label: t("status.nothing_undo").into(), target: String::new(), mosaic: false, icon: String::new() });
            }
        }
    }
    v.push(sep());
    v.extend(
        [
            known(&FOLDERID_Desktop, t("side.desktop")),
            known(&FOLDERID_Downloads, t("side.downloads")),
            known(&FOLDERID_Documents, t("side.documents")),
            known(&FOLDERID_Pictures, t("side.pictures")),
            known(&FOLDERID_Music, t("side.music")),
            known(&FOLDERID_Videos, t("side.videos")),
        ]
        .into_iter()
        .flatten()
        .filter(|_| p.folders),
    );
    v.push(sep());
    // listed in Mosaic too, by asking the file system (`crate::direct`); Explorer's icons
    // each unfolds, as Explorer's, into its drives, servers or distributions
    if p.places {
        let wsl = std::path::Path::new(r"C:\Windows\System32\wsl.exe").exists();
        let all = [("side.this_pc", "pc:", "20D04FE0-3AEA-1069-A2D8-08002B30309D"), ("side.network", "net:", "F02C1A0D-BE21-4350-88B0-7367FC96EF3C"), ("side.linux", "linux:", "B2B4A4D1-2754-4140-A2EB-9A76D9D7CDC6")];
        for (k, (label, q, guid)) in all.into_iter().enumerate().filter(|&(k, _)| k < 2 || wsl) {
            v.push(Item { kind: Kind::Head(3 + k as u8), target: q.into(), mosaic: true, icon: format!("shell:::{{{guid}}}"), ..special(t(label), guid) });
            if !p.open_places[k] || p.hidden.contains(&q.to_string()) {
                continue;
            }
            match kids.get(q) {
                Some(rows) if rows.is_empty() => v.push(Item { space: None, kind: Kind::Child, label: t("side.empty").into(), target: String::new(), mosaic: false, icon: String::new() }),
                Some(rows) => v.extend(rows.iter().map(|(name, path)| Item { space: None, kind: Kind::Child, label: name.clone(), target: path.clone(), mosaic: true, icon: String::new() })),
                None => {} // being read
            }
        }
    }
    // terminals: open in the selected / current folder (`go_place` resolves it)
    v.push(sep());
    let ps = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";
    let cmd = r"C:\Windows\System32\cmd.exe";
    for (label, spec, icon) in [("PowerShell", "ps", ps), ("PowerShell (Admin)", "ps:admin", ps), ("Command Prompt", "cmd", cmd), ("Command Prompt (Admin)", "cmd:admin", cmd)].into_iter().filter(|_| p.terminals) {
        v.push(Item { space: None, kind: Kind::Place, label: label.into(), target: format!("term:{spec}"), mosaic: false, icon: icon.into() });
    }
    // the drives, last: held to the panel's bottom when there's room (see `rows`)
    if p.drives && !drv.is_empty() {
        v.push(sep());
        v.extend(drv.iter().cloned());
    }
    v.retain(|i| i.kind == Kind::Sep || !p.hidden.contains(&i.target.to_lowercase()));
    // no line first, last, or after another (a group switched off or hidden whole)
    let mut out: Vec<Item> = Vec::with_capacity(v.len());
    for i in v {
        if i.kind != Kind::Sep || out.last().is_some_and(|l| l.kind != Kind::Sep) {
            out.push(i);
        }
    }
    if out.last().is_some_and(|l| l.kind == Kind::Sep) {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_rows_name_is_its_last_part() {
        use super::base;
        assert_eq!(base(r"C:\Users\me\Pictures"), "Pictures");
        assert_eq!(base(r"C:\Users\me\notes.txt"), "notes.txt");
        assert_eq!(base(r"D:\"), r"D:\");
        assert_eq!(base(r"\\nas\share"), r"\\nas\share");
        assert_eq!(base(r"\\nas\share\photos"), "photos");
    }

    #[test]
    fn usage_goes_green_to_red() {
        use super::usage_color as c;
        assert_eq!(c(0.0), 0x2EA043);
        assert_eq!(c(0.65), 0xD4A72C);
        assert_eq!(c(1.0), 0xE5534B);
        let r = |v: u32| v >> 16;
        assert!(r(c(0.3)) > r(c(0.0)) && r(c(0.9)) > r(c(0.7))); // redder as it fills
    }
}
