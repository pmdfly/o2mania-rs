//! Scene builder. Produces `Draw` commands from the game state; it no longer
//! knows anything about windowing or a GPU API. `gfx.rs` consumes these with
//! wgpu. All colours and tunable sizes come from `Skin`.

use crate::chart::{NoteKind, LANE_COUNT};
use crate::color::Color;
use crate::draw::{Draw, Frame, Viewport};
use crate::game::{App, NoteState, Play, Screen, LANE_LABELS};
use crate::judge::Judgement;
use crate::skin::Skin;

fn rect(out: &mut Frame, x: f32, y: f32, w: f32, h: f32, color: Color) {
    out.push(Draw::Rect { x, y, w, h, color });
}

fn line(out: &mut Frame, x1: f32, y1: f32, x2: f32, y2: f32, thickness: f32, color: Color) {
    out.push(Draw::Line { x1, y1, x2, y2, thickness, color });
}

fn label(out: &mut Frame, text: &str, x: f32, y: f32, size: f32, color: Color) {
    out.push(Draw::Text {
        text: text.to_string(),
        x,
        y,
        size,
        color,
    });
}

fn center(out: &mut Frame, text: &str, y: f32, size: f32, color: Color) {
    out.push(Draw::Center {
        text: text.to_string(),
        y,
        size,
        color,
    });
}

struct Layout {
    x0: f32,
    lane_w: f32,
    field_w: f32,
    judge_y: f32,
    top: f32,
}

fn layout(skin: &Skin, vp: Viewport) -> Layout {
    let lane_w = (vp.w * skin.lane_w_ratio).clamp(44.0, 92.0);
    let field_w = lane_w * LANE_COUNT as f32;
    Layout {
        x0: (vp.w - field_w) * 0.5,
        lane_w,
        field_w,
        judge_y: vp.h - skin.judge_y_offset,
        top: 62.0,
    }
}

