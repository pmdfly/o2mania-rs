//! A second Windows raw-input channel for the NKRO top-level collections
//! that winit 0.30 does not register.
//!
//! winit registers only `Generic Desktop / Keyboard` (`0x01 / 0x06`), whose
//! boot report carries up to six key codes (some keyboards expose fewer
//! usable slots). An NKRO keyboard publishes the keys outside that bitmap
//! on another HID top-level collection; the keyboard class
//! driver merges them into `WM_KEYDOWN`, but winit's `WindowEvent` gives that
//! merged stream a constant device id. This channel registers those extra
//! collections on its own window, so every overflow edge arrives with the
//! `hDevice` that identifies the physical keyboard.
//!
//! The channel reports the HID usages whose bitmap bits changed, tagged with
//! that keyboard. The window stream still supplies the exact physical key;
//! `claim()` matches on the usage and hands over the hardware identity for
//! the one window edge that has no raw counterpart. When no hardware edge
//! matches, the key is dropped rather than guessed into a zone.
#![cfg(target_os = "windows")]

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Devices::HumanInterfaceDevice::{
    HID_USAGE_GENERIC_KEYBOARD, HID_USAGE_GENERIC_MOUSE, HID_USAGE_PAGE_GENERIC,
};
use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::{
    GetRawInputData, GetRawInputDeviceInfoW, GetRawInputDeviceList, RegisterRawInputDevices,
    RAWHID, RAWINPUTDEVICE, RAWINPUTDEVICELIST, RAWINPUTHEADER, RIDI_DEVICEINFO,
    RIDI_DEVICENAME, RID_DEVICE_INFO, RIDEV_DEVNOTIFY, RID_INPUT, RIM_TYPEHID,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, PostMessageW, RegisterClassW,
    MSG, WINDOW_EX_STYLE, WM_APP, WM_INPUT, WM_INPUT_DEVICE_CHANGE, WNDCLASSW, WS_OVERLAPPED,
};

/// HID Keyboard/Keypad page (0x07) usages for the project's bindable keys.
/// The bitmap report uses usage numbers, while the game uses `KEY_NAMES`;
/// this is the one translation between them.
const USAGE_NAMES: &[(&str, u16)] = &[
    ("KeyA", 0x04), ("KeyB", 0x05), ("KeyC", 0x06), ("KeyD", 0x07),
    ("KeyE", 0x08), ("KeyF", 0x09), ("KeyG", 0x0a), ("KeyH", 0x0b),
    ("KeyI", 0x0c), ("KeyJ", 0x0d), ("KeyK", 0x0e), ("KeyL", 0x0f),
    ("KeyM", 0x10), ("KeyN", 0x11), ("KeyO", 0x12), ("KeyP", 0x13),
    ("KeyQ", 0x14), ("KeyR", 0x15), ("KeyS", 0x16), ("KeyT", 0x17),
    ("KeyU", 0x18), ("KeyV", 0x19), ("KeyW", 0x1a), ("KeyX", 0x1b),
    ("KeyY", 0x1c), ("KeyZ", 0x1d),
    ("Digit1", 0x1e), ("Digit2", 0x1f), ("Digit3", 0x20), ("Digit4", 0x21),
    ("Digit5", 0x22), ("Digit6", 0x23), ("Digit7", 0x24), ("Digit8", 0x25),
    ("Digit9", 0x26), ("Digit0", 0x27),
    ("Enter", 0x28), ("Escape", 0x29), ("Backspace", 0x2a), ("Tab", 0x2b),
    ("Space", 0x2c), ("Minus", 0x2d), ("Equal", 0x2e), ("BracketLeft", 0x2f),
    ("BracketRight", 0x30), ("Backslash", 0x31), ("Semicolon", 0x33),
    ("Quote", 0x34), ("Backquote", 0x35), ("Comma", 0x36), ("Period", 0x37),
    ("Slash", 0x38), ("F1", 0x3a), ("F2", 0x3b), ("F3", 0x3c), ("F4", 0x3d),
    ("F5", 0x3e), ("F6", 0x3f), ("F7", 0x40), ("F8", 0x41), ("F9", 0x42),
    ("F10", 0x43), ("F11", 0x44), ("F12", 0x45), ("PageUp", 0x4b),
    ("Delete", 0x4c), ("PageDown", 0x4e), ("ArrowRight", 0x4f),
    ("ArrowLeft", 0x50), ("ArrowDown", 0x51), ("ArrowUp", 0x52),
    ("NumpadEnter", 0x58), ("Numpad1", 0x59), ("Numpad2", 0x5a),
    ("Numpad3", 0x5b), ("Numpad4", 0x5c), ("Numpad5", 0x5d),
    ("Numpad6", 0x5e), ("Numpad7", 0x5f), ("Numpad8", 0x60),
    ("Numpad9", 0x61), ("Numpad0", 0x62),
    ("ControlLeft", 0xe0), ("ShiftLeft", 0xe1), ("AltLeft", 0xe2),
    ("SuperLeft", 0xe3), ("ControlRight", 0xe4), ("ShiftRight", 0xe5),
    ("AltRight", 0xe6), ("SuperRight", 0xe7),
];

