//! Game state machine: song select -> play -> results.
//!
//! The clock is a monotonic `Instant` shared by visuals and audio triggers;
//! `--offset` shifts it as a whole, which is the usual way to calibrate a
//! rhythm game without a device-latency API.

use crate::audio::AudioEngine;
use crate::binary::set_text_encoding;
use crate::chart::{AutoSample, Chart, NoteKind, LANE_COUNT, LEAD_IN_MS};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::judge::{judge, JudgeWindows, Judgement, ScoreBoard};
use crate::ojm::{M30Mode, SampleBank};
use crate::ojn::{Difficulty, OjnFile};
use crate::draw::BgaImage;
use crate::skin::Skin;
use crate::songdb::{scan, SongEntry};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Windowing-neutral input snapshot. winit edge events are folded into this by
/// `main.rs`; the game state machine never sees a `VirtualKeyCode`.
#[derive(Debug, Clone, Default)]
pub struct Input {
    pub lane_down: [bool; LANE_COUNT],
    pub up: bool,
    pub down_key: bool,
    pub left: bool,
    pub right: bool,
    pub enter: bool,
    pub pause: bool,
    pub escape: bool,
}

/// The bundled ProggyClean-style bitmap fonts have no CJK glyphs, so any
/// Korean or Chinese title renders as a row of boxes. Prefer an OS font, then
/// fall back to the bundled CJK subset; fontdue rasterises it into the atlas.
pub fn load_cjk_font() -> Option<fontdue::Font> {
    let mut paths: Vec<PathBuf> = Vec::new();

    #[cfg(target_os = "windows")]
    {
        let windir = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let fonts = windir.join("Fonts");
        // TTF only: fontdue cannot reliably parse TTC collections.
        for name in [
            "malgun.ttf",
            "simhei.ttf",
            "msyh.ttf",
            "simkai.ttf",
            "simfang.ttf",
            "arialuni.ttf",
            "NotoSansCJK-Regular.ttf",
        ] {
            paths.push(fonts.join(name));
        }
    }
    #[cfg(not(target_os = "windows"))]
    for p in [
        "/usr/share/fonts/truetype/noto/NotoSansSC-Regular.ttf",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        "/System/Library/Fonts/PingFang.ttc",
    ] {
        paths.push(PathBuf::from(p));
    }

    // Bundled subset: always shipped next to the exe's assets folder.
    paths.push(PathBuf::from("assets/fonts/o2mania-cjk.ttf"));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            paths.push(dir.join("assets/fonts/o2mania-cjk.ttf"));
        }
    }

    for path in paths {
        let Ok(bytes) = std::fs::read(&path) else { continue };
        match fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()) {
            Ok(font) => {
                eprintln!("[font] CJK font: {}", path.display());
                return Some(font);
            }
            Err(e) => eprintln!("[font] {} rejected: {e:?}", path.display()),
        }
    }
    eprintln!("[font] no CJK font found; non-ASCII titles may show as boxes");
    None
}

pub const LANE_LABELS: [&str; LANE_COUNT] = ["S", "D", "F", "SPC", "J", "K", "L"];

/// Decode OJN cover/thumbnail bytes into raw RGBA for the wgpu atlas.
/// A bad/truncated image means "no backdrop", not a crash.
pub fn decode_bga(bytes: &[u8]) -> Option<Arc<BgaImage>> {
    if bytes.is_empty() {
        return None;
    }
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    Some(Arc::new(BgaImage {
        w: img.width(),
        h: img.height(),
        rgba: img.into_raw(),
    }))
}

#[derive(Debug, Clone)]
pub struct Clock {
    start: Instant,
    paused_at: Option<Instant>,
    paused_total: Duration,
    offset_ms: f64,
}

impl Clock {
    pub fn new(offset_ms: f64) -> Self {
        Self {
            start: Instant::now(),
            paused_at: None,
            paused_total: Duration::ZERO,
            offset_ms,
        }
    }

