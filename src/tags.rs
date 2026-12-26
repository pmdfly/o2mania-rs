//! Metadata, embedded artwork and PCM access for "no-chart song libraries".
//!
//! These libraries are directories of plain audio files; every file is one
//! song. Nothing here depends on a chart parser: tags drive the song-list
//! text, the embedded picture (or a folder convention) drives the cover, and
//! the non-vocal accompaniment PCM drives BPM / onset analysis in
//! `chartgen.rs` (so notes follow the instruments, not the lead vocal).
//!
//! Only the `game` feature needs this module: the headless parser core has no
//! rodio decoder and does not scan song libraries.

use crate::songdb::{pinyin_sort_key, SongEntry, SongFormat};
use std::fs;
use std::path::{Path, PathBuf};

/// Extensions a song library treats as songs. `.ogg` is included but an Ogg
/// Opus stream is explicitly rejected (Symphonia has no Opus codec here).
pub const SONG_EXTS: &[&str] = &["wav", "ogg", "mp3", "flac", "wma"];

/// True when `p` is an audio file this build can actually decode as a song.
pub fn is_song_audio(p: &Path) -> bool {
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
    if !SONG_EXTS.iter().any(|e| e.eq_ignore_ascii_case(ext)) {
        return false;
    }
    // Opus and Vorbis share the Ogg container; tell them apart by the first
    // identification header. A short/unreadable file is left to the decoder.
    if ext.eq_ignore_ascii_case("ogg") || ext.eq_ignore_ascii_case("oga") {
        if let Ok(head) = read_head(p, 64) {
            if head.windows(8).any(|w| w == b"OpusHead") {
                return false;
            }
        }
    }
    true
}

fn read_head(p: &Path, n: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut f = fs::File::open(p)?;
    let mut b = vec![0u8; n];
    let got = f.read(&mut b)?;
    b.truncate(got);
    Ok(b)
}

#[derive(Debug, Clone, Default)]
pub struct AudioTags {
    pub title: String,
    pub artist: String,
    /// Album name parsed for completeness; the song list does not show it.
    pub album: String,
    pub genre: String,
    /// BPM from the tag, if the file carries one. Parsed for completeness
    /// but deliberately not shown: the list stays BPM-less until a chart
    /// exists, then reads the detected tempo from that chart.
    pub bpm: f32,
    /// Seconds; 0 when the container does not say.
    pub duration_s: u32,
    /// Raw bytes of an embedded picture, if any.
    pub picture: Option<Vec<u8>>,
}

fn clean(s: &str) -> String {
    s.trim_matches('\0').trim().to_string()
}

fn utf16_text(bytes: &[u8], be: bool) -> String {
    let u: Vec<u16> = bytes.chunks_exact(2)
        .map(|c| if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) })
        .collect();
    clean(&String::from_utf16_lossy(&u))
}

/// Legacy single-byte text: UTF-8 if valid, otherwise GBK (Chinese tags are
/// common in these packs: ID3 encoding 0 and ID3v1 are routinely filled with
/// GBK bytes), then Shift-JIS, then Latin-1. `encoding_rs` is already a core
/// dependency for BMS/OJN headers, so this adds no crate.
fn legacy_text(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) { return clean(s) }
    for enc in [encoding_rs::GBK, encoding_rs::SHIFT_JIS] {
        let (s, _, had_errors) = enc.decode(bytes);
        if !had_errors { return clean(&s) }
    }
    clean(&bytes.iter().map(|&b| char::from(b)).collect::<String>())
}

/// Decode ID3v2 text frames: UTF-16 with a BOM, UTF-16BE (encoding 2),
/// UTF-8 (3), or legacy bytes (0). Without the encoding byte (ID3v1, RIFF
/// INFO, Vorbis comments) the same legacy/UTF-8 chain applies.
fn text_of(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xff, 0xfe]) { return utf16_text(&bytes[2..], false) }
    if bytes.starts_with(&[0xfe, 0xff]) { return utf16_text(&bytes[2..], true) }
    match bytes.first().copied() {
        Some(0x00) | Some(0x03) => legacy_text(&bytes[1..]),
        Some(0x02) => utf16_text(&bytes[1..], true),
        Some(0x01) if bytes.len() >= 3 => {
            if bytes[1] == 0xff && bytes[2] == 0xfe {
                utf16_text(&bytes[3..], false)
            } else if bytes[1] == 0xfe && bytes[2] == 0xff {
                utf16_text(&bytes[3..], true)
            } else {
                legacy_text(&bytes[1..])
            }
        }
        _ => legacy_text(bytes),
    }
}

