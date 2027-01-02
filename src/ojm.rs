//! OJM sample package (M30 / OMC / OJM).
//!
//! M30 is by far the most common container: a 28-byte header followed by
//! 52-byte entries and raw Ogg Vorbis payloads, optionally XOR'ed with the
//! four-byte keys `nami` or `0412`.
//!
//! OMC/OJM hold raw PCM in WAV-like entries plus Ogg entries. OMC PCM is
//! scrambled by a 17-block permutation followed by a stateful ACC-XOR; the
//! ACC state carries across *all* WAV entries in the file.

use crate::binary::{decode_text, Reader};
use crate::error::{parse_err, Error, Result};
use crate::rearrange::REARRANGE_TABLE;
use std::collections::HashMap;
use std::path::Path;

const MASK_NAMI: [u8; 4] = [0x6E, 0x61, 0x6D, 0x69]; // "nami"
const MASK_0412: [u8; 4] = [0x30, 0x34, 0x31, 0x32]; // "0412"
const M30_HEADER_SIZE: usize = 28;
const M30_ENTRY_SIZE: usize = 52;
const OMC_HEADER_SIZE: usize = 20;
const OMC_WAV_ENTRY_SIZE: usize = 56;
const OMC_OGG_ENTRY_SIZE: usize = 36;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OjmFormat {
    M30,
    Omc,
    Ojm,
}

impl OjmFormat {
    pub fn label(self) -> &'static str {
        match self {
            OjmFormat::M30 => "M30",
            OjmFormat::Omc => "OMC (scrambled PCM)",
            OjmFormat::Ojm => "OJM (plain PCM)",
        }
    }
}

/// How to treat M30 `encryption_flag == 32`.
///
/// open2jam and O2Game apply the `0412` XOR; RenderOJN's corpus work reports
/// flag-32 packages as plain Ogg. Both readings exist in the wild, so the
/// caller can select `Plain32` for the rare package that fails to decode; the
/// game itself always uses `Auto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum M30Mode {
    Auto,
    Plain32,
}

#[derive(Debug, Clone)]
pub struct Sample {
    pub ref_id: u32,
    pub name: String,
    /// Complete decodable file bytes: an Ogg stream or a RIFF/WAVE stream.
    pub data: Vec<u8>,
    /// Source file on disk, if this sample came from a standalone file (BMS /
    /// bmson). OJM/OJN internal samples have no path. Media Foundation needs a
    /// URL, not a byte slice, to decode ASF/WMA keysounds.
    pub path: Option<std::path::PathBuf>,
    pub codec_code: i16,
}

