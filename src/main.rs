// No black console window behind the game on Windows.
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use o2mania_rs::chart::LANE_COUNT;
use o2mania_rs::config::Config;
use o2mania_rs::draw::{BgaImage, Draw, Viewport};
use o2mania_rs::game::{self, App, Input, Screen, ZoneRole};
use o2mania_rs::replay::MAX_ZONES;
use o2mania_rs::gfx::Gfx;
use o2mania_rs::render::{BASE_H, BASE_W};
use std::collections::{HashSet, VecDeque};
#[cfg(target_os = "windows")]
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, ElementState, Ime, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, NativeKeyCode, PhysicalKey};
use winit::window::{Window, WindowAttributes, WindowId};

use o2mania_rs::keys::{self, KeyBindings};

#[cfg(target_os = "windows")]
mod nkro;

#[cfg(target_os = "windows")]
use winit::platform::windows::{
    DeviceIdExtWindows, IconExtWindows, WindowAttributesExtWindows, WindowExtWindows,
};

/// Windows raw-input exposes a durable device interface name; other winit
/// backends have no equivalent, so identification stays session-only there.
fn device_name(id: DeviceId) -> Option<String> {
    #[cfg(target_os = "windows")]
    { id.persistent_identifier() }
    #[cfg(not(target_os = "windows"))]
    { let _ = id; None }
}

/// Frame-rate measurement window. Short enough to follow changes, long enough
/// that one scheduler jitter cannot swing the displayed number.
const FPS_WINDOW: Duration = Duration::from_millis(500);

/// Cap for the only animation on a non-playing screen: a clipped `TextClip`
/// line scrolling (a hovered song row, or the info line while multi-select is
/// on). Deliberately NOT `fps_limit` / refresh -- those are play rates, and
/// reusing them made an idle screen rebuild the whole scene up to 300 times a
/// second. A screen with no clipped line still draws on demand only.
const IDLE_ANIM_FRAME: Duration = Duration::from_micros(33_333);

/// Index-aligned with `keys::KEY_NAMES`: a binding's numeric id indexes this
/// table to get the winit key. Kept here so the core crate stays winit-free.
const KEY_CODES: &[KeyCode] = &[
    KeyCode::KeyA, KeyCode::KeyB, KeyCode::KeyC, KeyCode::KeyD, KeyCode::KeyE, KeyCode::KeyF,
    KeyCode::KeyG, KeyCode::KeyH, KeyCode::KeyI, KeyCode::KeyJ, KeyCode::KeyK, KeyCode::KeyL,
    KeyCode::KeyM, KeyCode::KeyN, KeyCode::KeyO, KeyCode::KeyP, KeyCode::KeyQ, KeyCode::KeyR,
    KeyCode::KeyS, KeyCode::KeyT, KeyCode::KeyU, KeyCode::KeyV, KeyCode::KeyW, KeyCode::KeyX,
    KeyCode::KeyY, KeyCode::KeyZ, KeyCode::Digit0, KeyCode::Digit1, KeyCode::Digit2, KeyCode::Digit3,
    KeyCode::Digit4, KeyCode::Digit5, KeyCode::Digit6, KeyCode::Digit7, KeyCode::Digit8, KeyCode::Digit9,
    KeyCode::F1, KeyCode::F2, KeyCode::F3, KeyCode::F4, KeyCode::F5, KeyCode::F6,
    KeyCode::F7, KeyCode::F8, KeyCode::F9, KeyCode::F10, KeyCode::F11, KeyCode::F12,
    KeyCode::Backquote, KeyCode::Backslash, KeyCode::BracketLeft, KeyCode::BracketRight, KeyCode::Comma, KeyCode::Minus,
    KeyCode::Period, KeyCode::Equal, KeyCode::Quote, KeyCode::Semicolon, KeyCode::Slash, KeyCode::Space,
    KeyCode::Enter, KeyCode::Escape, KeyCode::Tab, KeyCode::Backspace, KeyCode::Delete, KeyCode::ShiftLeft,
    KeyCode::ShiftRight, KeyCode::ControlLeft, KeyCode::ControlRight, KeyCode::AltLeft, KeyCode::AltRight, KeyCode::SuperLeft,
    KeyCode::SuperRight, KeyCode::ArrowUp, KeyCode::ArrowDown, KeyCode::ArrowLeft, KeyCode::ArrowRight, KeyCode::Numpad0,
    KeyCode::Numpad1, KeyCode::Numpad2, KeyCode::Numpad3, KeyCode::Numpad4, KeyCode::Numpad5, KeyCode::Numpad6,
    KeyCode::Numpad7, KeyCode::Numpad8, KeyCode::Numpad9, KeyCode::NumpadEnter,
    KeyCode::PageUp, KeyCode::PageDown,];
const _: () = assert!(KEY_CODES.len() == keys::KEY_NAMES.len());

fn key_name(pk: PhysicalKey) -> Option<&'static str> {
    let id = match pk {
        PhysicalKey::Code(code) => KEY_CODES.iter().position(|&c| c == code)?,
        // Layout-independent fallback for `-` / `=` on Windows Set 1.
        PhysicalKey::Unidentified(NativeKeyCode::Windows(12)) => {
            keys::KeyBindings::id_of("Minus")? as usize
        }
        PhysicalKey::Unidentified(NativeKeyCode::Windows(13)) => {
            keys::KeyBindings::id_of("Equal")? as usize
        }
        _ => return None,
    };
    KeyBindings::name_of(id as u16)
}

fn key_code(name: &str) -> Option<KeyCode> {
    let id = KeyBindings::id_of(name)? as usize;
    KEY_CODES.get(id).copied()
}

/// Whether the exe's icon group loaded for the ICON_BIG slot. The debug log
/// writes it once when logging is switched on, so a missing resource, a
/// failed load or a wrong HICON size can be told apart without a debugger
/// attached. Every icon now comes from that one exe resource.
#[cfg(target_os = "windows")]
mod icon_state {
    use std::sync::atomic::{AtomicI32, Ordering::Relaxed};
    /// -1 = not tried, 0 = failed, 1 = loaded.
    pub static RES_OK: AtomicI32 = AtomicI32::new(-1);
    pub fn note_resource(ok: bool) { RES_OK.store(i32::from(ok), Relaxed); }
}

/// (big cx, big cy, small cx, small cy) as the system currently expects them.
/// WM_SETICON slots are sized by these metrics, not by the largest frame in
/// the .ico: handing ICON_BIG a 256x256 HICON on a 150%-DPI display (where
/// SM_CXICON is 48) leaves the Alt-Tab entry with a stretched / generic icon.
#[cfg(target_os = "windows")]
fn icon_sizes() -> (u32, u32, u32, u32) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON,
    };
    let metric = |m: windows::Win32::UI::WindowsAndMessaging::SYSTEM_METRICS_INDEX| unsafe {
        let v = GetSystemMetrics(m);
        if v > 0 { v as u32 } else { 32 }
    };
    (metric(SM_CXICON), metric(SM_CYICON), metric(SM_CXSMICON), metric(SM_CYSMICON))
}

/// ICON_SMALL (the title bar) uses the exe's icon group ID 1 (build.rs) at
/// SM_CXSMICON x SM_CYSMICON. `resumed` also passes it as the initial
/// ICON_BIG, then replaces that slot with `resource_taskbar_icon()`'s frame at
/// the large-icon size. Both slots, both class icons and Explorer therefore
/// read the same exe resource; no runtime image decoding is involved.
#[cfg(target_os = "windows")]
fn app_icon() -> Option<winit::window::Icon> {
    let (_, _, scx, scy) = icon_sizes();
    winit::window::Icon::from_resource(
        1, Some(winit::dpi::PhysicalSize::new(scx, scy))).ok()
}

/// Alt-Tab (and the large-icon slot generally) uses ICON_BIG at
/// SM_CXICON x SM_CYICON. Load that frame of the exe's own icon resource: a
/// resource-backed HICON at the size the slot expects, from the same group as
/// the title-bar icon. The taskbar button is not one of these slots: it uses
/// the shell's fallback chain, which is why the class icons are set too.
#[cfg(target_os = "windows")]
fn resource_taskbar_icon() -> Option<winit::window::Icon> {
    let (bcx, bcy, _, _) = icon_sizes();
    let icon = winit::window::Icon::from_resource(
        1, Some(winit::dpi::PhysicalSize::new(bcx, bcy)));
    icon_state::note_resource(icon.is_ok());
    if let Err(ref e) = icon {
        use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
        let mut msg = format!("o2mania-rs: large icon failed: {e}")
            .encode_utf16().collect::<Vec<u16>>();
        msg.push(0);
        unsafe { OutputDebugStringW(windows::core::PCWSTR(msg.as_ptr())) };
    }
    icon.ok()
}

#[cfg(not(target_os = "windows"))]
fn app_icon() -> Option<winit::window::Icon> {
    None
}

/// The shell resolves a window's icon through WM_GETICON on the window, then
/// the window class icons, then LoadIcon. winit 0.30.13 registers its class
/// with `hIcon = 0` and `hIconSm = 0`, so the last two links are the system's
/// generic application icon. Fill both class slots from the exe's icon group
/// before the window is ever shown: whichever link the shell reaches, it gets
/// this icon. These are raw HICONs, not `winit::Icon` wrappers: those call
/// DestroyIcon on drop while the class still refers to the handle. Nothing
/// frees them either -- the class owns them until the process exits. A debug
/// log reads both class slots back to confirm they were actually set.
#[cfg(target_os = "windows")]
fn set_class_icons(window: &Window) -> Option<(
    windows::Win32::UI::WindowsAndMessaging::HICON,
    windows::Win32::UI::WindowsAndMessaging::HICON,
)> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HINSTANCE, HWND};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyIcon, LoadImageW, SetClassLongPtrW, GCLP_HICON, GCLP_HICONSM, HICON,
        IMAGE_ICON, LR_DEFAULTCOLOR,
    };
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let hwnd = match window.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(w)) => HWND(w.hwnd.get() as *mut core::ffi::c_void),
        _ => return None,
    };
    let (bcx, bcy, scx, scy) = icon_sizes();
    let module = unsafe { GetModuleHandleW(None).ok()? };
    // MAKEINTRESOURCE(1): build.rs pins the icon group to ID 1.
    let load = |cx: u32, cy: u32| -> Option<HICON> {
        let h = unsafe {
            LoadImageW(Some(HINSTANCE(module.0)), PCWSTR(1 as *const u16),
                IMAGE_ICON, cx as i32, cy as i32, LR_DEFAULTCOLOR).ok()?
        };
        Some(HICON(h.0))
    };
    let big = load(bcx, bcy)?;
    let Some(small) = load(scx, scy) else {
        // The class does not hold `big` yet, so no owner would free it.
        unsafe { let _ = DestroyIcon(big); }
        return None;
    };
    unsafe {
        SetClassLongPtrW(hwnd, GCLP_HICON, big.0 as isize);
        SetClassLongPtrW(hwnd, GCLP_HICONSM, small.0 as isize);
    }
    Some((big, small))
}

