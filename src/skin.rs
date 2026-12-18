//! Skinnable palette and layout. Every colour and the few tunable sizes that
//! `render.rs` used to hard-code live here, so a user can replace the look by
//! editing `assets/skin.ini` -- no recompile, no theme engine, no new language.
//!
//! Missing file or a malformed line simply keeps the built-in value. That is a
//! real input shape (people hand-edit this file), not a hypothetical one.

use crate::color::Color;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct Skin {
    pub bg: Color,
    pub field: Color,
    pub dim: Color,
    pub accent: Color,
    pub text: Color,
    pub note_glint: Color,
    pub lane_center: Color,
    pub lane_even: Color,
    pub lane_odd: Color,
    pub lane_down: Color,
    pub key_cap: Color,
    pub divider: Color,
    pub grid_strong: Color,
    pub grid_weak: Color,
    pub select_hi: Color,
    /// Hover tint: deliberately close to `field`, not to `select_hi`, so a
    /// pointed-at item is visually distinct from a selected one.
    pub hover: Color,
    pub progress_track: Color,
    pub warn: Color,
    pub error: Color,
    pub combo: Color,
    pub perfect: Color,
    pub great: Color,
    pub good: Color,
    pub bad: Color,
    pub miss: Color,

    /// Distance of the judgement line from the bottom of the window.
    pub judge_y_offset: f32,
    /// Lane width as a fraction of window width.
    pub lane_w_ratio: f32,
    /// Height of a tap note / hold cap in pixels.
    pub note_height: f32,
    /// Opacity of the play-field backdrop (OJN cover or BMS BGA layers).
    pub bga_alpha: f32,
    /// Skin-level master switch; the GUI-level toggle is `Config::play_bga`.
    pub show_bga: bool,
}

impl Default for Skin {
    fn default() -> Self {
        Self {
            bg: Color::new(0.035, 0.043, 0.075, 1.0),
            field: Color::new(0.075, 0.085, 0.135, 0.88),
            dim: Color::new(0.62, 0.67, 0.78, 1.0),
            accent: Color::new(0.22, 0.85, 0.95, 1.0),
            text: Color::new(1.0, 1.0, 1.0, 1.0),
            note_glint: Color::new(1.0, 1.0, 1.0, 1.0),
            // 七轨颜色：#F4F3F7 / #00BFFF / #F4F3F7 / #FFCB52 /
            // #F4F3F7 / #00BFFF / #F4F3F7。lane_color 把偶数轨取 lane_even、
            // 1/5 轨取 lane_odd、中心轨取 lane_center。
            lane_center: Color::new(1.0, 203.0 / 255.0, 82.0 / 255.0, 1.0),
            lane_even: Color::new(244.0 / 255.0, 243.0 / 255.0, 247.0 / 255.0, 1.0),
            lane_odd: Color::new(0.0, 191.0 / 255.0, 1.0, 1.0),
            lane_down: Color::new(0.16, 0.30, 0.42, 0.55),
            key_cap: Color::new(0.14, 0.17, 0.26, 1.0),
            divider: Color::new(0.20, 0.24, 0.34, 1.0),
            grid_strong: Color::new(0.32, 0.37, 0.50, 0.85),
            grid_weak: Color::new(0.18, 0.21, 0.30, 0.7),
            select_hi: Color::new(0.13, 0.24, 0.36, 1.0),
            hover: Color::new(0.09, 0.12, 0.19, 0.88),
            progress_track: Color::new(0.16, 0.19, 0.28, 1.0),
            warn: Color::new(1.0, 0.62, 0.35, 1.0),
            error: Color::new(1.0, 0.45, 0.45, 1.0),
            combo: Color::new(1.0, 0.9, 0.55, 1.0),
                    perfect: Color::new(0.35, 0.95, 0.85, 1.0),
            great: Color::new(0.45, 0.8, 1.0, 1.0),
            good: Color::new(0.95, 0.82, 0.35, 1.0),
            bad: Color::new(1.0, 0.55, 0.3, 1.0),
            miss: Color::new(1.0, 0.32, 0.38, 1.0),
            judge_y_offset: 118.0,
            lane_w_ratio: 0.086,
            note_height: 18.0,
            bga_alpha: 0.30,
            show_bga: true,
        }
    }
}

/// `#RRGGBB` -> RGB in 0..1. Alpha lives in the paired `*_opacity` key.
fn parse_hex_color(s: &str) -> Option<Color> {
    let hex = s.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let v = u32::from_str_radix(hex, 16).ok()?;
    Some(Color::new(
        ((v >> 16) & 0xff) as f32 / 255.0,
        ((v >> 8) & 0xff) as f32 / 255.0,
        (v & 0xff) as f32 / 255.0,
        1.0,
    ))
}

