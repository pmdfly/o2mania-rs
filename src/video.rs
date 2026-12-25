//! Video BGA decoding through Windows Media Foundation's Source Reader.
//!
//! O2Mania 1.4.2 plays `#VIDEOFILE` / `@*.mpg,*.wmv,*.avi` with DirectShow;
//! the rebuild resolves only declared video names -- `#VIDEOFILE` plus every
//! `#BMPxx` that declares a video -- by same stem with another video
//! extension, and does not use the folder-wide glob. Multiple definitions get
//! one `VideoReader` each while their id is in display on a BGA channel.
//! MF's Source Reader is the supported Win32 replacement and needs no extra
//! crate. Frames are pulled synchronously on demand as native `VideoPlanes`
//! (Y / chroma planes or packed Rgb32); BT.601 conversion and the rescale to
//! the BGA target happen in `gfx.rs`'s `fs_yuv` on the GPU.
//!
//! Two things matter for old AVI packs (XVID/DIVX MPEG-4 Part 2):
//! * `MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING` is disabled: letting the
//!   Source Reader insert its YUV -> RGB32 converter adds a video-processing
//!   MFT paced by the presentation clock, on top of a larger RGB32 upload;
//! * native YUV output types are preferred. We try NV12 / YUY2 / I420 / IYUV
//!   / YV12 first and keep Rgb32 as a fallback for codecs exposing nothing
//!   else.

use crate::bga_gpu::VideoPlanes;
use std::path::Path;
use std::sync::{Arc, Once};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

