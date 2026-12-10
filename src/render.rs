//! Scene builder. Produces `Draw` commands AND the mouse hit regions from the
//! same layout, so the two can never drift apart. It knows nothing about
//! windowing or the GPU API; `gfx.rs` consumes the draws, `game.rs` the hits.

use crate::chart::{NoteKind, LANE_COUNT};
use crate::color::Color;
use crate::draw::{Action, CoverState, Draw, Frame, Hit, Scene, Viewport};
use crate::game::{visible, App, NoteState, Play, Screen, LANE_LABELS};
use crate::judge::Judgement;
use crate::library::BrowseItem;
use crate::settings::{MAX_SPEED, MIN_SPEED};
use crate::skin::Skin;

type Hits = Vec<Hit>;
type Mouse = (f32, f32);

fn rect(out: &mut Frame, x: f32, y: f32, w: f32, h: f32, color: Color) {
    out.push(Draw::Rect { x, y, w, h, color });
}

fn line(out: &mut Frame, x1: f32, y1: f32, x2: f32, y2: f32, thickness: f32, color: Color) {
    out.push(Draw::Line { x1, y1, x2, y2, thickness, color });
}

fn label(out: &mut Frame, text: &str, x: f32, y: f32, size: f32, color: Color) {
    out.push(Draw::Text { text: text.to_string(), x, y, size, color });
}

fn center(out: &mut Frame, text: &str, y: f32, size: f32, color: Color) {
    out.push(Draw::Center { text: text.to_string(), y, size, color });
}

fn hovered(r: [f32; 4], mouse: Mouse) -> bool {
    mouse.0 >= r[0] && mouse.0 <= r[0] + r[2] && mouse.1 >= r[1] && mouse.1 <= r[1] + r[3]
}

/// A clickable button. The hit region is pushed here, at the exact rectangle
/// that was drawn.
fn button(
    out: &mut Frame,
    hits: &mut Hits,
    text: &str,
    r: [f32; 4],
    action: Action,
    skin: &Skin,
    mouse: Mouse,
) {
    let over = hovered(r, mouse);
    rect(out, r[0], r[1], r[2], r[3], if over { skin.select_hi } else { skin.field });
    label(
        out,
        text,
        r[0] + 10.0,
        r[1] + r[3] - 10.0,
        16.0,
        if over { skin.text } else { skin.dim },
    );
    hits.push(Hit { rect: r, action });
}

/// A click-to-set slider. The bar is drawn once, but the hit region is split
/// into 20 segments so a click can carry how far across the track it landed --
/// no drag state machine needed.
fn track(
    out: &mut Frame,
    hits: &mut Hits,
    r: [f32; 4],
    frac: f32,
    mk: fn(u16) -> Action,
    skin: &Skin,
) {
    rect(out, r[0], r[1], r[2], r[3], skin.progress_track);
    rect(out, r[0], r[1], r[2] * frac.clamp(0.0, 1.0), r[3], skin.accent);
    const SEG: usize = 20;
    let sw = r[2] / SEG as f32;
    for i in 0..SEG {
        hits.push(Hit {
            rect: [r[0] + i as f32 * sw, r[1], sw, r[3]],
            // Divide by SEG-1 so the last segment reaches the full 1000
            // (i.e. +500 ms / 100% volume), not 950.
            action: mk((i * 1000 / (SEG - 1)) as u16),
        });
    }
}

fn off_track(v: u16) -> Action {
    Action::OffsetTrack(v)
}
fn vol_track(v: u16) -> Action {
    Action::VolumeTrack(v)
}