/// Size of a live HICON's colour bitmap, or the mask height halved for a
/// monochrome icon, plus whether the icon slot is set: `(0, 0, false)` means
/// no handle, `(0, 0, true)` means a handle whose bitmap query failed.
#[cfg(target_os = "windows")]
fn icon_bitmap_size(hicon: windows::Win32::UI::WindowsAndMessaging::HICON) -> (i32, i32, bool) {
    use windows::Win32::Graphics::Gdi::{DeleteObject, GetObjectW, HGDIOBJ, BITMAP};
    use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};
    unsafe {
        if hicon.0.is_null() { return (0, 0, false) }
        let mut info: ICONINFO = std::mem::zeroed();
        if GetIconInfo(hicon, &mut info).is_err() { return (0, 0, true) }
        let color = !info.hbmColor.0.is_null();
        let bm_handle = if color { info.hbmColor.0 } else { info.hbmMask.0 };
        let mut bm: BITMAP = std::mem::zeroed();
        let got = GetObjectW(HGDIOBJ(bm_handle),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut core::ffi::c_void));
        // GetIconInfo hands out two owned bitmaps; the caller must free them.
        if !info.hbmColor.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
        }
        if !info.hbmMask.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
        }
        if got == 0 { return (0, 0, true) }
        (bm.bmWidth, if color { bm.bmHeight } else { bm.bmHeight / 2 }, true)
    }
}

/// One line of icon facts, written once when logging is switched on. It separates
/// "no icon resource in the exe", "resource load failed", "ICON_BIG not set",
/// "class icons left at the system default" and "HICON is the wrong size".
/// `groups` counts the exe's icon groups; `cls_big` / `cls_small` read back
/// the class slots, the shell's fallback link in that same chain.
#[cfg(target_os = "windows")]
fn write_icon_diag(window: &Window) {
    use std::io::Write;
    use windows::Win32::Foundation::{HWND, WPARAM};
    use windows::Win32::UI::Shell::ExtractIconExW;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassLongPtrW, GetSystemMetrics, SendMessageW, GCLP_HICON, GCLP_HICONSM, HICON,
        ICON_BIG, ICON_SMALL, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, WM_GETICON,
    };
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let hwnd = match window.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(w)) => HWND(w.hwnd.get() as *mut core::ffi::c_void),
        _ => HWND(std::ptr::null_mut()),
    };
    let (big_set, big_w, big_h, small_set, small_w, small_h,
         cls_big_set, cls_bw, cls_bh, cls_small_set, cls_sw, cls_sh,
         sys_cx, sys_cy, sys_sx, sys_sy, groups) = unsafe {
        let big = HICON(SendMessageW(hwnd, WM_GETICON,
            Some(WPARAM(ICON_BIG as usize)), None).0 as *mut core::ffi::c_void);
        let small = HICON(SendMessageW(hwnd, WM_GETICON,
            Some(WPARAM(ICON_SMALL as usize)), None).0 as *mut core::ffi::c_void);
        let (bw, bh, bs) = icon_bitmap_size(big);
        let (sw, sh, ss) = icon_bitmap_size(small);
        let cls_big = HICON(GetClassLongPtrW(hwnd, GCLP_HICON) as *mut core::ffi::c_void);
        let cls_small = HICON(GetClassLongPtrW(hwnd, GCLP_HICONSM) as *mut core::ffi::c_void);
        let (cbw, cbh, cbs) = icon_bitmap_size(cls_big);
        let (csw, csh, css) = icon_bitmap_size(cls_small);
        let exe = std::env::current_exe().unwrap_or_default();
        let name: Vec<u16> = exe.to_string_lossy().encode_utf16()
            .chain(std::iter::once(0)).collect();
        let g = ExtractIconExW(windows::core::PCWSTR(name.as_ptr()),
            -1, None, None, 0);
        (u8::from(bs), bw, bh, u8::from(ss), sw, sh,
         u8::from(cbs), cbw, cbh, u8::from(css), csw, csh,
         GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON),
         GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), g)
    };
    let line = format!(
        "icon res_ok={} big={} big_bmp={}x{} small={} small_bmp={}x{} cls_big={} cls_big_bmp={}x{} cls_small={} cls_small_bmp={}x{} sys={}x{} sys_small={}x{} groups={} {}",
        icon_state::RES_OK.load(std::sync::atomic::Ordering::Relaxed),
        big_set, big_w, big_h, small_set, small_w, small_h,
        cls_big_set, cls_bw, cls_bh, cls_small_set, cls_sw, cls_sh,
        sys_cx, sys_cy, sys_sx, sys_sy, groups, nkro::diag());
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true).append(true).open(o2mania_rs::settings::log_path()) {
        let _ = writeln!(f, "{line}");
    }
}

#[cfg(not(target_os = "windows"))]
fn write_icon_diag(_window: &Window) {}

/// Merge one about_to_wait batch into the not-yet-consumed input.
/// Key edges and clicks are kept until a RedrawRequested consumes them; held
/// state and the pointer are snapshots, so the newest batch wins there.
fn accumulate(pending: &mut Input, batch: Input) {
    pending.lane_down = batch.lane_down;
    // 边沿必须无损累积：原版逐条派发事件队列，每帧只留一个布尔会把
    // 同轨连打压成一次，也让判定时刻被量化到帧。
    pending.page_up |= batch.page_up;
    pending.page_down |= batch.page_down;
    pending.enter |= batch.enter;
    pending.escape |= batch.escape;
    pending.backspace |= batch.backspace;
    for z in 0..o2mania_rs::replay::MAX_ZONES {
        pending.slower[z] |= batch.slower[z];
        pending.faster[z] |= batch.faster[z];
    }
    pending.rate_down |= batch.rate_down;
    pending.rate_up |= batch.rate_up;
    pending.rate_normal |= batch.rate_normal;
    pending.auto_play |= batch.auto_play;
    pending.play_start |= batch.play_start;
    pending.pause |= batch.pause;
    pending.favorite |= batch.favorite;
    pending.prev_song |= batch.prev_song;
    pending.next_song |= batch.next_song;
    pending.seg_start |= batch.seg_start;
    pending.seg_end |= batch.seg_end;
    pending.seg_clear |= batch.seg_clear;
    pending.typed.extend(batch.typed);
    pending.key_presses.extend(batch.key_presses);
    pending.mouse = batch.mouse;
    pending.mouse_held = batch.mouse_held;
    pending.click = pending.click.or(batch.click);
    pending.double_click = pending.double_click.or(batch.double_click);
    pending.wheel += batch.wheel;
    pending.right_click = pending.right_click.or(batch.right_click);
    pending.dropped_files.extend(batch.dropped_files);
    pending.focus_lost_at = pending.focus_lost_at.or(batch.focus_lost_at);
}


/// Everything the old event-loop closure owned, plus the window created in
/// `resumed`. `gfx` is declared before `window` so the surface (created from
/// an unsafe raw handle) is dropped before the HWND it refers to.
struct State {
    gfx: Option<Gfx>,
    window: Option<Arc<Window>>,
    /// HICONs handed to the window class by SetClassLongPtrW. They are raw
    /// handles with no Drop: the class keeps them for its lifetime and frees
    /// them with the process, so nothing here destroys them. This field only
    /// documents that ownership; no runtime path reads it.
    #[cfg(target_os = "windows")]
    class_icons: Option<(
        windows::Win32::UI::WindowsAndMessaging::HICON,
        windows::Win32::UI::WindowsAndMessaging::HICON,
    )>,
    app: App,
    held: HashSet<PhysicalKey>,
    /// Winit's raw-input edges are the only one of ITS TWO event streams with
    /// a real device id: WindowEvent::KeyboardInput has a constant device id.
    /// The pair in the key makes same-key presses on two keyboards independent
    /// (including auto-repeat filtering). The merged window stream only
    /// de-duplicates the boot-report keys; keys outside that report get
    /// their keyboard from the separate NKRO channel, never a zone guess.
    raw_held: HashSet<(DeviceId, PhysicalKey)>,
    /// Cached device id -> player key index (0 / 1), -1 when unbound.
    dev_zone: std::collections::HashMap<DeviceId, i8>,
    /// Devices already used to identify a player in the role window. One
    /// keyboard pressing seven different keys must still count as ONE device:
    /// `dev_zone` only remembers a slot value, and a hotplug / Added event
    /// can leave it out of sync with this session's identification.
    ident_devices: Vec<DeviceId>,
    /// Raw lane edges awaiting pairing with a `WindowEvent::KeyboardInput`,
    /// carrying their device id, physical key and edge direction. Consuming
    /// these is pure de-duplication: `device_event` already emitted that key
    /// with a real device id, so the merged `WM_KEYDOWN` must not fire it
    /// twice. No zone is stored here; the window stream has no device id and
    /// could consume the other keyboard's same-key edge.
    raw_edges: VecDeque<(Instant, DeviceId, PhysicalKey, bool)>,
    /// Presses whose device identity came from the NKRO channel, keyed by
    /// keyboard index and physical key name. Both keyboards may bind the SAME
    /// key and each can have its own overflow, so the release must reuse the
    /// keyboard the press was claimed for. Also feeds `lane_down`, otherwise
    /// focus loss / device removal would think the hold was released.
    nkro_held: HashSet<(usize, String)>,
    /// A held Backspace's auto-repeat, consumed into the next input batch.
    /// `just` filters repeats, so text fields would otherwise delete once.
    repeat_backspace: bool,
    just: Vec<PhysicalKey>,
    typed: Vec<char>,
    /// Physical key names collected while a binding slot is being captured.
    raw_keys: Vec<String>,
    ime_enabled: bool,
    ime_active: bool,
    ime_skip: VecDeque<char>,
    ime_skip_until: Option<Instant>,
    mouse: (f32, f32),
    clicks: Vec<(f32, f32)>,
    double_clicks: Vec<(f32, f32)>,
    wheel: i32,
    right_click: Option<(f32, f32)>,
    last_click: Option<(Instant, f32, f32)>,
    left_held: bool,
    applied_vsync: bool,
    /// True when `present()` itself blocks to the monitor's refresh. In that
    /// case the software gate must stand down or the two spacings add up.
    present_paces: bool,
    /// Frames presented in the current fps measurement window.
    fps_frames: u32,
    fps_window: Instant,
    /// Debug-log accumulators for the same 0.5 s window. Numbers only: no
    /// song title, path, filename or user text is ever stored or written.
    perf_start: Instant,
    perf_last: Instant,
    perf_dt_sum: f64,
    perf_dt_max: f64,
    perf_dt_min: f64,
    perf_dt_count: u32,
    perf_gate_sum: f64,
    /// Frames whose deadline was already in the past (gate skipped).
    perf_gate_skip: u32,
    perf_cpu_sum: f64,
    perf_cpu_max: f64,
    /// RedrawRequested entry -> gfx.draw entry (scene build + update).
    perf_build_sum: f64,
    perf_build_max: f64,
    /// The same segment split into: list cache + first render::build,
    /// game::update, and everything up to gfx.draw (snapshots / covers).
    perf_cache_sum: f64,
    perf_upd_sum: f64,
    perf_post_sum: f64,
    /// Whether the debug log was on during the previous fps window; used to
    /// discard counters accumulated before it was enabled.
    perf_log_active: bool,
    /// Silent about_to_wait wake-ups this window: winit wakes on raw input /
    /// DWM / modifier chatter that owes no frame. The fast path parks again
    /// without building an Input, so a high number here costs almost nothing;
    /// it is logged to make that distinction visible on a real machine.
    perf_silent: u64,
    /// layout_rev at the previous log window; the per-window delta shows
    /// whether the select-layout invalidation ever fires on play frames.
    perf_lrev_last: u64,
    /// Hit regions of the last built scene. Hover is detected against these
    /// so moving inside one control does not rebuild the whole draw list.
    hits: Vec<o2mania_rs::draw::Hit>,
    /// Topmost hit under the pointer last frame; `None` = no hovered control.
    hover: Option<o2mania_rs::draw::Action>,
    /// Absolute deadline of the next paced frame; on a static screen it also
    /// doubles as the gate that suppresses a window-drag's Moved/CursorMoved
    /// burst, so an on-demand draw re-anchors it to that draw's instant.
    next_frame: Instant,
    pending_input: Input,
    /// True while the background queue was non-empty on the previous frame.
    bg_was_active: bool,
    dirty: bool,
    animating: bool,
    focused: bool,
    pending_size: Option<(u32, u32)>,
    /// System scale factor captured once at startup. Runtime changes are
    /// deliberately ignored: all layout and input stay in logical units.
    scale: f32,
    list_cache: o2mania_rs::game::ListCache,
    clipboard: Option<arboard::Clipboard>,
}

