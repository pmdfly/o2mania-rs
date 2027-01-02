//! In-game settings. These used to be command-line flags; the portable exe has
//! no console, so everything is now changed with the mouse and saved beside
//! the exe. Settings and song libraries share one `settings.ini`, split into
//! an `[设置]` section and `[曲库.N]` sections.

use crate::judge::{JudgeDifficulty, JudgeMode};
use crate::keys::{KeyBindings, LANES, SHORTCUTS, SHORTCUT_KEYS, SLOT_2P};
use crate::library;
use std::fs;
use std::io;
use std::path::PathBuf;

pub const MIN_SPEED: f32 = 0.5;
/// 自定义速度允许到 99.0x（原版速度档位表的最高档）。
pub const MAX_SPEED: f32 = 99.0;
pub const SPEED_STEP: f32 = 0.5;
pub const FPS_MIN: u32 = 60;
pub const FPS_MAX: u32 = 300;
pub const FPS_STEP: u32 = 30;

/// 播放界面弹奏区在窗口中的水平位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldPosition {
    Left,
    Center,
    Right,
}

impl FieldPosition {
    pub fn from_index(i: usize) -> Self {
        match i {
            0 => FieldPosition::Left,
            2 => FieldPosition::Right,
            _ => FieldPosition::Center,
        }
    }
    pub fn index(self) -> usize {
        match self {
            FieldPosition::Left => 0,
            FieldPosition::Center => 1,
            FieldPosition::Right => 2,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            FieldPosition::Left => "居左",
            FieldPosition::Center => "居中",
            FieldPosition::Right => "居右",
        }
    }
}

/// Not `Copy`: `keybinds` owns heap-allocated key names. Callers take it by
/// reference or use `..Settings::default()`, neither of which needs `Copy`.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// Audio / judgement-clock offset in milliseconds. The display lag is
    /// calibrated separately; see `display_offset_ms`.
    pub offset_ms: f64,
    /// Display-only lag in milliseconds. Advances the note drawing clock
    /// without touching judgement, input stamping or replay input streams.
    pub display_offset_ms: f64,
    pub master_volume: f32,
    /// Note scroll speed multiplier.
    pub scroll_speed: f32,
    /// `ScoreSystem`: which judgement/scoring engine is used.
    pub judge_mode: JudgeMode,
    /// Judgement difficulty (timing windows). Independent of the chart's
    /// EX / NM / HD difficulty, which lives in `SelectState`.
    pub judge_difficulty: JudgeDifficulty,
    /// `KeySnd` channel group volume (playable keysounds).
    pub key_volume: f32,
    /// `BGSnd` channel group volume (auto-play / BGM samples).
    pub bg_volume: f32,
    /// 选曲列表封面尺寸档位：0 = 40x40 / 1 = 80x80 / 2 = 160x120（默认中）。
    pub cover_size: u8,
    /// 播放界面目标帧率，60..300，步幅 30。垂直同步开启时不生效。
    pub fps_limit: u32,
    /// 交换链垂直同步；开启后帧率由显示器决定。
    pub vsync: bool,
    /// 播放界面是否显示实测帧率（警告信息固定显示）。
    pub show_fps: bool,
    /// 播放界面是否播放 BGA（含视频背景）；设置页开关，立即生效。
    pub play_bga: bool,
    // 调试日志分级与自动校准武装都刻意不在这里：它们只活在当前会话的
    // Config 中，不进 settings.ini。
    /// 弹奏区（轨道及两侧竖条、判定/连击文字、特效）的水平位置。
    pub field_position: FieldPosition,
    /// 系统 MIDI 输出端口名（原版 `[Config] MidiPort`）：VOS 谱面用它发声。
    /// 空串表示使用枚举到的第一个端口。
    pub midi_port: String,
    /// 原版设置对话框「余响(Reverb)」：端口输出级混响。
    pub midi_reverb: bool,
    /// 同一个对话框的「合唱(Chorus)」效果。
    pub midi_chorus: bool,
    /// 1P 的 7 个轨道键、2P 的 7 个轨道键与 16 个界面快捷键。
    pub keybinds: KeyBindings,
    /// 双打时两把键盘的持久设备接口名（RIDI_DEVICENAME），空串为未识别。
    /// 用接口名而不是 DeviceId 数值：后者是会话相关的截断句柄。
    pub p1_device: String,
    pub p2_device: String,
    /// 回放的默认玩家名；设置页或回放命名时写回 settings.ini。
    pub player_name: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            offset_ms: 0.0,
            display_offset_ms: 0.0,
            master_volume: 1.0,
            scroll_speed: 1.0,
            judge_mode: JudgeMode::O2Jam,
            judge_difficulty: JudgeDifficulty::Normal,
            key_volume: 1.0,
            bg_volume: 1.0,
            // 选曲页默认中封面（80x80）；循环按钮仍按小/中/大顺序切换。
            cover_size: 1,
            fps_limit: FPS_MIN,
            vsync: false,
            show_fps: false,
            play_bga: true,
            field_position: FieldPosition::Center,
            midi_port: String::new(),
            // Microsoft GS Wavetable Synth 支持混响，原版默认开启余响；
            // 合唱保持关闭，谱面自身的 CC93 仍由 SMF 事件流控制。
            midi_reverb: true,
            midi_chorus: false,
            keybinds: KeyBindings::default(),
            p1_device: String::new(),
            p2_device: String::new(),
            player_name: String::new(),
        }
    }
}

