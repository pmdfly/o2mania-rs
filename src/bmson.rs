//! bmson support: JSON charts whose sound is sliced at play time.
//!
//! Unlike BMS (one `#WAVxx` file per keysound), a bmson `sound_channels[]`
//! entry binds one whole-song stem to a list of notes. The player collects the
//! distinct pulse positions in that channel, converts them to audio-file times,
//! and cuts the stem into contiguous slices. Every note plays the slice that
//! starts at its own pulse.
//!
//! Three schema generations are normalised here into one [`BmsonFile`]:
//! v0.2.1 (legacy, no `version`), v1.0.0 (flat `info` + snake_case) and
//! v2.0.0 (`song_info` / `chart_info` / `chart_data`). Field aliases are
//! resolved once at load time; the slicing algorithm, the `x/y/l/c` note
//! semantics and the pulse timeline are identical across all three.
//!
//! The audio side stays untouched: this module emits a [`SampleBank`] whose
//! `samples` are the stems and whose `slices` describe every cut. `AudioEngine`
//! decodes each stem once and lets all its slices share the decoded PCM.

use crate::bms::{BgaEvent, BgaLayer, BgaTimeline, BmpDef};
use crate::chart::{
    AutoSample, Chart, Note, NoteKind, TimingPoint, LEAD_IN_MS, LANE_COUNT,
};
use crate::error::{parse_err, Error, Result};
use crate::ojm::{OjmFormat, Sample, SampleBank, SampleSlice};
use crate::ojn::Difficulty;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Stem ids in the sample bank. Slice ids start at [`SLICE_BASE`], so the two
/// namespaces never collide with each other or with OJM's 0..999 / >=1000 refs.
pub const STEM_BASE: u32 = 0x4000_0000;
pub const SLICE_BASE: u32 = 0x5000_0000;
const DEFAULT_RESOLUTION: u32 = 240;

const AUDIO_EXTS: &[&str] = &[
    "wav", "ogg", "oga", "mp3", "flac", "m4a", "mp4", "aac",
    "WAV", "OGG", "OGA", "MP3", "FLAC", "M4A", "MP4", "AAC",
];
const IMAGE_EXTS: &[&str] = &[
    "bmp", "png", "jpg", "jpeg", "BMP", "PNG", "JPG", "JPEG",
];
pub(crate) const VIDEO_EXTS: &[&str] = &["mpg", "wmv", "avi", "mp4", "webm"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BmsonVersion {
    /// Legacy v0.2.1: no `version` field, camelCase keys, unified `EventNote`.
    V021,
    /// v1.0.0: flat object, `info`, snake_case.
    V100,
    /// v2.0.0: `song_info` / `chart_info` / `chart_data`, multiplier-based.
    V200,
}

/// "no version" is the documented legacy case; process it as v0.21.
pub fn detect_version(root: &Value) -> Result<BmsonVersion> {
    let Some(v) = root.get("version") else {
        return Ok(BmsonVersion::V021);
    };
    if v.is_null() {
        // The spec asks the player to display an error here; only a *missing*
        // `version` field is the legacy case we accept as v0.21.
        return Err(parse_err("bmson version 为 null"));
    }
    let Some(s) = v.as_str() else {
        return Err(parse_err("bmson version 不是字符串"));
    };
    if s.starts_with("2.") {
        Ok(BmsonVersion::V200)
    } else if s.starts_with("1.") {
        Ok(BmsonVersion::V100)
    } else if s.starts_with("0.") {
        Ok(BmsonVersion::V021)
    } else {
        Err(parse_err(format!("未知 bmson 版本 {s}")))
    }
}

fn item<'a>(v: Option<&'a Value>, aliases: &[&str]) -> Option<&'a Value> {
    let v = v?;
    for a in aliases {
        if let Some(x) = v.get(*a) {
            if !x.is_null() {
                return Some(x);
            }
        }
    }
    None
}

fn array<'a>(v: Option<&'a Value>) -> &'a [Value] {
    v.and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn sub_array<'a>(v: Option<&'a Value>, aliases: &[&str]) -> &'a [Value] {
    array(item(v, aliases))
}

fn str_val(v: Option<&Value>, d: &str) -> String {
    v.and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| d.to_string())
}

fn num_val(v: Option<&Value>, d: f64) -> f64 {
    v.and_then(Value::as_f64).unwrap_or(d)
}

