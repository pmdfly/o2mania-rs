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
//! is the generator's point**, and the mechanic is instrument streams, not
//! "a note on any onset": a real O2JAM note refs one W-bank keysound, the
//! same ref fires at every place that instrument plays (87% of notes belong
//! to a ref used >= 2 times, 45% to >= 20), and 76.8% of refs live on one
//! lane (modal share 0.890) -- `tools/analyze_keysound_lanes.py`.
//! `stream_ids` clusters short-window timbre fingerprints into those
//! instruments; `plan_streams` binds each chosen stream to one lane and puts
//! a note at **every trigger** of it, at the onset's exact time (BMS
//! 1/192-measure slots quantise by a few ms, inside the 20 ms keysound
//! leading-silence tolerance). Chords are different streams sounding
//! together (96.9% of real chord times use different refs), so a single
//! press always has one identifiable instrument sound; density comes from
//! *which* streams a difficulty uses, not from a bar-cell budget or a
//! metrical accent template. 对称 means mirror lane pairs (1,7), (2,6),
//! (3,5) -- `mirror_chord_lanes` emits one or several of them, plus axis
//! lane 4 for an odd count, matching the corpus's `set(ls) == {6-x}`;
//! `apply_patterns` does the same for mirrored single-lane runs. The grid phase is still fitted to onsets alone
//! for pattern/rhythm checks, and `apply_patterns` adds the real charts'
//! stair / mirror / equal-gap shapes (used at `PATTERN_EMPHASIS` times the
//! corpus rates) on continuous single-lane runs. Long notes go to intro /
//! verse / outro windows of low onset strength but sustained energy.
//! Songs with a changing BPM keep the whole tempo map: `analyze` measures an
//! 8-second-segment tempo list and `TempoMap` converts onset times to BMS
//! 1/192-measure slots under the local tempo, emitting `#BPMxx` definitions
//! and channel-08 tempo objects that `bms.rs` integrates back to the same ms.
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

/// Parse the chart-level input box: any run of ASCII digits is one level.
/// The box itself only accepts digits and commas (`1,2,3` / `1，2，3`);
/// this parser stays tolerant of other separators because pasted text and
/// other callers can still hand it arbitrary strings.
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
    /// Detected tempo of each 8-second segment, folded into the song's tempo
    /// octave and with <4% neighbour jitter merged. `generate` turns this
    /// into a `TempoMap` so a song whose BPM changes gets BMS tempo events
    /// and a matching measure/slot time axis.
    pub bpm_segments: Vec<f32>,
    /// Onset times (ms) and normalised strength in 0..1.
    pub onsets: Vec<(f64, f32)>,
    /// Instrument streams per onset (parallel to `onsets`): the dominant
    /// instrument plus up to two others sounding at the same instant
    /// (-1 = none). Real O2JAM reuses one keysound ref at every place that
    /// instrument plays and keeps it on one lane (modal-lane share 0.890,
    /// H(lane|ref) 1.028 bits vs 2.796), while 96.9% of chord times fire
    /// *different* refs -- `tools/analyze_keysound_lanes.py`. Clusters are
    /// short-window timbre fingerprints, an audio-only analogue of "that
    /// instrument" and "the other instruments playing with it".
    pub onset_stream: Vec<(u32, i32, i32)>,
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

/// Timbre fingerprint window and stream count. Real O2JAM charts use a
/// median of 20 distinct keysound refs per (chart, lane), and 87% of notes
/// belong to a ref triggered at least twice; the audio-only analogue is a
/// small set of instrument streams found by clustering onset timbres.
const STREAM_WIN: usize = 2048;
const STREAM_K: usize = 18;
const STREAM_JOIN: f32 = 0.16;

/// Two timbre ratios per onset: low-band energy share and high-frequency
/// (first-difference) share. Both are level-normalised, so a quiet and a loud
/// hit of the same instrument land in the same stream. No FFT: one-pole
/// low-pass + first difference over a ~46 ms window, matching the FFT-free
/// spirit of `envelope`.
fn timbre(pcm: &[f32], rate: u32, sample: usize) -> (f32, f32) {
    let a = sample.saturating_sub(STREAM_WIN / 2);
    let b = (sample + STREAM_WIN / 2).min(pcm.len());
    if a >= b { return (0.0, 0.0) }
    let w = &pcm[a..b];
    // 200 Hz corner at the file's own rate.
    let alpha = (2.0 * std::f32::consts::PI * 200.0 / rate.max(1) as f32)
        .min(1.0).max(0.001);
    let (mut e, mut elow, mut ediff) = (0f32, 0f32, 0f32);
    let (mut lp, mut prev) = (0f32, 0f32);
    for &x in w {
        e += x * x;
        lp += alpha * (x - lp);
        elow += lp * lp;
        let d = x - prev;
        ediff += d * d;
        prev = x;
    }
    if e <= 1e-12 { return (0.0, 0.0) }
    ((elow / e).sqrt().min(1.0), (ediff / (4.0 * e)).sqrt().min(1.0))
}