// Raw FFI keeps this independent of which `Win32_Media` feature the Windows
// crate exposes; winmm.lib is already linked by the MIDI output bindings.
#[cfg(windows)]
#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(uperiod: u32) -> u32;
}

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
pub(crate) enum OutputFormat {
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
    /// Code carried in `VideoPlanes::format` for the GPU shader.
    fn code(self) -> u8 {
        match self {
            OutputFormat::Rgb32 => 0,
            OutputFormat::Nv12 => 1,
            OutputFormat::Yuy2 => 2,
            OutputFormat::I420 | OutputFormat::Iyuv => 3,
            OutputFormat::Yv12 => 4,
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

/// Hold a 1 ms multimedia timer resolution for the whole process.
///
/// MFStartup also raises it as a side effect, but that request belongs to MF's
/// work queues and is released when they go idle (e.g. after a video reader is
/// dropped and the user sits on the select screen). Then short gate sleeps
/// and WaitUntil quantise back to the ~15.6 / 31.2 ms buckets; a later
/// `MFStartup` is idempotent (S_OK) and does NOT re-raise it, so the whole
/// following playback set stays on the slow timer. Owning the request
/// ourselves makes the frame cadence independent of MF's idle state.
/// (The separate ~22 fps play stall came from Select-only layout work on
/// play frames; both had to be fixed.) Since Windows 10 2004
/// the setting applies to this process only; it is never paired with
/// `timeEndPeriod` and ends with the process.
static TIMER_ONCE: Once = Once::new();
/// -1 = never requested, 0 = TIMERR_NOERROR, other = the MMRESULT failure code.
/// Exposed for the debug log: the timer fix fails silently otherwise.
static TIMER_RESULT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
fn raise_timer_resolution() {
    TIMER_ONCE.call_once(|| {
        let code = unsafe { timeBeginPeriod(1) } as i32;
        TIMER_RESULT.store(code, std::sync::atomic::Ordering::Relaxed);
    });
}

pub fn timer_resolution_code() -> i32 {
    TIMER_RESULT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Bring COM, the Media Foundation platform and the 1 ms timer resolution up
/// once, before playback.
///
/// Historically the COM/MF part ran lazily inside `VideoReader::open` /
/// `wma::decode_pcm`, so a run whose first song had neither a video BGA nor a
/// WMA keysound never initialised MF; MFStartup's timer-resolution side
/// effect was also released when its work queues went idle. `resumed()` now
/// calls this once: `raise_timer_resolution()` holds the 1 ms resolution for
/// the process, independent of MF's idle state and of which song plays first.
///
/// Both calls are idempotent for our purposes: a second CoInitializeEx
/// returns S_FALSE (or RPC_E_CHANGED_MODE on the GUI thread, where winit has
/// already set up an STA), and a second MFStartup returns S_OK. MF stays up
/// for the process lifetime, so there is no paired shutdown.
pub fn init_media_foundation() {
    raise_timer_resolution();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let hr = MFStartup(MF_INIT.0, MF_INIT.1);
        // 0 = S_OK; otherwise keep the HRESULT low 16 bits for the debug log.
        // MFStartup is idempotent, so a later S_OK cannot tell us whether the
        // platform was up when the play loop started -- that was the original
        // "first song decides the frame rate" hypothesis.
        let code = match hr {
            Ok(()) => 0,
            Err(e) => (e.code().0 as u32 & 0xffff) as i32,
        };
        crate::game::diag::MF_CODE.store(code, std::sync::atomic::Ordering::Relaxed);
    }
}

pub struct VideoReader {
    reader: IMFSourceReader,
    width: u32,
    height: u32,
    format: OutputFormat,
    last: Option<Arc<VideoPlanes>>,
    next_ms: f64,
    ended: bool,
}

// The Source Reader is created after CoInitializeEx(COINIT_MULTITHREADED) and
// is only ever touched by the single BGA worker thread; MF's Source Reader is
// safe to use across apartments in that mode. This lets `BgaTrack` (and thus
// the whole stateful producer) move to the worker.
#[cfg(windows)]
unsafe impl Send for VideoReader {}

impl VideoReader {
    pub fn open(path: &Path) -> Option<Self> {
        init_media_foundation();
        unsafe {
            // Generated charts used to declare `\\?\...` (canonicalize's
            // verbatim form, with `/` from bms.rs's resolver). MF's source
            // resolver wants an ordinary local path, not a Win32 device
            // namespace prefix; old charts still on disk are fixed here too.
            let dos = crate::library::strip_verbatim_prefix(path)
                .to_string_lossy().replace('/', "\\");
            let wide: Vec<u16> = dos
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            // Video processing is deliberately OFF. With it enabled MF inserts
            // a YUV -> RGB32 MFT on the presentation clock, which did the
            // colour conversion on the CPU (8.3 MB/frame for 1920x1080) and
            // throttled the synchronous ReadSample to the video's own cadence.
            // Native YUV planes are what the decoder already outputs; fs_yuv
            // does BT.601 on the GPU with ~1/3 the upload bytes. RGB32 stays
            // as a last-resort output type for codecs that expose nothing else.
            // windows-rs keeps the `[out]` parameter for this one:
            // MFCreateAttributes(&mut Option<IMFAttributes>, u32) -> Result<()>.
            let mut attrs: Option<IMFAttributes> = None;
            if let Err(e) = MFCreateAttributes(&mut attrs, 1) {
                eprintln!("[video] MFCreateAttributes: {:?}", e);
            }
            if let Some(a) = &attrs {
                if let Err(e) = a.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 0) {
                    eprintln!("[video] disable video processing: {:?}", e);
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
                OutputFormat::Nv12,
                OutputFormat::Yuy2,
                OutputFormat::I420,
                OutputFormat::Iyuv,
                OutputFormat::Yv12,
                OutputFormat::Rgb32,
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
            // gfx.rs sizes the plane textures on demand to w x h, so there
            // is no fixed extent to overrun. Keep a sanity ceiling for a
            // corrupt header / absurd allocation; shared with upload_video.
            let ceil = crate::gfx::VIDEO_MAX_DIM;
            if width == 0 || height == 0 || width > ceil || height > ceil {
                eprintln!("[video] {}: frame size {}x{} exceeds {}x{} ceiling",
                          path.display(), width, height, ceil, ceil);
                return None;
            }
            eprintln!("[video] {} opened {}x{} {:?}", path.display(), width, height, format);
            Some(Self { reader, width, height, format, last: None, next_ms: -1.0, ended: false })
        }
    }

    /// Return the frame that should be showing `target_ms` milliseconds after
    /// the chart's first beat. Only the current frame is kept in memory.
    pub fn frame_at(&mut self, target_ms: f64) -> Option<Arc<VideoPlanes>> {
        if self.ended {
            return self.last.clone();
        }
        // A slow worker tick used to make this loop decode every frame it
        // missed in one go: one huge hitch, then idle ticks. Cap the catch-up
        // so the work is spread over the following BGA frames instead. One
        // frame per 60 Hz BGA clock frame is enough: with 30 fps video the
        // loop naturally skips every other call, whereas a budget of 2 decoded
        // (and displayed) a frame ahead and doubled the per-tick decode cost.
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
        // `ReadSample` + the plane split below run on the BGA worker. Time them
        // here so the log can separate worker decode cost from render-frame
        // cost; the suspicion was a synchronous MF read throttling the loop.
        let decode_start = std::time::Instant::now();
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
                            let src = std::slice::from_raw_parts(ptr, len as usize);
                            let (cw, ch) = ((w / 2).max(1), (h / 2).max(1));
                            // Split into the exact textures gfx.rs uploads.
                            // This used to run in upload_video() on the render
                            // thread (up to 2M iterations + two Vec allocations
                            // per decoded 1080p frame); doing it here on the
                            // worker keeps the render frame's CPU work to a
                            // couple of write_texture calls.
                            let (rgb, y, uv) = if self.format == OutputFormat::Rgb32 {
                                (Some(Arc::new(src[..w * h * 4].to_vec())), None, None)
                            } else {
                                let mut ys = Vec::with_capacity(w * h);
                                if self.format == OutputFormat::Yuy2 {
                                    // Every pixel has a Y byte, de-interleave.
                                    for i in 0..w * h { ys.push(src.get(i * 2).copied().unwrap_or(16)); }
                                } else {
                                    ys.extend_from_slice(&src[..w * h]);
                                }
                                let mut uv = vec![128u8; cw * ch * 2];
                                match self.format {
                                    OutputFormat::Nv12 => {
                                        let start = w * h;
                                        let n = (cw * ch * 2).min(src.len().saturating_sub(start));
                                        if n > 0 { uv[..n].copy_from_slice(&src[start..start + n]); }
                                    }
                                    OutputFormat::Yuy2 => {
                                        // The UV texture is 4:2:0; take every
                                        // second source row rather than the
                                        // first ch rows, or the top half's
                                        // colours are stretched over the frame.
                                        for cy in 0..ch {
                                            for cx in 0..cw {
                                                let base = 2 * cy * w * 2 + cx * 4;
                                                let j = (cy * cw + cx) * 2;
                                                uv[j] = src.get(base + 1).copied().unwrap_or(128);
                                                uv[j + 1] = src.get(base + 3).copied().unwrap_or(128);
                                            }
                                        }
                                    }
                                    // I420/IYUV = U then V; YV12 = V then U.
                                    OutputFormat::I420 | OutputFormat::Iyuv | OutputFormat::Yv12 => {
                                        let plane = cw * ch;
                                        let (u0, v0) = if self.format == OutputFormat::Yv12 {
                                            (w * h + plane, w * h)
                                        } else { (w * h, w * h + plane) };
                                        for i in 0..plane {
                                            uv[i * 2] = src.get(u0 + i).copied().unwrap_or(128);
                                            uv[i * 2 + 1] = src.get(v0 + i).copied().unwrap_or(128);
                                        }
                                    }
                                    _ => {}
                                }
                                (None, Some(Arc::new(ys)), Some(Arc::new(uv)))
                            };
                            self.last = Some(Arc::new(VideoPlanes {
                                w: self.width,
                                h: self.height,
                                format: self.format.code(),
                                rgb, y, uv,
                            }));
                            crate::game::diag::note_decode(
                                decode_start.elapsed().as_micros().min(u32::MAX as u128) as u32,
                            );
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
