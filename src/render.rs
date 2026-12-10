//! macroquad rendering. Deliberately plain shapes + built-in font so the MVP
//! has zero asset requirements; a skin system is the natural next layer.

use crate::chart::{NoteKind, LANE_COUNT};
use crate::game::{App, NoteState, Play, Screen, LANE_LABELS};
use crate::judge::Judgement;
use macroquad::prelude::*;

fn bg() -> Color {
    Color::new(0.035, 0.043, 0.075, 1.0)
}
fn field() -> Color {
    Color::new(0.075, 0.085, 0.135, 0.96)
}
fn dim() -> Color {
    Color::new(0.62, 0.67, 0.78, 1.0)
}
fn accent() -> Color {
    Color::new(0.22, 0.85, 0.95, 1.0)
}

fn lane_color(lane: usize) -> Color {
    if lane == 3 {
        Color::new(1.0, 0.78, 0.25, 1.0)
    } else if lane % 2 == 0 {
        Color::new(0.55, 0.85, 1.0, 1.0)
    } else {
        Color::new(0.82, 0.72, 1.0, 1.0)
    }
}

fn judge_color(j: Judgement) -> Color {
    match j {
        Judgement::Perfect => Color::new(0.35, 0.95, 0.85, 1.0),
        Judgement::Great => Color::new(0.45, 0.8, 1.0, 1.0),
        Judgement::Good => Color::new(0.95, 0.82, 0.35, 1.0),
        Judgement::Bad => Color::new(1.0, 0.55, 0.3, 1.0),
        Judgement::Miss => Color::new(1.0, 0.32, 0.38, 1.0),
    }
}

fn center(text: &str, y: f32, size: f32, color: Color) {
    let w = text.len() as f32 * size * 0.52;
    draw_text(text, (screen_width() - w) * 0.5, y, size, color);
}

struct Layout {
    x0: f32,
    lane_w: f32,
    field_w: f32,
    judge_y: f32,
    top: f32,
}

fn layout() -> Layout {
    let w = screen_width();
    let h = screen_height();
    let lane_w = (w * 0.086).clamp(44.0, 92.0);
    let field_w = lane_w * LANE_COUNT as f32;
    Layout {
        x0: (w - field_w) * 0.5,
        lane_w,
        field_w,
        judge_y: h - 118.0,
        top: 62.0,
    }
}

fn draw_select(app: &App) {
    clear_background(bg());
    let w = screen_width();
    let h = screen_height();

    draw_text("O2MANIA-RS", 28.0, 52.0, 38.0, accent());
    draw_text("O2Jam / O2Mania 7-key  -  Rust rebuild (MVP)", 30.0, 78.0, 17.0, dim());
    draw_line(28.0, 90.0, w - 28.0, 90.0, 1.0, Color::new(0.25, 0.3, 0.42, 1.0));

    if app.songs.is_empty() {
        draw_text("No .ojn charts found.", 30.0, 140.0, 22.0, WHITE);
        draw_text("Put your OJN/OJM pair into assets/songs, or pass:", 30.0, 172.0, 18.0, dim());
        draw_text("cargo run --release -- --songs D:\\O2Jam\\Music", 30.0, 200.0, 18.0, accent());
        draw_text("A playable demo song is bundled in assets/songs/rustymania.", 30.0, 236.0, 17.0, dim());
        draw_text(
            &format!("Song folder: {}", app.config.songs_dir.display()),
            30.0,
            264.0,
            14.0,
            dim(),
        );
        return;
    }

    let max_rows = ((h - 210.0) / 30.0).max(3.0) as usize;
    let start = app
        .select
        .cursor
        .saturating_sub(max_rows / 2)
        .min(app.songs.len().saturating_sub(max_rows));
    let mut y = 122.0;
    for (k, song) in app.songs.iter().enumerate().skip(start).take(max_rows) {
        let selected = k == app.select.cursor;
        if selected {
            draw_rectangle(20.0, y - 19.0, w - 40.0, 28.0, Color::new(0.13, 0.24, 0.36, 1.0));
        }
        let marker = if selected { ">" } else { " " };
        let line = format!(
            "{} {:38.38}  {:18.18}  BPM {:5.1}  E{:02} N{:02} H{:02}{}",
            marker,
            song.title,
            song.artist,
            song.bpm,
            song.levels[0],
            song.levels[1],
            song.levels[2],
            if song.ojm_path.is_file() { "" } else { "  [no OJM]" }
        );
        draw_text(&line, 26.0, y, 17.0, if selected { WHITE } else { dim() });
        y += 30.0;
    }

    draw_line(28.0, h - 92.0, w - 28.0, h - 92.0, 1.0, Color::new(0.25, 0.3, 0.42, 1.0));
    let d = app.select.difficulty;
    let hint = if app.config.difficulty_locked {
        format!("Difficulty {} (locked by --difficulty)", d.label())
    } else {
        format!("Difficulty  < {} >   (Left / Right)", d.label())
    };
    draw_text(&hint, 28.0, h - 64.0, 19.0, accent());
    draw_text("Up/Down select    Enter start    S D F SPACE J K L play    P pause", 28.0, h - 38.0, 16.0, dim());
    if let Some(err) = &app.select.error {
        center(err, h - 118.0, 17.0, Color::new(1.0, 0.45, 0.45, 1.0));
    }
    if app.audio.is_silent() {
        draw_text("[silenced: no audio device]", w - 230.0, 52.0, 14.0, dim());
    }
}

