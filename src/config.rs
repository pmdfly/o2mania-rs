//! Program configuration. The game binary takes no command-line flags: the
//! Windows build hides the console, and every value is changed with the mouse
//! in the GUI and persisted by `settings.rs` / `library.rs`.

use crate::judge::{JudgeDifficulty, JudgeMode};
use crate::keys::KeyBindings;
use crate::ojn::Difficulty;
use crate::settings::{self, FieldPosition, Settings};
use std::path::PathBuf;

/// The bundled songs folder. `library::load` adds it as the first library only
/// on a fresh install (no settings.ini yet); once the file exists the list is
/// the user's. Relative to the exe so double-clicking from Explorer still works.
pub fn default_songs_dir() -> PathBuf {
    let relative = PathBuf::from("assets/songs");
    if relative.is_dir() {
        return relative;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let beside_exe = dir.join("assets/songs");
            if beside_exe.is_dir() {
                return beside_exe;
            }
        }
    }
    relative
}

#[derive(Debug, Clone)]
pub struct Config {
    pub songs_dir: PathBuf,
    /// Chart/note-section difficulty (EX / NM / HD). NOT the judgement
    /// difficulty -- see `judge_difficulty` below.
    pub difficulty: Difficulty,
    pub offset_ms: f64,
    /// Display-only lag: advances the drawing clock without touching
    /// judgement, input stamping or replay input streams.
    pub display_offset_ms: f64,
    /// 会话态：下一局采集命中偏差并自动调整 offset_ms，不写 settings.ini。
    pub autosync_arm: bool,
    pub scroll_speed: f32,
    pub master_volume: f32,
    /// `ScoreSystem` in O2Mania.ini: O2Jam or Mania judgement/scoring.
    pub judge_mode: JudgeMode,
    /// Timing-window difficulty, independent of `difficulty`.
    pub judge_difficulty: JudgeDifficulty,
    /// `KeySnd` group volume (playable keysounds).
    pub key_volume: f32,
    /// `BGSnd` group volume (auto-play / BGM samples).
    pub bg_volume: f32,
    /// 选曲列表封面尺寸档位（0..2），在表头行切换并写回 settings.ini。
    pub cover_size: u8,
    /// 播放界面目标帧率（60..300，步幅 30）；垂直同步开启时由显示器决定。
    pub fps_limit: u32,
    pub vsync: bool,
    /// 播放界面实测帧率是否显示（警告信息固定显示）。
    pub show_fps: bool,
    /// 播放界面是否播放 BGA（含视频解码与绘制）。
    pub play_bga: bool,
    /// 调试日志级别：0 关 / 1 基础（每 0.5 秒一行最小性能列）/ 2 详细（全部列）。
    /// 会话态开关，不写 settings.ini：每次启动都是关，避免长期占着文件写入。
    pub debug_level: u8,
    /// 播放界面弹奏区的水平位置（居左 / 居中 / 居右）。
    pub field_position: FieldPosition,
    /// VOS 使用的系统 MIDI 输出端口名，空串为默认端口。
    pub midi_port: String,
    /// 端口效果：余响 / 合唱，与原版设置对话框的复选框对应。
    pub midi_reverb: bool,
    pub midi_chorus: bool,
    /// 1P / 2P 各 7 个轨道键与 16 个界面快捷键；设置页「按键设置」修改。
    pub keybinds: KeyBindings,
    /// 双打键盘的持久设备接口名，空串表示尚未识别。
    pub p1_device: String,
    pub p2_device: String,
    /// 回放默认玩家名（设置页或回放命名时回写 settings.ini）。
    pub player_name: String,
}

impl Default for Config {
    fn default() -> Self {
        Self::load()
    }
}

impl Config {
    pub fn load() -> Self {
        let s = settings::load();
        Self {
            songs_dir: default_songs_dir(),
            difficulty: Difficulty::Easy,
            offset_ms: s.offset_ms,
            display_offset_ms: s.display_offset_ms,
            autosync_arm: false,
            scroll_speed: s.scroll_speed,
            master_volume: s.master_volume,
            judge_mode: s.judge_mode,
            judge_difficulty: s.judge_difficulty,
            key_volume: s.key_volume,
            bg_volume: s.bg_volume,
            cover_size: s.cover_size,
            fps_limit: s.fps_limit,
            vsync: s.vsync,
            show_fps: s.show_fps,
            play_bga: s.play_bga,
            debug_level: 0,
            field_position: s.field_position,
            midi_port: s.midi_port,
            midi_reverb: s.midi_reverb,
            midi_chorus: s.midi_chorus,
            keybinds: s.keybinds,
            p1_device: s.p1_device,
            p2_device: s.p2_device,
            player_name: s.player_name,
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        settings::save(&Settings {
            offset_ms: self.offset_ms,
            display_offset_ms: self.display_offset_ms,
            master_volume: self.master_volume,
            scroll_speed: self.scroll_speed,
            judge_mode: self.judge_mode,
            judge_difficulty: self.judge_difficulty,
            key_volume: self.key_volume,
            bg_volume: self.bg_volume,
            cover_size: self.cover_size,
            fps_limit: self.fps_limit,
            vsync: self.vsync,
            show_fps: self.show_fps,
            play_bga: self.play_bga,
            field_position: self.field_position,
            midi_port: self.midi_port.clone(),
            midi_reverb: self.midi_reverb,
            midi_chorus: self.midi_chorus,
            player_name: self.player_name.clone(),
            p1_device: self.p1_device.clone(),
            p2_device: self.p2_device.clone(),
            keybinds: self.keybinds.clone(),
        })
    }
}