pub fn name_usage(name: &str) -> Option<u16> {
    USAGE_NAMES.iter().find(|(n, _)| *n == name).map(|(_, u)| *u)
}

fn usage_name(u: u16) -> Option<&'static str> {
    USAGE_NAMES.iter().find(|(_, x)| *x == u).map(|(n, _)| *n)
}

/// A changed bitmap bit on a known keyboard. `player` is the 1P/2P keyboard
/// index resolved from the durable interface name, not a zone guess.
#[derive(Clone, Copy)]
pub struct Edge {
    pub player: usize,
    pub usage: u16,
    pub down: bool,
    pub at: Instant,
}

struct Shared {
    edges: VecDeque<Edge>,
    /// Normalised interface keys for 1P / 2P, in keyboard-identification order.
    keys: [Option<String>; 2],
}

static SHARED: OnceLock<Mutex<Shared>> = OnceLock::new();
/// The helper window handle, published once by the input thread.
static HELPER_HWND: AtomicU64 = AtomicU64::new(0);
static STARTED: AtomicU32 = AtomicU32::new(0);

/// Diagnostics for the debug log: what enumeration and registration found.
static REGISTERED_USAGES: AtomicU32 = AtomicU32::new(0);
/// All raw-input devices enumerated, not just the ones we registered.
static SEEN_DEVICES: AtomicU32 = AtomicU32::new(0);
static SEEN_HID: AtomicU32 = AtomicU32::new(0);
/// HID collections whose interface name resolved to a known keyboard.
static BOUND_HID: AtomicU32 = AtomicU32::new(0);
static SEEN_EDGES: AtomicU32 = AtomicU32::new(0);
static REGISTER_OK: AtomicU32 = AtomicU32::new(0);
static WINDOW_OK: AtomicU32 = AtomicU32::new(0);
static REPORT_SIZE: AtomicU32 = AtomicU32::new(0);

const WM_APP_RESCAN: u32 = WM_APP + 1;
const EDGE_TTL: Duration = Duration::from_millis(250);
const MAX_EDGES: usize = 256;

fn shared() -> &'static Mutex<Shared> {
    SHARED.get_or_init(|| Mutex::new(Shared {
        edges: VecDeque::new(),
        keys: [None, None],
    }))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Two top-level collections of one physical keyboard share the vendor /
