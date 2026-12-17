//! OJN chart container.
//!
//! Layout follows open2jam `OJNParser.java` (Artistic License 2.0) and
//! O2Game `OJN.h`. The header is exactly 300 bytes; the last four offsets are
//! [easy, normal, hard, cover] and delimit the three note sections.

use crate::binary::{
    decode_text_with, detect_encoding, field_override, forced_euckr, Reader, TextEncoding,
};
use crate::error::{parse_err, Error, Result};
use std::path::Path;

pub const HEADER_SIZE: usize = 300;
pub const MAGIC: &[u8; 4] = b"ojn\0";
pub const MAX_EVENTS_PER_PACKAGE: usize = 192;
pub const GENRE_COUNT: usize = 11;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Difficulty {
    Easy = 0,
    Normal = 1,
    Hard = 2,
}

impl Difficulty {
    pub const ALL: [Difficulty; 3] = [Difficulty::Easy, Difficulty::Normal, Difficulty::Hard];

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn label(self) -> &'static str {
        match self {
            Difficulty::Easy => "简单",
            Difficulty::Normal => "普通",
            Difficulty::Hard => "困难",
        }
    }

    /// 选曲列表里每行难度按钮用的中文标签。
    pub fn short(self) -> &'static str {
        match self {
            Difficulty::Easy => "简单",
            Difficulty::Normal => "普通",
            Difficulty::Hard => "困难",
        }
    }

    pub fn parse(s: &str) -> Option<Difficulty> {
        match s.to_ascii_lowercase().as_str() {
            "easy" | "e" | "0" => Some(Difficulty::Easy),
            "normal" | "n" | "medium" | "1" => Some(Difficulty::Normal),
            "hard" | "h" | "2" => Some(Difficulty::Hard),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct OjnHeader {
    pub song_id: i32,
    pub encode_version: f32,
    pub genre: i32,
    pub bpm: f32,
    pub levels: [u16; 3],
    /// Total events per difficulty (includes autoplay / timing events).
    pub event_counts: [u32; 3],
    /// Playable notes per difficulty (display metadata, may disagree with the chart!).
    pub note_counts: [u32; 3],
    pub measure_counts: [u32; 3],
    pub package_counts: [u32; 3],
    pub title: String,
    pub artist: String,
    pub noter: String,
    pub ojm_file: String,
    pub thumbnail_size: u32,
    pub cover_size: u32,
    pub durations_s: [u32; 3],
    /// [easy, normal, hard, cover]. Consecutive pairs delimit note sections.
    pub note_offsets: [u32; 4],
}

impl OjnHeader {
    /// OJN 头的 genre 序号对应的中文流派名。筛选按钮与列表共用这一份表。
    pub const GENRES: [&'static str; GENRE_COUNT] = [
        "抒情", "摇滚", "舞曲", "电子", "嘻哈", "灵魂/R&B", "爵士",
        "放克", "古典", "民族", "其他",
    ];

    pub fn genre_name(&self) -> &'static str {
        let g = self.genre;
        if (0..Self::GENRES.len() as i32).contains(&g) {
            Self::GENRES[g as usize]
        } else {
            "其他"
        }
    }

    pub fn has_section(&self, d: Difficulty) -> bool {
        let i = d.index();
        self.note_offsets[i + 1] > self.note_offsets[i]
    }
}

/// Two 300-byte header dialects exist in the wild. open2jam / O2Game put
/// `title[64] artist[32]` at 108, while the File Formats Wiki describes
/// `title[58] artist[64]` at 82. All *structural* fields (bpm, counts,
/// offsets at 284) agree; only the string block differs. Score both readings
/// by the non-NUL byte count before each field's terminator and keep the
/// better one.
fn read_strings(raw: &[u8], file_name: Option<&str>) -> (String, String, String, String) {
    // Pick the layout from RAW bytes. Decoded mojibake is just as printable as
    // real text, so the old "count non-control characters" test could pick the
    // wrong layout; raw non-NUL byte counts cannot be fooled that way.
    fn field_len(field: &[u8]) -> usize {
        field.iter().take_while(|&&b| b != 0).count()
    }
    // A closure, not a nested `fn`: it needs `raw` from the enclosing scope,
    // which a fn item cannot capture (E0434).
    let layout_score = |ranges: &[(usize, usize)]| -> usize {
        ranges.iter().map(|&(a, z)| field_len(&raw[a..z])).sum()
    };
    let open_ranges = [(108, 172), (172, 204), (204, 236), (236, 268)];
    let wiki_ranges = [(82, 140), (140, 204), (204, 236), (236, 268)];
    let ranges = if layout_score(&wiki_ranges) > layout_score(&open_ranges) {
        wiki_ranges
    } else {
        open_ranges
    };
    let fields: Vec<&[u8]> = ranges.iter().map(|&(a, z)| &raw[a..z]).collect();

    // One encoding for the whole song. Guessing per field is what made short
    // artist/noter strings turn into Korean while the long title stayed right.
    let enc = if file_name.map_or(false, |n| forced_euckr(n, &fields)) {
        TextEncoding::EucKr
    } else {
        detect_encoding(&fields)
    };
    // Only a reported, byte-verified field may deviate from that song-wide
    // choice; see FIELD_OVERRIDES in binary.rs.
    let decoded: Vec<String> = fields
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let e = file_name
                .and_then(|n| field_override(n, i))
                .unwrap_or(enc);
            decode_text_with(f, e)
        })
        .collect();
    (
        decoded[0].clone(),
        decoded[1].clone(),
        decoded[2].clone(),
        decoded[3].clone(),
    )
}