fn synchsafe(b: &[u8]) -> usize {
    b.iter().take(4).fold(0usize, |a, &x| (a << 7) | (x as usize & 0x7f))
}

/// Offset of the `fLaC` marker. FLAC files from some download services carry
/// an ID3v2 tag in front of the `fLaC` marker, so every FLAC-rooted parser
/// (metadata blocks, STREAMINFO duration, Symphonia decode) must start here
/// instead of assuming byte 0. The short probe window covers an ID3v2.4
/// footer and padding after the tag; a plain FLAC starts at 0.
pub(crate) fn flac_start(data: &[u8]) -> Option<usize> {
    if data.starts_with(b"fLaC") { return Some(0) }
    if !data.starts_with(b"ID3") || data.len() < 10 { return None }
    let end = (10 + synchsafe(&data[6..10])).min(data.len());
    let probe = data.get(end..(end + 64).min(data.len()))?;
    probe.windows(4).position(|w| w == b"fLaC").map(|i| end + i)
}

/// ID3v2 (`TIT2` / `TPE1` / `TALB` / `TCON` / `TBPM` / `APIC`), Vorbis
/// comments (`TITLE` / `ARTIST` / `ALBUM` / `GENRE` / `BPM` and
/// `METADATA_BLOCK_PICTURE`), FLAC `PICTURE` blocks, RIFF `LIST/INFO`, and
/// ASF Content Description. An ID3v2 tag in front of `fLaC` is peeled by
/// `flac_start`, so the FLAC blocks are read from the marker rather than
/// from byte 0. Unrecognised containers just return defaults: the filename
/// is always a usable title fallback.
pub fn read_tags(path: &Path) -> AudioTags {
    let Ok(data) = fs::read(path) else { return AudioTags::default() };
    let mut t = AudioTags::default();
    if data.starts_with(b"ID3") && data.len() >= 10 {
        let size = synchsafe(&data[6..10]);
        let end = (10 + size).min(data.len());
        parse_id3(&data[10..end], &mut t);
    }
    if let Some(off) = flac_start(&data) {
        parse_flac(&data[off..], &mut t);
    }
    if data.starts_with(b"OggS") || data.starts_with(b"RIFF") {
        parse_comments(&data, &mut t);
    }
    if crate::audio::is_asf(&data) {
        parse_asf(&data, &mut t);
    }
    // ID3v1 at the tail is still common in old packs.
    if t.title.is_empty() && data.len() >= 128 && data[data.len() - 128..].starts_with(b"TAG") {
        let v = &data[data.len() - 125..];
        t.title = text_of(&v[..30]);
        t.artist = text_of(&v[30..60]);
        t.album = text_of(&v[60..90]);
    }
    // Metadata-only duration for the song list: no whole-song decode.
    parse_duration(&data, &mut t);
    t
}

/// Duration straight from container metadata, so an ungenerated song shows
/// its real length instead of 00:00. Tries TLEN / Xing-Info frame count,
/// FLAC STREAMINFO, Ogg granule position, ASF play duration and RIFF data
/// size; `put` may already have set TLEN / LENGTH.
fn set_duration(t: &mut AudioTags, sec: f64) {
    if sec.is_finite() && sec > 0.0 { t.duration_s = sec.ceil() as u32; }
}

