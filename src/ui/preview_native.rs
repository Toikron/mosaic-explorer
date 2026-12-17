//! The preview's Windows parts, on NSH's UI thread (`native_preview.rs`: `open_handler`, `play`, `times`, `toggle`,
//! `seek`, `volume`, `tick`, `relayout`, `clear`, `trim_video`, the media engine's event sink and shared D3D device).
//!
//! A shell preview handler and a playing video each need a window: the preview's body hosts one child window, an
//! NSH native component ([`NAME`]) that NSH moves with its view. The handler is given that window; the media engine
//! draws the video into it. Everything here runs on the UI thread: the engine calls in with `run_on_main_thread`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::time::{Duration, Instant};

use nsh_platform_windows::{ComponentContext, Components, NativeComponent};
use windows::core::{Interface, BSTR, PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HWND as WinHwnd, RECT as WinRect};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{D3D11CreateDevice, ID3D11Multithread, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION};
use windows::Win32::Media::MediaFoundation::{
    IMFDXGIDeviceManager, IMFMediaEngine, IMFMediaEngineClassFactory, IMFMediaEngineEx, IMFMediaEngineNotify, MFCreateAttributes, MFCreateDXGIDeviceManager, MFStartup, CLSID_MFMediaEngineClassFactory,
    MF_MEDIA_ENGINE_CALLBACK, MF_MEDIA_ENGINE_DXGI_MANAGER, MF_MEDIA_ENGINE_PLAYBACK_HWND,
};
use windows::Win32::System::Com::{CLSIDFromString, CoCreateInstance, IStream, CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER};
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithStream};
use windows::Win32::UI::Shell::{AssocQueryStringW, IInitializeWithItem, IPreviewHandler, IPreviewHandlerVisuals, IShellItem, SHCreateItemFromParsingName, SHCreateStreamOnFileEx, ASSOCF, ASSOCSTR_SHELLEXTENSION};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect, HDC};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::state::WinId;

/// The native component the preview's body hosts its window with.
pub(crate) const NAME: &str = "mosaic.preview";