impl State {
    fn new(config: Config) -> Self {
        let app = App::new(config);
        Self {
            gfx: None,
            window: None,
            #[cfg(target_os = "windows")]
            class_icons: None,
            applied_vsync: app.config.vsync,
            present_paces: true,
            app,
            held: HashSet::new(),
            raw_held: HashSet::new(),
            dev_zone: std::collections::HashMap::new(),
            ident_devices: Vec::new(),
            raw_edges: VecDeque::new(),
            nkro_held: HashSet::new(),
            repeat_backspace: false,
            just: Vec::new(),
            typed: Vec::new(),
            raw_keys: Vec::new(),
            ime_enabled: false,
            ime_active: false,
            ime_skip: VecDeque::new(),
            ime_skip_until: None,
            mouse: (0.0, 0.0),
            clicks: Vec::new(),
            double_clicks: Vec::new(),
            wheel: 0,
            right_click: None,
            last_click: None,
            left_held: false,
            fps_frames: 0,
            fps_window: Instant::now(),
            perf_start: Instant::now(),
            perf_last: Instant::now(),
            perf_dt_sum: 0.0,
            perf_dt_max: 0.0,
            perf_dt_min: f64::MAX,
            perf_dt_count: 0,
            perf_gate_sum: 0.0,
            perf_gate_skip: 0,
            perf_cpu_sum: 0.0,
            perf_cpu_max: 0.0,
            perf_build_sum: 0.0,
            perf_build_max: 0.0,
            perf_cache_sum: 0.0,
            perf_upd_sum: 0.0,
            perf_post_sum: 0.0,
            perf_log_active: false,
            perf_silent: 0,
            perf_lrev_last: 0,
            hits: Vec::new(),
            hover: None,
            next_frame: Instant::now(),
            pending_input: Input::default(),
            bg_was_active: false,
            dirty: true,
            animating: false,
            focused: true,
            pending_size: None,
            scale: 1.0,
            list_cache: o2mania_rs::game::ListCache::default(),
            clipboard: arboard::Clipboard::new().ok(),
        }
    }

    /// winit 0.30 removed `ReceivedCharacter`; key events carry the text.
    /// The short de-dup queue still absorbs the WM_CHAR-like text that can
    /// accompany an IME commit, so CJK input is not entered twice.
    fn push_char(&mut self, c: char) {
        if c.is_control() {
            return;
        }
        if let Some(t) = self.ime_skip_until {
            if Instant::now() >= t {
                self.ime_skip.clear();
                self.ime_skip_until = None;
            }
        }
        if !self.ime_active {
            if let Some(&front) = self.ime_skip.front() {
                if front == c {
                    self.ime_skip.pop_front();
                } else {
                    self.ime_skip.clear();
                    self.ime_skip_until = None;
                    self.typed.push(c);
                }
            } else {
                self.typed.push(c);
            }
        }
    }

    /// Lane table for an absolute zone. `player_zones` maps keyboard-
    /// identification order (1P / 2P) to the actual left/right zones, so a
    /// lone player placed on the RIGHT still uses the 1P table, and a
    /// two-player run with swapped roles keeps each keyboard on its own table.
    fn lane_table_for<'a>(zones: &[Option<u8>; MAX_ZONES], zone: u8,
                          kb: &'a KeyBindings) -> &'a [String; keys::LANES] {
        let p = zones.iter().position(|&q| q == Some(zone)).unwrap_or(0);
        if p == 0 { &kb.lanes } else { &kb.lanes_2p }
    }

    /// Play uses raw keyboard input: no IME may intercept or compose the lane
    /// keys. Capture mode needs the same treatment so any key can be bound.
    /// Double play with live keyboards (not a replay viewing).
    fn double_live(&self) -> bool {
        self.app.double.is_some() && matches!(self.app.screen, Screen::Playing(_))
            && !self.app.replay_viewing
    }

    /// Zones owned by a real player, in keyboard-identification order.
    fn player_zones(&self) -> [Option<u8>; MAX_ZONES] {
        let roles = self.app.double.as_ref().map(|d| d.roles)
            .unwrap_or([ZoneRole::Player; MAX_ZONES]);
        let mut out = [None; MAX_ZONES];
        let mut k = 0usize;
        for (z, r) in roles.iter().enumerate() {
            if *r == ZoneRole::Player && k < MAX_ZONES { out[k] = Some(z as u8); k += 1; }
        }
        out
    }

    /// Persistent interface name -> which player's keyboard this is.
    fn player_of(&mut self, id: DeviceId) -> Option<usize> {
        if let Some(&v) = self.dev_zone.get(&id) {
            if v >= 0 { return Some(v as usize); }
        }
        // Two identical keyboards report the same durable interface name.
        // Matching it would bound BOTH to player 0; refuse until the
        // identification window assigns session ids instead.
        if !self.app.config.p1_device.is_empty()
            && self.app.config.p1_device == self.app.config.p2_device {
            self.dev_zone.insert(id, -1);
            return None;
        }
        let name = device_name(id);
        let v = match name {
            Some(n) if !self.app.config.p1_device.is_empty()
                && n == self.app.config.p1_device => 0,
            Some(n) if !self.app.config.p2_device.is_empty()
                && n == self.app.config.p2_device => 1,
            _ => -1,
        };
        self.dev_zone.insert(id, v);
        (v >= 0).then_some(v as usize)
    }

    /// Zone a raw keyboard event belongs to. With only one Player zone there
    /// is nothing to tell apart, so no keyboard identification is needed and
    /// every keyboard drives that zone; with two, the persistent device name
    /// decides. Both the edge path and the held-mask path go through here.
    fn zone_for_device(&mut self, id: DeviceId) -> Option<u8> {
        let zones = self.player_zones();
        let players: Vec<u8> = zones.iter().flatten().copied().collect();
        if players.len() == 1 { return Some(players[0]); }
        self.player_of(id).and_then(|p| zones[p])
    }

    /// Returns the usages the standard report already carries (so a boot key
    /// is never claimed as an overflow), plus `full[p]` = six raw-held keys on
    /// one of p's devices. `full` is now ONLY the no-NKRO-channel fallback:
    /// when the dedicated channel registered nothing, "exactly one keyboard
    /// has a full boot report" is the one deterministic identity left. It is
    /// deliberately not a precondition for `nkro::claim` -- see there.
    #[cfg(target_os = "windows")]
    fn nkro_state(&mut self) -> ([bool; 2], HashSet<(usize, u16)>) {
        let held: Vec<(DeviceId, PhysicalKey)> = self.raw_held.iter().copied().collect();
        let mut dev_counts: HashMap<DeviceId, usize> = HashMap::new();
        for (id, _) in &held { *dev_counts.entry(*id).or_default() += 1; }
        let mut full = [false; 2];
        let mut blocked = HashSet::new();
        for (id, pk) in held {
            let Some(p) = self.player_of(id) else { continue };
            if p >= 2 { continue }
            if dev_counts[&id] >= 6 { full[p] = true; }
            if let Some(name) = key_name(pk) {
                if let Some(u) = nkro::name_usage(name) { blocked.insert((p, u)); }
            }
        }
        (full, blocked)
    }

    /// Route one merged `WM_KEYDOWN` edge in a live two-keyboard play. The raw
    /// path already emitted whatever the boot report carried (up to six keys --
    /// some keyboards expose fewer usable slots); the remaining edge has no
    /// device id, so its keyboard comes from the NKRO channel's `hDevice`.
    /// With no claimable hardware edge the key is dropped, never guessed into
    /// a zone.
    fn route_double_edge(&mut self, pk: PhysicalKey, down: bool, repeat: bool) {
        if repeat { return }
        let now = Instant::now();
        let cutoff = now.checked_sub(Duration::from_millis(250)).unwrap_or(now);
        while self.raw_edges.front().is_some_and(|(t, ..)| *t < cutoff) {
            self.raw_edges.pop_front();
        }
        // A raw edge is only a match when ITS OWN device currently agrees
        // with the edge (held on press, released on release). Two keyboards
        // can press the same physical key.
        if let Some(pos) = self.raw_edges.iter()
            .position(|(_, id, k, d)| {
                *k == pk && *d == down
                    && self.raw_held.contains(&(*id, pk)) == down
            }) {
            self.raw_edges.remove(pos);
            return;
        }
        let Some(name) = key_name(pk) else { return };
        #[cfg(target_os = "windows")]
        {
            let Some(usage) = nkro::name_usage(name) else { return };
            let (full, blocked) = self.nkro_state();
            // Also drains the matching hardware edge on release so the queue
            // cannot accumulate stale identities.
            let hardware = nkro::claim(usage, down, &blocked);
            let player = if down {
                // ONLY reached when no NKRO collection was registered: if
                // exactly ONE keyboard has a full six-slot report, its
                // overflow key cannot belong to the other one. A keyboard
                // with fewer boot slots never satisfies `full`, so this is
                // a fallback, never the primary identity (that is `hardware`).
                // Never use time/order heuristics -- those were what put
                // 1P's seventh key into 2P's zone.
                let unique_full = match full {
                    [true, false] => Some(0usize),
                    [false, true] => Some(1usize),
                    _ => None,
                }.filter(|p| !blocked.contains(&(*p, usage)));
                let Some(p) = hardware.or(unique_full) else { return };
                p
            } else {
                // Two keyboards may hold the SAME seventh key, so searching
                // `nkro_held` by name alone picks a random one and leaves the
                // other zone's hold stuck. The NKRO report carries hDevice,
                // so its release says exactly which keyboard let go. Without
                // that edge, accept only an unambiguous recorded press.
                let preferred = hardware.filter(|p| {
                    self.nkro_held.contains(&(*p, name.to_string()))
                });
                let unique_held = {
                    let mut it = self.nkro_held.iter().filter(|(_, n)| n == name);
                    match (it.next(), it.next()) {
                        (Some((p, _)), None) => Some(*p),
                        _ => None,
                    }
                };
                let Some(p) = preferred.or(unique_held) else { return };
                p
            };
            let zones = self.player_zones();
            let Some(z) = zones.get(player).copied().flatten() else { return };
            let kb = &self.app.config.keybinds;
            let Some(i) = Self::lane_table_for(&zones, z, kb)
                .iter().position(|n| n.as_str() == name) else { return };
            if down {
                self.nkro_held.insert((player, name.to_string()));
            } else {
                self.nkro_held.remove(&(player, name.to_string()));
            }
            if let Some(t) = o2mania_rs::game::chart_time_at(&self.app, now) {
                self.pending_input.lane_events.push(
                    ((z as usize * LANE_COUNT + i) as u8, down, t));
            }
        }
        #[cfg(not(target_os = "windows"))]
        { let _ = (name, down); }
    }