pub fn config_path() -> PathBuf {
    let name = "settings.ini";
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return dir.join(name);
        }
    }
    PathBuf::from(name)
}

/// Debug log sits beside settings.ini (i.e. beside the exe).
pub fn log_path() -> PathBuf {
    config_path().with_file_name("log.txt")
}

/// Strip an INI inline comment (`;`), as used by skin.ini too.
fn value_of(text: &str) -> &str {
    text.split_once(';').map_or(text, |(v, _)| v).trim()
}

/// Split a line into `(key, value)`; returns None for comments, sections and
/// malformed lines.
fn key_value(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with(';') || line.starts_with('#')
        || line.starts_with('[')
    {
        return None;
    }
    let (k, v) = value_of(line).split_once('=')?;
    Some((k.trim(), v.trim()))
}

fn pct(s: &str) -> Option<f32> {
    let n = s.strip_suffix('%')?.trim().parse::<f32>().ok()?;
    Some((n / 100.0).clamp(0.0, 1.0))
}

fn flag(s: &str, default: bool) -> bool {
    match s.trim() {
        "1" | "true" | "on" | "yes" => true,
        "0" | "false" | "off" | "no" => false,
        _ => default,
    }
}

/// The `[设置]` section, with Chinese comments. The three volumes are
/// percentages; the rest are plain numbers / indices / flags plus string values
/// for the MIDI port name and the key bindings. BGA alpha
/// is not here -- it lives in `assets/skin.ini` as `bga_alpha` (0..1); the
/// on/off switch itself is `play_bga` here so it can be changed in the GUI.
pub fn serialize(s: &Settings) -> String {
    let mut text = format!(
        "; o2mania-rs 设置与曲库\n\
         ; 修改后重启游戏生效；音量用百分比，开关用 1/0；BGA 不透明度见 skin.ini。\n\
         [设置]\n\
         ; 音频 / 判定偏移，单位毫秒（-500 ~ 500）\n\
         offset_ms = {:.2}\n\
         ; 显示偏移，单位毫秒（-500 ~ 500）；只改音符绘制时刻，不改判定\n\
         display_offset_ms = {:.2}\n\
         ; 主音量\n\
         master_volume = {:.0}%\n\
         ; 按键音音量\n\
         key_volume = {:.0}%\n\
         ; 背景音音量（原伴奏音量）\n\
         bg_volume = {:.0}%\n\
         ; 音符下落速度倍率\n\
         scroll_speed = {:.2}\n\
         ; 判定方式：0 = O2Jam 判定，1 = Mania 判定\n\
         judge_mode = {}\n\
         ; 判定难度：0 简单 / 1 普通 / 2 困难\n\
         judge_difficulty = {}\n\
         ; 选曲列表封面尺寸档位 0..2\n\
         cover_size = {}\n\
         ; 播放界面目标帧率（60 ~ 300，步幅 30）\n\
         fps_limit = {}\n\
         ; 垂直同步开关\n\
         vsync = {}\n\
         ; 播放界面帧率显示开关\n\
         show_fps = {}\n\
         ; 是否播放 BGA（含视频背景）\n\
         play_bga = {}\n\
         ; 弹奏区位置：0 居左 / 1 居中 / 2 居右\n\
         field_position = {}\n\
         ; VOS 使用的系统 MIDI 输出端口名，留空为第一个端口\n\
         midi_port = {}\n\
         ; MIDI 端口余响(Reverb) / 合唱(Chorus)效果\n\
         midi_reverb = {}\n\
         midi_chorus = {}\n\
         ; 回放默认玩家名\n\
         player_name = {}\n",
        s.offset_ms,
        s.display_offset_ms,
        s.master_volume * 100.0,
        s.key_volume * 100.0,
        s.bg_volume * 100.0,
        s.scroll_speed,
        s.judge_mode.index(),
        s.judge_difficulty.index(),
        s.cover_size.min(2),
        s.fps_limit,
        if s.vsync { 1 } else { 0 },
        if s.show_fps { 1 } else { 0 },
        if s.play_bga { 1 } else { 0 },
        s.field_position.index(),
        s.midi_port,
        if s.midi_reverb { 1 } else { 0 },
        if s.midi_chorus { 1 } else { 0 },
        s.player_name,
    );
    text.push_str("; 自定义按键：键名见设置页「按键设置」\n");
    for i in 0..LANES {
        text.push_str(&format!("key_lane_{i} = {}\n", s.keybinds.lanes[i]));
        text.push_str(&format!("key_lane2_{i} = {}\n", s.keybinds.lanes_2p[i]));
    }
    text.push_str(&format!("p1_device = {}\n", s.p1_device));
    text.push_str(&format!("p2_device = {}\n", s.p2_device));
    for i in 0..SHORTCUTS {
        text.push_str(&format!("{} = {}\n", SHORTCUT_KEYS[i], s.keybinds.shortcuts[i]));
    }
    text
}

