//! Onset/BPM analysis and on-demand chart generation for song libraries.
//!
//! A song library holds plain audio files; its playable charts are written to
//! `assets/chart` as BMS text. **BMS rather than bmson**: `bmson::build()`
//! requires at least one `sound_channel` and cuts stems into per-note slices,
//! which is exactly the "keysound" behaviour these charts must not have.
//! BMS gives a clean split: `#WAV01` on channel 01 is the whole-song BGM,
//! while note objects carry an id with no `#WAV` definition, so hits are
//! silent and only judgement happens. `#BMP01` declares the song's
//! `<stem>.mp4` (absolute), and `#00004` places it on the BASE layer: that is
//! the video BGA the user asked to be recorded in the chart.
//!
//! Difficulty style is calibrated against the real OJN packs supplied with
//! the project (63 OJN / 189 difficulty charts; 10 density + 21 style
//! outliers rejected by `tools/analyze_levels.py`, 158 kept): `LEVEL_STATS`
//! holds the per-level note density, chord ratios and long-note share/length,
//! while `LEVEL_GAP_W` / `LEVEL_HOLD_MAX` hold the phrase-spacing and
//! concurrent-hold patterns, all measured from the playable lanes (OJN
//! channels 2..=8), with density made monotone in level.
//! `tools/verify_chartgen.py` recomputes the tables, reports the corpus
//! rhythm/lane style and checks generated charts against them (including the
//! retry that keeps the real density within 3% of the level's reference).
//! Onsets come from the non-vocal accompaniment (`tags::accompaniment_pcm`:
//! centre cancellation plus a kick/bass low-pass), so notes follow the
//! instruments rather than the lead vocal. **Approximating the keysound feel
//! is the generator's point**: real O2JAM fires one keysound per note with
//! ~0.2 ms of leading silence (99% under 20 ms), so a note time is the
//! sound's onset. These charts have no keysounds, hence each note is placed
//! exactly on a detected onset (up to the BMS 1/192-measure slot, a few ms)
//! instead of on the metrical grid point it was snapped to for planning.
//! The grid phase is fitted to onsets alone, with no 4/4 accent template,
//! so a halftime / 6-step pulse leads the chart when that is what the song
//! plays. Bar-cell budgets are nearly flat (the corpus's energy-to-density
//! correlation is only 0.248), and a cell with no onsets gets no notes:
//! no fill notes in silent passages and no energy-driven density valleys.
//! Inside a cell one contiguous constant-spacing phrase sits on the
//! strongest onset window; simultaneous notes are kept to the level's
//! chord budget, placed only on the strongest onsets and never more than
//! two in a row, so a single press always has one identifiable sound.
//! Lanes follow the real charts' hand-transition, chord-interval, stair,
//! mirror and equal-gap statistics (measured by `tools/analyze_patterns.py`,
//! used at `PATTERN_EMPHASIS` times the corpus rates), and long notes go to
//! intro / verse / outro windows of low onset strength but sustained energy.
//! Generated files start with a UTF-8 BOM so the BMS text decoder never
//! guesses a legacy encoding and mangles the absolute `#WAV01` declaration.

use crate::songdb::SongEntry;
use crate::tags;
use std::fs;
use std::path::{Path, PathBuf};

/// Where generated charts live, beside the exe. `assets/songs` and its
/// subdirectories remain the default chart library and are never scanned as
/// a song library.
pub fn chart_dir() -> PathBuf {
    crate::library::exe_dir().join("assets").join("chart")
}

pub fn chart_path(song: &SongEntry, difficulty: u32) -> PathBuf {
    let stem = song.path.file_stem().unwrap_or_default().to_string_lossy();
    chart_dir().join(format!("{}_{}.bms", stem, difficulty))
}

/// Every chart already generated for this song, in difficulty order.
pub fn charts_for(song: &SongEntry) -> Vec<PathBuf> {
    let stem = song.path.file_stem().unwrap_or_default().to_string_lossy().to_string();
    let prefix = format!("{}_", stem);
    let Ok(rd) = fs::read_dir(chart_dir()) else { return Vec::new() };
    let mut out: Vec<PathBuf> = rd.flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("bms")))
        .filter(|p| p.file_stem().is_some_and(|s| {
            let s = s.to_string_lossy();
            s.starts_with(&prefix) && s[prefix.len()..].parse::<u32>().is_ok()
        }))
        .collect();
    out.sort();
    out
}

/// Parse a difficulty input box: any run of ASCII digits is one difficulty,
/// so Chinese or English separators (`1，2，3` / `1, 2, 3` / `1 2 3` /
/// `1、2、3` / `1和2`) all work without locale-specific rules.
pub fn parse_difficulties(text: &str) -> Vec<u32> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() {
            cur.push(c);
        } else {
            if let Ok(v) = cur.parse::<u32>() {
                if (1..=99).contains(&v) && !out.contains(&v) { out.push(v); }
            }
            cur.clear();
        }
    }
    if let Ok(v) = cur.parse::<u32>() {
        if (1..=99).contains(&v) && !out.contains(&v) { out.push(v); }
    }
    out
}

/// Result of the one-off whole-song decode done by `generate`. Nothing in a
/// library scan or rescan calls `analyze`: the song list reads the detected
/// BPM from the generated chart's `#BPM` line instead (see `generated_bpm`).
#[derive(Debug, Clone, Default)]
pub struct Analysis {
    /// Highest BPM over the whole file; a changing BPM shows this maximum.
    pub bpm_max: f32,
    /// Onset times (ms) and normalised strength in 0..1.
    pub onsets: Vec<(f64, f32)>,
    pub duration_ms: f64,
    /// Offset (ms, within one 1/4-beat grid step) that puts the grid on the
    /// music's downbeats and half-beat offbeats instead of the file's t=0.
    pub beat_phase_ms: f64,
    /// Onset energy of each 8-second segment, normalised to 0..1. Used as
    /// the "sustained energy" term when choosing long-note windows.
    pub section_energy: Vec<f32>,
}

/// Hop size of the onset envelope, in decoded samples (the file's own rate;
/// `hop_ms` converts it to time wherever a millisecond value is needed).
const ENV_HOP: usize = 512;

/// Spectral flux approximated by a high-passed energy envelope: the positive
/// difference of short-time RMS after a one-pole high-pass on the mono PCM.
/// This is deliberately cheap (one pass, no FFT) and is enough to drive both
/// beat tracking and note density on mixed/mastered audio.
fn envelope(pcm: &[f32], rate: u32) -> Vec<f32> {
    let mut env = Vec::with_capacity(pcm.len() / ENV_HOP + 1);
    let mut prev = 0f32;
    for chunk in pcm.chunks(ENV_HOP) {
        let rms = (chunk.iter().map(|&x| x * x).sum::<f32>() / chunk.len().max(1) as f32).sqrt();
        let hp = rms - prev;
        prev = rms;
        env.push(hp.max(0.0));
    }
    let _ = rate;
    env
}

