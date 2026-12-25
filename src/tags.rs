//! Metadata, embedded artwork and PCM access for "no-chart song libraries".
//!
//! These libraries are directories of plain audio files; every file is one
//! song. Nothing here depends on a chart parser: tags drive the song-list
//! text, the embedded picture (or a folder convention) drives the cover, and
//! the decoded PCM drives BPM / onset analysis in `chartgen.rs`.
//!
//! Only the `game` feature needs this module: the headless parser core has no
//! rodio decoder and does not scan song libraries.

use rodio::Sample;
use crate::songdb::{pinyin_sort_key, SongEntry, SongFormat};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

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
    /// BPM from the tag, if the file carries one (used only as a hint).
    pub bpm: f32,
    /// Seconds; 0 when the container does not say.
    pub duration_s: u32,
    /// Raw bytes of an embedded picture, if any.
    pub picture: Option<Vec<u8>>,
}

/// Decode ID3v2 text frames: UTF-16 with a BOM, otherwise UTF-8 with the
/// encoding byte stripped. Latin-1 / GBK tags stay lossy here; the filename
/// fallback still gives a usable title when that happens.
fn text_of(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        let be = bytes[0] == 0xfe;
        let body = &bytes[2..];
        let u: Vec<u16> = body
            .chunks_exact(2)
            .map(|c| if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) })
            .collect();
        return String::from_utf16_lossy(&u).trim_matches('\0').trim().to_string();
    }
    let b = bytes.strip_prefix(&[0x03]).or_else(|| bytes.strip_prefix(&[0x00])).unwrap_or(bytes);
    let s = String::from_utf8_lossy(b);
    s.trim_matches('\0').trim().to_string()
}

fn synchsafe(b: &[u8]) -> usize {
    b.iter().take(4).fold(0usize, |a, &x| (a << 7) | (x as usize & 0x7f))
}

