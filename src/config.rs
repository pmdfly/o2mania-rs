//! Program configuration. There are no command-line flags any more: the
//! Windows build hides the console, and every value is changed with the mouse
//! in the GUI and persisted by `settings.rs` / `library.rs`.

use crate::ojn::Difficulty;
use crate::settings::{self, Settings};
use std::path::PathBuf;

/// The bundled songs folder is the first library in the in-game manager. It is
/// located relative to the exe so double-clicking from Explorer still works.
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
    pub difficulty: Difficulty,
    pub offset_ms: f64,
    pub scroll_speed: f32,
    pub master_volume: f32,
}

impl Default for Config {
    fn default() -> Self {
        Self::load()
    }
}

impl Config {
    pub fn load() -> Self {
        let s = Settings::load();
        Self {
            songs_dir: default_songs_dir(),
            difficulty: Difficulty::Hard,
            offset_ms: s.offset_ms,
            scroll_speed: s.scroll_speed,
            master_volume: s.master_volume,
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        settings::save(&Settings {
            offset_ms: self.offset_ms,
            master_volume: self.master_volume,
            scroll_speed: self.scroll_speed,
        })
    }
}
