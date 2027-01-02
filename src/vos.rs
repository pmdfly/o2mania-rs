//! VOS (Virtual Orchestra Studio) charts, all four container generations.
//!
//! `.vos` is a MIDI-derived container, not a keysounded waveform package.
//! There are two header families:
//!
//! * **original / VOS1 (rank)**: `03 00 00 00` + a three-entry `inf`/`mid`/`EOF`
//!   segment table. Metadata uses **1-byte length prefixes**, then ~1022 bytes
//!   of padding, then 17 channels of **13-byte** records (16 accompaniment +
//!   1 play channel), then an SMF. The record's key byte is
//!   `(slot << 4) | (channel & 0x0f)`; on the play channel slot `8..=14`
//!   selects lane 0..6. The rank variant only changes header bytes (some `00`
//!   become `CD` and a VOS1 marker is added); the body is identical.
//! * **VOS022 / VOS006**: `02 00 00 00` + `"Vosctemp.trk"` + a `VOS022` /
//!   `VOS006` magic. Metadata uses **2-byte length prefixes** and five fields,
//!   then a 19-byte timing block and a 1024-byte "Effect part". Note data is
//!   grouped by instrument (a variable channel count), each note is 15 bytes
//!   with a 1-byte divider between records, and the player's key assignments
//!   live in a separate *playing information* segment indexed by
//!   `(track, tone-within-track)`. VOS022 inserts 4 blank bytes before it;
//!   VOS006 does not.
//!
//! Every generation shares the same timing model: 3072 MTIME ticks per
//! measure (768 per quarter) regardless of BPM, and the BPM comes only from
//! `FF 51 03` events in the trailing SMF. `ms_at_quarter` integrates that map
//! and `Chart` gets the resulting `TimingPoint` list, so the GUI's
//! `build_timing_pos` agrees with the parser on one piecewise timeline.
//!
//! There are no waveform files to load. `0x43e670` writes the VOS out to
//! `.\Tmp.mid` and hands it to DirectMusic for the accompaniment (`0x5019c4`),
//! while `0x458740` sends a playable note's short message on key press through
//! `0x43dd60`. `build()` mirrors that split: a chart-time-stamped `MidiEvent`
//! queue plus a packed short message in `sample_ref`. `MidiPlayer` opens the
//! system synthesizer for both, so music gear only moves event times.
//!
//! Layout follows the community reverse-engineering notes ("Vos File
//! Analysis" by vilinwei, "VOS vs. MIDI", and the Fudan BBS VOS022 repost).
//! The original-format branch is calibrated against two real charts
//! (`Contra.vos` and `salamander...super ver.vos`): their 17 channel blocks
//! consume exactly the bytes up to the declared SMF address, which pinned the
//! 13-byte record, the 22-byte channel head, the key-byte encoding, the
//! `0x80` hold flag, the `0x80000000` percussion flag and the 10-entry genre
//! table. Creator-era files have no real corpus here, so that branch is still
//! strict: it walks the documented blocks in order and rejects anything that
//! does not line up.

use crate::binary::{decode_text_with, detect_encoding, Reader};
use crate::chart::{Chart, Note, NoteKind, TimingPoint, LEAD_IN_MS, LANE_COUNT};
use crate::error::{parse_err, Result};
use crate::midi::MidiEvent;
use crate::ojn::Difficulty;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// MTIME ticks per quarter note; the SMF's own division is used only to
/// convert its tempo-event ticks into quarters.
pub const TICKS_PER_QUARTER: f64 = 768.0;
/// Flag in `Note::sample_ref` marking a VOS playable note. The low 24 bits
/// are a MIDI short message in the original's own layout: `0x43dd60` writes
/// `bl` to PMSG+0x38 (status), `ebx>>8` to +0x39 (pitch) and `ebx>>16` to
/// +0x3a (velocity); `0x4587b8` likewise rebuilds the velocity in bits
/// 16..23. So it is `status | pitch<<8 | velocity<<16`, exactly the packing
/// `MidiEvent::message` / `midiOutShortMsg` expect. `Play::on_press` sends it
/// on key press; accompaniment stays on the chart clock.
pub const VOS_KEY_REF: u32 = 0x8000_0000;
/// Original format: 16 accompaniment channels + 1 play channel.
pub const CHANNEL_COUNT: usize = 17;
pub const PLAY_CHANNEL: usize = 16;
const RECORD_SIZE: usize = 13;
const CHANNEL_HEAD: usize = 22; // 4 instrument + 4 count + 14 padding
/// VOS022/VOS006: 15-byte note record with a 1-byte divider between records.
const NOTE_SIZE_V2: usize = 15;
/// VOS022/VOS006: `00 [level] 0A 00 "Mixed Mode" 00 00 00 00`.
const DIVIDER_SIZE_V2: usize = 18;