fn peak_pick(env: &[f32], rate: u32, min_gap_ms: f64) -> Vec<(usize, f32)> {
    let max = env.iter().copied().fold(0f32, f32::max);
    if max <= 1e-9 || env.len() < 3 { return Vec::new() }
    let hop_ms = ENV_HOP as f64 * 1000.0 / rate.max(1) as f64;
    let gap = (min_gap_ms / hop_ms.max(0.1)).max(1.0) as usize;
    let mut out: Vec<(usize, f32)> = Vec::new();
    // Local adaptive threshold: a peak must beat the mean of its window.
    let win = 32usize;
    for i in 1..env.len() - 1 {
        if env[i] < env[i - 1] || env[i] < env[i + 1] { continue }
        let a = i.saturating_sub(win);
        let b = (i + win).min(env.len());
        let mean = env[a..b].iter().sum::<f32>() / (b - a).max(1) as f32;
        if env[i] <= mean * 1.35 || env[i] < max * 0.06 { continue }
        if out.last().is_some_and(|&(j, s)| i - j < gap && s >= env[i]) { continue }
        if out.last().is_some_and(|&(j, _)| i - j < gap) { out.pop(); }
        out.push((i, env[i] / max));
    }
    out
}

/// Autocorrelation of the onset envelope over 60..200 BPM. Returns the
/// winning tempo in BPM (after folding half/double tempi into 80..180);
/// used for the whole file and for each 8-second segment.
fn best_bpm(env: &[f32], rate: u32) -> f32 {
    let hop_ms = ENV_HOP as f64 * 1000.0 / rate.max(1) as f64;
    if hop_ms <= 0.0 || env.len() < 8 { return 0.0 }
    let lo = (60_000.0 / 200.0 / hop_ms).max(2.0) as usize;
    let hi = (60_000.0 / 60.0 / hop_ms).min(env.len() as f64 / 2.0) as usize;
    if hi <= lo { return 0.0 }
    let mean = env.iter().sum::<f32>() / env.len().max(1) as f32;
    let mut best = (0usize, f32::NEG_INFINITY);
    for lag in lo..=hi {
        let mut s = 0f32;
        for i in 0..env.len() - lag {
            s += (env[i] - mean) * (env[i + lag] - mean);
        }
        s /= (env.len() - lag).max(1) as f32;
        if s > best.1 { best = (lag, s); }
    }
    if best.0 == 0 { return 0.0 }
    // Half/double tempo is a classic false maximum; fold into 80..180.
    let mut bpm = 60_000.0 / (best.0 as f64 * hop_ms);
    while bpm < 80.0 { bpm *= 2.0 }
    while bpm > 180.0 { bpm /= 2.0 }
    bpm as f32
}

/// 8-second energy segments: real playable charts fill 97% of them (~0.35
/// density CV). These drive the section classification and long-note
/// placement; note budgets now live on 16-step bar cells (see `CELL_STEPS`).
const SEG_MS: f64 = 8000.0;

/// Fit the 1/4-beat grid's phase to the *instrument onsets*, not to a 4/4
/// accent template. Real O2JAM charts fire one keysound per note, and the
/// keysound's leading silence is ~0.2 ms (99% under 20 ms,
/// tools/analyze_beat_alignment.py): a note time **is** the sound's onset. A
/// metrical template fitted to one song's 4/4 downbeats fits a halftime /
/// DnB song's 6-step pulse badly, so it must not bias the phase either.
/// Onsets vote only with their own detected strength and distance to the grid.
fn beat_phase(onsets: &[(f64, f32)], bpm: f32) -> f64 {
    let grid = 15_000.0 / bpm.max(1.0) as f64; // 1/4 beat
    if onsets.is_empty() || grid <= 0.0 { return 0.0 }
    let mut best = (0.0f64, f64::NEG_INFINITY);
    // 48 candidates resolve the grid origin to 1/48 of a step; the grid is
    // only a planning scaffold, since the emitted note time is the onset's.
    for k in 0..48 {
        let p = grid * k as f64 / 48.0;
        let mut score = 0.0f64;
        for &(t, s) in onsets {
            let g = ((t - p) / grid).round() as i64;
            let r = (t - (p + g as f64 * grid)).abs();
            if r > grid * 0.4 { continue }
            score += s as f64 * (1.0 - r / (grid * 0.4));
        }
        if score > best.1 { best = (p, score); }
    }
    best.0
}

/// Per-segment onset energy (0..1), the "sustained energy" of a passage:
/// derived from the same onset list `plan_times` replays, so the verifier can
/// reproduce it without decoding audio.
fn section_energy(onsets: &[(f64, f32)], duration_ms: f64) -> Vec<f32> {
    let n = ((duration_ms / SEG_MS).ceil() as usize).max(1);
    let mut e = vec![0f32; n];
    for &(t, s) in onsets {
        let i = (t / SEG_MS) as usize;
        if i < n { e[i] += s.max(0.0); }
    }
    let max = e.iter().copied().fold(0f32, f32::max);
    if max > 0.0 { for x in &mut e { *x /= max; } }
    e
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Section { Intro, Verse, Chorus, Outro }

/// intro / verse / chorus / outro from position and relative energy: the
/// outer eighth of the song is intro/outro, the loudest segments are the
/// chorus, everything else is a verse.
fn section_kind(i: usize, n: usize, e: &[f32]) -> Section {
    let edge = (n / 8).max(1);
    if i < edge { return Section::Intro }
    if i + edge >= n { return Section::Outro }
    if e.get(i).copied().unwrap_or(0.0) >= 0.75 { return Section::Chorus }
    Section::Verse
}

/// Long notes belong to sparse, sustained passages; a dense chorus has fewer.
fn hold_section_weight(k: Section) -> f64 {
    match k { Section::Intro | Section::Outro => 1.25, Section::Verse => 1.0, Section::Chorus => 0.65 }
}

/// Detected BPM of a no-chart song, read from its first generated chart.
/// `None` (shown as no BPM) until generation has happened; `analyze` is only
/// ever called by the generator, never by a library scan or rescan.
pub fn generated_bpm(song: &SongEntry) -> Option<f32> {
    let first = charts_for(song).into_iter().next()?;
    let text = fs::read_to_string(first).ok()?;
    text.lines().find_map(|l| {
        l.trim().strip_prefix("#BPM ")
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| *v > 0.0)
    })
}

pub fn analyze(path: &Path) -> Analysis {
    let Some((pcm, rate)) = tags::accompaniment_pcm(path) else { return Analysis::default() };
    if pcm.is_empty() || rate == 0 { return Analysis::default() }
    let duration_ms = pcm.len() as f64 * 1000.0 / rate as f64;
    let env = envelope(&pcm, rate);
    let hop_ms = ENV_HOP as f64 * 1000.0 / rate.max(1) as f64;
    let peaks = peak_pick(&env, rate, 55.0);
    let onsets: Vec<(f64, f32)> = peaks.iter()
        .map(|&(i, s)| (i as f64 * hop_ms, s))
        .collect();
    // A changing BPM is reported as the maximum: 8-second segments are
    // autocorrelated and the largest local tempo wins. No per-segment list is
    // kept because nothing consumes it (the generated chart uses one BPM).
    let seg_len = (8_000.0 / hop_ms).max(8.0) as usize;
    let mut bpm_max = best_bpm(&env, rate);
    for part in env.chunks(seg_len) {
        if part.len() >= 16 { bpm_max = bpm_max.max(best_bpm(part, rate)); }
    }
    let bpm = bpm_max.max(60.0).min(300.0); // same clamp as generate()
    let beat_phase_ms = beat_phase(&onsets, bpm);
    let section_energy = section_energy(&onsets, duration_ms);
    Analysis { bpm_max, onsets, duration_ms, beat_phase_ms, section_energy }
}