fn wz(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
/// 0xRRGGBB as a GDI COLORREF.
const fn gdi(c: u32) -> u32 {
    ((c & 0xff) << 16) | (c & 0xff00) | ((c >> 16) & 0xff)
}

/// A window's preview: what plays or shows in its host window.
struct Native {
    handler: Option<IPreviewHandler>,
    player: Option<IMFMediaEngine>,
    audio: bool,
    started: Instant,
}

thread_local! {
    /// Each window's host window (as `isize`) and its component's context.
    static HOSTS: RefCell<HashMap<WinId, (isize, ComponentContext)>> = RefCell::new(HashMap::new());
    static NATIVE: RefCell<HashMap<WinId, Native>> = RefCell::new(HashMap::new());
    /// The host's background (0xRRGGBB): black under a video, the card under a handler.
    static BG: RefCell<HashMap<isize, u32>> = RefCell::new(HashMap::new());
}

fn host(win: WinId) -> Option<HWND> {
    HOSTS.with(|h| h.borrow().get(&win).map(|x| x.0 as HWND))
}
fn win_of(hwnd: HWND) -> Option<WinId> {
    HOSTS.with(|h| h.borrow().iter().find(|(_, x)| x.0 == hwnd as isize).map(|(w, _)| *w))
}
/// The player and handler of window `win`, cloned out (their calls pump messages: no borrow is held across them).
fn parts(win: WinId) -> (Option<IPreviewHandler>, Option<IMFMediaEngine>, bool) {
    NATIVE.with(|n| n.try_borrow().ok().and_then(|n| n.get(&win).map(|x| (x.handler.clone(), x.player.clone(), x.audio))).unwrap_or((None, None, false)))
}

// ---- the component ------------------------------------------------------------------------------------------

/// Registers the preview's host component (before the app runs: `nsh_platform_windows::set_components`).
pub(crate) fn register(c: &Components) {
    c.register(NAME, Rc::new(|ctx: ComponentContext| Box::new(Host::new(ctx)) as Box<dyn NativeComponent>));
}

/// The host window of one preview: a child window NSH keeps at its view's place.
struct Host {
    hwnd: isize,
    ctx: ComponentContext,
    win: Option<WinId>,
}

impl Host {
    fn new(ctx: ComponentContext) -> Host {
        static CLASS: std::sync::Once = std::sync::Once::new();
        let class = wz("MosaicPreviewHost");
        // SAFETY: a window class registered once, a hidden popup made from it (NSH makes it a child).
        let hwnd = unsafe {
            let inst = GetModuleHandleW(null());
            CLASS.call_once(|| {
                let mut wc: WNDCLASSEXW = std::mem::zeroed();
                wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
                wc.hInstance = inst;
                wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
                wc.lpfnWndProc = Some(host_proc);
                wc.lpszClassName = class.as_ptr();
                RegisterClassExW(&wc);
            });
            CreateWindowExW(0, class.as_ptr(), null(), WS_POPUP | WS_CLIPCHILDREN, 0, 0, 1, 1, null_mut(), null_mut(), inst, null())
        };
        Host { hwnd: hwnd as isize, ctx, win: None }
    }
}

impl NativeComponent for Host {
    fn window(&self) -> Option<nsh_platform_windows::windows::Win32::Foundation::HWND> {
        Some(nsh_platform_windows::windows::Win32::Foundation::HWND(self.hwnd as *mut std::ffi::c_void))
    }

    fn set_prop(&mut self, name: &str, value: Option<&serde_json::Value>) {
        match name {
            "win" => {
                if let Some(w) = value.and_then(|v| v.as_u64()) {
                    self.win = Some(w as WinId);
                    HOSTS.with(|h| h.borrow_mut().insert(w as WinId, (self.hwnd, self.ctx.clone())));
                }
            }
            "bg" => {
                if let Some(c) = value.and_then(|v| v.as_u64()) {
                    BG.with(|b| b.borrow_mut().insert(self.hwnd, c as u32));
                    // SAFETY: a repaint asked of a live window.
                    unsafe { windows_sys::Win32::Graphics::Gdi::InvalidateRect(self.hwnd as HWND, null(), 1) };
                }
            }
            _ => {}
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if let Some(w) = self.win {
            let mine = HOSTS.with(|h| h.borrow().get(&w).is_some_and(|x| x.0 == self.hwnd));
            if mine {
                clear(w);
                HOSTS.with(|h| h.borrow_mut().remove(&w));
            }
        }
        BG.with(|b| b.borrow_mut().remove(&self.hwnd));
        // SAFETY: our own window, made in `new`.
        unsafe { DestroyWindow(self.hwnd as HWND) };
    }
}

unsafe extern "system" fn host_proc(h: HWND, m: u32, wp: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_ERASEBKGND => {
            let mut r: RECT = std::mem::zeroed();
            GetClientRect(h, &mut r);
            let c = BG.with(|b| b.borrow().get(&(h as isize)).copied()).unwrap_or(0);
            let b = CreateSolidBrush(gdi(c));
            FillRect(wp as HDC, &r, b);
            DeleteObject(b);
            return 1;
        }
        WM_SIZE => {
            if let Some(w) = win_of(h) {
                relayout(w);
            }
            return 0;
        }
        WM_LBUTTONDOWN => {
            // the video: a click pauses or plays
            if let Some(w) = win_of(h) {
                if toggle(w) {
                    emit(w, "changed");
                }
            }
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(h, m, wp, l)
}

/// Tell window `win`'s preview (on the engine) that something changed here.
fn emit(win: WinId, what: &str) {
    if let Some(ctx) = HOSTS.with(|h| h.borrow().get(&win).map(|x| x.1.clone())) {
        ctx.emit(what, serde_json::Value::Null);
    }
}

/// The host window's size changed: the handler and the video follow it.
fn relayout(win: WinId) {
    let Some(hw) = host(win) else { return };
    let (handler, player, audio) = parts(win);
    // SAFETY: plain calls on a live window and the objects it hosts.
    unsafe {
        let mut r: RECT = std::mem::zeroed();
        GetClientRect(hw, &mut r);
        let wr = WinRect { left: 0, top: 0, right: r.right, bottom: r.bottom };
        if let Some(h) = handler {
            let _ = h.SetRect(&wr);
        }
        if let (Some(p), false) = (player, audio) {
            if let Ok(ex) = p.cast::<IMFMediaEngineEx>() {
                let _ = ex.UpdateVideoStream(None, Some(&wr), None);
            }
        }
    }
}

// ---- media: the engine's event sink and its shared device ---------------------------------------------------

/// The media engine's event sink, by hand: an object (one a window, never freed) that only notes that the file
/// failed to open (`MF_MEDIA_ENGINE_EVENT_ERROR`, from any thread); `media` looks at the flag.
#[repr(C)]
struct EngineNotify(*const NotifyVtbl, std::sync::atomic::AtomicBool);
unsafe impl Sync for EngineNotify {}
#[repr(C)]
struct NotifyVtbl {
    query: unsafe extern "system" fn(*mut std::ffi::c_void, *const windows::core::GUID, *mut *mut std::ffi::c_void) -> windows::core::HRESULT,
    add_ref: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
    release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
    event: unsafe extern "system" fn(*mut std::ffi::c_void, u32, usize, u32) -> windows::core::HRESULT,
}
/// Window `win`'s (each window has its own video playing).
fn notify(win: WinId) -> &'static EngineNotify {
    // ponytail: 16 bytes kept per window ever opened, for an object the engine may still call after it is shut down
    thread_local!(static N: RefCell<HashMap<WinId, &'static EngineNotify>> = RefCell::new(HashMap::new()));
    N.with(|n| *n.borrow_mut().entry(win).or_insert_with(|| Box::leak(Box::new(EngineNotify(&NOTIFY_VTBL, std::sync::atomic::AtomicBool::new(false))))))
}
unsafe extern "system" fn notify_query(this: *mut std::ffi::c_void, iid: *const windows::core::GUID, out: *mut *mut std::ffi::c_void) -> windows::core::HRESULT {
    use windows::core::IUnknown;
    if *iid != IUnknown::IID && *iid != IMFMediaEngineNotify::IID {
        *out = std::ptr::null_mut();
        return windows::Win32::Foundation::E_NOINTERFACE;
    }
    *out = this;
    windows::core::HRESULT(0)
}
unsafe extern "system" fn notify_ref(_: *mut std::ffi::c_void) -> u32 {
    2 // a static: never freed
}
unsafe extern "system" fn notify_event(this: *mut std::ffi::c_void, event: u32, _: usize, _: u32) -> windows::core::HRESULT {
    if event == 5 {
        (*(this as *const EngineNotify)).1.store(true, std::sync::atomic::Ordering::Relaxed); // MF_MEDIA_ENGINE_EVENT_ERROR
    }
    windows::core::HRESULT(0)
}
static NOTIFY_VTBL: NotifyVtbl = NotifyVtbl { query: notify_query, add_ref: notify_ref, release: notify_ref, event: notify_event };

/// One D3D11 device for every media engine, in every window of the process. Left to itself, each engine makes its
/// own and the GPU driver never lets go of it (measured: ~13 driver threads and ~30 MB kept per video previewed).
fn dxgi() -> Option<IMFDXGIDeviceManager> {
    shared().map(|s| s.0.clone())
}
struct Shared(IMFDXGIDeviceManager, windows::Win32::Graphics::Direct3D11::ID3D11Device);
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {} // the manager is free-threaded, its device multithread-protected (below)
fn shared() -> Option<&'static Shared> {
    static M: std::sync::OnceLock<Option<Shared>> = std::sync::OnceLock::new();
    // SAFETY: device creation with out-pointers to locals.
    M.get_or_init(|| unsafe { new_dxgi() }).as_ref()
}
/// Media engines alive in the process, and whether the device was trimmed since the last one went.
static ENGINES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static TRIMMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// No video left playing anywhere: the driver hands back what it holds for the device, which stays (made again,
/// it would leak).
pub(crate) fn trim_video() {
    use std::sync::atomic::Ordering::*;
    if ENGINES.load(Relaxed) != 0 || TRIMMED.swap(true, Relaxed) {
        return;
    }
    if let Some(Shared(_, dev)) = shared() {
        // SAFETY: calls on the shared, multithread-protected device.
        unsafe {
            if let Ok(cx) = dev.GetImmediateContext() {
                cx.ClearState();
                cx.Flush();
            }
            if let Ok(d) = dev.cast::<windows::Win32::Graphics::Dxgi::IDXGIDevice3>() {
                d.Trim();
            }
        }
    }
}
unsafe fn new_dxgi() -> Option<Shared> {
    let mut dev = None;
    let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, Default::default(), flags, None, D3D11_SDK_VERSION, Some(&mut dev), None, None).ok()?;
    let dev = dev?;
    // the engines' threads share it
    if let Ok(mt) = dev.cast::<ID3D11Multithread>() {
        let _ = mt.SetMultithreadProtected(true);
    }
    let (mut token, mut mgr) = (0, None);
    MFCreateDXGIDeviceManager(&mut token, &mut mgr).ok()?;
    let mgr = mgr?;
    mgr.ResetDevice(&dev, token).ok()?;
    Some(Shared(mgr, dev))
}

// ---- what the engine asks for -------------------------------------------------------------------------------

/// Stop playback and let go of the file (window `win`'s preview moved on, or was hidden).
pub(crate) fn clear(win: WinId) {
    let Some(n) = NATIVE.with(|n| n.try_borrow_mut().ok().and_then(|mut n| n.remove(&win))) else { return };
    // SAFETY: shutting down objects this thread made.
    unsafe {
        if let Some(p) = n.player {
            let _ = p.Shutdown();
            ENGINES.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(h) = n.handler {
            let _ = h.Unload();
        }
    }
}

/// The preview handler registered for `.ext`, run by Windows in its preview host process, shown in window `win`'s
/// host window. `bg`, `text`: the theme's card and text colours.
pub(crate) fn open_handler(win: WinId, path: &str, ext: &str, bg: u32, text: u32) -> bool {
    let Some(hw) = host(win) else { return false };
    // SAFETY: COM calls on this (STA) thread; strings outlive the calls using them.
    unsafe {
        let (dot, iid) = (wz(&format!(".{ext}")), wz("{8895b1c6-b41f-4c1c-a562-0d564250836f}"));
        let mut buf = [0u16; 64];
        let mut n = buf.len() as u32;
        if AssocQueryStringW(ASSOCF(0), ASSOCSTR_SHELLEXTENSION, PCWSTR(dot.as_ptr()), PCWSTR(iid.as_ptr()), Some(PWSTR(buf.as_mut_ptr())), &mut n).is_err() {
            return false;
        }
        let Ok(clsid) = CLSIDFromString(PCWSTR(buf.as_ptr())) else { return false };
        // out of process only: an in-process handler that crashes would take the app with it
        let Ok(h) = CoCreateInstance::<_, IPreviewHandler>(&clsid, None, CLSCTX_LOCAL_SERVER) else { return false };
        let p = wz(path);
        let file = PCWSTR(p.as_ptr());
        let init = h.cast::<IInitializeWithItem>().is_ok_and(|i| SHCreateItemFromParsingName::<_, _, IShellItem>(file, None).and_then(|it| i.Initialize(&it, 0)).is_ok())
            || h.cast::<IInitializeWithFile>().is_ok_and(|i| i.Initialize(file, 0).is_ok())
            || h.cast::<IInitializeWithStream>().is_ok_and(|i| {
                // STGM_READ | STGM_SHARE_DENY_NONE: the file stays usable while it is previewed
                SHCreateStreamOnFileEx(file, 0x40, 0, false, None::<&IStream>).and_then(|s| i.Initialize(&s, 0)).is_ok()
            });
        if !init {
            return false;
        }
        if let Ok(v) = h.cast::<IPreviewHandlerVisuals>() {
            let _ = v.SetBackgroundColor(COLORREF(gdi(bg)));
            let _ = v.SetTextColor(COLORREF(gdi(text)));
        }
        let mut r: RECT = std::mem::zeroed();
        GetClientRect(hw, &mut r);
        let wr = WinRect { left: 0, top: 0, right: r.right, bottom: r.bottom };
        if h.SetWindow(WinHwnd(hw as _), &wr).is_err() || h.DoPreview().is_err() {
            let _ = h.Unload();
            return false;
        }
        NATIVE.with(|n| n.borrow_mut().insert(win, Native { handler: Some(h), player: None, audio: false, started: Instant::now() }));
        true
    }
}

/// Play `path` in window `win`'s preview with the media engine (Edge's player: MFPlay can't open AV1, this can).
/// `looping`: a video starts again at its end; `autoplay`: it plays at once (else it waits, paused at its start).
pub(crate) fn play(win: WinId, path: &str, audio: bool, vol: f32, muted: bool, looping: bool, autoplay: bool) -> bool {
    static MF: std::sync::Once = std::sync::Once::new();
    let hw = host(win);
    // SAFETY: COM calls on this (STA) thread; the notify object lives forever.
    unsafe {
        MF.call_once(|| {
            let _ = MFStartup(0x0002_0070, 0); // MF_VERSION, MFSTARTUP_FULL
        });
        let n = notify(win);
        n.1.store(false, std::sync::atomic::Ordering::Relaxed);
        let make = || -> windows::core::Result<IMFMediaEngine> {
            let mut at = None;
            MFCreateAttributes(&mut at, 3)?;
            let at = at.ok_or_else(windows::core::Error::empty)?;
            let notify = IMFMediaEngineNotify::from_raw(n as *const EngineNotify as *mut std::ffi::c_void);
            at.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
            if let Some(hw) = hw {
                at.SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, hw as usize as u64)?;
            }
            if let Some(m) = dxgi() {
                at.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &m)?;
            }
            let factory: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let engine = factory.CreateInstance(0, &at)?;
            engine.SetSource(&BSTR::from(path))?;
            let _ = engine.SetLoop(!audio && looping); // a video repeats (unless told not to), audio just ends
            let _ = engine.SetVolume(vol as f64);
            let _ = engine.SetMuted(muted);
            if autoplay {
                engine.Play()?;
            } else {
                let _ = engine.Pause(); // loads it, to wait at its first frame
            }
            Ok(engine)
        };
        let Ok(engine) = make() else { return false };
        NATIVE.with(|n| n.borrow_mut().insert(win, Native { handler: None, player: Some(engine), audio, started: Instant::now() }));
        ENGINES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        TRIMMED.store(false, std::sync::atomic::Ordering::Relaxed);
    }
    relayout(win);
    true
}

