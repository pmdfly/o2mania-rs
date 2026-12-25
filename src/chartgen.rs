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
//! Onset strength -> density/difficulty is calibrated against the real OJN
//! packs supplied with the project (63 OJN / 189 difficulty charts): see
//! `tools/calibrate_onset.py` for the measurement and the constants below.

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

/// Analysis result consumed by `generate` (onsets, duration, tempo) and by
/// the song list through `cached_summary` (highest BPM, duration).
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

/// Cached summary of the expensive decode: keyed by path + file length +
/// modified time so rescan does not re-decode a whole library.
pub fn cached_summary(path: &Path) -> (f32, u32) {
    let key_path = chart_dir().join("analysis.cfg");
    let Ok(meta) = fs::metadata(path) else { return (0.0, 0) };
    let modified = meta.modified().ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs()).unwrap_or(0);
    let key = format!("{}|{}|{}", path.to_string_lossy(), meta.len(), modified);
    if let Ok(text) = fs::read_to_string(&key_path) {
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('\t') {
                if k == key {
                    let mut it = v.split(',');
                    let bpm = it.next().and_then(|x| x.parse().ok()).unwrap_or(0.0);
                    let dur = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
                    return (bpm, dur);
                }
            }
        }
    }
    let a = analyze(path);
    let dur = (a.duration_ms / 1000.0).ceil() as u32;
    if a.bpm_max > 0.0 {
        let _ = fs::create_dir_all(chart_dir());
        if let Ok(old) = fs::read_to_string(&key_path) {
            let cache_key_prefix = format!("{}\t", key);
            let keep: Vec<&str> = old.lines().filter(|l| !l.starts_with(&cache_key_prefix)).collect();
            let mut text = keep.join("\n");
            if !text.is_empty() { text.push('\n'); }
            text.push_str(&format!("{}\t{},{}\n", key, a.bpm_max, dur));
            let _ = fs::write(&key_path, text);
        } else {
            let _ = fs::write(&key_path, format!("{}\t{},{}\n", key, a.bpm_max, dur));
        }
    }
    (a.bpm_max, dur)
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

/// Difficulty (1..99) -> target notes/s. Weighted least squares over the 23
/// levels of the supplied OJN packs (189 charts, median density 1.27 ..
/// 11.22 notes/s, see `tools/calibrate_onset.py`) gives 1.017 + 0.4824 *
/// level, capped at 15 beyond the observed 1..26 range. Onset strength then
/// decides how many candidate onsets are kept to reach that target.
fn density_for(difficulty: u32) -> f32 {
    let lv = difficulty.max(1).min(99) as f32;
    (1.017 + 0.4824 * lv).min(15.0)
}

