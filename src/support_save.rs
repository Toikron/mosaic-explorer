//! Mosaic in place of programs' file windows: Save, Open (upload) and Select folder. `mosaic-dialogs.exe --dialogs`
//! waits for Windows' file dialog to be created in a program the rules allow (Tools > File windows…, see
//! native_apps.rs), makes it invisible at once and opens a Mosaic window
//! (`--save <dialog>`) with a bar along the bottom: name, type, Save/Open/Select folder, Cancel. The answer is typed
//! into the hidden dialog as full paths and its own button pressed, so Firefox sees an ordinary pick. Whatever goes
//! wrong, the real dialog is shown again.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use windows_sys::Win32::System::Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
use windows_sys::Win32::System::Threading::{AttachThreadInput, CreateEventW, GetCurrentThreadId, INFINITE, OpenEventW, OpenProcess, QueryFullProcessImageNameW, SetEvent, EVENT_MODIFY_STATE, PROCESS_QUERY_LIMITED_INFORMATION};
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};

use super::*;

/// Set while the watcher runs (it creates it); setting it stops the watcher.
const STOP: &str = "Local\\MosaicSaveDialogsStop";
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "Mosaic Save window";
/// The dialog's marks while hidden: see-through, and no taskbar or Alt+Tab entry.
const MARK: i32 = (WS_EX_LAYERED | WS_EX_TOOLWINDOW) as i32;

static ON: AtomicBool = AtomicBool::new(false);
pub(crate) static DIR: Mutex<String> = Mutex::new(String::new());

// ---- another process's dialog -------------------------------------------------------------------------------

/// A message to a window of another process: never waits on one that hangs.
pub(crate) unsafe fn send(h: HWND, m: u32, wp: usize, l: isize) -> isize {
    let mut r = 0usize;
    SendMessageTimeoutW(h, m, wp, l, SMTO_ABORTIFHUNG, 2000, &mut r);
    r as isize
}

pub(crate) unsafe fn text(h: HWND) -> String {
    let mut b = vec![0u16; 1024];
    let n = send(h, WM_GETTEXT, b.len(), b.as_mut_ptr() as isize).clamp(0, 1023) as usize;
    String::from_utf16_lossy(&b[..n])
}

unsafe fn class(h: HWND) -> String {
    let mut b = [0u16; 64];
    let n = GetClassNameW(h, b.as_mut_ptr(), 64);
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}

/// The first window under `parent` (at any depth) that `f` accepts.
unsafe fn find(parent: HWND, f: &dyn Fn(HWND) -> bool) -> HWND {
    unsafe extern "system" fn each(c: HWND, l: LPARAM) -> BOOL {
        let s = &mut *(l as *mut (&dyn Fn(HWND) -> bool, HWND));
        if (s.0)(c) {
            s.1 = c;
            return 0;
        }
        1
    }
    let mut s: (&dyn Fn(HWND) -> bool, HWND) = (f, null_mut());
    EnumChildWindows(parent, Some(each), &mut s as *mut _ as LPARAM);
    s.1
}

/// The program file (full path) of the process that owns `h`.
pub(crate) unsafe fn exe_of(h: HWND) -> String {
    let mut pid = 0;
    GetWindowThreadProcessId(h, &mut pid);
    let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if p.is_null() {
        return String::new();
    }
    let mut b = [0u16; 1024];
    let mut n = b.len() as u32;
    let ok = QueryFullProcessImageNameW(p, 0, b.as_mut_ptr(), &mut n) != 0;
    CloseHandle(p);
    if !ok {
        return String::new();
    }
    String::from_utf16_lossy(&b[..n as usize])
}

/// A program's file name, as the rules know it: `firefox.exe`.
pub(crate) fn exe_name(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or_default().to_ascii_lowercase()
}