fn uint_val(v: Option<&Value>, d: u64) -> u64 {
    match v {
        Some(x) => x
            .as_u64()
            .or_else(|| x.as_f64().map(|f| f.max(0.0) as u64))
            .unwrap_or(d),
        None => d,
    }
}

fn bool_val(v: Option<&Value>, d: bool) -> bool {
    v.and_then(Value::as_bool).unwrap_or(d)
}

/// Root plus a flattened view of the metadata objects, so a field can be
/// looked up by aliases regardless of which generation put it where.
struct Fields {
    root: Value,
    meta: Value,
}

impl Fields {
    fn new(root: Value, version: BmsonVersion) -> Self {
        let mut map = Map::new();
        let objects: Vec<&Value> = match version {
            BmsonVersion::V200 => ["song_info", "chart_info", "chart_data"]
                .iter()
                .filter_map(|k| root.get(*k))
                .collect(),
            _ => root.get("info").into_iter().collect(),
        };
        for o in objects {
            if let Some(m) = o.as_object() {
                for (k, v) in m {
                    map.insert(k.clone(), v.clone());
                }
            }
        }
        Self { root, meta: Value::Object(map) }
    }

    fn get(&self, aliases: &[&str]) -> Option<&Value> {
        for a in aliases {
            for src in [&self.root, &self.meta] {
                if let Some(x) = src.get(*a) {
                    if !x.is_null() {
                        return Some(x);
                    }
                }
            }
        }
        None
    }
}

#[derive(Debug, Clone)]
pub struct BmsonNote {
    /// 0 = BGM, 1..=LANE_COUNT = playable lane, > LANE_COUNT (scratch in
    /// beat-7k) falls into the auto/BGSnd group.
    pub x: u32,
    pub y: u64,
    /// Long-note length in pulses.
    pub l: u64,
    /// Continuation flag: false restarts the audio at this slice.
    pub c: bool,
    /// beatoraja / v2 release marker (kept, not judged separately here).
    pub up: bool,
    /// DJ.NEXT `vol` / `pan`, signed percentage; 0 = unchanged.
    pub vol: f32,
    pub pan: f32,
}

#[derive(Debug, Clone)]
pub struct SoundChannel {
    pub name: String,
    pub notes: Vec<BmsonNote>,
}

#[derive(Debug, Clone)]
pub struct BpmNote {
    pub y: u64,
    pub bpm: f64,
}

#[derive(Debug, Clone)]
pub struct StopNote {
    pub y: u64,
    pub duration: u64,
}

#[derive(Debug, Clone)]
pub struct BgaHeader {
    pub id: u16,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct BgaNote {
    pub y: u64,
    pub id: u16,
}

/// A fully normalised bmson chart, independent of its source version.
#[derive(Debug, Clone)]
pub struct BmsonFile {
    pub version: BmsonVersion,
    pub title: String,
    pub subtitle: String,
    pub artist: String,
    pub genre: String,
    pub chart_name: String,
    pub level: u16,
    pub init_bpm: f32,
    /// 100-based on v0/v1; v2's `judge_multiplier` is converted to it.
    pub judge_rank: f32,
    /// 100-based on v0/v1; v2's `life_multiplier` is converted to it.
    pub total: f32,
    pub mode_hint: String,
    pub resolution: u32,
    pub back_image: Option<String>,
    pub eyecatch_image: Option<String>,
    pub banner_image: Option<String>,
    pub preview_music: Option<String>,
    pub title_image: Option<String>,
    /// Bar-line positions in pulses; None means auto 4/4, Some([]) none.
    pub lines: Option<Vec<u64>>,
    pub bpm_events: Vec<BpmNote>,
    pub stop_events: Vec<StopNote>,
    pub sound_channels: Vec<SoundChannel>,
    pub bga_header: Vec<BgaHeader>,
    pub bga_events: Vec<BgaNote>,
    pub layer_events: Vec<BgaNote>,
    pub poor_events: Vec<BgaNote>,
    /// Sorted (y, kind, value): kind 0 = BPM change, 1 = stop duration.
    /// Built once so `pulse_ms` is a single linear walk.
    timing_events: Vec<(u64, u8, f64)>,
    pub dir: PathBuf,
    pub chart_stem: String,
    /// Scan-only: the JSON DOM cannot be avoided, but `from_value` skips
    /// building `Vec<BmsonNote>` and only accumulates the largest pulse that
    /// `estimate_duration_s` would read back from the notes.
    scan: bool,
    scan_last_pulse: u64,
}

fn opt_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn parse_bga_notes(v: Option<&Value>, aliases: &[&str]) -> Vec<BgaNote> {
    sub_array(v, aliases)
        .iter()
        .map(|e| BgaNote {
            y: uint_val(item(Some(e), &["y"]), 0),
            id: uint_val(item(Some(e), &["id", "ID"]), 0) as u16,
        })
        .collect()
}

impl BmsonFile {
    /// Load a `.bmson` file for playback. bmson has no `#RANDOM` / `#SWITCH`
    /// branching, so `load` and `load_fixed` are the same deterministic parse;
    /// the song-list scan uses `load_scan` to skip retaining note objects.
    pub fn load(path: &Path) -> Result<Self> {
        Self::load_fixed(path)
    }