fn parse_header(raw: &[u8], file_name: Option<&str>) -> Result<OjnHeader> {
    if raw.len() < HEADER_SIZE {
        return Err(parse_err(format!(
            "OJN 头部过短：{} < {HEADER_SIZE}",
            raw.len()
        )));
    }
    let mut r = Reader::new(raw);
    let song_id = r.i32()?;
    let magic = r.bytes(4)?;
    if magic != MAGIC.as_slice() {
        return Err(parse_err("OJN 签名错误（偏移 4 处应为 `ojn\\0`）"));
    }
    let encode_version = r.f32()?;
    let genre = r.i32()?;
    let bpm = r.f32()?;

    let mut levels = [0u16; 3];
    for level in &mut levels {
        *level = r.u16()?;
    }
    r.skip(2)?; // always zero

    let mut event_counts = [0u32; 3];
    let mut note_counts = [0u32; 3];
    let mut measure_counts = [0u32; 3];
    let mut package_counts = [0u32; 3];
    for v in &mut event_counts {
        *v = r.u32()?;
    }
    for v in &mut note_counts {
        *v = r.u32()?;
    }
    for v in &mut measure_counts {
        *v = r.u32()?;
    }
    for v in &mut package_counts {
        *v = r.u32()?;
    }

    r.skip(2)?; // old_encode_version
    r.skip(2)?; // old_song_id
    r.skip(20)?; // old_genre string
    let thumbnail_size = r.u32()?;
    r.skip(4)?; // old_file_version

    // String block: 160 bytes from 108..268. Parsed from `raw` above so both
    // known layouts are tolerated; the cursor just skips over it.
    r.skip(160)?;
    let (title, artist, noter, ojm_file) = read_strings(raw, file_name);

    let cover_size = r.u32()?;
    let mut durations_s = [0u32; 3];
    for v in &mut durations_s {
        *v = r.u32()?;
    }
    let mut note_offsets = [0u32; 4];
    for v in &mut note_offsets {
        *v = r.u32()?;
    }
    debug_assert_eq!(r.pos(), HEADER_SIZE);

    Ok(OjnHeader {
        song_id,
        encode_version,
        genre,
        bpm,
        levels,
        event_counts,
        note_counts,
        measure_counts,
        package_counts,
        title,
        artist,
        noter,
        ojm_file,
        thumbnail_size,
        cover_size,
        durations_s,
        note_offsets,
    })
}

