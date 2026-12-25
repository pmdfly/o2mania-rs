//! BGA GPU draw records and the background producer thread.
//!
//! The original draws DJMAX BGA records with D3D8 `DrawPrimitive` on the
//! backbuffer: the CPU only evaluates clip keyframes and writes four rotated
//! vertices per record, and the GPU rasterises, samples (with WRAP addressing)
//! and blends them at screen resolution. Earlier versions of this port
//! rasterised those triangles pixel-by-pixel into a fixed 512x512 RGBA tile on
//! the render thread; a real `baram.pak` frame covers up to 1.4M texels, which
//! at ~39 ns/texel of scalar f32 work pinned the whole game to ~30 fps.
//!
//! This module restores the division of labour. `BgaWorker` owns the stateful
//! clip array and one Media Foundation source reader per video currently in
//! display on a dedicated thread, and publishes an `Arc<GpuBgaFrame>`
//! (vertices + decoded sprite bytes + YUV planes). The render thread only
//! uploads and submits GPU commands.
//!
//! The worker polls an atomic clock rather than receiving a message per
//! render frame: at 240 fps that would queue four times as many ticks as the
//! 60 Hz BGA clock can consume.

use crate::draw::BgaImage;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// D3DBLEND words copied from the keyframe's +0x70 / +0x74 by `0x45ed7e`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GpuBlend {
    pub src: u32,
    pub dest: u32,
}

/// One DJMAX D3DPT_TRIANGLESTRIP draw record, before it becomes six vertices.
/// `v` holds the four rotated quad corners in 800x600 logical canvas space;
/// `uv` the four expanded (u0,v0),(u0+du,v0),(u0,v0+dv),(u0+du,v0+dv).
/// `sprite` indexes `GpuBgaFrame::sprites`; `None` is the imageless
/// full-canvas colour record from `0x45f1d4`.
#[derive(Clone, Debug)]
pub struct GpuQuad {
    pub v: [[f32; 2]; 4],
    pub uv: [[f32; 2]; 4],
    pub color: [f32; 4],
    pub alpha: f32,
    pub blend: GpuBlend,
    pub sprite: Option<usize>,
}

/// Decoded sprite bytes. Shared by pointer identity so the renderer can keep
/// one GPU texture per sprite instead of re-uploading every frame.
pub struct GpuSprite {
    pub w: u32,
    pub h: u32,
    pub rgba: Arc<Vec<u8>>,
}

/// Media Foundation's frame already split into upload-ready planes. The
/// de-interleave / chroma gather happens once in `VideoReader::read_one` on
/// the BGA worker thread, so the render thread only calls `write_texture`.
/// Conversion to RGB and the rescale to the BGA target happen in
/// `BGA_YUV_SHADER` on the GPU.
pub struct VideoPlanes {
    pub w: u32,
    pub h: u32,
    /// Mirrors `video::OutputFormat`: 0 Rgb32, 1 Nv12, 2 Yuy2, 3 I420/IYUV,
    /// 4 Yv12.
    pub format: u8,
    /// Rgb32 fallback: `w*h*4` BGRA bytes.
    pub rgb: Option<Arc<Vec<u8>>>,
    /// YUV: full-resolution Y plane, `w*h` bytes.
    pub y: Option<Arc<Vec<u8>>>,
    /// YUV: interleaved U/V at (`w/2`, `h/2`), `cw*2` bytes per row.
    pub uv: Option<Arc<Vec<u8>>>,
}

/// One video file currently in display, on one of the four BGA layers.
/// `id` is the `#BMPxx` / `bga_header` definition id (`VIDEOFILE_ID` for
/// `#VIDEOFILE`); the renderer keeps one texture set per id so two videos can
/// be uploaded and drawn independently. Angolmois INTERNALS: "There may be
/// multiple video files loaded and played ... it plays while it is 'in
/// display'"; a video shared among layers yields one entry (shared playback
/// status) rather than two readers.
#[derive(Clone)]
pub struct VideoLayer {
    pub id: u32,
    pub layer: usize,
    pub planes: Arc<VideoPlanes>,
}

/// One 60 Hz BGA frame, produced on the worker and consumed on the renderer.
pub struct GpuBgaFrame {
    pub quads: Vec<GpuQuad>,
    pub sprites: Vec<GpuSprite>,
    /// Videos in display, ordered by BGA layer (BASE -> POOR -> LAYER -> LAYER2).
    pub videos: Vec<VideoLayer>,
}

impl GpuBgaFrame {
    pub fn video_only(videos: Vec<VideoLayer>) -> Arc<Self> {
        Arc::new(Self { quads: Vec::new(), sprites: Vec::new(), videos })
    }
}

struct WorkerState {
    frame: Option<Arc<GpuBgaFrame>>,
    layers: [Option<(usize, f32)>; 4],
    /// Video definition id currently in display on each BGA layer, if any.
    video_layers: [Option<u32>; 4],
    /// BMS `#BMPxx` layers still go through the atlas quadrants; published as
    /// an Arc snapshot so `gfx::draw` can borrow them without locking.
    bms: Arc<Vec<Arc<BgaImage>>>,
}

struct Shared {
    now: AtomicU64,
    stop: AtomicBool,
    /// Published by the worker after each `advance`: true once every declared
    /// video reader has failed. The render thread reads this to decide the
    /// LRC fallback, so "a video file exists" can no longer suppress lyrics
    /// when Media Foundation cannot decode it.
    video_failed: AtomicBool,
    state: Mutex<WorkerState>,
}