/// Online nearest-centroid clustering of onset timbres, in time order.
/// A new stream opens when no existing centroid is within `STREAM_JOIN` and
/// a slot is free; centroids are running means, so a stream is "one
/// instrument" rather than one exact waveform. The two nearest *other*
/// centroids within `2 * STREAM_JOIN` are the other instruments sounding at
/// that instant -- the different-keysound chords real O2JAM plays.
fn stream_ids(pcm: &[f32], rate: u32, peaks: &[(usize, f32)]) -> Vec<(u32, i32, i32)> {
    let mut centre: Vec<(f32, f32)> = Vec::with_capacity(STREAM_K);
    let mut count: Vec<u32> = Vec::with_capacity(STREAM_K);
    let mut out = Vec::with_capacity(peaks.len());
    for &(i, _) in peaks {
        let f = timbre(pcm, rate, i * ENV_HOP);
        let mut near: Vec<(f32, usize)> = centre.iter().enumerate()
            .map(|(k, &(a, b))| ((f.0 - a).powi(2) + (f.1 - b).powi(2), k))
            .collect();
        near.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap());
        let best = near.first().copied().unwrap_or((f32::MAX, usize::MAX));
        let k = if best.1 != usize::MAX && best.0 <= STREAM_JOIN * STREAM_JOIN {
            best.1
        } else if centre.len() < STREAM_K {
            centre.push(f);
            count.push(0);
            centre.len() - 1
        } else { best.1.max(0) };
        count[k] += 1;
        let n = count[k] as f32;
        centre[k].0 += (f.0 - centre[k].0) / n;
        centre[k].1 += (f.1 - centre[k].1) / n;
        let others: Vec<i32> = near.iter()
            .filter(|&&(d, j)| j != k && d <= (2.0 * STREAM_JOIN).powi(2))
            .take(2).map(|&(_, j)| j as i32).collect();
        out.push((k as u32, others.first().copied().unwrap_or(-1),
                  others.get(1).copied().unwrap_or(-1)));
    }
    out
}

/// 8-second energy segments: real playable charts fill 97% of them (~0.35
/// density CV). These drive the section classification and long-note
/// placement; note density now comes from which instrument streams a level
/// uses (see `plan_streams`).
const SEG_MS: f64 = 8000.0;

/// BMS measure slots per 4/4 measure, and the ms-per-measure numerator that
/// `bms.rs` uses (`240000 / bpm`).
pub const BMS_SLOTS: u32 = 192;
const MS_PER_MEASURE_NUM: f64 = 240_000.0;

/// Time axis of a generated chart. BMS positions are 1/192-measure slots,
/// whose real duration is `240000 / bpm / 192` ms; a tempo change is an
/// object on channel 08 at a slot. `points` holds (absolute slot, time_ms at
/// that slot, tempo from that slot on), so time <-> position is exact on both
/// sides of a change (up to one slot of quantisation at the change itself).
#[derive(Debug, Clone, Default)]
pub struct TempoMap {
    points: Vec<(u64, f64, f32)>,
    pub base: f32,
}

/// Autocorrelation of an 8-second mixed-audio window often lands on 2/3 or
/// half of the real pulse for a few windows (a fill, a break, a vocal line).
/// Only a tempo that holds for >= 4 consecutive windows (32 s) and differs
/// from the previous stable tempo by >= 12% is a real BPM change; shorter
/// runs are absorbed into the previous tempo. `representative` is the song's
/// displayed / planning BPM (max of the window estimates): with no
/// significant change the whole song is that one flat tempo. RADIANT, for
/// example, is one 175.781 BPM halftime song whose short-window estimates
/// swing 88..176.
pub fn stabilize_tempo(raw: &[f32], representative: f32) -> Vec<f32> {
    if raw.is_empty() { return Vec::new() }
    // Runs of near-equal (<4%) neighbour tempos.
    let mut runs: Vec<(usize, usize, f32)> = Vec::new();
    for (i, &b) in raw.iter().enumerate() {
        if let Some(last) = runs.last_mut() {
            if (b - last.2).abs() / last.2.max(1.0) < 0.04 {
                last.1 = i + 1;
                continue;
            }
        }
        runs.push((i, i + 1, b));
    }
    // Keep only long, significant changes; everything else keeps the tempo
    // already in force.
    let mut stable: Vec<(usize, usize, f32)> = Vec::new();
    for (start, end, b) in runs {
        if let Some(last) = stable.last_mut() {
            let long = end - start >= 4;
            let big = (b - last.2).abs() / last.2.max(1.0) >= 0.12;
            if !long || !big {
                last.1 = end; // absorb
                continue;
            }
        } else if end - start < 4 {
            // The opening run is too short to establish a new initial tempo.
            stable.push((start, end, representative));
            continue;
        }
        stable.push((start, end, b));
    }
    // With no significant change at all, the song is one tempo: write the
    // single flat BPM, so nothing about the old chart output changes.
    if stable.len() == 1 { return vec![stable[0].2; raw.len()] }
    let mut out = vec![stable[0].2; raw.len()];
    for (start, end, b) in stable.iter().skip(1) {
        for x in &mut out[*start..*end] { *x = *b; }
    }
    out
}