/// A modal panel must swallow clicks that land on its background; otherwise
/// they fall through to the list buttons drawn underneath.
fn backdrop(hits: &mut Hits, vp: Viewport) {
    hits.push(Hit { rect: [0.0, 0.0, vp.w, vp.h], action: Action::Noop });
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

fn draw_select(
    out: &mut Frame,
    hits: &mut Hits,
    app: &App,
    skin: &Skin,
    vp: Viewport,
    mouse: Mouse,
) {
    out.push(Draw::Clear(skin.bg));
    let w = vp.w;
    let h = vp.h;

    label(out, "O2MANIA-RS", 28.0, 52.0, 38.0, skin.accent);
    label(out, "O2Jam / O2Mania 7-key  -  Rust rebuild", 30.0, 78.0, 17.0, skin.dim);
    let lib_line = app
        .libraries
        .iter()
        .filter(|l| l.enabled)
        .map(|l| {
            let n = app.songs.iter().filter(|s| s.path.starts_with(&l.path)).count();
            format!("{} ({})", l.name, n)
        })
        .collect::<Vec<_>>()
        .join("  |  ");
    label(out, &format!("LIBRARIES: {:.48}", lib_line), w * 0.46, 78.0, 14.0, skin.accent);
    line(out, 28.0, 90.0, w - 28.0, 90.0, 1.0, skin.divider);

    // Control bar: difficulty, scroll speed, then the page / play buttons.
    let by = 98.0;
    let bh = 36.0;
    button(out, hits, "<", [28.0, by, 36.0, bh], Action::PrevDifficulty, skin, mouse);
    label(out, app.select.difficulty.label(), 76.0, by + 25.0, 18.0, skin.text);
    button(out, hits, ">", [168.0, by, 36.0, bh], Action::NextDifficulty, skin, mouse);

    button(out, hits, "-", [222.0, by, 36.0, bh], Action::SpeedDown, skin, mouse);
    label(
        out,
        &format!("x{:.2}", app.config.scroll_speed),
        266.0,
        by + 25.0,
        18.0,
        skin.text,
    );
    button(out, hits, "+", [336.0, by, 36.0, bh], Action::SpeedUp, skin, mouse);
    button(
        out,
        hits,
        "Custom",
        [380.0, by, 88.0, bh],
        Action::SpeedCustom,
        skin,
        mouse,
    );

    let right = [
        ("Libraries", Action::OpenLibraries, 116.0),
        ("Settings", Action::OpenSettings, 106.0),
        ("PLAY", Action::PlaySong(usize::MAX), 80.0),
        ("AUTO", Action::AutoPlay(usize::MAX), 80.0),
    ];
    let mut x = w - 28.0 - right.iter().map(|r| r.2 + 8.0).sum::<f32>();
    for (text, action, bw) in right {
        button(out, hits, text, [x, by, bw, bh], action, skin, mouse);
        x += bw + 8.0;
    }

    // Filter bar: difficulty CHECKBOXES, level range, library, cover size.
    let f = &app.filter;
    let fy = 140.0;
    let fh = 34.0;
    for (i, name) in ["E", "N", "H"].iter().enumerate() {
        let on = f.difficulties[i];
        let text = format!("[{}] {}", if on { "x" } else { " " }, name);
        button(
            out,
            hits,
            &text,
            [28.0 + i as f32 * 62.0, fy, 58.0, fh],
            Action::ToggleDifficulty(i as u8),
            skin,
            mouse,
        );
    }
    label(out, "Level", 214.0, fy + 24.0, 15.0, skin.dim);
    button(out, hits, "-", [258.0, fy, 26.0, fh], Action::LevelMinDown, skin, mouse);
    label(out, &format!("{:02}", f.level_min), 288.0, fy + 24.0, 16.0, skin.text);
    button(out, hits, "+", [314.0, fy, 26.0, fh], Action::LevelMinUp, skin, mouse);
    label(out, "..", 346.0, fy + 24.0, 15.0, skin.dim);
    button(out, hits, "-", [368.0, fy, 26.0, fh], Action::LevelMaxDown, skin, mouse);
    let max_text = if f.level_max >= 99 {
        "Any".to_string()
    } else {
        format!("{:02}", f.level_max)
    };
    label(out, &max_text, 398.0, fy + 24.0, 16.0, skin.text);
    button(out, hits, "+", [424.0, fy, 26.0, fh], Action::LevelMaxUp, skin, mouse);

    let lib_text = format!(
        "Lib: {:.12}",
        f.library
            .and_then(|i| app.libraries.get(i))
            .map(|l| l.name.as_str())
            .unwrap_or("All")
    );
    button(
        out,
        hits,
        &lib_text,
        [460.0, fy, 150.0, fh],
        Action::FilterLibrary,
        skin,
        mouse,
    );
    button(
        out,
        hits,
        &format!("Cover: {:.0}", app.cover_size.px()),
        [618.0, fy, 108.0, fh],
        Action::CycleCoverSize,
        skin,
        mouse,
    );

    // Search bar: text field, match mode, and the three list-wide actions.
    let sy = 182.0;
    let sh = 34.0;
    label(out, "Search", 28.0, sy + 24.0, 16.0, skin.dim);
    let box_r = [96.0, sy, 340.0, sh];
    rect(
        out,
        box_r[0],
        box_r[1],
        box_r[2],
        box_r[3],
        if f.focused { skin.select_hi } else { skin.field },
    );
    let shown = if f.search.is_empty() {
        "(click to type)".to_string()
    } else {
        f.search.clone()
    };
    label(
        out,
        &format!("{}{}", shown, if f.focused { "_" } else { "" }),
        box_r[0] + 10.0,
        sy + 24.0,
        17.0,
        if f.focused { skin.text } else { skin.dim },
    );
    hits.push(Hit { rect: box_r, action: Action::FocusSearch });
    let mode_text = format!("Match: {}", f.mode.label());
    button(
        out,
        hits,
        &mode_text,
        [444.0, sy, 120.0, sh],
        Action::SearchMode,
        skin,
        mouse,
    );
    button(out, hits, "All", [572.0, sy, 64.0, sh], Action::SelectAllVisible, skin, mouse);
    button(out, hits, "None", [644.0, sy, 64.0, sh], Action::ClearSelection, skin, mouse);
    button(out, hits, "Reset", [716.0, sy, 72.0, sh], Action::ClearFilters, skin, mouse);

    let vis = visible(app);

    if app.songs.is_empty() {
        label(out, "No .ojn charts found.", 30.0, 270.0, 22.0, skin.text);
        label(out, "Click [Libraries] to add a song folder.", 30.0, 300.0, 18.0, skin.accent);
        label(out, "A playable demo song is bundled in assets/songs/rustymania.", 30.0, 328.0, 17.0, skin.dim);
        label(
            out,
            &format!("Default folder: {}", app.config.songs_dir.display()),
            30.0,
            356.0,
            14.0,
            skin.dim,
        );
    } else if vis.is_empty() {
        label(out, "No songs match the current filters.", 30.0, 280.0, 22.0, skin.text);
        label(out, "Click [Clear] above, or change the difficulty / level / library / search.", 30.0, 310.0, 17.0, skin.dim);
    } else {
        let size = app.cover_size.px();
        let row_h = app.cover_size.row_h();
        let lines = app.cover_size.lines();
        let max_rows = ((h - 236.0 - 110.0) / row_h).max(2.0) as usize;
        let pos = vis.iter().position(|&i| i == app.select.cursor).unwrap_or(0);
        let start = pos.saturating_sub(max_rows / 2).min(vis.len().saturating_sub(max_rows));
        let mut y = 236.0;
        for &k in vis.iter().skip(start).take(max_rows) {
            let song = &app.songs[k];
            let checked = app.selected.contains(&k);
            let focused = k == app.select.cursor;
            let row = [20.0, y, w - 40.0, row_h];
            if checked || focused || hovered(row, mouse) {
                rect(out, row[0], row[1], row[2], row[3], skin.select_hi);
            }
            if focused {
                // A thin accent bar marks the keyboard focus independently of
                // the checkbox, so both states stay readable at a glance.
                rect(out, row[0], row[1], 3.0, row[3], skin.accent);
            }

            // Cover. Missing / not-yet-decoded covers get a placeholder square
            // so rows keep a stable height while scrolling.
            let cx = 28.0;
            let cy = y + 4.0;
            match app.covers.get(k) {
                Some(CoverState::Ready(_)) => out.push(Draw::Cover { song: k, x: cx, y: cy, size }),
                Some(CoverState::Missing) => {
                    rect(out, cx, cy, size, size, skin.key_cap);
                    if size >= 80.0 {
                        label(out, "no cover", cx + 8.0, cy + size * 0.5, 13.0, skin.dim);
                    }
                }
                _ => rect(out, cx, cy, size, size, skin.field),
            }

            let tx = cx + size + 14.0;
            let mark = if checked { "[x]" } else { "[ ]" };
            let no_ojm = if song.ojm_path.is_file() { "" } else { "  [no OJM]" };
            let levels = format!(
                "E{:02} N{:02} H{:02}",
                song.levels[0], song.levels[1], song.levels[2]
            );
            let color = if checked || focused { skin.text } else { skin.dim };
            match lines {
                1 => label(
                    out,
                    &format!(
                        "{} [{:6.6}] {:30.30}  {:14.14}  BPM {:5.1}  {}{}",
                        mark, song.library, song.title, song.artist, song.bpm, levels, no_ojm
                    ),
                    tx,
                    y + size * 0.5 + 6.0,
                    17.0,
                    color,
                ),
                2 => {
                    label(
                        out,
                        &format!("{} {}", mark, song.title),
                        tx,
                        y + 34.0,
                        20.0,
                        color,
                    );
                    label(
                        out,
                        &format!(
                            "{}  ·  {}  ·  BPM {:5.1}  ·  {}{}",
                            song.library, song.artist, song.bpm, levels, no_ojm
                        ),
                        tx,
                        y + 64.0,
                        15.0,
                        if checked { skin.text } else { skin.dim },
                    );
                }
                _ => {
                    label(
                        out,
                        &format!("{} {}", mark, song.title),
                        tx,
                        y + 44.0,
                        24.0,
                        color,
                    );
                    label(
                        out,
                        &format!("{}   /   {}   /   {}", song.artist, song.noter, song.genre),
                        tx,
                        y + 92.0,
                        17.0,
                        if checked { skin.text } else { skin.dim },
                    );
                    label(
                        out,
                        &format!(
                            "[{}]  BPM {:5.1}  ·  {}{}",
                            song.library, song.bpm, levels, no_ojm
                        ),
                        tx,
                        y + 132.0,
                        15.0,
                        skin.dim,
                    );
                }
            }

            // One hit region per row: clicking toggles its checkbox.
            hits.push(Hit { rect: row, action: Action::ToggleSong(k) });
            y += row_h;
        }
    }

    line(out, 28.0, h - 92.0, w - 28.0, h - 92.0, 1.0, skin.divider);
    label(
        out,
        &format!(
            "{} / {} songs   {} checked   Cover {:.0}px ({} lines)   Speed {:.2}x   offset {:+.0}ms   volume {:.0}%",
            vis.len(),
            app.songs.len(),
            app.selected.len(),
            app.cover_size.px(),
            app.cover_size.lines(),
            app.config.scroll_speed,
            app.config.offset_ms,
            app.config.master_volume * 100.0
        ),
        28.0,
        h - 64.0,
        16.0,
        skin.dim,
    );
    label(
        out,
        "Click rows to check songs · All/None select · PLAY/AUTO play checked songs in order (or focused song) · double-click plays one · Tab libraries",
        28.0,
        h - 38.0,
        14.0,
        skin.dim,
    );
    if let Some(err) = &app.select.error {
        center(out, err, h - 118.0, 17.0, skin.error);
    }
    if let Some(err) = &app.notice {
        center(out, err, h - 142.0, 16.0, skin.warn);
    }
    if app.audio.is_silent() {
        label(out, "[silenced: no audio device]", w - 230.0, 52.0, 14.0, skin.dim);
    }

    // Custom speed entry is modal, so its buttons sit above a click-swallowing
    // backdrop.
    if let Some(text) = &app.speed_edit {
        backdrop(hits, vp);
        let pw = 520.0f32;
        let px = (vp.w - pw) * 0.5;
        rect(out, px - 20.0, vp.h * 0.32, pw + 40.0, 190.0, skin.key_cap);
        label(out, "CUSTOM SCROLL SPEED", px, vp.h * 0.32 + 36.0, 22.0, skin.accent);
        label(
            out,
            &format!("Range {:.1}x - {:.1}x. Decimals are allowed (e.g. 3.25).", MIN_SPEED, MAX_SPEED),
            px,
            vp.h * 0.32 + 62.0,
            15.0,
            skin.dim,
        );
        rect(out, px, vp.h * 0.32 + 74.0, pw, 40.0, skin.select_hi);
        label(out, &format!("{}_", text), px + 12.0, vp.h * 0.32 + 102.0, 24.0, skin.text);
        button(
            out,
            hits,
            "OK",
            [px, vp.h * 0.32 + 128.0, 120.0, 38.0],
            Action::SpeedEditConfirm,
            skin,
            mouse,
        );
        button(
            out,
            hits,
            "Cancel",
            [px + 132.0, vp.h * 0.32 + 128.0, 120.0, 38.0],
            Action::SpeedEditCancel,
            skin,
            mouse,
        );
    }
}

fn draw_libraries(
    out: &mut Frame,
    hits: &mut Hits,
    app: &App,
    skin: &Skin,
    vp: Viewport,
    mouse: Mouse,
) {
    out.push(Draw::Clear(skin.bg));
    let w = vp.w;
    let h = vp.h;
    let ui = &app.lib_ui;

    label(out, "SONG LIBRARIES", 28.0, 52.0, 38.0, skin.accent);
    label(out, "Each library is a folder scanned recursively for .ojn / .ojm pairs.", 30.0, 78.0, 17.0, skin.dim);
    line(out, 28.0, 90.0, w - 28.0, 90.0, 1.0, skin.divider);
    button(out, hits, "< Back", [w - 140.0, 98.0, 112.0, 36.0], Action::ClosePanel, skin, mouse);

    if let Some((_, text)) = &ui.rename {
        backdrop(hits, vp);
        let px = 40.0;
        let pw = w - 80.0;
        rect(out, px - 12.0, 128.0, pw + 24.0, 190.0, skin.key_cap);
        label(out, "Name this library:", px, 168.0, 22.0, skin.text);
        rect(out, px, 182.0, pw, 42.0, skin.select_hi);
        label(out, &format!("{}_", text), px + 12.0, 210.0, 24.0, skin.accent);
        label(out, "Leave it empty to fall back to the folder name.", px, 252.0, 16.0, skin.dim);
        button(out, hits, "OK", [px, 268.0, 120.0, 38.0], Action::RenameConfirm, skin, mouse);
        button(
            out,
            hits,
            "Cancel",
            [px + 132.0, 268.0, 120.0, 38.0],
            Action::RenameCancel,
            skin,
            mouse,
        );
    } else if let Some(b) = &ui.browse {
        label(out, &format!("ADD FOLDER  -  {}", b.dir.display()), 30.0, 122.0, 19.0, skin.accent);
        button(out, hits, ".. Up", [30.0, 134.0, 92.0, 34.0], Action::BrowseUp, skin, mouse);
        button(
            out,
            hits,
            "Add THIS folder",
            [130.0, 134.0, 170.0, 34.0],
            Action::BrowseAdd,
            skin,
            mouse,
        );
        button(
            out,
            hits,
            "Cancel",
            [308.0, 134.0, 100.0, 34.0],
            Action::ClosePanel,
            skin,
            mouse,
        );
        let max_rows = ((h - 260.0) / 28.0).max(3.0) as usize;
        let start = b
            .cursor
            .saturating_sub(max_rows / 2)
            .min(b.items.len().saturating_sub(max_rows));
        let mut y = 202.0;
        for (k, item) in b.items.iter().enumerate().skip(start).take(max_rows) {
            let row = [20.0, y - 20.0, w - 40.0, 26.0];
            if k == b.cursor || hovered(row, mouse) {
                rect(out, row[0], row[1], row[2], row[3], skin.select_hi);
            }
            let text = match item {
                BrowseItem::Parent => "..   (go up)".to_string(),
                BrowseItem::Dir(p) => format!(
                    "[+]  {}",
                    p.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| p.to_string_lossy().into_owned())
                ),
            };
            label(out, &text, 26.0, y, 17.0, if k == b.cursor { skin.text } else { skin.dim });
            hits.push(Hit { rect: row, action: Action::BrowseSelect(k) });
            y += 28.0;
        }
        label(out, "Click a folder to open it.  Wheel scrolls.  Right click back.", 28.0, h - 46.0, 16.0, skin.dim);
    } else {
        button(
            out,
            hits,
            "+ Add folder",
            [30.0, 134.0, 150.0, 36.0],
            Action::AddLibrary,
            skin,
            mouse,
        );
        let max_rows = ((h - 290.0) / 54.0).max(2.0) as usize;
        let start = ui
            .cursor
            .saturating_sub(max_rows / 2)
            .min(app.libraries.len().saturating_sub(max_rows));
        let mut y = 206.0;
        if app.libraries.is_empty() {
            label(out, "No libraries yet. Click [+ Add folder].", 30.0, y, 20.0, skin.text);
        }
        for (k, l) in app.libraries.iter().enumerate().skip(start).take(max_rows) {
            let row = [20.0, y - 22.0, w - 40.0, 50.0];
            if k == ui.cursor || hovered(row, mouse) {
                rect(out, row[0], row[1], row[2], row[3], skin.select_hi);
            }
            let count = app.songs.iter().filter(|s| s.path.starts_with(&l.path)).count();
            label(
                out,
                &format!(
                    "{} {}    [{}]    {} songs",
                    if k == ui.cursor { ">" } else { " " },
                    l.name,
                    if l.enabled { "ON" } else { "OFF" },
                    count
                ),
                26.0,
                y,
                20.0,
                if k == ui.cursor { skin.text } else { skin.dim },
            );
            label(out, &format!("    {}", l.path.display()), 26.0, y + 23.0, 15.0, skin.dim);
            // Row selects; the three buttons on the right are pushed after it
            // so hit_at (which searches backwards) finds them first.
            hits.push(Hit { rect: [20.0, row[1], w - 400.0, 50.0], action: Action::SelectLibrary(k) });
            let bw = 108.0;
            let bx = w - 28.0 - 3.0 * (bw + 8.0);
            button(
                out,
                hits,
                "Rename",
                [bx, row[1] + 8.0, bw, 34.0],
                Action::RenameLibrary(k),
                skin,
                mouse,
            );
            button(
                out,
                hits,
                if l.enabled { "Disable" } else { "Enable" },
                [bx + bw + 8.0, row[1] + 8.0, bw, 34.0],
                Action::ToggleLibrary(k),
                skin,
                mouse,
            );
            button(
                out,
                hits,
                "Remove",
                [bx + 2.0 * (bw + 8.0), row[1] + 8.0, bw, 34.0],
                Action::DeleteLibrary(k),
                skin,
                mouse,
            );
            y += 54.0;
        }
        label(out, "Click a library to select.  Wheel scrolls.  Right click back.", 28.0, h - 46.0, 16.0, skin.dim);
    }
    if let Some(err) = &ui.error {
        center(out, err, h - 78.0, 16.0, skin.error);
    }
}

