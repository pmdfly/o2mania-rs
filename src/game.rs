//! Game state machine: song select -> play -> results.
//!
//! The clock is a monotonic `Instant` shared by visuals and audio triggers;
//! The in-game offset setting shifts it as a whole, which is the usual way to
//! calibrate a rhythm game without a device-latency API.

use crate::audio::AudioEngine;
use crate::chart::{AutoSample, Chart, NoteKind, LANE_COUNT, LEAD_IN_MS};
use crate::config::Config;
use crate::draw::{hit_at, Action, CoverState, Hit};
use crate::error::{Error, Result};
use crate::filter::{song_matches, SelectFilter};
use crate::judge::{judge, JudgeWindows, Judgement, ScoreBoard};
use crate::library::{browse, folder_name, load as load_libraries, save as save_libraries, BrowseItem, Library};
use crate::ojm::{M30Mode, SampleBank};
use crate::ojn::{Difficulty, OjnFile};
use crate::draw::BgaImage;
use crate::settings::{MAX_SPEED, MIN_SPEED, SPEED_STEP};
use crate::skin::Skin;
use crate::songdb::{scan, SongEntry};
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Windowing-neutral input snapshot. winit edge events are folded into this by
/// `main.rs`; the game state machine never sees a `VirtualKeyCode`.
#[derive(Debug, Clone, Default)]
pub struct Input {
    /// Held state, read every frame. Alone it loses a press that goes down and
    /// up between two frames (fast tapping), so `lane_pressed` carries the edge.
    pub lane_down: [bool; LANE_COUNT],
    /// True on the frame a lane key went down, even if it is already released.
    pub lane_pressed: [bool; LANE_COUNT],
    pub up: bool,
    pub down_key: bool,
    pub left: bool,
    pub right: bool,
    pub enter: bool,
    pub pause: bool,
    pub escape: bool,
    /// Library manager. Only read while `Screen::Libraries` is active, so these
    /// keys stay inert during play.
    pub tab: bool,
    pub add: bool,
    pub rename: bool,
    pub toggle: bool,
    pub delete: bool,
    pub backspace: bool,
    /// Committed characters from winit's ReceivedCharacter (control chars are
    /// filtered in main.rs). Used by the rename / custom-speed text fields.
    pub typed: Vec<char>,
    /// Pointer position in viewport pixels (same space as `Draw::Rect`).
    pub mouse: (f32, f32),
    pub click: Option<(f32, f32)>,
    /// A second left press within 350 ms and 8 px of the first one.
    pub double_click: Option<(f32, f32)>,
    /// Wheel / touchpad notches: positive = down the list.
    pub wheel: i32,
    /// Right button: universal "back / resume" (same as Escape).
    pub right_click: bool,
}

/// Load a FALLBACK CHAIN of fonts, not a single font.
///
/// No one font covers every script a song library throws at the UI: the bundled
/// subset has all 6763 GB2312 Han characters but zero Hangul, no traditional
/// characters and no typographic symbols. Windows ships malgun.ttf (Hangul)
/// next to simhei/msyh (Han); picking only the first parseable font silently
/// drops whichever script that font lacks -- the remaining "some text is still
/// mojibake". `gfx.rs` now asks each font `has_glyph()` per character.
pub fn load_cjk_font() -> Vec<fontdue::Font> {
    let mut paths: Vec<PathBuf> = Vec::new();

    #[cfg(target_os = "windows")]
    {
        let windir = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let fonts = windir.join("Fonts");
        // TTF only: fontdue cannot reliably parse TTC collections or CFF OTFs.
        // Hangul first so Korean titles resolve from a font that actually has
        // them; Han titles fall through to simhei/msyh.
        for name in [
            "malgun.ttf",
            "malgunbd.ttf",
            "simhei.ttf",
            "msyh.ttf",
            "simkai.ttf",
            "simfang.ttf",
            "arialuni.ttf",
            "NotoSansCJK-Regular.ttf",
            "meiryo.ttf",
        ] {
            paths.push(fonts.join(name));
        }
    }
    #[cfg(not(target_os = "windows"))]
    for p in [
        "/usr/share/fonts/truetype/noto/NotoSansSC-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttf",
        "/usr/share/fonts/opentype/source-han-sans/SourceHanSansSC-Regular.otf",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/AppleSDGothicNeo.ttc",
    ] {
        paths.push(PathBuf::from(p));
    }

    // Bundled subset last: it is the guaranteed offline fallback.
    paths.push(PathBuf::from("assets/fonts/o2mania-cjk.ttf"));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            paths.push(dir.join("assets/fonts/o2mania-cjk.ttf"));
        }
    }

    let mut fonts = Vec::new();
    for path in paths {
        if fonts.len() >= 4 {
            break; // parsing a full CJK font is not free; four is plenty
        }
        let Ok(bytes) = std::fs::read(&path) else { continue };
        match fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()) {
            Ok(font) => {
                eprintln!(
                    "[font] #{} {} ({} glyphs)",
                    fonts.len() + 1,
                    path.display(),
                    font.glyph_count()
                );
                fonts.push(font);
            }
            Err(e) => eprintln!("[font] {} rejected: {e:?}", path.display()),
        }
    }
    if fonts.is_empty() {
        eprintln!("[font] no CJK font found; non-ASCII titles may show as boxes");
    }
    fonts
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

