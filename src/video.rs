//! Video BGA decoding through Windows Media Foundation's Source Reader.
//!
//! O2Mania 1.4.2 plays `#VIDEOFILE` / `@*.mpg,*.wmv,*.avi` with DirectShow;
//! MF's Source Reader is the supported Win32 replacement and needs no extra
//! crate. Frames are pulled synchronously on demand and converted from RGB32
//! (BGRA bytes) to the RGBA `BgaImage` the atlas expects.

use crate::draw::BgaImage;
use std::path::Path;
use std::sync::Arc;
use windows::core::{GUID, PCWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

// mfapi.h / mfobjects.h GUIDs, kept here so the module does not depend on
// which GUID constants a particular `windows` feature set exports.
const MF_MT_MAJOR_TYPE: GUID = GUID::from_values(
    0x48eba18e, 0xf8c9, 0x4687, [0xbf, 0x11, 0x0a, 0x74, 0xc9, 0xf9, 0x6a, 0x8f],
);
const MF_MT_SUBTYPE: GUID = GUID::from_values(
    0xf7e34c9a, 0x42e8, 0x4714, [0xb7, 0x4b, 0xcb, 0x29, 0xd7, 0x2c, 0x35, 0xe5],
);
const MF_MT_FRAME_SIZE: GUID = GUID::from_values(
    0x1652c33d, 0xd6b2, 0x4012, [0xb8, 0x34, 0x72, 0x03, 0x08, 0x49, 0xa3, 0x7d],
);
const MFMediaType_Video: GUID = GUID::from_values(
    0x73646976, 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71],
);
// D3DFMT_X8R8G8B8 == 22, the fourcc used for MFVideoFormat_RGB32.
const MFVideoFormat_RGB32: GUID = GUID::from_values(
    0x00000016, 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71],
);

const MF_SOURCE_READER_FIRST_VIDEO_STREAM: u32 = 0xFFFF_FFFC;
const MF_SOURCE_READERF_ENDOFSTREAM: u32 = 0x2;
/// MF_VERSION = (MF_SDK_VERSION << 16) | MF_API_VERSION; flags 0 = FULL.
const MF_INIT: (u32, u32) = (0x0002_0070, 0);

pub struct VideoReader {
    reader: IMFSourceReader,
    width: u32,
    height: u32,
    last: Option<Arc<BgaImage>>,
    next_ms: f64,
    ended: bool,
}

impl VideoReader {
    pub fn open(path: &Path) -> Option<Self> {
        unsafe {
            // Both calls are idempotent enough for our purposes: a second
            // CoInitializeEx returns S_FALSE, a second MFStartup S_OK.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _ = MFStartup(MF_INIT.0, MF_INIT.1);
            let wide: Vec<u16> = path
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let reader = MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), None).ok()?;
            let mt = MFCreateMediaType().ok()?;
            mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok()?;
            mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).ok()?;
            reader
                .SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM, None, &mt)
                .ok()?;
            let cur = reader
                .GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM)
                .ok()?;
            let size = cur.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
            let width = (size >> 32) as u32;
            let height = size as u32;
            if width == 0 || height == 0 || width > 4096 || height > 4096 {
                return None;
            }
            Some(Self { reader, width, height, last: None, next_ms: -1.0, ended: false })
        }
    }

    /// Return the frame that should be showing `target_ms` milliseconds after
    /// the chart's first beat. Only the current frame is kept in memory.
    pub fn frame_at(&mut self, target_ms: f64) -> Option<Arc<BgaImage>> {
        if self.ended {
            return self.last.clone();
        }
        while self.next_ms <= target_ms {
            if !self.read_one() {
                self.ended = true;
                break;
            }
        }
        self.last.clone()
    }

    fn read_one(&mut self) -> bool {
        unsafe {
            let mut index = 0u32;
            let mut flags = 0u32;
            let mut stamp = 0i64;
            let mut sample: Option<IMFSample> = None;
            if self
                .reader
                .ReadSample(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM,
                    0,
                    Some(&mut index as *mut u32),
                    Some(&mut flags as *mut u32),
                    Some(&mut stamp as *mut i64),
                    Some(&mut sample as *mut Option<IMFSample>),
                )
                .is_err()
            {
                return false;
            }
            let ms = stamp as f64 / 10_000.0; // 100-nanosecond units
            self.next_ms = ms;
            if flags & MF_SOURCE_READERF_ENDOFSTREAM != 0 && sample.is_none() {
                return false;
            }
            if let Some(sample) = sample {
                if let Ok(buffer) = sample.ConvertToContiguousBuffer() {
                    let mut ptr: *mut u8 = std::ptr::null_mut();
                    let mut len = 0u32;
                    if buffer.Lock(&mut ptr, None, Some(&mut len as *mut u32)).is_ok() {
                        let need = (self.width * self.height * 4) as usize;
                        if !ptr.is_null() && len as usize >= need {
                            let src = std::slice::from_raw_parts(ptr, need);
                            let mut rgba = vec![0u8; need];
                            for i in 0..(self.width * self.height) as usize {
                                let j = i * 4;
                                rgba[j] = src[j + 2];
                                rgba[j + 1] = src[j + 1];
                                rgba[j + 2] = src[j];
                                rgba[j + 3] = 255;
                            }
                            self.last = Some(Arc::new(BgaImage {
                                w: self.width,
                                h: self.height,
                                rgba,
                            }));
                        }
                        let _ = buffer.Unlock();
                    }
                }
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM != 0 {
                return false;
            }
            true
        }
    }
}
