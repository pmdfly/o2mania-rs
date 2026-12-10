//! In-game settings. These used to be command-line flags; the portable exe has
//! no console, so everything is now changed with the mouse and saved beside
//! the exe. Plain one-field-per-line text, like `library.rs`.

use std::fs;
use std::path::PathBuf;

pub const MIN_SPEED: f32 = 0.5;
pub const MAX_SPEED: f32 = 10.0;
pub const SPEED_STEP: f32 = 0.5;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    /// Audio/visual offset in milliseconds.
    pub offset_ms: f64,
    pub master_volume: f32,
    /// Note scroll speed multiplier.
    pub scroll_speed: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self { offset_ms: 0.0, master_volume: 0.8, scroll_speed: 1.0 }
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
        "# o2mania-rs settings\nO {:.2}\nV {:.3}\nS {:.2}\n",
        s.offset_ms, s.master_volume, s.scroll_speed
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