/// Only the known `[设置]` keys are read, so `[曲库.N]` rows cannot collide.
pub fn parse(text: &str) -> Settings {
    let mut s = Settings::default();
    // Binding lines are applied after the whole file is read: checking a key
    // against the half-built state would reject a legitimate swap whose other
    // half appears later in the file.
    let mut binds: Vec<(u8, String)> = Vec::new();
    for line in text.lines() {
        let Some((k, v)) = key_value(line) else { continue };
        match k {
            "offset_ms" => {
                if let Ok(x) = v.trim_start_matches('+').parse::<f64>() {
                    s.offset_ms = x.clamp(-500.0, 500.0);
                }
            }
            "display_offset_ms" => {
                if let Ok(x) = v.trim_start_matches('+').parse::<f64>() {
                    s.display_offset_ms = x.clamp(-500.0, 500.0);
                }
            }
            "master_volume" => {
                if let Some(x) = pct(v) { s.master_volume = x; }
            }
            "key_volume" => {
                if let Some(x) = pct(v) { s.key_volume = x; }
            }
            "bg_volume" => {
                if let Some(x) = pct(v) { s.bg_volume = x; }
            }
            "scroll_speed" => {
                if let Ok(x) = v.parse::<f32>() {
                    s.scroll_speed = x.clamp(MIN_SPEED, MAX_SPEED);
                }
            }
            "judge_mode" => {
                if let Ok(x) = v.parse::<usize>() {
                    s.judge_mode = JudgeMode::from_index(x);
                }
            }
            "judge_difficulty" => {
                if let Ok(x) = v.parse::<usize>() {
                    s.judge_difficulty = JudgeDifficulty::from_index(x);
                }
            }
            "cover_size" => {
                if let Ok(x) = v.parse::<u8>() { s.cover_size = x.min(2); }
            }
            "fps_limit" => {
                if let Ok(x) = v.parse::<u32>() {
                    let c = x.clamp(FPS_MIN, FPS_MAX);
                    s.fps_limit = FPS_MIN + (c - FPS_MIN) / FPS_STEP * FPS_STEP;
                }
            }
            "vsync" => s.vsync = flag(v, s.vsync),
            "show_fps" => s.show_fps = flag(v, s.show_fps),
            "play_bga" => s.play_bga = flag(v, s.play_bga),
            // 会话态的 debug_level / autosync_arm 不写进 ini；旧版本写下的
            // `debug_log` 行也落进 `_ => {}`，被静默忽略。
            "field_position" => {
                if let Ok(x) = v.parse::<usize>() {
                    s.field_position = FieldPosition::from_index(x);
                }
            }
            "midi_port" => s.midi_port = v.trim().to_string(),
            "midi_reverb" => s.midi_reverb = flag(v, s.midi_reverb),
            "midi_chorus" => s.midi_chorus = flag(v, s.midi_chorus),
            "player_name" => s.player_name = v.trim().chars().take(32).collect(),
            "p1_device" => s.p1_device = v.trim().chars().take(256).collect(),
            "p2_device" => s.p2_device = v.trim().chars().take(256).collect(),
            k if k.starts_with("key_lane2_") => {
                if let Some(i) = k
                    .strip_prefix("key_lane2_")
                    .and_then(|n| n.parse::<usize>().ok())
                    .filter(|&i| i < LANES)
                {
                    if KeyBindings::is_valid(v) {
                        binds.push(((SLOT_2P + i) as u8, v.to_string()));
                    }
                }
            }
            k if k.starts_with("key_lane_") => {
                if let Some(i) = k
                    .strip_prefix("key_lane_")
                    .and_then(|n| n.parse::<usize>().ok())
                    .filter(|&i| i < LANES)
                {
                    if KeyBindings::is_valid(v) {
                        binds.push((i as u8, v.to_string()));
                    }
                }
            }
            k if SHORTCUT_KEYS.contains(&k) => {
                let i = SHORTCUT_KEYS.iter().position(|&n| n == k).unwrap();
                if KeyBindings::is_valid(v) {
                    binds.push(((LANES + i) as u8, v.to_string()));
                }
            }
            _ => {}
        }
    }
    for (slot, name) in binds {
        // `assign` swaps with any slot that already owns the key, so a damaged
        // file can never leave one key driving two actions.
        s.keybinds.assign(slot, &name);
    }
    s
}

