// No black console window behind the game on Windows.
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use o2mania_rs::chart::LANE_COUNT;
use o2mania_rs::config::Config;
use o2mania_rs::draw::Viewport;
use o2mania_rs::game::{self, App, Input, Screen};
use o2mania_rs::gfx::Gfx;
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, Ime, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, NativeKeyCode, PhysicalKey};
use winit::window::{Window, WindowAttributes, WindowId};

use o2mania_rs::keys::{self, KeyBindings};

#[cfg(target_os = "windows")]
use winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows, WindowExtWindows};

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
    KeyCode::Numpad7, KeyCode::Numpad8, KeyCode::Numpad9, KeyCode::NumpadEnter,];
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

/// winit 0.30 exposes the HWND only through raw-window-handle 0.6.
#[cfg(target_os = "windows")]
fn hwnd_of(window: &Window) -> isize {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window.window_handle() {
        Ok(h) => match h.as_raw() {
            RawWindowHandle::Win32(w) => w.hwnd.get() as isize,
            _ => 0,
        },
        Err(_) => 0,
    }
}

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

    pub fn apply(hwnd: isize, dib_small: &[u8], dib_big: &[u8]) {
        let (small, big) = match (hicon(dib_small, 16), hicon(dib_big, 32)) {
            (Some(s), Some(b)) => (s, b),
            _ => return,
        };
        unsafe {
            SetClassLongPtrW(hwnd, GCLP_HICONSM, small);
            SetClassLongPtrW(hwnd, GCLP_HICON, big);
            SendMessageW(hwnd, WM_SETICON, 0, small); // ICON_SMALL
            SendMessageW(hwnd, WM_SETICON, 1, big); // ICON_BIG
        }
    }
}

/// Merge one about_to_wait batch into the not-yet-consumed input.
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
    pending.key_presses.extend(batch.key_presses);
    pending.mouse = batch.mouse;
    pending.mouse_held = batch.mouse_held;
    pending.click = pending.click.or(batch.click);
    pending.double_click = pending.double_click.or(batch.double_click);
    pending.wheel += batch.wheel;
    pending.right_click = pending.right_click.or(batch.right_click);
}


/// Everything the old event-loop closure owned, plus the window created in
/// `resumed`. `gfx` is declared before `window` so the surface (created from
/// an unsafe raw handle) is dropped before the HWND it refers to.
struct State {
    gfx: Option<Gfx>,
    window: Option<Arc<Window>>,
    app: App,
    held: HashSet<PhysicalKey>,
    just: Vec<PhysicalKey>,
    lane_events: Vec<(u8, bool, f64)>,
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
    last_frame: Instant,
    next_frame: Instant,
    pending_input: Input,
    dirty: bool,
    animating: bool,
    focused: bool,
    pending_size: Option<(u32, u32)>,
    list_cache: o2mania_rs::game::ListCache,
    clipboard: Option<arboard::Clipboard>,
}