/// What a program calls itself ("Google Chrome"), else its file name without ".exe", capitalised.
pub(crate) fn program_name(path: &str) -> String {
    use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
    unsafe {
        let p = wz(path);
        let n = GetFileVersionInfoSizeW(p.as_ptr(), null_mut());
        let mut b = vec![0u8; n as usize];
        if n > 0 && GetFileVersionInfoW(p.as_ptr(), 0, n, b.as_mut_ptr() as *mut c_void) != 0 {
            let (mut v, mut len): (*mut c_void, u32) = (null_mut(), 0);
            if VerQueryValueW(b.as_ptr() as *const c_void, wz("\\VarFileInfo\\Translation").as_ptr(), &mut v, &mut len) != 0 && len >= 4 {
                let tr = std::ptr::read_unaligned(v as *const [u16; 2]);
                let key = format!("\\StringFileInfo\\{:04x}{:04x}\\FileDescription", tr[0], tr[1]);
                if VerQueryValueW(b.as_ptr() as *const c_void, wz(&key).as_ptr(), &mut v, &mut len) != 0 && len > 1 {
                    let s = String::from_utf16_lossy(std::slice::from_raw_parts(v as *const u16, len as usize - 1));
                    if !s.trim().is_empty() {
                        return s.trim().to_string();
                    }
                }
            }
        }
    }
    let stem = exe_name(path);
    let mut c = stem.trim_end_matches(".exe").chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// A Save dialog's own controls. Windows puts them in `FloatNotifySink`s: the combo box with an Edit in it is the
/// name, the other the types. An Open dialog has neither (its name box is a `ComboBoxEx32`).
pub(crate) struct Parts {
    pub(crate) name_box: HWND,
    pub(crate) name: HWND,
    pub(crate) types: HWND,
}

/// What a file dialog asks for.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    Save,
    Open,
    Folder,
}

/// Told by the name box (measured on Windows 11): a Save dialog's is in a `FloatNotifySink` (see `parts`), an Open
/// dialog's is a `ComboBoxEx32` (1148), a folder picker's a plain Edit (1152). A Save dialog has neither of the last two.
unsafe fn kind_now(dlg: HWND) -> Option<Kind> {
    let shown = |id: i32, cls: &str| !find(dlg, &|c| GetDlgCtrlID(c) == id && class(c) == cls && IsWindowVisible(c) != 0).is_null();
    if parts(dlg).is_some() {
        Some(Kind::Save)
    } else if shown(1148, "ComboBoxEx32") {
        Some(Kind::Open)
    } else if shown(1152, "Edit") {
        Some(Kind::Folder)
    } else {
        None
    }
}

/// The Open or folder dialog's name box (an Edit either way).
pub(crate) unsafe fn name_edit(dlg: HWND) -> HWND {
    let open = find(dlg, &|c| GetDlgCtrlID(c) == 1148 && class(c) == "ComboBoxEx32");
    if open.is_null() {
        find(dlg, &|c| GetDlgCtrlID(c) == 1152 && class(c) == "Edit")
    } else {
        find(open, &|c| class(c) == "Edit")
    }
}

pub(crate) unsafe fn parts(dlg: HWND) -> Option<Parts> {
    let combo = |edit: bool| find(dlg, &|c| class(c) == "ComboBox" && class(GetParent(c)) == "FloatNotifySink" && find(c, &|e| class(e) == "Edit").is_null() != edit);
    let name_box = combo(true);
    if name_box.is_null() {
        return None;
    }
    Some(Parts { name_box, name: find(name_box, &|e| class(e) == "Edit"), types: combo(false) })
}

/// Invisible, off the taskbar. False when Windows refuses (an app run as administrator): it is left as it is.
unsafe fn hide(h: HWND) -> bool {
    SetLastError(0);
    let ex = GetWindowLongW(h, GWL_EXSTYLE);
    if SetWindowLongW(h, GWL_EXSTYLE, ex | MARK) == 0 && GetLastError() != 0 {
        return false;
    }
    SetLayeredWindowAttributes(h, 0, 0, LWA_ALPHA) != 0
}