/// Per-level style measured from the playable notes of the supplied real OJN
/// packs (63 OJN / 189 difficulty charts, OJM audio, `.sr` and every other
/// example pack excluded; 10 density outliers plus 21 multi-dimension style
/// outliers removed by `tools/analyze_levels.py`, 158 charts kept). Fields
/// are (level, notes/s, chord>=2 ratio, chord>=3 ratio, hold share, hold ms):
/// note *starts* only (note_type 0/2) on OJN channels 2..=8 -- what
/// `chart::build` turns into `Note`s. Channels >= 9 are auto-played samples,
/// not playable lanes; counting them made every generated chart roughly 40%
/// denser than its reference. Values are 0.7 * level median + 0.3 * per-chart
/// linear fit, clamped to sane ranges, with density made monotone in level so
/// a thin high-level sample cannot make a harder difficulty easier than its
/// neighbour. `tools/verify_chartgen.py` recomputes and checks this table and
/// reports the corpus rhythm/lane statistics.
///
/// This replaces both the retired `1.017 + 0.4824 * level` curve (fitted to
/// the OJN header's `note_counts`, which undercounts played notes) and the
/// previous `LEVEL_STATS` (fitted with auto samples and outliers included).
/// Low levels are now genuinely sparse: ~1.4 notes/s, no chords, no long notes.
const LEVEL_STATS: &[(u32, f64, f64, f64, f64, f64)] = &[
    (1, 1.4180, 0.0097, 0.0000, 0.0000, 396.0),
    (2, 2.0471, 0.0544, 0.0000, 0.0000, 394.0),
    (3, 2.4949, 0.0980, 0.0000, 0.0000, 392.0),
    (4, 2.8279, 0.0618, 0.0043, 0.0006, 389.0),
    (5, 3.1341, 0.0789, 0.0060, 0.0015, 387.0),
    (6, 3.8346, 0.1548, 0.0149, 0.0025, 385.0),
    (7, 4.3167, 0.2005, 0.0208, 0.0034, 383.0),
    (8, 4.7931, 0.2299, 0.0210, 0.0044, 381.0),
    (9, 5.0263, 0.2903, 0.0384, 0.0053, 378.0),
    (10, 5.9609, 0.3127, 0.0298, 0.0063, 376.0),
    (11, 6.0628, 0.2478, 0.0315, 0.0072, 374.0),
    (12, 6.7269, 0.3216, 0.0498, 0.0082, 372.0),
    (13, 7.5296, 0.3446, 0.0827, 0.0091, 370.0),
    (14, 7.5296, 0.5195, 0.1320, 0.0684, 419.0),
    (15, 8.5248, 0.4633, 0.0692, 0.0110, 365.0),
    (16, 8.5248, 0.4767, 0.0930, 0.0400, 311.0),
    (17, 8.5248, 0.3504, 0.0638, 0.0699, 236.0),
    (18, 8.5248, 0.5501, 0.1440, 0.0673, 406.0),
    (20, 8.5248, 0.4606, 0.0723, 0.0856, 283.0),
    (21, 10.0188, 0.6475, 0.2046, 0.0468, 281.0),
    (23, 10.2339, 0.5060, 0.1657, 0.1067, 212.0),
    (25, 10.4579, 0.4948, 0.0813, 0.0878, 260.0),
    (26, 10.9206, 0.5382, 0.1753, 0.0792, 228.0),
];
const LEVEL_GAP_W: &[(u32, [u32; 3])] = &[
    (1, [1545, 5426, 3029]),
    (2, [1844, 5351, 2805]),
    (3, [2132, 5279, 2589]),
    (4, [2410, 5210, 2380]),
    (5, [2679, 5143, 2179]),
    (6, [2938, 5078, 1984]),
    (7, [3189, 5015, 1796]),
    (8, [3432, 4954, 1614]),
    (9, [3667, 4896, 1438]),
    (10, [3894, 4839, 1267]),
    (11, [4114, 4784, 1102]),
    (12, [4328, 4731, 942]),
    (13, [4535, 4679, 786]),
    (14, [4736, 4629, 636]),
    (15, [4931, 4580, 489]),
    (16, [5120, 4533, 347]),
    (17, [5304, 4487, 209]),
    (18, [5468, 4430, 102]),
    (20, [5666, 4237, 96]),
    (21, [5758, 4148, 94]),
    (23, [5928, 3983, 89]),
    (25, [6083, 3832, 85]),
    (26, [6155, 3762, 83]),
];

/// Maximum simultaneous long notes, smoothed from the same corpus
/// (single-chart high levels are noisy: 15 -> 0, 26 -> 5). Below 14
/// real charts have no holds at all; above it 2..5 can overlap.
const LEVEL_HOLD_MAX: &[(u32, usize)] = &[
    (1, 0),
    (2, 0),
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 0),
    (11, 0),
    (12, 0),
    (13, 0),
    (14, 2),
    (15, 2),
    (16, 2),
    (17, 2),
    (18, 3),
    (20, 3),
    (21, 3),
    (23, 4),
    (25, 4),
    (26, 5),
];

/// Level-independent coverage targets: the kept real charts leave ~8% of
/// their 1-second windows empty and their longest silent run averages ~4-5 s
/// (means across the 158 kept charts; single-chart high levels reach 24 s
/// and are the "clearly above/below" cases rejected by
/// `tools/analyze_levels.py`). Level 1 is deliberately sparser, matching its
/// 0.31 observed empty rate.
const EMPTY_1S: f64 = 0.08;
const L1_EMPTY_1S: f64 = 0.30;
const MAX_EMPTY_S: f64 = 5.0;
/// The user asked for a more *active* use of 对称 / 等距 / 阶梯: the corpus
/// rates measured by `tools/analyze_patterns.py` are multiplied by this when
/// deciding whether an equal-gap run becomes a stair / symmetric run / mirror
/// chord. Density and note counts stay exactly at the level's reference.
const PATTERN_EMPHASIS: f64 = 1.5;

#[derive(Debug, Clone, Copy)]
struct LevelStats {
    density: f64, p2: f64, p3: f64, hold: f64, hold_ms: f64,
    /// Phrase-spacing weights for 1 / 2 / 4 grid steps (see LEVEL_GAP_W).
    gap_w: [u32; 3],
    empty_1s: f64,
    max_empty_s: f64,
    hold_max: usize,
}

