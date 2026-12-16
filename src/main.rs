// No black console window behind the game on Windows.
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use o2mania_rs::chart::LANE_COUNT;
use o2mania_rs::config::Config;
use o2mania_rs::draw::Viewport;
use o2mania_rs::game::{self, App, Input, Screen};
use o2mania_rs::gfx::Gfx;
use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};
use winit::event::{
    ElementState, Event, Ime, KeyboardInput, MouseButton, MouseScrollDelta, VirtualKeyCode as Vk,
    WindowEvent,
};
use winit::event_loop::{ControlFlow, EventLoop};
use winit::window::WindowBuilder;

const LANE_VK: [Vk; LANE_COUNT] = [Vk::S, Vk::D, Vk::F, Vk::Space, Vk::J, Vk::K, Vk::L];

#[cfg(target_os = "windows")]
const APP_ICO: &[u8] = include_bytes!("../assets/o2mania-rs.ico");

/// The DIB of one square ICO entry: BITMAPINFOHEADER with biHeight = 2*h,
/// bottom-up BGRA XOR pixels, then the 1bpp AND mask. This is exactly the
/// RT_ICON resource format, so the same bytes feed both winit and Win32.
#[cfg(target_os = "windows")]
fn ico_dib(ico: &'static [u8], want: u32) -> Option<&'static [u8]> {
    let u16le = |b: &[u8]| u16::from_le_bytes([b[0], b[1]]) as usize;
    let u32le = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
    if ico.len() < 6 || u16le(&ico[2..4]) != 1 {
        return None;
    }
    for i in 0..u16le(&ico[4..6]) {
        let e = 6 + i * 16;
        if e + 16 > ico.len() {
            break;
        }
        let w = if ico[e] == 0 { 256 } else { ico[e] as usize };
        let h = if ico[e + 1] == 0 { 256 } else { ico[e + 1] as usize };
        let bpp = u16le(&ico[e + 6..e + 8]);
        let size = u32le(&ico[e + 8..e + 12]);
        let off = u32le(&ico[e + 12..e + 16]);
        if w == want as usize
            && h == want as usize
            && bpp == 32
            && off.checked_add(size).map_or(false, |end| end <= ico.len())
            && size >= 40 + w * h * 4
        {
            return Some(&ico[off..off + size]);
        }
    }
    None
}

/// winit's `Icon::from_rgba` wants top-down RGBA; the ICO XOR bitmap is
/// bottom-up BGRA. Only the XOR part is used -- the AND mask is handled by
/// CreateIcon / CreateIconFromResourceEx themselves.
#[cfg(target_os = "windows")]
fn winit_icon_from_dib(dib: &[u8], size: u32) -> Option<winit::window::Icon> {
    let s = size as usize;
    let u16le = |b: &[u8]| u16::from_le_bytes([b[0], b[1]]) as usize;
    let u32le = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
    if dib.len() < 40 + s * s * 4 || u32le(&dib[0..4]) != 40 || u16le(&dib[14..16]) != 32 {
        return None;
    }
    let xor = &dib[40..40 + s * s * 4];
    let mut rgba = vec![0u8; s * s * 4];
    for y in 0..s {
        for x in 0..s {
            let a = ((s - 1 - y) * s + x) * 4;
            let b = (y * s + x) * 4;
            rgba[b] = xor[a + 2];
            rgba[b + 1] = xor[a + 1];
            rgba[b + 2] = xor[a];
            rgba[b + 3] = xor[a + 3];
        }
    }
    winit::window::Icon::from_rgba(rgba, size, size).ok()
}

/// winit registers its window class with `hIcon = hIconSm = 0` and only sends
/// WM_SETICON. Windows queries the class icon as well as WM_GETICON when it
/// builds a taskbar button, and ICON_BIG / ICON_SMALL are documented as
/// SM_CXICON (32) and SM_CXSMICON (16) -- not the 256px image a single
/// from_rgba icon would give both. Set all four slots to the documented sizes.
/// Taskbar buttons are keyed by AppUserModelID. With no explicit ID the
/// shell derives one from the exe path and caches the button icon under it;
/// that cache entry still holds the generic icon from an earlier build even
/// though the exe's RT_GROUP_ICON is now valid. A distinct explicit ID gets a
/// fresh key, and with no shortcut carrying that ID the shell falls back to
/// the process's backing executable -- the same icon the file icon uses.
#[cfg(target_os = "windows")]
mod appid {
    #[link(name = "shell32")]
    extern "system" {
        fn SetCurrentProcessExplicitAppUserModelID(id: *const u16) -> i32;
    }

    /// Must run before any window exists. Pascal-cased, no spaces, not a path,
    /// and deliberately different from the ID tried by an earlier build.
    pub fn set() {
        let id: Vec<u16> = "Wanshuiyin.O2ManiaRs.Game\0".encode_utf16().collect();
        unsafe {
            SetCurrentProcessExplicitAppUserModelID(id.as_ptr());
        }
    }
}

/// Win11 builds the button from the window's Shell property store, not from
/// WM_SETICON: an explicit AppUserModelID with no relaunch properties makes the
/// shell look for a Start Menu shortcut carrying that ID, and fall back to a
/// generic icon when there is none. Declare the icon resource on the window
/// itself so the taskbar group resolves to the exe's own icon.
#[cfg(target_os = "windows")]
mod shellprops {
    use std::ffi::c_void;

    // {9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, in GUID memory layout.
    const FMTID_APPUSERMODEL: [u8; 16] = [
        0x55, 0x28, 0x4c, 0x9f, 0x79, 0x9f, 0x39, 0x4b,
        0xa8, 0xd0, 0xe1, 0xd4, 0x2d, 0xe1, 0xd5, 0xf3,
    ];
    // {886D8EEB-8CF2-4446-8D02-CDBA1DBDCF99}
    const IID_IPROPERTYSTORE: [u8; 16] = [
        0xeb, 0x8e, 0x6d, 0x88, 0xf2, 0x8c, 0x46, 0x44,
        0x8d, 0x02, 0xcd, 0xba, 0x1d, 0xbd, 0xcf, 0x99,
    ];
    const PID_RELAUNCH_COMMAND: u32 = 2;
    const PID_RELAUNCH_ICON: u32 = 3;
    const PID_RELAUNCH_NAME: u32 = 4;
    const PID_ID: u32 = 5;
    const VT_LPWSTR: u16 = 31;
    const COINIT_APARTMENTTHREADED: u32 = 2;

    #[repr(C)]
    struct PropertyKey {
        fmtid: [u8; 16],
        pid: u32,
    }

    /// 24 bytes on x86_64: vt + 3 reserved words + 16-byte union.
    #[repr(C)]
    struct PropVariant {
        vt: u16,
        r1: u16,
        r2: u16,
        r3: u16,
        ptr: *const u16,
        pad: usize,
    }

    impl PropVariant {
        fn str_value(s: &[u16]) -> Self {
            Self {
                vt: VT_LPWSTR,
                r1: 0,
                r2: 0,
                r3: 0,
                ptr: s.as_ptr(),
                pad: 0,
            }
        }
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHGetPropertyStoreForWindow(
            hwnd: isize,
            riid: *const [u8; 16],
            ppv: *mut *mut c_void,
        ) -> i32;
    }
    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> i32;
    }

    type SetValueFn = unsafe extern "system" fn(
        *mut c_void,
        *const PropertyKey,
        *const PropVariant,
    ) -> i32;
    type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;

    fn wide(s: &str) -> Vec<u16> {
        let mut v: Vec<u16> = s.encode_utf16().collect();
        v.push(0);
        v
    }

    /// Must be called after the HWND exists. Relaunch properties go first;
    /// setting the ID triggers the taskbar refresh that reads them.
    pub fn apply(hwnd: isize, app_id: &str) {
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(_) => return,
        };
        // Standard resource format: a leading '-' means a resource ID, not an
        // icon index. build.rs writes this group icon as ID 1, which is also
        // the one Explorer shows as the file icon.
        let icon_resource = format!("{},-1", exe.to_string_lossy());
        let command = wide(&exe.to_string_lossy());
        let name = wide("o2mania-rs");
        let icon = wide(&icon_resource);
        let id = wide(app_id);

        unsafe {
            CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED);
            let mut store: *mut c_void = std::ptr::null_mut();
            if SHGetPropertyStoreForWindow(hwnd, &IID_IPROPERTYSTORE, &mut store) != 0
                || store.is_null()
            {
                return;
            }
            let vtbl = *(store as *const *const usize);
            let set_value: SetValueFn = std::mem::transmute(*vtbl.add(6));
            let set = |pid: u32, value: &[u16]| {
                let key = PropertyKey {
                    fmtid: FMTID_APPUSERMODEL,
                    pid,
                };
                set_value(store, &key, &PropVariant::str_value(value));
            };
            set(PID_RELAUNCH_COMMAND, &command);
            set(PID_RELAUNCH_NAME, &name);
            set(PID_RELAUNCH_ICON, &icon);
            set(PID_ID, &id);
            let release: ReleaseFn = std::mem::transmute(*vtbl.add(2));
            release(store);
        }
    }
}