/// bmson: one keysound id that plays a time window of a whole-file stem.
/// `decode_bank` decodes the stem once (folded down only if it has more
/// channels than the device) and lets every slice share its PCM, so a
/// 19-stem bmson chart does not duplicate decoded audio.
#[derive(Debug, Clone)]
pub struct SampleSlice {
    /// Ref id of the stem in `SampleBank::samples`.
    pub source: u32,
    /// Offset into the stem's own audio timeline (milliseconds).
    pub start_ms: f64,
    /// End of the window; `None` means "to the end of the stem".
    pub end_ms: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct SampleBank {
    pub format: OjmFormat,
    pub encryption_flag: i32,
    pub samples: HashMap<u32, Sample>,
    /// bmson slices keyed by their own ref id. Empty for OJN / BMS banks.
    pub slices: HashMap<u32, SampleSlice>,
    pub warnings: Vec<String>,
    /// Some later OJM packages contain no W-bank keysounds at all, only one
    /// whole-song Ogg (the BGM). The chart still references W refs 0..N, so
    /// those triggers can never resolve -- the song is meant to play the Ogg
    /// as a continuous backing track instead. `1000 + i` is the OGG ref id.
    pub bgm_ref: Option<u32>,
}

fn xor4(data: &mut [u8], mask: &[u8; 4]) {
    for chunk in data.chunks_exact_mut(4) {
        chunk[0] ^= mask[0];
        chunk[1] ^= mask[1];
        chunk[2] ^= mask[2];
        chunk[3] ^= mask[3];
    }
    // Trailing 0..3 bytes are deliberately left untouched (matches open2jam).
}

fn name_with_ext(raw: &[u8], ext: &str) -> String {
    let mut n = decode_text(raw);
    if !n.contains('.') {
        n.push_str(ext);
    }
    n
}

fn parse_m30(raw: &[u8], mode: M30Mode) -> Result<SampleBank> {
    if raw.len() < M30_HEADER_SIZE {
        return Err(parse_err("M30 header truncated"));
    }
    let mut r = Reader::at(raw, 4);
    let _version = r.i32()?;
    let encryption_flag = r.i32()?;
    let sample_count = r.i32()?.max(0) as usize;
    let sample_offset = r.i32()?.max(0) as usize;
    let _payload_size = r.i32()?;
    let _padding = r.i32()?;

    let mut pos = if (M30_HEADER_SIZE..raw.len()).contains(&sample_offset) {
        sample_offset
    } else {
        M30_HEADER_SIZE
    };
    let mut bank = SampleBank {
        format: OjmFormat::M30,
        encryption_flag,
        samples: HashMap::new(),
        slices: HashMap::new(),
        warnings: Vec::new(),
        bgm_ref: None,
    };
    if sample_count > 100_000 {
        return Err(parse_err(format!("implausible M30 sample count {sample_count}")));
    }

    for _ in 0..sample_count {
        if pos + M30_ENTRY_SIZE > raw.len() {
            bank.warnings
                .push("M30 stopped early: entry header truncated".into());
            break;
        }
        let mut e = Reader::at(raw, pos);
        let name = name_with_ext(e.bytes(32)?, ".ogg");
        let size = e.i32()?.max(0) as usize;
        let codec_code = e.i16()?;
        e.skip(2)?; // unk_fixed
        e.skip(4)?; // music_flag
        let reference = e.i16()?;
        e.skip(2)?; // unk_zero
        e.skip(4)?; // pcm_samples
        pos += M30_ENTRY_SIZE;

        if pos + size > raw.len() {
            bank.warnings
                .push(format!("M30 sample `{name}` truncated, stopping"));
            break;
        }
        let mut data = raw[pos..pos + size].to_vec();
        pos += size;

        match encryption_flag {
            0 => {}
            16 => xor4(&mut data, &MASK_NAMI),
            32 => {
                if mode == M30Mode::Auto {
                    xor4(&mut data, &MASK_0412);
                }
            }
            other => bank
                .warnings
                .push(format!("unknown M30 encryption flag {other}, treated as plain")),
        }

        let ref_id = if codec_code == 0 {
            (reference as i32 + 1000).max(0) as u32
        } else {
            reference.max(0) as u32
        };
        if codec_code != 0 && codec_code != 5 {
            bank.warnings
                .push(format!("unknown M30 codec code {codec_code} in `{name}`"));
        }
        if !data.starts_with(b"OggS") {
            bank.warnings.push(format!(
                "sample `{name}` (ref {ref_id}) did not decode to OggS; M30 encryption_flag=32 may be the plain-Ogg variant"
            ));
        }
        bank.samples
            .insert(ref_id, Sample { ref_id, name, data, path: None, codec_code });
    }
    Ok(bank)
}

/// 17-block permutation used by OMC PCM. Table is a verbatim transcription
/// from open2jam; the key depends on the payload length.
fn rearrange(buf: &[u8]) -> Vec<u8> {
    let len = buf.len();
    let block = len / 17;
    if block == 0 {
        return buf.to_vec();
    }
    let key0 = ((len % 17) << 4) + (len % 17);
    let mut out = buf.to_vec();
    for i in 0..17 {
        let in_off = block * i;
        let idx = key0 + i;
        let tbl = REARRANGE_TABLE.get(idx).copied().unwrap_or(0) as usize;
        let out_off = block * tbl;
        if in_off + block <= len && out_off + block <= len {
            out[out_off..out_off + block].copy_from_slice(&buf[in_off..in_off + block]);
        }
    }
    out
}

/// Stateful ACC-XOR. `key_byte` / `counter` must persist across WAV entries.
fn acc_xor(buf: &mut [u8], key_byte: &mut u8, counter: &mut u32) {
    for i in 0..buf.len() {
        let tmp = buf[i];
        let mut b = tmp;
        if (((*key_byte as i32) << *counter) & 0x80) != 0 {
            b = !b;
        }
        buf[i] = b;
        *counter += 1;
        if *counter > 7 {
            *counter = 0;
            *key_byte = tmp;
        }
    }
}

fn wrap_riff_wav(
    pcm: &[u8],
    audio_format: i16,
    channels: i16,
    sample_rate: i32,
    byte_rate: i32,
    block_align: i16,
    bits_per_sample: i16,
) -> Vec<u8> {
    let mut w = Vec::with_capacity(44 + pcm.len());
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&((pcm.len() as u32).wrapping_add(36)).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&audio_format.to_le_bytes());
    w.extend_from_slice(&channels.to_le_bytes());
    w.extend_from_slice(&sample_rate.to_le_bytes());
    w.extend_from_slice(&byte_rate.to_le_bytes());
    w.extend_from_slice(&block_align.to_le_bytes());
    w.extend_from_slice(&bits_per_sample.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    w.extend_from_slice(pcm);
    w
}

fn parse_omc(raw: &[u8], encrypted: bool, format: OjmFormat) -> Result<SampleBank> {
    if raw.len() < OMC_HEADER_SIZE {
        return Err(parse_err("OMC/OJM header truncated"));
    }
    let mut r = Reader::at(raw, 4);
    let wav_count = r.i16()?.max(0) as usize;
    let ogg_count = r.i16()?.max(0) as usize;
    let wav_start = r.i32()?.max(0) as usize;
    let ogg_start = r.i32()?.max(0) as usize;
    let file_size = r.i32()?.max(0) as usize;

    let mut bank = SampleBank {
        format,
        encryption_flag: 0,
        samples: HashMap::new(),
        slices: HashMap::new(),
        warnings: Vec::new(),
        bgm_ref: None,
    };
    let limit = file_size.min(raw.len()).max(OMC_HEADER_SIZE).min(raw.len());
    let mut key_byte: u8 = 0xFF;
    let mut counter: u32 = 0;

    // ---- WAV bank (ref 0..999) --------------------------------------------
    let mut pos = if (OMC_HEADER_SIZE..raw.len()).contains(&wav_start) {
        wav_start
    } else {
        OMC_HEADER_SIZE
    };
    for ref_id in 0..wav_count as u32 {
        if pos + OMC_WAV_ENTRY_SIZE > limit {
            break;
        }
        let mut e = Reader::at(raw, pos);
        let name = name_with_ext(e.bytes(32)?, ".wav");
        let audio_format = e.i16()?;
        let channels = e.i16()?;
        let sample_rate = e.i32()?;
        let byte_rate = e.i32()?;
        let block_align = e.i16()?;
        let bits_per_sample = e.i16()?;
        e.skip(4)?; // unk
        let chunk_size = e.i32()?.max(0) as usize;
        pos += OMC_WAV_ENTRY_SIZE;
        if chunk_size == 0 {
            continue; // sparse directory slot keeps its positional id
        }
        if pos + chunk_size > limit {
            bank.warnings.push(format!("WAV `{name}` truncated"));
            break;
        }
        let mut pcm = raw[pos..pos + chunk_size].to_vec();
        pos += chunk_size;
        if encrypted {
            let reordered = rearrange(&pcm);
            pcm = reordered;
            acc_xor(&mut pcm, &mut key_byte, &mut counter);
        }
        let data = wrap_riff_wav(
            &pcm,
            audio_format,
            channels,
            sample_rate,
            byte_rate,
            block_align,
            bits_per_sample,
        );
        bank.samples.insert(
            ref_id,
            Sample { ref_id, name, data, path: None, codec_code: 5 },
        );
    }

    // ---- OGG bank (ref 1000..) --------------------------------------------
    let mut opos = if (OMC_HEADER_SIZE..raw.len()).contains(&ogg_start) {
        ogg_start
    } else {
        pos
    };
    for i in 0..ogg_count {
        let ref_id = 1000 + i as u32;
        if opos + OMC_OGG_ENTRY_SIZE > limit {
            break;
        }
        let mut e = Reader::at(raw, opos);
        let name = name_with_ext(e.bytes(32)?, ".ogg");
        let size = e.i32()?.max(0) as usize;
        opos += OMC_OGG_ENTRY_SIZE;
        if size == 0 {
            continue;
        }
        if opos + size > limit {
            bank.warnings.push(format!("OGG `{name}` truncated"));
            break;
        }
        let data = raw[opos..opos + size].to_vec();
        opos += size;
        bank.samples.insert(
            ref_id,
            Sample { ref_id, name, data, path: None, codec_code: 0 },
        );
    }

    // A later O2Jam packaging style: no W-bank samples at all, one whole-song
    // Ogg. The chart's W refs are dead in this container; play the Ogg as BGM.
    if wav_count == 0 && ogg_count == 1 {
        bank.bgm_ref = Some(1000);
        bank.warnings.push(
            "BGM-only OJM: no W-bank keysounds in this file; playing the Ogg as backing track"
                .into(),
        );
    }
    Ok(bank)
}

impl SampleBank {
    pub fn from_bytes(bytes: Vec<u8>, mode: M30Mode) -> Result<Self> {
        if bytes.len() < 4 {
            return Err(parse_err("OJM file too short"));
        }
        match &bytes[0..4] {
            [b'M', b'3', b'0', 0] => parse_m30(&bytes, mode),
            [b'O', b'M', b'C', 0] => parse_omc(&bytes, true, OjmFormat::Omc),
            [b'O', b'J', b'M', 0] => parse_omc(&bytes, false, OjmFormat::Ojm),
            other => Err(parse_err(format!(
                "unknown OJM signature {:?}",
                String::from_utf8_lossy(other)
            ))),
        }
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        Self::load_with(path, M30Mode::Auto)
    }

    pub fn load_with(path: impl AsRef<Path>, mode: M30Mode) -> Result<Self> {
        let bytes = std::fs::read(path.as_ref()).map_err(|e| {
            Error::Parse(format!("{}: {e}", path.as_ref().display()))
        })?;
        Self::from_bytes(bytes, mode)
    }

    pub fn get(&self, ref_id: u32) -> Option<&Sample> {
        self.samples.get(&ref_id)
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }
}