fn parse_duration(data: &[u8], t: &mut AudioTags) {
    if t.duration_s > 0 { return }
    let flac = flac_start(data);
    // An ID3-wrapped FLAC is not MP3: skip the MPEG frame scan, whose own
    // sync pattern can also match a FLAC audio frame.
    if flac.is_none() && data.starts_with(b"ID3") && data.len() >= 10 {
        let start = (10 + synchsafe(&data[6..10])).min(data.len());
        if let Some(rate) = mp3_sample_rate(data, start) {
            // MPEG1 Layer III: 1152 samples per frame. `Info` / `Xing` may
            // carry the exact frame count on CBR/VBR files without TLEN.
            let spf = 1152u32;
            for tag in [b"Info".as_slice(), b"Xing".as_slice()] {
                if let Some(i) = data.get(start..(start + 200).min(data.len()))
                    .and_then(|w| w.windows(4).position(|x| x == tag)) {
                    let q = start + i;
                    let flags = u32::from_be_bytes(data.get(q + 4..q + 8).unwrap_or(&[0; 4]).try_into().unwrap());
                    if flags & 1 != 0 {
                        let frames = u32::from_be_bytes(data.get(q + 8..q + 12).unwrap_or(&[0; 4]).try_into().unwrap());
                        if frames > 0 { set_duration(t, frames as f64 * spf as f64 / rate as f64); return }
                    }
                }
            }
        }
    }
    if let Some(off) = flac {
        // First metadata block is STREAMINFO: total samples (36 bits) and
        // sample rate (20 bits) sit in body[10..18].
        if let Some(body) = data.get(off + 8..off + 42) {
            let x = u64::from_be_bytes(body[10..18].try_into().unwrap());
            let rate = (x >> 44) & 0xfffff;
            if rate > 0 { set_duration(t, (x & ((1u64 << 36) - 1)) as f64 / rate as f64); return }
        }
    }
    if data.starts_with(b"OggS") {
        let mut off = 0usize;
        let mut granule = 0u64;
        let mut rate = 0u32;
        let mut pre_skip = 0u64;
        while off + 27 <= data.len() && &data[off..off + 4] == b"OggS" {
            let g = u64::from_le_bytes(data[off + 6..off + 14].try_into().unwrap());
            if g != u64::MAX { granule = granule.max(g); }
            let nseg = data[off + 26] as usize;
            let body_start = off + 27 + nseg;
            let page_len: usize = data.get(off + 27..body_start).unwrap_or(&[]).iter().map(|&x| x as usize).sum();
            let body_end = (body_start + page_len).min(data.len());
            if rate == 0 {
                let body = &data[body_start.min(data.len())..body_end];
                if let Some(i) = body.windows(7).position(|w| w == b"\x01vorbis") {
                    rate = u32::from_le_bytes(body.get(i + 12..i + 16).unwrap_or(&[0; 4]).try_into().unwrap());
                }
                if let Some(i) = body.windows(8).position(|w| w == b"OpusHead") {
                    rate = 48000;
                    pre_skip = u16::from_le_bytes(body.get(i + 10..i + 12).unwrap_or(&[0; 2]).try_into().unwrap()) as u64;
                }
            }
            if body_end <= off { break }
            off = body_end;
        }
        if rate > 0 && granule > pre_skip { set_duration(t, (granule - pre_skip) as f64 / rate as f64); return }
    }
    // ASF File Properties: play duration and preroll are 100ns values at
    // offsets 64 and 80 from the object start (GUID + size included).
    const ASF_FILE_PROPS: &[u8] = &[0xA1, 0xDC, 0xAB, 0x8C, 0x47, 0xA9, 0xCF, 0x11,
                                    0x8E, 0xE4, 0x00, 0xC0, 0x0C, 0x20, 0x53, 0x65];
    if crate::audio::is_asf(data) {
        if let Some(i) = data.windows(16).position(|w| w == ASF_FILE_PROPS) {
            let u = |o: usize| -> u64 {
                u64::from_le_bytes(data.get(i + o..i + o + 8).unwrap_or(&[0; 8]).try_into().unwrap())
            };
            set_duration(t, u(64).saturating_sub(u(80)) as f64 / 10_000_000.0);
            if t.duration_s > 0 { return }
        }
    }
    if data.len() >= 12 && data.starts_with(b"RIFF") && &data[8..12] == b"WAVE" {
        let mut off = 12usize;
        let mut byte_rate = 0u32;
        let mut data_size = 0u32;
        while off + 8 <= data.len() {
            let sz = u32::from_le_bytes(data[off + 4..off + 8].try_into().unwrap());
            let body = &data[(off + 8).min(data.len())..(off + 8 + sz as usize).min(data.len())];
            if &data[off..off + 4] == b"fmt " && body.len() >= 12 {
                byte_rate = u32::from_le_bytes(body[8..12].try_into().unwrap());
            } else if &data[off..off + 4] == b"data" {
                data_size = sz;
            }
            off += 8 + sz as usize + (sz as usize % 2);
        }
        if byte_rate > 0 && data_size > 0 { set_duration(t, data_size as f64 / byte_rate as f64); }
    }
}