/// Style for a requested difficulty. Levels absent from the reference packs
/// interpolate between neighbours; beyond 26 the last measured style is held
/// (the reference data stops there), so 27..99 do not invent a harder chart.
fn stats_for(difficulty: u32) -> LevelStats {
    let lv = difficulty.max(1).min(99);
    let row = |i: usize| -> (f64, LevelStats) {
        let &(l, d, p2, p3, h, hm) = &LEVEL_STATS[i];
        (l as f64, LevelStats {
            density: d, p2, p3, hold: h, hold_ms: hm,
            gap_w: LEVEL_GAP_W[i].1,
            empty_1s: if l == 1 { L1_EMPTY_1S } else { EMPTY_1S },
            max_empty_s: MAX_EMPTY_S,
            hold_max: LEVEL_HOLD_MAX[i].1,
        })
    };
    let (l0, a) = row(0);
    if lv as f64 <= l0 { return a }
    let last = LEVEL_STATS.len() - 1;
    let (ln, b) = row(last);
    if lv as f64 >= ln { return b }
    for i in 1..LEVEL_STATS.len() {
        let (li, s) = row(i);
        if lv as f64 <= li {
            let (lp, p) = row(i - 1);
            let f = (lv as f64 - lp) / (li - lp);
            let mix = |x: f64, y: f64| x + (y - x) * f;
            return LevelStats {
                density: mix(p.density, s.density),
                p2: mix(p.p2, s.p2),
                p3: mix(p.p3, s.p3),
                hold: mix(p.hold, s.hold),
                hold_ms: mix(p.hold_ms, s.hold_ms),
                gap_w: [0, 1, 2].map(|j| {
                    (p.gap_w[j] as f64 + (s.gap_w[j] as f64 - p.gap_w[j] as f64) * f)
                        .round().max(1.0) as u32
                }),
                empty_1s: mix(p.empty_1s, s.empty_1s),
                max_empty_s: mix(p.max_empty_s, s.max_empty_s),
                hold_max: if f < 0.5 { p.hold_max } else { s.hold_max },
            };
        }
    }
    b
}

/// One note on the 1/192-measure grid. `hold_end` is set for the long notes
/// (written as a paired 51..57 channel); its share comes from `LevelStats`.
#[derive(Debug, Clone, Copy)]
struct Planned {
    slot: u32,
    lane: usize,
    hold_end: Option<u32>,
}

fn hash32(k: usize, s: f32) -> u32 {
    let mut h = (k as u64).wrapping_mul(2_654_435_761) ^ ((s * 1000.0) as u64);
    h ^= h >> 16;
    (h & 0xffff) as u32
}

/// 1st-order hand-transition weights: delta 0..6 between the base lanes of
/// consecutive note times in the 158 kept OJN charts (69389 pairs,
/// normalised to 1000). Delta 1 (right) and 6 (left) are the mild favourites -- the
/// "hand-off" feel -- while a uniform stride cycled the seven lanes
/// mechanically.
const LANE_DELTA_W: [u32; 7] = [148, 172, 143, 118, 121, 131, 165];
/// Interval 1..6 between the two lowest lanes of real 2+-note chords (18249
/// chords in the 158 kept charts, normalised to 1000): adjacent / near-adjacent hand shapes
/// dominate. Any 1..6 is coprime with 7, so a chord's notes always land on
/// distinct lanes.
const CHORD_STEP_W: [u32; 6] = [146, 287, 213, 187, 90, 76];

/// Pattern statistics of the same 158 kept OJN charts (playable lanes only),
/// measured by `tools/analyze_patterns.py` and checked by `verify_chartgen.py`:
/// 46.01% of consecutive note gaps repeat the previous gap (等距), 10.63% of
/// equal-gap runs are constant-step stairs (阶梯), 3.89% are mirror-symmetric
/// runs, and 25.66% of chords are left/right mirror-symmetric (对称). The stair
/// step histogram below is over deltas 1..6 on the 7 lanes. These are the
/// corpus baselines; `PATTERN_EMPHASIS` lifts their actual use in generated
/// charts so the shapes are used more actively than in the average chart.
const STAIR_RATE: f64 = 0.1063;
const SYM_RUN_RATE: f64 = 0.0389;
const SYM_CHORD_RATE: f64 = 0.2566;
const STAIR_STEP_W: [u32; 6] = [262, 55, 33, 32, 30, 181];
/// Equal-gap phrase spacing in 1/4-beat grid steps: 1 (1/16), 2 (1/8) and
/// 4 (1/4). Per-level weights live in `LEVEL_GAP_W` (measured by
/// `tools/analyze_levels.py`); every cell fills one contiguous run on this
/// lattice, which is how real charts get 46% equal gaps.
const PHRASE_GAPS: [i64; 3] = [1, 2, 4];

fn mirror_lane(l: usize) -> usize { 6 - l }

fn weighted_pick(h: u32, w: &[u32]) -> usize {
    let total: u32 = w.iter().sum();
    let mut r = h % total;
    for (i, &x) in w.iter().enumerate() {
        if r < x { return i }
        r -= x;
    }
    w.len() - 1
}

/// One note, one audible instrument onset. Real O2JAM charts fire a
/// keysound for every note; the keysound's leading silence is ~0.2 ms (99%
/// under 20 ms), so the note time *is* the sound's onset. A generated chart
/// has no keysounds, so the closest approximation is to place each note on a
/// detected onset from the song and emit that onset's time (BMS 1/192-measure
/// slots quantise it by at most a few ms, inside the 20 ms tolerance).
///
/// Candidate points are the 1/4-beat grid cells that carry an onset; the
/// grid phase comes from `beat_phase`, fitted to onsets without any metrical
/// accent template. This is what lets a halftime / 6-step pulse or an odd
/// offbeat lead the chart instead of a 4/4 downbeat template laid over it.
/// Bar-cell budgets keep the level's density and the corpus's even spacing
/// (PHRASE_GAPS / lattice phrases), but a cell with no onsets gets no notes:
/// no "fill" notes in silent passages and no energy-driven density valleys.
///
/// Returns (grid time, onset strength, onset time). `plan_lanes` uses the
/// clean grid times for equal-gap motif detection; the writer uses the onset
/// time so the keypress coincides with the instrument.
const CELL_STEPS: i64 = 16;