fn draw_select(out: &mut Frame, app: &App, skin: &Skin, vp: Viewport) {
    out.push(Draw::Clear(skin.bg));
    let w = vp.w;
    let h = vp.h;

    label(out, "O2MANIA-RS", 28.0, 52.0, 38.0, skin.accent);
    label(out, "O2Jam / O2Mania 7-key  -  Rust rebuild", 30.0, 78.0, 17.0, skin.dim);
    line(out, 28.0, 90.0, w - 28.0, 90.0, 1.0, skin.divider);

    if app.songs.is_empty() {
        label(out, "No .ojn charts found.", 30.0, 140.0, 22.0, skin.text);
        label(out, "Put your OJN/OJM pair into assets/songs, or pass:", 30.0, 172.0, 18.0, skin.dim);
        label(out, "cargo run --release -- --songs D:\\O2Jam\\Music", 30.0, 200.0, 18.0, skin.accent);
        label(out, "A playable demo song is bundled in assets/songs/rustymania.", 30.0, 236.0, 17.0, skin.dim);
        label(
            out,
            &format!("Song folder: {}", app.config.songs_dir.display()),
            30.0,
            264.0,
            14.0,
            skin.dim,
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
            rect(out, 20.0, y - 19.0, w - 40.0, 28.0, skin.select_hi);
        }
        let marker = if selected { ">" } else { " " };
        let line_text = format!(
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
        label(out, &line_text, 26.0, y, 17.0, if selected { skin.text } else { skin.dim });
        y += 30.0;
    }

    line(out, 28.0, h - 92.0, w - 28.0, h - 92.0, 1.0, skin.divider);
    let d = app.select.difficulty;
    let hint = if app.config.difficulty_locked {
        format!("Difficulty {} (locked by --difficulty)", d.label())
    } else {
        format!("Difficulty  < {} >   (Left / Right)", d.label())
    };
    label(out, &hint, 28.0, h - 64.0, 19.0, skin.accent);
    label(out, "Up/Down select    Enter start    S D F SPACE J K L play    P pause", 28.0, h - 38.0, 16.0, skin.dim);
    if let Some(err) = &app.select.error {
        center(out, err, h - 118.0, 17.0, skin.error);
    }
    if app.audio.is_silent() {
        label(out, "[silenced: no audio device]", w - 230.0, 52.0, 14.0, skin.dim);
    }
}

fn draw_play(out: &mut Frame, play: &Play, skin: &Skin, vp: Viewport) {
    out.push(Draw::Clear(skin.bg));
    if skin.show_bga && play.bga.is_some() {
        out.push(Draw::Bga { alpha: skin.bga_alpha });
    }
    let l = layout(skin, vp);
    let now = play.now_ms;
    let approach_ms = 950.0 / play.scroll_speed.max(0.1);
    let px_per_ms = (l.judge_y - l.top) / approach_ms;
    let note_h = skin.note_height;

    rect(out, l.x0, l.top, l.field_w, l.judge_y - l.top, skin.field);

    // Lane backgrounds and key-press highlights.
    for lane in 0..LANE_COUNT {
        let x = l.x0 + lane as f32 * l.lane_w;
        if play.down[lane] {
            rect(out, x, l.top, l.lane_w, l.judge_y - l.top, skin.lane_down);
        }
        if lane > 0 {
            line(out, x, l.top, x, l.judge_y, 1.0, skin.divider);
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
                    skin.grid_strong
                } else {
                    skin.grid_weak
                };
                line(out, l.x0, y, l.x0 + l.field_w, y, 1.0, c);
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
        let c = skin.lane_color(pn.note.lane);
        match pn.note.kind {
            NoteKind::Hold { .. } => {
                let top = head_y.min(tail_y).max(l.top);
                let bottom = head_y.max(tail_y).min(l.judge_y);
                if bottom > top {
                    rect(out, x + w * 0.22, top, w * 0.56, bottom - top, c.with_alpha(0.4));
                }
                if head_y >= l.top && head_y <= l.judge_y + 20.0 {
                    rect(out, x, head_y - note_h * 0.5, w, note_h, c);
                }
                if tail_y >= l.top && tail_y <= l.judge_y + 20.0 {
                    rect(out, x, tail_y - note_h * 0.4, w, note_h * 0.8, c);
                }
            }
            NoteKind::Tap => {
                if head_y >= l.top && head_y <= l.judge_y + 20.0 {
                    rect(out, x, head_y - note_h * 0.5, w, note_h, c);
                    rect(out, x, head_y - note_h * 0.5, w, 3.0, skin.note_glint);
                }
            }
        }
    }

    // Judgement line + key caps.
    line(out, l.x0 - 6.0, l.judge_y, l.x0 + l.field_w + 6.0, l.judge_y, 3.0, skin.accent);
    for lane in 0..LANE_COUNT {
        let x = l.x0 + lane as f32 * l.lane_w;
        rect(
            out,
            x + 2.0,
            l.judge_y + 8.0,
            l.lane_w - 4.0,
            26.0,
            if play.down[lane] { skin.accent } else { skin.key_cap },
        );
        let text = LANE_LABELS[lane];
        label(
            out,
            text,
            x + (l.lane_w - text.len() as f32 * 7.0) * 0.5,
            l.judge_y + 27.0,
            15.0,
            if play.down[lane] { skin.bg } else { skin.dim },
        );
    }

    // HUD.
    label(out, &play.chart.title, 24.0, 26.0, 22.0, skin.text);
    label(
        out,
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
        skin.dim,
    );
    label(out, &format!("SCORE {:>9}", play.score.score), vp.w - 230.0, 26.0, 20.0, skin.text);
    label(out, &format!("ACC {:.2}%", play.score.accuracy() * 100.0), vp.w - 230.0, 46.0, 16.0, skin.dim);

    if let Some(j) = play.last_judge {
        if now - play.last_judge_ms < 420.0 {
            center(out, j.label(), l.judge_y - 96.0, 32.0, skin.judge_color(j));
        }
    }
    if play.score.combo >= 3 {
        center(out, &format!("{} COMBO", play.score.combo), l.judge_y - 148.0, 26.0, skin.combo);
    }

    // Lead-in countdown / progress / settings.
    if now < crate::chart::LEAD_IN_MS {
        let n = ((crate::chart::LEAD_IN_MS - now) / 500.0).ceil() as i32;
        center(out, &format!("READY {}", n.max(1)), l.judge_y - 210.0, 34.0, skin.accent);
    }
    let prog = (now / play.chart.duration_ms).clamp(0.0, 1.0);
    rect(out, 24.0, vp.h - 20.0, vp.w - 48.0, 5.0, skin.progress_track);
    rect(out, 24.0, vp.h - 20.0, (vp.w - 48.0) * (prog as f32), 5.0, skin.accent);
    label(
        out,
        &format!(
            "offset {:+.0}ms   speed x{:.1}   P/Esc pause{}",
            play.offset_ms,
            play.scroll_speed,
            if play.autoplay { "   AUTOPLAY" } else { "" }
        ),
        24.0,
        vp.h - 30.0,
        13.0,
        skin.dim,
    );

    // Warnings (missing OJM etc.) stay visible but unobtrusive.
    if let Some(w) = &play.warning {
        label(out, w, 24.0, 66.0, 14.0, skin.warn);
    }

    if play.paused {
        rect(out, 0.0, 0.0, vp.w, vp.h, skin.pause_overlay);
        center(out, "PAUSED", vp.h * 0.45, 42.0, skin.text);
        center(out, "P / Esc resume     Enter back to song list", vp.h * 0.45 + 40.0, 18.0, skin.dim);
    }
}

fn draw_results(out: &mut Frame, r: &crate::game::ResultState, skin: &Skin, vp: Viewport) {
    out.push(Draw::Clear(skin.bg));
    center(out, "RESULTS", 80.0, 46.0, skin.accent);
    center(out, &r.title, 124.0, 26.0, skin.text);
    center(out, &format!("{}   Lv.{}", r.difficulty.label(), r.level), 152.0, 18.0, skin.dim);

    center(out, &format!("{:>9}", r.score), 224.0, 48.0, skin.text);
    center(
        out,
        &format!("ACC {:.2}%    MAX COMBO {}    / {} points", r.accuracy * 100.0, r.max_combo, r.total_points),
        262.0,
        20.0,
        skin.accent,
    );

    let labels = ["PERFECT", "GREAT", "GOOD", "BAD", "MISS"];
    let mut y = 320.0;
    for (i, text_label) in labels.iter().enumerate() {
        let j = match i {
            0 => Judgement::Perfect,
            1 => Judgement::Great,
            2 => Judgement::Good,
            3 => Judgement::Bad,
            _ => Judgement::Miss,
        };
        center(out, &format!("{:<8} {:>5}", text_label, r.counts[i]), y, 19.0, skin.judge_color(j));
        y += 28.0;
    }
    center(out, "Enter / Esc  back to song list", vp.h - 46.0, 17.0, skin.dim);
}

pub fn build(app: &App, vp: Viewport) -> Frame {
    let mut out = Frame::new();
    let skin = &app.skin;
    match &app.screen {
        Screen::Select => draw_select(&mut out, app, skin, vp),
        Screen::Playing(p) => draw_play(&mut out, p, skin, vp),
        Screen::Results(r) => draw_results(&mut out, r, skin, vp),
    }
    out
}
