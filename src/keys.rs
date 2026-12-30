//! User-configurable key bindings.
//!
//! The core crate does not depend on winit, so bindings are stored as stable
//! `KeyCode`-shaped names (e.g. `KeyS`, `Space`, `NumpadEnter`). `main.rs`
//! maps them to `winit::keyboard::KeyCode` with an index-aligned table; the
//! index of a name in `KEY_NAMES` is its numeric id.

/// Every bindable physical key. Order is part of the on-disk format: main.rs
/// keeps a `KEY_CODES` array aligned with this one.
pub const KEY_NAMES: &[&str] = &[
    "KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF",
    "KeyG", "KeyH", "KeyI", "KeyJ", "KeyK", "KeyL",
    "KeyM", "KeyN", "KeyO", "KeyP", "KeyQ", "KeyR",
    "KeyS", "KeyT", "KeyU", "KeyV", "KeyW", "KeyX",
    "KeyY", "KeyZ", "Digit0", "Digit1", "Digit2", "Digit3",
    "Digit4", "Digit5", "Digit6", "Digit7", "Digit8", "Digit9",
    "F1", "F2", "F3", "F4", "F5", "F6",
    "F7", "F8", "F9", "F10", "F11", "F12",
    "Backquote", "Backslash", "BracketLeft", "BracketRight", "Comma", "Minus",
    "Period", "Equal", "Quote", "Semicolon", "Slash", "Space",
    "Enter", "Escape", "Tab", "Backspace", "Delete", "ShiftLeft",
    "ShiftRight", "ControlLeft", "ControlRight", "AltLeft", "AltRight", "SuperLeft",
    "SuperRight", "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Numpad0",
    "Numpad1", "Numpad2", "Numpad3", "Numpad4", "Numpad5", "Numpad6",
    "Numpad7", "Numpad8", "Numpad9", "NumpadEnter",
    // 追加在末尾：id 是 on-disk 格式，不能改变已有键名的编号。
    "PageUp", "PageDown",];

pub const LANES: usize = 7;
pub const SHORTCUTS: usize = 16;
/// Slots 0..7 = 1P lanes, 7..23 = shortcuts (their historic numbers),
/// 23..30 = 2P lanes. 2P is its own swap domain so both players may bind
/// the same physical key, as the original double-play setup allows.
pub const SLOT_2P: usize = LANES + SHORTCUTS;
pub const SLOT_COUNT: usize = SLOT_2P + LANES;

/// Indices into the shortcuts half of `KeyBindings`.
pub const SH_PAGE_UP: usize = 0;
pub const SH_PAGE_DOWN: usize = 1;
pub const SH_ENTER: usize = 2;
pub const SH_ESCAPE: usize = 3;
pub const SH_BACKSPACE: usize = 4;
pub const SH_SLOWER: usize = 5;
pub const SH_FASTER: usize = 6;
/// 播放页音乐速度：左 / 右 / 下，档位与原版一致。
pub const SH_RATE_DOWN: usize = 7;
pub const SH_RATE_UP: usize = 8;
pub const SH_RATE_NORMAL: usize = 9;
/// F5 / F6 / F7 / F8：自动播放 / 播放 / 暂停 / 加入收藏。
pub const SH_AUTO_PLAY: usize = 10;
pub const SH_PLAY_START: usize = 11;
pub const SH_PAUSE: usize = 12;
pub const SH_FAVORITE: usize = 13;
/// 播放页切换连播队列中的上 / 下一首，默认 `[` / `]`。
pub const SH_PREV_SONG: usize = 14;
pub const SH_NEXT_SONG: usize = 15;

pub const SHORTCUT_LABELS: [&str; SHORTCUTS] = [
    "上翻页", "下翻页", "确认", "返回", "退格", "下落减速", "下落加速",
    "音乐减速", "音乐加速", "正常速度", "自动播放", "播放", "暂停", "加入收藏",
    "上一首", "下一首",
];

/// INI keys, aligned with the shortcut indices. Named by meaning rather than
/// index so that removing a shortcut cannot shift a saved binding onto a
/// different action.
pub const SHORTCUT_KEYS: [&str; SHORTCUTS] = [
    "key_page_up", "key_page_down", "key_confirm", "key_back", "key_backspace", "key_slower", "key_faster",
    "key_rate_down", "key_rate_up", "key_rate_normal", "key_auto_play", "key_play_start",
    "key_pause", "key_favorite", "key_prev_song", "key_next_song",
];