/// `0%` .. `100%` -> alpha in 0..1.
fn parse_percent(s: &str) -> Option<f32> {
    let n = s.trim().strip_suffix('%')?.trim().parse::<f32>().ok()?;
    Some((n / 100.0).clamp(0.0, 1.0))
}

fn parse_f32(s: &str) -> Option<f32> {
    s.trim().parse::<f32>().ok()
}

impl Skin {
    /// Load `assets/skin.ini` next to the exe (or from the working directory).
    /// An absent file yields the built-in skin; a partially broken one keeps
    /// the built-in value for each bad line and applies the valid overrides.
    /// INI sections are purely cosmetic grouping; keys are unique across the file.
    pub fn load() -> Self {
        let mut paths = vec![PathBuf::from("assets/skin.ini")];
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                paths.push(dir.join("assets/skin.ini"));
            }
        }
        for path in paths {
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            let mut skin = Skin::default();
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with(';') || line.starts_with('#')
                    || line.starts_with('[')
                {
                    continue;
                }
                // INI inline comments start with ';'.
                let line = line.split_once(';').map_or(line, |(v, _)| v).trim();
                if let Some((key, value)) = line.split_once('=') {
                    skin.apply(key.trim(), value.trim());
                }
            }
            eprintln!("[skin] loaded {}", path.display());
            return skin;
        }
        Skin::default()
    }

    /// One palette entry by its base name (the part before `_color` /
    /// `_opacity`), so both halves of a split setting write the same field.
    fn color_mut(&mut self, key: &str) -> Option<&mut Color> {
        Some(match key {
            "bg" => &mut self.bg,
            "field" => &mut self.field,
            "dim" => &mut self.dim,
            "accent" => &mut self.accent,
            "text" => &mut self.text,
            "note_glint" => &mut self.note_glint,
            "lane_center" => &mut self.lane_center,
            "lane_even" => &mut self.lane_even,
            "lane_odd" => &mut self.lane_odd,
            "lane_down" => &mut self.lane_down,
            "key_cap" => &mut self.key_cap,
            "divider" => &mut self.divider,
            "grid_strong" => &mut self.grid_strong,
            "grid_weak" => &mut self.grid_weak,
            "select_hi" => &mut self.select_hi,
            "hover" => &mut self.hover,
            "progress_track" => &mut self.progress_track,
            "warn" => &mut self.warn,
            "error" => &mut self.error,
            "combo" => &mut self.combo,
            "perfect" => &mut self.perfect,
            "great" => &mut self.great,
            "good" => &mut self.good,
            "bad" => &mut self.bad,
            "miss" => &mut self.miss,
            _ => return None,
        })
    }

    fn apply(&mut self, key: &str, value: &str) {
        if let Some(base) = key.strip_suffix("_color") {
            if let (Some(v), Some(c)) = (parse_hex_color(value), self.color_mut(base)) {
                let a = c.a;
                *c = v.with_alpha(a);
            }
            return;
        }
        if let Some(base) = key.strip_suffix("_opacity") {
            if let (Some(a), Some(c)) = (parse_percent(value), self.color_mut(base)) {
                c.a = a;
            }
            return;
        }
        match key {
            "judge_y_offset" => {
                if let Some(v) = parse_f32(value) {
                    self.judge_y_offset = v.clamp(40.0, 400.0);
                }
            }
            "lane_w_ratio" => {
                if let Some(v) = parse_f32(value) {
                    self.lane_w_ratio = v.clamp(0.03, 0.2);
                }
            }
            "note_height" => {
                if let Some(v) = parse_f32(value) {
                    self.note_height = v.clamp(6.0, 60.0);
                }
            }
            "bga_alpha" => {
                if let Some(v) = parse_percent(value) {
                    self.bga_alpha = v;
                }
            }
            "show_bga" => self.show_bga = value == "1" || value.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    pub fn lane_color(&self, lane: usize) -> Color {
        if lane == 3 {
            self.lane_center
        } else if lane % 2 == 0 {
            self.lane_even
        } else {
            self.lane_odd
        }
    }

    pub fn judge_color(&self, j: crate::judge::Judgement) -> Color {
        use crate::judge::Judgement;
        match j {
            Judgement::Perfect => self.perfect,
            Judgement::Great => self.great,
            Judgement::Good => self.good,
            Judgement::Bad => self.bad,
            Judgement::Miss => self.miss,
        }
    }
}