impl TempoMap {
    /// Build from `analyze`'s per-segment tempos. `flat_bpm` is the single
    /// tempo to use when the song has no changes (keeps the old behaviour and
    /// the Python replay bit-identical).
    pub fn from_segments(segments: &[f32], flat_bpm: f32) -> Self {
        let first = segments.first().copied().unwrap_or(flat_bpm)
            .max(60.0).min(300.0);
        let base = if segments.is_empty() { flat_bpm } else { first };
        let mut map = Self { points: vec![(0, 0.0, base)], base };
        if segments.len() < 2 { return map }
        let (mut q, mut t, mut cur) = (0u64, 0.0f64, base);
        for (i, &b) in segments.iter().enumerate().skip(1) {
            let b = b.max(60.0).min(300.0);
            if (b - cur).abs() / cur.max(1.0) < 0.04 { continue }
            let t_change = i as f64 * SEG_MS;
            let dq = ((t_change - t) * BMS_SLOTS as f64 * cur as f64
                      / MS_PER_MEASURE_NUM).round().max(0.0) as u64;
            q += dq;
            t += dq as f64 * MS_PER_MEASURE_NUM / cur as f64 / BMS_SLOTS as f64;
            map.points.push((q, t, b));
            cur = b;
        }
        map
    }

    /// Tempo change points to write as channel-08 objects (excluding the
    /// initial tempo, which is `#BPM`).
    pub fn changes(&self) -> &[(u64, f64, f32)] {
        self.points.get(1..).unwrap_or(&[])
    }

    fn segment_at(&self, q: u64) -> (u64, f64, f32) {
        let mut at = self.points[0];
        for &p in &self.points {
            if p.0 > q { break }
            at = p;
        }
        at
    }

    /// Absolute 1/192-measure slot whose playback time is closest to `t_ms`
    /// (relative to the song's start, not `LEAD_IN_MS`).
    pub fn slot_of_time(&self, t_ms: f64) -> u32 {
        let (q0, t0, b) = {
            let mut at = self.points[0];
            for &p in &self.points {
                if p.1 > t_ms { break }
                at = p;
            }
            at
        };
        let dq = ((t_ms - t0) * BMS_SLOTS as f64 * b as f64
                  / MS_PER_MEASURE_NUM).round().max(0.0);
        (q0 as f64 + dq).min(999.0 * BMS_SLOTS as f64) as u32
    }

    /// Playback time of an absolute slot, relative to the song's start.
    pub fn time_of_slot(&self, q: u32) -> f64 {
        let (q0, t0, b) = self.segment_at(q as u64);
        t0 + (q as f64 - q0 as f64) * MS_PER_MEASURE_NUM
            / b as f64 / BMS_SLOTS as f64
    }

    /// Duration of one slot at `q`, for long-note lengths.
    pub fn slot_ms_at(&self, q: u32) -> f64 {
        let (_, _, b) = self.segment_at(q as u64);
        MS_PER_MEASURE_NUM / b as f64 / BMS_SLOTS as f64
    }

    /// Number of measures needed to cover `end_ms`.
    pub fn measures(&self, end_ms: f64) -> u32 {
        (self.slot_of_time(end_ms) / BMS_SLOTS + 1).max(1).min(999)
    }
}

/// Two-character base-36 id for a `#BPMxx` definition, as `bms::base36`
/// parses it (0..9, A..Z).
pub fn bpm_def_id(v: u16) -> String {
    const D: &[u8; 36] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    format!("{}{}", D[((v / 36) % 36) as usize] as char, D[(v % 36) as usize] as char)
}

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
/// derived from the same onset list `plan_streams` replays, so the verifier
/// can reproduce it without decoding audio.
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

/// Displayed BPM of a no-chart song, read from its first generated chart's
/// `#BPM` line (the initial tempo when the song changes BPM).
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
    // Per-8s-segment autocorrelation gives the song's tempo changes. The
    // maximum is still reported as `bpm_max` (the display's single value and
    // the planning scaffold), but the whole segment list now survives into
    // `generate`, which writes BMS tempo events for the real time axis.
    let seg_len = (8_000.0 / hop_ms).max(8.0) as usize;
    let base = best_bpm(&env, rate);
    let mut bpm_max = base;
    let mut bpm_segments: Vec<f32> = Vec::new();
    let mut cur = base;
    for part in env.chunks(seg_len) {
        let mut b = if part.len() >= 16 { best_bpm(part, rate) } else { cur };
        // A local autocorrelation can land on half/double the song's tempo;
        // fold it back into the same octave as the global estimate.
        while b < base * 0.75 { b *= 2.0 }
        while b > base * 1.5 { b /= 2.0 }
        bpm_max = bpm_max.max(b);
        // <4% neighbour differences are jitter, not a tempo change.
        if (b - cur).abs() / cur.max(1.0) < 0.04 { b = cur; }
        bpm_segments.push(b);
        cur = b;
    }
    let bpm_segments = stabilize_tempo(&bpm_segments, bpm_max);
    let bpm = bpm_max.max(60.0).min(300.0); // same clamp as generate()
    let onset_stream = stream_ids(&pcm, rate, &peaks);
    let beat_phase_ms = beat_phase(&onsets, bpm);
    let section_energy = section_energy(&onsets, duration_ms);
    Analysis { bpm_max, bpm_segments, onsets, onset_stream, duration_ms,
               beat_phase_ms, section_energy }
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