/// product / interface prefix and most of the USB instance path; they
/// typically differ in the `&colNN` collection tag, the trailing instance
/// suffix and the class GUID. Stripping those yields a stable key for the
/// physical device while keeping two identical keyboards (different instance
/// paths) distinct. This is a heuristic: collections whose paths differ in
/// another segment simply fail to match, which drops the overflow key rather
/// than attributing it to the wrong keyboard.
fn interface_key(name: &str) -> String {
    let low = name.to_ascii_lowercase();
    let parts: Vec<&str> = low.split('#').collect();
    let head = parts.first().copied().unwrap_or("");
    let mut ids = parts.get(1).copied().unwrap_or("").to_string();
    if let Some(i) = ids.find("&col") {
        let end = ids[i..].find('&').map_or(ids.len(), |j| i + j);
        ids.replace_range(i..end, "");
    }
    let mut inst = parts.get(2).copied().unwrap_or("").to_string();
    // Drop the trailing interface-instance suffix (`7&...&0&0001` ->
    // `7&...&0`); it is the part that differs between collections on
    // most multi-TLC keyboards, while the prefix still identifies the USB
    // instance and therefore keeps two identical keyboards distinct.
    if let Some(i) = inst.rfind('&') {
        inst.truncate(i);
    }
    format!("{head}#{ids}#{inst}")
}

fn device_name(h: HANDLE) -> Option<String> {
    unsafe {
        let mut size = 0u32;
        if GetRawInputDeviceInfoW(Some(h), RIDI_DEVICENAME, None, &mut size) != 0 || size == 0 {
            return None;
        }
        let mut buf = vec![0u16; size as usize];
        let got = GetRawInputDeviceInfoW(
            Some(h), RIDI_DEVICENAME,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void), &mut size);
        if got == u32::MAX || got == 0 { return None; }
        buf.truncate(got as usize);
        // RIDI_DEVICENAME copies the terminating NUL. Drop it so this string
        // matches winit's `persistent_identifier` (which decodes wide strings
        // the same way) before `interface_key` normalises it.
        while buf.last() == Some(&0) { buf.pop(); }
        String::from_utf16(&buf).ok()
    }
}

fn device_info(h: HANDLE) -> Option<RID_DEVICE_INFO> {
    unsafe {
        let mut info = RID_DEVICE_INFO::default();
        info.cbSize = std::mem::size_of::<RID_DEVICE_INFO>() as u32;
        let mut size = info.cbSize;
        let got = GetRawInputDeviceInfoW(
            Some(h), RIDI_DEVICEINFO,
            Some(&mut info as *mut _ as *mut core::ffi::c_void), &mut size);
        (got != u32::MAX && got != 0).then_some(info)
    }
}

/// Which keyboard owns this raw-input device handle.
fn player_of(h: HANDLE) -> Option<usize> {
    let key = interface_key(&device_name(h)?);
    let s = shared().lock().ok()?;
    s.keys.iter().position(|k| k.as_deref() == Some(key.as_str()))
}