/// Handle kept in `Play`. `tick` is a single relaxed atomic store, and
/// `video_playback_failed` a single relaxed load of the failure bit the worker
/// publishes after each `advance`; `frame` and `bms_frames` are short
/// Mutex-protected clones of Arcs.
pub struct BgaWorker {
    shared: Arc<Shared>,
    join: Option<JoinHandle<()>>,
    empty: bool,
    has_video: bool,
    gpu_mode: bool,
}

impl BgaWorker {
    pub fn new(mut track: crate::game::BgaTrack) -> Self {
        let empty = track.is_empty();
        let has_video = track.has_video();
        let gpu_mode = track.gpu_mode();
        let shared = Arc::new(Shared {
            now: AtomicU64::new(f64::to_bits(-1.0)),
            stop: AtomicBool::new(false),
            video_failed: AtomicBool::new(false),
            state: Mutex::new(WorkerState {
                frame: None,
                layers: track.layers(),
                video_layers: track.video_layers(),
                bms: Arc::new(track.frame_images().to_vec()),
            }),
        });
        let s = Arc::clone(&shared);
        let join = std::thread::Builder::new()
            .name("bga-worker".into())
            .spawn(move || {
                let mut last_now = f64::from_bits(s.now.load(Ordering::Relaxed));
                let mut last_frame = u64::MAX;
                loop {
                    if s.stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let now = f64::from_bits(s.now.load(Ordering::Relaxed));
                    // The render loop publishes its clock at up to fps_limit
                    // (300) Hz; coalesce to the 60 Hz BGA clock so neither
                    // `advance` nor the Arc snapshots run more than once per
                    // BGA frame.
                    let clock_frame = (now.max(0.0) * crate::djmax_bga::FPS as f64 / 1000.0) as u64;
                    if now != last_now && clock_frame != last_frame {
                        last_now = now;
                        last_frame = clock_frame;
                        crate::game::diag::WORKER_TICKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        track.advance(now);
                        s.video_failed.store(track.video_playback_failed(), Ordering::Relaxed);
                        let gpu = track.gpu_frame();
                        let layers = track.layers();
                        let video_layers = track.video_layers();
                        let bms = Arc::new(track.frame_images().to_vec());
                        if let Ok(mut st) = s.state.lock() {
                            st.frame = gpu;
                            st.layers = layers;
                            st.video_layers = video_layers;
                            st.bms = bms;
                        }
                    }
                    // The BGA clock is 60 Hz; one 8 ms sleep is finer than a
                    // BGA frame. `Drop` detaches the worker instead of
                    // joining, so an 8 ms stop-notice delay no longer blocks
                    // a song change -- the eight 1 ms sleeps only bought
                    // ~420 extra wakeups per second.
                    if !s.stop.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(8));
                    }
                }
            })
            .ok();
        Self { shared, join, empty, has_video, gpu_mode }
    }

    /// Publish the play clock. Non-blocking and allocation-free: the worker
    /// coalesces ticks itself, so a 240 Hz render loop cannot build a queue.
    pub fn tick(&self, now_ms: f64) {
        self.shared.now.store(f64::to_bits(now_ms), Ordering::Relaxed);
    }

    pub fn frame(&self) -> Option<Arc<GpuBgaFrame>> {
        self.shared.state.lock().ok().and_then(|s| s.frame.clone())
    }

    pub fn bms_frames(&self) -> Arc<Vec<Arc<BgaImage>>> {
        self.shared
            .state
            .lock()
            .map(|s| Arc::clone(&s.bms))
            .unwrap_or_else(|_| Arc::new(Vec::new()))
    }

    pub fn is_empty(&self) -> bool {
        self.empty
    }

    pub fn gpu_mode(&self) -> bool {
        self.gpu_mode
    }

    pub fn layers(&self) -> [Option<(usize, f32)>; 4] {
        self.shared
            .state
            .lock()
            .map(|s| s.layers)
            .unwrap_or([None; 4])
    }

    /// Video definition id in display on each BGA layer (BASE..LAYER2).
    /// `draw_play` uses index 0, together with `gpu_mode()`, to decide whether
    /// the base atlas layer is skipped in favour of the composed video quad.
    pub fn video_layers(&self) -> [Option<u32>; 4] {
        self.shared
            .state
            .lock()
            .map(|s| s.video_layers)
            .unwrap_or([None; 4])
    }

    pub fn has_video(&self) -> bool {
        self.has_video
    }

    /// Mirrors `BgaTrack::video_playback_failed` as published by the worker:
    /// true when no video is in display on the timeline, or every declared
    /// reader failed to open. Used to release the LRC fallback on the play
    /// screen; unlike `has_video`, this depends on the decoder, not on the
    /// declared file merely existing. One BGA frame (16 ms) of lag at most.
    pub fn video_playback_failed(&self) -> bool {
        self.shared.video_failed.load(Ordering::Relaxed)
    }
}

impl Drop for BgaWorker {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        // Do not join. The outgoing Play is dropped on the render thread
        // while `start_song` builds the next one; joining waits out the
        // worker's current poll AND, if it is inside `track.advance`, a
        // synchronous Media Foundation decode (tens of ms). `Shared` is an
        // Arc the worker owns, and `BgaTrack` (including the video readers)
        // lives in that closure, so detaching keeps every resource alive
        // until the thread exits on its own; nothing is shared with the new
        // worker. This removes the visible hitch on every song transition.
        let _ = self.join.take();
    }
}