fn hidden(h: HWND) -> bool {
    unsafe { IsWindow(h) != 0 && GetWindowLongW(h, GWL_EXSTYLE) & WS_EX_TOOLWINDOW as i32 != 0 }
}

/// A dialog that is no file window, back as it was: where it is, its focus its own.
/// ponytail: an unowned one may miss its taskbar button (WS_EX_TOOLWINDOW came off while shown); none seen so far.
unsafe fn reveal(h: HWND) {
    SetWindowLongW(h, GWL_EXSTYLE, GetWindowLongW(h, GWL_EXSTYLE) & !MARK);
    SetWindowPos(h, null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
    RedrawWindow(h, null(), null_mut(), RDW_ERASE | RDW_INVALIDATE | RDW_FRAME | RDW_ALLCHILDREN);
}

/// The dialog back on screen, centred over its app's window, in front.
pub(crate) unsafe fn unhide(h: HWND) {
    if !hidden(h) {
        return;
    }
    SetWindowLongW(h, GWL_EXSTYLE, GetWindowLongW(h, GWL_EXSTYLE) & !MARK);
    let (mut d, mut o): (RECT, RECT) = (zeroed(), zeroed());
    GetWindowRect(h, &mut d);
    let owner = GetWindow(h, GW_OWNER);
    if !owner.is_null() && GetWindowRect(owner, &mut o) != 0 {
        // centred over the app's window, kept on its screen (the dialog may be the wider of the two)
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST), &mut mi);
        let a = mi.rcWork;
        let (w, ht) = (d.right - d.left, d.bottom - d.top);
        let x = ((o.left + o.right - w) / 2).min(a.right - w).max(a.left);
        let y = ((o.top + o.bottom - ht) / 2).min(a.bottom - ht).max(a.top);
        SetWindowPos(h, null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
    }
    RedrawWindow(h, null(), null_mut(), RDW_ERASE | RDW_INVALIDATE | RDW_FRAME | RDW_ALLCHILDREN);
    front(h);
}

/// `h` to the front. A background process may not take the foreground on its own: it borrows the right from the
/// window that has it, by sharing its input for a moment (measured: plain SetForegroundWindow fails half the time).
pub(crate) unsafe fn front(h: HWND) {
    if SetForegroundWindow(h) != 0 && GetForegroundWindow() == h {
        return;
    }
    let fg = GetWindowThreadProcessId(GetForegroundWindow(), null_mut());
    let me = GetCurrentThreadId();
    let joined = fg != me && AttachThreadInput(me, fg, 1) != 0;
    BringWindowToTop(h);
    SetForegroundWindow(h);
    if joined {
        AttachThreadInput(me, fg, 0);
    }
}

// ---- the watcher: mosaic-dialogs.exe --dialogs ----------------------------------------------------------------