/// Register every extra HID collection, not just the ones already resolved to
/// a keyboard: identification may still be in progress when the helper window
/// starts, so `player_of` cannot be a registration gate. Ownership is resolved
/// per report instead, where the `hDevice` interface name is final. Registering
/// an already-registered usage pair REPLACES its `hwndTarget`, so the two
/// pairs winit owns (`0x01/0x02`, `0x01/0x06`) are skipped: registering
/// either on our window would silence every `DeviceEvent::Key` on winit's
/// own channel. Anything else goes to our window, leaving winit's `WM_INPUT`
/// untouched. A keyboard whose NKRO collection reports that same 0x01/0x06
/// pair therefore yields no extra usages: its overflow key is dropped (the
/// documented degradation) instead of losing the boot-report raw path.
fn rescan(hwnd: HWND) {
    let mut count = 0u32;
    let cb = std::mem::size_of::<RAWINPUTDEVICELIST>() as u32;
    unsafe {
        if GetRawInputDeviceList(None, &mut count, cb) == u32::MAX || count == 0 { return; }
        let mut list = vec![RAWINPUTDEVICELIST::default(); count as usize];
        let got = GetRawInputDeviceList(Some(list.as_mut_ptr()), &mut count, cb);
        if got == u32::MAX { return; }
        list.truncate(got as usize);
        SEEN_DEVICES.store(got, Relaxed);
        let mut usages: Vec<(u16, u16)> = Vec::new();
        let mut hid = 0u32;
        let mut bound = 0u32;
        for d in &list {
            if d.dwType != RIM_TYPEHID { continue; }
            hid += 1;
            if player_of(d.hDevice).is_some() { bound += 1; }
            let Some(info) = device_info(d.hDevice) else { continue };
            // SAFETY: dwType == RIM_TYPEHID selects the `hid` union arm.
            let hid = info.Anonymous.hid;
            if hid.usUsagePage == HID_USAGE_PAGE_GENERIC
                && (hid.usUsage == HID_USAGE_GENERIC_KEYBOARD
                    || hid.usUsage == HID_USAGE_GENERIC_MOUSE) {
                continue;
            }
            let pair = (hid.usUsagePage, hid.usUsage);
            if !usages.contains(&pair) { usages.push(pair); }
        }
        SEEN_HID.store(hid, Relaxed);
        BOUND_HID.store(bound, Relaxed);
        if usages.is_empty() {
            REGISTERED_USAGES.store(0, Relaxed);
            REGISTER_OK.store(0, Relaxed);
            return;
        }
        let devices: Vec<RAWINPUTDEVICE> = usages.iter().map(|&(p, u)| RAWINPUTDEVICE {
            usUsagePage: p,
            usUsage: u,
            dwFlags: RIDEV_DEVNOTIFY,
            hwndTarget: hwnd,
        }).collect();
        let ok = RegisterRawInputDevices(
            &devices, std::mem::size_of::<RAWINPUTDEVICE>() as u32).is_ok();
        REGISTERED_USAGES.store(devices.len() as u32, Relaxed);
        REGISTER_OK.store(u32::from(ok), Relaxed);
    }
}

/// Decode the HID keyboard bitmap into the set of pressed usages.
/// The common NKRO report is `report id`, a modifier byte (usages
/// 0xE0..0xE7) and a bitmap whose bit `i` is usage `i` from 0x00. Keeping
/// this parser in one place means a vendor with a different layout simply
/// yields no claimable edge (the key is dropped), never a wrong keyboard.
fn bitmap_usages(report: &[u8]) -> HashSet<u16> {
    let mut out = HashSet::new();
    if report.len() < 3 { return out }
    for bit in 0..8 {
        if report[1] & (1 << bit) != 0 { out.insert(0xe0 + bit); }
    }
    for (i, &b) in report[2..].iter().enumerate() {
        for bit in 0..8 {
            if b & (1 << bit) != 0 {
                out.insert((i * 8 + bit) as u16);
            }
        }
    }
    // Only usages the game can bind are worth queueing.
    out.retain(|u| usage_name(*u).is_some());
    out
}

/// Compare one HID report with the previous one from the same device and
/// publish one `Edge` per changed usage bit, tagged with the owning keyboard.
fn on_hid_report(h: HANDLE, report: &[u8], states: &mut HashMap<isize, HashSet<u16>>) {
    let Some(player) = player_of(h) else { return };
    let slot = states.entry(h.0 as isize).or_default();
    let old = std::mem::take(slot);
    let now_set = bitmap_usages(report);
    let mut changes: Vec<(u16, bool)> = now_set.difference(&old)
        .map(|&u| (u, true)).collect();
    changes.extend(old.difference(&now_set).map(|&u| (u, false)));
    *slot = now_set;
    REPORT_SIZE.store(report.len() as u32, Relaxed);
    if changes.is_empty() { return }
    SEEN_EDGES.fetch_add(changes.len() as u32, Relaxed);
    let mut s = match shared().lock() { Ok(s) => s, Err(_) => return };
    let now = Instant::now();
    while s.edges.front().is_some_and(|e| now.duration_since(e.at) > EDGE_TTL) {
        s.edges.pop_front();
    }
    for (usage, down) in changes {
        s.edges.push_back(Edge { player, usage, down, at: now });
    }
    while s.edges.len() > MAX_EDGES { s.edges.pop_front(); }
}