/// Indices into `App::songs` that pass the active filters, in display order.
/// Both the renderer and the input handler call this, so the visible rows and
/// the cursor navigation can never disagree. No cache: a few thousand headers
/// scanned per frame is cheaper than keeping one in sync.
pub fn visible(app: &App) -> Vec<usize> {
    let f = &app.filter;
    let lib_path = f
        .library
        .and_then(|i| app.libraries.get(i))
        .filter(|l| l.enabled)
        .map(|l| l.path.clone());
    let q = f.search.trim().to_lowercase();
    app.songs
        .iter()
        .enumerate()
        .filter(|(_, s)| song_matches(s, f, lib_path.as_deref(), &q))
        .map(|(i, _)| i)
        .collect()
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
    Libraries,
    Settings,
    Playing(Play),
    Results(ResultState),
}

/// State of the in-game library manager. `rename` and `browse` are mutually
/// exclusive: when both are `None` the list is being shown.
#[derive(Debug, Clone)]
pub struct BrowseState {
    pub dir: PathBuf,
    pub cursor: usize,
    pub items: Vec<BrowseItem>,
}

#[derive(Debug, Clone)]
pub struct LibUi {
    pub cursor: usize,
    pub rename: Option<(usize, String)>,
    pub browse: Option<BrowseState>,
    pub error: Option<String>,
}

impl LibUi {
    fn new() -> Self {
        Self { cursor: 0, rename: None, browse: None, error: None }
    }
}

/// Song-list cover size. The three sizes carry 1 / 2 / 3 rows of text so the
/// extra pixels buy information, not just a bigger picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverSize {
    Small,
    Medium,
    Large,
}

impl CoverSize {
    pub fn px(self) -> f32 {
        match self {
            CoverSize::Small => 40.0,
            CoverSize::Medium => 80.0,
            CoverSize::Large => 150.0,
        }
    }

    pub fn lines(self) -> usize {
        match self {
            CoverSize::Small => 1,
            CoverSize::Medium => 2,
            CoverSize::Large => 3,
        }
    }

    pub fn row_h(self) -> f32 {
        self.px() + 8.0
    }

    pub fn next(self) -> Self {
        match self {
            CoverSize::Small => CoverSize::Medium,
            CoverSize::Medium => CoverSize::Large,
            CoverSize::Large => CoverSize::Small,
        }
    }
}

pub struct App {
    pub config: Config,
    pub songs: Vec<SongEntry>,
    /// Indices of checked songs. Membership is scoped to the current filter:
    /// when a song is filtered out, it drops out of the selection.
    pub selected: HashSet<usize>,
    pub cover_size: CoverSize,
    /// Cover cache, one slot per song index. Filled lazily for visible rows.
    pub covers: Vec<CoverState>,
    /// Remaining songs when PLAY / AUTO is pressed with several songs checked.
    pub queue: VecDeque<(usize, bool)>,
    pub set_index: usize,
    pub set_total: usize,
    pub libraries: Vec<Library>,
    pub lib_ui: LibUi,
    /// Non-`None` while the custom-speed text field is open.
    pub speed_edit: Option<String>,
    /// Short status / error line shared by the select and settings screens.
    pub notice: Option<String>,
    pub filter: SelectFilter,
    pub select: SelectState,
    pub screen: Screen,
    pub audio: AudioEngine,
    /// Ordered fallback chain; `gfx.rs` picks the first font with the glyph.
    pub font: Vec<fontdue::Font>,
    pub skin: Skin,
}

impl App {
    pub fn new(config: Config) -> Self {
        let font = load_cjk_font();
        let skin = Skin::load();
        let libraries = load_libraries(&config.songs_dir);
        let songs = collect_songs(&libraries);
        let difficulty = config.difficulty;
        let audio = AudioEngine::new(config.master_volume);
        let covers = (0..songs.len()).map(|_| CoverState::Pending).collect();
        App {
            config,
            songs,
            selected: HashSet::new(),
            cover_size: CoverSize::Small,
            covers,
            queue: VecDeque::new(),
            set_index: 0,
            set_total: 0,
            libraries,
            lib_ui: LibUi::new(),
            speed_edit: None,
            notice: None,
            filter: SelectFilter::default(),
            select: SelectState { cursor: 0, difficulty, error: None },
            screen: Screen::Select,
            audio,
            font,
            skin,
        }
    }