fn draw_play(play: &Play) {
    clear_background(bg());
    let l = layout();
    let now = play.now_ms;
    let approach_ms = 950.0 / play.scroll_speed.max(0.1);
    let px_per_ms = (l.judge_y - l.top) / approach_ms;

    draw_rectangle(l.x0, l.top, l.field_w, l.judge_y - l.top, field());

    // Lane backgrounds and key-press highlights.
    for lane in 0..LANE_COUNT {
        let x = l.x0 + lane as f32 * l.lane_w;
        if play.down[lane] {
            draw_rectangle(
                x,
                l.top,
                l.lane_w,
                l.judge_y - l.top,
                Color::new(0.16, 0.30, 0.42, 0.55),
            );
        }
        if lane > 0 {
            draw_line(x, l.top, x, l.judge_y, 1.0, Color::new(0.20, 0.24, 0.34, 1.0));
        }
    }

    // Beat grid, respecting BPM changes.
    let mut t = crate::chart::LEAD_IN_MS;
    let mut guard = 0;
    while t < now + (approach_ms as f64) && guard < 500 {
        if t > now - 60.0 {
            let y = l.judge_y - ((t - now) as f32) * px_per_ms;
            if y >= l.top && y <= l.judge_y {
                let strong = ((t - crate::chart::LEAD_IN_MS) / play.chart.beat_ms_at(t)).round() % 4.0;
                let c = if strong.abs() < 0.5 {
                    Color::new(0.32, 0.37, 0.50, 0.85)
                } else {
                    Color::new(0.18, 0.21, 0.30, 0.7)
                };
                draw_line(l.x0, y, l.x0 + l.field_w, y, 1.0, c);
            }
        }
        t += play.chart.beat_ms_at(t);
        guard += 1;
    }

    // Notes.
    for pn in &play.notes {
        if pn.state == NoteState::Done {
            continue;
        }
        let head_y = l.judge_y - ((pn.note.time_ms - now) as f32) * px_per_ms;
        let tail_y = l.judge_y - ((pn.note.end_ms() - now) as f32) * px_per_ms;
        if head_y < l.top - 60.0 || tail_y > l.judge_y + 40.0 {
            continue;
        }
        let x = l.x0 + pn.note.lane as f32 * l.lane_w + 3.0;
        let w = l.lane_w - 6.0;
        let c = lane_color(pn.note.lane);
        match pn.note.kind {
            NoteKind::Hold { .. } => {
                let top = head_y.min(tail_y).max(l.top);
                let bottom = head_y.max(tail_y).min(l.judge_y);
                if bottom > top {
                    draw_rectangle(
                        x + w * 0.22,
                        top,
                        w * 0.56,
                        bottom - top,
                        Color::new(c.r, c.g, c.b, 0.4),
                    );
                }
                if head_y >= l.top && head_y <= l.judge_y + 20.0 {
                    draw_rectangle(x, head_y - 9.0, w, 18.0, c);
                }
                if tail_y >= l.top && tail_y <= l.judge_y + 20.0 {
                    draw_rectangle(x, tail_y - 7.0, w, 14.0, c);
                }
            }
            NoteKind::Tap => {
                if head_y >= l.top && head_y <= l.judge_y + 20.0 {
                    draw_rectangle(x, head_y - 9.0, w, 18.0, c);
                    draw_rectangle(x, head_y - 9.0, w, 3.0, WHITE);
                }
            }
        }
    }

    // Judgement line + key caps.
    draw_line(
        l.x0 - 6.0,
        l.judge_y,
        l.x0 + l.field_w + 6.0,
        l.judge_y,
        3.0,
        accent(),
    );
    for lane in 0..LANE_COUNT {
        let x = l.x0 + lane as f32 * l.lane_w;
        draw_rectangle(
            x + 2.0,
            l.judge_y + 8.0,
            l.lane_w - 4.0,
            26.0,
            if play.down[lane] {
                accent()
            } else {
                Color::new(0.14, 0.17, 0.26, 1.0)
            },
        );
        let label = LANE_LABELS[lane];
        draw_text(
            label,
            x + (l.lane_w - label.len() as f32 * 7.0) * 0.5,
            l.judge_y + 27.0,
            15.0,
            if play.down[lane] { bg() } else { dim() },
        );
    }

    // HUD.
    draw_text(&play.chart.title, 24.0, 26.0, 22.0, WHITE);
    draw_text(
        &format!(
            "{}  Lv.{}  BPM {:.1}  {} samples",
            play.chart.difficulty.label(),
            play.chart.level,
            play.chart.base_bpm,
            play.chart.auto.len()
        ),
        24.0,
        46.0,
        15.0,
        dim(),
    );
    let score_text = format!("SCORE {:>9}", play.score.score);
    draw_text(&score_text, screen_width() - 230.0, 26.0, 20.0, WHITE);
    let acc_text = format!("ACC {:.2}%", play.score.accuracy() * 100.0);
    draw_text(&acc_text, screen_width() - 230.0, 46.0, 16.0, dim());

    if let Some(j) = play.last_judge {
        if now - play.last_judge_ms < 420.0 {
            center(j.label(), l.judge_y - 96.0, 32.0, judge_color(j));
        }
    }
    if play.score.combo >= 3 {
        center(
            &format!("{} COMBO", play.score.combo),
            l.judge_y - 148.0,
            26.0,
            Color::new(1.0, 0.9, 0.55, 1.0),
        );
    }

    // Lead-in countdown / progress / settings.
    if now < crate::chart::LEAD_IN_MS {
        let n = ((crate::chart::LEAD_IN_MS - now) / 500.0).ceil() as i32;
        center(&format!("READY {}", n.max(1)), l.judge_y - 210.0, 34.0, accent());
    }
    let prog = (now / play.chart.duration_ms).clamp(0.0, 1.0);
    draw_rectangle(24.0, screen_height() - 20.0, screen_width() - 48.0, 5.0, Color::new(0.16, 0.19, 0.28, 1.0));
    draw_rectangle(24.0, screen_height() - 20.0, (screen_width() - 48.0) * (prog as f32), 5.0, accent());
    draw_text(
        &format!("offset {:+.0}ms   speed x{:.1}   P/Esc pause", play.offset_ms, play.scroll_speed),
        24.0,
        screen_height() - 30.0,
        13.0,
        dim(),
    );

    // Warnings (missing OJM etc.) stay visible but unobtrusive.
    if let Some(w) = &play.warning {
        draw_text(w, 24.0, 66.0, 14.0, Color::new(1.0, 0.62, 0.35, 1.0));
    }

    if play.paused {
        draw_rectangle(0.0, 0.0, screen_width(), screen_height(), Color::new(0.0, 0.0, 0.0, 0.72));
        center("PAUSED", screen_height() * 0.45, 42.0, WHITE);
        center("P / Esc resume     Enter back to song list", screen_height() * 0.45 + 40.0, 18.0, dim());
    }
}

