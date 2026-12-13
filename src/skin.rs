//! Skinnable palette and layout. Every colour and the few tunable sizes that
//! `render.rs` used to hard-code live here, so a user can replace the look by
//! editing `assets/skin.txt` -- no recompile, no theme engine, no new language.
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
    /// Opacity of the OJN cover used as the play-field backdrop (BGA).
    pub bga_alpha: f32,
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
            // 七轨颜色：#F4F3F7 / #42D6FC / #F4F3F7 / #FFCB52 /
            // #F4F3F7 / #42D6FC / #F4F3F7。lane_color 把偶数轨取 lane_even、
            // 1/5 轨取 lane_odd、中心轨取 lane_center。
            lane_center: Color::new(1.0, 203.0 / 255.0, 82.0 / 255.0, 1.0),
            lane_even: Color::new(244.0 / 255.0, 243.0 / 255.0, 247.0 / 255.0, 1.0),
            lane_odd: Color::new(66.0 / 255.0, 214.0 / 255.0, 252.0 / 255.0, 1.0),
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

fn parse_color(s: &str) -> Option<Color> {
    let parts: Vec<f32> = s
        .split(',')
        .map(|p| p.trim().parse::<f32>().ok())
        .collect::<Option<Vec<_>>>()?;
    if parts.len() != 4 {
        return None;
    }
    Some(Color::new(
        parts[0].clamp(0.0, 1.0),
        parts[1].clamp(0.0, 1.0),
        parts[2].clamp(0.0, 1.0),
        parts[3].clamp(0.0, 1.0),
    ))
}

fn parse_f32(s: &str) -> Option<f32> {
    s.trim().parse::<f32>().ok()
}

impl Skin {
    /// Load `assets/skin.txt` next to the exe (or from the working directory).
    /// Absent or partially broken files yield the built-in skin.
    pub fn load() -> Self {
        let mut paths = vec![PathBuf::from("assets/skin.txt")];
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                paths.push(dir.join("assets/skin.txt"));
            }
        }
        for path in paths {
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            let mut skin = Skin::default();
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some((key, value)) = line.split_once('=') {
                    skin.apply(key.trim(), value.trim());
                }
            }
            eprintln!("[skin] loaded {}", path.display());
            return skin;
        }
        Skin::default()
    }

    fn apply(&mut self, key: &str, value: &str) {
        let c = parse_color(value);
        match key {
            "bg" => { if let Some(v) = c { self.bg = v; } }
            "field" => { if let Some(v) = c { self.field = v; } }
            "dim" => { if let Some(v) = c { self.dim = v; } }
            "accent" => { if let Some(v) = c { self.accent = v; } }
            "text" => { if let Some(v) = c { self.text = v; } }
            "note_glint" => { if let Some(v) = c { self.note_glint = v; } }
            "lane_center" => { if let Some(v) = c { self.lane_center = v; } }
            "lane_even" => { if let Some(v) = c { self.lane_even = v; } }
            "lane_odd" => { if let Some(v) = c { self.lane_odd = v; } }
            "lane_down" => { if let Some(v) = c { self.lane_down = v; } }
            "key_cap" => { if let Some(v) = c { self.key_cap = v; } }
            "divider" => { if let Some(v) = c { self.divider = v; } }
            "grid_strong" => { if let Some(v) = c { self.grid_strong = v; } }
            "grid_weak" => { if let Some(v) = c { self.grid_weak = v; } }
            "select_hi" => { if let Some(v) = c { self.select_hi = v; } }
            "hover" => { if let Some(v) = c { self.hover = v; } }
            "progress_track" => { if let Some(v) = c { self.progress_track = v; } }
            "warn" => { if let Some(v) = c { self.warn = v; } }
            "error" => { if let Some(v) = c { self.error = v; } }
            "combo" => { if let Some(v) = c { self.combo = v; } }
            "perfect" => { if let Some(v) = c { self.perfect = v; } }
            "great" => { if let Some(v) = c { self.great = v; } }
            "good" => { if let Some(v) = c { self.good = v; } }
            "bad" => { if let Some(v) = c { self.bad = v; } }
            "miss" => { if let Some(v) = c { self.miss = v; } }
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
                if let Some(v) = parse_f32(value) {
                    self.bga_alpha = v.clamp(0.0, 1.0);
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