fn plan_times(a: &Analysis, st: LevelStats, bpm: f32, phase: f64, end_ms: f64,
              scale: f64) -> Vec<(f64, f32, f64)> {
    let avg = 1.0 + st.p2 + st.p3;
    let budget = (st.density * end_ms / 1000.0 / avg * scale).max(8.0) as usize;
    let grid = 15_000.0 / bpm.max(1.0) as f64;
    let g_end = ((end_ms - phase) / grid).ceil().max(0.0) as i64;
    let n_cells = ((g_end + CELL_STEPS - 1) / CELL_STEPS).max(1) as usize;
    // Strongest onset snapped to each 1/4-beat grid point: (strength, time).
    let mut node: std::collections::BTreeMap<i64, (f32, f64)> = std::collections::BTreeMap::new();
    let mut energy = vec![0f64; n_cells];
    let mut node_count = vec![0usize; n_cells];
    for &(t, s) in &a.onsets {
        if t < phase || t >= end_ms || s < 0.08 { continue }
        let g = ((t - phase) / grid).round() as i64;
        if g < 0 || g >= g_end { continue }
        let d = (t - (phase + g as f64 * grid)).abs();
        if d > grid * 0.4 { continue }
        let c = (g / CELL_STEPS) as usize;
        energy[c] += s as f64;
        match node.get(&g) {
            Some(&(old, _)) if old >= s => {}
            _ => {
                if !node.contains_key(&g) { node_count[c] += 1; }
                node.insert(g, (s, t));
            }
        }
    }
    let mean_e = energy.iter().sum::<f64>() / n_cells.max(1) as f64;
    // The corpus's body is nearly flat (32-bin mean profile 1.05..1.12) with
    // only the first and last eighth tapered; onset energy and note count
    // correlate just 0.248 there. Let energy contribute only 15% instead of
    // 65%, which used to cut visible 8-second valleys down to 0.23x.
    let weights: Vec<f64> = (0..n_cells).map(|c| {
        if node_count[c] == 0 { return 0.0 }
        let r = if mean_e > 0.0 { (energy[c] / mean_e).min(2.0) } else { 1.0 };
        0.85 + 0.15 * r
    }).collect();
    let wsum: f64 = weights.iter().sum();
    let cap = CELL_STEPS as usize;
    let mut wants = vec![0usize; n_cells];
    if wsum > 0.0 {
        for c in 0..n_cells {
            if weights[c] > 0.0 {
                wants[c] = ((budget as f64 * weights[c] / wsum).round() as usize)
                    .min(cap.min(node_count[c]));
            }
        }
    }
    // Clamping changes the total: move single notes between cells by their
    // marginal weight until the level's density is met, never past a cell's
    // number of audible onsets.
    let mut total: usize = wants.iter().sum();
    let mut guard = 0usize;
    while total != budget && guard < budget + n_cells {
        let mut best: Option<(usize, bool, f64)> = None;
        for c in 0..n_cells {
            if weights[c] <= 0.0 { continue }
            let hi = cap.min(node_count[c]);
            if total < budget && wants[c] < hi {
                let p = weights[c] / (1 + wants[c]) as f64;
                if best.map_or(true, |(_, _, q)| p > q) { best = Some((c, true, p)); }
            } else if total > budget && wants[c] > 0 {
                let p = -(weights[c] / wants[c] as f64);
                if best.map_or(true, |(_, _, q)| p > q) { best = Some((c, false, p)); }
            }
        }
        let Some((c, add, _)) = best else { break };
        if add { wants[c] += 1; total += 1; } else { wants[c] -= 1; total -= 1; }
        guard += 1;
    }
    // No metrical floor: a grid point with no onset is worth nothing.
    let val = |g: i64| -> f32 { node.get(&g).map(|x| x.0).unwrap_or(0.0) };
    let mut out = Vec::with_capacity(budget);
    for c in 0..n_cells {
        let want = wants[c];
        if want == 0 { continue }
        let g0 = c as i64 * CELL_STEPS;
        let g1 = g0 + CELL_STEPS;
        // A four-bar phrase shares one spacing, so neighbouring cells keep
        // the same equal-gap run instead of breaking it at every bar line.
        let h = hash32(c / 4, energy[c] as f32);
        let d = PHRASE_GAPS[weighted_pick(h, &st.gap_w)];
        // Cell starts are multiples of CELL_STEPS and d divides it, so the
        // lattice offset is relative to the cell start. A four-cell group
        // shares d, but each cell picks its own best offset and window from
        // its onsets rather than a 16-step accent table.
        let mut best_off = 0i64;
        let mut best_sum = -1.0f64;
        for off in 0..d {
            let mut sum = 0.0f64;
            let mut g = g0 + off;
            while g < g1 { sum += val(g) as f64; g += d; }
            if sum > best_sum { best_sum = sum; best_off = off; }
        }
        let mut lat: Vec<i64> = Vec::new();
        let mut g = g0 + best_off;
        while g < g1 { lat.push(g); g += d; }
        // Prefer the longest unbroken run of sounded lattice steps: that is
        // the equal-gap (等距) phrase the corpus measures. A gap in the
        // lattice breaks the run even if its grid points are refilled later,
        // and the phrase is grown only at that run's two ends.
        let mut seg_start = 0usize;
        let mut seg_len = 0usize;
        let mut cur = 0usize;
        for (i, &g) in lat.iter().enumerate() {
            if node.contains_key(&g) { cur += 1; }
            else { cur = 0; }
            if cur > seg_len { seg_len = cur; seg_start = i + 1 - cur; }
        }
        let take = want.min(seg_len).min(lat.len());
        let mut bw = seg_start;
        let mut bs = -1.0f64;
        for start in seg_start..=(seg_start + seg_len - take) {
            let sum: f64 = (0..take).map(|i| val(lat[start + i]) as f64).sum();
            if sum > bs { bs = sum; bw = start; }
        }
        let mut chosen: Vec<i64> = lat[bw..bw + take].to_vec();
        if chosen.len() < want {
            // Grow the phrase at its two ends first: an extended contiguous
            // lattice window keeps the equal-gap run intact, whereas picking
            // the loudest leftover grid points scatters the phrase.
            let mut lo = bw;
            let mut hi = bw + take;
            while chosen.len() < want {
                let left = lo.checked_sub(1).and_then(|i| {
                    let g = lat[i]; node.contains_key(&g).then_some((g, val(g)))
                });
                let right = if hi < lat.len() {
                    let g = lat[hi]; node.contains_key(&g).then_some((g, val(g)))
                } else { None };
                match (left, right) {
                    (Some((_, a)), Some((h, b))) if b > a => { chosen.push(h); hi += 1; }
                    (Some((g, _)), _) => { chosen.push(g); lo -= 1; }
                    (None, Some((h, _))) => { chosen.push(h); hi += 1; }
                    _ => break,
                }
            }
            if chosen.len() < want {
                let mut extra: Vec<(i64, f32)> = (g0..g1)
                    .filter(|g| !chosen.contains(g) && node.contains_key(g))
                    .map(|g| (g, val(g))).collect();
                extra.sort_by(|x, y| y.1.partial_cmp(&x.1).unwrap().then(x.0.cmp(&y.0)));
                for (g, _) in extra {
                    if chosen.len() >= want { break }
                    chosen.push(g);
                }
            }
        }
        // `extra` and the window above only ever pick sounded grid points,
        // so every emitted note already has an instrument sound behind it.
        chosen.sort_unstable();
        for g in chosen {
            let gt = phase + g as f64 * grid;
            // Emit the instrument's onset time, not the grid time. The
            // snapped onset is at most 0.4 grid away, so `plan_notes_once`
            // can recover the planning grid from the note via `round`; the
            // structural metrics use that grid, the keysound tolerance uses
            // this time, and clamping the move to 20 ms would break the
            // alignment on slow songs (grid grows as 15000/BPM).
            let t = node.get(&g).map(|x| x.1).unwrap_or(gt);
            out.push((gt, val(g), t));
        }
    }
    out
}


