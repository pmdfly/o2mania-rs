//! Game state machine: song select -> play -> results.
//!
//! The clock is a monotonic `Instant` shared by visuals and audio triggers;
//! `--offset` shifts it as a whole, which is the usual way to calibrate a
//! rhythm game without a device-latency API.

use crate::audio::AudioEngine;
use crate::chart::{Chart, NoteKind, LANE_COUNT};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::judge::{judge, JudgeWindows, Judgement, ScoreBoard};
use crate::ojm::{M30Mode, SampleBank};
use crate::ojn::{Difficulty, OjnFile};
use crate::songdb::{scan, SongEntry};
use macroquad::prelude::*;
use std::time::{Duration, Instant};

pub const LANE_KEYS: [KeyCode; LANE_COUNT] = [
    KeyCode::S,
    KeyCode::D,
    KeyCode::F,
    KeyCode::Space,
    KeyCode::J,
    KeyCode::K,
    KeyCode::L,
];
pub const LANE_LABELS: [&str; LANE_COUNT] = ["S", "D", "F", "SPC", "J", "K", "L"];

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
}

impl App {
    pub fn new(config: Config) -> Self {
        let songs = scan(&config.songs_dir);
        let difficulty = config.difficulty;
        let audio = AudioEngine::new(config.master_volume);
        App {
            config,
            songs,
            select: SelectState { cursor: 0, difficulty, error: None },
            screen: Screen::Select,
            audio,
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
        match SampleBank::load_with(&song.ojm_path, mode) {
            Ok(bank) => audio.load_bank(&bank, mode),
            Err(e) => {
                warning = Some(format!("OJM unavailable ({}): {e}", song.ojm_path.display()));
                audio.clear_bank();
            }
        }
        let chart = Chart::build(&ojn, difficulty)?;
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
        audio.play(n.sample_ref, n.volume, n.pan);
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

    pub fn update(&mut self, audio: &AudioEngine, _config: &Config) {
        let now = self.clock.now_ms();
        self.now_ms = now;

        // Pause toggling is the only input handled while paused.
        if is_key_pressed(KeyCode::P) || is_key_pressed(KeyCode::Escape) {
            self.paused = !self.paused;
            self.clock.toggle();
        }
        if self.paused {
            if is_key_pressed(KeyCode::Enter) {
                self.abort = true;
            }
            return;
        }

        // Autoplay keysounds (BGM / accompaniment).
        while self.auto_cursor < self.chart.auto.len()
            && self.chart.auto[self.auto_cursor].time_ms <= now
        {
            let a = &self.chart.auto[self.auto_cursor];
            if now - a.time_ms <= 250.0 {
                audio.play(a.sample_ref, a.volume, a.pan);
            }
            self.auto_cursor += 1;
        }

        // Input edges derived from is_key_down (no reliance on released events).
        for lane in 0..LANE_COUNT {
            let pressed = is_key_down(LANE_KEYS[lane]);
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

pub fn update(app: &mut App) {
    let mut next: Option<Screen> = None;
    match &mut app.screen {
        Screen::Select => {
            let s = &mut app.select;
            if !app.songs.is_empty() {
                if is_key_pressed(KeyCode::Up) {
                    s.cursor = s.cursor.saturating_sub(1);
                }
                if is_key_pressed(KeyCode::Down) {
                    s.cursor = (s.cursor + 1).min(app.songs.len() - 1);
                }
            }
            if !app.config.difficulty_locked {
                if is_key_pressed(KeyCode::Left) {
                    s.difficulty = cycle_difficulty(s.difficulty, -1);
                }
                if is_key_pressed(KeyCode::Right) {
                    s.difficulty = cycle_difficulty(s.difficulty, 1);
                }
            }
            if is_key_pressed(KeyCode::Enter) && !app.songs.is_empty() {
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
            p.update(&app.audio, &app.config);
            if p.done {
                next = Some(Screen::Results(p.to_result()));
            } else if p.abort {
                app.audio.clear_bank();
                next = Some(Screen::Select);
            }
        }
        Screen::Results(_) => {
            if is_key_pressed(KeyCode::Enter) || is_key_pressed(KeyCode::Escape) {
                app.audio.clear_bank();
                next = Some(Screen::Select);
            }
        }
    }
    if let Some(screen) = next {
        app.screen = screen;
    }
}