impl State {
    fn new(config: Config) -> Self {
        let app = App::new(config);
        Self {
            gfx: None,
            window: None,
            applied_vsync: app.config.vsync,
            app,
            held: HashSet::new(),
            just: Vec::new(),
            lane_events: Vec::new(),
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
            last_frame: Instant::now(),
            next_frame: Instant::now(),
            pending_input: Input::default(),
            dirty: true,
            animating: false,
            focused: true,
            pending_size: None,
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

    /// Play uses raw keyboard input: no IME may intercept or compose the lane
    /// keys. Capture mode needs the same treatment so any key can be bound.
    fn direct_keys(&self) -> bool {
        matches!(self.app.screen, Screen::Playing(_)) || self.app.keybind_capture.is_some()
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

    fn frame_interval(&self) -> Option<Duration> {
        if self.app.config.vsync {
            None
        } else {
            Some(Duration::from_micros(
                (1_000_000.0 / self.app.config.fps_limit.max(1) as f64) as u64,
            ))
        }
    }

}

impl ApplicationHandler for State {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        #[cfg(target_os = "windows")]
        let icon_small = ico_dib(APP_ICO, 16).and_then(|d| winit_icon_from_dib(d, 16));
        #[cfg(target_os = "windows")]
        let icon_big = ico_dib(APP_ICO, 32).and_then(|d| winit_icon_from_dib(d, 32));
        #[cfg(not(target_os = "windows"))]
        let icon_small: Option<winit::window::Icon> = None;
        let mut attrs = WindowAttributes::default()
            .with_title("o2mania-rs")
            .with_inner_size(winit::dpi::LogicalSize::new(1280.0f64, 820.0f64))
            // Drag-resize floor: window manager enforces this via WM_GETMINMAXINFO
            // / equivalent, so the play-field layout never gets a smaller viewport.
            .with_min_inner_size(winit::dpi::LogicalSize::new(1280.0f64, 720.0f64))
            .with_window_icon(icon_small);
        #[cfg(target_os = "windows")]
        {
            attrs = attrs.with_taskbar_icon(icon_big);
        }
        let window = match el.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(_) => {
                el.exit();
                return;
            }
        };
        #[cfg(target_os = "windows")]
        {
            let hwnd = hwnd_of(&window);
            if let (Some(s), Some(b)) = (ico_dib(APP_ICO, 16), ico_dib(APP_ICO, 32)) {
                winicon::apply(hwnd, s, b);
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
            shellprops::apply(hwnd, "Wanshuiyin.O2ManiaRs.Game");
        }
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
        // Gfx::new starts on AutoVsync; correct it once from settings.ini.
        gfx.set_vsync(self.app.config.vsync);
        self.gfx = Some(gfx);
        self.window = Some(window);
        self.dirty = true;
        el.set_control_flow(ControlFlow::Poll);
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match &event {
            WindowEvent::Focused(f) => {
                self.focused = *f;
                // Key releases are not delivered while unfocused; without this
                // the stale entries in `held` suppress the next real edge.
                if !self.focused {
                    self.held.clear();
                    self.left_held = false;
                    self.pending_input.mouse_held = false;
                    for lane in 0..LANE_COUNT {
                        self.pending_input.lane_down[lane] = false;
                    }
                }
            }
            // In winit 0.30 RedrawRequested is a WindowEvent, unlike 0.28's
            // top-level Event. Marking it dirty would request another frame
            // after every draw and defeat the on-demand frame gate.
            WindowEvent::RedrawRequested => {}
            _ => self.dirty = true,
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
                if edge {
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
                                self.lane_events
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
                // CursorMoved and inner_size() are both physical pixels on
                // winit 0.30, matching the render viewport.
                self.mouse = (position.x as f32, position.y as f32);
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
                    MouseScrollDelta::PixelDelta(p) => (p.y / 40.0) as f32,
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
            WindowEvent::RedrawRequested => {
                let now = Instant::now();
                let dt = now.duration_since(self.last_frame).as_secs_f64();
                self.last_frame = now;
                if dt > 0.0 && dt < 1.0 {
                    // Exponential smoothing so drag/drop-frame numbers stay readable.
                    self.app.fps = self.app.fps * 0.9 + (1.0 / dt) * 0.1;
                }
                if self.app.config.vsync != self.applied_vsync {
                    self.applied_vsync = self.app.config.vsync;
                    if let Some(gfx) = self.gfx.as_mut() {
                        gfx.set_vsync(self.applied_vsync);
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
                    w: size.width.max(1) as f32,
                    h: size.height.max(1) as f32,
                };
                // Hits come from the SAME layout pass that draws the scene.
                // A click can switch screen, so rebuild afterwards to keep the
                // displayed frame and the next frame's hit regions in sync.
                o2mania_rs::game::ensure_list_cache(&self.app, &mut self.list_cache);
                let scene = o2mania_rs::render::build(
                    &self.app,
                    vp,
                    self.mouse,
                    &self.list_cache,
                );
                let input = std::mem::take(&mut self.pending_input);
                game::update(&mut self.app, &input, &scene.hits);
                self.sync_ime(&window);
                // A click may change filters/sort: only recompute on a version bump.
                o2mania_rs::game::ensure_list_cache(&self.app, &mut self.list_cache);
                let scene = o2mania_rs::render::build(
                    &self.app,
                    vp,
                    self.mouse,
                    &self.list_cache,
                );
                // `cover_songs` is exactly the on-screen window of rows, so the
                // cache decodes those songs only -- not every matching song.
                let covers_changed = self.app.ensure_covers(&scene.cover_songs);
                let bga = match &self.app.screen {
                    Screen::Playing(p) => p.bga.as_ref(),
                    // Song-select cover preview uses the BGA upload path.
                    _ => self.app.cover_big.as_ref().map(|(_, img)| img),
                };
                if let Some(gfx) = self.gfx.as_mut() {
                    match gfx.draw(&scene.draws, &self.app.font, bga, &self.app.covers, vp) {
                        Ok(a) => self.animating = a,
                        Err(_) => self.animating = false,
                    }
                }
                // `update` may just have switched to Play, and `animating` is
                // only known after the draw. The next actual redraw is queued by
                // about_to_wait; here only decide how long to wait and whether
                // one extra frame is owed (cover decode).
                if covers_changed {
                    self.dirty = true;
                }
                let frame = self.frame_interval();
                let animating_now = covers_changed
                    || matches!(self.app.screen, Screen::Playing(_))
                    || (self.animating && self.focused);
                // Re-anchor the gate after every real draw; vsync has no gate.
                if let Some(f) = frame {
                    if animating_now {
                        self.next_frame = Instant::now() + f;
                    }
                }
                if animating_now {
                    el.set_control_flow(match frame {
                        Some(_) => ControlFlow::WaitUntil(self.next_frame.max(Instant::now())),
                        None => ControlFlow::Poll,
                    });
                } else {
                    el.set_control_flow(ControlFlow::Wait);
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if self.gfx.is_none() || self.window.is_none() {
            return;
        }
        let window = self.window.as_ref().map(Arc::clone);
        if let Some(w) = &window {
            self.sync_ime(w);
        }
        if self.ime_skip_until.map_or(false, |t| Instant::now() >= t) {
            self.ime_skip.clear();
            self.ime_skip_until = None;
        }
        let mut input = Input::default();
        input.typed = std::mem::take(&mut self.typed);
        input.mouse = self.mouse;
        input.mouse_held = self.left_held;
        input.click = self.clicks.drain(..).next();
        input.double_click = self.double_clicks.drain(..).next();
        input.wheel = std::mem::take(&mut self.wheel);
        // Coordinates go to game.rs as-is: song rows open the context menu,
        // every other screen turns them into "back".
        input.right_click = self.right_click.take();
        for (lane, name) in self.app.config.keybinds.lanes.iter().enumerate() {
            if let Some(code) = key_code(name) {
                input.lane_down[lane] = self.held.contains(&PhysicalKey::Code(code));
            }
        }
        input.lane_events = std::mem::take(&mut self.lane_events);
        input.key_presses = std::mem::take(&mut self.raw_keys);
        // Ctrl/Command combos are only used for text copy/paste.
        let ctrl = self.held.contains(&PhysicalKey::Code(KeyCode::ControlLeft))
            || self.held.contains(&PhysicalKey::Code(KeyCode::ControlRight))
            || self.held.contains(&PhysicalKey::Code(KeyCode::SuperLeft))
            || self.held.contains(&PhysicalKey::Code(KeyCode::SuperRight));
        let kb = self.app.config.keybinds.clone();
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
                n if n == kb.shortcuts[keys::SH_UP].as_str() => input.up = true,
                n if n == kb.shortcuts[keys::SH_DOWN].as_str() => input.down_key = true,
                n if n == kb.shortcuts[keys::SH_LEFT].as_str() => input.left = true,
                n if n == kb.shortcuts[keys::SH_RIGHT].as_str() => input.right = true,
                n if n == kb.shortcuts[keys::SH_ENTER].as_str() || n == "NumpadEnter" => input.enter = true,
                n if n == kb.shortcuts[keys::SH_TAB].as_str() => input.tab = true,
                n if n == kb.shortcuts[keys::SH_DELETE].as_str() => input.delete = true,
                n if n == kb.shortcuts[keys::SH_BACKSPACE].as_str() => input.backspace = true,
                n if n == kb.shortcuts[keys::SH_ESCAPE].as_str() => input.escape = true,
                // Play screen note-fall multiplier, one step per press.
                n if n == kb.shortcuts[keys::SH_SLOWER].as_str() => input.slower = true,
                n if n == kb.shortcuts[keys::SH_FASTER].as_str() => input.faster = true,
                _ => {}
            }
        }
        accumulate(&mut self.pending_input, input);
        // Play needs a steady clock; Select only needs frames while a clipped
        // line is scrolling. request_redraw belongs here: winit emits
        // RedrawRequested right after the event batch for a requested redraw.
        let playing = matches!(self.app.screen, Screen::Playing(_));
        let animate = playing || (self.animating && self.focused);
        let frame = self.frame_interval();
        // Hold the dirty frame until the gate opens; input still accumulates
        // losslessly. Static screens need the gate too: window drags emit
        // Moved/CursorMoved at high frequency.
        let gated = frame.is_some() && Instant::now() < self.next_frame;
        if (self.dirty || animate) && !gated {
            let on_demand = !animate;
            self.dirty = false;
            // On-demand frames have no RedrawRequested anchor, lock one.
            if on_demand {
                if let Some(f) = frame {
                    self.next_frame = Instant::now() + f;
                }
            }
            if let Some(window) = &self.window {
                window.request_redraw();
            }
        }
        el.set_control_flow(match (animate, frame) {
            (true, Some(_)) => ControlFlow::WaitUntil(self.next_frame.max(Instant::now())),
            (true, None) => ControlFlow::Poll,
            // Gate blocked a dirty frame: schedule a wake-up or Wait never fires.
            (false, Some(_)) if self.dirty => {
                ControlFlow::WaitUntil(self.next_frame.max(Instant::now()))
            }
            (false, _) => ControlFlow::Wait,
        });
    }
}

fn main() {
    #[cfg(target_os = "windows")]
    appid::set();
    // No command-line flags. Offset / volume / speed live in the GUI settings,
    // song folders in the library manager, auto-play on a button.
    let config = Config::load();
    let event_loop = match EventLoop::new() {
        Ok(e) => e,
        Err(_) => return,
    };
    let mut state = State::new(config);
    let _ = event_loop.run_app(&mut state);
}
