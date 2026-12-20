//! ASF/WMA keysound decoding through Media Foundation's Source Reader.
//!
//! Symphonia (and therefore rodio) has no ASF demuxer and no WMA codec, but
//! old BMS packs sometimes ship keysounds as `.wav`-named WMA streams. Windows
//! ships the WMA decoder, so ask MF for 16-bit PCM and convert to the f32
//! samples the audio bank stores. Mirrors `video.rs`' Source Reader setup.

use std::path::Path;
use windows::core::{GUID, PCWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

const MF_MT_MAJOR_TYPE: GUID = GUID::from_values(
    0x48eba18e, 0xf8c9, 0x4687, [0xbf, 0x11, 0x0a, 0x74, 0xc9, 0xf9, 0x6a, 0x8f],
);
const MF_MT_SUBTYPE: GUID = GUID::from_values(
    0xf7e34c9a, 0x42e8, 0x4714, [0xb7, 0x4b, 0xcb, 0x29, 0xd7, 0x2c, 0x35, 0xe5],
);
const MF_MT_AUDIO_NUM_CHANNELS: GUID = GUID::from_values(
    0x37e48bf5, 0x645e, 0x4c5b, [0x89, 0xde, 0xad, 0xa9, 0xe2, 0x9b, 0x69, 0x6a],
);
const MF_MT_AUDIO_SAMPLES_PER_SECOND: GUID = GUID::from_values(
    0x5faeeae7, 0x0290, 0x4c31, [0x9e, 0x8a, 0xc5, 0x34, 0xf6, 0x8d, 0x9d, 0xba],
);
const MF_MT_AUDIO_BITS_PER_SAMPLE: GUID = GUID::from_values(
    0xf2deb57f, 0x40fa, 0x4764, [0xaa, 0x33, 0xed, 0x4f, 0x2d, 0x1f, 0xf6, 0x69],
);
const MFMEDIA_TYPE_AUDIO: GUID = GUID::from_values(
    0x73647561, 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71],
);
// SDK name MFAudioFormat_PCM == WAVE_FORMAT_PCM (1) as an MF subtype GUID.
const MFAUDIO_FORMAT_PCM: GUID = GUID::from_values(
    0x00000001, 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71],
);

const MF_SOURCE_READER_FIRST_AUDIO_STREAM: u32 = 0xFFFF_FFFD;
const MF_SOURCE_READERF_ENDOFSTREAM: u32 = 0x2;
const MF_INIT: (u32, u32) = (0x0002_0070, 0);

/// Decode the whole file to interleaved f32 PCM; returns (samples, channels, rate).
pub fn decode_pcm(path: &Path) -> Option<(Vec<f32>, u16, u32)> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_INIT.0, MF_INIT.1);
        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let reader = match MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), None) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("[wma] MFCreateSourceReaderFromURL({}): {:?}", path.display(), e);
                return None;
            }
        };
        let mt = MFCreateMediaType().ok()?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMEDIA_TYPE_AUDIO).ok()?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFAUDIO_FORMAT_PCM).ok()?;
        if let Err(e) = reader.SetCurrentMediaType(MF_SOURCE_READER_FIRST_AUDIO_STREAM, None, &mt) {
            eprintln!("[wma] SetCurrentMediaType(PCM): {:?}", e);
            return None;
        }
        let cur = reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_AUDIO_STREAM).ok()?;
        let channels = cur.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).unwrap_or(2).max(1).min(8) as u16;
        let rate = cur.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).unwrap_or(44100).max(1);
        let bits = cur.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE).unwrap_or(16);
        let mut out: Vec<f32> = Vec::new();
        loop {
            let mut index = 0u32;
            let mut flags = 0u32;
            let mut stamp = 0i64;
            let mut sample: Option<IMFSample> = None;
            if reader
                .ReadSample(
                    MF_SOURCE_READER_FIRST_AUDIO_STREAM,
                    0,
                    Some(&mut index as *mut u32),
                    Some(&mut flags as *mut u32),
                    Some(&mut stamp as *mut i64),
                    Some(&mut sample as *mut Option<IMFSample>),
                )
                .is_err()
            {
                break;
            }
            let at_end = flags & MF_SOURCE_READERF_ENDOFSTREAM != 0;
            if let Some(sample) = sample {
                if let Ok(buffer) = sample.ConvertToContiguousBuffer() {
                    let mut ptr: *mut u8 = std::ptr::null_mut();
                    let mut len = 0u32;
                    if buffer.Lock(&mut ptr, None, Some(&mut len as *mut u32)).is_ok() {
                        if !ptr.is_null() {
                            let n = len as usize;
                            let src = std::slice::from_raw_parts(ptr, n);
                            match bits {
                                8 => out.extend(src.iter().map(|&v| (v as f32 - 128.0) / 128.0)),
                                32 => {
                                    for c in src.chunks_exact(4) {
                                        let v = i32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                                        out.push(v as f32 / 2_147_483_648.0);
                                    }
                                }
                                _ => {
                                    for c in src.chunks_exact(2) {
                                        let v = i16::from_le_bytes([c[0], c[1]]);
                                        out.push(v as f32 / 32_768.0);
                                    }
                                }
                            }
                        }
                        let _ = buffer.Unlock();
                    }
                }
            }
            if at_end {
                break;
            }
        }
        if out.is_empty() {
            eprintln!("[wma] {}: no PCM samples decoded", path.display());
            return None;
        }
        Some((out, channels, rate))
    }
}