fn draw_results(r: &crate::game::ResultState) {
    clear_background(bg());
    let h = screen_height();
    center("RESULTS", 80.0, 46.0, accent());
    center(&r.title, 124.0, 26.0, WHITE);
    center(
        &format!("{}   Lv.{}", r.difficulty.label(), r.level),
        152.0,
        18.0,
        dim(),
    );

    center(&format!("{:>9}", r.score), 224.0, 48.0, WHITE);
    center(
        &format!("ACC {:.2}%    MAX COMBO {}    / {} points", r.accuracy * 100.0, r.max_combo, r.total_points),
        262.0,
        20.0,
        accent(),
    );

    let labels = ["PERFECT", "GREAT", "GOOD", "BAD", "MISS"];
    let mut y = 320.0;
    for (i, label) in labels.iter().enumerate() {
        let j = match i {
            0 => Judgement::Perfect,
            1 => Judgement::Great,
            2 => Judgement::Good,
            3 => Judgement::Bad,
            _ => Judgement::Miss,
        };
        let text = format!("{:<8} {:>5}", label, r.counts[i]);
        center(&text, y, 19.0, judge_color(j));
        y += 28.0;
    }
    center("Enter / Esc  back to song list", h - 46.0, 17.0, dim());
}

pub fn draw(app: &App) {
    match &app.screen {
        Screen::Select => draw_select(app),
        Screen::Playing(p) => draw_play(p),
        Screen::Results(r) => draw_results(r),
    }
}