#[cfg(target_os = "windows")]
mod winicon {
    use winit::platform::windows::WindowExtWindows;
    use winit::window::Window;

    const WM_SETICON: u32 = 0x0080;
    const GCLP_HICON: i32 = -14;
    const GCLP_HICONSM: i32 = -34;

    #[link(name = "user32")]
    extern "system" {
        fn CreateIconFromResourceEx(
            bits: *const u8,
            size: u32,
            icon: i32,
            version: u32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> isize;
        fn SetClassLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
        fn SendMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    }

    fn hicon(dib: &[u8], size: u32) -> Option<isize> {
        // The API requires a DWORD-aligned buffer; a fresh Vec guarantees it.
        let buf = dib.to_vec();
        let h = unsafe {
            CreateIconFromResourceEx(
                buf.as_ptr(),
                buf.len() as u32,
                1,
                0x0003_0000,
                size as i32,
                size as i32,
                0,
            )
        };
        (h != 0).then_some(h)
    }

    pub fn apply(window: &Window, dib_small: &[u8], dib_big: &[u8]) {
        let (small, big) = match (hicon(dib_small, 16), hicon(dib_big, 32)) {
            (Some(s), Some(b)) => (s, b),
            _ => return,
        };
        let hwnd = window.hwnd() as isize;
        unsafe {
            SetClassLongPtrW(hwnd, GCLP_HICONSM, small);
            SetClassLongPtrW(hwnd, GCLP_HICON, big);
            SendMessageW(hwnd, WM_SETICON, 0, small); // ICON_SMALL
            SendMessageW(hwnd, WM_SETICON, 1, big); // ICON_BIG
        }
    }
}

/// Merge one MainEventsCleared batch into the not-yet-consumed input.
/// Key edges and clicks are kept until a RedrawRequested consumes them; held
/// state and the pointer are snapshots, so the newest batch wins there.
fn accumulate(pending: &mut Input, batch: Input) {
    pending.lane_down = batch.lane_down;
    // 边沿必须无损累积：原版逐条派发事件队列，每帧只留一个布尔会把
    // 同轨连打压成一次，也让判定时刻被量化到帧。
    pending.lane_events.extend(batch.lane_events);
    pending.up |= batch.up;
    pending.down_key |= batch.down_key;
    pending.left |= batch.left;
    pending.right |= batch.right;
    pending.enter |= batch.enter;
    pending.escape |= batch.escape;
    pending.tab |= batch.tab;
    pending.delete |= batch.delete;
    pending.backspace |= batch.backspace;
    pending.slower |= batch.slower;
    pending.faster |= batch.faster;
    pending.typed.extend(batch.typed);
    pending.mouse = batch.mouse;
    pending.mouse_held = batch.mouse_held;
    pending.click = pending.click.or(batch.click);
    pending.double_click = pending.double_click.or(batch.double_click);
    pending.wheel += batch.wheel;
    pending.right_click = pending.right_click.or(batch.right_click);
}

fn main() {
    #[cfg(target_os = "windows")]
    appid::set();
    // No command-line flags at all. Offset / volume / speed live in the GUI
    // settings, song folders in the library manager, auto-play on a button.
    let config = Config::load();

    let event_loop = EventLoop::new();
    #[cfg(target_os = "windows")]
    let icon_small = ico_dib(APP_ICO, 16).and_then(|d| winit_icon_from_dib(d, 16));
    #[cfg(target_os = "windows")]
    let icon_big = ico_dib(APP_ICO, 32).and_then(|d| winit_icon_from_dib(d, 32));
    #[cfg(not(target_os = "windows"))]
    let icon_small: Option<winit::window::Icon> = None;
    let mut builder = WindowBuilder::new()
        .with_title("o2mania-rs")
        .with_inner_size(winit::dpi::LogicalSize::new(1280.0f64, 820.0f64))
        // Drag-resize floor: window manager enforces this via WM_GETMINMAXINFO
        // / equivalent, so the play-field layout never gets a smaller viewport.
        .with_min_inner_size(winit::dpi::LogicalSize::new(1280.0f64, 720.0f64))
        .with_window_icon(icon_small);
    #[cfg(target_os = "windows")]
    {
        use winit::platform::windows::WindowBuilderExtWindows;
        builder = builder.with_taskbar_icon(icon_big);
    }
    let window = match builder.build(&event_loop) {
        Ok(w) => w,
        Err(_) => return,
    };
    #[cfg(target_os = "windows")]
    {
        use winit::platform::windows::{IconExtWindows, WindowExtWindows};
        if let (Some(s), Some(b)) = (ico_dib(APP_ICO, 16), ico_dib(APP_ICO, 32)) {
            winicon::apply(&window, s, b);
        }
        // ICON_BIG from the exe's own RT_GROUP_ICON (ID 1, written by build.rs).
        // 256x256 so the taskbar only ever scales down; the same Icon instance
        // goes to both slots. Falls back to the builder/winicon HICONs if the
        // resource cannot be loaded.
        if let Ok(ic) = winit::window::Icon::from_resource(
            1,
            Some(winit::dpi::PhysicalSize::new(256, 256)),
        ) {
            window.set_taskbar_icon(Some(ic.clone()));
            window.set_window_icon(Some(ic));
        }
        shellprops::apply(window.hwnd() as isize, "Wanshuiyin.O2ManiaRs.Game");
    }
    // winit 0.28 的 IME 需要在窗口上显式允许；否则中文/日文/韩文候选
    // 只会留下拼音/假名等 ASCII 按键，提交后的字符进不了输入框。
    window.set_ime_allowed(true);

    let mut gfx = match Gfx::new(&window) {
        Ok(g) => g,
        Err(_) => return,
    };

    // Gfx::new 固定用 AutoVsync；启动时先按 settings.ini 纠正一次，否则
    // 存了「垂直同步关」的机器会一直跑在 AutoVsync 上。
    let startup_vsync = config.vsync;
    gfx.set_vsync(startup_vsync);

    let mut app = App::new(config);
    let mut held: HashSet<Vk> = HashSet::new();
    let mut just: Vec<Vk> = Vec::new();
    // 每条轨道键的按下/松开事件，按到达顺序带谱面时刻戳。
    let mut lane_events: Vec<(u8, bool, f64)> = Vec::new();
    // `-` / `=` 这类 OEM 键在部分布局或 IME 开启时 winit 会给
    // `virtual_keycode: None`，整个 KeyboardInput 模式就匹配不上。物理
    // scancode 与布局无关，用它兜住调速键的边沿（press 一次只走一步）。
    let mut held_sc: HashSet<u32> = HashSet::new();
    let mut just_sc: Vec<u32> = Vec::new();
    let mut typed: Vec<char> = Vec::new();
    // IME 提交走 Ime::Commit；部分平台还会为同一批字符补发
    // ReceivedCharacter，用短时队列吞掉重复，避免中文被打两遍。
    let mut ime_active = false;
    let mut ime_skip: VecDeque<char> = VecDeque::new();
    let mut ime_skip_until: Option<Instant> = None;
    let mut mouse: (f32, f32) = (0.0, 0.0);
    let mut clicks: Vec<(f32, f32)> = Vec::new();
    let mut double_clicks: Vec<(f32, f32)> = Vec::new();
    let mut wheel = 0i32;
    let mut right_click: Option<(f32, f32)> = None;
    let mut last_click: Option<(Instant, f32, f32)> = None;
    let mut left_held = false;
    let mut applied_vsync = app.config.vsync;
    let mut last_frame = Instant::now();
    // 连续帧的绝对截止时刻。鼠标移动等事件会不断唤醒事件循环；若每轮
    // MainEventsCleared 都重设「now + 帧间隔」，redraw 就会跟着鼠标事件
    // 走，绕过 fps_limit。锁住下一次允许绘制的时刻才真正限流。
    let mut next_frame = Instant::now();
    // Events are collected every MainEventsCleared, but game::update only runs
    // in RedrawRequested. On a continuous (WaitUntil) loop those are not 1:1,
    // so edges must accumulate until a redraw actually consumes them --
    // otherwise a `-` / `=` press is overwritten by the next empty iteration.
    let mut pending_input = Input::default();
    // Redraw only when something changed or something is actually moving.
    // A static song-select screen parked in the background must not keep
    // rebuilding the scene and submitting identical frames 60 times a second.
    let mut dirty = true;
    let mut animating = false;
    let mut focused = true;
    // Dragging a window edge fires WM_SIZE far faster than we can draw. Keep
    // only the newest size and reconfigure the surface once per actual frame.
    let mut pending_size: Option<(u32, u32)> = None;
    // 选曲列表布局在 hits 与 draws 两次 build 之间复用。
    let mut list_cache = o2mania_rs::game::ListCache::default();
    // winit 0.28 没有剪贴板接口；文本复制/粘贴只在 GUI 进程里需要。
    let mut clipboard = arboard::Clipboard::new().ok();

    event_loop.run(move |event, _, control_flow| {
        if let Event::WindowEvent { event: we, .. } = &event {
            if let WindowEvent::Focused(f) = we {
                focused = *f;
                // Key releases are not delivered while unfocused; without this
                // the stale entries in `held` suppress the next real edge.
                if !focused {
                    held.clear();
                    held_sc.clear();
                    left_held = false;
                    pending_input.mouse_held = false;
                    for lane in 0..LANE_COUNT {
                        pending_input.lane_down[lane] = false;
                    }
                }
            } else {
                dirty = true;
            }
        }
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                control_flow.set_exit();
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(size),
                ..
            } => {
                // `surface.configure` rebuilds swapchain resources; doing it
                // for every WM_SIZE during an edge drag stalls the UI thread.
                pending_size = Some((size.width.max(1), size.height.max(1)));
            }
            Event::WindowEvent {
                event:
                    WindowEvent::KeyboardInput {
                        input: KeyboardInput { state, scancode, virtual_keycode, .. },
                        ..
                    },
                ..
            } => {
                // 只有 `held` 真正发生增删才是按键边沿。Windows 按住键会
                // 以 ~30Hz 补发 Pressed（自动重复），若把它们都记进
                // lane_events，长键按住期间就会不断 on_press：反复取下一个
                // keysound、重建 Sink、复制 PCM，长音被一次次重触发且明显卡顿。
                let mut edge = false;
                if state == ElementState::Pressed {
                    // `held_sc` 去重让按住自动重复不会连发调速。
                    if held_sc.insert(scancode) {
                        just_sc.push(scancode);
                    }
                    if let Some(vk) = virtual_keycode {
                        if held.insert(vk) {
                            just.push(vk);
                            edge = true;
                        }
                    }
                } else {
                    held_sc.remove(&scancode);
                    if let Some(vk) = virtual_keycode {
                        edge = held.remove(&vk);
                    }
                }
                // 事件到达的瞬间就换算成谱面毫秒，而不是等下一帧用
                // Clock::tick() 的 now：原版 Judge 用的是消息时戳。
                if edge {
                    if let Some(lane) = virtual_keycode
                        .and_then(|vk| LANE_VK.iter().position(|&k| k == vk))
                    {
                        // 非播放界面不记录：否则切进游玩后，选曲页残留的按键
                        // 会以无效时戳被当成一次真实判定。
                        if let Some(t) = o2mania_rs::game::chart_time_at(&app, Instant::now()) {
                            lane_events.push((lane as u8, state == ElementState::Pressed, t));
                        }
                    }
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CursorMoved { position, .. },
                ..
            } => {
                // CursorMoved and inner_size() are both in physical pixels on
                // winit 0.28, so these coordinates match the render viewport.
                mouse = (position.x as f32, position.y as f32);
            }
            Event::WindowEvent {
                event: WindowEvent::MouseInput { state, button, .. },
                ..
            } => match button {
                MouseButton::Left => {
                    if state == ElementState::Pressed {
                        left_held = true;
                        let now = Instant::now();
                        let is_double = last_click.map_or(false, |(t, x, y)| {
                            now.duration_since(t) < Duration::from_millis(350)
                                && (mouse.0 - x).abs() < 8.0
                                && (mouse.1 - y).abs() < 8.0
                        });
                        if is_double {
                            double_clicks.push(mouse);
                            last_click = None;
                        } else {
                            clicks.push(mouse);
                            last_click = Some((now, mouse.0, mouse.1));
                        }
                    } else {
                        left_held = false;
                    }
                }
                MouseButton::Right => {
                    if state == ElementState::Pressed {
                        right_click = Some(mouse);
                    }
                }
                _ => {}
            },
            Event::WindowEvent {
                event: WindowEvent::MouseWheel { delta, .. },
                ..
            } => {
                // Wheels report LineDelta, touchpads PixelDelta; both occur in
                // practice and must move the list. Positive = scroll up.
                let d = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => (p.y / 40.0) as f32,
                };
                wheel += if d > 0.0 { -1 } else if d < 0.0 { 1 } else { 0 };
            }
            Event::WindowEvent {
                event: WindowEvent::ReceivedCharacter(c),
                ..
            } => {
                // Enter / Backspace / Tab also emit a control character; those
                // are handled as key edges. Direct Unicode characters reach
                // here; IME committed text is handled by Ime::Commit below.
                if !c.is_control() {
                    if let Some(t) = ime_skip_until {
                        if Instant::now() >= t {
                            ime_skip.clear();
                            ime_skip_until = None;
                        }
                    }
                    if !ime_active {
                        if let Some(&front) = ime_skip.front() {
                            if front == c {
                                ime_skip.pop_front();
                            } else {
                                ime_skip.clear();
                                ime_skip_until = None;
                                typed.push(c);
                            }
                        } else {
                            typed.push(c);
                        }
                    }
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Ime(Ime::Enabled),
                ..
            } => {
                ime_active = true;
                ime_skip.clear();
                ime_skip_until = None;
            }
            Event::WindowEvent {
                event: WindowEvent::Ime(Ime::Preedit(_, _)),
                ..
            } => {
                ime_active = true;
            }
            Event::WindowEvent {
                event: WindowEvent::Ime(Ime::Commit(s)),
                ..
            } => {
                ime_skip.clear();
                for ch in s.chars() {
                    if !ch.is_control() {
                        typed.push(ch);
                        ime_skip.push_back(ch);
                    }
                }
                ime_skip_until = Some(Instant::now() + Duration::from_millis(120));
            }
            Event::WindowEvent {
                event: WindowEvent::Ime(Ime::Disabled),
                ..
            } => {
                ime_active = false;
            }
            Event::MainEventsCleared => {
                if ime_skip_until.map_or(false, |t| Instant::now() >= t) {
                    ime_skip.clear();
                    ime_skip_until = None;
                }
                let mut input = Input::default();
                input.typed = std::mem::take(&mut typed);
                input.mouse = mouse;
                input.mouse_held = left_held;
                input.click = clicks.drain(..).next();
                input.double_click = double_clicks.drain(..).next();
                input.wheel = std::mem::take(&mut wheel);
                // 坐标原样交给 game.rs：选曲界面落在歌曲行上弹右键菜单，
                // 其余界面由 game.rs 转成「返回」。
                input.right_click = right_click.take();
                for (lane, key) in LANE_VK.iter().enumerate() {
                    input.lane_down[lane] = held.contains(key);
                }
                input.lane_events = std::mem::take(&mut lane_events);
                // Ctrl/Command 组合键只用于文本复制粘贴。
                let ctrl = held.contains(&Vk::LControl)
                    || held.contains(&Vk::RControl)
                    || held.contains(&Vk::LWin)
                    || held.contains(&Vk::RWin);
                for vk in just.drain(..) {
                    match vk {
                        Vk::Up => input.up = true,
                        Vk::Down => input.down_key = true,
                        Vk::Left => input.left = true,
                        Vk::Right => input.right = true,
                        Vk::Return | Vk::NumpadEnter => input.enter = true,
                        Vk::Tab => input.tab = true,
                        Vk::C if ctrl => {
                            if let (Some(cb), Some(text)) =
                                (clipboard.as_mut(), o2mania_rs::game::text_for_clipboard(&app))
                            {
                                let _ = cb.set_text(text);
                            }
                        }
                        // 粘贴走 input.typed，所有文本输入框（含路径框、
                        // 搜索框、重命名框）共用同一条字符输入链。
                        Vk::V if ctrl => {
                            if let Some(cb) = clipboard.as_mut() {
                                if let Ok(text) = cb.get_text() {
                                    input.typed.extend(text.chars().filter(|c| !c.is_control()));
                                }
                            }
                        }
                        Vk::Delete => input.delete = true,
                        Vk::Back => input.backspace = true,
                        Vk::Escape => input.escape = true,
                        // 游玩界面调整音符下落倍率，每次按下走一步。
                        Vk::Minus => input.slower = true,
                        Vk::Equals => input.faster = true,
                        _ => {}
                    }
                }
                for sc in just_sc.drain(..) {
                    // Windows Set 1 / Linux evdev 都把 `-` 记为 12、`=` 记为
                    // 13。virtual_keycode 为 Some 时这里与上面的 vk 分支落在
                    // 同一帧的同一个 Input 里，只走一步，不会重复调速。
                    match sc {
                        12 => input.slower = true,
                        13 => input.faster = true,
                        _ => {}
                    }
                }
                accumulate(&mut pending_input, input);
                // Play needs a steady clock (notes, judgement, keysounds, FPS).
                // Select only needs frames while a clipped line is scrolling.
                // request_redraw() belongs here: winit emits RedrawRequested
                // right after MainEventsCleared for a requested redraw, and
                // aggregates duplicate requests. Asking from inside the redraw
                // handler can be swallowed by that same aggregation, which
                // leaves the play screen frozen while the loop keeps waking.
                let playing = matches!(app.screen, Screen::Playing(_));
                let animate = playing || (animating && focused);
                // 垂直同步开启时帧率由显示器决定：Fifo 的 get_current_texture
                // 阻塞本身就是节拍源，事件循环不再用 fps_limit 限流。关闭时
                // 才按目标帧率唤醒。
                let frame = if app.config.vsync {
                    None
                } else {
                    Some(Duration::from_micros(
                        (1_000_000.0 / app.config.fps_limit.max(1) as f64) as u64,
                    ))
                };
                // 未到闸门就不请求新帧；dirty 保留到闸门到达的那一轮，输入
                // 仍由上面的 accumulate 无损累积。静止界面也要过闸门：拖窗口
                // 时 Moved/CursorMoved 会高频置 dirty，若无节流就每个事件都
                // 重画整帧（build 两次 + present），在模态移动循环里明显卡。
                let gated = frame.is_some() && Instant::now() < next_frame;
                if (dirty || animate) && !gated {
                    let on_demand = !animate;
                    dirty = false;
                    // 按需帧没有 RedrawRequested 里的动画锚定，自己锁一次截止
                    // 时刻，否则下一轮 MainEventsCleared 又会立刻通过闸门。
                    if on_demand {
                        if let Some(f) = frame {
                            next_frame = Instant::now() + f;
                        }
                    }
                    window.request_redraw();
                }
                *control_flow = match (animate, frame) {
                    (true, Some(_)) => ControlFlow::WaitUntil(next_frame.max(Instant::now())),
                    (true, None) => ControlFlow::Poll,
                    // 闸门拦住了脏帧：安排一次唤醒，否则 Wait 不会再醒来。
                    (false, Some(_)) if dirty => ControlFlow::WaitUntil(next_frame.max(Instant::now())),
                    (false, _) => ControlFlow::Wait,
                };
            }
            Event::RedrawRequested(_) => {
                let now = Instant::now();
                let dt = now.duration_since(last_frame).as_secs_f64();
                last_frame = now;
                if dt > 0.0 && dt < 1.0 {
                    // 指数平滑，避免窗口拖动 / 掉帧时数字跳得没法看。
                    app.fps = app.fps * 0.9 + (1.0 / dt) * 0.1;
                }
                if app.config.vsync != applied_vsync {
                    applied_vsync = app.config.vsync;
                    gfx.set_vsync(applied_vsync);
                }
                if let Some((w, h)) = pending_size.take() {
                    gfx.resize(w, h);
                }
                let size = window.inner_size();
                let vp = Viewport {
                    w: size.width.max(1) as f32,
                    h: size.height.max(1) as f32,
                };
                // Hits come from the SAME layout pass that draws the scene.
                // A click can switch screen, so rebuild afterwards to keep the
                // displayed frame and the next frame's hit regions in sync.
                o2mania_rs::game::ensure_list_cache(&app, &mut list_cache);
                let scene = o2mania_rs::render::build(&app, vp, mouse, &list_cache);
                let input = std::mem::take(&mut pending_input);
                game::update(&mut app, &input, &scene.hits);
                // 一次点击可能改筛选/排序：版本变化时才重算这一份布局。
                o2mania_rs::game::ensure_list_cache(&app, &mut list_cache);
                let scene = o2mania_rs::render::build(&app, vp, mouse, &list_cache);
                // `cover_songs` is exactly the on-screen window of rows, so the
                // cache decodes those songs only -- not every matching song.
                let covers_changed = app.ensure_covers(&scene.cover_songs);
                let bga = match &app.screen {
                    Screen::Playing(p) => p.bga.as_ref(),
                    // 选曲页查看封面大图时，把大封面交给 gfx 的 BGA 上传路径。
                    _ => app.cover_big.as_ref().map(|(_, img)| img),
                };
                match gfx.draw(&scene.draws, &app.font, bga, &app.covers, vp) {
                    Ok(a) => animating = a,
                    Err(_) => animating = false,
                }
                // `update` may just have switched to Play, and `animating` is
                // only known after the draw. The next actual redraw is queued by
                // MainEventsCleared, so here we only decide how long to wait
                // and whether one extra frame is owed (cover decode).
                if covers_changed {
                    dirty = true;
                }
                let frame = if app.config.vsync {
                    None
                } else {
                    Some(Duration::from_micros(
                        (1_000_000.0 / app.config.fps_limit.max(1) as f64) as u64,
                    ))
                };
                let animating_now = covers_changed
                    || matches!(app.screen, Screen::Playing(_))
                    || (animating && focused);
                // 每次真正绘制后重新锚定闸门，避免用相对延时把截止时刻
                // 一轮轮往后推。垂直同步开启时没有闸门，由 Fifo 决定节拍。
                if let Some(f) = frame {
                    if animating_now {
                        next_frame = Instant::now() + f;
                    }
                }
                if animating_now {
                    *control_flow = match frame {
                        Some(_) => ControlFlow::WaitUntil(next_frame.max(Instant::now())),
                        None => ControlFlow::Poll,
                    };
                } else {
                    *control_flow = ControlFlow::Wait;
                }
            }
            _ => {}
        }
    });
}
