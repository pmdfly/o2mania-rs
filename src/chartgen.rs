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
//! the project (63 OJN / 189 difficulty charts): `LEVEL_STATS` holds the
//! per-level note density, chord ratios and long-note share/length measured
//! from the playable lanes (OJN channels 2..=8), and `tools/verify_chartgen.py`
//! recomputes the table, reports the corpus rhythm/lane style and checks
//! generated charts against it (including the retry that keeps the real
//! density within 3% of the level's reference). Onsets are snapped to a
//! 1/4-beat grid; the onset envelope decides *which* grid points win inside
//! each 8-second segment, whose energy decides how many. Generated files
//! start with a UTF-8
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
    let Some((pcm, rate)) = tags::mono_pcm(path) else { return Analysis::default() };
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
    Analysis { bpm_max, onsets, duration_ms }
}

/// Per-level style measured from the playable notes of the supplied real OJN
/// packs (63 OJN / 189 difficulty charts, OJM audio, `.sr` and every other
/// example pack excluded). Fields are
/// (level, notes/s, chord>=2 ratio, chord>=3 ratio, hold share, hold ms):
/// note *starts* only (note_type 0/2) on OJN channels 2..=8 -- what
/// `chart::build` turns into `Note`s. Channels >= 9 are auto-played samples,
/// not playable lanes; counting them made every generated chart roughly 40%
/// denser than its reference. Values are 0.7 * level median + 0.3 * per-chart
/// linear fit, clamped to sane ranges; `tools/verify_chartgen.py` recomputes
/// and checks this table and reports the corpus rhythm/lane statistics.
///
/// This replaces both the retired `1.017 + 0.4824 * level` curve (fitted to
/// the OJN header's `note_counts`, which undercounts played notes) and the
/// previous `LEVEL_STATS` (fitted with auto samples included). Low levels are
/// now genuinely sparse: ~1.4 notes/s, no chords, no long notes.
const LEVEL_STATS: &[(u32, f64, f64, f64, f64, f64)] = &[
    (1, 1.3879, 0.0746, 0.0, 0.0, 403.0),
    (2, 2.0228, 0.0456, 0.0, 0.0, 400.0),
    (3, 2.3959, 0.0822, 0.0001, 0.0001, 397.0),
    (4, 2.8153, 0.0630, 0.0046, 0.0010, 394.0),
    (5, 3.1712, 0.0727, 0.0061, 0.0018, 391.0),
    (6, 3.8717, 0.1473, 0.0140, 0.0026, 388.0),
    (7, 4.3217, 0.1938, 0.0186, 0.0035, 384.0),
    (8, 4.8245, 0.2172, 0.0200, 0.0043, 381.0),
    (9, 4.9371, 0.2671, 0.0350, 0.0052, 378.0),
    (10, 5.9836, 0.3110, 0.0288, 0.0060, 375.0),
    (11, 6.2260, 0.2842, 0.0270, 0.0069, 372.0),
    (12, 6.7613, 0.3199, 0.0484, 0.0077, 369.0),
    (13, 7.6945, 0.3574, 0.0809, 0.0086, 366.0),
    (14, 6.9842, 0.5177, 0.1302, 0.0678, 414.0),
    (15, 8.5768, 0.4615, 0.0671, 0.0103, 360.0),
    (16, 8.6735, 0.5015, 0.1233, 0.0251, 331.0),
    (17, 7.8674, 0.3485, 0.0613, 0.0690, 229.0),
    (18, 9.3040, 0.4992, 0.1024, 0.0626, 357.0),
    (20, 8.5380, 0.4587, 0.0692, 0.0844, 273.0),
    (21, 10.1060, 0.6456, 0.2013, 0.0454, 270.0),
    (23, 10.3328, 0.5040, 0.1619, 0.1051, 199.0),
    (25, 10.5686, 0.4928, 0.0772, 0.0860, 245.0),
    (26, 11.0372, 0.5361, 0.1709, 0.0774, 212.0),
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

/// 8-second segments: real playable charts fill 97% of them, so each gets its
/// own (energy-modulated) note budget and onset strength only chooses *which*
/// grid points win.
const SEG_MS: f64 = 8000.0;

fn hash32(k: usize, s: f32) -> u32 {
    let mut h = (k as u64).wrapping_mul(2_654_435_761) ^ ((s * 1000.0) as u64);
    h ^= h >> 16;
    (h & 0xffff) as u32
}

/// Real OJN charts put ~71% of adjacent note times 1/4 or 1/2 beat apart
/// (playable lanes of the 189 supplied difficulty charts); only ~22% of notes
/// sit on the odd 1/4-beat positions. Snap candidates to that grid instead
/// of quantising raw onset times onto the 1/192-measure slots, which used to
/// scatter notes across off-grid 1/48-beat positions. The grid is 12 slots
/// of the 192-slot measure, i.e. `15000 / bpm` ms.
///
/// Each 8-second segment gets its own budget, modulated by its onset energy
/// (real packs cover 97% of segments with a ~0.34 density CV), so a loud
/// chorus is denser without consuming the whole difficulty budget. Onset
/// strength still decides *which* grid points win inside a segment; sparse
/// segments are filled on the same grid, half-beat positions first.
fn plan_times(a: &Analysis, st: LevelStats, bpm: f32, end_ms: f64,
              scale: f64) -> Vec<(f64, f32)> {
    let avg = 1.0 + st.p2 + st.p3;
    let budget = (st.density * end_ms / 1000.0 / avg * scale).max(8.0) as usize;
    let segs = ((end_ms / SEG_MS).ceil() as usize).max(1);
    let grid = 15_000.0 / bpm.max(1.0) as f64;
    let bounds: Vec<(f64, f64, i64, i64)> = (0..segs).map(|seg| {
        let a0 = seg as f64 * SEG_MS;
        let a1 = ((seg + 1) as f64 * SEG_MS).min(end_ms);
        (a0, a1, (a0 / grid).ceil() as i64, (a1 / grid).ceil() as i64)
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
                let g = (t / grid).round() as i64;
                if g >= g0 && g < g1 {
                    let v = s * if g % 2 == 0 { 1.35 } else { 1.0 };
                    let e = score.entry(g).or_insert(0.0);
                    if v > *e { *e = v; }
                }
            }
        }
        let mut cand: Vec<(i64, f32)> = score.into_iter().collect();
        cand.sort_by(|x, y| y.1.partial_cmp(&x.1).unwrap().then(x.0.cmp(&y.0)));
        cand.truncate(want);
        if cand.len() < want {
            let mut have: std::collections::HashSet<i64> =
                cand.iter().map(|&(g, _)| g).collect();
            let half_beat = (g0..g1).filter(|g| g % 2 == 0);
            let off_beat = (g0..g1).filter(|g| g % 2 != 0);
            for g in half_beat.chain(off_beat) {
                if cand.len() >= want { break }
                if have.insert(g) { cand.push((g, 0.25)); }
            }
        }
        let mut times: Vec<(f64, f32)> = cand.iter()
            .map(|&(g, s)| (g as f64 * grid, s)).collect();
        times.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap());
        out.extend(times);
    }
    out
}