    pub fn now_ms(&self) -> f64 {
        let end = self.paused_at.unwrap_or_else(Instant::now);
        let elapsed = end
            .duration_since(self.start)
            .saturating_sub(self.paused_total);
        elapsed.as_secs_f64() * 1000.0 + self.offset_ms
    }

    pub fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }

    pub fn toggle(&mut self) {
        if let Some(t) = self.paused_at.take() {
            self.paused_total += t.elapsed();
        } else {
            self.paused_at = Some(Instant::now());
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteState {
    Pending,
    Holding,
    Done,
}

#[derive(Debug, Clone)]
pub struct PlayNote {
    pub note: crate::chart::Note,
    pub state: NoteState,
}

#[derive(Debug, Clone)]
pub struct SelectState {
    pub cursor: usize,
    pub difficulty: Difficulty,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResultState {
    pub title: String,
    pub difficulty: Difficulty,
    pub level: u16,
    pub score: u64,
    pub max_combo: u32,
    pub counts: [u32; 5],
    pub accuracy: f64,
    pub total_points: u32,
}

pub enum Screen {
    Select,
    Playing(Play),
    Results(ResultState),
}

pub struct App {
    pub config: Config,
    pub songs: Vec<SongEntry>,
    pub select: SelectState,
    pub screen: Screen,
    pub audio: AudioEngine,
    pub font: Option<fontdue::Font>,
    pub skin: Skin,
}

impl App {
    pub fn new(config: Config) -> Self {
        set_text_encoding(config.encoding);
        let font = load_cjk_font();
        let skin = Skin::load();
        let songs = scan(&config.songs_dir);
        let difficulty = config.difficulty;
        let audio = AudioEngine::new(config.master_volume);
        App {
            config,
            songs,
            select: SelectState { cursor: 0, difficulty, error: None },
            screen: Screen::Select,
            audio,
            font,
            skin,
        }
    }
}

pub struct Play {
    pub song: SongEntry,
    pub chart: Chart,
    pub clock: Clock,
    pub notes: Vec<PlayNote>,
    pub lane_index: [Vec<usize>; LANE_COUNT],
    pub lane_cursor: [usize; LANE_COUNT],
    pub auto_cursor: usize,
    pub holding: [Option<usize>; LANE_COUNT],
    pub down: [bool; LANE_COUNT],
    pub score: ScoreBoard,
    pub windows: JudgeWindows,
    pub last_judge: Option<Judgement>,
    pub last_judge_ms: f64,
    pub paused: bool,
    pub done: bool,
    pub abort: bool,
    pub warning: Option<String>,
    pub scroll_speed: f32,
    pub offset_ms: f64,
    pub now_ms: f64,
    pub bgm_ref: Option<u32>,
    /// Fire playable-lane keysounds on the timeline (--autoplay), so a
    /// keysounded chart can be listened to without pressing keys.
    pub autoplay: bool,
    /// One flag per note: has its keysound already been played this run?
    pub auto_fired: Vec<bool>,
    /// Monotonic index into the time-sorted notes for --autoplay firing.
    pub auto_note_cursor: usize,
    /// OJN cover decoded once at song start, uploaded into the wgpu atlas.
    pub bga: Option<Arc<BgaImage>>,
}

impl Play {
    pub fn new(
        song: SongEntry,
        difficulty: Difficulty,
        config: &Config,
        audio: &mut AudioEngine,
    ) -> Result<Self> {
        let ojn = OjnFile::load(&song.path)?;
        let mode = if config.m30_32_plain {
            M30Mode::Plain32
        } else {
            M30Mode::Auto
        };
        let mut warning = None;
        let mut bgm_ref = None;
        let mut available = std::collections::HashSet::new();
        match SampleBank::load_with(&song.ojm_path, mode) {
            Ok(bank) => {
                bgm_ref = bank.bgm_ref;
                available = bank.samples.keys().copied().collect();
                audio.load_bank(&bank, mode);
            }
            Err(e) => {
                warning = Some(format!("OJM unavailable ({}): {e}", song.ojm_path.display()));
                audio.clear_bank();
            }
        }
        let mut chart = Chart::build(&ojn, difficulty)?;

        // OJN cover is a full-size JPEG, thumbnail a small BMP. Decode once
        // here (inside the running window) and keep the GPU texture for the
        // whole song; a missing/broken image simply means no backdrop.
        let bga = decode_bga(&ojn.cover).or_else(|| decode_bga(&ojn.thumbnail));

        // A short whole-song Ogg must be looped to cover the full chart.
        if bgm_ref.is_some() {
            let one = audio.bgm_seconds();
            if one > 0.5 {
                let need_s = ((chart.duration_ms - LEAD_IN_MS) / 1000.0).max(1.0);
                audio.set_bgm_repeats((need_s / one).ceil().max(1.0) as u32);
            }
        }

        // O2Jam charts often reference keysound ids that are absent from the
        // paired OJM (sparse M30 directories). Report them instead of silently
        // dropping those notes' sound.
        let missing: Vec<u32> = chart
            .notes
            .iter()
            .map(|n| n.sample_ref)
            .filter(|r| !available.contains(r))
            .collect();
        if !missing.is_empty() {
            let mut uniq = missing.clone();
            uniq.sort_unstable();
            uniq.dedup();
            let note = format!(
                "{} playable refs missing from OJM ({} unique): {:?}",
                missing.len(),
                uniq.len(),
                &uniq[..uniq.len().min(6)]
            );
            eprintln!("[ojm] {note}");
            warning = Some(match warning {
                Some(w) => format!("{w} | {note}"),
                None => note,
            });
        }

        if let Some(r) = bgm_ref {
            // Trigger the whole-song Ogg on the chart's own timeline, so the
            // --offset calibration applies to the music exactly as it does to
            // the notes. A BGM-only OJM has no W-bank keysounds to recover.
            if !chart.auto.iter().any(|a| a.sample_ref == r) {
                chart.auto.push(AutoSample {
                    time_ms: LEAD_IN_MS,
                    sample_ref: r,
                    volume: 1.0,
                    pan: 0.0,
                });
                chart.auto.sort_by(|a, b| a.time_ms.partial_cmp(&b.time_ms).unwrap());
            }
            let note = "BGM-only OJM: no keysound samples in this file; hit sounds unavailable";
            warning = Some(match warning {
                Some(w) => format!("{w} | {note}"),
                None => note.to_string(),
            });
        }
        if chart.notes.is_empty() {
            return Err(Error::Parse("this difficulty contains no playable notes".into()));
        }

        let notes: Vec<PlayNote> = chart
            .notes
            .iter()
            .cloned()
            .map(|note| PlayNote { note, state: NoteState::Pending })
            .collect();
        let mut lane_index: [Vec<usize>; LANE_COUNT] = std::array::from_fn(|_| Vec::new());
        for (i, n) in notes.iter().enumerate() {
            if n.note.lane < LANE_COUNT {
                lane_index[n.note.lane].push(i);
            }
        }
        let mut score = ScoreBoard::default();
        score.total_points = chart.total_judgement_points;
        let notes_len = chart.notes.len();

        Ok(Play {
            song,
            chart,
            clock: Clock::new(config.offset_ms),
            notes,
            lane_index,
            lane_cursor: [0; LANE_COUNT],
            auto_cursor: 0,
            holding: [None; LANE_COUNT],
            down: [false; LANE_COUNT],
            score,
            windows: JudgeWindows::default(),
            last_judge: None,
            last_judge_ms: -10_000.0,
            paused: false,
            done: false,
            abort: false,
            warning,
            scroll_speed: config.scroll_speed,
            offset_ms: config.offset_ms,
            now_ms: 0.0,
            bgm_ref,
            autoplay: config.autoplay,
            auto_fired: vec![false; notes_len],
            auto_note_cursor: 0,
            bga,
        })
    }

    fn flash(&mut self, j: Judgement) {
        self.last_judge = Some(j);
        self.last_judge_ms = self.now_ms;
    }

    fn finish_hold(&mut self, lane: usize, ok: bool) {
        if let Some(idx) = self.holding[lane].take() {
            self.notes[idx].state = NoteState::Done;
            let j = if ok { Judgement::Perfect } else { Judgement::Miss };
            self.score.apply(j);
            self.flash(j);
        }
    }

    fn on_press(&mut self, lane: usize, now: f64, audio: &AudioEngine) {
        let mut found = None;
        let start = self.lane_cursor[lane];
        let list = &self.lane_index[lane];
        for k in start..(start + 8).min(list.len()) {
            let idx = list[k];
            if self.notes[idx].state != NoteState::Pending {
                continue;
            }
            let delta = now - self.notes[idx].note.time_ms;
            if delta < -self.windows.bad_ms {
                break;
            }
            if delta <= self.windows.bad_ms {
                found = Some((idx, delta));
                break;
            }
        }
        let Some((idx, delta)) = found else { return };
        let j = judge(delta, &self.windows).unwrap_or(Judgement::Bad);
        let n = self.notes[idx].note.clone();
        // --autoplay already fired this note's keysound on the timeline; an
        // early key press still gets its sound, a late one must not double it.
        if !self.auto_fired[idx] {
            audio.play(n.sample_ref, n.volume, n.pan);
            self.auto_fired[idx] = true;
        }
        self.score.apply(j);
        self.flash(j);
        match n.kind {
            NoteKind::Tap => self.notes[idx].state = NoteState::Done,
            NoteKind::Hold { .. } => {
                self.notes[idx].state = NoteState::Holding;
                self.holding[lane] = Some(idx);
            }
        }
    }

    fn on_release(&mut self, lane: usize, now: f64) {
        if let Some(idx) = self.holding[lane] {
            let end = self.notes[idx].note.end_ms();
            self.finish_hold(lane, now >= end - self.windows.good_ms);
        }
    }

    pub fn update(&mut self, audio: &AudioEngine, _config: &Config, input: &Input) {
        let now = self.clock.now_ms();
        self.now_ms = now;

        // Pause toggling is the only input handled while paused.
        if input.pause {
            self.paused = !self.paused;
            self.clock.toggle();
        }
        if self.paused {
            if input.enter {
                self.abort = true;
            }
            return;
        }

        // Autoplay keysounds (BGM / accompaniment).
        while self.auto_cursor < self.chart.auto.len()
            && self.chart.auto[self.auto_cursor].time_ms <= now
        {
            let a = &self.chart.auto[self.auto_cursor];
            // The whole-song BGM must never be dropped for a slow frame.
            if now - a.time_ms <= 250.0 || Some(a.sample_ref) == self.bgm_ref {
                audio.play(a.sample_ref, a.volume, a.pan);
            }
            self.auto_cursor += 1;
        }

        // --autoplay: keysound charts keep their melody in the playable lanes,
        // so fire those samples on the timeline too. Judgement still belongs to
        // the player; this only makes the tune audible without pressing keys.
        // Chart notes are sorted by time_ms, so one monotonic cursor replaces
        // scanning every note on every frame (1440 notes x 60 fps x 205 s).
        if self.autoplay {
            while self.auto_note_cursor < self.notes.len() {
                let i = self.auto_note_cursor;
                if self.notes[i].note.time_ms > now {
                    break;
                }
                self.auto_note_cursor += 1;
                if self.auto_fired[i] || self.notes[i].state == NoteState::Done {
                    continue;
                }
                let (r, v, p) = {
                    let n = &self.notes[i].note;
                    (n.sample_ref, n.volume, n.pan)
                };
                audio.play(r, v, p);
                self.auto_fired[i] = true;
            }
        }

        // Input edges derived from the held-key snapshot.
        for lane in 0..LANE_COUNT {
            let pressed = input.lane_down[lane];
            if pressed && !self.down[lane] {
                self.on_press(lane, now, audio);
            } else if !pressed && self.down[lane] {
                self.on_release(lane, now);
            }
            self.down[lane] = pressed;
        }

        // Hold tails complete automatically while the key stays down.
        for lane in 0..LANE_COUNT {
            if let Some(idx) = self.holding[lane] {
                let end = self.notes[idx].note.end_ms();
                if self.down[lane] && now >= end {
                    self.finish_hold(lane, true);
                }
            }
        }

        // Expired notes.
        for lane in 0..LANE_COUNT {
            let mut c = self.lane_cursor[lane];
            while c < self.lane_index[lane].len() {
                let idx = self.lane_index[lane][c];
                let st = self.notes[idx].state;
                if st != NoteState::Pending {
                    c += 1;
                    continue;
                }
                if self.notes[idx].note.time_ms < now - self.windows.miss_ms {
                    self.notes[idx].state = NoteState::Done;
                    self.score.apply(Judgement::Miss);
                    if matches!(self.notes[idx].note.kind, NoteKind::Hold { .. }) {
                        self.score.apply(Judgement::Miss); // head + tail
                    }
                    if self.holding[lane] == Some(idx) {
                        self.holding[lane] = None;
                    }
                    self.flash(Judgement::Miss);
                    c += 1;
                } else {
                    break;
                }
            }
            self.lane_cursor[lane] = c;
        }

        if now >= self.chart.duration_ms {
            self.done = true;
        }
    }

    pub fn to_result(&self) -> ResultState {
        ResultState {
            title: self.chart.title.clone(),
            difficulty: self.chart.difficulty,
            level: self.chart.level,
            score: self.score.score,
            max_combo: self.score.max_combo,
            counts: self.score.counts,
            accuracy: self.score.final_accuracy(),
            total_points: self.score.total_points,
        }
    }
}

fn cycle_difficulty(d: Difficulty, dir: i32) -> Difficulty {
    let i = d.index() as i32;
    match (i + dir).rem_euclid(3) {
        0 => Difficulty::Easy,
        1 => Difficulty::Normal,
        _ => Difficulty::Hard,
    }
}

fn pick_difficulty(song: &SongEntry, wanted: Difficulty) -> Option<Difficulty> {
    if song.has(wanted) {
        return Some(wanted);
    }
    Difficulty::ALL.into_iter().find(|&d| song.has(d))
}

pub fn update(app: &mut App, input: &Input) {
    let mut next: Option<Screen> = None;
    match &mut app.screen {
        Screen::Select => {
            let s = &mut app.select;
            if !app.songs.is_empty() {
                if input.up {
                    s.cursor = s.cursor.saturating_sub(1);
                }
                if input.down_key {
                    s.cursor = (s.cursor + 1).min(app.songs.len() - 1);
                }
            }
            if !app.config.difficulty_locked {
                if input.left {
                    s.difficulty = cycle_difficulty(s.difficulty, -1);
                }
                if input.right {
                    s.difficulty = cycle_difficulty(s.difficulty, 1);
                }
            }
            if input.enter && !app.songs.is_empty() {
                let song = app.songs[s.cursor].clone();
                match pick_difficulty(&song, s.difficulty) {
                    Some(d) => match Play::new(song, d, &app.config, &mut app.audio) {
                        Ok(p) => {
                            s.error = None;
                            next = Some(Screen::Playing(p));
                        }
                        Err(e) => s.error = Some(format!("Cannot load: {e}")),
                    },
                    None => s.error = Some("No note section in any difficulty".into()),
                }
            }
        }
        Screen::Playing(p) => {
            p.update(&app.audio, &app.config, input);
            if p.done {
                next = Some(Screen::Results(p.to_result()));
            } else if p.abort {
                app.audio.clear_bank();
                next = Some(Screen::Select);
            }
        }
        Screen::Results(_) => {
            if input.enter || input.escape {
                app.audio.clear_bank();
                next = Some(Screen::Select);
            }
        }
    }
    if let Some(screen) = next {
        app.screen = screen;
    }
}