    fn direct_keys(&self) -> bool {
        // The keyboard-identification prompt reads raw device events like a
        // play session: IME must not compose or swallow any of those keys.
        matches!(self.app.screen, Screen::Playing(_))
            || self.app.keybind_capture.is_some()
            || self.app.double_prompt.is_some()
    }

    fn sync_ime(&mut self, window: &Window) {
        let want = !self.direct_keys();
        if want != self.ime_enabled {
            self.ime_enabled = want;
            window.set_ime_allowed(want);
            if !want {
                // A pending IME composition or typed batch belongs to the text
                // field we just left; it must not surface on the next screen.
                self.ime_active = false;
                self.ime_skip.clear();
                self.ime_skip_until = None;
                self.typed.clear();
                self.pending_input.typed.clear();
            }
        }
    }

    /// Absolute pacing interval, and the only frame pacer when it returns Some.
    /// `WaitUntil` at this deadline is the wait; Mailbox / Immediate present
    /// on or near the refresh but never block acquire, so no second interval
    /// is stacked on a present-side wait.
    ///
    /// Two screen classes, in this order:
    ///  - A non-Playing screen gets `IDLE_ANIM_FRAME` regardless of vsync,
    ///    `fps_limit`, refresh rate or present mode. Those are PLAY rates;
    ///    reusing them rebuilt the whole scene 60..300 times a second on an
    ///    idle screen. A clipped-title marquee is happy at 30 fps, and a
    ///    screen with no marquee still draws on demand only.
    ///  - A Playing screen gets the measured refresh rate with vsync on (the
    ///    settings page promises "follow the monitor"), else `fps_limit`.
    ///    The 240 / 118 / 22.5 fps buckets seen earlier were NOT a Fifo phase
    ///    problem -- the debug log placed ~44 ms in the build segment, from
    ///    Select-only layout work running on every play frame.
    ///
    /// The non-Playing check MUST precede the Fifo fallback. `present_paces`
    /// is Fifo-only, where acquire / present can be the sole pacer -- but only
    /// while playing. Returning None on a static screen put the whole event
    /// loop into `ControlFlow::Poll` even while sitting idle on Settings /
    /// Libraries / Replays; that was one of the sustained-CPU paths.
    fn frame_interval(&self) -> Option<Duration> {
        if !matches!(self.app.screen, Screen::Playing(_)) {
            return Some(IDLE_ANIM_FRAME);
        }
        if self.present_paces {
            // Fifo-only fallback: present() is the sole pacer, but only while
            // playing -- a static screen never needs present() to pace it.
            return None;
        }
        let limit = self.app.config.fps_limit.max(1);
        // With vsync on, the settings page promises "follow the monitor";
        // gate explicitly at the measured refresh rate instead of letting the
        // swapchain's acquire/present phase pick a divisor of it. Mailbox
        // still presents on the refresh, so this does not tear.
        let hz = if self.app.config.vsync && self.app.refresh_hz > 0 {
            self.app.refresh_hz.max(1) as f64
        } else {
            limit as f64
        };
        Some(Duration::from_micros((1_000_000.0 / hz) as u64))
    }

    /// One row per fps window. Only numbers and internal enum codes reach the
    /// file: no song title, path, filename or user text is ever logged, so the
    /// log can be shared without exposing the library or personal folders.
    fn write_debug_line(&mut self, fps: f64, frames: u32, span_ms: f64) {
        use std::io::Write;
        let p = self.gfx.as_mut().map_or_else(
            o2mania_rs::gfx::PerfCounters::default,
            |g| g.take_perf(),
        );
        let pmode = self.gfx.as_ref().map_or(255, |g| g.present_mode_code());
        let gate_us = self.frame_interval().map_or(0, |d| d.as_micros() as u64);
        #[cfg(target_os = "windows")]
        let timer = o2mania_rs::video::timer_resolution_code();
        #[cfg(not(target_os = "windows"))]
        let timer = -1;
        let dt_min = if self.perf_dt_min == f64::MAX { 0.0 } else { self.perf_dt_min };
        let screen = match &self.app.screen {
            Screen::Select => 0,
            Screen::Libraries => 1,
            Screen::Settings => 2,
            Screen::Playing(_) => 3,
            Screen::Results => 4,
            Screen::Replays => 5,
        };
        let bga = match &self.app.screen {
            Screen::Playing(play) if !self.app.config.play_bga || !self.app.skin.show_bga => 1,
            Screen::Playing(play) => match play.bga_track.as_ref() {
                Some(t) if t.gpu_mode() => 2,
                Some(t) if !t.is_empty() => 3,
                _ => 1,
            },
            _ => 0,
        };
        let d = o2mania_rs::game::diag::take();
        let lrev = self.app.layout_rev.wrapping_sub(self.perf_lrev_last);
        self.perf_lrev_last = self.app.layout_rev;
        let songs = self.app.songs.len();
        let libs = self.app.libraries.iter().filter(|l| l.enabled).count();
        let bank = self.app.audio.len();
        let dec_n = d.dec.max(1) as f64;
        let n = self.perf_dt_count.max(1) as f64;
        // Level 1 is the default diagnostic line: only what is needed to tell
        // "wakes are many but no frame is produced" from "still drawing every
        // frame". Level 2 keeps the full field set for deep profiling.
        let line = if self.app.config.debug_level == 1 {
            format!(
                "t={}ms fps={:.1} frames={} span={:.1} build_avg={:.2} build_max={:.2} cpu_avg={:.2} cpu_max={:.2} acq_avg={:.2} quads={} screen={} lrev={} silent={}",
                self.perf_start.elapsed().as_millis(),
                fps,
                frames,
                span_ms,
                self.perf_build_sum / n,
                self.perf_build_max,
                self.perf_cpu_sum / n,
                self.perf_cpu_max,
                p.present_ms_sum / n,
                p.quads,
                screen,
                lrev,
                std::mem::take(&mut self.perf_silent),
            )
        } else {
            format!(
            "t={}ms fps={:.1} frames={} span={:.1} limit={} vsync={} paced={} pmode={} refresh={} gate_us={} gate_skip={} timer={} dt_avg={:.2} dt_min={:.2} dt_max={:.2} cache_avg={:.2} upd_avg={:.2} post_avg={:.2} build_avg={:.2} build_max={:.2} cpu_avg={:.2} cpu_max={:.2} acq_avg={:.2} acq_max={:.2} gate_avg={:.2} quads={} compose={} uploads={} video={}x{} fmt={} screen={} bga={} mf={} songs={} libs={} bank={} lrev={} layout={} wk={} snap={} dec={} dec_avg={:.2} dec_max={:.2} vtex={} vtw={} vth={} glyph={} silent={}",
            self.perf_start.elapsed().as_millis(),
            fps,
            frames,
            span_ms,
            self.app.config.fps_limit,
            u8::from(self.app.config.vsync),
            u8::from(self.present_paces),
            pmode,
            self.app.refresh_hz,
            gate_us,
            self.perf_gate_skip,
            timer,
            self.perf_dt_sum / n,
            dt_min,
            self.perf_dt_max,
            self.perf_cache_sum / n,
            self.perf_upd_sum / n,
            self.perf_post_sum / n,
            self.perf_build_sum / n,
            self.perf_build_max,
            self.perf_cpu_sum / n,
            self.perf_cpu_max,
            p.present_ms_sum / n,
            p.present_ms_max,
            self.perf_gate_sum / n,
            p.quads,
            p.compose_passes,
            p.video_uploads,
            p.video_w,
            p.video_h,
            p.video_format,
            screen,
            bga,
            d.mf,
            songs,
            libs,
            bank,
            lrev,
            d.layout,
            d.wk,
            d.snap,
            d.dec,
            d.dec_us_sum as f64 / dec_n / 1000.0,
            d.dec_us_max as f64 / 1000.0,
            p.video_tex_builds,
            p.video_tex_w,
            p.video_tex_h,
            p.glyph_replays,
            std::mem::take(&mut self.perf_silent),
            )
        };
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(o2mania_rs::settings::log_path())
        {
            let _ = writeln!(f, "{line}");
        }
        self.perf_dt_sum = 0.0;
        self.perf_dt_max = 0.0;
        self.perf_dt_min = f64::MAX;
        self.perf_dt_count = 0;
        self.perf_gate_sum = 0.0;
        self.perf_gate_skip = 0;
        self.perf_cpu_sum = 0.0;
        self.perf_cpu_max = 0.0;
        self.perf_build_sum = 0.0;
        self.perf_build_max = 0.0;
        self.perf_cache_sum = 0.0;
        self.perf_upd_sum = 0.0;
        self.perf_post_sum = 0.0;
    }

    /// Monitor refresh drives both the vsync cap and the settings-page label.
    /// Re-read on window moves / resizes so dragging to another monitor keeps
    /// the pacing decision correct.
    fn sync_monitor(&mut self, window: &Window) {
        if let Some(m) = window.current_monitor() {
            if let Some(mhz) = m.refresh_rate_millihertz() {
                let hz = (mhz / 1000).max(1);
                if self.app.refresh_hz != hz {
                    self.app.refresh_hz = hz;
                    self.dirty = true;
                }
            }
        }
    }
}