fn draw_settings(
    out: &mut Frame,
    hits: &mut Hits,
    app: &App,
    skin: &Skin,
    vp: Viewport,
    mouse: Mouse,
) {
    out.push(Draw::Clear(skin.bg));
    let w = vp.w;
    let h = vp.h;
    label(out, "SETTINGS", 28.0, 52.0, 38.0, skin.accent);
    label(out, "Click the buttons or anywhere on a bar. Changes save immediately.", 30.0, 78.0, 17.0, skin.dim);
    line(out, 28.0, 90.0, w - 28.0, 90.0, 1.0, skin.divider);
    button(out, hits, "< Back", [w - 140.0, 98.0, 112.0, 36.0], Action::ClosePanel, skin, mouse);

    let bar_w = (w - 320.0).max(300.0);
    let x = 40.0;

    // Offset: -500 .. +500 ms.
    label(out, "AUDIO / VISUAL OFFSET", x, 178.0, 20.0, skin.text);
    label(out, &format!("{:+.0} ms", app.config.offset_ms), x, 208.0, 28.0, skin.accent);
    button(out, hits, "-10", [x + 180.0, 182.0, 70.0, 34.0], Action::OffsetDown, skin, mouse);
    button(out, hits, "+10", [x + 258.0, 182.0, 70.0, 34.0], Action::OffsetUp, skin, mouse);
    track(
        out,
        hits,
        [x, 232.0, bar_w, 18.0],
        ((app.config.offset_ms + 500.0) / 1000.0) as f32,
        off_track,
        skin,
    );
    label(out, "-500 ms", x, 272.0, 14.0, skin.dim);
    label(out, "+500 ms", x + bar_w - 60.0, 272.0, 14.0, skin.dim);
    label(
        out,
        "Increase it if you must hit EARLY to get PERFECT.",
        x,
        296.0,
        15.0,
        skin.dim,
    );

    // Volume: 0 .. 1.
    label(out, "MASTER VOLUME", x, 360.0, 20.0, skin.text);
    label(
        out,
        &format!("{:.0}%", app.config.master_volume * 100.0),
        x,
        390.0,
        28.0,
        skin.accent,
    );
    button(out, hits, "-", [x + 180.0, 364.0, 70.0, 34.0], Action::VolumeDown, skin, mouse);
    button(out, hits, "+", [x + 258.0, 364.0, 70.0, 34.0], Action::VolumeUp, skin, mouse);
    track(
        out,
        hits,
        [x, 414.0, bar_w, 18.0],
        app.config.master_volume,
        vol_track,
        skin,
    );
    label(out, "0%", x, 454.0, 14.0, skin.dim);
    label(out, "100%", x + bar_w - 40.0, 454.0, 14.0, skin.dim);

    label(
        out,
        &format!(
            "Scroll speed ({:.1}x - {:.1}x, step {:.1}) is set on the song select screen.",
            MIN_SPEED, MAX_SPEED, crate::settings::SPEED_STEP
        ),
        x,
        512.0,
        16.0,
        skin.dim,
    );
    label(out, &format!("Saved to {}", crate::settings::path().display()), x, h - 46.0, 14.0, skin.dim);
    if let Some(err) = &app.notice {
        center(out, err, h - 78.0, 16.0, skin.error);
    }
}