    pub fn load_fixed(path: &Path) -> Result<Self> {
        let mut data = std::fs::read(path)?;
        if data.starts_with(&[0xEF, 0xBB, 0xBF]) {
            data.drain(..3);
        }
        let root: Value = serde_json::from_slice(&data)
            .map_err(|e| Error::Parse(format!("bmson JSON 解析失败：{e}")))?;
        let dir = path.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
        let mut file = Self::from_value(root, dir, false)?;
        file.set_chart_stem(path);
        Ok(file)
    }

    /// Song-list scan entry: same deterministic parse, without retaining the
    /// note objects of every sound channel.
    pub fn load_scan(path: &Path) -> Result<Self> {
        let mut data = std::fs::read(path)?;
        if data.starts_with(&[0xEF, 0xBB, 0xBF]) {
            data.drain(..3);
        }
        let root: Value = serde_json::from_slice(&data)
            .map_err(|e| Error::Parse(format!("bmson JSON 解析失败：{e}")))?;
        let dir = path.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
        let mut file = Self::from_value(root, dir, true)?;
        file.set_chart_stem(path);
        Ok(file)
    }

    /// Parse JSON text without touching the filesystem (used by tests).
    pub fn from_json(text: &str) -> Result<Self> {
        let root: Value = serde_json::from_str(text)
            .map_err(|e| Error::Parse(format!("bmson JSON 解析失败：{e}")))?;
        Self::from_value(root, PathBuf::new(), false)
    }