/// ID3v2 (`TIT2` / `TPE1` / `TALB` / `TCON` / `TBPM` / `APIC`), Vorbis
/// comments (`TITLE` / `ARTIST` / `ALBUM` / `GENRE` / `BPM` and
/// `METADATA_BLOCK_PICTURE`), FLAC `PICTURE` blocks, RIFF `LIST/INFO`, and
/// ASF Content Description. Unrecognised containers just return defaults:
/// the filename is always a usable title fallback.
pub fn read_tags(path: &Path) -> AudioTags {
    let Ok(data) = fs::read(path) else { return AudioTags::default() };
    let mut t = AudioTags::default();
    if data.starts_with(b"ID3") && data.len() >= 10 {
        let size = synchsafe(&data[6..10]);
        let end = (10 + size).min(data.len());
        parse_id3(&data[10..end], &mut t);
    }
    if data.starts_with(b"fLaC") {
        parse_flac(&data, &mut t);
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
    t
}

fn put(t: &mut AudioTags, key: &str, val: String) {
    if val.is_empty() { return; }
    match key.to_ascii_uppercase().as_str() {
        "TIT2" | "TITLE" | "INAM" | "TITLEFILE" => t.title = val,
        "TPE1" | "ARTIST" | "IAUT" | "AUTHOR" => t.artist = val,
        "TALB" | "ALBUM" | "IPRD" => t.album = val,
        "TCON" | "GENRE" | "IGNR" => t.genre = val,
        "TBPM" | "BPM" | "TBPM/" => t.bpm = val.parse::<f32>().unwrap_or(0.0),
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
            let mut i = 4usize; // type
            let mime = u32::from_be_bytes(body[i..i + 4].try_into().unwrap()) as usize; i += 4 + mime;
            let desc = u32::from_be_bytes(body.get(i..i + 4).unwrap_or(&[0; 4]).try_into().unwrap()) as usize;
            i += 4 + desc + 20;
            let len = u32::from_be_bytes(body.get(i..i + 4).unwrap_or(&[0; 4]).try_into().unwrap()) as usize;
            i += 4;
            if i + len <= body.len() { t.picture = Some(body[i..i + len].to_vec()); }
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
        let s = String::from_utf8_lossy(e);
        if let Some((k, v)) = s.split_once('=') {
            if k.eq_ignore_ascii_case("METADATA_BLOCK_PICTURE") && t.picture.is_none() {
                t.picture = decode_flac_picture_b64(v.trim());
            } else {
                put(t, k, v.trim().to_string());
            }
        }
    }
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
    // FLAC PICTURE block: type(4) + mime(4+len) + desc(4+len) + w,h,depth,colors(20)
    let mut i = 4usize;
    let mime = u32::from_be_bytes(out.get(i..i + 4)?.try_into().ok()?) as usize; i += 4 + mime;
    let desc = u32::from_be_bytes(out.get(i..i + 4)?.try_into().ok()?) as usize; i += 4 + desc + 20;
    let len = u32::from_be_bytes(out.get(i..i + 4)?.try_into().ok()?) as usize; i += 4;
    out.get(i..i + len).map(|s| s.to_vec())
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

/// Decoded mono PCM plus its sample rate, or None when the file cannot be
/// decoded. Downmixing is on the analysis path only; playback uses the
/// original samples via the normal audio engine.
pub fn mono_pcm(path: &Path) -> Option<(Vec<f32>, u32)> {
    let data = fs::read(path).ok()?;
    let name = path.to_string_lossy();
    let d = crate::audio::decode(&data, &name, Some(path)).ok()?;
    let ch = d.channels.max(1) as usize;
    let mut mono: Vec<f32> = Vec::with_capacity(d.pcm.len() / ch);
    for c in d.pcm.chunks_exact(ch) {
        mono.push(c.iter().sum::<Sample>() as f32 / ch as f32);
    }
    Some((mono, d.rate))
}

/// Cover chain: embedded picture, then `cover.jpg`, `封面.jpg`,
/// `<song stem>.jpg` in the same directory. `None` means the caller's
/// bundled default cover takes over.
pub fn cover_bytes(song: &SongEntry) -> Option<Vec<u8>> {
    let tags = read_tags(&song.path);
    if let Some(p) = tags.picture { return Some(p); }
    let dir = song.path.parent()?;
    let stem = song.path.file_stem()?.to_string_lossy();
    let same_stem = format!("{}.jpg", stem);
    for name in ["cover.jpg", "封面.jpg", same_stem.as_str()] {
        let p = dir.join(name);
        if let Ok(b) = fs::read(&p) { return Some(b); }
    }
    None
}

/// Every file one song uses, for the exporter. Missing candidates are skipped
/// by the caller, so this list may be generous. No-chart songs need their
/// audio, cover candidates, `.lrc`, declared video and generated charts;
/// chart formats additionally need their paired keysound container / WAVs /
/// paks, otherwise an exported song would not play.
pub fn song_files(song: &SongEntry) -> Vec<PathBuf> {
    let mut out = vec![song.path.clone()];
    if !song.ojm_path.as_os_str().is_empty() {
        out.push(song.ojm_path.clone());
    }
    match song.format {
        SongFormat::Song => {
            if let Some(dir) = song.path.parent() {
                let stem = song.path.file_stem().unwrap_or_default().to_string_lossy();
                let same_stem = format!("{}.jpg", stem);
                let lrc = format!("{}.lrc", stem);
                let video = format!("{}.mp4", stem);
                for name in ["cover.jpg", "封面.jpg", same_stem.as_str(),
                             lrc.as_str(), video.as_str()] {
                    out.push(dir.join(name));
                }
            }
            out.extend(crate::chartgen::charts_for(song));
        }
        SongFormat::Bms => {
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

/// Construct the virtual song entry. BPM and duration are filled from the
/// analysis in `chartgen.rs` (game layer), so scanning stays cheap enough to
/// run on a worker pool.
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
        bpm: t.bpm,
        levels: [0, 0, 0],
        durations_s: [t.duration_s, 0, 0],
        sections: [true, false, false],
        encrypted: false,
        djmax: None,
    })
}\n