unsafe extern "system" fn wndproc(
    hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // Per-device bitmap state lives in a thread-local: the window procedure
    // is always called on the input thread.
    thread_local! {
        static STATES: std::cell::RefCell<HashMap<isize, HashSet<u16>>> =
            std::cell::RefCell::new(HashMap::new());
    }
    match msg {
        WM_APP_RESCAN | WM_INPUT_DEVICE_CHANGE => {
            rescan(hwnd);
            LRESULT(0)
        }
        WM_INPUT => {
            let hraw = windows::Win32::UI::Input::HRAWINPUT(lparam.0 as *mut core::ffi::c_void);
            let mut size = 0u32;
            let hdr = std::mem::size_of::<RAWINPUTHEADER>() as u32;
            if GetRawInputData(hraw, RID_INPUT, None, &mut size, hdr) != u32::MAX && size > 0 {
                let mut buf = vec![0u8; size as usize];
                let got = GetRawInputData(
                    hraw, RID_INPUT,
                    Some(buf.as_mut_ptr() as *mut core::ffi::c_void), &mut size, hdr);
                // `bRawData` sits after RAWINPUTHEADER + RAWHID's two u32
                // fields. RID_INPUT reports are packed (no union padding),
                // so bound every report slice by the bytes actually copied,
                // not by dwSizeHid * dwCount nor by size_of::<RAWINPUT>().
                const HID_DATA_OFF: usize =
                    std::mem::size_of::<RAWINPUTHEADER>() + 2 * std::mem::size_of::<u32>();
                if got != u32::MAX && got as usize >= HID_DATA_OFF {
                    let header = &*(buf.as_ptr() as *const RAWINPUTHEADER);
                    if header.dwType == RIM_TYPEHID.0 as u32 {
                        let hid = &*(buf.as_ptr().add(std::mem::size_of::<RAWINPUTHEADER>())
                            as *const RAWHID);
                        let avail = (got as usize) - HID_DATA_OFF;
                        let base = hid.bRawData.as_ptr();
                        let len = hid.dwSizeHid as usize;
                        if len > 0 {
                            STATES.with(|s| {
                                let mut states = s.borrow_mut();
                                for i in 0..hid.dwCount.max(1) as usize {
                                    let off = i.saturating_mul(len);
                                    if off.saturating_add(len) > avail { break }
                                    let report = std::slice::from_raw_parts(base.add(off), len);
                                    on_hid_report(header.hDevice, report, &mut states);
                                }
                            });
                        }
                    }
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Start the helper window and its message loop once. `p1`/`p2` are the
/// durable `RIDI_DEVICENAME` strings stored in settings.ini.
pub fn start(p1: &str, p2: &str) {
    {
        let mut s = match shared().lock() { Ok(s) => s, Err(_) => return };
        s.keys = [Some(p1).filter(|v| !v.is_empty()).map(interface_key),
                  Some(p2).filter(|v| !v.is_empty()).map(interface_key)];
    }
    if STARTED.swap(1, Relaxed) != 0 { return }
    let spawned = std::thread::Builder::new()
        .name("o2mania-nkro".into())
        .spawn(|| {
            let class = wide("o2mania_rs_nkro");
            let title = wide("o2mania-rs raw input");
            unsafe {
                let hinst = GetModuleHandleW(PCWSTR::null())
                    .map(|m| HINSTANCE(m.0)).unwrap_or(HINSTANCE(std::ptr::null_mut()));
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(wndproc),
                    hInstance: hinst,
                    lpszClassName: PCWSTR(class.as_ptr()),
                    ..Default::default()
                };
                if RegisterClassW(&wc) == 0 { return }
                // Hidden top-level window: a message-only window does not
                // reliably receive WM_INPUT, and RIDEV_DEVNOTIFY (no sink)
                // keeps this channel foreground-only, like winit's own.
                let hwnd = match CreateWindowExW(
                    WINDOW_EX_STYLE(0), PCWSTR(class.as_ptr()), PCWSTR(title.as_ptr()),
                    WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(hinst), None) {
                    Ok(h) => h,
                    Err(_) => return,
                };
                HELPER_HWND.store(hwnd.0 as u64, Relaxed);
                WINDOW_OK.store(1, Relaxed);
                rescan(hwnd);
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    DispatchMessageW(&msg);
                }
            }
        });
    if spawned.is_err() {
        // A failed spawn must not leave the channel permanently "started".
        STARTED.store(0, Relaxed);
    }
}

/// Re-resolve the keyboard interface names after the identification window
/// assigns or re-assigns them, and re-register on the helper thread.
pub fn update_keys(p1: &str, p2: &str) {
    {
        let mut s = match shared().lock() { Ok(s) => s, Err(_) => return };
        s.keys = [Some(p1).filter(|v| !v.is_empty()).map(interface_key),
                  Some(p2).filter(|v| !v.is_empty()).map(interface_key)];
    }
    let h = HELPER_HWND.load(Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut core::ffi::c_void)),
                WM_APP_RESCAN, WPARAM(0), LPARAM(0));
        }
    }
}