/// Runs till `stop()`: no window, no timer; Windows calls it when a window is created.
pub fn watch_main() {
    unsafe {
        let ev = CreateEventW(null(), 0, 0, wz(STOP).as_ptr());
        if ev.is_null() || GetLastError() == ERROR_ALREADY_EXISTS {
            return; // one is running
        }
        // out of context (nothing loaded into the apps), this process's own windows skipped
        SetWinEventHook(EVENT_OBJECT_CREATE, EVENT_OBJECT_CREATE, null_mut(), Some(created), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        let mut msg: MSG = zeroed();
        loop {
            if MsgWaitForMultipleObjects(1, &ev, 0, INFINITE, QS_ALLINPUT) == WAIT_OBJECT_0 {
                return;
            }
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
        }
    }
}

unsafe extern "system" fn created(_: HWINEVENTHOOK, _: u32, h: HWND, obj: i32, child: i32, _: u32, _: u32) {
    // a top-level dialog: Windows' file windows are of this class (as are message boxes and the like)
    if obj != OBJID_WINDOW || child != 0 || h.is_null() || class(h) != "#32770" {
        return;
    }
    let path = exe_of(h);
    let exe = exe_name(&path);
    if exe.is_empty() || exe == "mosaic.exe" {
        return; // Mosaic's own ("Add program…" picks a program in Windows' window)
    }
    // Shift held: the Windows dialog, this once
    let wanted = !super::key_down(VK_SHIFT) && current_rules().wants(&exe);
    if !wanted && programs().iter().any(|p| exe_name(p) == exe) {
        return;
    }
    let h = h as isize;
    // hide() sends the app's window messages and waits for them: on a thread of its own, so an app that hangs
    // stalls only its own dialog, never this hook (it used to, and every file window after it went untaken)
    std::thread::spawn(move || unsafe {
        let h = h as HWND;
        if wanted && hide(h) {
            take(h, &path);
        } else if item(h) {
            add_program(&path); // a program that opens file windows: listed, to be switched on
        }
    });
}

/// Waits for `dlg` to show (its controls made, the app has filled them in by then): whether it is a file window as
/// Windows makes them today (not a message box, nor the old-style file dialog).
unsafe fn item(dlg: HWND) -> bool {
    let t = Instant::now();
    while IsWindow(dlg) != 0 && IsWindowVisible(dlg) == 0 && t.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(5));
    }
    IsWindow(dlg) != 0 && !find(dlg, &|c| class(c) == "DUIViewWndClassName").is_null()
}

/// What a file window asks for (None: not one). Its own controls come a moment after it shows.
pub(crate) unsafe fn kind(dlg: HWND) -> Option<Kind> {
    if !item(dlg) {
        return None;
    }
    let t = Instant::now();
    let mut k = kind_now(dlg);
    while k.is_none() && IsWindow(dlg) != 0 && t.elapsed() < Duration::from_millis(400) {
        std::thread::sleep(Duration::from_millis(10));
        k = kind_now(dlg);
    }
    k.filter(|_| IsWindow(dlg) != 0)
}

/// A dialog just hidden: if it is a file dialog, a picker answers it; anything else is shown again at once.
unsafe fn take(dlg: HWND, path: &str) {
    if !item(dlg) {
        return reveal(dlg);
    }
    add_program(path);
    // the picker starts while the dialog's own controls are still coming, so both are ready at about the same
    // time; if it isn't a file window after all, the picker finds the same as below and quits without a window
    let exe = std::env::current_exe().map(|p| p.with_file_name("mosaic.exe"));
    let picker = exe.and_then(|e| std::process::Command::new(e).args(["--save", &(dlg as isize).to_string()]).spawn());
    if kind(dlg).is_none() {
        return unhide(dlg);
    }
    let Ok(mut picker) = picker else { return unhide(dlg) };
    SetWindowPos(dlg, null_mut(), -32000, -32000, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE); // out of the way of clicks
    // no window within 3 s: something is wrong, the real dialog it is
    let t = Instant::now();
    loop {
        if picker.try_wait().ok().flatten().is_some() {
            break;
        }
        if t.elapsed() > Duration::from_secs(3) && !has_window(picker.id()) {
            let _ = picker.kill();
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    // the picker is gone (crashed, killed, or done): a dialog it didn't answer comes back
    if IsWindow(dlg) != 0 {
        unhide(dlg);
    }
}

pub(crate) fn pid_of(h: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, &mut pid) };
    pid
}

// ---- turning it on and off (Tools menu) --------------------------------------------------------------------

/// Which programs' file windows Mosaic answers: every one, or (custom) every one but those switched off. In the
/// settings as "dialog_apps"; until changed there, every one.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct Rules {
    pub custom: bool,
    pub apps: std::collections::BTreeMap<String, bool>, // by program file name, lowercase; kept while All is chosen
}

impl Rules {
    pub fn wants(&self, exe: &str) -> bool {
        !self.custom || self.apps.get(exe).copied().unwrap_or(true)
    }
}

