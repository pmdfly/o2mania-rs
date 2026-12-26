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
//! the project (63 OJN / 189 difficulty charts, minus the outlier charts
//! rejected by `tools/verify_chartgen.py`): `LEVEL_STATS` holds the per-level
//! note density, chord ratios and long-note share/length measured from the
//! playable lanes (OJN channels 2..=8), with density made monotone in level.
//! `tools/verify_chartgen.py` recomputes the table, reports the corpus
//! rhythm/lane style and checks generated charts against it (including the
//! retry that keeps the real density within 3% of the level's reference).
//! Onsets come from the non-vocal accompaniment (`tags::accompaniment_pcm`:
//! centre cancellation plus a kick/bass low-pass), so notes follow the
//! instruments rather than the lead vocal. They are snapped to a 1/4-beat
//! grid whose phase is fitted to the music's downbeats / backbeats; the
//! tiered `beat_weight` puts bar downbeats and beats 2/4 well above the
//! sixteenth positions. The onset envelope decides *which* grid points win
//! inside each 8-second segment, whose energy decides how many, and
//! contiguous constant-spacing phrases build the equal-gap runs real charts
//! are made of. Lanes
//! follow the real charts' hand-transition, chord-interval, stair, mirror
//! and equal-gap statistics (measured by `tools/analyze_patterns.py`), and
//! long notes go to intro / verse / outro windows of low onset strength but
//! sustained energy. Generated files start with a UTF-8
//! BOM so the BMS text decoder never guesses a legacy encoding and mangles
//! the absolute `#WAV01` declaration.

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

/// 8-second segments: real playable charts fill 97% of them, so each gets its
/// own (energy-modulated) note budget and onset strength only chooses *which*
/// grid points win.
const SEG_MS: f64 = 8000.0;

/// Weight of one 1/4-beat grid step inside a 4/4 bar (16 steps per bar).
/// Charting practice (and the music-theory references collected for this
/// generator) treats the bar's downbeat as the strongest accent and beats
/// 2/4 as the backbeat (snare / clap); the remaining quarter beats come
/// next, then eighth offbeats, then the weak sixteenth positions. The old
/// 1.4 / 1.2 / 0.9 tiers barely separated them, so downbeats and backbeats
/// now dominate both phase fitting and note selection.
fn beat_weight(g: i64) -> f32 {
    match g.rem_euclid(16) {
        0 => 3.2,       // bar downbeat
        4 | 12 => 2.6,  // backbeat: beats 2 and 4
        8 => 2.0,       // beat 3
        x if x % 2 == 0 => 0.85, // eighth-note offbeats
        _ => 0.35,      // weak sixteenth positions
    }
}