/// Sample rate from the first MPEG audio frame header after the ID3 tag.
fn mp3_sample_rate(data: &[u8], start: usize) -> Option<u32> {
    const RATES: [[u32; 3]; 3] = [[44100, 48000, 32000], [22050, 24000, 16000], [11025, 12000, 8000]];
    for i in start..(start + 20000).min(data.len().saturating_sub(4)) {
        if data[i] == 0xff && data[i + 1] & 0xe0 == 0xe0 {
            let h = u32::from_be_bytes(data[i..i + 4].try_into().ok()?);
            let ver = (h >> 19) & 3;
            let sr = (h >> 10) & 3;
            if ver != 1 && sr < 3 {
                let v = if ver == 3 { 0 } else if ver == 2 { 1 } else { 2 };
                return Some(RATES[v][sr as usize]);
            }
        }
    }
    None
}

fn put(t: &mut AudioTags, key: &str, val: String) {
    if val.is_empty() { return; }
    match key.to_ascii_uppercase().as_str() {
        "TIT2" | "TITLE" | "INAM" | "TITLEFILE" => t.title = val,
        "TPE1" | "ARTIST" | "IAUT" | "AUTHOR" => t.artist = val,
        "TALB" | "ALBUM" | "IPRD" => t.album = val,
        "TCON" | "GENRE" | "IGNR" => t.genre = val,
        "TBPM" | "BPM" | "TBPM/" => t.bpm = val.parse::<f32>().unwrap_or(0.0),
        // TLEN is milliseconds (ID3v2), LENGTH is seconds (Vorbis comment).
        "TLEN" => if let Ok(ms) = val.parse::<f64>() { t.duration_s = (ms / 1000.0).ceil().max(0.0) as u32 },
        "LENGTH" => if let Ok(s) = val.parse::<f64>() { t.duration_s = s.ceil().max(0.0) as u32 },
        _ => {}
    }
}

fn parse_id3(body: &[u8], t: &mut AudioTags) {
    // v2.3 / v2.4 frames: 4-char id + 10-byte header. v2.2 (3 + 6) is left
    // to the filename fallback; no real pack in the corpus uses it.
    const HDR: usize = 10;
    let mut off = 0usize;
    while off + HDR <= body.len() {
        let id = &body[off..off + 4];
        if id.iter().all(|&c| c == 0) { break; }
        let sz = u32::from_be_bytes(body[off + 4..off + 8].try_into().unwrap()) as usize;
        let start = off + HDR;
        let end = (start + sz).min(body.len());
        if end <= start { break; }
        let f = &body[start..end];
        let id = String::from_utf8_lossy(id).to_string();
        if id == "APIC" {
            // APIC: encoding, MIME\0, pic type, description\0, picture bytes.
            let mut i = 1usize;
            if let Some(k) = f.get(i..).and_then(|s| s.iter().position(|&c| c == 0)) { i += k + 1; }
            i += 1; // picture type
            if let Some(k) = f.get(i..).and_then(|s| s.iter().position(|&c| c == 0)) {
                i += k + 1;
                if i < f.len() { t.picture = Some(f[i..].to_vec()); }
            }
        } else if id.starts_with('T') {
            put(t, &id, text_of(f));
        }
        off = end;
    }
}

fn parse_flac(data: &[u8], t: &mut AudioTags) {
    let mut off = 4usize;
    while off + 4 <= data.len() {
        let h = data[off];
        let sz = u32::from_be_bytes([0, data[off + 1], data[off + 2], data[off + 3]]) as usize;
        let body = &data[(off + 4).min(data.len())..(off + 4 + sz).min(data.len())];
        if h & 0x7f == 4 && body.len() > 4 {
            parse_vorbis_comment(body, t);
        }
        if h & 0x7f == 6 && body.len() > 32 { // PICTURE
            if let Some(p) = flac_picture_data(body) { t.picture = Some(p); }
        }
        off += 4 + sz;
        if h & 0x80 != 0 { break; }
    }
}