/// Lane histogram of the kept OJN note tables (percent, 7 playable lanes),
/// measured by `tools/verify_chartgen.py::real_style`.
const LANE_HIST_W: [u32; 7] = [163, 126, 153, 116, 162, 147, 135];

/// Chord-size distribution for one note time: `st.p3` of the times carry 3+
/// lanes and `st.p2` carry 2. The corpus's >=3 lane chords are 14% 4-6 lane
/// (451 4-lane, 59 5-lane, 8 6/7-lane out of 3645), so a small slice of the
/// 3+ budget becomes 4/5 lane *combinations of mirror pairs* instead of
/// stopping at one pair.
fn chord_size(h: u32, st: LevelStats) -> usize {
    let r = (h % 10000) as f64 / 10000.0;
    if r < st.p3 * 0.12 {
        // 4 lanes = two mirror pairs, 5 = two pairs + centre lane; the
        // corpus's 4:5 ratio is about 9:1.
        if h % 10 < 9 { 4 } else { 5 }
    } else if r < st.p3 { 3 }
    else if r < st.p3 + st.p2 { 2 }
    else { 1 }
}

/// Mirror pairs of the 7 playable lanes: (1,7), (2,6), (3,5), with lane 4
/// as the axis. A symmetric chord is one or several of these pairs (plus the
/// axis for an odd lane count) -- exactly the corpus's `set(ls) == {6-x}`.
fn mirror_chord_lanes(h: u32, seed: usize, want: usize) -> Vec<usize> {
    let first = (seed % 3).min(2);
    let mut pairs = vec![first];
    let mut x = h.rotate_right(11);
    while pairs.len() * 2 + usize::from(want % 2 == 1) < want {
        let p = (x as usize) % 3;
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        if !pairs.contains(&p) { pairs.push(p); }
        if pairs.len() >= 3 { break }
    }
    let mut lanes: Vec<usize> = pairs.iter().flat_map(|&p| [p, 6 - p]).collect();
    if want % 2 == 1 { lanes.push(3); }
    lanes.sort_unstable();
    lanes
}

fn note_count(v: &[(f64, f32, Vec<usize>)]) -> usize {
    v.iter().map(|x| x.2.len()).sum()
}

/// Build the note times for a set of chosen streams. Kept separate so the
/// stream-choice loop can stop at the level's exact note count without
/// running the density-retry loop blind.
fn notes_from(chosen: &[usize],
              hits: &std::collections::HashMap<usize, Vec<(f64, f32)>>,
              lane_of: &[usize], st: LevelStats,
              co_hits: &[(f64, f32, usize)]) -> Vec<(f64, f32, Vec<usize>)> {
    // Bucket simultaneous triggers: different streams at the same onset are
    // one chord, exactly like several keysounds fired by one OJN event time.
    let mut buckets: std::collections::BTreeMap<i64, Vec<(f64, f32, usize)>> =
        std::collections::BTreeMap::new();
    for &k in chosen {
        if let Some(v) = hits.get(&k) {
            for &(t, s) in v {
                let key = (t / 20.0).round() as i64;
                buckets.entry(key).or_default().push((t, s, lane_of[k]));
            }
        }
    }
    // Other instruments sounding with a chosen one join that same event as
    // a chord. They never create a note time of their own, so an unchosen
    // instrument cannot inflate the level's density.
    for &(t, s, k) in co_hits {
        let key = (t / 20.0).round() as i64;
        if let Some(group) = buckets.get_mut(&key) {
            group.push((t, s, lane_of[k]));
        }
    }
    let mut out: Vec<(f64, f32, Vec<usize>)> = Vec::with_capacity(buckets.len());
    for (key, mut group) in buckets {
        group.sort_by(|x, y| y.1.partial_cmp(&x.1).unwrap());
        let t = group[0].0;
        let s = group[0].1;
        // Chords belong to the stronger instrument hits, so a weak single
        // press keeps its own identifiable sound.
        let h = hash32(key as usize, s);
        let want_full = if s < 0.42 { 1 } else { chord_size(h, st) };
        let want = want_full.min(group.len());
        let mut lanes: Vec<usize> = Vec::with_capacity(want);
        for &(_, _, l) in &group {
            if !lanes.contains(&l) { lanes.push(l); }
            if lanes.len() >= want { break }
        }
        if lanes.is_empty() { continue }
        // Chords are several *different* instruments at one time; symmetric
        // ones are one or several mirror pairs (1,7 / 2,6 / 3,5) plus the
        // axis lane for an odd count, as measured by analyze_patterns.py.
        // Non-mirror chords keep the streams' own lanes so the instrument <->
        // lane binding stays legible.
        if want >= 2 {
            let h = hash32(key as usize, s).wrapping_mul(7_189_936);
            // The corpus's symmetric share grows with chord size (0.26 for
            // 2-lane, 0.55 for 4-lane, 0.81 for 5-lane); PATTERN_EMPHASIS
            // keeps the overall rate near the measured target.
            let rate = if want_full >= 4 { 0.6 }
                       else { (SYM_CHORD_RATE * PATTERN_EMPHASIS).min(0.6) };
            if (h % 10000) as f64 / 10000.0 < rate {
                lanes = mirror_chord_lanes(h, lanes[0], want_full.min(5));
            }
        }
        out.push((t, s, lanes));
    }
    out
}