/// Where window `win`'s media is: seconds played and in total (once the file is open), playing, whether it can't be
/// played after all (the engine's error, or nothing read in 8 s: the player is let go then).
#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub(crate) struct Times {
    pub pos: f64,
    pub dur: f64,
    pub known: bool,
    pub playing: bool,
    pub failed: bool,
}

/// Every 250 ms while media is open: the time, for the bar; gives up on files Media Foundation can't open, and
/// restarts a video that ended despite `looping` (some sources).
pub(crate) fn tick(win: WinId, looping: bool) -> Option<Times> {
    let (_, Some(p), audio) = parts(win) else { return None };
    let started = NATIVE.with(|n| n.borrow().get(&win).map(|x| x.started)).unwrap_or_else(Instant::now);
    // SAFETY: calls on this thread's engine.
    unsafe {
        let d = p.GetDuration();
        let known = d.is_finite() && d > 0.0; // NaN until the metadata is read
        let ended = p.IsEnded().as_bool();
        if !known && (notify(win).1.load(std::sync::atomic::Ordering::Relaxed) || started.elapsed() > Duration::from_secs(8)) {
            clear(win);
            return Some(Times { failed: true, ..Default::default() });
        }
        if known && !audio && looping && ended {
            let _ = p.SetCurrentTime(0.0);
            let _ = p.Play();
        }
        let playing = !p.IsPaused().as_bool() && !p.IsEnded().as_bool();
        Some(Times { pos: if known { p.GetCurrentTime().min(d) } else { 0.0 }, dur: if known { d } else { 0.0 }, known, playing, failed: false })
    }
}