/// Choose long notes after the taps/chords are laid down. The share is exactly
/// `st.hold * notes`, but the *positions* follow the song's sections: intro /
/// verse / outro and low-onset-strength, sustained-energy passages are
/// preferred over a dense chorus. A hold is only kept when no note (including
/// the LN tail slot) on its lane falls inside its span, and no more than
/// `st.hold_max` holds overlap at once (the corpus's 同时出现的长音符数量).
fn add_holds(out: &mut Vec<Planned>, cands: &[(usize, f32)], a: &Analysis,
             st: LevelStats, slots: u32, hold_slots: u32, slot_ms: f64) {
    let want = (st.hold * out.len() as f64).round() as usize;
    if want == 0 || st.hold_max == 0 { return }
    let n = a.section_energy.len().max(1);
    let mut scored: Vec<(f64, usize)> = cands.iter().map(|&(idx, s)| {
        let t = out[idx].slot as f64 * slot_ms;
        let seg = ((t / SEG_MS) as usize).min(n - 1);
        let e = a.section_energy.get(seg).copied().unwrap_or(0.0) as f64;
        let score = hold_section_weight(section_kind(seg, n, &a.section_energy))
            * (0.35 + 0.65 * e) * (1.0 - 0.6 * (s as f64).min(1.0));
        (score, idx)
    }).collect();
    scored.sort_by(|x, y| y.0.partial_cmp(&x.0).unwrap().then(x.1.cmp(&y.1)));
    let score_order: Vec<usize> = scored.iter().map(|&(_, i)| i).collect();
    let mut time_order: Vec<usize> = score_order.clone();
    time_order.sort_by_key(|&i| out[i].slot);
    // First best-scoring windows, then a chronological pass to fill the
    // remaining share without letting one loud passage consume the whole
    // concurrent-hold budget.
    let mut spans: Vec<(u32, u32)> = Vec::new();
    let mut placed = 0usize;
    for order in [&score_order, &time_order] {
        for &idx in order {
            if placed >= want { break }
            if out[idx].hold_end.is_some() { continue }
            let slot = out[idx].slot;
            let lane = out[idx].lane;
            let end = (slot + hold_slots).min((slot / slots + 1) * slots - 1);
            if end <= slot + 1 { continue }
            if out.iter().any(|q| q.lane == lane && q.slot > slot && q.slot <= end) { continue }
            // `spans` is in placement order, not time order (the scoring pass
            // comes first), so simply counting holds active at `slot` misses
            // holds that start later but still overlap this span. Probe every
            // point where the active count can rise inside [slot, end).
            let mut probe = vec![slot];
            for &(s, _) in &spans { if s > slot && s < end { probe.push(s); } }
            if probe.iter().any(|&p| {
                1 + spans.iter().filter(|&&(s, e)| s <= p && e > p).count() > st.hold_max
            }) { continue }
            out[idx].hold_end = Some(end);
            spans.push((slot, end));
            placed += 1;
        }
    }
}

/// Lane sets for every note time. Baseline is the measured hand-transition
/// and chord-interval distribution; on top of that the reference charts'
/// 对称 / 等距 / 阶梯 patterns are reproduced. The level's chord budget is
/// spent on the strongest onsets and broken up into runs of at most two,
/// leaving stretches of single presses for the equal-gap runs. Mirror-
/// symmetric chords about lane 3 and constant-step stairs / mirror-
/// symmetric runs are placed at `PATTERN_EMPHASIS` times their corpus
/// rates (更积极的使用对称/等距/阶梯).
/// Runs that are not patterned have an accidental constant-delta stair
/// broken, so the final rates match the reference instead of doubling it.
fn plan_lanes(times: &[(f64, f32, f64)], st: LevelStats, grid: f64) -> Vec<Vec<usize>> {
    // Simultaneous notes fire several keysounds at once (97% of reference
    // chords use different samples), which is exactly when the player cannot
    // tell which sound the keypress belongs to. Put the level's chord budget
    // on the *strongest* instrument onsets only and keep runs short, so the
    // single presses in between each carry one audible sound apiece.
    let n = times.len();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| times[b].1.partial_cmp(&times[a].1).unwrap().then(a.cmp(&b)));
    let n3 = (st.p3 * n as f64).round() as usize;
    let n2 = (st.p2 * n as f64).round() as usize;
    let mut counts = vec![1usize; n];
    for (i, &k) in order.iter().enumerate() {
        if i < n3 { counts[k] = 3; }
        else if i < n2 { counts[k] = 2; }
    }
    // No more than two chords back to back: 70% of reference runs are
    // length 1 and >=4 is under 9%, yet high levels still need their chord
    // share to reach the reference density.
    for k in 2..n {
        if counts[k - 2] >= 2 && counts[k - 1] >= 2 && counts[k] >= 2 { counts[k] = 1; }
    }
    let mut lanes: Vec<Vec<usize>> = Vec::with_capacity(times.len());
    let mut prev_base = 0usize;
    for (k, &(_, s, _)) in times.iter().enumerate() {
        let hh = hash32(k, s);
        let count = counts[k];
        let delta = weighted_pick(hh.wrapping_mul(2_654_435_761), &LANE_DELTA_W);
        let base = (prev_base + delta) % 7;
        prev_base = base;
        if count == 1 {
            lanes.push(vec![base]);
        } else {
            let stride = 1 + weighted_pick(hh.rotate_right(7) ^ k as u32, &CHORD_STEP_W);
            let h = hh.wrapping_mul(7_189_936) ^ (k as u32).wrapping_mul(3_812_015_801);
            if (h % 10000) as f64 / 10000.0 < (SYM_CHORD_RATE * PATTERN_EMPHASIS).min(0.6) {
                // Mirror-symmetric simultaneous press: (l, 6-l), with the
                // centre lane added for a 3-note chord.
                let mut l = ((h >> 8) % 7) as usize;
                if l == 3 { l = 0; }
                let mut set = vec![l];
                if count == 3 { set.push(3); }
                set.push(mirror_lane(l));
                lanes.push(set);
            } else {
                let mut set = Vec::with_capacity(count);
                for j in 0..count { set.push((base + j * stride) % 7); }
                // The plain interval stride also produces mirror chords by
                // chance; break those so the total stays at the emphasised
                // target instead of overshooting it.
                let mirrored: std::collections::HashSet<usize> =
                    set.iter().map(|&l| mirror_lane(l)).collect();
                if set.iter().copied().collect::<std::collections::HashSet<usize>>() == mirrored {
                    let mut l = (base + (count - 1) * stride + 1) % 7;
                    while set.contains(&l) { l = (l + 1) % 7; }
                    if let Some(last) = set.last_mut() { *last = l; }
                }
                lanes.push(set);
            }
        }
    }
    let eps = grid * 0.05;
    let mut motifs: std::collections::HashMap<(usize, u32), Vec<usize>> =
        std::collections::HashMap::new();
    let mut k = 0usize;
    let mut run_id = 0usize;
    while k < times.len() {
        if lanes[k].len() != 1 || k + 1 >= times.len() || lanes[k + 1].len() != 1 {
            k += 1;
            continue;
        }
        let gap = times[k + 1].0 - times[k].0;
        if gap <= 0.0 || gap > 2.0 * grid + eps { k += 1; continue }
        let mut j = k;
        while j + 1 < times.len() && lanes[j + 1].len() == 1
            && (times[j + 1].0 - times[j].0 - gap).abs() <= eps { j += 1; }
        let len = j - k + 1;
        if len >= 3 {
            let h = hash32(run_id, gap as f32).wrapping_mul(2_654_435_761);
            run_id += 1;
            let r = (h % 10000) as f64 / 10000.0;
            let stair_rate = (STAIR_RATE * PATTERN_EMPHASIS).min(0.35);
            let sym_rate = (SYM_RUN_RATE * PATTERN_EMPHASIS).min(0.15);
            if r < stair_rate {
                let step = 1 + weighted_pick(h.rotate_right(5), &STAIR_STEP_W);
                let key = (len, step as u32);
                // Reuse a motif for a repeated phrase (写谱入门: 复制整组
                // 音符快速复用重复乐句), rather than re-rolling every run.
                let seq = motifs.entry(key).or_insert_with(|| {
                    let start = ((h >> 6) % 7) as i64;
                    let dir = if h & 1 == 0 { 1i64 } else { -1i64 };
                    (0..len).map(|i| {
                        (start + dir * i as i64 * step as i64).rem_euclid(7) as usize
                    }).collect()
                }).clone();
                for (i, &l) in seq.iter().enumerate() { lanes[k + i] = vec![l]; }
            } else if r < stair_rate + sym_rate {
                // Symmetric run: the tail mirrors the head about lane 3.
                let start = ((h >> 6) % 7) as i64;
                let step = 1 + weighted_pick(h.rotate_right(5), &STAIR_STEP_W);
                let half = (len + 1) / 2;
                for i in 0..len {
                    let q = if i < half { i } else { len - 1 - i };
                    let l = (start + q as i64 * step as i64).rem_euclid(7) as usize;
                    lanes[k + i] = vec![if i < half { l } else { mirror_lane(l) }];
                }
            } else {
                let seq: Vec<usize> = (k..=j).map(|i| lanes[i][0]).collect();
                let dl: Vec<usize> = (1..seq.len()).map(|i| (seq[i] + 7 - seq[i - 1]) % 7).collect();
                if dl.iter().all(|&x| x == dl[0]) && dl[0] != 0 {
                    let mid = len / 2;
                    lanes[k + mid] = vec![(seq[mid] + 1) % 7];
                }
            }
            k = j + 1;
        } else {
            k += 1;
        }
    }
    lanes
}