/// Group onsets into instrument streams, choose the streams that carry the
/// level's note budget, and emit one keypress per trigger of those streams.
///
/// This is the keysound mechanic in audio-only form: a real O2JAM note is a
/// ref to one W-bank keysound, the same ref fires at every place that
/// instrument plays (87% of notes belong to a ref used >= 2 times, 45% to
/// >= 20), and 76.8% of refs live on exactly one lane (modal share 0.890,
/// mutual information 1.768 bits) -- `tools/analyze_keysound_lanes.py`.
/// So a stream is bound to one lane for the whole song, every trigger of a
/// chosen stream becomes a note at its exact onset time, and chords are
/// different streams sounding together (96.9% of real chord times use
/// different refs). No bar-cell budget and no "strongest onset per cell":
/// density comes from *which instruments* the difficulty uses, spread over
/// the seven lanes so each lane carries several instruments (corpus median
/// 20 distinct refs per chart/lane).
///
/// Returns (sound time, strongest strength, lanes at that time).
fn plan_streams(a: &Analysis, st: LevelStats, bpm: f32, end_ms: f64,
                scale: f64) -> Vec<(f64, f32, Vec<usize>)> {
    let grid = 15_000.0 / bpm.max(1.0) as f64;
    // Hits per instrument stream, in time order; every onset's dominant
    // instrument belongs to exactly one stream. `co_hits` are the *other*
    // instruments sounding at the same instant: they only ever join a chosen
    // instrument at that instant to form a chord (96.9% of real chord times
    // use different keysounds), never create notes of their own.
    let mut hits: Vec<Vec<(f64, f32)>> = vec![Vec::new(); STREAM_K];
    let mut co_hits: Vec<(f64, f32, usize)> = Vec::new();
    for (i, &(t, s)) in a.onsets.iter().enumerate() {
        if t < 0.0 || t >= end_ms || s < 0.08 { continue }
        let Some(&(main, o1, o2)) = a.onset_stream.get(i) else { continue };
        if (main as usize) < STREAM_K { hits[main as usize].push((t, s)); }
        if s >= 0.45 {
            for o in [o1, o2] {
                if o >= 0 && (o as usize) < STREAM_K {
                    co_hits.push((t, s * 0.72, o as usize));
                }
            }
        }
    }
    // A stream's claim to being "an instrument the chart follows": how often
    // it fires, how strong it is, and how much of its rhythm sits on the
    // level's measured phrase spacing (LEVEL_GAP_W) or the 1/4-beat lattice.
    let mut quality = Vec::new();
    let gap_w = st.gap_w.iter().sum::<u32>().max(1) as f64;
    let shape = (st.gap_w[0] as f64 * 0.4 + st.gap_w[1] as f64
                 + st.gap_w[2] as f64 * 0.7) / gap_w;
    for (k, h) in hits.iter().enumerate() {
        if h.is_empty() { continue }
        let mean = h.iter().map(|x| x.1 as f64).sum::<f64>() / h.len() as f64;
        let mut on_lattice = 0usize;
        for w in h.windows(2) {
            let g = (w[1].0 - w[0].0) / grid;
            let n = g.round() as i64;
            if n > 0 && (g - n as f64).abs() < 0.3 && n <= 8 { on_lattice += 1; }
        }
        let reg = on_lattice as f64 / (h.len() - 1).max(1) as f64;
        quality.push((h.len() as f64 * (0.30 + mean) * (0.55 + 0.45 * reg)
                      * (0.85 + 0.3 * shape), k));
    }
    quality.sort_by(|x, y| y.0.partial_cmp(&x.0).unwrap().then(x.1.cmp(&y.1)));
    let order: Vec<usize> = quality.iter().map(|&(_, k)| k).collect();
    // Each stream owns one lane for the whole song. Spread the most used
    // streams over the seven lanes first, then follow the corpus lane
    // histogram, so chords rarely collapse onto one lane.
    let mut lane_of = vec![0usize; STREAM_K];
    let mut used = [0u32; 7];
    for (rank, &k) in order.iter().enumerate() {
        let h = hash32(k, rank as f32);
        let mut l = if rank < 7 { (rank * 3) % 7 } else { weighted_pick(h, &LANE_HIST_W) };
        let mut best = (usize::MAX, u32::MAX);
        for j in 0..7 {
            let q = used[j] * 1000 + LANE_HIST_W[j];
            if q < best.1 { best = (j, q); }
        }
        if rank >= 7 && used[l] >= 2 { l = best.0; }
        lane_of[k] = l;
        used[l] += 1;
    }
    // Pick streams by *lane need*, stopping as soon as the notes they
    // produce reach the level's target. One lane uses several instruments
    // (corpus median 20 refs per chart/lane), so a busy stream is capped to
    // part of that lane's share instead of swallowing the whole budget.
    let target_notes = (st.density * end_ms / 1000.0 * scale).max(8.0) as usize;
    let per_lane = (target_notes as f64 / 7.0).max(1.0);
    let nseg = ((end_ms / SEG_MS).ceil() as usize).max(1);
    // Cap each stream *per 8-second segment*, not over the whole song: a
    // global strongest-N trim systematically deletes the quiet intro/outro,
    // which is exactly the "notes bunched in a few passages" failure.
    let cap_seg = ((per_lane * 1.5 / nseg as f64).ceil() as usize).max(2);
    let mut chosen: Vec<usize> = Vec::new();
    let mut taken = vec![false; STREAM_K];
    let mut usable: std::collections::HashMap<usize, Vec<(f64, f32)>> =
        std::collections::HashMap::new();
    loop {
        let nf = notes_from(&chosen, &usable, &lane_of, st, &co_hits);
        // Lane need measured from actual emitted notes, not stream hits:
        // chord shapes can move a press to a different lane.
        let mut lanes_cnt = [0f64; 7];
        for x in &nf { for &l in &x.2 { lanes_cnt[l] += 1.0; } }
        if note_count(&nf) >= target_notes {
            // Reaching the level's density is not enough: keep adding
            // instruments to lanes that are still thin, as a real chart
            // uses several instruments on every lane.
            if lanes_cnt.iter().all(|&c| c >= per_lane * 0.55)
                || note_count(&nf) > (target_notes as f64 * 1.6) as usize { break }
        }
        let mut target = None;
        for l in 0..7 {
            if lanes_cnt[l] < per_lane && order.iter().any(|&k| !taken[k] && lane_of[k] == l) {
                let need = per_lane - lanes_cnt[l];
                if target.map_or(true, |(_, n)| need > n) { target = Some((l, need)); }
            }
        }
        let Some((l, _)) = target else { break };
        let k = *order.iter().find(|&&k| !taken[k] && lane_of[k] == l).unwrap();
        taken[k] = true;
        chosen.push(k);
        // Strongest hits of each segment, then restore time order so phrase
        // logic still sees a chronological instrument line.
        let mut byseg: std::collections::BTreeMap<usize, Vec<(f64, f32)>> =
            std::collections::BTreeMap::new();
        for &x in &hits[k] {
            byseg.entry((x.0 / SEG_MS) as usize).or_default().push(x);
        }
        let mut v = Vec::new();
        for (_, mut g) in byseg {
            if g.len() > cap_seg {
                g.sort_by(|x, y| y.1.partial_cmp(&x.1).unwrap());
                g.truncate(cap_seg);
            }
            v.extend(g);
        }
        v.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap());
        usable.insert(k, v);
        let _ = l;
    }
    if chosen.is_empty() { return Vec::new() }
    // Trim from the *densest* 8-second segment and the *richest* lane in
    // that segment. A whole-song weakest-first trim deleted the quiet
    // intro/outro and collapsed the instrument <-> lane spread; real lv1
    // charts still span 0.078..0.219 across the seven lanes.
    while note_count(&notes_from(&chosen, &usable, &lane_of, st, &co_hits))
          > (target_notes as f64 * 1.02) as usize {
        let nf = notes_from(&chosen, &usable, &lane_of, st, &co_hits);
        let mut seg = std::collections::BTreeMap::<usize, usize>::new();
        for x in &nf { *seg.entry((x.0 / SEG_MS) as usize).or_default() += x.2.len(); }
        let Some(&busy) = seg.values().max() else { break };
        let sc = *seg.iter().find(|&(_, &v)| v == busy).map(|(k, _)| k).unwrap_or(&0);
        let mut lane_seg = [0f64; 7];
        for x in &nf {
            if (x.0 / SEG_MS) as usize == sc {
                for &l in &x.2 { lane_seg[l] += 1.0; }
            }
        }
        let mut pick: Option<(usize, usize, f32, f64)> = None;
        for &k in &chosen {
            if let Some(v) = usable.get(&k) {
                for (i, &(t, stv)) in v.iter().enumerate() {
                    if (t / SEG_MS) as usize != sc { continue }
                    let rich = lane_seg[lane_of[k]];
                    let better = match pick {
                        None => true,
                        Some((_, _, q, r)) => rich > r || (rich == r && stv < q),
                    };
                    if better { pick = Some((k, i, stv, rich)); }
                }
            }
        }
        let Some((k, i, _, _)) = pick else { break };
        usable.get_mut(&k).unwrap().remove(i);
    }
    let mut out = notes_from(&chosen, &usable, &lane_of, st, &co_hits);
    // No more than two chords back to back: 70% of reference runs are
    // length 1 and >=4 is under 9%, yet high levels still need their chord
    // share to reach the reference density.
    let mut run = 0usize;
    for x in &mut out {
        if x.2.len() >= 2 {
            run += 1;
            if run > 2 { x.2.truncate(1); run = 1; }
        } else { run = 0; }
    }
    apply_patterns(&mut out, grid);
    out
}