    /// Decode covers for the rows currently on screen. Called once per frame
    /// before the scene is built; `Missing` is cached so a cover-less OJN is
    /// not re-read every frame. Bounded to the visible rows, not the whole
    /// library.
    pub fn ensure_covers(&mut self) {
        if !matches!(self.screen, Screen::Select) {
            return;
        }
        if self.covers.len() != self.songs.len() {
            self.covers = (0..self.songs.len()).map(|_| CoverState::Pending).collect();
        }
        let vis = visible(self);
        let todo: Vec<usize> = vis
            .into_iter()
            .filter(|&i| matches!(&self.covers[i], CoverState::Pending))
            .collect();
        for i in todo {
            let bytes = OjnFile::load(&self.songs[i].path).ok();
            let decoded = bytes
                .as_ref()
                .and_then(|o| decode_bga(&o.cover).or_else(|| decode_bga(&o.thumbnail)));
            self.covers[i] = match decoded {
                Some(img) => CoverState::Ready(img),
                None => CoverState::Missing,
            };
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
    /// Position in a multi-song PLAY / AUTO set (1-based); 0 means single song.
    pub set_index: usize,
    pub set_total: usize,
    pub bgm_ref: Option<u32>,
    /// Started from the AUTO button: the program plays the chart itself.
    pub autoplay: bool,
    /// One flag per note: has its keysound already been played this run?
    pub key_fired: Vec<bool>,
    /// Monotonic index into the time-sorted notes for auto-play firing.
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
        autoplay: bool,
        set_index: usize,
        set_total: usize,
    ) -> Result<Self> {
        let ojn = OjnFile::load(&song.path)?;
        let mode = M30Mode::Auto;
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
            set_index,
            set_total,
            bgm_ref,
            autoplay,
            key_fired: vec![false; notes_len],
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
        // Scoped so the immutable borrow of `lane_index` ends before the
        // `else` branch takes `&mut self` for the extra-keysound fallback.
        let found = {
            let start = self.lane_cursor[lane];
            let list = &self.lane_index[lane];
            let mut found = None;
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
            found
        };
        let Some((idx, delta)) = found else {
            // Press outside the judgement window is STILL a key press. Sound
            // the nearest pending note in this lane ("more keys = more sound")
            // without scoring or consuming it. Notes that expire unpressed
            // never fire at all ("missed keys = missing notes").
            self.fire_extra_keysound(lane, now, audio);
            return;
        };
        let j = judge(delta, &self.windows).unwrap_or(Judgement::Bad);
        let n = self.notes[idx].note.clone();
        // An AUTO run already fired this note's keysound on the timeline; an
        // early key press still gets its sound, a late one must not double it.
        if !self.key_fired[idx] {
            audio.play(n.sample_ref, n.volume, n.pan);
            self.key_fired[idx] = true;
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

    /// A press with no note in the judgement window still sounds the nearest
    /// pending note's keysound in this lane. The note is NOT scored or marked
    /// hit -- the player can still hit it properly. Once a note expires past
    /// the miss window it becomes `Done`, so a genuinely missed key is silent
    /// forever: that is the "missed keys lose notes" half of keysounding.
    fn fire_extra_keysound(&mut self, lane: usize, now: f64, audio: &AudioEngine) {
        const REACH_MS: f64 = 450.0;
        let best = {
            let start = self.lane_cursor[lane];
            let list = &self.lane_index[lane];
            let mut best: Option<(usize, f64)> = None;
            for k in start..(start + 8).min(list.len()) {
                let idx = list[k];
                if self.notes[idx].state != NoteState::Pending || self.key_fired[idx] {
                    continue;
                }
                let d = (now - self.notes[idx].note.time_ms).abs();
                if d <= REACH_MS && best.map_or(true, |(_, bd)| d < bd) {
                    best = Some((idx, d));
                }
            }
            best
        };
        let Some((idx, _)) = best else { return };
        let n = self.notes[idx].note.clone();
        audio.play(n.sample_ref, n.volume, n.pan);
        self.key_fired[idx] = true;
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

        // AUTO button: the program plays the chart itself. Every note due is
        // sounded and scored Perfect; hold tails finish at their end time.
        // Chart notes are sorted by time_ms, so one monotonic cursor replaces
        // scanning every note on every frame (1440 notes x 60 fps x 205 s).
        if self.autoplay {
            while self.auto_note_cursor < self.notes.len() {
                let i = self.auto_note_cursor;
                if self.notes[i].note.time_ms > now {
                    break;
                }
                self.auto_note_cursor += 1;
                if self.notes[i].state != NoteState::Pending {
                    continue;
                }
                let n = self.notes[i].note.clone();
                if !self.key_fired[i] {
                    audio.play(n.sample_ref, n.volume, n.pan);
                    self.key_fired[i] = true;
                }
                self.score.apply(Judgement::Perfect);
                self.flash(Judgement::Perfect);
                match n.kind {
                    NoteKind::Tap => self.notes[i].state = NoteState::Done,
                    NoteKind::Hold { .. } if n.lane < LANE_COUNT => {
                        self.notes[i].state = NoteState::Holding;
                        self.holding[n.lane] = Some(i);
                    }
                    NoteKind::Hold { .. } => self.notes[i].state = NoteState::Done,
                }
            }
            for lane in 0..LANE_COUNT {
                if let Some(idx) = self.holding[lane] {
                    let end = self.notes[idx].note.end_ms();
                    if now >= end {
                        self.finish_hold(lane, true);
                    }
                }
            }
        } else {
            // `lane_pressed` carries presses shorter than a frame; `lane_down`
            // is the held state used for releases and hold tails. Using only
            // the held snapshot silently swallowed fast taps, so those notes
            // lost their keysound entirely.
            for lane in 0..LANE_COUNT {
                let held = input.lane_down[lane];
                let edge = input.lane_pressed[lane] || (held && !self.down[lane]);
                if edge {
                    self.on_press(lane, now, audio);
                } else if !held && self.down[lane] {
                    self.on_release(lane, now);
                }
                self.down[lane] = held;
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

pub fn collect_songs(libraries: &[Library]) -> Vec<SongEntry> {
    let mut songs = Vec::new();
    for l in libraries.iter().filter(|l| l.enabled) {
        songs.extend(scan(&l.path, &l.name));
    }
    songs.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
    songs
}

/// Re-scan after a library is added / removed / renamed / toggled. Deleting a
/// library can make the old select cursor out of range, so clamp it here.
fn refresh(songs: &mut Vec<SongEntry>, select_cursor: &mut usize, libraries: &[Library]) {
    *songs = collect_songs(libraries);
    if songs.is_empty() {
        *select_cursor = 0;
    } else {
        *select_cursor = (*select_cursor).min(songs.len() - 1);
    }
}

fn persist(libraries: &[Library], ui: &mut LibUi) {
    ui.error = match save_libraries(libraries) {
        Ok(()) => None,
        Err(e) => Some(format!(
            "Cannot save {}: {e}",
            crate::library::config_path().display()
        )),
    };
}

/// The four mutable pieces the library manager touches. Both keyboard input
/// and mouse clicks drive the same helpers, so the two paths cannot disagree.
struct LibCtx<'a> {
    libs: &'a mut Vec<Library>,
    ui: &'a mut LibUi,
    songs: &'a mut Vec<SongEntry>,
    cursor: &'a mut usize,
}

fn persist_ctx(c: &mut LibCtx) {
    persist(c.libs.as_slice(), c.ui);
    refresh(&mut *c.songs, &mut *c.cursor, c.libs.as_slice());
}

fn open_browse(c: &mut LibCtx) {
    let dir = c
        .libs
        .get(c.ui.cursor)
        .map(|l| l.path.clone())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    c.ui.browse = Some(BrowseState { items: browse(&dir), dir, cursor: 0 });
}

fn rename_apply(c: &mut LibCtx, idx: usize, text: &str) {
    if idx >= c.libs.len() {
        return;
    }
    // An empty name falls back to the folder's own name.
    let name = if text.trim().is_empty() {
        folder_name(&c.libs[idx].path)
    } else {
        text.trim().to_string()
    };
    c.libs[idx].name = name;
    c.ui.rename = None;
    persist_ctx(c);
}

fn toggle_lib(c: &mut LibCtx, k: usize) {
    if k < c.libs.len() {
        c.libs[k].enabled = !c.libs[k].enabled;
        persist_ctx(c);
    }
}

fn delete_lib(c: &mut LibCtx, k: usize) {
    if k < c.libs.len() {
        c.libs.remove(k);
        c.ui.cursor = c.ui.cursor.min(c.libs.len().saturating_sub(1));
        persist_ctx(c);
    }
}

fn browse_enter(c: &mut LibCtx, k: usize) {
    let Some(b) = c.ui.browse.as_mut() else { return };
    let next_dir = {
        match b.items.get(k) {
            Some(BrowseItem::Parent) => b.dir.parent().map(|p| p.to_path_buf()),
            Some(BrowseItem::Dir(p)) => Some(p.clone()),
            None => None,
        }
    };
    if let Some(dir) = next_dir {
        b.dir = dir;
        b.items = browse(&b.dir);
        b.cursor = 0;
    }
}

fn browse_up(c: &mut LibCtx) {
    let Some(b) = c.ui.browse.as_mut() else { return };
    let up = b.dir.parent().map(|p| p.to_path_buf());
    if let Some(p) = up {
        b.dir = p;
        b.items = browse(&b.dir);
        b.cursor = 0;
    }
}

fn browse_add(c: &mut LibCtx) {
    let dir = match &c.ui.browse {
        Some(b) => b.dir.clone(),
        None => return,
    };
    c.libs.push(Library::new(dir));
    c.ui.cursor = c.libs.len() - 1;
    c.ui.browse = None;
    persist_ctx(c);
}

/// Mouse actions on the library screen.
fn lib_action(c: &mut LibCtx, a: Action) {
    match a {
        Action::SelectLibrary(k) => c.ui.cursor = k,
        Action::AddLibrary => open_browse(c),
        Action::RenameLibrary(k) => {
            if k < c.libs.len() {
                c.ui.cursor = k;
                c.ui.rename = Some((k, c.libs[k].name.clone()));
            }
        }
        Action::ToggleLibrary(k) => toggle_lib(c, k),
        Action::DeleteLibrary(k) => delete_lib(c, k),
        Action::BrowseSelect(k) => browse_enter(c, k),
        Action::BrowseUp => browse_up(c),
        Action::BrowseAdd => browse_add(c),
        Action::RenameConfirm => {
            if let Some((idx, text)) = c.ui.rename.clone() {
                rename_apply(c, idx, &text);
            }
        }
        Action::RenameCancel => c.ui.rename = None,
        _ => {}
    }
}

/// Returns true when the manager should close and go back to song select.
fn update_libraries(c: &mut LibCtx, input: &Input) -> bool {
    // Rename field. `take` moves the text out so we can freely reassign it.
    if let Some((idx, mut text)) = std::mem::take(&mut c.ui.rename) {
        for &ch in &input.typed {
            text.push(ch);
        }
        if input.backspace {
            text.pop();
        }
        if input.escape {
            return false;
        }
        if input.enter {
            rename_apply(c, idx, &text);
            return false;
        }
        c.ui.rename = Some((idx, text));
        return false;
    }

    // Folder picker.
    if let Some(mut b) = std::mem::take(&mut c.ui.browse) {
        if input.tab || input.escape {
            return false;
        }
        if input.up {
            b.cursor = b.cursor.saturating_sub(1);
        }
        if input.down_key {
            b.cursor = (b.cursor + 1).min(b.items.len().saturating_sub(1));
        }
        if input.enter {
            let k = b.cursor;
            c.ui.browse = Some(b);
            browse_enter(c, k);
        } else if input.backspace {
            c.ui.browse = Some(b);
            browse_up(c);
        } else if input.add {
            c.ui.browse = Some(b);
            browse_add(c);
        } else {
            c.ui.browse = Some(b);
        }
        return false;
    }

    // Library list.
    if input.tab || input.escape {
        return true;
    }
    if !c.libs.is_empty() {
        if input.up {
            c.ui.cursor = c.ui.cursor.saturating_sub(1);
        }
        if input.down_key {
            c.ui.cursor = (c.ui.cursor + 1).min(c.libs.len() - 1);
        }
    }
    if input.add {
        open_browse(c);
    } else if (input.enter || input.rename) && !c.libs.is_empty() {
        let k = c.ui.cursor;
        c.ui.rename = Some((k, c.libs[k].name.clone()));
    } else if input.toggle && !c.libs.is_empty() {
        toggle_lib(c, c.ui.cursor);
    } else if input.delete && !c.libs.is_empty() {
        delete_lib(c, c.ui.cursor);
    }
    false
}

fn save_cfg(app: &mut App) {
    app.notice = match app.config.save() {
        Ok(()) => None,
        Err(e) => Some(format!("Cannot save {}: {e}", crate::settings::path().display())),
    };
}

fn set_speed(app: &mut App, v: f32) {
    let value = v.clamp(MIN_SPEED, MAX_SPEED);
    // Snap step changes onto the 0.5 grid; a custom value can be any decimal.
    app.config.scroll_speed = (value * 100.0).round() / 100.0;
    save_cfg(app);
}

fn confirm_speed_edit(app: &mut App) {
    let Some(text) = app.speed_edit.take() else { return };
    match text.trim().parse::<f32>() {
        Ok(v) if (MIN_SPEED..=MAX_SPEED).contains(&v) => {
            app.config.scroll_speed = v;
            app.notice = None;
            save_cfg(app);
        }
        _ => {
            app.speed_edit = Some(text);
            app.notice = Some(format!(
                "Enter a number between {:.1} and {:.1}",
                MIN_SPEED, MAX_SPEED
            ));
        }
    }
}

fn set_offset(app: &mut App, v: f64) {
    app.config.offset_ms = v.clamp(-500.0, 500.0);
    save_cfg(app);
}

fn set_volume(app: &mut App, v: f32) {
    let value = v.clamp(0.0, 1.0);
    app.config.master_volume = value;
    app.audio.set_master_volume(value);
    save_cfg(app);
}

/// After a filter changes, keep the focus and the checked set inside the
/// visible list. Scoping selection to the filter is what makes "Select all
/// (filtered)" mean something unambiguous.
fn sync_selection(app: &mut App) {
    let v = visible(app);
    app.selected.retain(|i| v.contains(i));
    if !v.is_empty() && !v.contains(&app.select.cursor) {
        app.select.cursor = v[0];
    }
}

/// Songs the standalone PLAY / AUTO buttons will start, in list order:
/// every checked song that is currently visible, or the focused row when
/// nothing is checked.
fn playback_targets(app: &App) -> Vec<usize> {
    let v = visible(app);
    let checked: Vec<usize> = v
        .iter()
        .copied()
        .filter(|i| app.selected.contains(i))
        .collect();
    if !checked.is_empty() {
        return checked;
    }
    if v.contains(&app.select.cursor) {
        vec![app.select.cursor]
    } else {
        Vec::new()
    }
}

fn start_song(app: &mut App, idx: usize, autoplay: bool) -> Option<Screen> {
    if idx >= app.songs.len() {
        return None;
    }
    // The top-bar buttons use the cursor; with an empty result set there is
    // nothing to play, and a cursor left on a filtered-out row must not start
    // a song the player cannot see.
    if !visible(app).contains(&idx) {
        return None;
    }
    app.select.cursor = idx;
    app.filter.focused = false;
    let song = app.songs[idx].clone();
    let (set_index, set_total) = (app.set_index, app.set_total);
    match pick_difficulty(&song, app.select.difficulty) {
        Some(d) => match Play::new(
            song,
            d,
            &app.config,
            &mut app.audio,
            autoplay,
            set_index,
            set_total,
        ) {
            Ok(p) => {
                app.select.error = None;
                Some(Screen::Playing(p))
            }
            Err(e) => {
                app.select.error = Some(format!("Cannot load: {e}"));
                None
            }
        },
        None => {
            app.select.error = Some("No note section in any difficulty".into());
            None
        }
    }
}

/// Start a PLAY / AUTO set: first song now, the rest queued in list order.
fn start_playback(app: &mut App, list: Vec<usize>, autoplay: bool) -> Option<Screen> {
    if list.is_empty() {
        app.notice = Some("No songs selected".into());
        return None;
    }
    app.set_total = list.len();
    app.set_index = 1;
    app.queue = list
        .iter()
        .skip(1)
        .map(|&i| (i, autoplay))
        .collect();
    let first = list[0];
    let screen = start_song(app, first, autoplay);
    if screen.is_none() {
        app.queue.clear();
        app.set_total = 0;
        app.set_index = 0;
    }
    screen
}

/// Called after a queued song finishes. A song that fails to load is skipped
/// rather than ending the whole set.
fn start_next_from_queue(app: &mut App) -> Option<Screen> {
    while let Some((idx, autoplay)) = app.queue.pop_front() {
        app.set_index += 1;
        if let Some(s) = start_song(app, idx, autoplay) {
            return Some(s);
        }
    }
    app.notice = Some("Queued songs could not be loaded".into());
    Some(Screen::Select)
}

/// Mouse actions on the whole app. Returns a screen switch when one is needed.
fn apply_action(app: &mut App, a: Action) -> Option<Screen> {
    match a {
        Action::Noop => None,
        Action::ToggleSong(k) => {
            if k < app.songs.len() {
                app.select.cursor = k;
                if !app.selected.remove(&k) {
                    app.selected.insert(k);
                }
            }
            None
        }
        // usize::MAX is the standalone PLAY / AUTO button: start every checked
        // song in list order. A concrete index (double-click) plays just that
        // song.
        Action::PlaySong(k) => {
            let list = if k == usize::MAX {
                playback_targets(app)
            } else {
                vec![k]
            };
            start_playback(app, list, false)
        }
        Action::AutoPlay(k) => {
            let list = if k == usize::MAX {
                playback_targets(app)
            } else {
                vec![k]
            };
            start_playback(app, list, true)
        }
        Action::ToggleDifficulty(i) => {
            let i = (i as usize).min(2);
            app.filter.difficulties[i] = !app.filter.difficulties[i];
            sync_selection(app);
            None
        }
        Action::LevelMinDown => {
            app.filter.level_min = app.filter.level_min.saturating_sub(5);
            sync_selection(app);
            None
        }
        Action::LevelMinUp => {
            app.filter.level_min = (app.filter.level_min + 5).min(app.filter.level_max);
            sync_selection(app);
            None
        }
        Action::LevelMaxDown => {
            app.filter.level_max = app.filter.level_max.saturating_sub(5).max(app.filter.level_min);
            sync_selection(app);
            None
        }
        Action::LevelMaxUp => {
            app.filter.level_max = (app.filter.level_max + 5).min(99);
            sync_selection(app);
            None
        }
        Action::FilterLibrary => {
            let n = app.libraries.len();
            app.filter.library = match app.filter.library {
                None if n > 0 => Some(0),
                Some(i) if i + 1 < n => Some(i + 1),
                _ => None,
            };
            sync_selection(app);
            None
        }
        Action::SearchMode => {
            app.filter.mode = app.filter.mode.next();
            sync_selection(app);
            None
        }
        Action::FocusSearch => {
            app.filter.focused = true;
            None
        }
        Action::ClearFilters => {
            app.filter.clear();
            sync_selection(app);
            None
        }
        Action::SelectAllVisible => {
            app.selected = visible(app).into_iter().collect();
            None
        }
        Action::ClearSelection => {
            app.selected.clear();
            None
        }
        Action::CycleCoverSize => {
            app.cover_size = app.cover_size.next();
            None
        }
        Action::PrevDifficulty => {
            app.select.difficulty = cycle_difficulty(app.select.difficulty, -1);
            None
        }
        Action::NextDifficulty => {
            app.select.difficulty = cycle_difficulty(app.select.difficulty, 1);
            None
        }
        Action::SpeedDown => {
            set_speed(app, app.config.scroll_speed - SPEED_STEP);
            None
        }
        Action::SpeedUp => {
            set_speed(app, app.config.scroll_speed + SPEED_STEP);
            None
        }
        Action::SpeedCustom => {
            app.speed_edit = Some(format!("{:.2}", app.config.scroll_speed));
            app.notice = None;
            None
        }
        Action::SpeedEditConfirm => {
            confirm_speed_edit(app);
            None
        }
        Action::SpeedEditCancel => {
            app.speed_edit = None;
            None
        }
        Action::Resume => {
            if let Screen::Playing(p) = &mut app.screen {
                if p.paused {
                    p.paused = false;
                    p.clock.toggle();
                }
            }
            None
        }
        Action::BackToSelect => {
            if let Screen::Playing(p) = &mut app.screen {
                p.abort = true;
            }
            None
        }
        Action::OpenLibraries => Some(Screen::Libraries),
        Action::OpenSettings => Some(Screen::Settings),
        Action::ClosePanel => {
            // Inside a library sub-dialog, Back first dismisses that dialog.
            if app.lib_ui.rename.is_some() || app.lib_ui.browse.is_some() {
                app.lib_ui.rename = None;
                app.lib_ui.browse = None;
                None
            } else {
                Some(Screen::Select)
            }
        }
        Action::OffsetDown => {
            set_offset(app, app.config.offset_ms - 10.0);
            None
        }
        Action::OffsetUp => {
            set_offset(app, app.config.offset_ms + 10.0);
            None
        }
        Action::OffsetTrack(v) => {
            // v is 0..1000 across the -500..+500 ms bar (20 click segments).
            set_offset(app, -500.0 + v as f64);
            None
        }
        Action::VolumeDown => {
            set_volume(app, app.config.master_volume - 0.05);
            None
        }
        Action::VolumeUp => {
            set_volume(app, app.config.master_volume + 0.05);
            None
        }
        Action::VolumeTrack(v) => {
            set_volume(app, v as f32 / 1000.0);
            None
        }
        // Everything below belongs to the library screen.
        Action::SelectLibrary(_)
        | Action::AddLibrary
        | Action::RenameLibrary(_)
        | Action::ToggleLibrary(_)
        | Action::DeleteLibrary(_)
        | Action::BrowseSelect(_)
        | Action::BrowseUp
        | Action::BrowseAdd
        | Action::RenameConfirm
        | Action::RenameCancel => {
            {
                let mut c = LibCtx {
                    libs: &mut app.libraries,
                    ui: &mut app.lib_ui,
                    songs: &mut app.songs,
                    cursor: &mut app.select.cursor,
                };
                lib_action(&mut c, a);
            }
            sync_selection(app);
            None
        }
    }
}

fn apply_wheel(app: &mut App, wheel: i32) {
    if matches!(&app.screen, Screen::Select) {
        let v = visible(app);
        if !v.is_empty() {
            let pos = v.iter().position(|&i| i == app.select.cursor).unwrap_or(0);
            let p = (pos as i32 + wheel).clamp(0, v.len() as i32 - 1) as usize;
            app.select.cursor = v[p];
        }
        return;
    }
    if matches!(&app.screen, Screen::Libraries) {
        let ui = &mut app.lib_ui;
        if let Some(b) = &mut ui.browse {
            let c = b.cursor as i32 + wheel;
            b.cursor = c.clamp(0, b.items.len() as i32 - 1) as usize;
        } else if !app.libraries.is_empty() {
            let c = ui.cursor as i32 + wheel;
            ui.cursor = c.clamp(0, app.libraries.len() as i32 - 1) as usize;
        }
    }
}

pub fn update(app: &mut App, input: &Input, hits: &[Hit]) {
    let mut next: Option<Screen> = None;

    // Mouse actions run before the keyboard/state pass: a click may switch
    // screen, and the hit regions were built from the pre-click scene.
    if let Some((x, y)) = input.click {
        if let Some(a) = hit_at(hits, x, y) {
            next = apply_action(app, a);
        }
    }
    if let Some((x, y)) = input.double_click {
        if let Some(Action::ToggleSong(k)) = hit_at(hits, x, y) {
            // Double-click a row to play just that song, regardless of how
            // many songs are checked.
            next = apply_action(app, Action::PlaySong(k));
        }
    }
    if input.wheel != 0 {
        apply_wheel(app, input.wheel);
    }
    if next.is_some() {
        app.screen = next.unwrap();
        return;
    }

    // `visible`, `start_playback`, `confirm_speed_edit` and `sync_selection`
    // all borrow the whole App, which would overlap `&mut app.screen`. Compute
    // the row list up front (after mouse actions, so filters are final) and
    // defer the rest until the match borrow has ended.
    let vis = if matches!(&app.screen, Screen::Select) {
        visible(app)
    } else {
        Vec::new()
    };
    let has_queue = !app.queue.is_empty();
    let mut start_play = false;
    let mut confirm_speed = false;
    let mut need_clamp = false;
    let mut advance = false;

    match &mut app.screen {
        Screen::Select => {
            // The custom-speed field is modal; it consumes typed characters.
            if let Some(text) = app.speed_edit.take() {
                let mut text = text;
                for &ch in &input.typed {
                    text.push(ch);
                }
                if input.backspace {
                    text.pop();
                }
                if input.escape {
                    app.speed_edit = None;
                } else if input.enter {
                    app.speed_edit = Some(text);
                    confirm_speed = true;
                } else {
                    app.speed_edit = Some(text);
                }
            } else if app.filter.focused {
                // The search box is not modal (the list filters as you type),
                // but it must not let Left/Right change the difficulty or
                // Enter start a song while the player is editing the query.
                let mut s = std::mem::take(&mut app.filter.search);
                for &ch in &input.typed {
                    s.push(ch);
                }
                if input.backspace {
                    s.pop();
                }
                app.filter.search = s;
                if input.escape || input.enter {
                    app.filter.focused = false;
                }
                need_clamp = true;
            } else if input.tab {
                next = Some(Screen::Libraries);
            } else {
                if !vis.is_empty() {
                    let pos = vis.iter().position(|&i| i == app.select.cursor).unwrap_or(0);
                    if input.up {
                        app.select.cursor = vis[pos.saturating_sub(1)];
                    }
                    if input.down_key {
                        app.select.cursor = vis[(pos + 1).min(vis.len() - 1)];
                    }
                }
                if input.left {
                    app.select.difficulty = cycle_difficulty(app.select.difficulty, -1);
                }
                if input.right {
                    app.select.difficulty = cycle_difficulty(app.select.difficulty, 1);
                }
                if input.enter && !vis.is_empty() {
                    start_play = true;
                }
            }
        }
        Screen::Libraries => {
            let mut c = LibCtx {
                libs: &mut app.libraries,
                ui: &mut app.lib_ui,
                songs: &mut app.songs,
                cursor: &mut app.select.cursor,
            };
            if update_libraries(&mut c, input) {
                next = Some(Screen::Select);
            }
        }
        Screen::Settings => {
            if input.escape {
                next = Some(Screen::Select);
            }
        }
        Screen::Playing(p) => {
            p.update(&app.audio, &app.config, input);
            if p.done {
                if has_queue {
                    advance = true;
                } else {
                    next = Some(Screen::Results(p.to_result()));
                }
            } else if p.abort {
                app.audio.clear_bank();
                app.queue.clear();
                app.set_index = 0;
                app.set_total = 0;
                next = Some(Screen::Select);
            }
        }
        Screen::Results(_) => {
            if input.enter || input.escape {
                app.audio.clear_bank();
                app.set_index = 0;
                app.set_total = 0;
                next = Some(Screen::Select);
            }
        }
    }
    // The match borrow has ended here.
    if need_clamp {
        sync_selection(app);
    }
    if confirm_speed {
        confirm_speed_edit(app);
    }
    if start_play {
        let list = playback_targets(app);
        next = start_playback(app, list, false);
    }
    if advance {
        next = start_next_from_queue(app);
    }
    if let Some(screen) = next {
        app.screen = screen;
    }
}