    pub fn from_value(root: Value, dir: PathBuf, scan: bool) -> Result<Self> {
        if !root.is_object() {
            return Err(parse_err("bmson 顶层不是对象"));
        }
        let version = detect_version(&root)?;
        let f = Fields::new(root, version);

        // The spec calls an unspecified init_bpm a fatal error (v2: a file
        // format error). Do not silently substitute a tempo.
        let Some(init_bpm) = f.get(&["init_bpm", "initBPM"]).and_then(Value::as_f64) else {
            return Err(parse_err("bmson init_bpm 未指定（规范要求必须给出）"));
        };
        if !(init_bpm > 0.0) {
            return Err(parse_err("bmson init_bpm 必须为正数"));
        }
        let res = num_val(f.get(&["resolution"]), DEFAULT_RESOLUTION as f64);
        let resolution = if res == 0.0 {
            DEFAULT_RESOLUTION
        } else {
            res.abs().clamp(1.0, 100_000.0) as u32
        };
        let (judge_rank, total) = if version == BmsonVersion::V200 {
            (
                num_val(f.get(&["judge_multiplier"]), 1.0) * 100.0,
                num_val(f.get(&["life_multiplier"]), 1.0) * 100.0,
            )
        } else {
            (
                num_val(f.get(&["judge_rank", "judgeRank"]), 100.0),
                num_val(f.get(&["total"]), 100.0),
            )
        };

        let bpm_events: Vec<BpmNote> = array(f.get(&["bpm_events", "bpmNotes"]))
            .iter()
            .filter_map(|e| {
                let bpm = num_val(item(Some(e), &["bpm", "v"]), 0.0);
                (bpm > 0.0).then(|| BpmNote {
                    y: uint_val(item(Some(e), &["y"]), 0),
                    bpm,
                })
            })
            .collect();
        let stop_events: Vec<StopNote> =
            array(f.get(&["stop_events", "stopEvents", "stopNotes"]))
                .iter()
                .map(|e| StopNote {
                    y: uint_val(item(Some(e), &["y"]), 0),
                    duration: uint_val(item(Some(e), &["duration", "v"]), 0),
                })
                .filter(|s| s.duration > 0)
                .collect();

        let mut scan_last_pulse = 0u64;
        let sound_channels: Vec<SoundChannel> =
            array(f.get(&["sound_channels", "soundChannel"]))
                .iter()
                .filter_map(|e| {
                    let name = str_val(item(Some(e), &["name"]), "");
                    if name.trim().is_empty() {
                        return None;
                    }
                    let raw_notes = sub_array(Some(e), &["notes", "note_events"]);
                    if scan {
                        if raw_notes.is_empty() {
                            return None;
                        }
                        // Same `y + l` maximum `estimate_duration_s` reads
                        // from the retained notes; no `BmsonNote` is built.
                        for n in raw_notes {
                            let y = uint_val(item(Some(n), &["y"]), 0);
                            let l = uint_val(item(Some(n), &["l"]), 0);
                            scan_last_pulse = scan_last_pulse.max(y.saturating_add(l));
                        }
                        return Some(SoundChannel { name, notes: Vec::new() });
                    }
                    let notes: Vec<BmsonNote> = raw_notes
                        .iter()
                        .map(|n| BmsonNote {
                            x: uint_val(item(Some(n), &["x"]), 0) as u32,
                            y: uint_val(item(Some(n), &["y"]), 0),
                            l: uint_val(item(Some(n), &["l"]), 0),
                            c: bool_val(item(Some(n), &["c"]), false),
                            up: bool_val(item(Some(n), &["up"]), false),
                            vol: num_val(item(Some(n), &["vol"]), 0.0) as f32,
                            pan: num_val(item(Some(n), &["pan"]), 0.0) as f32,
                        })
                        .collect();
                    (!notes.is_empty()).then_some(SoundChannel { name, notes })
                })
                .collect();

        let bga = f.get(&["bga"]);
        let bga_header: Vec<BgaHeader> = sub_array(bga, &["bga_header", "bgaHeader"])
            .iter()
            .map(|e| BgaHeader {
                id: uint_val(item(Some(e), &["id", "ID"]), 0) as u16,
                name: str_val(item(Some(e), &["name"]), ""),
            })
            .filter(|h| !h.name.is_empty())
            .collect();
        let bga_events = parse_bga_notes(bga, &["bga_events", "bgaNotes"]);
        let layer_events = parse_bga_notes(bga, &["layer_events", "layerNotes"]);
        let poor_events = parse_bga_notes(bga, &["poor_events", "poorNotes"]);

        let lines = f.get(&["lines"]).and_then(Value::as_array).map(|a| {
            a.iter()
                .map(|e| uint_val(item(Some(e), &["y"]), 0))
                .collect::<Vec<u64>>()
        });

        // Order at the same pulse is Note/BGAEvent, BpmEvent, StopEvent. Sort
        // with Bpm (0) before Stop (1); last BPM at a pulse wins.
        let mut timing_events: Vec<(u64, u8, f64)> = Vec::new();
        for e in &bpm_events {
            timing_events.push((e.y, 0, e.bpm));
        }
        for e in &stop_events {
            timing_events.push((e.y, 1, e.duration as f64));
        }
        timing_events.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));