fn rules_from(st: &HashMap<String, String>) -> Rules {
    st.get("dialog_apps").and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default()
}

static RULES: Mutex<Rules> = Mutex::new(Rules { custom: false, apps: std::collections::BTreeMap::new() });

pub(crate) fn rules() -> Rules {
    RULES.lock().unwrap().clone()
}

/// Changed in Tools > File windows…: saved at once, the watcher reads it from there.
pub(crate) fn set_rules(r: Rules) {
    *RULES.lock().unwrap() = r; // saved by the window that changed them
}

pub(crate) fn rules_json() -> String {
    serde_json::to_string(&*RULES.lock().unwrap()).unwrap_or_default()
}

/// The watcher's copy of the rules: the settings read again only when the file changed.
fn current_rules() -> Rules {
    static SEEN: Mutex<Option<(std::time::SystemTime, Rules)>> = Mutex::new(None);
    let at = std::fs::metadata(settings_path()).and_then(|m| m.modified()).ok();
    let mut seen = SEEN.lock().unwrap();
    match (&*seen, at) {
        (Some((t, r)), Some(at)) if *t == at => r.clone(),
        _ => {
            let r = rules_from(&load_settings());
            *seen = at.map(|at| (at, r.clone()));
            r
        }
    }
}

/// Programs seen opening a file window, or added by hand: full paths, one a line.
fn programs_file() -> std::path::PathBuf {
    settings_path().with_file_name("dialog-programs.txt")
}

pub(crate) fn programs() -> Vec<String> {
    std::fs::read_to_string(programs_file()).unwrap_or_default().lines().filter(|l| !l.trim().is_empty()).map(String::from).collect()
}

/// Listed, once (a line added: a few bytes, and only for a program not listed yet).
pub(crate) fn add_program(path: &str) {
    use std::io::Write;
    let exe = exe_name(path);
    if exe.is_empty() || programs().iter().any(|p| exe_name(p) == exe) {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(programs_file()) {
        let _ = writeln!(f, "{path}");
    }
}

pub(crate) fn remove_program(exe: &str) {
    let rest: Vec<String> = programs().into_iter().filter(|p| exe_name(p) != exe).collect();
    let _ = crate::write_safe(programs_file(), rest.iter().map(|p| format!("{p}\n")).collect::<String>());
}

/// Where a program not seen yet lives, if it registered itself (App Paths): firefox.exe before Firefox's first file window.
pub(crate) fn app_path(exe: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let key = wz(&format!("Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\{exe}"));
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].into_iter().find_map(|root| unsafe {
        let mut b = [0u16; 1024];
        let mut n = (b.len() * 2) as u32;
        (RegGetValueW(root, key.as_ptr(), null(), RRF_RT_REG_SZ, null_mut(), b.as_mut_ptr() as *mut c_void, &mut n) == 0).then(|| {
            let s = String::from_utf16_lossy(&b[..(n as usize / 2).saturating_sub(1)]);
            s.trim_matches('"').to_string()
        })
    })
}

pub(crate) fn load(st: &HashMap<String, String>) {
    *RULES.lock().unwrap() = rules_from(st);
    ON.store(st.get("save_dialog").is_none_or(|v| v == "1"), Ordering::Relaxed); // on until turned off
    *DIR.lock().unwrap() = st.get("save_dir").cloned().unwrap_or_default();
    // folders and Win+E to Mosaic until turned off; only the installed app, not a build elsewhere
    let active = std::env::args().any(|a| a == "--save"); // this process answers a dialog
    let installed = std::env::var_os("ProgramFiles").is_some_and(|pf| std::env::current_exe().is_ok_and(|p| p.starts_with(pf)));
    if !st.contains_key("explorer") && installed && !active {
        set_explorer(true);
    }
    if ON.load(Ordering::Relaxed) && !active {
        register(); // the first time
        start(); // after an update, or if it was ended
    }
}