/// Overlay the real charts' 对称 / 等距 / 阶梯 shapes on the stream-bound
/// lanes. Continuous single-lane runs are the only places a lane may move,
/// matching the ~23% of real refs that are shared across lanes; stream
/// ownership otherwise stays fixed for the whole song.
fn apply_patterns(out: &mut Vec<(f64, f32, Vec<usize>)>, grid: f64) {
    let eps = grid * 0.05;
    // Motifs store *relative* lane offsets, so reusing a phrase keeps its
    // shape but starts from whichever lane the instrument owns there.
    let mut motifs: std::collections::HashMap<(usize, u32), Vec<i64>> =
        std::collections::HashMap::new();
    let mut k = 0usize;
    let mut run_id = 0usize;
    while k < out.len() {
        if out[k].2.len() != 1 || k + 1 >= out.len() || out[k + 1].2.len() != 1 {
            k += 1;
            continue;
        }
        let gap = out[k + 1].0 - out[k].0;
        if gap <= 0.0 || gap > 2.0 * grid + eps { k += 1; continue }
        let mut j = k;
        while j + 1 < out.len() && out[j + 1].2.len() == 1
            && (out[j + 1].0 - out[j].0 - gap).abs() <= eps { j += 1; }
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
                let rel = motifs.entry(key).or_insert_with(|| {
                    let dir = if h & 1 == 0 { 1i64 } else { -1i64 };
                    (0..len).map(|i| dir * i as i64 * step as i64).collect()
                }).clone();
                let base = out[k].2[0] as i64;
                for (i, &d) in rel.iter().enumerate() {
                    out[k + i].2 = vec![(base + d).rem_euclid(7) as usize];
                }
            } else if r < stair_rate + sym_rate {
                let base = out[k].2[0] as i64;
                let step = 1 + weighted_pick(h.rotate_right(5), &STAIR_STEP_W);
                let half = (len + 1) / 2;
                for i in 0..len {
                    let q = if i < half { i } else { len - 1 - i };
                    let l = (base + q as i64 * step as i64).rem_euclid(7) as usize;
                    out[k + i].2 = vec![if i < half { l } else { mirror_lane(l) }];
                }
            } else {
                let seq: Vec<usize> = (k..=j).map(|i| out[i].2[0]).collect();
                let dl: Vec<usize> = (1..seq.len()).map(|i| (seq[i] + 7 - seq[i - 1]) % 7).collect();
                if dl.iter().all(|&x| x == dl[0]) && dl[0] != 0 {
                    let mid = len / 2;
                    out[k + mid].2 = vec![(seq[mid] + 1) % 7];
                }
            }
            k = j + 1;
        } else {
            k += 1;
        }
    }
}


