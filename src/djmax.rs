//! DJMAX Online support: `.pt` charts and the `di.dat` song database.
//!
//! The original client has no single "song file". A chart is a `PTFF` file,
//! its keysounds are separately downloaded OGGs, and title / composer / genre
//! / difficulty live in a server-side song table. O2Mania 1.4.2 ships that
//! table as `plus/di.dat` and reads the unpacked `Song/<Tag>SND/<name>.ogg`
//! tree, while real song paks keep `song/<Tag>/SND/<name>.ogg` inside the
//! XIP2 archive. This module reconstructs the same three-part layout from
//! either source.
//!
//! Byte layout of `.pt` (verified against PTfluffy and O2Mania 1.4.2's
//! `0x45351e` `PTFF` check / `0x453536` header read):
//!
//! ```text
//! 0x00  "PTFF" + 20-byte header; u16 at 0x16 = number of OGG records
//! 0x18  N x 0x42 records: id u8, unknown u8, 64-byte NUL-padded filename
//!       "EZTR" + 0x4e-byte section header (72-byte name at +6)
//!       M x 0x0b BPM events: pos u16, xx, type u8, bpm f32, unknown, x
//!       "EZTR" + 0x4e-byte section header, then 0x0b note events:
//!         pos u16, xx, type u8, id u8, vol u8, pan u8, unknown u8, len u16
//! ```
//!
//! Positions are in 1/192 of a 4/4 measure (`0x503748` == 192.0 in the
//! original), so one tick is `1250 / BPM` ms. Only `type == 1` note events
//! and `type == 3` BPM events carry data.

use crate::binary::{decode_text_with, TextEncoding};
use crate::chart::{
    AutoSample, Chart, Note, NoteKind, TimingPoint, LANE_COUNT, LEAD_IN_MS,
};
use crate::error::{parse_err, Result};
use crate::ojm::{OjmFormat, Sample, SampleBank};
use crate::pak::PakArchive;
use crate::songdb::audio_key;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const OGG_RECORD: usize = 0x42;
pub const SECTION_HEADER: usize = 0x4e;
pub const EVENT_SIZE: usize = 0x0b;
pub const TICKS_PER_MEASURE: f64 = 192.0;
/// 192 ticks per 4/4 measure => 240000/BPM ms per measure => 1250/BPM per tick.
pub const MS_PER_TICK_NUM: f64 = 1250.0;
pub const DIFFS: [&str; 5] = ["ez", "nm", "hd", "mx", "sc"];

fn u16le(d: &[u8], p: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(p..p + 2)?.try_into().ok()?))
}
fn f32le(d: &[u8], p: usize) -> Option<f32> {
    Some(f32::from_le_bytes(d.get(p..p + 4)?.try_into().ok()?))
}
fn is_marker(d: &[u8], p: usize, m: &[u8]) -> bool {
    d.get(p..p + m.len()) == Some(m)
}

fn cstr(raw: &[u8]) -> String {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    // OGG filenames inside the .pt are ASCII; the rest of the metadata comes
    // from di.dat, which is EUC-KR.
    String::from_utf8_lossy(&raw[..end]).trim().to_string()
}