/// Korean-era "new" OJN wrapper: a byte-reversed payload XOR'ed with a key
/// derived from an 8-byte prefix. Ported from O2Game `OJN::LoadOJNFile`.
/// A wrong key produces plausible garbage, so we only accept a decrypted
/// buffer whose magic is `ojn\0`.
fn decrypt_new_wrapper(raw: &[u8]) -> Result<Vec<u8>> {
    if raw.len() < 8 || &raw[0..3] != b"new" {
        return Err(parse_err("不是 `new` 加密包装的 OJN"));
    }
    let block = raw[3] as usize;
    let main_key = raw[4];
    let mid_key = raw[5];
    let initial_key = raw[6];
    if block == 0 || block > 64 {
        return Err(parse_err(format!("加密包装块大小不合理：{block}")));
    }
    let mut key = vec![main_key; block];
    key[0] = initial_key;
    key[block / 2] = mid_key;

    let n = raw.len();
    let payload_len = n - 7;
    let mut out = vec![0u8; payload_len];
    for base in (0..payload_len).step_by(block) {
        for j in 0..block {
            let off = base + j;
            if off >= payload_len {
                break;
            }
            // NOTE: reads the WHOLE file backwards (prefix included), not just
            // the payload. This is how the original loader does it.
            out[off] = raw[n - 1 - off] ^ key[j];
        }
    }
    if out.len() < HEADER_SIZE || &out[4..8] != MAGIC.as_slice() {
        return Err(parse_err("解密后 OJN 签名校验失败"));
    }
    Ok(out)
}

/// Accept plain OJN and transparently unwrap Korea-era encrypted OJN.
pub fn decode_container(raw: &[u8]) -> Result<Vec<u8>> {
    if raw.len() >= HEADER_SIZE && &raw[4..8] == MAGIC.as_slice() {
        return Ok(raw.to_vec());
    }
    if raw.len() >= 8 && &raw[0..3] == b"new" {
        return decrypt_new_wrapper(raw);
    }
    Err(parse_err("不是 OJN 文件（签名错误）"))
}

#[derive(Debug, Clone, Copy)]
pub enum Event {
    /// Channel 0: fraction of a full measure this measure occupies.
    Fraction(f32),
    /// Channel 1: new BPM from this point on.
    Bpm(f32),
    /// Channels 2..=8 (playable lanes) and >=9 (autoplay keysounds).
    Note {
        /// 1-based sample reference; 0 means "padding, ignore".
        value: u16,
        /// high nibble = volume, low nibble = pan.
        vol_pan: u8,
        /// 0 tap, 2 hold start, 3 hold end, 4 (+8n) OGG/M-bank trigger.
        note_type: u8,
    },
}

#[derive(Debug, Clone)]
pub struct Package {
    pub measure: u32,
    pub channel: u16,
    pub events: Vec<Event>,
}

#[derive(Debug, Clone)]
pub struct OjnFile {
    pub raw: Vec<u8>,
    pub header: OjnHeader,
    pub cover: Vec<u8>,
    pub thumbnail: Vec<u8>,
    pub encrypted: bool,
}