fn plan_notes_once(a: &Analysis, st: LevelStats, bpm: f32, end_ms: f64,
                   slots: u32, slot_ms: f64, scale: f64) -> Vec<Planned> {
    let times = plan_times(a, st, bpm, a.beat_phase_ms, end_ms, scale);
    let grid = 15_000.0 / bpm.max(1.0) as f64;
    let lanes = plan_lanes(&times, st, grid);
    let hold_slots = (st.hold_ms / slot_ms.max(0.1)).round().max(2.0) as u32;
    let mut out: Vec<Planned> = Vec::with_capacity(times.len() * 2);
    let mut cands: Vec<(usize, f32)> = Vec::new(); // single-note times, for holds
    let mut last_slot = -1i64;
    for (k, &(_, s, sound_ms)) in times.iter().enumerate() {
        // The keypress lands on the instrument's own onset, not on the
        // metrical grid point it was snapped to for phrase planning.
        let slot = (sound_ms / slot_ms).round().max(0.0) as i64;
        if slot == last_slot { continue }
        last_slot = slot;
        let before = out.len();
        for &lane in &lanes[k] {
            out.push(Planned { slot: slot as u32, lane, hold_end: None });
        }
        if lanes[k].len() == 1 && out.len() == before + 1 { cands.push((before, s)); }
    }
    add_holds(&mut out, &cands, a, st, slots, hold_slots, slot_ms);
    out
}

/// Some planned times collapse onto the same 1/192 slot, so the note count
/// can fall short of the reference density. Retry with a proportionally
/// larger time budget until the actual count is within 3% of the level's
/// observed notes/s (or four passes are spent).
fn plan_notes(a: &Analysis, st: LevelStats, bpm: f32, end_ms: f64,
              slots: u32, slot_ms: f64) -> Vec<Planned> {
    let target = (st.density * end_ms / 1000.0).max(8.0);
    let mut scale = 1.0;
    let mut result = Vec::new();
    for _ in 0..4 {
        let notes = plan_notes_once(a, st, bpm, end_ms, slots, slot_ms, scale);
        let n = notes.len() as f64;
        result = notes;
        if n >= target * 0.97 || n >= target { break }
        scale = (scale * (target / n.max(1.0)).min(2.0)).min(8.0);
    }
    result
}