pub const DEFAULT_LANES: [&str; LANES] = ["KeyS", "KeyD", "KeyF", "Space", "KeyJ", "KeyK", "KeyL"];
pub const DEFAULT_SHORTCUTS: [&str; SHORTCUTS] = [
    "PageUp", "PageDown", "Enter", "Escape", "Backspace", "Minus", "Equal",
    "ArrowLeft", "ArrowRight", "ArrowDown", "F5", "F6", "F7", "F8",
    "BracketLeft", "BracketRight",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyBindings {
    pub lanes: [String; LANES],
    /// 2P's seven lane keys: independent of `lanes`, defaults to the same.
    pub lanes_2p: [String; LANES],
    pub shortcuts: [String; SHORTCUTS],
}

impl Default for KeyBindings {
    fn default() -> Self {
        Self {
            lanes: DEFAULT_LANES.map(str::to_string),
            lanes_2p: DEFAULT_LANES.map(str::to_string),
            shortcuts: DEFAULT_SHORTCUTS.map(str::to_string),
        }
    }
}

impl KeyBindings {
    pub fn id_of(name: &str) -> Option<u16> {
        KEY_NAMES.iter().position(|&n| n == name).map(|i| i as u16)
    }

    pub fn name_of(id: u16) -> Option<&'static str> {
        KEY_NAMES.get(id as usize).copied()
    }

    pub fn is_valid(name: &str) -> bool {
        Self::id_of(name).is_some()
    }

    /// 某个物理键是否已经被任一轨道 / 快捷键槽占用（两张轨道表都算）。
    /// Digit1/2/3 的区间练习键靠它让位，2P 绑定也必须计入。
    pub fn name_in_use(&self, name: &str) -> bool {
        self.lanes.iter().chain(self.lanes_2p.iter()).chain(self.shortcuts.iter())
            .any(|s| s.as_str() == name)
    }

    /// Short text shown in the settings panel.
    pub fn display(name: &str) -> String {
        let short = match name {
            "Space" => "space",
            "Enter" | "NumpadEnter" => "Enter",
            "Escape" => "Esc",
            "Tab" => "Tab",
            "Backspace" => "退格",
            "Delete" => "Delete",
            "ArrowUp" => "↑",
            "ArrowDown" => "↓",
            "ArrowLeft" => "←",
            "ArrowRight" => "→",
            "PageUp" => "PgUp",
            "PageDown" => "PgDn",
            "Minus" => "-",
            "Equal" => "=",
            "BracketLeft" => "[",
            "BracketRight" => "]",
            "Semicolon" => ";",
            "Quote" => "'",
            "Comma" => ",",
            "Period" => ".",
            "Slash" => "/",
            "Backslash" => "\\",
            "Backquote" => "`",
            "ShiftLeft" => "L shift",
            "ShiftRight" => "R shift",
            "ControlLeft" => "L ctrl",
            "ControlRight" => "R ctrl",
            "AltLeft" => "L alt",
            "AltRight" => "R alt",
            "SuperLeft" => "L win",
            "SuperRight" => "R win",
            _ => "",
        };
        if !short.is_empty() {
            return short.to_string();
        }
        if let Some(c) = name.strip_prefix("Key") {
            return c.to_string();
        }
        if let Some(n) = name.strip_prefix("Digit") {
            return n.to_string();
        }
        if let Some(n) = name.strip_prefix("Numpad") {
            return format!("Num {n}");
        }
        name.to_string()
    }

    pub fn slot_label(slot: u8) -> String {
        let s = slot as usize;
        if s < LANES {
            format!("轨道 {}", s + 1)
        } else if s < SLOT_2P {
            SHORTCUT_LABELS[s - LANES].to_string()
        } else if s < SLOT_COUNT {
            format!("2P 轨道 {}", s - SLOT_2P + 1)
        } else {
            String::new()
        }
    }

    pub fn name_at(&self, slot: u8) -> &str {
        let s = slot as usize;
        if s < LANES {
            &self.lanes[s]
        } else if s < SLOT_2P {
            &self.shortcuts[s - LANES]
        } else if s < SLOT_COUNT {
            &self.lanes_2p[s - SLOT_2P]
        } else {
            ""
        }
    }

    /// Assign a key to a slot. 1P lanes + shortcuts share one swap domain,
    /// 2P lanes another; a key may therefore be bound in BOTH players' lane
    /// tables (and two keyboards are told apart by their device id).
    pub fn assign(&mut self, slot: u8, name: &str) {
        if slot as usize >= SLOT_COUNT || !Self::is_valid(name) {
            return;
        }
        let (lo, hi) = if slot as usize >= SLOT_2P { (SLOT_2P, SLOT_COUNT) }
                       else { (0, SLOT_2P) };
        let old = self.name_at(slot).to_string();
        for other in lo..hi {
            if other != slot as usize && self.name_at(other as u8) == name {
                self.set(other as u8, &old);
                break;
            }
        }
        self.set(slot, name);
    }

    fn set(&mut self, slot: u8, name: &str) {
        let s = slot as usize;
        if s < LANES {
            self.lanes[s] = name.to_string();
        } else if s < SLOT_2P {
            self.shortcuts[s - LANES] = name.to_string();
        } else if s < SLOT_COUNT {
            self.lanes_2p[s - SLOT_2P] = name.to_string();
        }
    }
}