        Ok(Self {
            version,
            title: str_val(f.get(&["title"]), ""),
            subtitle: str_val(f.get(&["subtitle"]), ""),
            artist: str_val(f.get(&["artist"]), ""),
            genre: str_val(f.get(&["genre"]), ""),
            chart_name: str_val(f.get(&["chart_name", "chartName"]), ""),
            level: uint_val(f.get(&["level"]), 0).min(u16::MAX as u64) as u16,
            init_bpm: init_bpm as f32,
            judge_rank: judge_rank as f32,
            total: total as f32,
            mode_hint: str_val(f.get(&["mode_hint", "modeHint"]), "beat-7k"),
            resolution,
            back_image: opt_str(f.get(&["back_image", "backImage"])),
            eyecatch_image: opt_str(f.get(&["eyecatch_image", "eyecatchImage"])),
            banner_image: opt_str(f.get(&["banner_image", "bannerImage"])),
            preview_music: opt_str(f.get(&["preview_music", "previewMusic"])),
            title_image: opt_str(f.get(&["title_image", "titleImage"])),
            lines,
            bpm_events,
            stop_events,
            sound_channels,
            bga_header,
            bga_events,
            layer_events,
            poor_events,
            timing_events,
            dir,
            chart_stem: String::new(),
            scan,
            scan_last_pulse,
        })
    }

    /// With the chart path known, remember its stem for cover fallbacks.
    pub fn set_chart_stem(&mut self, path: &Path) {
        self.chart_stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
    }

    /// Wall-clock milliseconds from pulse 0, integrating BPM changes and
    /// stops. A stop at pulse `y` does not shift events at exactly `y`
    /// (notes are processed before the stop), only later pulses.
    pub fn pulse_ms(&self, y: u64) -> f64 {
        self.pulse_ms_with(y, true)
    }

    /// Musical milliseconds from pulse 0, *excluding* stop pauses. A stop
    /// freezes the chart and the music without advancing the stem's own audio
    /// timeline, so slicing points are taken from this clock, not `pulse_ms`.
    pub fn musical_ms(&self, y: u64) -> f64 {
        self.pulse_ms_with(y, false)
    }

    fn pulse_ms_with(&self, y: u64, include_stops: bool) -> f64 {
        let mut ms = 0.0;
        let mut cur = 0u64;
        let mut bpm = (self.init_bpm as f64).max(1.0);
        let scale = 60_000.0 / self.resolution as f64;
        for &(ey, kind, v) in &self.timing_events {
            if ey > y {
                break;
            }
            ms += (ey.saturating_sub(cur)) as f64 * scale / bpm;
            cur = ey;
            if kind == 0 {
                if v > 0.0 {
                    bpm = v;
                }
            } else if include_stops && ey < y {
                // The tempo at the stop's pulse applies to the pause length;
                // a BpmEvent at the same pulse has already been sorted first.
                ms += v * scale / bpm;
            }
        }
        ms += (y.saturating_sub(cur)) as f64 * scale / bpm;
        ms
    }

    /// Resolve a resource name against the chart directory (bmson paths are
    /// relative and often omit the extension).
    fn resolve(&self, name: &str, exts: &[&str]) -> Option<PathBuf> {
        let base = self.dir.join(name.replace('\\', "/"));
        let mut candidates = vec![base.clone()];
        for ext in exts {
            candidates.push(base.with_extension(ext));
        }
        candidates.into_iter().find(|p| p.is_file())
    }

    pub fn resolve_audio(&self, name: &str) -> Option<PathBuf> {
        self.resolve(name, AUDIO_EXTS)
    }

    /// `#STAGEFILE`-equivalent for bmson: declared images first, then the
    /// same folder-name conventions BMS uses.
    pub fn stagefile_path(&self) -> Option<PathBuf> {
        for s in [
            &self.eyecatch_image,
            &self.banner_image,
            &self.back_image,
            &self.title_image,
        ] {
            if let Some(name) = s {
                if let Some(p) = self.resolve(name, IMAGE_EXTS) {
                    return Some(p);
                }
            }
        }
        let mut names = vec!["封面.jpg".to_string(), "cover.jpg".to_string()];
        if !self.chart_stem.is_empty() {
            names.push(format!("{}.jpg", self.chart_stem));
        }
        for name in names {
            if let Some(p) = self.resolve(&name, IMAGE_EXTS) {
                return Some(p);
            }
        }
        None
    }

    /// Video resources declared in `bga_header`, keyed by the same id the
    /// `bga_events` / `layer_events` / `poor_events` carry: the declared file,
    /// or the same stem with another video extension. `resolve` is gated on
    /// the declared extension being a video one, so no image can be picked
    /// up; there is no folder-wide glob for other names. All definitions are
    /// kept so each can own a reader and play while in display.
    pub fn video_paths(&self) -> HashMap<u16, PathBuf> {
        let mut out = HashMap::new();
        for h in &self.bga_header {
            let is_video = Path::new(&h.name)
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| VIDEO_EXTS.contains(&e.to_ascii_lowercase().as_str()));
            if !is_video {
                continue;
            }
            if let Some(p) = self.resolve(&h.name, VIDEO_EXTS) {
                out.insert(h.id, p);
            }
        }
        out
    }

    /// Legacy single-video lookup, kept as a public convenience: the first
    /// video in `bga_header` order that resolves. Playback uses the full
    /// `video_paths()` set; this shares that resolution so the two cannot
    /// disagree about which extensions count as video.
    pub fn video_path(&self) -> Option<PathBuf> {
        let paths = self.video_paths();
        self.bga_header.iter().find_map(|h| paths.get(&h.id).cloned())
    }

    /// Upper bound on the song length for the song-list duration column.
    pub fn estimate_duration_s(&self) -> u32 {
        let notes_last = if self.scan {
            self.scan_last_pulse
        } else {
            self.sound_channels
                .iter()
                .flat_map(|c| c.notes.iter())
                .map(|n| n.y.saturating_add(n.l))
                .max()
                .unwrap_or(0)
        };
        let last = notes_last
            .max(self.lines.iter().flatten().copied().max().unwrap_or(0));
        ((self.pulse_ms(last) + LEAD_IN_MS) / 1000.0).ceil() as u32
    }

    fn bga_timeline(&self) -> BgaTimeline {
        let bmps: HashMap<u16, BmpDef> = self
            .bga_header
            .iter()
            .map(|h| {
                (
                    h.id,
                    BmpDef { file: Some(h.name.clone()), bga: None },
                )
            })
            .collect();
        let mut events: Vec<BgaEvent> = Vec::new();
        for (list, layer) in [
            (&self.bga_events, BgaLayer::Base),
            (&self.layer_events, BgaLayer::Layer),
            (&self.poor_events, BgaLayer::Poor),
        ] {
            for e in list {
                events.push(BgaEvent {
                    time_ms: LEAD_IN_MS + self.pulse_ms(e.y),
                    layer,
                    bmp: e.id,
                    opacity: None,
                });
            }
        }
        // A "video only chart" may declare a video in bga_header without any
        // event referencing it. Put it on the base layer at #000 so it is in
        // display from the start, like `#VIDEOFILE` in BMS.
        let bmp_videos = self.video_paths();
        for (&id, _) in &bmp_videos {
            if !events.iter().any(|e| e.bmp == id) {
                events.push(BgaEvent {
                    time_ms: LEAD_IN_MS,
                    layer: BgaLayer::Base,
                    bmp: id,
                    opacity: None,
                });
            }
        }
        events.sort_by(|a, b| a.time_ms.partial_cmp(&b.time_ms).unwrap());
        BgaTimeline {
            events,
            bmps,
            video: None,
            bmp_videos,
            stagefile: self.stagefile_path(),
        }
    }

    /// Build the playable chart, its BGA timeline and the stem/slice bank.
    /// The bank carries complete file bytes only; `decode_bank` (on the
    /// song-start worker) decodes each stem once, folds down only stems that
    /// exceed the device's channel count, and shares its PCM across slices.
    pub fn build(&self, difficulty: Difficulty) -> Result<(Chart, BgaTimeline, SampleBank)> {
        if self.sound_channels.is_empty() {
            return Err(Error::Parse("bmson 谱面没有音轨".into()));
        }
        let mut samples: HashMap<u32, Sample> = HashMap::new();
        let mut slices: HashMap<u32, SampleSlice> = HashMap::new();
        let mut warnings: Vec<String> = Vec::new();
        let mut notes: Vec<Note> = Vec::new();
        let mut auto: Vec<AutoSample> = Vec::new();
        let mut next_ref = SLICE_BASE;

        for (ci, ch) in self.sound_channels.iter().enumerate() {
            let stem_ref = STEM_BASE + ci as u32;
            match self.resolve_audio(&ch.name) {
                Some(p) => match std::fs::read(&p) {
                    Ok(data) => {
                        samples.insert(
                            stem_ref,
                            Sample {
                                ref_id: stem_ref,
                                name: p
                                    .file_name()
                                    .map(|s| s.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| ch.name.clone()),
                                data,
                                path: Some(p.clone()),
                                codec_code: 0,
                            },
                        );
                    }
                    Err(e) => warnings.push(format!("{} 读取失败：{e}", p.display())),
                },
                None => warnings.push(format!("bmson 音源未找到：{}", ch.name)),
            }

            let mut ys: Vec<u64> = ch.notes.iter().map(|n| n.y).collect();
            ys.sort_unstable();
            ys.dedup();
            if ys.is_empty() {
                continue;
            }
            // Spec slicing: the unique pulses are converted to metric time
            // and used *directly* as slicing points (step 2/4). Stops freeze
            // the chart but not the stem's own audio timeline, so the musical
            // clock is the slicing domain.
            // Step 3: a note with c:false restarts the stem from its beginning
            // at that pulse. Every slice therefore maps back into the stem at
            // (slicing point - the restart time in force at that point).
            let mut restarts: Vec<(u64, f64)> = ch
                .notes
                .iter()
                .filter(|n| !n.c)
                .map(|n| (n.y, self.musical_ms(n.y)))
                .collect();
            restarts.sort_by(|a, b| a.0.cmp(&b.0));
            restarts.dedup_by_key(|r| r.0);
            let mut ri = 0usize;
            for (k, &y) in ys.iter().enumerate() {
                let t = self.musical_ms(y);
                while ri + 1 < restarts.len() && restarts[ri + 1].0 <= y {
                    ri += 1;
                }
                let restart = if ri < restarts.len() && restarts[ri].0 <= y {
                    restarts[ri].1
                } else {
                    0.0 // stem plays from its own beginning
                };
                let start = (t - restart).max(0.0);
                let end = ys
                    .get(k + 1)
                    .map(|&ny| (self.musical_ms(ny) - restart).max(start));
                let rid = next_ref;
                next_ref += 1;
                slices.insert(
                    rid,
                    SampleSlice { source: stem_ref, start_ms: start, end_ms: end },
                );

                // Step 5: *every* note at this pulse is assigned this same
                // slice. Polyphony 1 means the slice sounds once, not that
                // the other notes are thrown away -- a BGM note here still
                // fires the slice on the autoplay timeline.
                for n in ch.notes.iter().filter(|n| n.y == y) {
                    let t = LEAD_IN_MS + self.pulse_ms(y);
                    let volume = (1.0 + n.vol / 100.0).clamp(0.0, 1.0);
                    let pan = (n.pan / 100.0).clamp(-1.0, 1.0);
                    if n.x == 0 || n.x as usize > LANE_COUNT {
                        // BGM and the beat-7k turntable (x=8) go to BGSnd,
                        // the same group the original's IIDX-like remap uses
                        // for the scratch channel (internal 2 -> 18).
                        auto.push(AutoSample {
                            time_ms: t,
                            sample_ref: rid,
                            volume,
                            pan,
                        });
                    } else {
                        let kind = if n.l > 0 {
                            NoteKind::Hold {
                                end_ms: LEAD_IN_MS
                                    + self.pulse_ms(y.saturating_add(n.l)),
                            }
                        } else {
                            NoteKind::Tap
                        };
                        notes.push(Note {
                            time_ms: t,
                            lane: n.x as usize - 1,
                            kind,
                            sample_ref: rid,
                            volume,
                            pan,
                        });
                    }
                }
            }
        }
        if notes.is_empty() && auto.is_empty() {
            return Err(Error::Parse("bmson 谱面里没有可演奏的音符".into()));
        }

        notes.sort_by(|a, b| a.time_ms.partial_cmp(&b.time_ms).unwrap());
        auto.sort_by(|a, b| a.time_ms.partial_cmp(&b.time_ms).unwrap());
        let mut timings = vec![TimingPoint { time_ms: LEAD_IN_MS, bpm: self.init_bpm }];
        for e in &self.bpm_events {
            timings.push(TimingPoint {
                time_ms: LEAD_IN_MS + self.pulse_ms(e.y),
                bpm: e.bpm as f32,
            });
        }
        timings.sort_by(|a, b| a.time_ms.partial_cmp(&b.time_ms).unwrap());
        let last = notes
            .iter()
            .map(|n| n.end_ms())
            .chain(auto.iter().map(|a| a.time_ms))
            .fold(LEAD_IN_MS, f64::max);
        let timing_pos = Chart::build_timing_pos(&timings);
        let max_hold_ms = notes
            .iter()
            .map(|n| n.end_ms() - n.time_ms)
            .fold(0.0, f64::max);
        let total_judgement_points = notes.iter().map(|n| n.judgement_points()).sum();
        let chart = Chart {
            difficulty,
            title: self.title.clone(),
            artist: self.artist.clone(),
            level: self.level,
            base_bpm: self.init_bpm,
            notes,
            invisible: Vec::new(),
            auto,
            timings,
            scroll_events: Vec::new(),
            spacing_events: Vec::new(),
            timing_pos,
            max_hold_ms,
            duration_ms: last + 2000.0,
            total_judgement_points,
        };

        let bank = SampleBank {
            format: OjmFormat::M30,
            encryption_flag: 0,
            samples,
            warnings,
            bgm_ref: None,
            slices,
        };
        Ok((chart, self.bga_timeline(), bank))
    }
}