fn draw_play(
    out: &mut Frame,
    hits: &mut Hits,
    play: &Play,
    skin: &Skin,
    vp: Viewport,
    mouse: Mouse,
) {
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
    let set = if play.set_total > 1 {
        format!("   SET {}/{}", play.set_index, play.set_total)
    } else {
        String::new()
    };
    label(
        out,
        &format!(
            "offset {:+.0}ms   speed x{:.2}   P/Esc pause{}{}",
            play.offset_ms,
            play.scroll_speed,
            if play.autoplay { "   AUTOPLAY" } else { "   KEYSOUND" },
            set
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
        center(out, "P / Esc / right click resume     Enter back to song list", vp.h * 0.45 + 40.0, 18.0, skin.dim);
        let bw = 190.0;
        let y = vp.h * 0.45 + 70.0;
        button(
            out,
            hits,
            "Resume",
            [(vp.w - 2.0 * bw - 20.0) * 0.5, y, bw, 40.0],
            Action::Resume,
            skin,
            mouse,
        );
        button(
            out,
            hits,
            "Back to songs",
            [(vp.w - 2.0 * bw - 20.0) * 0.5 + bw + 20.0, y, bw, 40.0],
            Action::BackToSelect,
            skin,
            mouse,
        );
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
    center(out, "Enter / Esc / right click  back to song list", vp.h - 46.0, 17.0, skin.dim);
}

pub fn build(app: &App, vp: Viewport, mouse: Mouse) -> Scene {
    let mut draws = Frame::new();
    let mut hits = Vec::new();
    let skin = &app.skin;
    match &app.screen {
        Screen::Select => draw_select(&mut draws, &mut hits, app, skin, vp, mouse),
        Screen::Libraries => draw_libraries(&mut draws, &mut hits, app, skin, vp, mouse),
        Screen::Settings => draw_settings(&mut draws, &mut hits, app, skin, vp, mouse),
        Screen::Playing(p) => draw_play(&mut draws, &mut hits, p, skin, vp, mouse),
        Screen::Results(r) => draw_results(&mut draws, r, skin, vp),
    }
    Scene { draws, hits }
}