fn parse_vorbis_comment(body: &[u8], t: &mut AudioTags) {
    let mut off = 0usize;
    // FLAC VORBIS_COMMENT: vendor_len(LE) + vendor + count(LE) + entries.
    let vendor = u32::from_le_bytes(body.get(off..off + 4).unwrap_or(&[0; 4]).try_into().unwrap()) as usize;
    off += 4 + vendor;
    let count = u32::from_le_bytes(body.get(off..off + 4).unwrap_or(&[0; 4]).try_into().unwrap()) as usize;
    off += 4;
    for _ in 0..count.min(4096) {
        let n = u32::from_le_bytes(body.get(off..off + 4).unwrap_or(&[0; 4]).try_into().unwrap()) as usize;
        off += 4;
        let Some(e) = body.get(off..off + n) else { break };
        off += n;
        let s = legacy_text(e);
        if let Some((k, v)) = s.split_once('=') {
            if k.eq_ignore_ascii_case("METADATA_BLOCK_PICTURE") && t.picture.is_none() {
                t.picture = decode_flac_picture_b64(v.trim());
            } else {
                put(t, k, v.trim().to_string());
            }
        }
    }
}

/// FLAC PICTURE block layout after the 4-byte picture type:
/// `mime_len(4) mime desc_len(4) desc w/h/depth/colors(16) data_len(4) data`.
/// The 16-byte dimension block is only 4 u32s; skipping 20 here would land
/// on the first JPEG byte and read `ffd8ffe2` as the data length. Shared by
/// native PICTURE blocks and base64 `METADATA_BLOCK_PICTURE` comments so the
/// two offsets cannot drift apart again.
fn flac_picture_data(body: &[u8]) -> Option<Vec<u8>> {
    let mut i = 4usize; // skip picture type
    let mime = u32::from_be_bytes(body.get(i..i + 4)?.try_into().ok()?) as usize;
    i += 4 + mime;
    let desc = u32::from_be_bytes(body.get(i..i + 4)?.try_into().ok()?) as usize;
    i += 4 + desc + 16;
    let len = u32::from_be_bytes(body.get(i..i + 4)?.try_into().ok()?) as usize;
    i += 4;
    body.get(i..i + len).map(|s| s.to_vec())
}

fn decode_flac_picture_b64(s: &str) -> Option<Vec<u8>> {
    // Minimal base64 decoder: no new dependency for one tag field.
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' => Some(62), b'/' => Some(63), _ => None,
        }
    }
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut acc = 0u32; let mut bits = 0u32;
    for &c in b {
        if c == b'=' { break; }
        let Some(v) = val(c) else { continue };
        acc = (acc << 6) | v; bits += 6;
        if bits >= 8 { bits -= 8; out.push((acc >> bits) as u8); }
    }
    flac_picture_data(&out)
}

fn parse_comments(data: &[u8], t: &mut AudioTags) {
    // Ogg: find the Vorbis comment header (Opus is filtered out by
    // `is_song_audio`, so no OpusTags packet reaches this parser).
    for w in data.windows(7) {
        if w == b"\x03vorbis" {
            let start = w.as_ptr() as usize - data.as_ptr() as usize + 7;
            if start < data.len() { parse_vorbis_comment(&data[start..], t); }
            break;
        }
    }
    // RIFF LIST/INFO: "INAM", "IAUT", "IPRD", "IGNR" chunks of text.
    for key in ["INAM", "IAUT", "IPRD", "IGNR"] {
        if let Some(i) = data.windows(4).position(|w| w == key.as_bytes()) {
            let sz = i.checked_sub(4)
                .and_then(|s| data.get(s..i))
                .and_then(|b| b.try_into().ok())
                .map(u32::from_le_bytes).unwrap_or(0) as usize;
            let end = (i + 4 + sz).min(data.len());
            put(t, key, text_of(&data[i + 4..end]));
        }
    }
}