/// O2Mania `0x4536c1`: `0x7f` is the "default" sentinel; otherwise the low
/// six bits are divided by 63.0 (`0x503740`). The original keeps both volume
/// and pan bytes per note; PTfluffy exports them unscaled to CSV.
fn volume_of(v: u8) -> f32 {
    if v == 0x7f {
        1.0
    } else {
        ((v & 0x3f) as f32 / 63.0).clamp(0.0, 1.0)
    }
}
/// Real charts use 64 (0x40) as the centre -- e.g. every note of `ai_7k.pt`
/// has pan 64, with occasional 40/55/70/90 offsets. 0x7f remains the
/// "default" sentinel, same as volume.
fn pan_of(p: u8) -> f32 {
    if p == 0x7f {
        0.0
    } else {
        ((p as f32 - 64.0) / 64.0).clamp(-1.0, 1.0)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PtNote {
    pub pos: u32,
    pub id: u8,
    pub vol: u8,
    pub pan: u8,
    /// Length in ticks. PTfluffy treats `<= 6` as a tap and `> 6` as a hold.
    pub length: u16,
}

#[derive(Debug, Clone)]
pub struct PtTrack {
    pub name: String,
    pub notes: Vec<PtNote>,
}

#[derive(Debug, Clone)]
pub struct PtFile {
    /// (ref id, OGG filename) in declaration order.
    pub oggs: Vec<(u8, String)>,
    /// Sorted BPM changes, including `(0, initial_bpm)` as the first entry.
    pub bpm_changes: Vec<(u32, f32)>,
    pub tracks: Vec<PtTrack>,
}

impl PtFile {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        Self::from_bytes(&bytes)
    }

    pub fn from_bytes(d: &[u8]) -> Result<Self> {
        if d.len() < 0x18 || !is_marker(d, 0, b"PTFF") {
            return Err(parse_err("PTFF 文件头无效"));
        }
        let ogg_count = u16le(d, 0x16).unwrap_or(0) as usize;
        let mut p = 0x18;
        let mut oggs = Vec::new();
        for _ in 0..ogg_count {
            if p + 4 > d.len() || is_marker(d, p, b"EZTR") {
                break;
            }
            if p + OGG_RECORD > d.len() {
                return Err(parse_err("PTFF 音源表被截断"));
            }
            let id = d[p];
            let name = cstr(&d[p + 2..p + OGG_RECORD]);
            if !name.is_empty() {
                oggs.push((id, name));
            }
            p += OGG_RECORD;
        }
        // Advance to the first section header (`EZTR` + 0x4e bytes).
        while p + 4 <= d.len() && !is_marker(d, p, b"EZTR") {
            p += 1;
        }
        p = p.saturating_add(SECTION_HEADER);

        // First section is the BPM track.
        let mut bpm_changes: Vec<(u32, f32)> = Vec::new();
        let mut initial = 0.0f32;
        while p + EVENT_SIZE <= d.len() && !is_marker(d, p, b"EZTR") {
            let e = &d[p..p + EVENT_SIZE];
            if e[4] == 3 {
                let pos = u16le(e, 0).unwrap_or(0) as u32;
                let bpm = f32le(e, 5).unwrap_or(0.0);
                if bpm > 0.0 {
                    if pos == 0 {
                        initial = bpm;
                    } else {
                        bpm_changes.push((pos, bpm));
                    }
                }
            }
            p += EVENT_SIZE;
        }
        bpm_changes.sort_by_key(|x| x.0);
        bpm_changes.dedup_by_key(|x| x.0);
        let mut bpm_changes = bpm_changes;
        bpm_changes.insert(0, (0, if initial > 0.0 { initial } else { 130.0 }));

        // Every following section is a note track.
        let mut tracks = Vec::new();
        while p < d.len() {
            while p + 4 <= d.len() && !is_marker(d, p, b"EZTR") {
                p += 1;
            }
            if p + 4 > d.len() {
                break;
            }
            let name = cstr(d.get(p + 6..p + SECTION_HEADER).unwrap_or(&[][..]));
            p += SECTION_HEADER;
            let mut notes = Vec::new();
            while p + EVENT_SIZE <= d.len() && !is_marker(d, p, b"EZTR") {
                let e = &d[p..p + EVENT_SIZE];
                if e[4] == 1 {
                    notes.push(PtNote {
                        pos: u16le(e, 0).unwrap_or(0) as u32,
                        id: e[5],
                        vol: e[6],
                        pan: e[7],
                        length: u16le(e, 9).unwrap_or(0),
                    });
                }
                p += EVENT_SIZE;
            }
            tracks.push(PtTrack { name, notes });
        }
        if tracks.is_empty() {
            return Err(parse_err("PTFF 没有谱面轨道"));
        }
        Ok(Self { oggs, bpm_changes, tracks })
    }

    pub fn initial_bpm(&self) -> f32 {
        self.bpm_changes.first().map_or(130.0, |x| x.1)
    }

    /// Absolute chart time of a tick position, integrating the BPM changes.
    /// `LEAD_IN_MS` matches the OJN chart builder.
    pub fn time_at(&self, pos: u32) -> f64 {
        let mut t = LEAD_IN_MS;
        let mut prev = 0u32;
        let mut bpm = self.initial_bpm().max(1.0) as f64;
        for &(at, next) in &self.bpm_changes {
            if at >= pos {
                break;
            }
            if at > prev {
                t += (at - prev) as f64 * MS_PER_TICK_NUM / bpm;
            }
            prev = at;
            bpm = next.max(1.0) as f64;
        }
        t + (pos.saturating_sub(prev)) as f64 * MS_PER_TICK_NUM / bpm
    }

    /// Which of the seven lanes a PT track maps to, by key count. The order is
    /// PTfluffy's BMS channel mapping (7K: 11,12,13,14,15,18,19 / 5K: 11..15).
    /// 5K uses the centre five lanes `lane_range(5) == (1, 5)`: the outer two
    /// are auto-played, exactly like the original's 5-key mode.
    pub fn lane_of(track: usize, key: u8) -> Option<usize> {
        let lane = if key == 5 {
            match track {
                2 => 1, 3 => 2, 4 => 3, 5 => 4, 6 => 5, _ => return None,
            }
        } else {
            match track {
                9 => 0, 2 => 1, 3 => 2, 4 => 3, 5 => 4, 6 => 5, 10 => 6,
                _ => return None,
            }
        };
        (lane < LANE_COUNT).then_some(lane)
    }

    pub fn tick_end(&self) -> u32 {
        self.tracks
            .iter()
            .flat_map(|t| t.notes.iter().map(|n| n.pos + n.length as u32))
            .max()
            .unwrap_or(0)
    }

    pub fn build_chart(
        &self,
        key: u8,
        difficulty: &str,
        level: u16,
        title: &str,
        artist: &str,
        play_time_s: u32,
    ) -> Result<Chart> {
        let mut notes: Vec<Note> = Vec::new();
        let mut auto: Vec<AutoSample> = Vec::new();
        for (ti, t) in self.tracks.iter().enumerate() {
            let lane = Self::lane_of(ti, key);
            for n in &t.notes {
                let time_ms = self.time_at(n.pos);
                let volume = volume_of(n.vol);
                let pan = pan_of(n.pan);
                let sample_ref = n.id as u32;
                if let Some(lane) = lane {
                    let kind = if n.length > 6 {
                        NoteKind::Hold { end_ms: self.time_at(n.pos + n.length as u32) }
                    } else {
                        NoteKind::Tap
                    };
                    notes.push(Note { time_ms, lane, kind, sample_ref, volume, pan });
                } else {
                    auto.push(AutoSample { time_ms, sample_ref, volume, pan });
                }
            }
        }
        notes.sort_by(|a, b| a.time_ms.partial_cmp(&b.time_ms).unwrap());
        auto.sort_by(|a, b| a.time_ms.partial_cmp(&b.time_ms).unwrap());

        let timings: Vec<TimingPoint> = self
            .bpm_changes
            .iter()
            .map(|&(pos, bpm)| TimingPoint { time_ms: self.time_at(pos), bpm })
            .collect();
        let last = notes
            .iter()
            .map(|n| n.end_ms())
            .chain(auto.iter().map(|a| a.time_ms))
            .fold(LEAD_IN_MS, f64::max);
        let declared = self.time_at(self.tick_end());
        let duration_ms = last.max(declared).max(play_time_s as f64 * 1000.0) + 2000.0;
        let total_judgement_points = notes.iter().map(|n| n.judgement_points()).sum();
        let timing_pos = Chart::build_timing_pos(&timings);
        let max_hold_ms = notes
            .iter()
            .map(|n| n.end_ms() - n.time_ms)
            .fold(0.0, f64::max);
        // `Chart::difficulty` only has the three OJN sections; DJMAX has five
        // pattern names, so map them onto the closest slot for display. The
        // real name stays in `DjmaxSong::difficulty` / the level column.
        let shown = match difficulty {
            "ez" => crate::ojn::Difficulty::Easy,
            "nm" => crate::ojn::Difficulty::Normal,
            _ => crate::ojn::Difficulty::Hard,
        };
        Ok(Chart {
            difficulty: shown,
            title: title.to_string(),
            artist: artist.to_string(),
            level,
            base_bpm: self.initial_bpm(),
            notes,
            invisible: Vec::new(),
            auto,
            timings,
            scroll_events: Vec::new(),
            spacing_events: Vec::new(),
            timing_pos,
            max_hold_ms,
            duration_ms,
            total_judgement_points,
        })
    }

    /// Resolve the OGG keysounds from the unpacked client tree. `Sample` keeps
    /// its real path so Media Foundation / rodio can pick the codec by bytes.
    pub fn sample_bank(&self, snd_dirs: &[PathBuf]) -> SampleBank {
        self.sample_bank_with(snd_dirs, None)
    }

    /// Resolve OGG keysounds from disk first, then from the XIP2 pak the chart
    /// itself came from. Pak-resident samples have no path: rodio / Media
    /// Foundation pick the codec from the bytes, just like the original does
    /// after `0x4130e0` returns the decompressed block.
    pub fn sample_bank_with(&self, snd_dirs: &[PathBuf], pak: Option<&PakArchive>) -> SampleBank {
        let mut bank = SampleBank {
            format: OjmFormat::M30,
            encryption_flag: 0,
            samples: HashMap::new(),
            slices: HashMap::new(),
            warnings: Vec::new(),
            bgm_ref: None,
        };
        for (id, name) in &self.oggs {
            if let Some(path) = find_snd_file(snd_dirs, name) {
                match std::fs::read(&path) {
                    Ok(data) => {
                        bank.samples.insert(
                            *id as u32,
                            Sample {
                                ref_id: *id as u32,
                                name: path
                                    .file_name()
                                    .map(|s| s.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| name.clone()),
                                data,
                                path: Some(path),
                                codec_code: 0,
                            },
                        );
                    }
                    Err(e) => bank.warnings.push(format!("{} 读取失败：{e}", path.display())),
                }
                continue;
            }
            let pak_data = pak.and_then(|p| {
                let e = p.find(name)?;
                p.read(e).ok()
            });
            match pak_data {
                Some(data) => {
                    bank.samples.insert(
                        *id as u32,
                        Sample {
                            ref_id: *id as u32,
                            name: name.clone(),
                            data,
                            path: None,
                            codec_code: 0,
                        },
                    );
                }
                None => bank.warnings.push(format!("音源未找到：{name}")),
            }
        }
        bank
    }

    /// Keysound names, for the "same background music" aggregation used by the
    /// song list.
    pub fn bgm_key(&self) -> String {
        audio_key(self.oggs.iter().map(|(_, n)| n.clone()))
    }
}

fn find_snd_file(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    let mut names = vec![name.to_string()];
    if !name.to_ascii_lowercase().ends_with(".ogg") {
        names.push(format!("{name}.ogg"));
    }
    for dir in dirs {
        for n in &names {
            let p = dir.join(n.replace('\\', "/"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Candidate `Song/<Tag>SND` directories relative to the .pt file. The
/// original uses `Song\%sSND\%s` (`0x50211c`) from the client root; player
/// packs commonly put the .pt next to that `Song` folder or inside it.
pub fn snd_dirs(pt_dir: &Path, tag: &str) -> Vec<PathBuf> {
    let tail = format!("{tag}SND");
    let parent = pt_dir.parent().unwrap_or_else(|| Path::new("."));
    [
        pt_dir.join(&tail),
        pt_dir.join("Song").join(&tail),
        parent.join("Song").join(&tail),
        pt_dir.join(tag).join("SND"),
        pt_dir.to_path_buf(),
    ]
    .into_iter()
    .filter(|p| p.is_dir())
    .collect()
}

/// `Song/<Tag>/Eyecatch/<Tag>_ORG_<something>.jpg` is the original's title
/// image (`0x502fe7`). The last component varies by difficulty, so pick the
/// first JPEG in that folder when the exact name is unknown.
pub fn eyecatch_path(pt_dir: &Path, tag: &str) -> Option<PathBuf> {
    let parent = pt_dir.parent().unwrap_or_else(|| Path::new("."));
    let dirs = [
        pt_dir.join(tag).join("Eyecatch"),
        pt_dir.join("Song").join(tag).join("Eyecatch"),
        parent.join("Song").join(tag).join("Eyecatch"),
    ];
    for dir in dirs {
        let exact = dir.join(format!("{tag}_ORG.jpg"));
        if exact.is_file() {
            return Some(exact);
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut found: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| ["jpg", "jpeg", "png", "bmp"].contains(&e.to_ascii_lowercase().as_str()))
            })
            .collect();
        found.sort();
        if let Some(p) = found.into_iter().next() {
            return Some(p);
        }
    }
    None
}

/// Everything the play path needs beyond the `.pt` file itself: the tag used
/// to find `Song/<Tag>SND`, the key count / difficulty encoded in the file
/// name, and the resolved resource directories.
#[derive(Debug, Clone)]
pub struct DjmaxSong {
    pub tag: String,
    pub key: u8,
    pub difficulty: String,
    pub snd_dirs: Vec<PathBuf>,
    pub eyecatch: Option<PathBuf>,
    /// XIP2 pak supplying this chart's resources. `None` means everything is
    /// on disk; `PakRef::chart == Some` means the chart itself lives inside
    /// the pak, `None` means only keysounds / artwork do.
    pub pak: Option<PakRef>,
    /// Eyecatch image inside that pak, if the archive ships one.
    pub eyecatch_pak: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PakRef {
    pub path: PathBuf,
    /// Entry name of the `.pt` inside the pak. `None` when the chart itself is
    /// a plain `.pt` on disk and the pak only supplies keysounds / artwork.
    pub chart: Option<String>,
}

/// Find pak-supplied resources for a disk chart: prefer an archive containing
/// `song/<tag>/SND`, then one with an Eyecatch image. Also pick the cover
/// matching the chart's difficulty, since real paks ship one JPEG per pattern.
pub fn find_pak_resources(
    paks: &[(PathBuf, PakArchive)],
    tag: &str,
    difficulty: &str,
) -> (Option<PakRef>, Option<String>) {
    let norm = |s: &str| s.replace('\\', "/").to_ascii_lowercase();
    let snd = format!("song/{tag}/snd/");
    let mut best: Option<(&PathBuf, Option<String>)> = None;
    for (path, pak) in paks {
        let has_snd = pak.entries.iter().any(|e| norm(&e.name).contains(&snd));
        let eye = pick_eyecatch(pak, tag, difficulty);
        if has_snd {
            return (Some(PakRef { path: path.clone(), chart: None }), eye);
        }
        if eye.is_some() && best.is_none() {
            best = Some((path, eye));
        }
    }
    if let Some((path, eye)) = best {
        (Some(PakRef { path: path.clone(), chart: None }), eye)
    } else {
        (None, None)
    }
}

pub fn pick_eyecatch(pak: &PakArchive, tag: &str, difficulty: &str) -> Option<String> {
    // Real paks ship `song/ai/EYECATCH/AI_ORG_<ez|nm|hd|mx|sc>.jpg` plus a
    // separate `MiniEyecatch` tree. Match the tag folder and the pattern
    // suffix on the file stem so `hd` cannot match an unrelated path part.
    let folder = format!("{tag}/eyecatch/").to_ascii_lowercase();
    let suffix = format!("_{difficulty}").to_ascii_lowercase();
    let norm = |s: &str| s.replace('\\', "/").to_ascii_lowercase();
    let mut imgs: Vec<(usize, String)> = pak
        .entries
        .iter()
        .filter_map(|e| {
            let n = norm(&e.name);
            if !n.contains(&folder) {
                return None;
            }
            let file = n.rsplit('/').next().unwrap_or("");
            let (base, ext) = file.rsplit_once('.')?;
            if !["jpg", "jpeg", "png", "bmp"].contains(&ext) {
                return None;
            }
            let rank = if base.ends_with(&suffix) { 0 } else { 1 };
            Some((rank, e.name.clone()))
        })
        .collect();
    imgs.sort_by_key(|x| x.0); // stable: ties keep pak order
    imgs.into_iter().next().map(|x| x.1)
}

/// Open the pak a song came from, so charts, keysounds and cover art can all
/// be read without unpacking the archive to disk.
pub fn djmax_pak(dj: &DjmaxSong) -> Option<PakArchive> {
    let r = dj.pak.as_ref()?;
    PakArchive::open(&r.path).ok()
}

/// `*.pak` files in (or just above) a song library. The original loads
/// `%s%s.pak` / `%s%s_%04d.pak` from the client root; packs commonly put them
/// beside the `.pt` files or in the library root.
pub fn scan_paks(dir: &Path) -> Vec<(PathBuf, PakArchive)> {
    let parent = dir.parent().unwrap_or_else(|| Path::new("."));
    let mut dirs = vec![dir.to_path_buf(), parent.to_path_buf()];
    if let Ok(rd) = std::fs::read_dir(dir) {
        dirs.extend(rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()));
    }
    let mut paths: Vec<PathBuf> = Vec::new();
    for d in dirs {
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_file()
                    && p.extension().and_then(|x| x.to_str())
                        .is_some_and(|x| x.eq_ignore_ascii_case("pak"))
                {
                    paths.push(p);
                }
            }
        }
    }
    paths.sort();
    paths.dedup();
    paths.into_iter().filter_map(|p| {
        let a = PakArchive::open(&p).ok()?;
        Some((p, a))
    }).collect()
}

/// `.pt` filenames encode tag, key count and difficulty. Real DJMAX Online
/// charts use `<tag>_<5|7>k[难度]` (`ai_5k.pt`, `ai_7kMX.pt`); PTfluffy also
/// supports `<tag>_<diff>_<key>` and `<tag>_<key><diff>`. This accepts all
/// three, plus a `_remix` style tag suffix, and defaults to 7K / HD like the
/// original (PTfluffy's `getFormalDifficultyName` default is HARD).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtStem {
    pub tag: String,
    pub key: u8,
    pub difficulty: String,
}

pub fn parse_stem(stem: &str) -> PtStem {
    let parts: Vec<&str> = stem.split('_').filter(|s| !s.is_empty()).collect();
    let mut key = 0u8;
    let mut diff = String::new();
    let mut tag_parts: Vec<&str> = Vec::new();
    for (i, &p) in parts.iter().enumerate() {
        let l = p.to_ascii_lowercase();
        if i == 0 {
            tag_parts.push(p);
            continue;
        }
        if l == "5" || l == "7" {
            key = l.as_bytes()[0] - b'0';
            continue;
        }
        let b = l.as_bytes();
        // `<5|7>k<diff>` / `<5|7>k`: the naming used by real DJMAX Online
        // charts (ai_5k.pt, ai_7kMX.pt). `k` is a key-count marker, not part
        // of the tag; an omitted difficulty defaults to HD (PTfluffy's
        // getFormalDifficultyName default is HARD).
        if (b[0] == b'5' || b[0] == b'7') && l.get(1..2) == Some("k") {
            key = b[0] - b'0';
            if let Some(d) = l.get(2..4) {
                if DIFFS.contains(&d) {
                    diff = d.to_string();
                }
            }
            continue;
        }
        if (b[0] == b'5' || b[0] == b'7') {
            if let Some(d) = l.get(1..3) {
                if DIFFS.contains(&d) {
                    key = b[0] - b'0';
                    diff = d.to_string();
                    continue;
                }
            }
        }
        if DIFFS.contains(&l.as_str()) {
            diff = l;
            continue;
        }
        // Anything else (e.g. `remix`) is part of the tag, as in PTfluffy.
        tag_parts.push(p);
    }
    PtStem {
        tag: tag_parts.join("_"),
        key: if key == 0 { 7 } else { key },
        difficulty: if diff.is_empty() { "hd".to_string() } else { diff },
    }
}

pub fn diff_index(d: &str) -> usize {
    DIFFS.iter().position(|&x| x == d.to_ascii_lowercase().as_str()).unwrap_or(2)
}

/// One row of `plus/di.dat`, i.e. the local mirror of the server's songinfo
/// and levelinfo tables. The original file is EUC-KR and the repaired copy
/// shipped here is UTF-8; titles carry the only non-ASCII text (e.g.
/// `♪_바람에게_부탁해`), every other column is ASCII.
#[derive(Debug, Clone)]
pub struct DjmaxMeta {
    pub title: String,
    pub subtitle: String,
    pub genre: String,
    pub composer: String,
    pub artist: String,
    pub bpm: f32,
    pub play_time_s: u32,
    pub tag: String,
    pub own_bg: bool,
    /// EZ / NM / HD / MX / SC. 99 in the file means "no such pattern".
    pub levels_5: [u16; 5],
    pub levels_7: [u16; 5],
}

impl DjmaxMeta {
    pub fn level(&self, key: u8, difficulty: &str) -> u16 {
        let arr = if key == 5 { &self.levels_5 } else { &self.levels_7 };
        let v = arr[diff_index(difficulty)];
        if v >= 99 { 0 } else { v }
    }
    pub fn title_display(&self) -> String {
        let t = self.title.replace('_', " ").trim().to_string();
        if t.is_empty() { self.tag.clone() } else { t }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DjmaxDb {
    pub by_tag: HashMap<String, DjmaxMeta>,
}

impl DjmaxDb {
    pub fn parse(bytes: &[u8]) -> Self {
        let mut db = Self::default();
        // The original `plus/di.dat` is EUC-KR; the repaired copy is saved as
        // UTF-8 (optionally with a BOM). Detect the whole-file encoding once
        // so mixed-script titles never turn into mojibake.
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf][..]).unwrap_or(bytes);
        let utf8 = std::str::from_utf8(bytes).is_ok();
        for line in bytes.split(|&b| b == b'\n') {
            let line = line.strip_suffix(&b"\r"[..]).unwrap_or(line);
            if line.is_empty() {
                continue;
            }
            let cols: Vec<&[u8]> = line.split(|&b| b == b',').collect();
            if cols.len() < 24 || cols[0] == b"ID_".as_slice() {
                continue;
            }
            let text = |i: usize| -> String {
                let raw = cols[i];
                if utf8 {
                    String::from_utf8_lossy(raw).trim().trim_matches('\u{feff}').to_string()
                } else {
                    String::from_utf8_lossy(raw).trim().to_string()
                }
            };
            let title = if utf8 {
                String::from_utf8_lossy(cols[1]).trim().trim_matches('\u{feff}').to_string()
            } else {
                decode_text_with(cols[1], TextEncoding::EucKr)
                    .trim_matches('"')
                    .trim()
                    .to_string()
            };
            let tag = text(13);
            if tag.is_empty() {
                continue;
            }
            let meta = DjmaxMeta {
                title,
                subtitle: text(2),
                genre: text(4),
                composer: text(7),
                artist: text(10),
                bpm: text(6).parse().unwrap_or(0.0),
                play_time_s: text(12).parse().unwrap_or(0),
                tag: tag.clone(),
                own_bg: cols[15] == b"own".as_slice(),
                // di.dat flattens the 5K and 7K levelinfo rows in key order.
                levels_5: levels(cols[19]),
                levels_7: levels(cols[21]),
            };
            db.by_tag.insert(tag.to_ascii_lowercase(), meta);
        }
        db
    }

    /// Look for `di.dat` near a song library and beside the exe (`plus/`),
    /// which is where O2Mania ships it.
    pub fn load_near(dir: &Path) -> Self {
        Self::load_near_with(dir, &scan_paks(dir))
    }

    /// Same as `load_near`, reusing already-opened XIP2 archives.
    pub fn load_near_with(dir: &Path, paks: &[(PathBuf, PakArchive)]) -> Self {
        let exe = crate::library::exe_dir();
        let parent = dir.parent().unwrap_or_else(|| Path::new("."));
        for p in [
            dir.join("di.dat"),
            dir.join("plus").join("di.dat"),
            parent.join("di.dat"),
            parent.join("plus").join("di.dat"),
            exe.join("plus").join("di.dat"),
            exe.join("di.dat"),
        ] {
            if let Ok(bytes) = std::fs::read(&p) {
                let db = Self::parse(&bytes);
                if !db.by_tag.is_empty() {
                    return db;
                }
            }
        }
        for (_, pak) in paks {
            if let Some(e) = pak.find("di.dat") {
                if let Ok(data) = pak.read(e) {
                    let db = Self::parse(&data);
                    if !db.by_tag.is_empty() {
                        return db;
                    }
                }
            }
        }
        Self::default()
    }

    pub fn get(&self, tag: &str) -> Option<&DjmaxMeta> {
        self.by_tag.get(&tag.to_ascii_lowercase())
    }
    pub fn is_empty(&self) -> bool {
        self.by_tag.is_empty()
    }
}

fn levels(raw: &[u8]) -> [u16; 5] {
    let mut out = [0u16; 5];
    for (i, part) in raw.split(|&b| b == b'_').enumerate().take(5) {
        let v = String::from_utf8_lossy(part).trim().parse::<u16>().unwrap_or(0);
        out[i] = if v >= 99 { 0 } else { v };
    }
    out
}