/// The folder last saved to, for when the dialog doesn't say.
pub(crate) fn last_dir() -> String {
    DIR.lock().unwrap().clone()
}

pub(crate) fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

pub(crate) fn set_on(v: bool) {
    ON.store(v, Ordering::Relaxed);
    let key = wz(RUN_KEY);
    let name = wz(RUN_VALUE);
    unsafe {
        if v {
            register();
            start();
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr());
            let ev = OpenEventW(EVENT_MODIFY_STATE, 0, wz(STOP).as_ptr());
            if !ev.is_null() {
                SetEvent(ev);
                CloseHandle(ev);
            }
        }
    }
}

/// Started with Windows: written only when it is not there yet (no write each launch).
fn register() {
    use windows_sys::Win32::System::Registry::{RegGetValueW, RRF_RT_REG_SZ};
    let (key, name) = (wz(RUN_KEY), wz(RUN_VALUE));
    let Ok(exe) = super::dialogs_exe() else { return };
    let cmd = format!("\"{}\" --dialogs", exe.display());
    unsafe {
        let mut b = [0u16; 1024];
        let mut n = (b.len() * 2) as u32;
        if RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, null_mut(), b.as_mut_ptr() as *mut c_void, &mut n) == 0
            && String::from_utf16_lossy(&b[..(n as usize / 2).saturating_sub(1)]) == cmd
        {
            return;
        }
        let cmd = wz(&cmd);
        RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, cmd.as_ptr() as *const c_void, (cmd.len() * 2) as u32);
    }
}

fn start() {
    if unsafe { running() } {
        return;
    }
    if let Ok(exe) = super::dialogs_exe() {
        let _ = std::process::Command::new(exe).arg("--dialogs").spawn();
    }
}

unsafe fn running() -> bool {
    let ev = OpenEventW(EVENT_MODIFY_STATE, 0, wz(STOP).as_ptr());
    !ev.is_null() && CloseHandle(ev) != 0
}

/// The user's own folders, Downloads first, wherever they are.
pub(crate) fn user_dirs() -> Vec<String> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Profile, FOLDERID_Videos, KF_FLAG_DEFAULT};
    [&FOLDERID_Downloads, &FOLDERID_Desktop, &FOLDERID_Documents, &FOLDERID_Pictures, &FOLDERID_Music, &FOLDERID_Videos, &FOLDERID_Profile]
        .into_iter()
        .filter_map(|id| unsafe {
            let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, windows::Win32::Foundation::HANDLE::default()).ok()?;
            let path = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as _));
            path
        })
        .collect()
}

/// Whether process `pid` shows a top-level window (the picker's own, once it is up).
fn has_window(pid: u32) -> bool {
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        let (pid, found) = &mut *(l as *mut (u32, bool));
        if IsWindowVisible(h) != 0 && pid_of(h) == *pid {
            *found = true;
            return 0;
        }
        1
    }
    let mut st = (pid, false);
    unsafe { EnumWindows(Some(each), &mut st as *mut _ as LPARAM) };
    st.1
}

