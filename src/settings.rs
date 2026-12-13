//! In-game settings. These used to be command-line flags; the portable exe has
//! no console, so everything is now changed with the mouse and saved beside
//! the exe. Plain one-field-per-line text, like `library.rs`.

use crate::judge::{JudgeDifficulty, JudgeMode};
use std::fs;
use std::path::PathBuf;

pub const MIN_SPEED: f32 = 0.5;
/// 自定义速度允许到 99.0x（原版速度档位表的最高档）。
pub const MAX_SPEED: f32 = 99.0;
pub const SPEED_STEP: f32 = 0.5;
pub const FPS_MIN: u32 = 60;
pub const FPS_MAX: u32 = 300;
pub const FPS_STEP: u32 = 30;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    /// Audio/visual offset in milliseconds.
    pub offset_ms: f64,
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
    /// 选曲列表封面尺寸档位：0 = 40px / 1 = 80px / 2 = 150px。
    pub cover_size: u8,
    /// 播放界面目标帧率，60..300，步幅 30。垂直同步开启时不生效。
    pub fps_limit: u32,
    /// 交换链垂直同步；开启后帧率由显示器决定。
    pub vsync: bool,
    /// 播放界面是否显示警告信息（如 M30 缺失样本提示）。
    pub show_warning: bool,
    /// 播放界面是否显示实测帧率。
    pub show_fps: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            offset_ms: 0.0,
            master_volume: 0.8,
            scroll_speed: 1.0,
            judge_mode: JudgeMode::O2Jam,
            judge_difficulty: JudgeDifficulty::Normal,
            key_volume: 1.0,
            bg_volume: 1.0,
            cover_size: 0,
            fps_limit: FPS_MIN,
            vsync: true,
            show_warning: true,
            show_fps: true,
        }
    }
}

fn config_path() -> PathBuf {
    let name = "settings.cfg";
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return dir.join(name);
        }
    }
    PathBuf::from(name)
}

pub fn serialize(s: &Settings) -> String {
    format!(
        "# o2mania-rs settings\nO {:.2}\nV {:.3}\nS {:.2}\nJ {}\nD {}\nK {:.3}\nB {:.3}\nC {}\nF {}\nY {}\nW {}\nP {}\n",
        s.offset_ms,
        s.master_volume,
        s.scroll_speed,
        s.judge_mode.index(),
        s.judge_difficulty.index(),
        s.key_volume,
        s.bg_volume,
        s.cover_size.min(2),
        s.fps_limit,
        if s.vsync { 1 } else { 0 },
        if s.show_warning { 1 } else { 0 },
        if s.show_fps { 1 } else { 0 }
    )
}

pub fn parse(text: &str) -> Settings {
    let mut s = Settings::default();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("O ") {
            if let Ok(x) = v.trim().parse::<f64>() {
                s.offset_ms = x.clamp(-500.0, 500.0);
            }
        } else if let Some(v) = line.strip_prefix("V ") {
            if let Ok(x) = v.trim().parse::<f32>() {
                s.master_volume = x.clamp(0.0, 1.0);
            }
        } else if let Some(v) = line.strip_prefix("S ") {
            if let Ok(x) = v.trim().parse::<f32>() {
                s.scroll_speed = x.clamp(MIN_SPEED, MAX_SPEED);
            }
        } else if let Some(v) = line.strip_prefix("J ") {
            if let Ok(x) = v.trim().parse::<usize>() {
                s.judge_mode = JudgeMode::from_index(x);
            }
        } else if let Some(v) = line.strip_prefix("D ") {
            if let Ok(x) = v.trim().parse::<usize>() {
                s.judge_difficulty = JudgeDifficulty::from_index(x);
            }
        } else if let Some(v) = line.strip_prefix("K ") {
            if let Ok(x) = v.trim().parse::<f32>() {
                s.key_volume = x.clamp(0.0, 1.0);
            }
        } else if let Some(v) = line.strip_prefix("B ") {
            if let Ok(x) = v.trim().parse::<f32>() {
                s.bg_volume = x.clamp(0.0, 1.0);
            }
        } else if let Some(v) = line.strip_prefix("C ") {
            if let Ok(x) = v.trim().parse::<u8>() {
                s.cover_size = x.min(2);
            }
        } else if let Some(v) = line.strip_prefix("F ") {
            if let Ok(x) = v.trim().parse::<u32>() {
                let c = x.clamp(FPS_MIN, FPS_MAX);
                s.fps_limit = FPS_MIN + (c - FPS_MIN) / FPS_STEP * FPS_STEP;
            }
        } else if let Some(v) = line.strip_prefix("Y ") {
            s.vsync = v.trim() != "0";
        } else if let Some(v) = line.strip_prefix("W ") {
            s.show_warning = v.trim() != "0";
        } else if let Some(v) = line.strip_prefix("P ") {
            s.show_fps = v.trim() != "0";
        }
    }
    s
}

pub fn load() -> Settings {
    fs::read_to_string(config_path())
        .map(|text| parse(&text))
        .unwrap_or_default()
}

pub fn save(s: &Settings) -> std::io::Result<()> {
    fs::write(config_path(), serialize(s))
}

pub fn path() -> PathBuf {
    config_path()
}