/// Play / pause (from the start again after the end). False without a player.
pub(crate) fn toggle(win: WinId) -> bool {
    let (_, Some(p), _) = parts(win) else { return false };
    // SAFETY: calls on this thread's engine.
    unsafe {
        if p.IsEnded().as_bool() {
            let _ = p.SetCurrentTime(0.0);
        }
        let playing = !p.IsPaused().as_bool() && !p.IsEnded().as_bool();
        let _ = if playing { p.Pause() } else { p.Play() };
    }
    true
}

/// To `f` (0..1) of the way through.
pub(crate) fn seek(win: WinId, f: f64) {
    let (_, Some(p), _) = parts(win) else { return };
    // SAFETY: calls on this thread's engine.
    unsafe {
        let d = p.GetDuration();
        if d.is_finite() && d > 0.0 {
            let _ = p.SetCurrentTime(f.clamp(0.0, 1.0) * d);
        }
    }
}

pub(crate) fn volume(win: WinId, vol: f32, muted: bool) {
    let (_, Some(p), _) = parts(win) else { return };
    // SAFETY: calls on this thread's engine.
    unsafe {
        let _ = p.SetVolume(vol as f64);
        let _ = p.SetMuted(muted);
    }
}

/// Window `win`'s video starts again at its end, or not (the Loop toggle).
pub(crate) fn set_loop(win: WinId, on: bool) {
    let (_, Some(p), audio) = parts(win) else { return };
    // SAFETY: a call on this thread's engine.
    unsafe {
        let _ = p.SetLoop(on && !audio);
    }
}

