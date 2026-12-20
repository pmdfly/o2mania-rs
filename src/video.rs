//! Video BGA decoding through Windows Media Foundation's Source Reader.
//!
//! O2Mania 1.4.2 plays `#VIDEOFILE` / `@*.mpg,*.wmv,*.avi` with DirectShow;
//! MF's Source Reader is the supported Win32 replacement and needs no extra
//! crate. Frames are pulled synchronously on demand and converted to the RGBA
//! `BgaImage` the atlas expects.
//!
//! Two things matter for old AVI packs (XVID/DIVX MPEG-4 Part 2):
//! * the decoder outputs YUV, so `MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING`
//!   must be set to let the Source Reader insert the YUV -> RGB32 converter;
//! * even then some FourCCs only offer a native YUV output type. We try RGB32
//!   first and fall back to NV12 / YUY2 / I420 / YV12, converting ourselves.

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
const MFMEDIA_TYPE_VIDEO: GUID = GUID::from_values(
    0x73646976, 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71],
);
// MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING (mfreadwrite.h).
const MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING: GUID = GUID::from_values(
    0xfb394f3d, 0xccf1, 0x42ee, [0xbb, 0xb3, 0xf9, 0xb8, 0x45, 0xd5, 0x68, 0x1d],
);
const MF_TAIL: [u8; 8] = [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71];
fn fourcc_subtype(fourcc: u32) -> GUID {
    GUID::from_values(fourcc, 0x0000, 0x0010, MF_TAIL)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputFormat {
    /// D3DFMT_X8R8G8B8 == 22, fourcc used for MFVideoFormat_RGB32.
    Rgb32,
    Nv12,
    Yuy2,
    I420,
    Iyuv,
    Yv12,
}

impl OutputFormat {
    fn guid(self) -> GUID {
        match self {
            OutputFormat::Rgb32 => GUID::from_values(0x00000016, 0x0000, 0x0010, MF_TAIL),
            OutputFormat::Nv12 => fourcc_subtype(0x3231564e), // 'NV12'
            OutputFormat::Yuy2 => fourcc_subtype(0x32595559), // 'YUY2'
            OutputFormat::I420 => fourcc_subtype(0x30323449), // 'I420'
            OutputFormat::Iyuv => fourcc_subtype(0x56555949), // 'IYUV'
            OutputFormat::Yv12 => fourcc_subtype(0x32315659), // 'YV12'
        }
    }
    /// Bytes needed for one frame of `w` x `h` pixels.
    fn buffer_len(self, w: usize, h: usize) -> usize {
        match self {
            OutputFormat::Rgb32 => w * h * 4,
            OutputFormat::Yuy2 => w * h * 2,
            _ => w * h * 3 / 2, // 4:2:0 planar / semi-planar
        }
    }
}

const MF_SOURCE_READER_FIRST_VIDEO_STREAM: u32 = 0xFFFF_FFFC;
const MF_SOURCE_READERF_ENDOFSTREAM: u32 = 0x2;
/// MF_VERSION = (MF_SDK_VERSION << 16) | MF_API_VERSION; flags 0 = FULL.
const MF_INIT: (u32, u32) = (0x0002_0070, 0);

pub struct VideoReader {
    reader: IMFSourceReader,
    width: u32,
    height: u32,
    format: OutputFormat,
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
            // YUV -> RGB32 is only inserted when video processing is enabled;
            // without it `SetCurrentMediaType(RGB32)` fails on every YUV codec
            // (XVID/DIVX AVI in particular) and open() silently returned None.
            // windows-rs keeps the `[out]` parameter for this one:
            // MFCreateAttributes(&mut Option<IMFAttributes>, u32) -> Result<()>.
            let mut attrs: Option<IMFAttributes> = None;
            if let Err(e) = MFCreateAttributes(&mut attrs, 1) {
                eprintln!("[video] MFCreateAttributes: {:?}", e);
            }
            if let Some(a) = &attrs {
                if let Err(e) = a.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1) {
                    eprintln!("[video] enable video processing: {:?}", e);
                }
            }
            // Option<&IMFAttributes> implements windows-core's Param<IMFAttributes>.
            let reader = MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), attrs.as_ref());
            let reader = match reader {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("[video] MFCreateSourceReaderFromURL({}): {:?}", path.display(), e);
                    return None;
                }
            };
            let mut format = None;
            for &f in &[
                OutputFormat::Rgb32,
                OutputFormat::Nv12,
                OutputFormat::Yuy2,
                OutputFormat::I420,
                OutputFormat::Iyuv,
                OutputFormat::Yv12,
            ] {
                let mt = match MFCreateMediaType() {
                    Ok(m) => m,
                    Err(e) => {
                        eprintln!("[video] MFCreateMediaType: {:?}", e);
                        continue;
                    }
                };
                if mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMEDIA_TYPE_VIDEO).is_err()
                    || mt.SetGUID(&MF_MT_SUBTYPE, &f.guid()).is_err()
                {
                    continue;
                }
                match reader.SetCurrentMediaType(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM,
                    None,
                    &mt,
                ) {
                    Ok(()) => {
                        format = Some(f);
                        break;
                    }
                    Err(e) => eprintln!("[video] SetCurrentMediaType({:?}): {:?}", f, e),
                }
            }
            let format = match format {
                Some(f) => f,
                None => {
                    eprintln!("[video] {}: no supported output media type", path.display());
                    return None;
                }
            };
            let cur = match reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("[video] GetCurrentMediaType: {:?}", e);
                    return None;
                }
            };
            let size = match cur.GetUINT64(&MF_MT_FRAME_SIZE) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("[video] MF_MT_FRAME_SIZE: {:?}", e);
                    return None;
                }
            };
            let width = (size >> 32) as u32;
            let height = size as u32;
            if width == 0 || height == 0 || width > 4096 || height > 4096 {
                eprintln!("[video] {}: bad frame size {}x{}", path.display(), width, height);
                return None;
            }
            eprintln!("[video] {} opened {}x{} {:?}", path.display(), width, height, format);
            Some(Self { reader, width, height, format, last: None, next_ms: -1.0, ended: false })
        }
    }

    /// Return the frame that should be showing `target_ms` milliseconds after
    /// the chart's first beat. Only the current frame is kept in memory.
    pub fn frame_at(&mut self, target_ms: f64) -> Option<Arc<BgaImage>> {
        if self.ended {
            return self.last.clone();
        }
        // A slow render frame used to make this loop decode every frame it
        // missed in one go: one huge hitch, then idle frames. Cap the catch-up
        // so the work is spread over the following frames instead. One frame
        // per render frame is enough: at a 60 fps limit with 30 fps video the
        // loop naturally skips every other call, whereas a budget of 2 decoded
        // (and displayed) a frame ahead and doubled the per-frame CPU cost.
        let mut budget = 1;
        while self.next_ms <= target_ms && budget > 0 {
            budget -= 1;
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
                        let w = self.width as usize;
                        let h = self.height as usize;
                        let need = self.format.buffer_len(w, h);
                        if !ptr.is_null() && len as usize >= need {
                            let src = std::slice::from_raw_parts(ptr, need);
                            let full = to_rgba(self.format, w, h, src);
                            // Hand the BGA layer exactly its atlas quadrant
                            // size: gfx can then memcpy it straight to the
                            // texture instead of running a Triangle resize on
                            // every video frame (the old per-frame hotspot).
                            let rgba = resize_nearest(&full, w, h, VIDEO_TILE as usize, VIDEO_TILE as usize);
                            self.last = Some(Arc::new(BgaImage {
                                w: VIDEO_TILE,
                                h: VIDEO_TILE,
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

/// BT.601 limited-range YUV -> RGB, clamped to [0, 255]. Fixed-point with a
/// 10-bit fractional scale keeps it within one unit of the float version, but
/// avoids six f32 multiplies and three saturating f32->u8 casts per pixel --
/// this runs over every pixel of every decoded video frame on the render
/// thread. Coefficients are round(1.164, 1.596, 0.392, 0.813, 2.017 * 1024).
#[inline]
fn yuv_pixel(y: u8, u: u8, v: u8) -> [u8; 3] {
    const SCALE: i32 = 1024;
    let yy = (y as i32 - 16) * 1192;
    let uu = u as i32 - 128;
    let vv = v as i32 - 128;
    // Scale once at the end, like the float form, so rounding cannot drift
    // by more than one unit per channel.
    let r = (yy + 1634 * vv) / SCALE;
    let g = (yy - 401 * uu - 832 * vv) / SCALE;
    let b = (yy + 2065 * uu) / SCALE;
    [
        r.clamp(0, 255) as u8,
        g.clamp(0, 255) as u8,
        b.clamp(0, 255) as u8,
    ]
}

/// BGA layer quadrant size in gfx's atlas; video frames are produced at
/// exactly this size so no per-frame resampling is needed at upload time.
const VIDEO_TILE: u32 = 512;

/// Cheap nearest-neighbour RGBA rescale. Used once per decoded video frame,
/// replacing the much costlier Triangle resize that used to run on the render
/// thread for every frame.
fn resize_nearest(src: &[u8], w: usize, h: usize, dw: usize, dh: usize) -> Vec<u8> {
    if w == 0 || h == 0 || dw == 0 || dh == 0 || src.len() < w * h * 4 {
        return Vec::new();
    }
    let mut out = vec![0u8; dw * dh * 4];
    for y in 0..dh {
        let sy = (y * h / dh).min(h - 1);
        for x in 0..dw {
            let sx = (x * w / dw).min(w - 1);
            let d = (y * dw + x) * 4;
            let s = (sy * w + sx) * 4;
            out[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }
    out
}

/// A plain helper instead of a closure: capturing `&mut rgba` in a closure
/// would keep the borrow alive until the end of the scope and conflict with
/// returning the buffer (and needs `let mut` just to be callable).
fn put(rgba: &mut [u8], w: usize, x: usize, y: usize, rgb: [u8; 3]) {
    let j = (y * w + x) * 4;
    rgba[j] = rgb[0];
    rgba[j + 1] = rgb[1];
    rgba[j + 2] = rgb[2];
    rgba[j + 3] = 255;
}

fn to_rgba(fmt: OutputFormat, w: usize, h: usize, src: &[u8]) -> Vec<u8> {
    let mut rgba = vec![0u8; w * h * 4];
    if fmt == OutputFormat::Rgb32 {
        for i in 0..w * h {
            let j = i * 4;
            put(&mut rgba, w, i % w, i / w, [src[j + 2], src[j + 1], src[j]]);
        }
        return rgba;
    }
    // Chroma lookup at 2x2-subsampled (cx, cy) for the four 4:2:0 layouts.
    let half_w = w / 2;
    let half_h = h / 2;
    let plane = w * h;
    let chroma = |cx: usize, cy: usize| -> (u8, u8) {
        let i = cy * half_w + cx;
        match fmt {
            OutputFormat::Nv12 => (
                src.get(plane + i * 2).copied().unwrap_or(128),
                src.get(plane + i * 2 + 1).copied().unwrap_or(128),
            ),
            OutputFormat::Yv12 => (
                src.get(plane + half_w * half_h + i).copied().unwrap_or(128),
                src.get(plane + i).copied().unwrap_or(128),
            ),
            // I420 / IYUV share a memory layout.
            _ => (
                src.get(plane + i).copied().unwrap_or(128),
                src.get(plane + half_w * half_h + i).copied().unwrap_or(128),
            ),
        }
    };
    for y in 0..h {
        for x in 0..w {
            let yy = src.get(y * w + x).copied().unwrap_or(16);
            let (u, v) = if fmt == OutputFormat::Yuy2 {
                let j = y * w * 2 + (x / 2) * 4;
                (
                    src.get(j + 1).copied().unwrap_or(128),
                    src.get(j + 3).copied().unwrap_or(128),
                )
            } else {
                chroma(x / 2, y / 2)
            };
            put(&mut rgba, w, x, y, yuv_pixel(yy, u, v));
        }
    }
    rgba
}

#[cfg(test)]
mod yuv_tests {
    use super::yuv_pixel;

    /// The fixed-point conversion replaced the float one to cut the per-pixel
    /// cost of every decoded video frame; keep it within one unit per channel
    /// so the BGA does not visibly change colour.
    #[test]
    fn fixed_point_matches_float_within_one_unit() {
        for y in (0..=255).step_by(7) {
            for u in (0..=255).step_by(11) {
                for v in (0..=255).step_by(13) {
                    let yy = (y as f32 - 16.0) * 1.164;
                    let uu = u as f32 - 128.0;
                    let vv = v as f32 - 128.0;
                    let want = [
                        (yy + 1.596 * vv).clamp(0.0, 255.0) as u8,
                        (yy - 0.392 * uu - 0.813 * vv).clamp(0.0, 255.0) as u8,
                        (yy + 2.017 * uu).clamp(0.0, 255.0) as u8,
                    ];
                    let got = yuv_pixel(y as u8, u as u8, v as u8);
                    for c in 0..3 {
                        let d = (want[c] as i32 - got[c] as i32).abs();
                        assert!(d <= 1, "y={y} u={u} v={v} ch={c}: {} vs {}", want[c], got[c]);
                    }
                }
            }
        }
    }
}