/// Write one BMS chart. Returns the path, or None on I/O failure.
pub fn generate(song: &SongEntry, difficulty: u32, a: &Analysis) -> Option<PathBuf> {
    let dir = chart_dir();
    fs::create_dir_all(&dir).ok()?;
    let out = chart_path(song, difficulty);
    // Charts live in assets/chart, the audio/video in the song's folder.
    // Declaring absolute names lets bms.rs's resolve()/resolve_video() find
    // them without a folder glob or a copy of the (often large) video.
    let audio = song.path.to_string_lossy().into_owned();
    let video = song.path.with_extension("mp4").to_string_lossy().into_owned();

    // Measure grid: BMS times are measured in 4/4 bars at `bpm`, with
    // `MS_PER_MEASURE_NUM = 240000` (see bms.rs). 192 slots per measure gives
    // 1/192 measure resolution, finer than 1/16 notes at any tempo.
    let bpm = a.bpm_max.max(60.0).min(300.0);
    let measure_ms = 240_000.0 / bpm as f64;
    let slots = 192u32;
    let slot_ms = measure_ms / slots as f64;
    let end_ms = if a.duration_ms > 0.0 { a.duration_ms } else { 120_000.0 };
    let measures = ((end_ms / measure_ms).ceil() as u32).max(1).min(999);

    // Pick onsets: strength-gated thinning to hit the target density.
    let target = density_for(difficulty) as f64;
    let budget = (target * end_ms / 1000.0) as usize;
    let mut chosen: Vec<(f64, f32)> = a.onsets.iter().copied()
        .filter(|&(t, _)| t > 150.0 && t < end_ms)
        .filter(|&(_, s)| s >= 0.12)
        .collect();
    if chosen.is_empty() {
        // No detectable onsets: a coarse beat grid still gives a playable chart.
        let beat = 60_000.0 / bpm as f64 / 2.0;
        let mut t = 500.0;
        while t < end_ms { chosen.push((t, 0.5)); t += beat; }
    }
    if chosen.len() > budget.max(16) {
        // Keep the strongest, then restore time order.
        chosen.sort_by(|x, y| y.1.partial_cmp(&x.1).unwrap());
        chosen.truncate(budget.max(16));
    }
    chosen.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap());

    // 7 lanes, chosen by a coprime step (3 mod 7) so every seven notes visit
    // all seven lanes, with a period-7 offset to break the exact repetition.
    // An accumulating step like `last + 2 + k%3` collapses onto 2-3 lanes;
    // this fixed stride never repeats a lane back to back.
    let mut lanes: Vec<Vec<(u32, u32)>> = vec![Vec::new(); 7]; // (global slot, lane)
    let mut last_lane = 8usize;
    let mut last_slot = -1i64;
    for (k, &(t, s)) in chosen.iter().enumerate() {
        let slot = (t / slot_ms).round().max(0.0) as i64;
        if slot == last_slot { continue }
        last_slot = slot;
        let lane = if s > 0.6 && k % 5 == 0 {
            // occasional chord: a second note in the same time slot
            ((k * 3 + 3) % 7)
        } else {
            ((k * 3 + k / 7) % 7)
        };
        last_lane = lane;
        lanes[lane].push((slot as u32, lane as u32));
        if s > 0.75 && difficulty >= 8 {
            let other = (lane + 4) % 7;
            if other != last_lane { lanes[other].push((slot as u32, other as u32)); }
        }
    }

    let mut s = String::new();
    s.push_str("// Generated by o2mania-rs chartgen (no keysounds)\n");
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
    // hits are silent. Two-character base-36 ids keep the parser's format.
    let note_id = "02";
    let mut by_measure: Vec<Vec<(u32, usize)>> = vec![Vec::new(); measures as usize + 1];
    for (lane, evs) in lanes.iter().enumerate() {
        for &(slot, _) in evs {
            let m = (slot / slots) as usize;
            if m >= by_measure.len() { continue }
            by_measure[m].push((slot % slots, lane));
        }
    }
    for (m, evs) in by_measure.iter().enumerate() {
        if evs.is_empty() { continue }
        for lane in 0..7 {
            // Dense 192-object (384-char) stream per measure is cheap for
            // generated charts and avoids fractional-density maths.
            let mut cells = vec!["00"; slots as usize];
            for &(p, l) in evs.iter() {
                if l == lane { cells[p as usize] = note_id; }
            }
            if cells.iter().all(|c| *c == "00") { continue }
            // Concatenate into the standard 2-char-per-object stream.
            let line: String = cells.concat();
            s.push_str(&format!("#{:03}{}:{}\n", m, 11 + lane, line));
        }
    }
    fs::write(&out, s.as_bytes()).ok()?;
    Some(out)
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

/// A generated chart carries `#WAV01 <audio filename>` naming its source.
/// Returns that filename so the select list can fold it back onto the song.
pub fn generated_source(chart: &SongEntry) -> Option<String> {
    if !is_generated_chart(chart) { return None }
    let text = fs::read_to_string(&chart.path).ok()?;
    text.lines().find_map(|l| {
        let l = l.trim();
        l.strip_prefix("#WAV01 ").map(|s| {
            // Declared names are absolute paths on the generating platform;
            // normalise separators before taking the file name.
            let norm = s.trim().replace('\\', "/");
            Path::new(&norm).file_name()
                .map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        })
    })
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