pub fn file_text() -> String {
    fs::read_to_string(config_path()).unwrap_or_default()
}

/// Both halves from one file, so neither writer can clobber the other.
pub fn load_bundle() -> (Settings, Vec<library::Library>) {
    let text = file_text();
    (parse(&text), library::parse(&text))
}

pub fn save_bundle(s: &Settings, libs: &[library::Library]) -> io::Result<()> {
    let mut text = serialize(s);
    text.push_str(&library::serialize(libs));
    fs::write(config_path(), text)
}

pub fn load() -> Settings {
    parse(&file_text())
}

pub fn save(s: &Settings) -> io::Result<()> {
    let libs = library::parse(&file_text());
    save_bundle(s, &libs)
}

pub fn path() -> PathBuf {
    config_path()
}

/// Hidden songs of no-chart libraries. Persisted one absolute path per line
/// in `hidden_songs.cfg` beside the exe, like `favorites.cfg`. Removing a
/// library from the library manager clears the entries under its root.
pub fn hidden_path() -> std::path::PathBuf {
    crate::library::exe_dir().join("hidden_songs.cfg")
}

pub fn load_hidden_songs() -> Vec<std::path::PathBuf> {
    let Ok(text) = std::fs::read_to_string(hidden_path()) else { return Vec::new() };
    text.lines().map(|l| l.trim()).filter(|l| !l.is_empty())
        .map(|l| library::resolve(std::path::Path::new(l))).collect()
}

pub fn save_hidden_songs(paths: &[std::path::PathBuf]) -> std::io::Result<()> {
    let mut s = String::new();
    for p in paths { s.push_str(&p.to_string_lossy()); s.push('\n'); }
    std::fs::write(hidden_path(), s)
}