fn parse_asf(data: &[u8], t: &mut AudioTags) {
    // ASF stores UTF-16LE strings in Content Description / Extended Content
    // Description. A targeted scan for the standard field names is enough.
    for (name, key) in [
        ("Title", "TITLE"), ("Author", "ARTIST"), ("WM/AlbumTitle", "ALBUM"),
        ("WM/Genre", "GENRE"),
    ] {
        let n: Vec<u8> = name.encode_utf16().flat_map(|c| c.to_le_bytes()).chain([0, 0]).collect();
        if let Some(i) = data.windows(n.len()).position(|w| w == n.as_slice()) {
            let mut j = i + n.len() + 2; // value length (u16) follows the name
            let len = u16::from_le_bytes(data.get(j..j + 2).unwrap_or(&[0; 2]).try_into().unwrap()) as usize;
            j += 2;
            if j + len <= data.len() {
                let u: Vec<u16> = data[j..j + len].chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                put(t, key, String::from_utf16_lossy(&u).trim_matches('\0').trim().to_string());
            }
        }
    }
}

/// The non-vocal part of a song as mono PCM plus its sample rate, or None
/// when the file cannot be decoded. `chartgen::analyze` uses this for onset
/// / BPM detection so generated notes follow the instruments, not the lead
/// vocal line.
///
/// Lead vocals are nearly always panned dead centre, so centre cancellation
/// (the stereo side channel `L - R`) removes them. Kick and bass are also
/// centre-panned and carry the downbeat, so a ~180 Hz one-pole low-pass of
/// the mid channel is added back. No model or extra crate: two cheap filters
/// on the decoded PCM. A mono file has no stereo image to cancel and falls
/// back to the plain signal. Playback always uses the original samples via
/// the normal audio engine, never this analysis signal.
pub fn accompaniment_pcm(path: &Path) -> Option<(Vec<f32>, u32)> {
    let data = fs::read(path).ok()?;
    let name = path.to_string_lossy();
    let d = crate::audio::decode(&data, &name, Some(path)).ok()?;
    let ch = d.channels.max(1) as usize;
    if ch < 2 {
        return Some((d.pcm.iter().map(|&x| x as f32).collect(), d.rate));
    }
    let rate = d.rate.max(1);
    let a = 1.0 - (-2.0 * std::f32::consts::PI * 180.0 / rate as f32).exp();
    let mut lp = 0f32;
    let mut out: Vec<f32> = Vec::with_capacity(d.pcm.len() / ch);
    for c in d.pcm.chunks_exact(ch) {
        let l = c[0] as f32;
        let r = c[1] as f32;
        let mid = (l + r) * 0.5;
        lp += a * (mid - lp);
        out.push((l - r) * 0.5 + lp * 0.8);
    }
    Some((out, rate))
}

/// Cover chain: embedded picture, then `cover.jpg`, `封面.jpg`,
/// `<song stem>.jpg` in the same directory. `None` means the caller's
/// bundled default cover takes over.
pub fn cover_bytes(song: &SongEntry) -> Option<Vec<u8>> {
    cover_bytes_for(&song.path)
}

/// Same cover chain rooted at an audio file instead of a `SongEntry`.
/// Generated charts live in `assets/chart`, so the play screen needs the
/// *source* song's embedded picture and sibling jpgs, not the chart folder's.
pub fn cover_bytes_for(audio: &Path) -> Option<Vec<u8>> {
    let tags = read_tags(audio);
    if let Some(p) = tags.picture { return Some(p); }
    let dir = audio.parent()?;
    let stem = audio.file_stem()?.to_string_lossy();
    let same_stem = format!("{}.jpg", stem);
    for name in ["cover.jpg", "封面.jpg", same_stem.as_str()] {
        let p = dir.join(name);
        if let Ok(b) = fs::read(&p) { return Some(b); }
    }
    None
}

/// Cover candidates, lyrics and every accepted video extension on the audio's
/// own stem. Missing files are skipped by the exporter.
fn sibling_files(audio: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Some(dir) = audio.parent() else { return out };
    let stem = audio.file_stem().unwrap_or_default().to_string_lossy();
    out.push(dir.join("cover.jpg"));
    out.push(dir.join("封面.jpg"));
    out.push(dir.join(format!("{}.jpg", stem)));
    out.push(dir.join(format!("{}.lrc", stem)));
    for ext in crate::bmson::VIDEO_EXTS {
        out.push(dir.join(format!("{}.{}", stem, ext)));
    }
    out
}