/// Claim the hardware identity of one window edge that has no raw partner.
/// Every `Edge.player` already came from the reporting collection's `hDevice`,
/// so an edge's existence IS the proof that this keyboard owns that key: no
/// inference from the six-slot standard report is needed. `blocked` holds the
/// (player, usage) pairs the standard report currently carries, so a boot
/// key cannot be claimed as an overflow in either direction.
///
/// The old `full[e.player]` gate required six raw-held keys on that device
/// before ANY overflow press could be claimed. That assumption is false on
/// keyboards whose boot stream carries fewer usable slots (or whose extra
/// keys are all published by the NKRO collection): `full` stays false, the
/// channel sees every edge, and the player silently loses every key past the
/// boot slots. Dropping the gate also fixes releases, where the boot keys
/// normally arrive first and the report is already empty.
/// Returns the keyboard index, never a guessed zone. No match -> None ->
/// drop the key.
pub fn claim(usage: u16, down: bool,
             blocked: &HashSet<(usize, u16)>) -> Option<usize> {
    let mut s = shared().lock().ok()?;
    let now = Instant::now();
    while s.edges.front().is_some_and(|e| now.duration_since(e.at) > EDGE_TTL) {
        s.edges.pop_front();
    }
    let pos = s.edges.iter().position(|e| {
        e.usage == usage && e.down == down
            && !blocked.contains(&(e.player, e.usage))
    })?;
    let player = s.edges.remove(pos)?.player;
    Some(player)
}

/// Drop pending identity edges when focus is lost; the bitmap state stays so
/// reconnects do not replay every held key as a fresh press.
pub fn clear() {
    if let Ok(mut s) = shared().lock() { s.edges.clear(); }
}

/// Compact diagnostics for the debug log.
pub fn diag() -> String {
    format!("nkro_win={} nkro_reg={} nkro_usages={} nkro_devs={} nkro_hid={} nkro_bound={} nkro_edges={} nkro_rep={}",
        WINDOW_OK.load(Relaxed), REGISTER_OK.load(Relaxed),
        REGISTERED_USAGES.load(Relaxed), SEEN_DEVICES.load(Relaxed),
        SEEN_HID.load(Relaxed), BOUND_HID.load(Relaxed),
        SEEN_EDGES.load(Relaxed), REPORT_SIZE.load(Relaxed))
}