/// The folder the dialog opened in. Its address bar shows a path, or for the user's own folders just their name.
pub(crate) unsafe fn dialog_dir(dlg: HWND) -> Option<String> {
    let bar = find(dlg, &|c| GetDlgCtrlID(c) == 1001 && class(c) == "ToolbarWindow32");
    let s = text(bar);
    let shown = s.split_once(": ").map_or(s.as_str(), |x| x.1).trim();
    if shown.contains(":\\") && std::path::Path::new(shown).is_dir() {
        return Some(shown.to_string());
    }
    user_dirs().into_iter().find(|d| {
        let mut fi: SHFILEINFOW = zeroed();
        SHGetFileInfoW(wz(d).as_ptr(), 0, &mut fi, size_of::<SHFILEINFOW>() as u32, 0x200); // SHGFI_DISPLAYNAME
        let n = fi.szDisplayName.iter().position(|&c| c == 0).unwrap_or(0);
        !shown.is_empty() && String::from_utf16_lossy(&fi.szDisplayName[..n]).eq_ignore_ascii_case(shown)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_pick_programs() {
        assert_eq!(exe_name("C:\\Program Files\\Mozilla Firefox\\Firefox.EXE"), "firefox.exe");
        // until changed: every program (an old Firefox-only setting too)
        assert!(rules_from(&HashMap::new()).wants("chrome.exe"));
        let st = |v: &str| HashMap::from([("dialog_apps".to_string(), v.to_string())]);
        assert!(rules_from(&st(r#"{"all":false,"apps":{"firefox.exe":true}}"#)).wants("chrome.exe"));
        // custom: every program but those switched off; All ignores the switches
        let r = rules_from(&st(r#"{"custom":true,"apps":{"notepad.exe":false}}"#));
        assert!(r.wants("chrome.exe") && !r.wants("notepad.exe"));
        assert!(rules_from(&st(r#"{"custom":false,"apps":{"notepad.exe":false}}"#)).wants("notepad.exe"));
    }

}

// ---- folders opened in Mosaic instead of Explorer (Tools menu) ----------------------------------------------

const VERB: &str = "mosaic";
const FOLDER_KEYS: [&str; 2] = [r"Software\Classes\Directory\shell", r"Software\Classes\Drive\shell"];
const WIN_E: &str = r"Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}"; // This PC's "open new window": Win+E

/// On when a folder's default action (a double-click on the desktop, a program opening one) is Mosaic's.
pub(crate) fn explorer_on() -> bool {
    ours(FOLDER_KEYS[0])
}

fn ours(key: &str) -> bool {
    use windows_sys::Win32::System::Registry::{RegGetValueW, RRF_RT_REG_SZ};
    let mut b = [0u16; 64];
    let mut n = (b.len() * 2) as u32;
    let got = unsafe { RegGetValueW(HKEY_CURRENT_USER, wz(key).as_ptr(), null(), RRF_RT_REG_SZ, null_mut(), b.as_mut_ptr() as *mut c_void, &mut n) == 0 };
    got && String::from_utf16_lossy(&b[..(n as usize / 2).saturating_sub(1)]) == VERB
}

/// Per user, nothing needing admin; off takes back only what on wrote (the installer does too, on uninstall).
pub(crate) fn set_explorer(v: bool) {
    use windows_sys::Win32::System::Registry::RegDeleteTreeW;
    use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
    let set = |key: &str, name: Option<&str>, val: &str| unsafe {
        let (k, n, v) = (wz(key), name.map(wz), wz(val));
        RegSetKeyValueW(HKEY_CURRENT_USER, k.as_ptr(), n.as_ref().map_or(null(), |n| n.as_ptr()), REG_SZ, v.as_ptr() as *const c_void, (v.len() * 2) as u32);
    };
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = exe.display().to_string();
    for k in FOLDER_KEYS {
        if v {
            set(&format!("{k}\\{VERB}"), None, &t("explorer.verb"));
            set(&format!("{k}\\{VERB}"), Some("Icon"), &exe);
            set(&format!("{k}\\{VERB}\\command"), None, &format!("\"{exe}\" --open \"%1\""));
            set(k, None, VERB);
        } else {
            unsafe {
                RegDeleteTreeW(HKEY_CURRENT_USER, wz(&format!("{k}\\{VERB}")).as_ptr());
                if ours(k) {
                    RegDeleteKeyValueW(HKEY_CURRENT_USER, wz(k).as_ptr(), null()); // the default back to Explorer's
                }
            }
        }
    }
    if v {
        set(&format!("{WIN_E}\\shell\\opennewwindow\\command"), None, &format!("\"{exe}\""));
        set(&format!("{WIN_E}\\shell\\opennewwindow\\command"), Some("DelegateExecute"), "");
    } else {
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wz(WIN_E).as_ptr()) };
    }
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null()) };
}