fn plan_notes_once(a: &Analysis, st: LevelStats, bpm: f32, end_ms: f64,
                   slots: u32, slot_ms: f64, scale: f64) -> Vec<Planned> {
    let times = plan_times(a, st, bpm, end_ms, scale);
    let hold_slots = (st.hold_ms / slot_ms.max(0.1)).round().max(2.0) as u32;
    // Hold share is measured over *notes*. Holds only start on single-note
    // times (fraction 1 - p2) and each note time yields `avg` notes, so the
    // stride over single times is (1 - p2) / (share * avg).
    let avg = 1.0 + st.p2 + st.p3;
    let single_share = (1.0 - st.p2).max(0.05);
    let hold_every = (single_share / (st.hold.max(0.0001) * avg)).round().max(1.0) as usize;
    let mut lane_busy: [i64; 7] = [-1; 7];
    let mut out: Vec<Planned> = Vec::with_capacity(times.len() * 2);
    let mut last_slot = -1i64;
    let mut last_base = -1i64;
    let mut singles = 0usize;
    for (k, &(t, s)) in times.iter().enumerate() {
        let slot = (t / slot_ms).round().max(0.0) as i64;
        if slot == last_slot { continue }
        last_slot = slot;
        let hh = hash32(k, s);
        let d = hh % 1000;
        let count = if d < (st.p3 * 1000.0) as u32 { 3 }
                    else if d < (st.p2 * 1000.0) as u32 { 2 } else { 1 };
        // Hash-driven lanes: a fixed stride made the seven lanes cycle
        // mechanically. Stride 1..6 is coprime with 7, so a chord's notes
        // always land on distinct lanes while the pairings vary like the
        // real packs'. Same-lane repeats are allowed but rare (~6% there).
        let mut base = ((hh >> 3) as usize + k) % 7;
        if base as i64 == last_base && hh % 5 != 0 {
            base = (base + 1 + (hh >> 7) as usize % 6) % 7;
        }
        last_base = base as i64;
        let stride = (1 + hh % 6) as usize;
        let single = count == 1;
        let hold_time = single && singles % hold_every == hold_every / 3;
        if single { singles += 1; }
        for j in 0..count {
            let lane = (base + j * stride) % 7;
            // `>=` also blocks the hold's end slot: a tap or a new hold there
            // would collide with the LN tail object on the same lane.
            if lane_busy[lane] >= slot { continue }
            // Only single-note times, never a chord; a lane with a running
            // hold was already excluded above.
            let hold = hold_time && j == 0;
            let hold_end = if hold {
                let e = (slot as u32 + hold_slots).min((slot as u32 / slots + 1) * slots - 1);
                if e > slot as u32 + 1 {
                    lane_busy[lane] = e as i64;
                    Some(e)
                } else { None }
            } else { None };
            out.push(Planned { slot: slot as u32, lane, hold_end });
        }
    }
    out
}

/// Some planned times collapse onto the same 1/192 slot or onto a busy lane,
/// so the note count can fall short of the reference density. Retry with a
/// proportionally larger time budget until the actual count is within 3% of
/// the level's observed notes/s (or four passes are spent).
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

/// Remove every generated chart for this song (right-click 重新生成 replaces
/// the whole set, so a narrower difficulty list cannot leave stale charts).
pub fn delete_charts(song: &SongEntry) {
    for p in charts_for(song) { let _ = fs::remove_file(p); }
}

/// Generate every requested difficulty that does not already exist, and
/// return all charts for the song (old + new).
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

/// A generated chart carries `#WAV01 <audio filename>` naming its source.
/// Returns that filename so the select list can fold it back onto the song.
pub fn generated_source(chart: &SongEntry) -> Option<String> {
    if !is_generated_chart(chart) { return None }
    generated_audio_path(&chart.path)?
        .file_name().map(|n| n.to_string_lossy().into_owned())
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