/// Choose long notes after the taps/chords are laid down. The share is exactly
/// `st.hold * notes`, but the *positions* follow the song's sections: intro /
/// verse / outro and low-onset-strength, sustained-energy passages are
/// preferred over a dense chorus. A hold is only kept when no note (including
/// the LN tail slot) on its lane falls inside its span, and no more than
/// `st.hold_max` holds overlap at once (the corpus's 同时出现的长音符数量).
fn add_holds(out: &mut Vec<Planned>, cands: &[(usize, f32)], a: &Analysis,
             st: LevelStats, slots: u32, map: &TempoMap) {
    let want = (st.hold * out.len() as f64).round() as usize;
    if want == 0 || st.hold_max == 0 { return }
    let n = a.section_energy.len().max(1);
    let mut scored: Vec<(f64, usize)> = cands.iter().map(|&(idx, s)| {
        let t = map.time_of_slot(out[idx].slot);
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
            // At a changing tempo one slot's ms is not constant: convert the
            // level's hold length using the tempo at *this* position.
            let hold_slots = (st.hold_ms / map.slot_ms_at(slot)).round().max(2.0) as u32;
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


fn plan_notes_once(a: &Analysis, st: LevelStats, bpm: f32, end_ms: f64,
                   slots: u32, map: &TempoMap, scale: f64) -> Vec<Planned> {
    // Every keypress is one trigger of a chosen instrument stream, at that
    // instrument's own onset time; `TempoMap` turns it into the BMS slot
    // whose playback time matches, even across tempo changes.
    let times = plan_streams(a, st, bpm, end_ms, scale);
    let mut out: Vec<Planned> = Vec::with_capacity(times.len() * 2);
    let mut cands: Vec<(usize, f32)> = Vec::new(); // single-note times, for holds
    let mut last_slot = -1i64;
    // One instrument owns one lane for the whole song, so a fast-firing
    // stream (or a stair/mirror pattern moving another stream onto that lane)
    // can stack notes on the same lane. The kept real charts almost never do
    // that within a 1/4-beat step: only 0.9% of same-lane gaps are < 1 grid
    // and 0.02% are < 0.5 grid (`tools/analyze_lane_density.py`). Drop the
    // later note so every remaining keypress still sits on a real onset.
    let min_lane_gap = 15_000.0 / bpm.max(1.0) as f64;
    let mut last_lane = [-1.0f64; 7];
    for &(sound_ms, s, ref lanes) in &times {
        let slot = map.slot_of_time(sound_ms) as i64;
        if slot == last_slot { continue }
        last_slot = slot;
        let before = out.len();
        for &lane in lanes {
            if last_lane[lane] >= 0.0 && sound_ms - last_lane[lane] < min_lane_gap { continue }
            last_lane[lane] = sound_ms;
            out.push(Planned { slot: slot as u32, lane, hold_end: None });
        }
        if lanes.len() == 1 && out.len() == before + 1 { cands.push((before, s)); }
    }
    add_holds(&mut out, &cands, a, st, slots, map);
    // Two chords in a row at most, measured on the final 1/192 slots: a
    // 20 ms bucket and a slot are not the same, so adjacent buckets can
    // still land on consecutive chord slots. Runs of chords blur which
    // instrument the keypress belongs to; long-note starts are left intact.
    let mut run = 0usize;
    let mut i = 0usize;
    while i < out.len() {
        let slot = out[i].slot;
        let mut j = i + 1;
        while j < out.len() && out[j].slot == slot { j += 1; }
        let chord = j - i >= 2 && out[i..j].iter().all(|q| q.hold_end.is_none());
        if chord {
            run += 1;
            if run > 2 {
                out.drain(i + 1..j);
                j = i + 1;
                run = 1;
            }
        } else { run = 0; }
        i = j;
    }
    out
}

/// Some planned times collapse onto the same 1/192 slot, so the note count
/// can fall short of the reference density. Retry with a proportionally
/// larger time budget until the actual count is within 3% of the level's
/// observed notes/s (or four passes are spent).
fn plan_notes(a: &Analysis, st: LevelStats, bpm: f32, end_ms: f64,
              slots: u32, map: &TempoMap) -> Vec<Planned> {
    let target = (st.density * end_ms / 1000.0).max(8.0);
    let mut scale = 1.0;
    let mut result = Vec::new();
    for _ in 0..4 {
        let notes = plan_notes_once(a, st, bpm, end_ms, slots, map, scale);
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
    let slots = BMS_SLOTS;
    let end_ms = if a.duration_ms > 0.0 { a.duration_ms } else { 120_000.0 };
    // A song whose tempo changes gets a time axis with channel-08 tempo
    // events; otherwise this is the old flat grid at `bpm`.
    let map = TempoMap::from_segments(&a.bpm_segments, bpm);
    let measures = map.measures(end_ms);
    let st = stats_for(difficulty);
    let notes = plan_notes(a, st, bpm, end_ms, slots, &map);

    // A UTF-8 BOM is an explicit encoding declaration: bms::decode_text
    // honours it instead of scoring the file as a legacy encoding, which
    // would mangle CJK titles and the absolute #WAV01 declaration.
    let mut s = String::from("\u{FEFF}// Generated by o2mania-rs chartgen (no keysounds)\n");
    s.push_str("#PLAYER 1\n");
    s.push_str(&format!("#TITLE {} [{}]\n", song.title.replace('\n', " "), difficulty));
    if !song.artist.is_empty() { s.push_str(&format!("#ARTIST {}\n", song.artist.replace('\n', " "))); }
    // `#BPM` is the tempo in force from measure 0; later tempos are declared
    // as `#BPMxx` and placed on channel 08 (bms.rs applies them while it
    // walks the events, so the note times stay exact across changes).
    s.push_str(&format!("#BPM {:.3}\n", map.base));
    s.push_str("#PLAYLEVEL "); s.push_str(&difficulty.to_string()); s.push('\n');
    s.push_str(&format!("#WAV01 {}\n", audio));
    // The BGA is recorded as the song's absolute `<stem>.mp4` path, as
    // requested; `resolve_video` also accepts other video extensions on the
    // same stem, but never scans the whole folder.
    s.push_str(&format!("#BMP01 {}\n", video));
    // Whole-song BGM on channel 01 and the video on channel 04, both from #000.
    s.push_str("#00001:01\n");
    s.push_str("#00004:01\n");
    // Tempo changes: one `#BPMxx` definition per distinct new tempo and one
    // channel-08 object stream per measure holding the change slots. The
    // stream is 192 two-char base-36 cells, so its index/count is exactly the
    // 1/192-measure position bms.rs integrates to milliseconds.
    if !map.changes().is_empty() {
        let mut defs: Vec<(u32, String)> = Vec::new();
        let mut rows: std::collections::BTreeMap<u32, Vec<String>> =
            std::collections::BTreeMap::new();
        for &(q, _, b) in map.changes() {
            let bits = b.to_bits();
            let id = if let Some((_, id)) = defs.iter().find(|(k, _)| *k == bits) {
                id.clone()
            } else {
                let id = bpm_def_id(defs.len() as u16 + 1);
                defs.push((bits, id.clone()));
                s.push_str(&format!("#BPM{} {:.3}\n", id, b));
                id
            };
            let m = (q / slots as u64) as u32;
            let p = (q % slots as u64) as usize;
            let row = rows.entry(m).or_insert_with(|| vec!["00".to_string(); slots as usize]);
            row[p] = id;
        }
        for (m, row) in rows {
            s.push_str(&format!("#{:03}08:{}\n", m, row.concat()));
        }
    }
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

/// Virtual song entry behind a generated chart. Once charts exist the virtual
/// song is hidden from the list, so right-click 生成谱面 rebuilds it from the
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

