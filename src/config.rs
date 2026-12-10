//! Command-line configuration. No clap dependency: the surface is small and
//! we want `cargo test --no-default-features` to be dependency-light.

use crate::binary::TextEncoding;
use crate::error::{parse_err, Error, Result};
use crate::ojn::Difficulty;
use std::path::PathBuf;

pub const HELP: &str = "\
o2mania-rs -- O2Jam/O2Mania 7-key rhythm game, rebuilt in Rust

USAGE
  o2mania-rs.exe [OPTIONS]                 (Windows build)
  cargo run --release -- [OPTIONS]          (from source)
  cargo run --release --bin ojninfo -- <file.ojn|file.ojm> [OPTIONS]

OPTIONS
  --songs <DIR>        Song folder (default: assets/songs beside the .exe,
                       falling back to ./assets/songs)
  --difficulty <D>     easy | normal | hard   (default: hard; in-game: Left/Right)
  --offset <MS>        Audio/visual offset, -500..500 (default: 0)
                       Increase it if you must hit EARLY to get PERFECT.
  --speed <F>          Scroll speed multiplier, 0.5..4.0 (default: 1.0)
  --volume <F>         Master volume, 0.0..1.0 (default: 0.8)
  --encoding <E>       Text encoding for OJN/OJM strings:
                       auto | utf8 | gbk | euc-kr | big5 | shift-jis | latin1
                       (default: auto; use gbk for Chinese song libraries)
  --autoplay           Also fire playable-lane keysounds on the timeline, so
                       the melody plays without pressing keys (keysound charts
                       put their tune in the playable lanes, not in BGM)
  --m30-32-plain       Treat M30 encryption_flag=32 as plain Ogg
                       (default applies the `0412` XOR, like open2jam)
  --help               Show this text

KEYS (in game)
  S D F SPACE J K L    7 lanes, left to right
  Enter                 start / back to song list
  Left / Right          change difficulty (song list)
  Up / Down             select song
  P or Escape           pause / resume
  Enter                 back to song list (while paused)
";

/// Locate the bundled song folder without depending on the current working
/// directory. A standalone `.exe` is usually launched from a shortcut or
/// Explorer, whose CWD is not the install directory.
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
    pub difficulty_locked: bool,
    pub offset_ms: f64,
    pub scroll_speed: f32,
    pub master_volume: f32,
    pub m30_32_plain: bool,
    pub encoding: TextEncoding,
    pub autoplay: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            songs_dir: default_songs_dir(),
            difficulty: Difficulty::Hard,
            difficulty_locked: false,
            offset_ms: 0.0,
            scroll_speed: 1.0,
            master_volume: 0.8,
            m30_32_plain: false,
            encoding: TextEncoding::Auto,
            autoplay: false,
        }
    }
}

fn take_value(args: &[String], i: &mut usize, flag: &str) -> Result<String> {
    *i += 1;
    args.get(*i)
        .cloned()
        .ok_or_else(|| Error::Parse(format!("{flag} needs a value")))
}

fn parse_f64(s: &str, flag: &str) -> Result<f64> {
    s.parse::<f64>().map_err(|_| parse_err(format!("{flag}: invalid number `{s}`")))
}

impl Config {
    /// `Ok(None)` means "--help was requested".
    pub fn parse_args() -> Result<Option<Config>> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let mut cfg = Config::default();
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--help" | "-h" => {
                    print!("{HELP}");
                    return Ok(None);
                }
                "--songs" => {
                    cfg.songs_dir = PathBuf::from(take_value(&args, &mut i, "--songs")?);
                }
                "--difficulty" | "-d" => {
                    let v = take_value(&args, &mut i, "--difficulty")?;
                    cfg.difficulty = Difficulty::parse(&v)
                        .ok_or_else(|| parse_err(format!("unknown difficulty `{v}`")))?;
                    cfg.difficulty_locked = true;
                }
                "--offset" => {
                    let v = take_value(&args, &mut i, "--offset")?;
                    cfg.offset_ms = parse_f64(&v, "--offset")?.clamp(-500.0, 500.0);
                }
                "--speed" => {
                    let v = take_value(&args, &mut i, "--speed")?;
                    cfg.scroll_speed = parse_f64(&v, "--speed")? as f32;
                    cfg.scroll_speed = cfg.scroll_speed.clamp(0.5, 4.0);
                }
                "--volume" => {
                    let v = take_value(&args, &mut i, "--volume")?;
                    cfg.master_volume = parse_f64(&v, "--volume")? as f32;
                    cfg.master_volume = cfg.master_volume.clamp(0.0, 1.0);
                }
                "--encoding" => {
                    let v = take_value(&args, &mut i, "--encoding")?;
                    cfg.encoding = TextEncoding::parse(&v).ok_or_else(|| {
                        parse_err(format!("unknown encoding `{v}` (see --help)"))
                    })?;
                }
                "--autoplay" => cfg.autoplay = true,
                "--m30-32-plain" => cfg.m30_32_plain = true,
                other => return Err(parse_err(format!("unknown argument `{other}`"))),
            }
            i += 1;
        }
        Ok(Some(cfg))
    }
}