/// VOS022/VOS006 `song type` codes (0..10), from "VOS vs. MIDI".
pub const GENRES: [&str; 11] = [
    "Pop", "Korea Pop", "Japan Pop", "Rock", "Metal", "Jazz",
    "Classic", "New Age", "TV & OST", "Game & Anime", "Other",
];

/// Original / VOS1 `music type` codes (0..9), from the `dump_vos` corpus
/// notes. They are a *different* table from the Creator-era song types:
/// e.g. code 5 is "Game & Anime" here but "Jazz" in `GENRES`. Real charts
/// (Contra, Salamander) use code 5, which is what made the mismatch visible.
pub const GENRES_V1: [&str; 10] = [
    "Pop", "New Age", "Techno", "Rock", "SoundTrack",
    "Game & Anime", "Jazz", "CenturyEnd", "Classical", "Other",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VosFormat {
    /// `03 00 00 00` + inf/mid/EOF segment table, self-made (non-rank) chart.
    Original,
    /// Original layout with `CD` header bytes and a VOS1 marker: rank song.
    Rank,
    /// Creator-era chart with the 4-byte blank before playing information.
    Vos022,
    /// Same as VOS022 without that blank.
    Vos006,
}

impl VosFormat {
    pub fn label(self) -> &'static str {
        match self {
            VosFormat::Original => "VOS (original)",
            VosFormat::Rank => "VOS1 (rank)",
            VosFormat::Vos022 => "VOS022",
            VosFormat::Vos006 => "VOS006",
        }
    }

    fn is_creator(self) -> bool {
        matches!(self, VosFormat::Vos022 | VosFormat::Vos006)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct VosTempo {
    /// Position in quarter notes (SMF ticks / division).
    pub quarter: f64,
    pub bpm: f32,
}

/// A short channel message from the trailing SMF (program change, controller,
/// aftertouch, ...), with its absolute SMF tick. The original feeds the whole
/// `.\Tmp.mid` to DirectMusic's loader, so these events configure the port's
/// instruments and controllers; parsing only `FF 51` discarded them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SmfMsg {
    pub tick: u32,
    pub status: u8,
    pub data1: u8,
    pub data2: u8,
}

#[derive(Debug, Clone, Copy)]
pub struct VosNote {
    /// MTIME tick of the note-on.
    pub tick: u32,
    /// MTIME tick length of the note (note-off is at tick + length).
    pub length: u32,
    /// MIDI pitch (0..127).
    pub pitch: u8,
    /// MIDI velocity (0..127).
    pub velocity: u8,
    /// GM instrument of the owning channel.
    pub instrument: u32,
    /// 0x90..0x9F: note-on status with the MIDI channel in the low nibble.
    pub track: u8,
    /// Playable lane, already resolved from the play channel's key byte
    /// (original) or the playing-information segment (VOS022/VOS006).
    pub lane: Option<usize>,
    /// 0x80 / long-note flag marks a hold.
    pub hold: bool,
    pub channel: usize,
}

impl VosNote {
    /// Playable lane, or `None` when the record belongs to the accompaniment.
    pub fn lane(&self) -> Option<usize> {
        self.lane
    }
}

#[derive(Debug, Clone)]
pub struct VosFile {
    pub format: VosFormat,
    pub title: String,
    pub artist: String,
    pub noter: String,
    pub genre: String,
    /// 1..10 level shown by VOS Creator.
    pub level: u16,
    /// Declared song length in seconds, when the header carries it.
    pub declared_seconds: u32,
    /// Start of the trailing SMF.
    pub midi_addr: usize,
    /// Division (ticks per quarter) of the trailing SMF.
    pub division: u16,
    pub tempos: Vec<VosTempo>,
    /// Non-tempo SMF channel messages, replayed to the MIDI port on the
    /// chart clock (the DirectMusic loader's job in the original).
    pub smf_msgs: Vec<SmfMsg>,
    pub notes: Vec<VosNote>,
    /// Scan-only: no `VosNote` is retained. `duration_ms` reads this value,
    /// computed with the same `ms_at_quarter` walk over the same tempo map.
    scan: bool,
    scan_duration_ms: f64,
}

fn le_u32(data: &[u8], at: usize) -> Result<u32> {
    data.get(at..at + 4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .ok_or_else(|| parse_err(format!("VOS 读取越界 @{at:#x}")))
}

fn detect(data: &[u8]) -> Result<VosFormat> {
    if data.len() >= 0x20
        && &data[0..4] == &[0x02u8, 0, 0, 0][..]
        && &data[4..8] == &[0x0cu8, 0, 0, 0][..]
        && &data[8..20] == &b"Vosctemp.trk"[..]
    {
        return if &data[0x18..0x1e] == &b"VOS022"[..] {
            Ok(VosFormat::Vos022)
        } else if &data[0x18..0x1e] == &b"VOS006"[..] {
            Ok(VosFormat::Vos006)
        } else {
            Err(parse_err("VOS Creator 版本号无法识别"))
        };
    }
    if data.len() >= 0x40
        && &data[0..4] == &[0x03u8, 0, 0, 0][..]
        && &data[4..8] == &[0x40u8, 0, 0, 0][..]
        && &data[0x08..0x0b] == &b"inf"[..]
        && &data[0x1c..0x1f] == &b"mid"[..]
        && &data[0x30..0x33] == &b"EOF"[..]
    {
        // VOS1 rank songs keep the original layout but replace some reserved
        // header zeros with CD and add a VOS1 marker. Only the segment table's
        // reserved bytes are inspected, so a genuine all-zero header is never
        // mistaken for a rank song.
        let rank = data[0x0b..0x18].contains(&0xCD)
            || data[0x1f..0x2c].contains(&0xCD)
            || data[0x33..0x40].contains(&0xCD)
            || data[0x08..0x40].windows(4).any(|w| w == &b"VOS1"[..]);
        return Ok(if rank { VosFormat::Rank } else { VosFormat::Original });
    }
    Err(parse_err("VOS 头部标记缺失或版本不支持"))
}

/// Decode a text field with the encoding voted over all of a file's fields
/// (VOS titles are GBK / EUC-KR / Shift-JIS), then trim.
fn decode_fields(fields: &[Vec<u8>]) -> Vec<String> {
    let raws: Vec<&[u8]> = fields.iter().map(|v| v.as_slice()).collect();
    let enc = detect_encoding(&raws);
    fields.iter().map(|v| decode_text_with(v, enc)).collect()
}

/// Original / VOS1: four `u8 length + bytes` fields, then
/// `u8 music type, u8 extended type, u32 total time(ms), u8 level`.
/// The level byte is 0-based (`0x05` means Lv6).
fn metadata_v1(data: &[u8], start: usize) -> Result<(Vec<Vec<u8>>, usize, u8, u32, u16)> {
    let mut p = start;
    let mut fields = Vec::with_capacity(4);
    for _ in 0..4 {
        let n = *data.get(p).ok_or_else(|| parse_err("VOS 元数据截断"))? as usize;
        p += 1;
        let b = data.get(p..p + n).ok_or_else(|| parse_err("VOS 元数据截断"))?;
        fields.push(b.to_vec());
        p += n;
    }
    let tail = data.get(p..p + 7).ok_or_else(|| parse_err("VOS 元数据尾部截断"))?;
    let genre_code = tail[0];
    let total_ms = u32::from_le_bytes(tail[2..6].try_into().unwrap());
    let level = tail[6] as u16 + 1;
    Ok((fields, p + 7, genre_code, total_ms, level))
}

/// VOS022/VOS006: five `u16 length + bytes` fields, then
/// `u8 song type, u8 volume, u32 ignored, u32 speed, u8 ignored,
///  u32 MTIME, u32 RTIME(ms)` = 19 bytes.
fn metadata_v2(data: &[u8], start: usize) -> Result<(Vec<Vec<u8>>, usize, u8, u32)> {
    let mut r = Reader::at(data, start);
    let mut fields = Vec::with_capacity(5);
    for _ in 0..5 {
        let n = r.u16()? as usize;
        if n > 4096 {
            return Err(parse_err(format!("VOS 元数据字段过长: {n}")));
        }
        fields.push(r.bytes(n)?.to_vec());
    }
    let p = r.pos();
    let tail = data.get(p..p + 19).ok_or_else(|| parse_err("VOS 元数据尾部截断"))?;
    let song_type = tail[0];
    let rtime_ms = u32::from_le_bytes(tail[15..19].try_into().unwrap());
    Ok((fields, p + 19, song_type, rtime_ms))
}

/// Try to parse exactly 17 original-format channels from `start`, returning
/// `(notes, end)`. Requiring the end to hit `midi_addr` exactly is what makes
/// the padding length harmless: only a real channel block can consume the
/// bytes up to the declared SMF address.
/// Facts `duration_ms` would read back from the notes, accumulated during a
/// scan-only parse. `ms_at_quarter` is monotonic in its quarter argument, so
/// the maximum end tick is enough to reproduce the exact maximum.
#[derive(Debug, Default, Clone, Copy)]
struct VosScanFacts {
    has_note: bool,
    max_end_tick: u32,
}

impl VosScanFacts {
    fn note(&mut self, tick: u32, length: u32) {
        self.has_note = true;
        self.max_end_tick = self.max_end_tick.max(tick.saturating_add(length));
    }
    fn duration_ms(&self, tempos: &[VosTempo]) -> f64 {
        ms_at_quarter(self.max_end_tick as f64 / TICKS_PER_QUARTER, tempos)
            .max(LEAD_IN_MS)
    }
}

fn channels_v1(data: &[u8], start: usize, midi_addr: usize, scan: bool)
    -> Result<Option<(Vec<VosNote>, usize, VosScanFacts)>>
{
    let mut r = Reader::at(data, start);
    let mut notes = Vec::new();
    let mut facts = VosScanFacts::default();
    for channel in 0..CHANNEL_COUNT {
        if r.pos() + CHANNEL_HEAD > midi_addr {
            return Ok(None);
        }
        // The high bit of the instrument field marks a percussion / drum
        // channel (real charts use 0x80000000). Only the low 7 bits carry a
        // GM program number; keeping the flag in the dedup key would merely
        // split one timbre into two identical WAVs.
        let instrument = r.u32()? & 0x7f;
        let count = r.u32()? as usize;
        if count > 200_000 || r.pos() + 14 + count * RECORD_SIZE > midi_addr + 4 {
            return Ok(None);
        }
        r.skip(14)?;
        for _ in 0..count {
            let rec = r.bytes(RECORD_SIZE)?;
            // u32 tick, u32 length, then five bytes.
            let tick = u32::from_le_bytes(rec[0..4].try_into().unwrap());
            let length = u32::from_le_bytes(rec[4..8].try_into().unwrap());
            let track = rec[8];
            let pitch = rec[9];
            let velocity = rec[10];
            let key = rec[11];
            let hold = rec[12] & 0x80 != 0;
            if track & 0xf0 != 0x90 || pitch > 127 || velocity > 127 {
                return Ok(None);
            }
            // The key byte is `(slot << 4) | (channel & 0x0f)`.
            // On the play channel the slot takes the values 8..=14, one per
            // lane; accompaniment channels use slots 0..6. Real charts
            // (Contra, Salamander) confirmed this: the play channel's seven
            // high nibbles each repeat the exact note counts of a mirrored
            // accompaniment channel, and the low nibble is 0 for channel 16.
            // The old `8..=14` check on the whole byte found no lanes at all.
            let slot = key >> 4;
            let lane = if channel == PLAY_CHANNEL && (8..=14).contains(&slot) {
                Some((slot - 8) as usize)
            } else {
                None
            };
            if scan {
                facts.note(tick, length);
            } else {
                notes.push(VosNote {
                    tick, length, pitch, velocity, instrument, track, lane, hold, channel,
                });
            }
        }
    }
    // Some generations insert 4 bytes between the note data and the SMF.
    if r.pos() != midi_addr && r.pos() + 4 != midi_addr {
        return Ok(None);
    }
    Ok(Some((notes, r.pos(), facts)))
}

/// Real charts put the channel block one byte after `meta_end + 1022`
/// (the metadata tail has one extra byte before the padding), so scan a small
/// window around the documented offset rather than pinning it. The exact-fit
/// check in `channels_v1` still guarantees we land on real data.
fn locate_channels_v1(data: &[u8], hint: usize, midi_addr: usize, scan: bool)
    -> Result<(Vec<VosNote>, VosScanFacts)>
{
    let lo = hint.saturating_sub(32);
    let hi = hint.saturating_add(32).min(midi_addr);
    for start in lo..=hi {
        if let Some((notes, _, facts)) = channels_v1(data, start, midi_addr, scan)? {
            return Ok((notes, facts));
        }
    }
    Err(parse_err("VOS 频道信息无法与 MIDI 段对齐"))
}

/// Locate `MThd` at or shortly after `from`. The segment table declares the
/// start of the `mid` segment, which may begin with a small wrapper.
fn find_smf(data: &[u8], from: usize) -> Result<usize> {
    let hi = (from + 128).min(data.len().saturating_sub(4));
    if data.get(from..from + 4) == Some(&b"MThd"[..]) {
        return Ok(from);
    }
    for p in from..=hi {
        if data.get(p..p + 4) == Some(&b"MThd"[..]) {
            return Ok(p);
        }
    }
    Err(parse_err("VOS 尾部缺少 MThd"))
}

fn vlq(data: &[u8], pos: &mut usize) -> Option<u32> {
    let mut v = 0u32;
    for _ in 0..4 {
        let b = *data.get(*pos)?;
        *pos += 1;
        v = (v << 7) | (b & 0x7f) as u32;
        if b & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

/// Read `MThd` + every `MTrk` for `FF 51 03` (set tempo) events.
fn smf(data: &[u8], start: usize) -> Result<(u16, Vec<VosTempo>, Vec<SmfMsg>)> {
    let end = data.len();
    if start + 14 > end || &data[start..start + 4] != &b"MThd"[..] {
        return Err(parse_err("VOS 尾部缺少 MThd"));
    }
    let hlen = u32::from_be_bytes(data[start + 4..start + 8].try_into().unwrap()) as usize;
    let division = u16::from_be_bytes(data[start + 12..start + 14].try_into().unwrap());
    if division == 0 || hlen < 6 {
        return Err(parse_err("VOS SMF division 无效"));
    }
    let mut pos = start + 8 + hlen;
    let mut tempos: Vec<(u32, f32)> = Vec::new();
    let mut msgs: Vec<SmfMsg> = Vec::new();
    let mut tracks = 0;
    while pos + 8 <= end && tracks < 64 {
        if &data[pos..pos + 4] != &b"MTrk"[..] {
            break;
        }
        let len = u32::from_be_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let body = pos + 8;
        let stop = (body + len).min(end);
        let mut p = body;
        let mut tick = 0u32;
        let mut running: Option<u8> = None;
        while p < stop {
            let Some(dt) = vlq(data, &mut p) else { break };
            tick = tick.saturating_add(dt);
            let Some(mut status) = data.get(p).copied() else { break };
            if status & 0x80 != 0 {
                p += 1;
                running = Some(status);
            } else {
                status = running.unwrap_or(0);
            }
            if status == 0xff {
                let Some(kind) = data.get(p).copied() else { break };
                p += 1;
                let Some(n) = vlq(data, &mut p) else { break };
                let n = n as usize;
                if p + n > stop {
                    break;
                }
                if kind == 0x51 && n >= 3 {
                    let us = ((data[p] as u32) << 16)
                        | ((data[p + 1] as u32) << 8)
                        | data[p + 2] as u32;
                    if us > 0 {
                        tempos.push((tick, 60_000_000.0 / us as f32));
                    }
                }
                p += n;
            } else if status == 0xf0 || status == 0xf7 {
                let Some(n) = vlq(data, &mut p) else { break };
                p += n as usize;
            } else {
                let data_bytes = match status & 0xf0 {
                    0xc0 | 0xd0 => 1,
                    _ => 2,
                };
                // Channel voice messages (0x80..=0xEF), including running
                // status. DirectMusic's loader consumes these to set up
                // PChannel instruments, volume, pan and effects.
                if (0x80..0xf0).contains(&status) && p + data_bytes <= stop {
                    msgs.push(SmfMsg {
                        tick,
                        status,
                        data1: data[p],
                        data2: if data_bytes == 2 { data[p + 1] } else { 0 },
                    });
                }
                p += data_bytes;
            }
            if p > stop {
                break;
            }
        }
        pos = stop;
        tracks += 1;
    }
    tempos.sort_by_key(|t| t.0);
    tempos.dedup_by_key(|t| t.0);
    let out = tempos
        .iter()
        .map(|&(t, bpm)| VosTempo {
            quarter: t as f64 / division as f64,
            bpm,
        })
        .collect();
    Ok((division, out, msgs))
}

/// Absolute chart time of a quarter-note position, integrating the SMF tempo
/// map. A quarter at BPM b costs `60000 / b` ms; tempo changes take effect at
/// their own tick, so every segment uses the bpm established before it.
pub fn ms_at_quarter(quarter: f64, tempos: &[VosTempo]) -> f64 {
    let bpm0 = tempos.first().map_or(120.0, |t| t.bpm).max(1.0) as f64;
    let mut t = LEAD_IN_MS;
    let mut q0 = 0.0;
    let mut bpm = bpm0;
    for tp in tempos {
        if tp.quarter > quarter {
            break;
        }
        if tp.quarter > q0 {
            t += (tp.quarter - q0) * 60_000.0 / bpm;
        }
        q0 = tp.quarter;
        bpm = tp.bpm.max(1.0) as f64;
    }
    if quarter > q0 {
        t += (quarter - q0) * 60_000.0 / bpm;
    }
    t
}

/// Turn the SMF tempo map into the chart's `TimingPoint` list. `time_ms` of
/// each point is exactly `ms_at_quarter` at that quarter, so the GUI's
/// `build_timing_pos` and this parser agree on the same piecewise timeline.
fn timing_points(tempos: &[VosTempo]) -> Vec<TimingPoint> {
    let bpm0 = tempos.first().map_or(120.0, |t| t.bpm);
    let mut out = vec![TimingPoint { time_ms: LEAD_IN_MS, bpm: bpm0 }];
    for tp in tempos.iter().skip(1) {
        out.push(TimingPoint {
            time_ms: ms_at_quarter(tp.quarter, tempos),
            bpm: tp.bpm,
        });
    }
    out
}

/// A VOS022/VOS006 note before the playing-information segment has assigned
/// its lane. `tone` is its 0-based index within the track.
#[derive(Debug, Clone, Copy)]
struct RawNoteV2 {
    channel: usize,
    instrument: u32,
    tick: u32,
    length: u32,
    pitch: u8,
    velocity: u8,
    track: u8,
    hold: bool,
    playable: bool,
    tone: u32,
}

impl VosFile {
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let data = std::fs::read(path.as_ref())
            .map_err(|e| parse_err(format!("{}: {e}", path.as_ref().display())))?;
        Self::from_bytes(&data)
    }

    /// Song-list scan entry: same parse, without retaining the note objects.
    pub fn load_scan(path: impl AsRef<Path>) -> Result<Self> {
        let data = std::fs::read(path.as_ref())
            .map_err(|e| parse_err(format!("{}: {e}", path.as_ref().display())))?;
        Self::from_bytes_scan(&data)
    }

    pub fn from_bytes(data: &[u8]) -> Result<Self> {
        Self::from_bytes_impl(data, false)
    }

    pub fn from_bytes_scan(data: &[u8]) -> Result<Self> {
        Self::from_bytes_impl(data, true)
    }

    fn from_bytes_impl(data: &[u8], scan: bool) -> Result<Self> {
        let format = detect(data)?;
        if format.is_creator() {
            parse_creator(data, format, scan)
        } else {
            parse_original(data, format, scan)
        }
    }

    pub fn bpm(&self) -> f32 {
        self.tempos.first().map_or(120.0, |t| t.bpm)
    }

    /// Latest note-off in chart time (ms), for the list's duration column.
    pub fn duration_ms(&self) -> f64 {
        if self.scan {
            return self.scan_duration_ms;
        }
        self.notes
            .iter()
            .map(|n| ms_at_quarter((n.tick + n.length) as f64 / TICKS_PER_QUARTER, &self.tempos))
            .fold(LEAD_IN_MS, f64::max)
    }

    /// Build the playable chart and the chart-time-stamped MIDI message queue.
    /// There is no waveform bank: accompaniment note-on / note-off events run
    /// on the play clock, while a playable note's note-on is packed into its
    /// `sample_ref` and sent by `Play::on_press` (note-off on release), so the
    /// player really plays the melody. Music gear moves the clock events in
    /// time without resampling any sound.
    ///
    /// `key_volume` / `bg_volume` come from the settings sliders: the original
    /// has one master volume on its DirectMusic performance, while this port
    /// keeps the waveform chain's playable/accompaniment split by scaling the
    /// two groups' note velocities (master volume goes to the port as CC7).
    pub fn build(&self, key_volume: f32, bg_volume: f32) -> Result<(Chart, Vec<MidiEvent>)> {
        let timings = timing_points(&self.tempos);
        let time_of = |tick: u32| ms_at_quarter(tick as f64 / TICKS_PER_QUARTER, &self.tempos);
        let mut notes: Vec<Note> = Vec::new();
        let mut events: Vec<MidiEvent> = Vec::with_capacity(
            self.notes.len() * 2 + self.smf_msgs.len() + 16,
        );
        // DirectMusic's loader applies the SMF's program/controller events
        // before the segment plays. Emit them first at their own chart times;
        // a stable sort in MidiPlayer keeps their file order within a tick.
        for m in &self.smf_msgs {
            events.push(MidiEvent {
                time_ms: ms_at_quarter(m.tick as f64 / self.division as f64, &self.tempos),
                status: m.status,
                data1: m.data1,
                data2: m.data2,
            });
        }
        // When the SMF carries program changes it is authoritative; the
        // fallback below would otherwise overwrite its instruments.
        let smf_programs = self.smf_msgs.iter().any(|m| m.status & 0xf0 == 0xc0);
        let mut assigned: HashSet<(u8, u32)> = HashSet::new();
        for n in &self.notes {
            let ch = n.track & 0x0f;
            let start = time_of(n.tick);
            let end = time_of(n.tick.saturating_add(n.length)).max(start);
            let playable = n.lane().filter(|&l| l < LANE_COUNT);
            let group = if playable.is_some() { key_volume } else { bg_volume };
            // `0x45dd60(1)` fetches the KeySnd group volume, `fimul` scales
            // the note's raw velocity, and `0x4a3e80` (ftol) truncates it;
            // `0x4587b8` masks the result with 0x7f. No rounding here.
            let velocity = ((n.velocity as f32 * group.clamp(0.0, 1.0)) as u32).min(127) as u8;
            // The original loads `.\Tmp.mid` into DirectMusic so every PChannel
            // gets its GM program. Send one program change per (MIDI channel,
            // instrument) pair at that pair's first note: several VOS channels
            // can share a MIDI channel yet use different instruments.
            if !smf_programs && assigned.insert((ch, n.instrument)) {
                events.push(MidiEvent {
                    time_ms: start,
                    status: 0xc0 | ch,
                    data1: n.instrument.min(127) as u8,
                    data2: 0,
                });
            }
            if let Some(lane) = playable {
                // Keysound: the note-on goes out on the key press, not on the
                // chart clock. Its velocity already carries the key-volume
                // slider; `Play` derives the note-off from the same message.
                notes.push(Note {
                    time_ms: start,
                    lane,
                    kind: if n.hold {
                        NoteKind::Hold { end_ms: end }
                    } else {
                        NoteKind::Tap
                    },
                    sample_ref: VOS_KEY_REF
                        | ((0x90 | ch) as u32)
                        | ((n.pitch as u32) << 8)
                        | ((velocity as u32) << 16),
                    volume: (velocity as f32 / 127.0).clamp(0.05, 1.0),
                    pan: (ch as f32 - 7.5) / 7.5 * 0.4,
                });
            } else {
                // Accompaniment plays itself on the chart clock.
                events.push(MidiEvent {
                    time_ms: start,
                    status: 0x90 | ch,
                    data1: n.pitch,
                    data2: velocity,
                });
                events.push(MidiEvent {
                    time_ms: end,
                    status: 0x80 | ch,
                    data1: n.pitch,
                    data2: 0,
                });
            }
        }
        notes.sort_by(|a, b| a.time_ms.partial_cmp(&b.time_ms).unwrap_or(std::cmp::Ordering::Equal));
        if notes.is_empty() {
            return Err(parse_err("VOS 弹奏频道没有可演奏的音符"));
        }
        let declared = self.declared_seconds as f64 * 1000.0;
        let last = notes.iter().map(|n| n.end_ms()).fold(LEAD_IN_MS, f64::max);
        let duration_ms = last.max(declared) + 2000.0;
        let total_judgement_points = notes.iter().map(|n| n.judgement_points()).sum();
        let max_hold_ms = notes
            .iter()
            .map(|n| n.end_ms() - n.time_ms)
            .fold(0.0, f64::max);
        let chart = Chart {
            difficulty: Difficulty::Easy,
            title: self.title.clone(),
            artist: self.artist.clone(),
            level: self.level,
            base_bpm: self.bpm(),
            notes,
            invisible: Vec::new(),
            auto: Vec::new(),
            timings: timings.clone(),
            scroll_events: Vec::new(),
            spacing_events: Vec::new(),
            timing_pos: Chart::build_timing_pos(&timings),
            max_hold_ms,
            duration_ms,
            total_judgement_points,
        };
        Ok((chart, events))
    }
}

/// Original / VOS1 (rank) parser. The segment table is
/// `u32 3, u32 0x40, "inf"+13 zeros, u32 mid_addr, "mid"+13 zeros,
///  u32 EOF_addr, "EOF"+13 zeros`, with metadata starting at 0x40.
fn parse_original(data: &[u8], format: VosFormat, scan: bool) -> Result<VosFile> {
    let midi_addr = le_u32(data, 0x18)? as usize;
    let _file_len = le_u32(data, 0x2c)? as usize;
    if midi_addr == 0 || midi_addr >= data.len() {
        return Err(parse_err("VOS MIDI 段地址越界"));
    }
    let (fields, meta_end, genre_code, total_ms, level) = metadata_v1(data, 0x40)?;
    let text = decode_fields(&fields);
    let (division, tempos, smf_msgs) = smf(data, find_smf(data, midi_addr)?)?;
    let (notes, facts) = locate_channels_v1(data, meta_end + 1022, midi_addr, scan)?;
    if if scan { !facts.has_note } else { notes.is_empty() } {
        return Err(parse_err("VOS 谱面没有音符"));
    }
    let scan_duration_ms = if scan { facts.duration_ms(&tempos) } else { 0.0 };
    Ok(VosFile {
        format,
        title: text[0].clone(),
        artist: text[1].clone(),
        noter: text[3].clone(),
        genre: genre_name_v1(genre_code as usize).to_string(),
        level: level.min(99),
        declared_seconds: total_ms / 1000,
        midi_addr,
        division,
        tempos,
        smf_msgs,
        notes,
        scan,
        scan_duration_ms,
    })
}

/// VOS022 / VOS006 parser. Every offset after the header is derived by
/// walking the documented blocks in order; only `MThd` is searched for.
fn parse_creator(data: &[u8], format: VosFormat, scan: bool) -> Result<VosFile> {
    let (fields, meta_end, song_type, rtime_ms) = metadata_v2(data, 0x20)?;
    let text = decode_fields(&fields);
    let p = meta_end.checked_add(1024)
        .filter(|&e| e <= data.len())
        .ok_or_else(|| parse_err("VOS Effect 段越界"))?;

    // Instrument table: u32 count, then `04 + u32 instrument` per entry.
    let ninst = le_u32(data, p)? as usize;
    if ninst == 0 || ninst > 64 {
        return Err(parse_err("VOS 乐器数不合理"));
    }
    let mut q = p + 4;
    let mut instruments = Vec::with_capacity(ninst);
    for _ in 0..ninst {
        let b = data.get(q..q + 5).ok_or_else(|| parse_err("VOS 乐器表截断"))?;
        if b[0] != 0x04 {
            return Err(parse_err("VOS 乐器表标记异常"));
        }
        instruments.push(u32::from_le_bytes(b[1..5].try_into().unwrap()) & 0x7f);
        q += 5;
    }

    // Divider: `00 [level] 0A 00 "Mixed Mode" 00 00 00 00`.
    let div = data.get(q..q + DIVIDER_SIZE_V2)
        .ok_or_else(|| parse_err("VOS 难度分隔块截断"))?;
    if div[0] != 0x00 || &div[2..4] != &[0x0au8, 0x00][..]
        || &div[4..14] != &b"Mixed Mode"[..]
    {
        return Err(parse_err("VOS 难度分隔块异常"));
    }
    let level = div[1] as u16 + 1;
    q += DIVIDER_SIZE_V2;

    // Note data: one block per instrument. Each block is
    // `u32 count, 0x00`, then `count` 15-byte records separated by 1 byte
    // (the last record has no trailing divider).
    let mut raw: Vec<RawNoteV2> = Vec::new();
    let mut tone_per_track: HashMap<u8, u32> = HashMap::new();
    for (channel, &instrument) in instruments.iter().enumerate() {
        let count = le_u32(data, q)? as usize;
        q += 4;
        if q >= data.len() || data[q] != 0 || count > 200_000 {
            return Err(parse_err("VOS 音符块头异常"));
        }
        q += 1;
        for i in 0..count {
            let rec = data.get(q..q + NOTE_SIZE_V2)
                .ok_or_else(|| parse_err("VOS 音符记录截断"))?;
            q += NOTE_SIZE_V2;
            let tick = u32::from_le_bytes(rec[0..4].try_into().unwrap());
            let pitch = rec[4];
            let track = rec[5];
            let velocity = rec[6];
            let _auto_sound = rec[7]; // "不弹时是否发音"
            let long = rec[9];
            let length = u32::from_le_bytes(rec[10..14].try_into().unwrap());
            let need_play = rec[14];
            if pitch > 127 || velocity > 127 || track & 0xf0 != 0x90 {
                return Err(parse_err("VOS 音符记录字段异常"));
            }
            let tone = tone_per_track.entry(track).or_insert(0);
            let idx = *tone;
            *tone += 1;
            raw.push(RawNoteV2 {
                channel,
                instrument,
                tick,
                length,
                pitch,
                velocity,
                track,
                hold: long != 0,
                playable: need_play == 0xff,
                tone: idx,
            });
            if i + 1 < count {
                q += 1; // inter-record divider
            }
        }
    }
    if raw.is_empty() {
        return Err(parse_err("VOS 谱面没有音符"));
    }

    // VOS022 has a 4-byte blank before the playing information; VOS006 has
    // none. Use the documented difference rather than probing, so a stray
    // zero byte in a VOS006 file cannot silently shift the segment.
    let expected_blank = format == VosFormat::Vos022;
    let blank = data.get(q..q + 4) == Some(&[0u8, 0, 0, 0][..]);
    let count_at = if expected_blank && blank { q + 4 } else { q };
    let play_count = le_u32(data, count_at)? as usize;
    if play_count > raw.len() * 2 + 16 {
        return Err(parse_err("VOS 弹奏信息数量异常"));
    }
    let mut q = count_at + 4;
    let mut keys: HashMap<(u8, u32), usize> = HashMap::new();
    for _ in 0..play_count {
        let rec = data.get(q..q + 6).ok_or_else(|| parse_err("VOS 弹奏信息截断"))?;
        q += 6;
        let track = rec[0];
        let tone = u32::from_le_bytes(rec[1..5].try_into().unwrap());
        let key = rec[5];
        if key <= 6 {
            keys.insert((track, tone), key as usize);
        }
    }

    // `VOSCTEMP.mid` wrapper then the SMF; only MThd matters for the tempo.
    let midi_addr = find_smf(data, q)?;
    let (division, tempos, smf_msgs) = smf(data, midi_addr)?;

    let mut facts = VosScanFacts::default();
    for r in &raw {
        facts.note(r.tick, r.length);
    }
    let notes: Vec<VosNote> = if scan {
        if !raw.iter().any(|r| r.playable && keys.contains_key(&(r.track, r.tone))) {
            return Err(parse_err("VOS 弹奏信息没有可演奏的音符"));
        }
        Vec::new()
    } else {
        raw.iter()
            .map(|r| VosNote {
                tick: r.tick,
                length: r.length,
                pitch: r.pitch,
                velocity: r.velocity,
                instrument: r.instrument,
                track: r.track,
                lane: if r.playable { keys.get(&(r.track, r.tone)).copied() } else { None },
                hold: r.hold,
                channel: r.channel,
            })
            .collect()
    };
    if !scan && !notes.iter().any(|n| n.lane.is_some()) {
        return Err(parse_err("VOS 弹奏信息没有可演奏的音符"));
    }
    let scan_duration_ms = if scan { facts.duration_ms(&tempos) } else { 0.0 };
    Ok(VosFile {
        format,
        title: text[0].clone(),
        artist: text[1].clone(),
        noter: text[3].clone(),
        genre: genre_name(song_type as usize).to_string(),
        level: level.min(99),
        declared_seconds: rtime_ms / 1000,
        midi_addr,
        division,
        tempos,
        smf_msgs,
        notes,
        scan,
        scan_duration_ms,
    })
}

/// Creator-era `song type` -> text.
pub fn genre_name(code: usize) -> &'static str {
    GENRES.get(code).copied().unwrap_or("Other")
}

/// Original / VOS1 `music type` -> text.
pub fn genre_name_v1(code: usize) -> &'static str {
    GENRES_V1.get(code).copied().unwrap_or("Other")
}
