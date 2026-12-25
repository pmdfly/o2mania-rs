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
//! from the notes actually played, and `tools/verify_chartgen.py` recomputes
//! the table and checks generated charts against it (including the retry
//! that keeps the real density within 3% of the level's reference). The
//! onset envelope decides *which* peaks win inside each 8-second segment;
//! the per-level budget decides how many. Generated files start with a UTF-8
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
/// packs (63 OJN / 189 difficulty charts). Fields are
/// (level, notes/s, chord>=2 ratio, chord>=3 ratio, hold share, hold ms):
/// note *starts* only (note_type 0/2), divided by the header duration, and
/// chord ratios over 15 ms buckets. Values are 0.7 * level median +
/// 0.3 * per-chart linear fit, clamped to sane ranges; see
/// `tools/verify_chartgen.py`, which recomputes and checks this table.
///
/// This replaces the earlier `1.017 + 0.4824 * level` curve: that one was
/// fitted to the OJN header's `note_counts`, which in these packs is much
/// smaller than the notes actually played (e.g. 377 vs 545 for level 6), so
/// low-level generated charts were ~3x too easy and high-level ones too hard.
const LEVEL_STATS: &[(u32, f64, f64, f64, f64, f64)] = &[
    (1, 4.96, 0.415, 0.182, 0.0050, 398.0),
    (2, 5.62, 0.362, 0.064, 0.0050, 395.0),
    (3, 5.02, 0.371, 0.099, 0.0050, 392.0),
    (4, 5.86, 0.286, 0.081, 0.0050, 390.0),
    (5, 6.34, 0.340, 0.056, 0.0050, 387.0),
    (6, 6.27, 0.408, 0.079, 0.0050, 384.0),
    (7, 7.02, 0.375, 0.069, 0.0050, 382.0),
    (8, 6.23, 0.306, 0.054, 0.0050, 379.0),
    (9, 6.91, 0.406, 0.102, 0.0050, 376.0),
    (10, 7.29, 0.373, 0.069, 0.0050, 374.0),
    (11, 6.89, 0.326, 0.052, 0.0056, 371.0),
    (12, 8.23, 0.462, 0.154, 0.0064, 368.0),
    (13, 8.47, 0.417, 0.111, 0.0072, 366.0),
    (14, 9.63, 0.603, 0.212, 0.0501, 415.0),
    (15, 11.11, 0.564, 0.195, 0.0088, 360.0),
    (16, 9.56, 0.554, 0.170, 0.0237, 389.0),
    (17, 10.46, 0.495, 0.199, 0.0534, 230.0),
    (18, 10.61, 0.508, 0.181, 0.0557, 359.0),
    (20, 10.18, 0.534, 0.186, 0.0684, 275.0),
    (21, 10.64, 0.641, 0.228, 0.0421, 273.0),
    (23, 10.94, 0.495, 0.214, 0.0970, 203.0),
    (25, 11.49, 0.509, 0.149, 0.0759, 250.0),
    (26, 12.12, 0.555, 0.228, 0.0673, 217.0),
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

/// 8-second segments: real packs fill essentially 100% of them, so each gets
/// its own note budget and onset strength only chooses *which* peaks win.
const SEG_MS: f64 = 8000.0;

fn hash32(k: usize, s: f32) -> u32 {
    let mut h = (k as u64).wrapping_mul(2_654_435_761) ^ ((s * 1000.0) as u64);
    h ^= h >> 16;
    (h & 0xffff) as u32
}

/// Split the song into 8-second segments and give each its own note budget,
/// so a loud chorus cannot consume the whole difficulty budget. Onsets are
/// ranked by strength inside a segment; missing peaks are filled with a
/// coarse grid so a quiet segment is still playable (real packs have 100%
/// 8-second segment coverage).
fn plan_times(a: &Analysis, st: LevelStats, bpm: f32, end_ms: f64,
              scale: f64) -> Vec<(f64, f32)> {
    // Note starts per time = 1 + P(>=2) + P(>=3). The wanted *note* density
    // is st.density, so divide by that average to get the number of times.
    let avg = 1.0 + st.p2 + st.p3;
    let budget = (st.density * end_ms / 1000.0 / avg * scale).max(8.0) as usize;
    let segs = ((end_ms / SEG_MS).ceil() as usize).max(1);
    let mut out = Vec::with_capacity(budget);
    for seg in 0..segs {
        let a0 = seg as f64 * SEG_MS;
        let a1 = ((seg + 1) as f64 * SEG_MS).min(end_ms);
        if a1 <= a0 { continue }
        let want = ((budget as f64 * (a1 - a0) / end_ms).round() as usize).max(1);
        let mut cand: Vec<(f64, f32)> = a.onsets.iter().copied()
            .filter(|&(t, s)| t >= a0 && t < a1 && s >= 0.08)
            .collect();
        cand.sort_by(|x, y| y.1.partial_cmp(&x.1).unwrap());
        cand.truncate(want);
        if cand.len() < want {
            // Fill with an even grid, offset from detected peaks so a sparse
            // segment never turns into an empty stretch of the chart.
            let beat = 60_000.0 / bpm.max(1.0) as f64 / 2.0;
            let step = ((a1 - a0) / (want as f64)).max(beat.min(100.0));
            let mut t = a0 + step * 0.5;
            while cand.len() < want && t < a1 {
                cand.push((t, 0.25));
                t += step;
            }
        }
        cand.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap());
        out.extend(cand);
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
    let mut singles = 0usize;
    for (k, &(t, s)) in times.iter().enumerate() {
        let slot = (t / slot_ms).round().max(0.0) as i64;
        if slot == last_slot { continue }
        last_slot = slot;
        let h = hash32(k, s) % 1000;
        let count = if h < (st.p3 * 1000.0) as u32 { 3 }
                    else if h < (st.p2 * 1000.0) as u32 { 2 } else { 1 };
        // Coprime stride: every seven first-notes visit all seven lanes.
        let base = (k * 3 + k / 7) % 7;
        let single = count == 1;
        let hold_time = single && singles % hold_every == hold_every / 3;
        if single { singles += 1; }
        for j in 0..count {
            let lane = (base + j * 3) % 7;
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
    // declaration that resolves against assets/chart by accident.
    let audio = fs::canonicalize(&song.path).unwrap_or_else(|_| song.path.clone())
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

/// True when the generated chart's declared video BGA resolves to a file.
/// The lyrics path is only taken when this is false.
pub fn video_exists(chart_path: &Path) -> bool {
    let Ok(f) = crate::bms::BmsFile::load_fixed(chart_path) else { return false };
    f.video_path().is_some()
}