impl OjnFile {
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        Self::from_bytes_named(bytes, None)
    }

    /// The reported encoding overrides are keyed by file name; `from_bytes`
    /// has no name, so `load` passes one through here.
    fn from_bytes_named(bytes: Vec<u8>, name: Option<&str>) -> Result<Self> {
        let encrypted = !(bytes.len() >= HEADER_SIZE && &bytes[4..8] == MAGIC.as_slice());
        let raw = decode_container(&bytes)?;
        let header = parse_header(&raw, name)?;
        let mut cover = Vec::new();
        let mut thumbnail = Vec::new();
        let cover_at = header.note_offsets[3] as usize;
        if header.cover_size > 0 && cover_at < raw.len() {
            let end = (cover_at + header.cover_size as usize).min(raw.len());
            cover = raw[cover_at..end].to_vec();
            if header.thumbnail_size > 0 && end < raw.len() {
                let end2 = (end + header.thumbnail_size as usize).min(raw.len());
                thumbnail = raw[end..end2].to_vec();
            }
        }
        Ok(Self { raw, header, cover, thumbnail, encrypted })
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let bytes = std::fs::read(path.as_ref()).map_err(|e| {
            Error::Parse(format!("{}: {e}", path.as_ref().display()))
        })?;
        let name = path.as_ref().file_name().and_then(|n| n.to_str());
        Self::from_bytes_named(bytes, name)
    }

    /// Scan-time entry point: a plain OJN needs only its 300-byte header.
    /// Encrypted `new` containers still have to be read whole and decrypted
    /// backwards. Callers needing packages or covers must use `load` instead.
    pub fn load_header(path: impl AsRef<Path>) -> Result<Self> {
        use std::io::{Read, Seek, SeekFrom};
        let path = path.as_ref();
        let name = path.file_name().and_then(|n| n.to_str());
        let io_err = |e: std::io::Error| Error::Parse(format!("{}: {e}", path.display()));
        let mut f = std::fs::File::open(path).map_err(io_err)?;
        let mut prefix = [0u8; 8];
        f.read_exact(&mut prefix).map_err(io_err)?;
        let (raw, encrypted) = if &prefix[4..8] == MAGIC.as_slice() {
            f.seek(SeekFrom::Start(0)).map_err(io_err)?;
            let mut head = vec![0u8; HEADER_SIZE];
            f.read_exact(&mut head).map_err(io_err)?;
            (head, false)
        } else {
            f.seek(SeekFrom::Start(0)).map_err(io_err)?;
            let mut bytes = Vec::new();
            f.read_to_end(&mut bytes).map_err(io_err)?;
            (decode_container(&bytes)?, true)
        };
        let header = parse_header(&raw, name)?;
        Ok(Self { raw, header, cover: Vec::new(), thumbnail: Vec::new(), encrypted })
    }

    /// Read the note section delimited by consecutive offsets. We iterate over
    /// the byte range rather than trusting `package_counts`, because real
    /// charts occasionally misreport that field.
    pub fn packages(&self, d: Difficulty) -> Result<Vec<Package>> {
        let i = d.index();
        let start = self.header.note_offsets[i] as usize;
        let end = self.header.note_offsets[i + 1] as usize;
        if start > self.raw.len() || end < start || end > self.raw.len() {
            return Err(parse_err(format!(
                "{} 谱面段范围无效：{}..{}（文件共 {} 字节）",
                d.label(),
                start,
                end,
                self.raw.len()
            )));
        }
        let mut r = Reader::at(&self.raw[start..end], 0);
        let mut packages = Vec::new();
        while r.remaining() >= 8 {
            let measure = r.u32()?;
            let channel = r.u16()?;
            let count = r.u16()? as usize;
            if count > MAX_EVENTS_PER_PACKAGE {
                return Err(parse_err(format!(
                    "小节 {measure} 通道 {channel}：{count} 个事件，超过上限 {MAX_EVENTS_PER_PACKAGE}"
                )));
            }
            if r.remaining() < count * 4 {
                // Truncated tail: keep what parsed instead of dropping the song.
                break;
            }
            let mut events = Vec::with_capacity(count);
            for _ in 0..count {
                let ev = if channel == 0 {
                    Event::Fraction(r.f32()?)
                } else if channel == 1 {
                    Event::Bpm(r.f32()?)
                } else {
                    Event::Note {
                        value: r.u16()?,
                        vol_pan: r.u8()?,
                        note_type: r.u8()?,
                    }
                };
                events.push(ev);
            }
            packages.push(Package { measure, channel, events });
        }
        Ok(packages)
    }
}