/// What Explorer's details pane lists for `path`: its type's PreviewDetails properties, as the shell words them
/// (`native_preview.rs` `shell_details`).
pub(crate) fn details(path: &str) -> Vec<(String, String)> {
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::IShellItem2;
    use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyDescription, IPropertyDescriptionList, IPropertyStore, PSFormatForDisplayAlloc, GPS_DEFAULT, PDFF_DEFAULT};
    // PKEY_PropList_PreviewDetails
    let list_key = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0xc9944a21_a406_48fe_8225_aec7e24c211b), pid: 8 };
    // SAFETY: COM calls on this (STA) thread; each string the shell allocates is freed once read.
    unsafe {
        let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem2>(&windows::core::HSTRING::from(path), None) else { return Vec::new() };
        let (Ok(list), Ok(store)) = (item.GetPropertyDescriptionList::<IPropertyDescriptionList>(&list_key), item.GetPropertyStore::<IPropertyStore>(GPS_DEFAULT)) else { return Vec::new() };
        let text = |p: PWSTR| {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        };
        (0..list.GetCount().unwrap_or(0))
            .filter_map(|i| {
                let d: IPropertyDescription = list.GetAt(i).ok()?;
                let mut k = PROPERTYKEY::default();
                d.GetPropertyKey(&mut k).ok()?;
                let v = text(PSFormatForDisplayAlloc(&k, &store.GetValue(&k).ok()?, PDFF_DEFAULT).ok()?);
                let n = text(d.GetDisplayName().ok()?);
                (!v.trim().is_empty() && !n.is_empty()).then_some((n, v))
            })
            .collect()
    }
}
