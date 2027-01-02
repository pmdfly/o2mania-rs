//! DJMAX Online support: `.pt` charts and the `di.dat` song database.
//!
//! The original client has no single "song file". A chart is a `PTFF` file,
//! its keysounds are separately downloaded OGGs, and title / composer / genre
//! / difficulty live in a server-side song table. O2Mania 1.4.2 ships that
//! table as a 24-column `plus/di.dat` mirror; the client itself ships the
//! wider 29-column `Song/DiscStock.csv`. The rebuild ships that CSV trimmed to
//! the columns the player uses and transcoded to UTF-8 as `assets/di.csv`. It
//! reads the unpacked `Song/<Tag>SND/<name>.ogg` tree, while real song paks
//! keep `song/<Tag>/SND/<name>.ogg` inside the XIP2 archive. Some song paks
//! also carry a one-row `Song/DiscStock.csv` for just their own tag; those
//! rows are merged into the song table at load time. This module reconstructs
//! the same three-part layout from either source.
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
    /// Scan-only: the same section walk, without building `PtNote` objects.
    /// `tick_end` and the "all tracks empty" test read these two facts instead.
    scan: bool,
    scan_tick_end: u32,
    scan_has_note: bool,
}

impl PtFile {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        Self::from_bytes(&bytes)
    }

    /// Song-list scan entry for a `.pt` on disk.
    pub fn load_scan(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        Self::from_bytes_scan(&bytes)
    }

    pub fn from_bytes(d: &[u8]) -> Result<Self> {
        Self::from_bytes_impl(d, false)
    }

    /// Song-list scan entry for `.pt` bytes (including pak entries).
    pub fn from_bytes_scan(d: &[u8]) -> Result<Self> {
        Self::from_bytes_impl(d, true)
    }

    fn from_bytes_impl(d: &[u8], scan: bool) -> Result<Self> {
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
        let (mut scan_tick_end, mut scan_has_note) = (0u32, false);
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
                    let pos = u16le(e, 0).unwrap_or(0) as u32;
                    let length = u16le(e, 9).unwrap_or(0);
                    if scan {
                        // Same `pos + length` maximum `tick_end` reads back.
                        scan_has_note = true;
                        scan_tick_end = scan_tick_end.max(pos + length as u32);
                    } else {
                        notes.push(PtNote {
                            pos,
                            id: e[5],
                            vol: e[6],
                            pan: e[7],
                            length,
                        });
                    }
                }
                p += EVENT_SIZE;
            }
            tracks.push(PtTrack { name, notes });
        }
        if tracks.is_empty() {
            return Err(parse_err("PTFF 没有谱面轨道"));
        }
        Ok(Self { oggs, bpm_changes, tracks, scan, scan_tick_end, scan_has_note })
    }

    /// Whether any note exists, in both full and scan-only parses.
    pub fn has_notes(&self) -> bool {
        if self.scan {
            self.scan_has_note
        } else {
            self.tracks.iter().any(|t| !t.notes.is_empty())
        }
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
        if self.scan {
            return self.scan_tick_end;
        }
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
        self.sample_bank_with(snd_dirs, &[])
    }

    /// Resolve OGG keysounds from disk first, then across every XIP2 pak
    /// belonging to the song (`<tag>.pak` plus `<tag>_0001.pak` and friends).
    /// Pak-resident samples have no path: rodio / Media Foundation pick the
    /// codec from the bytes, just like the original does after `0x4130e0`
    /// returns the decompressed block.
    pub fn sample_bank_with(&self, snd_dirs: &[PathBuf], paks: &[PakArchive]) -> SampleBank {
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
            let pak_data = paks.iter().find_map(|p| {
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
/// image (`0x502fe7`); the small list covers come from the sibling
/// `MiniEyecatch` tree. The last component varies by difficulty, so pick the
/// first image in that folder when the exact name is unknown.
pub fn eyecatch_path(pt_dir: &Path, tag: &str, mini: bool) -> Option<PathBuf> {
    let parent = pt_dir.parent().unwrap_or_else(|| Path::new("."));
    let folder = if mini { "MiniEyecatch" } else { "Eyecatch" };
    let dirs = [
        pt_dir.join(tag).join(folder),
        pt_dir.join("Song").join(tag).join(folder),
        parent.join("Song").join(tag).join(folder),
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
    /// Full-size Eyecatch image on disk (large cover slot, 800x600 top-left).
    pub eyecatch: Option<PathBuf>,
    /// MiniEyecatch image on disk (small / medium cover slots).
    pub mini_eyecatch: Option<PathBuf>,
    /// XIP2 pak supplying this chart's resources. `None` means everything is
    /// on disk; `PakRef::chart == Some` means the chart itself lives inside
    /// the pak, `None` means only keysounds / artwork do.
    pub pak: Option<PakRef>,
    /// Eyecatch image inside a pak, if the archive ships one.
    pub eyecatch_pak: Option<String>,
    /// MiniEyecatch image inside a pak (small / medium slots).
    pub mini_eyecatch_pak: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PakRef {
    pub path: PathBuf,
    /// Entry name of the `.pt` inside the pak. `None` when the chart itself is
    /// a plain `.pt` on disk and the pak only supplies keysounds / artwork.
    pub chart: Option<String>,
    /// Sibling archives of the same song (`<tag>_0001.pak`, ...). The original
    /// enumerates `%s%s_%04d.pak` at `0x4135f0`; keysounds, Eyecatch and BGA
    /// clips may be split across these, so all of them are searched.
    pub extra: Vec<PathBuf>,
}

/// Find pak-supplied resources for a disk chart. The original opens
/// `%s%s.pak` then `%s%s_%04d.pak` (`0x4134c0` / `0x4135f0`) for one song,
/// so a tag may own several archives; keysounds, Eyecatch and BGA clips can
/// be split across them. Return the primary archive plus its siblings, then
/// the full Eyecatch and MiniEyecatch names matching the chart's difficulty
/// from whichever pak has them.
pub fn find_pak_resources(
    paks: &[(PathBuf, PakArchive)],
    tag: &str,
    difficulty: &str,
) -> (Option<PakRef>, Option<String>, Option<String>) {
    let norm = |s: &str| s.replace('\\', "/").to_ascii_lowercase();
    let ts = tag.to_ascii_lowercase();
    let snd = format!("song/{ts}/snd/");
    let owned = format!("song/{ts}/");
    let prefix = format!("{ts}_");
    let mut candidates: Vec<(PathBuf, usize)> = Vec::new();
    for (path, pak) in paks {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let exact = stem == ts;
        let numbered = stem.strip_prefix(&prefix)
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        let has_snd = pak.entries.iter().any(|e| norm(&e.name).contains(&snd));
        let has_dir = pak.entries.iter().any(|e| norm(&e.name).contains(&owned));
        let rank = match (exact, has_snd, numbered, has_dir) {
            (true, true, _, _) => 0,
            (true, _, _, _) => 1,
            (_, true, _, _) => 2,
            (_, _, true, _) => 3,
            (_, _, _, true) => 4,
            _ => continue,
        };
        candidates.push((path.clone(), rank));
    }
    // Stable by rank, then by filename so _0001 precedes _0002 regardless of
    // the order read_dir happened to return.
    candidates.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    let mut best_eye: Option<(usize, String)> = None;
    let mut best_mini: Option<(usize, String)> = None;
    for (path, _) in &candidates {
        let Some((_, pak)) = paks.iter().find(|(p, _)| p == path) else { continue };
        for (rank, name) in eyecatch_candidates(pak, tag, difficulty, false) {
            if best_eye.as_ref().map_or(true, |(r, _)| rank < *r) {
                best_eye = Some((rank, name));
            }
        }
        for (rank, name) in eyecatch_candidates(pak, tag, difficulty, true) {
            if best_mini.as_ref().map_or(true, |(r, _)| rank < *r) {
                best_mini = Some((rank, name));
            }
        }
    }
    let mut it = candidates.into_iter();
    let Some((primary, _)) = it.next() else {
        return (None, None, None);
    };
    let extra: Vec<PathBuf> = it.map(|(p, _)| p).collect();
    (
        Some(PakRef { path: primary, chart: None, extra }),
        best_eye.map(|(_, n)| n),
        best_mini.map(|(_, n)| n),
    )
}

pub fn pick_eyecatch(pak: &PakArchive, tag: &str, difficulty: &str, mini: bool) -> Option<String> {
    eyecatch_candidates(pak, tag, difficulty, mini)
        .into_iter()
        .next()
        .map(|x| x.1)
}

fn eyecatch_candidates(pak: &PakArchive, tag: &str, difficulty: &str, mini: bool) -> Vec<(usize, String)> {
    // Real paks ship `song/ai/EYECATCH/AI_ORG_<ez|nm|hd|mx|sc>.jpg` plus a
    // separate `MiniEyecatch` tree. Match the tag folder and the pattern
    // suffix on the file stem so `hd` cannot match an unrelated path part.
    let tree = if mini { "minieyecatch" } else { "eyecatch" };
    let folder = format!("{tag}/{tree}/").to_ascii_lowercase();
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
    imgs
}

/// Open the primary pak a song came from (charts, keysounds and cover art are
/// read without unpacking). Multi-pak songs use `djmax_paks` instead.
pub fn djmax_pak(dj: &DjmaxSong) -> Option<PakArchive> {
    let r = dj.pak.as_ref()?;
    PakArchive::open(&r.path).ok()
}

/// All archives of a song, in search order: primary first, then numbered
/// siblings. Mirrors the original's `%s%s.pak` / `%s%s_%04d.pak` enumeration.
pub fn djmax_paks(dj: &DjmaxSong) -> Vec<PakArchive> {
    let Some(r) = dj.pak.as_ref() else { return Vec::new() };
    std::iter::once(&r.path)
        .chain(r.extra.iter())
        .filter_map(|p| PakArchive::open(p).ok())
        .collect()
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
        if b[0] == b'5' || b[0] == b'7' {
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

/// One row of the client's songinfo / levelinfo table. The GBK `DiscStock.csv`
/// and the older EUC-KR `di.dat` both carry non-ASCII titles (e.g. `微风祈愿`
/// and `♪_바람에게_부탁해`); the trimmed file shipped here is UTF-8.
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

/// Column positions for one of the three CSV layouts we accept, located by
/// header name rather than hard-coded offsets:
///   * `Song/DiscStock.csv` from the client (29 columns, GBK),
///   * the older `plus/di.dat` mirror (24 columns, EUC-KR or UTF-8),
///   * `assets/di.csv` shipped with this project (11 columns, UTF-8).
/// Only columns the player consumes are kept; DiscStock's fee / billing /
/// version / user-level / reference-speed fields are deliberately dropped.
#[derive(Debug, Clone, Copy)]
struct CsvLayout {
    tag: usize,
    title: usize,
    subtitle: usize,
    genre: usize,
    composer: usize,
    artist: usize,
    bpm: usize,
    play_time: usize,
    own_bg: usize,
    levels_5: usize,
    levels_7: usize,
}

fn col_name(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw)
        .trim()
        .trim_matches('\u{feff}')
        .trim_matches('"')
        .to_ascii_lowercase()
}

fn csv_layout(header: &[&[u8]]) -> Option<CsvLayout> {
    let at = |name: &str| -> Option<usize> {
        header.iter().position(|h| col_name(h) == name)
    };
    // The two DiscLevel columns share a name in the original tables; the
    // first is 5K and the second 7K, matching the server's key order.
    let disc: Vec<usize> = header
        .iter()
        .enumerate()
        .filter(|(_, h)| col_name(h).starts_with("disclevel"))
        .map(|(i, _)| i)
        .collect();
    let (levels_5, levels_7) = match (at("disclevel_5k"), at("disclevel_7k")) {
        (Some(a), Some(b)) => (a, b),
        _ if disc.len() >= 2 => (disc[0], disc[1]),
        _ => return None,
    };
    Some(CsvLayout {
        tag: at("tag")?,
        title: at("title")?,
        subtitle: at("subtitle")?,
        genre: at("genre")?,
        composer: at("composer")?,
        artist: at("artist")?,
        bpm: at("bpm")?,
        play_time: at("playtime")?,
        own_bg: at("ownbg")?,
        levels_5,
        levels_7,
    })
}

impl DjmaxDb {
    pub fn parse(bytes: &[u8]) -> Self {
        let mut db = Self::default();
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf][..]).unwrap_or(bytes);
        // Choose one encoding for the whole file so mixed-script titles never
        // turn into mojibake. DiscStock.csv is the GBK Chinese table (its
        // MVFee column distinguishes it); the older di.dat is EUC-KR.
        let utf8 = std::str::from_utf8(bytes).is_ok();
        let mut lines = bytes.split(|&b| b == b'\n');
        let Some(first) = lines.next() else { return db };
        let first = first.strip_suffix(&b"\r"[..]).unwrap_or(first);
        let header: Vec<&[u8]> = first.split(|&b| b == b',').collect();
        let non_utf8 = if header.iter().any(|h| col_name(h) == "mvfee") {
            TextEncoding::Gbk
        } else {
            TextEncoding::EucKr
        };
        let encoding = if utf8 { TextEncoding::Utf8 } else { non_utf8 };
        let Some(layout) = csv_layout(&header) else { return db };
        for line in lines {
            let line = line.strip_suffix(&b"\r"[..]).unwrap_or(line);
            if line.is_empty() {
                continue;
            }
            let cols: Vec<&[u8]> = line.split(|&b| b == b',').collect();
            let get = |i: usize| -> Option<&[u8]> { cols.get(i).copied() };
            let text = |i: usize| -> String {
                get(i).map(|r| decode_text_with(r, encoding)).unwrap_or_default()
            };
            let Some(tag_raw) = get(layout.tag) else { continue };
            let tag = decode_text_with(tag_raw, encoding);
            if tag.is_empty() {
                continue;
            }
            let meta = DjmaxMeta {
                title: text(layout.title).trim_matches('"').trim().to_string(),
                subtitle: text(layout.subtitle),
                genre: text(layout.genre),
                composer: text(layout.composer),
                artist: text(layout.artist),
                bpm: text(layout.bpm).parse().unwrap_or(0.0),
                play_time_s: text(layout.play_time).parse().unwrap_or(0),
                tag: tag.clone(),
                own_bg: get(layout.own_bg)
                    .is_some_and(|r| r.eq_ignore_ascii_case(b"own")),
                levels_5: get(layout.levels_5).map(levels).unwrap_or([0; 5]),
                levels_7: get(layout.levels_7).map(levels).unwrap_or([0; 5]),
            };
            db.by_tag.insert(tag.to_ascii_lowercase(), meta);
        }
        db
    }

    /// Fold another song table into this one. Later sources win for the same
    /// tag, matching `parse`'s own last-row-wins behaviour.
    pub fn merge(&mut self, other: Self) {
        self.by_tag.extend(other.by_tag);
    }

    /// Look for `DiscStock.csv` (the client's song table), `di.csv` or the
    /// older `di.dat` near a song library / beside the exe (including
    /// `assets/`), then inside every pak. Song paks often carry their own
    /// `Song/DiscStock.csv`: the same 29 columns but only the one row for that
    /// song. Disk keeps the original "first non-empty table wins" rule
    /// (DiscStock.csv over di.csv); every pak table is then merged by tag, so
    /// one-row song tables supplement and refresh the base instead of replacing
    /// it. When no disk table exists the trimmed `assets/di.csv` embedded in
    /// the binary is used as the base.
    pub fn load_near(dir: &Path) -> Self {
        Self::load_near_with(dir, &scan_paks(dir))
    }

    /// Same as `load_near`, reusing already-opened XIP2 archives.
    pub fn load_near_with(dir: &Path, paks: &[(PathBuf, PakArchive)]) -> Self {
        let mut db = Self::default();
        let exe = crate::library::exe_dir();
        let parent = dir.parent().unwrap_or_else(|| Path::new("."));
        let dirs = [dir.to_path_buf(), dir.join("assets"), parent.to_path_buf(), parent.join("assets"), exe.join("assets"), exe.clone()];
        'disk: for d in dirs {
            for name in ["DiscStock.csv", "di.csv", "di.dat"] {
                if let Ok(bytes) = std::fs::read(d.join(name)) {
                    let parsed = Self::parse(&bytes);
                    if !parsed.by_tag.is_empty() {
                        db = parsed;
                        break 'disk;
                    }
                }
            }
        }
        // No disk table (e.g. a portable exe moved away from its `assets/`
        // folder): fall back to the trimmed table compiled into the binary so
        // DJMAX songs still get artist / genre / level / BPM. Pak tables then
        // merge on top by tag, letting a song's own row refresh its entry.
        if db.is_empty() {
            db = Self::parse(include_bytes!("../assets/di.csv"));
        }
        for (_, pak) in paks {
            for name in ["DiscStock.csv", "di.csv", "di.dat"] {
                if let Some(e) = pak.find(name) {
                    if let Ok(data) = pak.read(e) {
                        db.merge(Self::parse(&data));
                    }
                }
            }
        }
        db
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