/// Every file one song uses, for the exporter. Missing candidates are skipped
/// by the caller, so this list may be generous. No-chart songs need their
/// audio, cover candidates, `.lrc`, sibling videos and generated charts;
/// chart formats additionally need their paired keysound container / WAVs /
/// paks, otherwise an exported song would not play.
pub fn song_files(song: &SongEntry) -> Vec<PathBuf> {
    let mut out = vec![song.path.clone()];
    if !song.ojm_path.as_os_str().is_empty() {
        out.push(song.ojm_path.clone());
    }
    match song.format {
        SongFormat::Song => {
            out.extend(sibling_files(&song.path));
            out.extend(crate::chartgen::charts_for(song));
        }
        SongFormat::Bms => {
            // A generated chart is the visible row once its virtual song is
            // hidden: its export needs the same sibling cover / lyrics / video
            // files, rooted at the declared source audio instead of assets/chart.
            if crate::chartgen::is_generated_chart(song) {
                if let Some(audio) = crate::chartgen::generated_audio_path(&song.path) {
                    out.extend(sibling_files(&audio));
                }
            }
            if let Ok(f) = crate::bms::BmsFile::load_fixed(&song.path) {
                if let Some(p) = f.stagefile_path() { out.push(p); }
                if let Some(p) = f.video_path() { out.push(p); }
                for s in f.sample_bank().samples.values() {
                    if let Some(p) = &s.path { out.push(p.clone()); }
                }
            }
        }
        SongFormat::Bmson => {
            if let Ok(f) = crate::bmson::BmsonFile::load_fixed(&song.path) {
                if let Some(p) = f.stagefile_path() { out.push(p); }
                out.extend(f.video_paths().into_values());
            }
        }
        SongFormat::Djmax => {
            if let Some(d) = &song.djmax {
                // snd_dirs are directories: expand them to the files inside
                // so the exporter can copy them with plain fs::copy.
                for sd in &d.snd_dirs {
                    if let Ok(rd) = fs::read_dir(sd) {
                        for e in rd.flatten() {
                            if e.path().is_file() { out.push(e.path()); }
                        }
                    }
                }
                out.extend(d.eyecatch.iter().cloned());
                out.extend(d.mini_eyecatch.iter().cloned());
                if let Some(pak) = &d.pak {
                    out.push(pak.path.clone());
                    out.extend(pak.extra.iter().cloned());
                }
            }
        }
        // OJN ships the .ojm above; VOS is self-contained.
        SongFormat::Ojn | SongFormat::Vos => {}
    }
    out
}

/// Construct the virtual song entry from tags only -- no whole-file decode.
/// The list shows no BPM until a chart exists; `collect_songs` then reads the
/// detected tempo from that chart. Duration comes from the container tag.
pub fn song_entry(path: &Path, library: &str) -> Option<SongEntry> {
    let t = read_tags(path);
    let file_stem = path.file_stem()?.to_string_lossy().into_owned();
    let title = if t.title.is_empty() { file_stem.clone() } else { t.title };
    Some(SongEntry {
        path: path.to_path_buf(),
        ojm_path: PathBuf::new(),
        format: SongFormat::Song,
        library: library.to_string(),
        title_sort: pinyin_sort_key(&title).into_boxed_slice(),
        file_sort: file_stem.chars().collect::<Vec<char>>().into_boxed_slice(),
        file_stem,
        title,
        artist: t.artist,
        noter: String::new(),
        genre: crate::songdb::bms_genre(&t.genre).to_string(),
        genre_display: t.genre,
        bgm_key: String::new(),
        // The tag BPM is parsed but deliberately unused; the list shows no
        // BPM until a chart has been generated, then reads the detected
        // tempo from that chart.
        bpm: 0.0,
        levels: [0, 0, 0],
        durations_s: [t.duration_s, 0, 0],
        sections: [true, false, false],
        encrypted: false,
        djmax: None,
    })
}