/// Write one BMS chart. Returns the path, or None on I/O failure.
pub fn generate(song: &SongEntry, difficulty: u32, a: &Analysis) -> Option<PathBuf> {
    let dir = chart_dir();
    fs::create_dir_all(&dir).ok()?;
    let out = chart_path(song, difficulty);
    // Charts live in assets/chart, the audio/video in the song's folder.
    // Declaring absolute names lets bms.rs's resolve()/resolve_video() find
    // them without a folder glob or a copy of the (often large) video.
    // canonicalize keeps UNC / relative library roots from producing a
    // declaration that resolves against assets/chart by accident. Its
    // Windows `\\?\` verbatim prefix is stripped: Media Foundation's source
    // resolver is given a URL and rejects that form.
    let audio = fs::canonicalize(&song.path).unwrap_or_else(|_| song.path.clone());
    let audio = crate::library::strip_verbatim_prefix(&audio)
        .to_string_lossy().into_owned();
    let video = Path::new(&audio).with_extension("mp4").to_string_lossy().into_owned();

    // Measure grid: BMS times are measured in 4/4 bars at `bpm`, with
    // `MS_PER_MEASURE_NUM = 240000` (see bms.rs). 192 slots per measure gives
    // 1/192 measure resolution, finer than 1/16 notes at any tempo.
    let bpm = a.bpm_max.max(60.0).min(300.0);
    let measure_ms = 240_000.0 / bpm as f64;
    let slots = 192u32;
    let slot_ms = measure_ms / slots as f64;
    let end_ms = if a.duration_ms > 0.0 { a.duration_ms } else { 120_000.0 };
    let measures = ((end_ms / measure_ms).ceil() as u32).max(1).min(999);
    let st = stats_for(difficulty);
    let notes = plan_notes(a, st, bpm, end_ms, slots, slot_ms);

    // A UTF-8 BOM is an explicit encoding declaration: bms::decode_text
    // honours it instead of scoring the file as a legacy encoding, which
    // would mangle CJK titles and the absolute #WAV01 declaration.
    let mut s = String::from("\u{FEFF}// Generated by o2mania-rs chartgen (no keysounds)\n");
    s.push_str("#PLAYER 1\n");
    s.push_str(&format!("#TITLE {} [{}]\n", song.title.replace('\n', " "), difficulty));
    if !song.artist.is_empty() { s.push_str(&format!("#ARTIST {}\n", song.artist.replace('\n', " "))); }
    // A changing detected BPM is reported as the highest one; the chart
    // stays on that single tempo so the measure grid is exact for every note.
    s.push_str(&format!("#BPM {:.3}\n", bpm));
    s.push_str("#PLAYLEVEL "); s.push_str(&difficulty.to_string()); s.push('\n');
    s.push_str(&format!("#WAV01 {}\n", audio));
    // The BGA is recorded as the song's absolute `<stem>.mp4` path, as
    // requested; `resolve_video` also accepts other video extensions on the
    // same stem, but never scans the whole folder.
    s.push_str(&format!("#BMP01 {}\n", video));
    // Whole-song BGM on channel 01 and the video on channel 04, both from #000.
    s.push_str("#00001:01\n");
    s.push_str("#00004:01\n");
    // Note channels 11..17 are the 7 lanes; "02" has no #WAV definition so
    // hits are silent. Long notes use the paired 51..57 channels (#LNTYPE 1
    // default), two objects on the same lane: start and end.
    let note_id = "02";
    let mut by_measure: Vec<Vec<Planned>> = vec![Vec::new(); measures as usize + 1];
    for n in notes {
        let m = (n.slot / slots) as usize;
        if m < by_measure.len() { by_measure[m].push(n); }
    }
    for (m, evs) in by_measure.iter().enumerate() {
        if evs.is_empty() { continue }
        for lane in 0..7 {
            let mut cells = vec!["00"; slots as usize];
            let mut ln_cells: Option<Vec<&str>> = None;
            for n in evs.iter().filter(|n| n.lane == lane) {
                let p = (n.slot % slots) as usize;
                if let Some(e) = n.hold_end {
                    let c = ln_cells.get_or_insert_with(|| vec!["00"; slots as usize]);
                    c[p] = note_id;
                    if (e / slots) as usize == m { c[(e % slots) as usize] = note_id; }
                } else {
                    cells[p] = note_id;
                }
            }
            // The 11..17 row and the 51..57 row are independent: a lane whose
            // measure contains only a long note still needs its LN channel.
            if cells.iter().any(|c| *c != "00") {
                s.push_str(&format!("#{:03}{}:{}\n", m, 11 + lane, cells.concat()));
            }
            if let Some(c) = ln_cells {
                s.push_str(&format!("#{:03}{}:{}\n", m, 51 + lane, c.concat()));
            }
        }
    }
    fs::write(&out, s.as_bytes()).ok()?;
    Some(out)
}

/// Generate every requested difficulty that does not already exist, and
/// return all charts for the song (old + new). Used by the exporter's
/// "generate first" step; an interactive generation overwrites the requested
/// difficulties in place and never removes the others.
pub fn generate_many(song: &SongEntry, difficulties: &[u32]) -> Vec<PathBuf> {
    let a = analyze(&song.path);
    for &d in difficulties {
        let p = chart_path(song, d);
        if !p.is_file() { let _ = generate(song, d, &a); }
    }
    charts_for(song)
}

/// The `#WAV01` declaration of a generated chart, as a path. Charts in
/// `assets/chart` declare an absolute path to the source audio; exported
/// copies carry a bare filename (see `relative_declarations`).
pub fn generated_audio_path(chart: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(chart).ok()?;
    text.lines().find_map(|l| {
        l.trim().strip_prefix("#WAV01 ").map(|s| {
            // Declared names are absolute paths on the generating platform;
            // normalise separators before inspecting them.
            PathBuf::from(s.trim().replace('\\', "/"))
        })
    })
}

/// Filename of a generated chart's source audio. `collect_songs` uses it to
/// hide the now-redundant virtual song entry once its charts are in the list;
/// folding itself uses the full declaration path via `song_group_key`.
pub fn generated_source(chart: &SongEntry) -> Option<String> {
    if !is_generated_chart(chart) { return None }
    generated_audio_path(&chart.path)?
        .file_name().map(|n| n.to_string_lossy().into_owned())
}

/// Virtual song entry behind a generated chart. Once charts exist the virtual
/// song is hidden from the list, so right-click 重新生成 rebuilds it from the
/// chart's `#WAV01` declaration instead of looking it up in `app.songs`.
pub fn generated_song_entry(chart: &SongEntry) -> Option<SongEntry> {
    let audio = generated_audio_path(&chart.path)?;
    tags::song_entry(&audio, &chart.library)
}

pub fn is_generated_chart(chart: &SongEntry) -> bool {
    is_generated_chart_path(&chart.path)
}

/// Same test by path, for the exporter which holds `PathBuf`s rather than
/// `SongEntry`s. Charts in `assets/chart` keep absolute declarations so they
/// can find the audio/video in the song library; only exported copies need
/// the relative form.
pub fn is_generated_chart_path(p: &Path) -> bool {
    p.parent().is_some_and(|d| d == chart_dir())
        && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("bms"))
        && p.file_stem().is_some_and(|s| {
            let s = s.to_string_lossy();
            s.rsplit_once('_').is_some_and(|(_, d)| d.parse::<u32>().is_ok())
        })
}

/// Rewrite a generated chart's absolute `#WAVxx` / `#BMPxx` declarations to
/// bare file names, so an exported copy resolves them beside itself. The
/// exporter flattens every file into one subdirectory, and `bms.rs::resolve`
/// joins declarations onto the chart's own directory, so a bare name is the
/// correct relative path there. Relative declarations in ordinary BMS charts
/// are left alone.
pub fn relative_declarations(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let (body, eol) = match line.strip_suffix('\n') {
            Some(b) => (b.strip_suffix('\r').unwrap_or(b), "\n"),
            None => (line, ""),
        };
        let t = body.trim_start();
        let upper = t.to_ascii_uppercase();
        if (upper.starts_with("#WAV") || upper.starts_with("#BMP")) && t.len() > 5 {
            if let Some((head, name)) = body.split_once(' ') {
                // Declared names are absolute paths on the generating
                // platform; normalise separators before inspecting them.
                let norm = name.trim().replace('\\', "/");
                if crate::library::is_abs_path(Path::new(&norm)) {
                    if let Some(f) = Path::new(&norm).file_name() {
                        out.push_str(head);
                        out.push(' ');
                        out.push_str(&f.to_string_lossy().into_owned());
                        out.push_str(eol);
                        continue;
                    }
                }
            }
        }
        out.push_str(body);
        out.push_str(eol);
    }
    out
}