/// Fit the 1/4-beat grid's phase to the music instead of assuming a downbeat
/// at t=0 (silence, fade-ins and detection drift all shift the first beat).
/// For each candidate offset, onsets near a grid point vote with the same
/// tiered `beat_weight` used by note selection; the winning offset is what
/// `plan_times` uses as the grid origin.
fn beat_phase(onsets: &[(f64, f32)], bpm: f32) -> f64 {
    let grid = 15_000.0 / bpm.max(1.0) as f64; // 1/4 beat
    if onsets.is_empty() || grid <= 0.0 { return 0.0 }
    let mut best = (0.0f64, f64::NEG_INFINITY);
    for k in 0..24 {
        let p = grid * k as f64 / 24.0;
        let mut score = 0.0f64;
        for &(t, s) in onsets {
            let g = ((t - p) / grid).round() as i64;
            let r = (t - (p + g as f64 * grid)).abs();
            if r > grid * 0.4 { continue }
            let w = beat_weight(g) as f64;
            score += s as f64 * w * (1.0 - r / (grid * 0.4));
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
/// example pack excluded; 10 outlier charts removed by the verifier). Fields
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
    (1, 1.4110, 0.0081, 0.0, 0.0, 394.0),
    (2, 2.0554, 0.0515, 0.0, 0.0, 392.0),
    (3, 2.4941, 0.0963, 0.0, 0.0, 389.0),
    (4, 2.8591, 0.0628, 0.0045, 0.0005, 387.0),
    (5, 3.1832, 0.0725, 0.0061, 0.0014, 385.0),
    (6, 3.8809, 0.1471, 0.0141, 0.0023, 383.0),
    (7, 4.3521, 0.1972, 0.0177, 0.0032, 381.0),
    (8, 4.8280, 0.2170, 0.0203, 0.0041, 378.0),
    (9, 5.1936, 0.2822, 0.0372, 0.0051, 376.0),
    (10, 5.9815, 0.3107, 0.0291, 0.0060, 374.0),
    (11, 6.0864, 0.2458, 0.0307, 0.0069, 372.0),
    (12, 6.7536, 0.3196, 0.0489, 0.0078, 370.0),
    (13, 7.5594, 0.3426, 0.0816, 0.0087, 367.0),
    (14, 7.5594, 0.5174, 0.1308, 0.0680, 417.0),
    (15, 8.5607, 0.4612, 0.0678, 0.0106, 363.0),
    (16, 8.6546, 0.5011, 0.1240, 0.0255, 335.0),
    (17, 8.6546, 0.3481, 0.0621, 0.0695, 234.0),
    (18, 9.2795, 0.4988, 0.1033, 0.0631, 363.0),
    (20, 9.2795, 0.4583, 0.0702, 0.0851, 280.0),
    (21, 10.0730, 0.6451, 0.2024, 0.0462, 278.0),
    (23, 10.2942, 0.5035, 0.1631, 0.1060, 210.0),
    (25, 10.5244, 0.4922, 0.0785, 0.0871, 257.0),
    (26, 10.9902, 0.5356, 0.1723, 0.0785, 225.0),
];

#[derive(Debug, Clone, Copy)]
struct LevelStats { density: f64, p2: f64, p3: f64, hold: f64, hold_ms: f64 }

/// Style for a requested difficulty. Levels absent from the reference packs
/// interpolate between neighbours; beyond 26 the last measured style is held
/// (the reference data stops there), so 27..99 do not invent a harder chart.
fn stats_for(difficulty: u32) -> LevelStats {
    let lv = difficulty.max(1).min(99);
    let row = |i: usize| -> (f64, LevelStats) {
        let &(l, d, p2, p3, h, hm) = &LEVEL_STATS[i];
        (l as f64, LevelStats { density: d, p2, p3, hold: h, hold_ms: hm })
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
            return LevelStats {
                density: p.density + (s.density - p.density) * f,
                p2: p.p2 + (s.p2 - p.p2) * f,
                p3: p.p3 + (s.p3 - p.p3) * f,
                hold: p.hold + (s.hold - p.hold) * f,
                hold_ms: p.hold_ms + (s.hold_ms - p.hold_ms) * f,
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
/// consecutive note times in the outlier-filtered OJN playable lanes (101337
/// pairs). Delta 1 (right) and 6 (left) are the mild favourites -- the
/// "hand-off" feel -- while a uniform stride cycled the seven lanes
/// mechanically.
const LANE_DELTA_W: [u32; 7] = [125, 162, 146, 129, 135, 139, 165];
/// Interval 1..6 between the two lowest lanes of real 2+-note chords (19827
/// chords in the filtered corpus): adjacent / near-adjacent hand shapes
/// dominate. Any 1..6 is coprime with 7, so a chord's notes always land on
/// distinct lanes.
const CHORD_STEP_W: [u32; 6] = [149, 283, 208, 188, 92, 81];

/// Pattern statistics of the same 179 kept OJN charts (playable lanes only),
/// measured by `tools/analyze_patterns.py` and checked by `verify_chartgen.py`:
/// 48.09% of consecutive note gaps repeat the previous gap (等距), 10.70% of
/// equal-gap runs are constant-step stairs (阶梯), 3.88% are mirror-symmetric
/// runs, and 25.94% of chords are left/right mirror-symmetric (对称). The stair
/// step histogram below is over deltas 1..6 on the 7 lanes.
const STAIR_RATE: f64 = 0.1070;
const SYM_RUN_RATE: f64 = 0.0388;
const SYM_CHORD_RATE: f64 = 0.2594;
const STAIR_STEP_W: [u32; 6] = [280, 57, 40, 45, 33, 190];
/// Equal-gap phrase spacing in 1/4-beat grid steps: 1 (1/16), 2 (1/8) and
/// 4 (1/4). The weights are the real corpus's most common consecutive
/// gaps (15842 / 18185 / 8539 occurrences), measured by
/// `tools/analyze_patterns.py`. A phrase fills one contiguous run around a
/// strong-beat seed, which is how real charts get 48% equal gaps.
const PHRASE_GAP_W: [u32; 3] = [15842, 18185, 8539];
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

/// Real OJN charts put ~71% of adjacent note times 1/4 or 1/2 beat apart;
/// only ~22% of notes sit on the odd 1/4-beat positions. Candidates are
/// snapped to a 1/4-beat grid (`15000 / bpm` ms = 12 of the 192 slots per
/// measure) whose origin is `phase`, fitted to the music's downbeat /
/// backbeat in `beat_phase`. `beat_weight` makes bar downbeats and beats
/// 2/4 dominate the weak sixteenth positions by nearly an order of
/// magnitude (the "大幅提升" weighting).
///
/// Each 8-second segment gets its own budget, modulated by its onset energy
/// (real packs cover 97% of segments with a ~0.34 density CV), so a loud
/// chorus is denser without consuming the whole difficulty budget. Points
/// are filled as contiguous constant-spacing phrases (`PHRASE_GAPS`,
/// weighted by the corpus's gap histogram) seeded at the strongest
/// remaining onsets: that grows the equal-gap runs measured in the reference
/// charts (48% of consecutive gaps repeat the previous gap) instead of
/// scattering isolated notes. Grid points without an onset still carry
/// `0.25 * beat_weight / 3.2`, so strong-beat onsets always lead.
fn plan_times(a: &Analysis, st: LevelStats, bpm: f32, phase: f64, end_ms: f64,
              scale: f64) -> Vec<(f64, f32)> {
    let avg = 1.0 + st.p2 + st.p3;
    let budget = (st.density * end_ms / 1000.0 / avg * scale).max(8.0) as usize;
    let segs = ((end_ms / SEG_MS).ceil() as usize).max(1);
    let grid = 15_000.0 / bpm.max(1.0) as f64;
    let bounds: Vec<(f64, f64, i64, i64)> = (0..segs).map(|seg| {
        let a0 = seg as f64 * SEG_MS;
        let a1 = ((seg + 1) as f64 * SEG_MS).min(end_ms);
        (a0, a1, ((a0 - phase) / grid).ceil() as i64, ((a1 - phase) / grid).ceil() as i64)
    }).collect();
    let energies: Vec<f64> = bounds.iter().map(|&(a0, a1, _, _)| {
        a.onsets.iter()
            .filter(|&&(t, _)| t >= a0 && t < a1)
            .map(|&(_, s)| (s as f64).max(0.0)).sum()
    }).collect();
    let mean_e = energies.iter().sum::<f64>() / segs as f64;
    let mut wants: Vec<usize> = bounds.iter().zip(&energies).map(|(&(a0, a1, g0, g1), &e)| {
        let cap = (g1 - g0).max(1) as usize;
        let r = if mean_e > 0.0 { e / mean_e } else { 1.0 };
        let w = (budget as f64 * (a1 - a0) / end_ms * (0.6 + 0.8 * r)).round().max(1.0) as usize;
        w.min(cap)
    }).collect();
    let total: usize = wants.iter().sum();
    if total > 0 {
        for (w, &(_, _, g0, g1)) in wants.iter_mut().zip(&bounds) {
            let cap = (g1 - g0).max(1) as usize;
            *w = ((*w as f64 * budget as f64 / total as f64).round() as usize).clamp(1, cap);
        }
    }
    let mut out = Vec::with_capacity(budget);
    for (&(a0, a1, g0, g1), &want) in bounds.iter().zip(&wants) {
        if a1 <= a0 { continue }
        let mut score: std::collections::BTreeMap<i64, f32> = std::collections::BTreeMap::new();
        for &(t, s) in &a.onsets {
            if t >= a0 && t < a1 && s >= 0.08 {
                let g = ((t - phase) / grid).round() as i64;
                if g >= g0 && g < g1 {
                    let v = s * beat_weight(g);
                    let e = score.entry(g).or_insert(0.0);
                    if v > *e { *e = v; }
                }
            }
        }
        // Every grid point is a candidate: onset strength times its beat
        // weight where there is one, otherwise a small beat-weighted floor.
        // Genuine downbeat onsets outrank every fill-in point.
        let vals: Vec<(i64, f32)> = (g0..g1).map(|g| {
            (g, score.get(&g).copied().unwrap_or(0.25 * beat_weight(g) / 3.2))
        }).collect();
        let mut pool = vals.clone();
        pool.sort_by(|x, y| y.1.partial_cmp(&x.1).unwrap().then(x.0.cmp(&y.0)));
        let mut have: std::collections::HashSet<i64> = std::collections::HashSet::new();
        let mut cand: Vec<(i64, f32)> = Vec::with_capacity(want);
        let mut pi = 0usize;
        let mut phrase = 0usize;
        while cand.len() < want {
            while pi < pool.len() && have.contains(&pool[pi].0) { pi += 1 }
            if pi >= pool.len() { break }
            let seed = pool[pi].0;
            let h = hash32(phrase, seed as f32);
            phrase += 1;
            let d = PHRASE_GAPS[weighted_pick(h, &PHRASE_GAP_W)];
            // One phrase = a *contiguous* constant-spacing run around the
            // seed (never a strongest-first lattice, whose interleaved
            // phrases would break the equal gaps). Strong-beat onsets still
            // choose the seeds and the phrase spacing follows the corpus.
            let mut seq: Vec<i64> = Vec::new();
            for k in 0..16 {
                let g = seed + k as i64 * d;
                if g >= g1 || have.contains(&g) { break }
                seq.push(g);
            }
            for k in 1..16 {
                let g = seed - k as i64 * d;
                if g < g0 || have.contains(&g) { break }
                seq.push(g);
            }
            seq.sort_unstable();
            let valmap = |g: i64| vals[(g - g0) as usize].1;
            for g in seq {
                if cand.len() >= want { break }
                if have.insert(g) { cand.push((g, valmap(g))); }
            }
        }
        let mut times: Vec<(f64, f32)> = cand.iter()
            .map(|&(g, s)| (phase + g as f64 * grid, s)).collect();
        times.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap());
        out.extend(times);
    }
    out
}

/// Choose long notes after the taps/chords are laid down. The share is exactly
/// `st.hold * notes`, but the *positions* follow the song's sections: intro /
/// verse / outro and low-onset-strength, sustained-energy passages are
/// preferred over a dense chorus. A hold is only kept when no note (including
/// the LN tail slot) on its lane falls inside its span.
fn add_holds(out: &mut Vec<Planned>, cands: &[(usize, f32)], a: &Analysis,
             st: LevelStats, slots: u32, hold_slots: u32, slot_ms: f64) {
    let want = (st.hold * out.len() as f64).round() as usize;
    if want == 0 { return }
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
    let mut placed = 0usize;
    for (_, idx) in scored {
        if placed >= want { break }
        let slot = out[idx].slot;
        let lane = out[idx].lane;
        let end = (slot + hold_slots).min((slot / slots + 1) * slots - 1);
        if end <= slot + 1 { continue }
        if out.iter().any(|q| q.lane == lane && q.slot > slot && q.slot <= end) { continue }
        out[idx].hold_end = Some(end);
        placed += 1;
    }
}

/// Lane sets for every note time. Baseline is the measured hand-transition
/// and chord-interval distribution; on top of that the reference charts'
/// 对称 / 等距 / 阶梯 patterns are reproduced. Chords come in four-note
/// phrases so single-note stretches stay long enough for equal gaps,
/// 25.94% of chords become left/right mirror sets about lane 3, and
/// equal-gap single-note runs get a constant-step stair or a
/// mirror-symmetric run at the corpus rates.
/// Runs that are not patterned have an accidental constant-delta stair
/// broken, so the final rates match the reference instead of doubling it.
fn plan_lanes(times: &[(f64, f32)], st: LevelStats, grid: f64) -> Vec<Vec<usize>> {
    let mut lanes: Vec<Vec<usize>> = Vec::with_capacity(times.len());
    let mut prev_base = 0usize;
    for (k, &(_, s)) in times.iter().enumerate() {
        let hh = hash32(k, s);
        // Chords arrive in short phrases of four consecutive note times,
        // not scattered uniformly: leaving long single-note stretches is
        // what makes the equal-gap runs (等距) of real charts possible.
        // Mix the group index so short charts still hit the level's chord
        // ratios (consecutive `hash32` values alone are badly distributed
        // over the first few hundred groups).
        let phrase_h = hash32(k / 4, 1.0).wrapping_mul(2_654_435_761)
            ^ ((k / 4) as u32).wrapping_mul(3_812_015_801);
        let d = phrase_h % 1000;
        let count = if d < (st.p3 * 1000.0) as u32 { 3 }
                    else if d < (st.p2 * 1000.0) as u32 { 2 } else { 1 };
        let delta = weighted_pick(hh.wrapping_mul(2_654_435_761), &LANE_DELTA_W);
        let base = (prev_base + delta) % 7;
        prev_base = base;
        if count == 1 {
            lanes.push(vec![base]);
        } else {
            let stride = 1 + weighted_pick(hh.rotate_right(7) ^ k as u32, &CHORD_STEP_W);
            let h = hh.wrapping_mul(7_189_936) ^ (k as u32).wrapping_mul(3_812_015_801);
            if (h % 10000) as f64 / 10000.0 < SYM_CHORD_RATE {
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
                // chance; break those so the total stays at the corpus rate.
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
            if r < STAIR_RATE {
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
            } else if r < STAIR_RATE + SYM_RUN_RATE {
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
    for (k, &(t, s)) in times.iter().enumerate() {
        let slot = (t / slot_ms).round().max(0.0) as i64;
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