impl State {
    /// Submit one background-only frame. A Win32 window is composited with the
    /// default (white) class background between ShowWindow and the first
    /// RedrawRequested, which showed as a white flash on slow startups; a
    /// Clear on the surface removes that gap. Startup counters are discarded
    /// so they do not leak into the first 0.5 s debug line.
    fn paint_startup_bg(&mut self) {
        let bg = self.app.skin.bg;
        if let (Some(gfx), Some(win)) = (self.gfx.as_mut(), self.window.as_ref()) {
            let size = win.inner_size();
            let vp = Viewport {
                w: size.width.max(1) as f32 / self.scale,
                h: size.height.max(1) as f32 / self.scale,
                scale: self.scale,
            };
            let _ = gfx.draw(&[Draw::Clear(bg)], &self.app.font,
                             None, &[], &[], vp, None);
            let _ = gfx.take_perf();
        }
    }

}

impl ApplicationHandler for State {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        // Both slots start from the exe's icon group ID 1; ICON_BIG is
        // replaced right after creation by the frame at SM_CXICON (see below).
        // winit sends both WM_SETICON messages inside create_window, before it
        // applies the visible flag, so hiding the window here does not delay
        // either slot.
        let icon = app_icon();
        let attrs = WindowAttributes::default()
            .with_title("o2mania-rs")
            // render.rs 的 BASE_W/BASE_H 同时是默认尺寸、窗口下限
            // （WM_GETMINMAXINFO）与控件缩放的 1.0 基准，三处不能分叉。
            // BASE_H=768 是「小封面完整 11 行 / 中封面 6 行 / 大封面 4 行」
            // 的最小高度。
            .with_inner_size(winit::dpi::LogicalSize::new(BASE_W as f64, BASE_H as f64))
            .with_min_inner_size(winit::dpi::LogicalSize::new(BASE_W as f64, BASE_H as f64))
            .with_window_icon(icon.clone());
        // Shadow the base attributes on Windows only; no `mut` needed.
        // The window stays hidden until every startup job has finished: the
        // shell asks for the icon as the window becomes visible, and a UI
        // thread busy with Gfx::new / rescan cannot answer WM_GETICON.
        #[cfg(target_os = "windows")]
        let attrs = attrs.with_taskbar_icon(icon).with_visible(false);
        let window = match el.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(_) => {
                el.exit();
                return;
            }
        };
        // WM_SETICON/ICON_BIG with the large frame of the same exe resource:
        // Alt-Tab and the large icon slot use this, while ICON_SMALL keeps the
        // small frame for the title bar.
        #[cfg(target_os = "windows")]
        if let Some(taskbar) = resource_taskbar_icon() {
            window.set_taskbar_icon(Some(taskbar));
        }
        // Fill the class icons while the window is still hidden. Together with
        // the two WM_SETICON slots this makes every link of the shell's icon
        // fallback chain (window -> class -> LoadIcon) resolve to the exe's
        // icon group, so the answer does not depend on which link is reached.
        // No explicit AppUserModelID: an unpackaged exe must keep the process
        // identity Windows derives from its path.
        #[cfg(target_os = "windows")]
        {
            self.class_icons = set_class_icons(&window);
        }
        self.scale = (window.scale_factor() as f32).max(1.0);
        self.sync_monitor(&window);
        // Media Foundation used to be started lazily by the first video BGA /
        // WMA keysound. `init_media_foundation` now also owns the 1 ms timer
        // resolution directly, so short WaitUntil deadlines are not
        // quantised to the ~15.6 ms default. Call once here, after winit's
        // own COM setup: neither the timer resolution nor MF availability
        // then depends on which song was chosen first. (The ~22 fps play
        // stall was later traced to Select-only layout work on play frames,
        // not to MF startup; see game::update's screen gate.)
        #[cfg(target_os = "windows")]
        o2mania_rs::video::init_media_foundation();
        // winit 0.30's IME is still opt-in; without it CJK/JP/KR candidates
        // only leave ASCII keys and committed text never reaches the input box.
        window.set_ime_allowed(true);
        self.ime_enabled = true;

        let mut gfx = match Gfx::new(&window) {
            Ok(g) => g,
            Err(_) => {
                el.exit();
                return;
            }
        };
        // Gfx::new starts with vsync on; correct it once from settings.ini.
        gfx.set_vsync(self.app.config.vsync);
        self.present_paces = gfx.refresh_paced();
        self.gfx = Some(gfx);
        self.window = Some(window);
        // Linux leaves the window visible for the whole startup sequence.
        self.paint_startup_bg();
        // The extra HID collections are registered by their durable
        // interface names, so they can be resolved from the same settings
        // the identification window writes.
        #[cfg(target_os = "windows")]
        nkro::start(&self.app.config.p1_device, &self.app.config.p2_device);
        // Full library walk happens after the window and GPU exist, not in
        // App::new before run_app. The window is still hidden here; the first
        // RedrawRequested after set_visible(true) draws a complete song list.
        o2mania_rs::game::rescan(&mut self.app);
        self.dirty = true;
        // Never enter the loop in Poll: the first about_to_wait requests the
        // startup frame (dirty=true) and then parks the loop according to the
        // screen. Poll here used to leave a polling pacer in place until the
        // first about_to_wait, and made the control flow depend on winit's
        // default being overridden correctly on every path.
        el.set_control_flow(ControlFlow::Wait);
        // Show only now: both WM_SETICON slots and both class icons are set, and
        // the UI thread is about to return to the event loop, so it can answer
        // the shell's first WM_GETICON instead of the button falling back to
        // the generic application icon and never refreshing.
        #[cfg(target_os = "windows")]
        if let Some(w) = self.window.as_ref() {
            w.set_visible(true);
            // ShowWindow and this present happen inside the same callback,
            // with no message pump in between: DWM's first composite cannot
            // observe the default white class background. The hidden-window
            // clear above covers backends that never hid the window at all.
            self.paint_startup_bg();
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match &event {
            WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } => {
                // Take an Arc clone first: borrowing self.window while also
                // calling &mut self would not compile.
                let win = self.window.clone();
                if let Some(w) = &win {
                    self.sync_monitor(w);
                }
            }
            WindowEvent::Focused(f) => {
                self.focused = *f;
                // Key releases are not delivered while unfocused; without this
                // the stale entries in `held` suppress the next real edge.
                if !self.focused {
                    self.held.clear();
                    self.raw_held.clear();
                    self.raw_edges.clear();
                    self.nkro_held.clear();
                    #[cfg(target_os = "windows")]
                    nkro::clear();
                    self.left_held = false;
                    self.pending_input.mouse_held = false;
                    for lane in 0..o2mania_rs::game::ZONE_LANES {
                        self.pending_input.lane_down[lane] = false;
                    }
                    // The release fallback is an explicit timed edge: stamp it
                    // at the loss instant so replay never needs a frame clock.
                    if let Screen::Playing(p) = &self.app.screen {
                        self.pending_input.focus_lost_at = Some(p.clock.at(Instant::now()));
                    }
                }
            }
            // In winit 0.30 RedrawRequested is a WindowEvent, unlike 0.28's
            // top-level Event. Marking it dirty would request another frame
            // after every draw and defeat the on-demand frame gate.
            // CursorMoved is handled below: a static screen only owes a frame
            // when the hovered control actually changes, not on every report.
            WindowEvent::RedrawRequested | WindowEvent::CursorMoved { .. } => {}
            // Whitelist, NOT `_ => dirty`. Windows keeps a message-only wake
            // stream alive (modifier / occlusion / axis / gesture / activation
            // notifications, raw-input-adjacent chatter); the catch-all turned
            // every one of them into a full scene rebuild on EVERY screen,
            // which is why the CPU stayed high even when nothing changed and
            // no page had an animation. Only events handled below as visible
            // state changes may owe a frame.
            WindowEvent::Resized(_) | WindowEvent::KeyboardInput { .. }
            | WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. }
            | WindowEvent::Ime(_) => self.dirty = true,
            _ => {}
        }
        // Play and key capture read the keyboard directly; IME preedit/commit
        // events belong to text fields on the other screens only.
        if self.direct_keys() && matches!(event, WindowEvent::Ime(_)) {
            return;
        }
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(size) => {
                // `surface.configure` rebuilds swapchain resources; doing it
                // for every WM_SIZE during an edge drag stalls the UI thread.
                self.pending_size = Some((size.width.max(1), size.height.max(1)));
            }
            WindowEvent::KeyboardInput { event: key, .. } => {
                // Only a real insert/remove in `held` is an edge. Auto-repeat
                // (~30Hz on Windows) must not re-trigger long notes.
                let pk = key.physical_key;
                // Auto-repeat is filtered out of `just`, but a held Backspace
                // in a text field must keep deleting. Only text screens use it;
                // play / capture read the keyboard directly.
                if key.repeat && key.state == ElementState::Pressed
                    && !self.direct_keys()
                    && key_name(pk) == Some(self.app.config.keybinds.shortcuts[keys::SH_BACKSPACE].as_str()) {
                    self.repeat_backspace = true;
                }
                let mut edge = false;
                if key.state == ElementState::Pressed {
                    if self.held.insert(pk) {
                        self.just.push(pk);
                        edge = true;
                    }
                } else {
                    edge = self.held.remove(&pk);
                }
                // Convert to chart milliseconds at arrival time, not at the
                // next frame's Clock::tick(): the original Judge uses message
                // timestamps.
                // 双打演奏局：raw 路径发过前 6 键，窗口路径只处理其余
                // 边沿，其设备身份由 NKRO 通道的 hDevice 提供；认领不到
                // 就丢弃，不猜区。
                if self.double_live() && self.app.keybind_capture.is_none() {
                    self.route_double_edge(pk, key.state == ElementState::Pressed, key.repeat);
                }
                if edge && !self.double_live() {
                    if let Some(name) = key_name(pk) {
                        if self.app.keybind_capture.is_some() {
                            // Capture needs the untyped physical key, not text.
                            self.raw_keys.push(name.to_string());
                        } else if let Some(lane) = (0..LANE_COUNT)
                            .find(|&i| self.app.config.keybinds.lanes[i].as_str() == name)
                        {
                            // Ignore keys pressed on non-play screens; otherwise
                            // leftovers would enter play with invalid timestamps.
                            if let Some(t) =
                                o2mania_rs::game::chart_time_at(&self.app, Instant::now())
                            {
                                // The edge must be in the very next
                                // game::update's input: routing it through a
                                // staging vector drained in about_to_wait
                                // delays it one frame, and advance_to then
                                // rejects `t <= last_advanced_t`.
                                self.pending_input.lane_events
                                    .push((lane as u8, key.state == ElementState::Pressed, t));
                            }
                        }
                    }
                }
                // winit 0.30 removed ReceivedCharacter: `KeyEvent::text` is
                // the WM_CHAR-like text for this key event. In play/capture the
                // keyboard is read directly and text is never committed.
                if !self.direct_keys() {
                    if let Some(text) = &key.text {
                        for c in text.chars() {
                            self.push_char(c);
                        }
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                // winit reports physical pixels; the viewport and hit regions
                // are logical, so divide by the startup scale factor.
                self.mouse = (position.x as f32 / self.scale, position.y as f32 / self.scale);
                // `hit_at` returns the topmost hit, which is exactly the
                // control whose hover highlight is visible. Compare identities
                // instead of raw coordinates: moving within one button is a
                // no-op, crossing a boundary costs one rebuild.
                let now = o2mania_rs::draw::hit_at(&self.hits, self.mouse.0, self.mouse.1);
                if now != self.hover {
                    self.hover = now;
                    self.dirty = true;
                }
            }
            WindowEvent::MouseInput { state, button, .. } => match button {
                MouseButton::Left => {
                    if state == ElementState::Pressed {
                        self.left_held = true;
                        let now = Instant::now();
                        let is_double = self.last_click.map_or(false, |(t, x, y)| {
                            now.duration_since(t) < Duration::from_millis(350)
                                && (self.mouse.0 - x).abs() < 8.0
                                && (self.mouse.1 - y).abs() < 8.0
                        });
                        if is_double {
                            self.double_clicks.push(self.mouse);
                            self.last_click = None;
                        } else {
                            self.clicks.push(self.mouse);
                            self.last_click = Some((now, self.mouse.0, self.mouse.1));
                        }
                    } else {
                        self.left_held = false;
                    }
                }
                MouseButton::Right => {
                    if state == ElementState::Pressed {
                        self.right_click = Some(self.mouse);
                    }
                }
                _ => {}
            },
            WindowEvent::MouseWheel { delta, .. } => {
                // Wheels report LineDelta, touchpads PixelDelta; both occur in
                // practice and must move the list. Positive = scroll up.
                let d = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => (p.y / (40.0 * self.scale as f64)) as f32,
                };
                self.wheel += if d > 0.0 { -1 } else if d < 0.0 { 1 } else { 0 };
            }
            WindowEvent::Ime(Ime::Enabled) => {
                self.ime_active = true;
                self.ime_skip.clear();
                self.ime_skip_until = None;
            }
            WindowEvent::Ime(Ime::Preedit(_, _)) => {
                self.ime_active = true;
            }
            WindowEvent::Ime(Ime::Commit(s)) => {
                self.ime_skip.clear();
                for ch in s.chars() {
                    if !ch.is_control() {
                        self.typed.push(ch);
                        self.ime_skip.push_back(ch);
                    }
                }
                self.ime_skip_until = Some(Instant::now() + Duration::from_millis(120));
            }
            WindowEvent::Ime(Ime::Disabled) => {
                self.ime_active = false;
            }
            WindowEvent::HoveredFile(_) => {
                self.app.drop_hint = true;
                self.dirty = true;
            }
            WindowEvent::HoveredFileCancelled => {
                self.app.drop_hint = false;
                self.dirty = true;
            }
            WindowEvent::DroppedFile(path) => {
                // A Vec of paths is a batch by construction; `update`
                // dispatches by extension / directory / zip content.
                self.pending_input.dropped_files.push(path);
                self.app.drop_hint = false;
                self.dirty = true;
            }
            WindowEvent::RedrawRequested => {
                // Count real presented frames; the window is settled in
                // about_to_wait, which also runs when no frame was presented.
                self.fps_frames += 1;
                let t = Instant::now();
                let dt = t.duration_since(self.perf_last).as_secs_f64() * 1000.0;
                // Keep the timestamp current even with logging off, so
                // switching it on cannot produce a multi-second first dt.
                // A long gap after a static screen is not a slow frame.
                if self.app.config.debug_level != 0 && dt < 1000.0 {
                    self.perf_dt_sum += dt;
                    self.perf_dt_max = self.perf_dt_max.max(dt);
                    self.perf_dt_min = self.perf_dt_min.min(dt);
                    self.perf_dt_count += 1;
                }
                self.perf_last = t;
                if self.app.config.vsync != self.applied_vsync {
                    self.applied_vsync = self.app.config.vsync;
                    if let Some(gfx) = self.gfx.as_mut() {
                        gfx.set_vsync(self.applied_vsync);
                        self.present_paces = gfx.refresh_paced();
                    }
                }
                if let Some((w, h)) = self.pending_size.take() {
                    if let Some(gfx) = self.gfx.as_mut() {
                        gfx.resize(w, h);
                    }
                }
                let window = match &self.window {
                    Some(w) => Arc::clone(w),
                    None => return,
                };
                let size = window.inner_size();
                let vp = Viewport {
                    w: size.width.max(1) as f32 / self.scale,
                    h: size.height.max(1) as f32 / self.scale,
                    scale: self.scale,
                };
                // Hits come from the SAME layout pass that draws the scene.
                // If a click changed the layout or switched screen, rebuild
                // once afterwards to keep the displayed frame and the next
                // frame's hit regions in sync; otherwise reuse this scene.
                // Only draw_select consumes the cache. Skipping it off Select
                // guarantees no layout_rev change can ever make the play frame
                // pay for list_rows / build_groups / the keysound clustering.
                if matches!(self.app.screen, Screen::Select) {
                    o2mania_rs::game::ensure_list_cache(&self.app, &mut self.list_cache);
                }
                let scene = o2mania_rs::render::build(
                    &self.app,
                    vp,
                    self.mouse,
                    &self.list_cache,
                );
                let cache_done = Instant::now();
                // A Windows modal move/size loop is not a pause: no clock
                // hold, no mute, no BGM resync. winit re-arms WM_PAINT on
                // every window message, so redraws keep arriving while the
                // user drags; if the modal loop withholds a frame completely,
                // Clock::tick() catches up on real time and advance_to
                // consumes the gap at each point's own chart time. Playback
                // (audio thread + chart clock) simply continues.
                let input = std::mem::take(&mut self.pending_input);
                self.app.list_visible = scene.list_visible;
                let rev_before = self.app.layout_rev;
                let screen_before = std::mem::discriminant(&self.app.screen);
                game::update(&mut self.app, &input, &scene.hits);
                // NKRO presses carry a keyboard identity instead of a device
                // id, so they belong to the play that just ended. Leaving
                // them around would mask the next play's lane_down; every
                // normal finish passes through a non-Playing screen first.
                if !matches!(self.app.screen, Screen::Playing(_)) {
                    self.nkro_held.clear();
                    self.raw_edges.clear();
                    #[cfg(target_os = "windows")]
                    nkro::clear();
                }
                let upd_done = Instant::now();
                self.sync_ime(&window);
                // `update` bumps layout_rev when filters / sort / selection
                // change, when a batch import finishes and rescans the
                // libraries, and swaps `screen` on a transition. Those are
                // the reasons the hits-producing build above is stale. Sync
                // the list cache on any non-playing screen, so a rescan done
                // while the library / replay page is open is already visible
                // when the user returns to Select. The play screen has no
                // filter or sort, so it never pays for list_rows here.
                let rebuild = self.app.layout_rev != rev_before
                    || std::mem::discriminant(&self.app.screen) != screen_before;
                let scene = if rebuild {
                    if !matches!(self.app.screen, Screen::Playing(_)) {
                        o2mania_rs::game::ensure_list_cache(&self.app, &mut self.list_cache);
                    }
                    o2mania_rs::render::build(
                        &self.app,
                        vp,
                        self.mouse,
                        &self.list_cache,
                    )
                } else {
                    scene
                };
                // `cover_songs` is exactly the on-screen window of rows, so the
                // cache decodes those songs only -- not every matching song.
                let covers_changed = self.app.ensure_covers(&scene.cover_songs);
                let bga_on = self.app.config.play_bga && self.app.skin.show_bga;
                // BMS #BMPxx layers are published by the worker as an Arc
                // snapshot; DJMAX / video records go straight to the GPU.
                let bms = match &self.app.screen {
                    Screen::Playing(p) if bga_on => p.bga_track
                        .as_ref().map(|w| w.bms_frames()).unwrap_or_default(),
                    _ => Arc::new(Vec::<Arc<BgaImage>>::new()),
                };
                let gpu_bga = match &self.app.screen {
                    Screen::Playing(p) if bga_on => p.bga_track.as_ref().and_then(|w| w.frame()),
                    _ => None,
                };
                let (bga, bga_frames): (Option<&Arc<BgaImage>>, &[Arc<BgaImage>]) =
                    match &self.app.screen {
                        Screen::Playing(p) if bga_on => (p.bga.as_ref(), bms.as_slice()),
                        // With BGA off the play screen draws the static
                        // cover (or the bundled fallback) through Draw::Bga.
                        // No frame list is uploaded; ensure_bga caches on the
                        // stable Arc, so switching the toggle off costs one
                        // texture upload per song rather than per frame.
                        Screen::Playing(p) => (Some(&p.cover), &[]),
                        _ => (self.app.cover_big.as_ref().map(|(_, img)| img), &[]),
                    };
                let cpu0 = Instant::now();
                let build = cpu0.duration_since(t).as_secs_f64() * 1000.0;
                if let Some(gfx) = self.gfx.as_mut() {
                    match gfx.draw(&scene.draws, &self.app.font, bga, bga_frames, &self.app.covers, vp,
                                   gpu_bga.as_ref()) {
                        Ok(a) => self.animating = a,
                        Err(_) => self.animating = false,
                    }
                }
                // Same sample condition as dt. dt = build + cpu + gate +
                // event-loop remainder; these three columns locate which part
                // of the period is actually consumed.
                if self.app.config.debug_level != 0 && dt < 1000.0 {
                    let cpu = cpu0.elapsed().as_secs_f64() * 1000.0;
                    self.perf_cpu_sum += cpu;
                    self.perf_cpu_max = self.perf_cpu_max.max(cpu);
                    self.perf_build_sum += build;
                    self.perf_build_max = self.perf_build_max.max(build);
                    self.perf_cache_sum += cache_done.duration_since(t).as_secs_f64() * 1000.0;
                    self.perf_upd_sum += upd_done.duration_since(cache_done).as_secs_f64() * 1000.0;
                    self.perf_post_sum += cpu0.duration_since(upd_done).as_secs_f64() * 1000.0;
                }
                // `update` may just have switched to Play, and `animating` is
                // only known after the draw. The next actual redraw is queued by
                // about_to_wait; here only decide how long to wait and whether
                // one extra frame is owed (cover decode).
                if covers_changed {
                    self.dirty = true;
                }
                // Keep the hit regions that produced this frame: later
                // CursorMoved events compare against them to decide whether
                // a hover highlight needs a redraw.
                self.hover = o2mania_rs::draw::hit_at(&scene.hits, self.mouse.0, self.mouse.1);
                self.hits = scene.hits;
                // Frame pacing is decided in about_to_wait on an absolute
                // deadline; re-anchoring here would add this draw's cost to
                // every period and make the cadence drift with load.
            }
            _ => {}
        }
    }

    /// Raw keyboard events are the ONLY one of winit 0.30's two event streams
    /// that carries a real device id (WindowEvent::KeyboardInput always
    /// reports the root device). Two identical keyboards therefore stay
    /// independent; the separate NKRO channel supplies the same hardware
    /// identity for keys outside the boot report.
    fn device_event(&mut self, _el: &ActiveEventLoop, device_id: DeviceId,
                    event: DeviceEvent) {
        // A role change or "重新识别" rewinds device_step. Compare it with
        // the number of devices already identified: the old set belongs to
        // the previous round and would otherwise reject the FIRST keyboard
        // of the new round as "already known".
        if let Some(pr) = &self.app.double_prompt {
            if pr.device_step as usize <= self.ident_devices.len() {
                self.ident_devices.clear();
            }
        } else {
            self.ident_devices.clear();
        }
        match event {
            DeviceEvent::Added => {
                // An Added event is emitted for every raw-input device. Keep
                // an identification already made in this session; an unknown
                // device is marked -1 so `player_of` can still try the durable
                // interface name. Clearing unconditionally used to drop the
                // session mapping and fall back to the name on every hotplug.
                self.dev_zone.entry(device_id).or_insert(-1);
            }
            DeviceEvent::Removed => {
                // Added/Removed are emitted for every raw-input device, mice
                // included: only a keyboard that was actually bound to a
                // player restarts identification.
                let prev = self.dev_zone.remove(&device_id).unwrap_or(-1);
                let was_bound = prev >= 0;
                // Only clear this keyboard's held entries: the other player
                // may still be holding the very same physical key.
                self.raw_held.retain(|(id, _)| *id != device_id);
                if was_bound {
                    // Claimed presses are keyed by KEYBOARD (player index),
                    // and `dev_zone` stored that same index, so drop this
                    // keyboard's entries directly. Clearing all of them would
                    // erase the OTHER keyboard's seventh key and leave its
                    // hold stuck on focus loss / device removal. Consulting
                    // the current roles here would wrongly skip the cleanup
                    // when the device is unplugged outside a double play.
                    self.nkro_held.retain(|(p, _)| *p != prev as usize);
                    if let Some(p) = self.app.double_prompt.as_mut() {
                        // Back to "waiting for the 1P keyboard" when two
                        // keyboards must be identified; a single-player
                        // session stays complete. Setting 0 left the prompt
                        // showing "第 0 把键盘" while the `> 0` guard
                        // rejected every subsequent key press.
                        p.device_step = o2mania_rs::game::double_device_step(p.roles);
                    }
                    self.ident_devices.clear();
                }
                self.dirty = true;
            }
            DeviceEvent::Key(key) => {
                let pk = key.physical_key;
                let down = key.state == ElementState::Pressed;
                // auto-repeat / duplicate filtering is per (device, key).
                let real_edge = if down {
                    self.raw_held.insert((device_id, pk))
                } else {
                    self.raw_held.remove(&(device_id, pk))
                };
                if !real_edge { return }
                // 角色选择窗口的键盘识别：只有两区都是玩家时才需要区分
                // 两把键盘；单玩家局任何键盘都驱动那一区，无需识别。
                if let Some(pr) = self.app.double_prompt.as_mut() {
                    let total = pr.roles.iter()
                        .filter(|r| **r == ZoneRole::Player).count() as u8;
                    if total > 1 && pr.device_step > 0 && pr.device_step <= total {
                        // Only a PRESS identifies a device, and a device that
                        // already identified one player can never identify
                        // another. Seven keys on the first keyboard are still
                        // one keyboard: without this set, each press bumped
                        // device_step and the window claimed two keyboards
                        // were recognised. `dev_zone` alone cannot express
                        // this because hotplug / Added events can rewrite it.
                        if !down { return }
                        let idx = pr.device_step - 1;
                        if self.ident_devices.contains(&device_id)
                            || self.dev_zone.get(&device_id)
                                .is_some_and(|&v| v >= 0 && (v as usize) < idx as usize) {
                            self.app.notice = Some("请按另一把键盘".into());
                            self.dirty = true;
                            return;
                        }
                        if let Some(name) = device_name(device_id) {
                            // p1_device / p2_device are PLAYER indices (0/1),
                            // not zone numbers: player_zones maps them back to
                            // the actual left/right zone at play time.
                            if idx == 0 { self.app.config.p1_device = name; }
                            else { self.app.config.p2_device = name; }
                            self.dev_zone.insert(device_id, idx as i8);
                            pr.device_step += 1;
                        } else {
                            // No durable interface name: keep the session-only
                            // id and do not write settings.ini.
                            self.dev_zone.insert(device_id, idx as i8);
                            pr.device_step += 1;
                        }
                        let notice = format!(
                            "已识别 {} 的键盘", if pr.device_step <= total { "下一把" } else { "全部" });
                        self.ident_devices.push(device_id);
                        self.app.notice = Some(notice);
                        self.dirty = true;
                        let _ = self.app.config.save();
                        // The NKRO channel registers collections by durable
                        // interface name; a new identification changes them.
                        #[cfg(target_os = "windows")]
                        nkro::update_keys(&self.app.config.p1_device,
                                          &self.app.config.p2_device);
                        return;
                    }
                }
                if !self.double_live() || self.app.keybind_capture.is_some() { return }
                let Some(zone) = self.zone_for_device(device_id) else { return };
                let Some(name) = key_name(pk) else { return };
                let kb = &self.app.config.keybinds;
                let zones = self.player_zones();
                // 两个玩家共用同一对下落速度快捷键，由区分键盘决定调谁。
                if name == kb.shortcuts[keys::SH_SLOWER].as_str() {
                    self.pending_input.slower[zone as usize] = true;
                    return;
                }
                if name == kb.shortcuts[keys::SH_FASTER].as_str() {
                    self.pending_input.faster[zone as usize] = true;
                    return;
                }
                let table = Self::lane_table_for(&zones, zone, kb);
                let Some(i) = table.iter().position(|n| n.as_str() == name) else { return };
                if let Some(t) = o2mania_rs::game::chart_time_at(&self.app, Instant::now()) {
                    self.pending_input.lane_events.push(
                        ((zone as usize * LANE_COUNT + i) as u8, down, t));
                }
                // Raw edge actually sent: remember its device so the merged
                // window event can consume exactly this edge instead of
                // firing twice. Keys outside the boot report are handled by
                // the NKRO channel, not by this queue.
                self.raw_edges.push_back((Instant::now(), device_id, pk, down));
                if self.raw_edges.len() > 256 { self.raw_edges.pop_front(); }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if self.gfx.is_none() || self.window.is_none() {
            return;
        }
        // A background queue that just drained changed App state in this
        // frame's update; owe one more redraw so the new rows / table show.
        let bg_active = !self.app.bg_jobs.is_empty();
        if self.bg_was_active && !bg_active { self.dirty = true; }
        self.bg_was_active = bg_active;
        // The renderer's counters accumulate from Gfx::new. Discard that
        // backlog when logging is switched on, so the first logged window
        // contains only its own 0.5 s of compose / upload / quad counts.
        if (self.app.config.debug_level != 0) != self.perf_log_active {
            self.perf_log_active = self.app.config.debug_level != 0;
            if self.perf_log_active {
                // Icon facts, once, at the point logging becomes active:
                // window, both WM_SETICON slots, both class slots and the
                // exe's icon group all exist by then.
                if let Some(w) = &self.window {
                    write_icon_diag(w);
                }
                if let Some(gfx) = self.gfx.as_mut() {
                    let _ = gfx.take_perf();
                }
                let _ = o2mania_rs::game::diag::take();
                self.perf_silent = 0;
                self.perf_lrev_last = self.app.layout_rev;
                self.perf_dt_sum = 0.0;
                self.perf_dt_max = 0.0;
                self.perf_dt_min = f64::MAX;
                self.perf_dt_count = 0;
                self.perf_gate_sum = 0.0;
                self.perf_gate_skip = 0;
                self.perf_cpu_sum = 0.0;
                self.perf_cpu_max = 0.0;
                self.perf_build_sum = 0.0;
                self.perf_build_max = 0.0;
                self.perf_cache_sum = 0.0;
                self.perf_upd_sum = 0.0;
                self.perf_post_sum = 0.0;
            }
        }
        // Settle the fps window by elapsed time, not by frame count. Static
        // on-demand screens can go seconds with zero frames; the old
        // ">= 2 frames in 0.5 s" guard then left the HUD frozen at the last
        // high playing/setting value forever. about_to_wait runs even with no
        // presented frame, so zero frames now measures as zero. Only a change
        // in the displayed number earns a redraw.
        let now = Instant::now();
        if now.duration_since(self.fps_window) >= FPS_WINDOW {
            let span = now.duration_since(self.fps_window).as_secs_f64();
            let measured = if span > 0.0 { self.fps_frames as f64 / span } else { 0.0 };
            // Compare in the same rounding the HUD uses: f64::round() is
            // half-away-from-zero while "{:.0}" is half-to-even.
            if format!("{:.0}", measured) != format!("{:.0}", self.app.fps) {
                self.app.fps = measured;
                self.dirty = true;
            }
            self.fps_window = now;
            if self.app.config.debug_level != 0 {
                self.write_debug_line(measured, self.fps_frames, span * 1000.0);
            }
            self.fps_frames = 0;
        }
        let window = self.window.as_ref().map(Arc::clone);
        if let Some(w) = &window {
            self.sync_ime(w);
        }
        if self.ime_skip_until.map_or(false, |t| Instant::now() >= t) {
            self.ime_skip.clear();
            self.ime_skip_until = None;
        }
        // Silent-wake fast path. winit's Windows backend waits with
        // MsgWaitForMultipleObjectsEx(QS_ALLINPUT), which also wakes on raw
        // input / DWM / modifier / occlusion chatter that never changes the
        // picture. Every such wake used to run the whole Input build below:
        // held-mask resolution, device -> player lookups, KEY_CODES linear
        // searches, 16 shortcut string comparisons and accumulate(). With
        // several thousand wake-ups a second that alone is a sustained load
        // on EVERY screen. Nothing here can produce a frame, so park again
        // immediately. Input stays queued in self.clicks / self.just / etc.
        // and is consumed on the first real frame; no event is lost, because
        // any event that owes a frame went through window_event's dirty
        // whitelist, or through the fps / worker / background checks above.
        let playing = matches!(self.app.screen, Screen::Playing(_));
        let animate = playing || (self.animating && self.focused);
        // Worker-driven modals have no input events while they run; they need
        // frames so pump_import_job / pump_chart_job / pump_bg can complete.
        // Treat that as dirty HERE, before the fast path, so a running job can
        // never be parked into an indefinite Wait. Computed once and reused by
        // both branches below.
        let busy = self.app.chart_job.is_some() || self.app.import_job.is_some()
            || !self.app.bg_jobs.is_empty();
        if busy { self.dirty = true; }
        if !animate && !self.dirty {
            if self.app.config.debug_level != 0 { self.perf_silent += 1; }
            let deadline = if self.app.config.show_fps {
                Some((self.fps_window + FPS_WINDOW).max(Instant::now()))
            } else {
                None
            };
            el.set_control_flow(match deadline {
                Some(d) => ControlFlow::WaitUntil(d),
                None => ControlFlow::Wait,
            });
            return;
        }
        let mut input = Input::default();
        if std::mem::take(&mut self.repeat_backspace) { input.backspace = true; }
        input.typed = std::mem::take(&mut self.typed);
        input.mouse = self.mouse;
        input.mouse_held = self.left_held;
        input.click = self.clicks.drain(..).next();
        input.double_click = self.double_clicks.drain(..).next();
        input.wheel = std::mem::take(&mut self.wheel);
        // Coordinates go to game.rs as-is: song rows open the context menu,
        // every other screen turns them into "back".
        input.right_click = self.right_click.take();
        if self.double_live() {
            // Resolve each held (device, key) through the SAME device -> player
            // -> zone path as device_event. Matching only the physical key
            // would let the other keyboard's identical key keep this zone's
            // down mask set, so focus-loss / device-removal never releases
            // this zone's hold.
            // zone_for_device also falls back to the persistent p1_device /
            // p2_device names, so this mask and device_event cannot disagree
            // after an Added event clears the session-only dev_zone slot.
            let held: Vec<(DeviceId, PhysicalKey)> = self.raw_held.iter().copied().collect();
            let zones = self.player_zones();
            // Resolve every (zone, key name) before borrowing `keybinds`:
            // `zone_for_device` needs &mut self, while the lane-table lookup
            // below holds an immutable borrow of self.app.config.
            let resolved: Vec<(u8, String)> = held.into_iter()
                .filter_map(|(id, pk)| {
                    let z = self.zone_for_device(id)?;
                    let name = key_name(pk)?;
                    Some((z, name.to_string()))
                }).collect();
            let kb = &self.app.config.keybinds;
            for (z, name) in resolved {
                let table = Self::lane_table_for(&zones, z, kb);
                if let Some(i) = table.iter().position(|n| n.as_str() == name) {
                    input.lane_down[z as usize * LANE_COUNT + i] = true;
                }
            }
            // The keyboard class driver sees the merged NKRO stream, so a
            // seventh simultaneous lane key never enters `raw_held`. Its
            // keyboard was recorded when the press was claimed; use that
            // same pairing here, or focus-loss / device-removal would think
            // the hold was released.
            let nkro_held: Vec<(usize, String)> = self.nkro_held.iter().cloned().collect();
            for (p, name) in nkro_held {
                let Some(z) = zones.get(p).copied().flatten() else { continue };
                let table = Self::lane_table_for(&zones, z, kb);
                if let Some(i) = table.iter().position(|n| n.as_str() == name) {
                    input.lane_down[z as usize * LANE_COUNT + i] = true;
                }
            }
        } else {
            for (lane, name) in self.app.config.keybinds.lanes.iter().enumerate() {
                if let Some(code) = key_code(name) {
                    input.lane_down[lane] = self.held.contains(&PhysicalKey::Code(code));
                }
            }
        }
        input.key_presses = std::mem::take(&mut self.raw_keys);
        // Ctrl/Command combos are only used for text copy/paste.
        let ctrl = self.held.contains(&PhysicalKey::Code(KeyCode::ControlLeft))
            || self.held.contains(&PhysicalKey::Code(KeyCode::ControlRight))
            || self.held.contains(&PhysicalKey::Code(KeyCode::SuperLeft))
            || self.held.contains(&PhysicalKey::Code(KeyCode::SuperRight));
        // Read-only for the whole loop; the other mutable borrows below are
        // on disjoint State fields, so cloning 23 Strings every frame (5520
        // allocations/s at 240 fps) is pure waste.
        let kb = &self.app.config.keybinds;
        let just = std::mem::take(&mut self.just);
        for pk in just {
            let Some(name) = key_name(pk) else { continue };
            // Ctrl+C / Ctrl+V stay standard system shortcuts, not bindable.
            if ctrl && name == "KeyC" {
                if let (Some(cb), Some(text)) = (
                    self.clipboard.as_mut(),
                    o2mania_rs::game::text_for_clipboard(&self.app),
                ) {
                    let _ = cb.set_text(text);
                }
                continue;
            }
            if ctrl && name == "KeyV" {
                if let Some(cb) = self.clipboard.as_mut() {
                    if let Ok(text) = cb.get_text() {
                        input.typed.extend(text.chars().filter(|c| !c.is_control()));
                    }
                }
                continue;
            }
            match name {
                n if n == kb.shortcuts[keys::SH_PAGE_UP].as_str() => input.page_up = true,
                n if n == kb.shortcuts[keys::SH_PAGE_DOWN].as_str() => input.page_down = true,
                n if n == kb.shortcuts[keys::SH_ENTER].as_str() || n == "NumpadEnter" => input.enter = true,
                n if n == kb.shortcuts[keys::SH_BACKSPACE].as_str() => input.backspace = true,
                n if n == kb.shortcuts[keys::SH_ESCAPE].as_str() => input.escape = true,
                // Play / select screen note-fall multiplier, one step per press.
                // 双打演奏局由 device_event 按键盘分区填这两项；这里只管
                // 选曲页 / 其它界面，避免同一按键被调速两次。
                n if n == kb.shortcuts[keys::SH_SLOWER].as_str() && !self.double_live() => input.slower[0] = true,
                n if n == kb.shortcuts[keys::SH_FASTER].as_str() && !self.double_live() => input.faster[0] = true,
                // 播放→速度：三档与原版一致（0.2 步进、0.2..4.0）。
                n if n == kb.shortcuts[keys::SH_RATE_DOWN].as_str() => input.rate_down = true,
                n if n == kb.shortcuts[keys::SH_RATE_UP].as_str() => input.rate_up = true,
                n if n == kb.shortcuts[keys::SH_RATE_NORMAL].as_str() => input.rate_normal = true,
                n if n == kb.shortcuts[keys::SH_AUTO_PLAY].as_str() => input.auto_play = true,
                n if n == kb.shortcuts[keys::SH_PLAY_START].as_str() => input.play_start = true,
                n if n == kb.shortcuts[keys::SH_PAUSE].as_str() => input.pause = true,
                n if n == kb.shortcuts[keys::SH_FAVORITE].as_str() => input.favorite = true,
                n if n == kb.shortcuts[keys::SH_PREV_SONG].as_str() => input.prev_song = true,
                n if n == kb.shortcuts[keys::SH_NEXT_SONG].as_str() => input.next_song = true,
                // 分段练习：固定用主键盘 1 / 2 / 3，但已被自定义键位
                // 占用的数字键让位给绑定，避免一键两用。
                "Digit1" if !kb.name_in_use("Digit1") => input.seg_start = true,
                "Digit2" if !kb.name_in_use("Digit2") => input.seg_end = true,
                "Digit3" if !kb.name_in_use("Digit3") => input.seg_clear = true,
                _ => {}
            }
        }
        accumulate(&mut self.pending_input, input);
        // Play needs a steady clock; a static screen needs frames only for
        // on-demand draws and its clipped-title marquee. request_redraw
        // belongs here: winit emits RedrawRequested right after the event
        // batch for a requested redraw. `playing` / `animate` / `dirty` come
        // from the fast-path computation above; no screen, animation or
        // worker state can change between the two.
        let frame = self.frame_interval();
        if animate {
            // Absolute deadline, absolute pacer. The wait belongs to the event
            // loop, not to this callback: winit's WaitUntil blocks in
            // MsgWaitForMultipleObjectsEx (plus its high-resolution timer) so
            // the gap between two frames costs no CPU, while any input message
            // still wakes it immediately. The old sleep + 1 ms yield_now spin
            // and ControlFlow::Poll kept a core busy for the entire session,
            // including an idle Select screen with one scrolling title.
            let now = Instant::now();
            let due = if let Some(f) = frame {
                if self.next_frame <= now {
                    // Behind schedule (draw + GPU cost exceeded one gate):
                    // resume immediately instead of paying another interval.
                    if self.app.config.debug_level != 0 {
                        self.perf_gate_skip += 1;
                    }
                    self.next_frame = now;
                    true
                } else if self.next_frame > now + f {
                    // Only a wildly stale deadline needs re-anchoring.
                    self.next_frame = now + f;
                    false
                } else {
                    false
                }
            } else {
                // Fifo-only backend: present() is the sole pacer, so every
                // pass through about_to_wait owes a frame -- but only while
                // playing. `frame_interval` guarantees this branch is
                // unreachable on a static screen; guarding it anyway makes a
                // static screen park in Wait instead of re-posting WM_PAINT
                // forever.
                playing
            };
            if let Some(f) = frame {
                if self.app.config.debug_level != 0 && !due {
                    self.perf_gate_sum +=
                        self.next_frame.saturating_duration_since(now).as_secs_f64() * 1000.0;
                }
                if due { self.next_frame += f; }
            }
            // A wake-up that arrived BEFORE the deadline (mouse move, key,
            // worker message) is not a frame. Requesting one anyway used to
            // turn each input burst into extra full scene rebuilds.
            if due {
                self.dirty = false;
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            // Mailbox / Immediate present on the refresh but never block
            // acquire, so WaitUntil is the only interval; no second interval
            // is folded into the period. frame_interval() now returns None
            // ONLY on a Playing + Fifo backend: there acquire/present is the
            // sole pacer. A static screen must never land on Poll even if a
            // backend reports Fifo -- that was one of the paths that kept the
            // CPU busy on every page.
            el.set_control_flow(match (frame, playing) {
                (Some(_), _) => ControlFlow::WaitUntil(self.next_frame),
                (None, true) => ControlFlow::Poll,
                (None, false) => ControlFlow::Wait,
            });
        } else {
            // Static screens: on-demand draws. A running worker already set
            // `dirty` before the fast path, so pump_import_job / pump_chart_job
            // / pump_bg keep getting frames without a second check here.
            // The gate only suppresses the
            // high-frequency Moved/CursorMoved burst of a window drag.
            let gated = frame.is_some() && Instant::now() < self.next_frame;
            if self.dirty && !gated {
                self.dirty = false;
                if let Some(f) = frame {
                    self.next_frame = Instant::now() + f;
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            // A fps window must expire even when no frame is owed: under a
            // bare Wait the loop never wakes, so the measured rate would
            // freeze again. Only the fps display buys this wake-up, and it
            // wakes the event loop, not the renderer.
            let mut deadline = if self.app.config.show_fps {
                Some((self.fps_window + FPS_WINDOW).max(Instant::now()))
            } else {
                None
            };
            // A gated dirty frame needs a wake-up or Wait never fires.
            if self.dirty && frame.is_some() {
                let d = self.next_frame.max(Instant::now());
                deadline = Some(deadline.map_or(d, |x| x.min(d)));
            }
            el.set_control_flow(match deadline {
                Some(d) => ControlFlow::WaitUntil(d),
                None => ControlFlow::Wait,
            });
        }
    }
}

fn main() {
    // The game binary takes no command-line flags. Offset / volume / speed
    // live in the GUI settings, song folders in the library manager, auto-play
    // on a button.
    let config = Config::load();
    let event_loop = match EventLoop::new() {
        Ok(e) => e,
        Err(_) => return,
    };
    let mut state = State::new(config);
    let _ = event_loop.run_app(&mut state);
}
