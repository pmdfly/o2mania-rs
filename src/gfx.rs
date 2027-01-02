//! wgpu renderer. Replaces the old macroquad/miniquad (OpenGL) backend.
//!
//! Everything on screen is an instanced quad sampled from one RGBA8 atlas:
//!   * a single white texel for solid rectangles,
//!   * lazily rasterised glyphs (fontdue),
//!   * the OJN cover (BGA) in its own strip, and four 512px BMS BGA layer
//!     quadrants in a disjoint region of the lower atlas half.
//! That keeps the main pass to ONE pipeline, ONE bind group and ONE draw
//! call, with all blending done by the GPU in submission order. DJMAX / video
//! BGA is composed into a separate offscreen target by a second pass (with a
//! pipeline per blend-factor pair, see `bga_gpu.rs`), then sampled as one
//! extra instanced quad.

use crate::color::Color;
use crate::bga_gpu::{GpuBgaFrame, GpuSprite, VideoPlanes};
use crate::draw::{BgaImage, CoverState, Draw, Viewport, TXT_LARGE};
use bytemuck::{Pod, Zeroable};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;
use winit::window::Window;

/// Resident font source: just the file bytes. `fontdue::Font::from_bytes`
/// eagerly expands every glyph outline in the font, so keeping a full CJK font
/// alive costs tens of MB. Parsed fonts live in a pool that survives frames;
/// rasterised glyph bitmaps also survive frames (one atlas slot per character;
/// both text sizes share that single bitmap). When the glyph half of the atlas
/// fills up, `draw` resets the
/// cache and replays the same frame's Draw list once from an empty cursor.
pub struct FontBytes {
    pub bytes: Vec<u8>,
}

const ATLAS_W: u32 = 2048;
const ATLAS_H: u32 = 3072;
const BGA_Y: u32 = 1024;
const BGA_MAX: u32 = 1024;
/// Full-size `Draw::Bga` / Eyecatch backdrop strip, below the four 512x512
/// `#BMPxx` layer quadrants (which end exactly at BGA_Y + 1024). They used to
/// share the left lower half of the atlas: a layer upload overwrote part of
/// the cached cover, and a subsequent song reusing the stable fallback Arc
/// hit `ensure_bga`'s ptr_eq cache and sampled the leftover layer pixels.
const COVER_Y: u32 = 2048;
/// BMS splits x 0..1024 / y 1024..2048 into four 512px layer quadrants; the
/// full-size cover lives in its own strip at COVER_Y..ATLAS_H, so the two can
/// be live in the same frame without overwriting each other. The right half
/// is a grid of 160px cover tiles.
const THUMB_X0: u32 = 1024;
const THUMB_Y0: u32 = BGA_Y;
const THUMB_TILE: u32 = 160;
const THUMB_COLS: u32 = 6;
// Matches `App::COVER_CACHE_MAX`: `thumbs` holds an Arc to each decoded image,
// so it too must be bounded or evicted covers would stay resident anyway.
const THUMB_SLOTS: u32 = 24;

/// Numeric-only counters read once per 0.5 s by the debug log. Deliberately
/// contains no song title, path, filename or user text: just frame timings,
/// instance counts and internal enum / dimension values, which are enough to
/// tell a pacer problem from a compose / upload / draw-call problem.
#[derive(Default, Clone, Copy)]
pub struct PerfCounters {
    pub compose_passes: u32,
    pub video_uploads: u32,
    pub quads: u32,
    pub video_w: u32,
    pub video_h: u32,
    pub video_format: u8,
    /// Wall time of `get_current_texture` -> `queue.present`, summed over the
    /// window. This is the one segment that can block on the swapchain even
    /// when nothing in the draw list changed.
    pub present_ms_sum: f64,
    pub present_ms_max: f64,
    /// Glyph-atlas-full replays of the Draw list in this window; the old
    /// multi-size replay stall was a suspected periodic frame drop.
    pub glyph_replays: u32,
    /// On-demand video texture rebuilds (a changed (w,h,format) key).
    pub video_tex_builds: u32,
    /// Current on-demand video texture w/h (0 when no video is loaded).
    pub video_tex_w: u32,
    pub video_tex_h: u32,
}
/// UV of the single opaque white atlas pixel, used by every solid-colour quad.
const WHITE_UV: [f32; 4] = {
    let u = 0.5 / ATLAS_W as f32;
    let v = 0.5 / ATLAS_H as f32;
    [u, v, u, v]
};

/// Choose a concrete present mode from the surface capabilities. Auto*
/// modes are deliberately absent: wgpu resolves them to whatever it likes,
/// so the main loop could not know whether present() paces the frame.
/// With vsync off pick Immediate / Mailbox explicitly so the GUI switch can
/// never silently land on Fifo. With vsync on prefer Mailbox, which still
/// presents on the refresh but leaves pacing to the event loop's gate.
fn choose_present_mode(caps: &[wgpu::PresentMode], vsync: bool) -> wgpu::PresentMode {
    use wgpu::PresentMode as P;
    // Auto* modes are deliberately absent -- wgpu resolves them to whatever
    // it likes, so the main loop could not know whether present() paces the
    // frame or not.
    //
    // Fifo is NOT used as the frame pacer even with vsync on. The old
    // 240 / 118 / 22.5 fps buckets were once blamed on its acquire/present
    // phase, but the debug log placed ~44 ms per play frame in the build
    // segment (Select-only layout work); they were NOT a Fifo phase problem.
    // Mailbox still presents on the display refresh (no tearing) but never
    // blocks acquire, so the event loop owns the cadence explicitly via
    // ControlFlow::WaitUntil (winit backs it with a high-resolution timer).
    // Fifo is only the fallback on backends that expose nothing else.
    let want: &[P] = if vsync {
        &[P::Mailbox, P::Fifo, P::FifoRelaxed]
    } else {
        &[P::Immediate, P::Mailbox, P::FifoRelaxed, P::Fifo]
    };
    for &m in want {
        if caps.contains(&m) {
            return m;
        }
    }
    P::Fifo // guaranteed by wgpu for any surface
}

const SHADER: &str = r#"
struct Uniforms { screen: vec2<f32>, };

@group(0) @binding(0) var<uniform> uni: Uniforms;
@group(0) @binding(1) var atlas: texture_2d<f32>;
@group(0) @binding(2) var atlas_sampler: sampler;

struct VertexIn {
    @location(0) rect: vec4<f32>,
    @location(1) uv: vec4<f32>,
    @location(2) color: vec4<f32>,
};

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32, input: VertexIn) -> VertexOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0)
    );
    let c = corners[vi];
    let px = input.rect.xy + c * input.rect.zw;
    let ndc = vec2<f32>(
        px.x / uni.screen.x * 2.0 - 1.0,
        1.0 - px.y / uni.screen.y * 2.0
    );
    var out: VertexOut;
    out.position = vec4<f32>(ndc, 0.0, 1.0);
    out.uv = mix(input.uv.xy, input.uv.zw, c);
    out.color = input.color;
    return out;
}

@fragment
fn fs_main(input: VertexOut) -> @location(0) vec4<f32> {
    let texel = textureSample(atlas, atlas_sampler, input.uv);
    return vec4<f32>(texel.rgb * input.color.rgb, texel.a * input.color.a);
}
"#;


/// Offscreen target for DJMAX / video BGA. The original draws its
/// 800x600 D3D canvas straight to the backbuffer; composing the same records
/// on the GPU (rather than pixel-by-pixel into a CPU tile) is what removes the
/// ~20-54 ms/frame scalar rasteriser and its fixed-resolution jaggies.
/// 4:3 like the logical canvas, so sx == sy == 1.28 for DJMAX records (a
/// square target stretched them vertically by 33%). 25% less area than 1024x1024
/// for the offscreen Clear/compose. The compose pass now runs only on a new
/// worker snapshot (60 Hz for DJMAX, any video's own 15/29.97 Hz cadence, or
/// a change in the set of displayed videos), not on every render frame.
const BGA_TARGET_W: u32 = 1024;
const BGA_TARGET_H: u32 = 768;
/// Logical D3D canvas from `0x4fbd3c` / `0x4fe3d8`.
const BGA_LOGICAL_W: f32 = 800.0;
const BGA_LOGICAL_H: f32 = 600.0;
/// Sanity ceiling for a decoder-reported frame size. Plane textures are now
/// created on demand at exactly w x h (Y) and w/2 x h/2 (chroma), so there is
/// no fixed texture to overrun; this only rejects corrupt/oversized headers.
/// Shared with `video.rs::open` so the two checks never drift apart.
pub const VIDEO_MAX_DIM: u32 = 8192;

const BGA_VS: &str = r#"
struct Uni { screen: vec2<f32>, };
@group(0) @binding(0) var<uniform> uni: Uni;

struct VIn {
    @location(0) pos: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
};
struct VOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
};
@vertex
fn vs(in: VIn) -> VOut {
    var o: VOut;
    o.position = vec4<f32>(
        in.pos.x / uni.screen.x * 2.0 - 1.0,
        1.0 - in.pos.y / uni.screen.y * 2.0, 0.0, 1.0);
    o.uv = in.uv;
    o.color = in.color;
    return o;
}
"#;

const BGA_TEX_SHADER: &str = r#"
@group(1) @binding(0) var tex0: texture_2d<f32>;
@group(1) @binding(1) var samp0: sampler;
struct VOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
};
@fragment
fn fs_tex(in: VOut) -> @location(0) vec4<f32> {
    return textureSample(tex0, samp0, in.uv) * in.color;
}
"#;

const BGA_YUV_SHADER: &str = r#"
@group(1) @binding(0) var ytex: texture_2d<f32>;
@group(1) @binding(1) var uvtex: texture_2d<f32>;
@group(1) @binding(2) var ysamp: sampler;
struct VOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
};
@fragment
fn fs_yuv(in: VOut) -> @location(0) vec4<f32> {
    // BT.601 limited-range YUV -> RGB, on the GPU. `uvtex` carries the
    // chroma in R/G (NV12 / I420 / YV12 / YUY2 are normalised to that layout
    // on upload); Rgb32 arrives as BGRA in a single Rgba8 texture instead.
    let y = textureSample(ytex, ysamp, in.uv).r;
    // Both textures are created on demand at their exact plane sizes: Y at
    // w x h, chroma at cw x ch (2x2 subsampling). The quad UV spans [0,1]
    // over the whole BGA target, so one normalised coordinate addresses both
    // planes correctly; no halving is needed (that was for the old fixed-size
    // textures where chroma occupied only their top-left corner).
    let uv = textureSample(uvtex, ysamp, in.uv).rg;
    let u = uv.r - 0.5;
    let v = uv.g - 0.5;
    let yy = 1.164 * (y - 0.0625);
    let r = yy + 1.596 * v;
    let g = yy - 0.392 * u - 0.813 * v;
    let b = yy + 2.017 * u;
    return vec4<f32>(clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
"#;

/// One vertex of a DJMAX / video quad: 32 bytes, triangle-list.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BgaVertex {
    pos: [f32; 2],
    uv: [f32; 2],
    color: [f32; 4],
}

#[derive(Default)]
struct BgaGroup {
    start: u32,
    count: u32,
    key: u64,
    bind_key: usize,
    sprite: bool,
}

/// Plane textures and bind group for one video definition id. Multiple videos
/// can be in display at once, so each keeps its own exact-size texture set and
/// its own last-uploaded-plane identity instead of a single global slot.
struct VideoTexSet {
    key: (u32, u32, u8),
    last: Option<Arc<VideoPlanes>>,
    yuv: bool,
    y: Option<wgpu::Texture>,
    uv: Option<wgpu::Texture>,
    rgb: Option<wgpu::Texture>,
    yuv_bind: Option<wgpu::BindGroup>,
    rgb_bind: Option<wgpu::BindGroup>,
}

#[derive(Default)]
struct BgaPassPlan {
    cover: Option<(u32, u32)>,
    /// (vertex start, vertex count, video definition id), in BGA layer order.
    videos: Vec<(u32, u32, u32)>,
    groups: Vec<BgaGroup>,
}

/// Six vertices for a full-target quad, in the same order as the main
/// pipeline's TRIANGLE_LIST (0,0),(1,0),(0,1),(0,1),(1,0),(1,1).
/// One video plane texture, sized to exactly the stream's plane extent.
fn video_plane_tex(
    device: &wgpu::Device,
    label: &'static str,
    w: u32,
    h: u32,
    format: wgpu::TextureFormat,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: Some(wgpu::TextureViewDimension::D2),
    })
}

fn bga_full_quad(uv: [f32; 4], color: [f32; 4]) -> [BgaVertex; 6] {
    let (w, h) = (BGA_TARGET_W as f32, BGA_TARGET_H as f32);
    let mk = |x: f32, y: f32, u: f32, v: f32| BgaVertex { pos: [x, y], uv: [u, v], color };
    [
        mk(0.0, 0.0, uv[0], uv[1]), mk(w, 0.0, uv[2], uv[1]), mk(0.0, h, uv[0], uv[3]),
        mk(0.0, h, uv[0], uv[3]), mk(w, 0.0, uv[2], uv[1]), mk(w, h, uv[2], uv[3]),
    ]
}

fn bga_vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<BgaVertex>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &[
            wgpu::VertexAttribute { offset: 0, shader_location: 0, format: wgpu::VertexFormat::Float32x2 },
            wgpu::VertexAttribute { offset: 8, shader_location: 1, format: wgpu::VertexFormat::Float32x2 },
            wgpu::VertexAttribute { offset: 16, shader_location: 2, format: wgpu::VertexFormat::Float32x4 },
        ],
    }
}

/// D3DBLEND -> wgpu::BlendFactor. The original installs the keyframe's
/// +0x70 / +0x74 words with SetRenderState(0x13/0x14); letting the fixed
/// function blender do `out = src*fs + dst*fd` is exactly equivalent, and
/// removes the per-channel factor evaluation from the CPU hot loop.
fn blend_factor(v: u32) -> wgpu::BlendFactor {
    use wgpu::BlendFactor as F;
    match v {
        1 => F::Zero,
        2 => F::One,
        3 => F::Src,
        4 => F::OneMinusSrc,
        5 => F::SrcAlpha,
        6 => F::OneMinusSrcAlpha,
        7 => F::DstAlpha,
        8 => F::OneMinusDstAlpha,
        9 => F::Dst,
        10 => F::OneMinusDst,
        11 => F::SrcAlphaSaturated,
        // BOTHSRCALPHA / BOTHINVSRCALPHA override both factors (d3d8 legacy).
        12 => F::SrcAlpha,
        13 => F::OneMinusSrcAlpha,
        _ => F::One,
    }
}

fn blend_pair(b: crate::bga_gpu::GpuBlend) -> (u32, u32) {
    match b.src {
        12 => (5, 6),
        13 => (6, 5),
        _ => (b.src, b.dest),
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Quad {
    rect: [f32; 4],
    uv: [f32; 4],
    color: [f32; 4],
}

#[derive(Clone, Copy)]
/// Parsed `fontdue::Font`s are kept for the lifetime of the renderer. They
/// expand every outline in a CJK face, so both parsing and dropping them are
/// multi-megabyte jobs; a timed idle eviction showed up as periodic frame drops
/// during long O2Jam songs even though audio playback was unaffected.
/// One glyph bitmap per character, rasterised once at `TXT_LARGE` in physical
/// pixels (`TXT_LARGE * scale`). `TXT_SMALL` draws the same UVs with logically
/// scaled metrics, so the cache key is just `char`: no per-size bitmaps, no
/// 4px quantisation, and no multi-size replay stall when the atlas fills.
struct Glyph {
    uv: [f32; 4],
    w: f32,
    h: f32,
    xmin: f32,
    ymin: f32,
    advance: f32,
}

fn scale_glyph(g: Glyph, k: f32) -> Glyph {
    Glyph {
        uv: g.uv,
        w: g.w * k,
        h: g.h * k,
        xmin: g.xmin * k,
        ymin: g.ymin * k,
        advance: g.advance * k,
    }
}

pub struct Gfx {
    /// System scale factor captured once at startup. Quads, hit regions and
    /// the uniform are in logical units; glyph bitmaps are physical.
    scale: f32,
    /// Physical rasterisation size of the single glyph set.
    glyph_px: u16,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    /// Present modes actually exposed by the surface, so runtime vsync
    /// toggles can pick a concrete no-vsync mode instead of an Auto fallback.
    present_modes: Vec<wgpu::PresentMode>,
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    uniform_buf: wgpu::Buffer,
    atlas: wgpu::Texture,
    instance_buf: wgpu::Buffer,
    instance_cap: usize,
    quads: Vec<Quad>,
    glyphs: HashMap<char, Glyph>,
    /// Parsed `fontdue::Font`s, indexed like the font chain. Font outlines are
    /// expensive to expand (tens of MB for a CJK face), so the pool is kept
    /// for the renderer's lifetime and survives glyph-cache resets.
    font_pool: Vec<Option<fontdue::Font>>,
    /// Glyphs that no font covers. Without this, every frame would retry the
    /// expensive cold path for the same char. Only "no font has this glyph"
    /// lands here; atlas exhaustion is tracked separately (`glyph_full`) and
    /// never blacklists a character.
    glyph_misses: HashSet<char>,
    /// Glyph half of the atlas ran out mid-frame: skip the rest of this frame's
    /// cold rasterisations and trigger one replay of the Draw list. Cleared at
    /// the start of every draw and by `reset_glyph_cache`.
    glyph_full: bool,
    /// Cold glyph pixels of the current frame: (atlas x, y, w, h, RGBA).
    /// A batch always starts on a fresh atlas row, so its bounding box never
    /// covers a glyph uploaded by an earlier frame; the whole box can be
    /// written with one `write_texture` instead of one per character.
    pending: Vec<(u32, u32, u32, u32, Vec<u8>)>,
    batch_active: bool,
    cursor_x: u32,
    cursor_y: u32,
    row_h: u32,
    /// Last uploaded full-size cover (pointer-compared) and its rect in the
    /// dedicated COVER_Y strip, disjoint from the layer quadrants.
    bga: Option<(Arc<BgaImage>, (u32, u32, u32, u32))>,
    /// BMS BGA layers: one fixed 512x512 quadrant of the left lower atlas
    /// half each, so up to four different images coexist in one frame.
    /// Ends at COVER_Y; keep the two regions disjoint.
    bga_layers: [Option<(Arc<BgaImage>, (u32, u32, u32, u32))>; 4],
    /// 512x512 resampled copies of BMS `#BMPxx` frames, keyed by the source
    /// image's pointer. Holding the source Arc keeps the key from being
    /// recycled. A layer switch (e.g. an A/B alternating animation) used to
    /// re-run a Triangle resize on the render thread every single time; this
    /// cache leaves only the texture upload on the hot path.
    bga_scaled: HashMap<usize, (Arc<BgaImage>, Arc<BgaImage>)>,
    /// Song-list covers: pointer -> (uv rect, scaled w, scaled h).
    thumbs: HashMap<usize, (Arc<BgaImage>, [f32; 4], u32, u32)>,
    thumb_next: u32,
    /// GPU BGA: offscreen target plus the pipelines / caches used to fill it.
    /// Some handles are only read while `new` builds bind groups and
    /// pipelines (or while `ensure_video_textures` builds the on-demand
    /// planes); they stay here so the underlying GPU resources outlive
    /// those objects instead of being dropped at the end of `new`.
    #[allow(dead_code)]
    bga_uniform_buf: wgpu::Buffer,
    bga_uni_bind: wgpu::BindGroup,
    #[allow(dead_code)]
    bga_uni_layout: wgpu::BindGroupLayout,
    bga_tex_layout: wgpu::BindGroupLayout,
    bga_yuv_layout: wgpu::BindGroupLayout,
    bga_vs: wgpu::ShaderModule,
    bga_tex_fs: wgpu::ShaderModule,
    #[allow(dead_code)]
    bga_yuv_fs: wgpu::ShaderModule,
    bga_tex_pipe_layout: wgpu::PipelineLayout,
    #[allow(dead_code)]
    bga_yuv_pipe_layout: wgpu::PipelineLayout,
    bga_copy_pipeline: wgpu::RenderPipeline,
    bga_yuv_pipeline: wgpu::RenderPipeline,
    /// One pipeline per (SRCBLEND, DESTBLEND) pair, created on first use.
    bga_pipelines: HashMap<u64, wgpu::RenderPipeline>,
    #[allow(dead_code)]
    bga_target: wgpu::Texture,
    bga_target_view: wgpu::TextureView,
    /// Uses the main quad bind layout so the main pass can sample the target
    /// with the existing pipeline (uniforms, texture, sampler).
    bga_target_bind: wgpu::BindGroup,
    bga_clamp_sampler: wgpu::Sampler,
    bga_repeat_sampler: wgpu::Sampler,
    bga_vbuf: wgpu::Buffer,
    bga_vbuf_cap: usize,
    /// One instanced Quad sampling the whole BGA target as the backdrop.
    bga_quad_buf: wgpu::Buffer,
    /// Decoded DJMAX sprite textures, keyed by the source bytes' pointer.
    /// Key is the source byte buffer's pointer. Keeping that Arc alive is
    /// what makes the key unique: on a restart the new player decodes fresh
    /// buffers, and an allocator could hand back the exact address of a
    /// released old one -- reusing this long-lived cache would then bind the
    /// old texture to a different sprite (the "wrong texture on restart" bug).
    bga_sprites: HashMap<usize, (Arc<Vec<u8>>, wgpu::Texture, wgpu::BindGroup)>,
    /// Per-video-definition plane textures, created on demand at exactly the
    /// stream's size. Keyed by the `#BMPxx` id (or `VIDEOFILE_ID`) so several
    /// videos can be uploaded and drawn in one compose pass. Each set holds
    /// the handles (rather than a bare address) so a bind group stays valid
    /// across a restart, plus the last-uploaded `VideoPlanes` identity: the
    /// worker reuses that Arc until its reader decodes a new frame, which is
    /// what keeps `write_texture` at the video's cadence rather than 240 Hz.
    video_textures: HashMap<u32, VideoTexSet>,
    /// Atlas view / white texel / imageless records bind groups (tex layout).
    bga_atlas_bind: wgpu::BindGroup,
    bga_white_bind: wgpu::BindGroup,
    /// Identity of the snapshot last composed into `bga_target`. The worker
    /// publishes at 60 Hz (DJMAX), on any video's decoded frame (their own
    /// 29.97/15 fps cadences), or when the set of displayed videos changes;
    /// while the render loop can run at 240 Hz, a compose pass on every render
    /// frame re-Cleared and re-sampled the whole 1024x768 target for identical
    /// content. Holding the Arc keeps the address unique across a restart so an
    /// allocator reuse cannot suppress a genuine new frame.
    last_bga_snapshot: Option<Arc<GpuBgaFrame>>,
    /// Alpha of Draw::BgaGpu in the current frame.
    bga_gpu_alpha: Option<f32>,
    /// Reset by the event loop's debug window; always cheap to update.
    perf: PerfCounters,
    /// Frame counter driving the hover-scroll of clipped song-list lines.
    phase: u32,
    /// True when this frame actually contains a moving line. `draw` returns it
    /// so the event loop can keep requesting frames only while animating.
    animating: bool,
}

impl Gfx {
    pub fn new(window: &Window) -> Result<Self, String> {
        let scale = (window.scale_factor() as f32).max(1.0);
        // Let wgpu pick among the compiled-in backends. The D3D12 backend
        // keeps large shader-visible descriptor heaps and gpu-allocator upload
        // heaps alive for the whole run; on machines with a Vulkan driver the
        // default gather order selects it instead.
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        // wgpu 31 uses raw-window-handle 0.6 safe handles. The unsafe raw-handle
        // path keeps `Gfx` free of a lifetime parameter: the returned
        // `Surface<'static>` owns no window handle, so the caller must keep the
        // window alive until `Gfx` is dropped. `State` declares `gfx` before
        // `window`, which makes the surface drop first.
        let raw_display = winit::raw_window_handle::HasDisplayHandle::display_handle(window)
            .ok()
            .map(|h| h.as_raw());
        let raw_window = winit::raw_window_handle::HasWindowHandle::window_handle(window)
            .ok()
            .map(|h| h.as_raw())
            .ok_or_else(|| "no window handle".to_string())?;
        let surface = unsafe {
            instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: raw_display,
                raw_window_handle: raw_window,
            })
        }
        .map_err(|e| format!("create_surface failed: {e:?}"))?;

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .or_else(|_| {
            // Virtual machines / RDP sessions often expose no hardware adapter
            // but do provide a software one (WARP / lavapipe).
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: Some(&surface),
                force_fallback_adapter: true,
                apply_limit_buckets: false,
            }))
        })
        .map_err(|e| format!("no compatible GPU adapter: {e:?}"))?;

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: None,
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            ..Default::default()
        }))
        .map_err(|e| format!("request_device failed: {e:?}"))?;

        let caps = surface.get_capabilities(&adapter);
        // Palette values are authored as sRGB byte values (see skin.ini). An
        // *Srgb swap-chain format makes the GPU treat shader output as linear
        // light and applies a second linear->sRGB encode, visibly brightening
        // every colour (#353B4D showed up as #7E8495). Prefer the Unorm
        // counterpart; Bgra8Unorm is guaranteed by wgpu for any surface.
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.has_srgb_suffix())
            .or_else(|| caps.formats.first().copied())
            .ok_or_else(|| "surface exposes no texture format".to_string())?;
        let size = window.inner_size();
        let present_modes = caps.present_modes.clone();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: choose_present_mode(&present_modes, true),
            alpha_mode: caps.alpha_modes.first().copied().unwrap_or(wgpu::CompositeAlphaMode::Opaque),
            color_space: wgpu::SurfaceColorSpace::Auto,
            desired_maximum_frame_latency: 2,
            view_formats: vec![],
        };
        surface.configure(&device, &config);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("o2mania quad shader"),
            source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(SHADER)),
        });

        let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        multisampled: false,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("screen uniforms"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let atlas = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("atlas"),
            size: wgpu::Extent3d {
                width: ATLAS_W,
                height: ATLAS_H,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            // wgpu 31 needs an explicit binding view dimension on GLES/WebGL
            // devices without ARBITRARY_BINDING_VIEW_DIMENSIONS. The atlas and
            // its bind-group entry are both plain 2D, so D2 is exact.
            texture_binding_view_dimension: Some(wgpu::TextureViewDimension::D2),
        });
        let atlas_view = atlas.create_view(&wgpu::TextureViewDescriptor::default());
        let clear = vec![0u8; (ATLAS_W * ATLAS_H * 4) as usize];
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &atlas,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &clear,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ATLAS_W * 4),
                rows_per_image: Some(ATLAS_H),
            },
            wgpu::Extent3d {
                width: ATLAS_W,
                height: ATLAS_H,
                depth_or_array_layers: 1,
            },
        );
        // Texel (0,0) is the solid-colour source.
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &atlas,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &[255u8, 255, 255, 255],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4),
                rows_per_image: Some(1),
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &bind_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&atlas_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bind_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("quad pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Quad>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &[
                        wgpu::VertexAttribute {
                            offset: 0,
                            shader_location: 0,
                            format: wgpu::VertexFormat::Float32x4,
                        },
                        wgpu::VertexAttribute {
                            offset: 16,
                            shader_location: 1,
                            format: wgpu::VertexFormat::Float32x4,
                        },
                        wgpu::VertexAttribute {
                            offset: 32,
                            shader_location: 2,
                            format: wgpu::VertexFormat::Float32x4,
                        },
                    ],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let instance_cap = 4096usize;
        let instance_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("quad instances"),
            size: (instance_cap * std::mem::size_of::<Quad>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // ---- GPU BGA resources -------------------------------------------
        let bga_uni_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let tex_entry = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                multisampled: false,
                view_dimension: wgpu::TextureViewDimension::D2,
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
            },
            count: None,
        };
        let samp_entry = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let bga_tex_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None, entries: &[tex_entry(0), samp_entry(1)],
        });
        let bga_yuv_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None, entries: &[tex_entry(0), tex_entry(1), samp_entry(2)],
        });
        let bga_tex_pipe_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bga_uni_layout), Some(&bga_tex_layout)],
            immediate_size: 0,
        });
        let bga_yuv_pipe_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bga_uni_layout), Some(&bga_yuv_layout)],
            immediate_size: 0,
        });
        let bga_vs = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("bga vertex"), source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(BGA_VS)),
        });
        let bga_tex_fs = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("bga texture"), source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(BGA_TEX_SHADER)),
        });
        let bga_yuv_fs = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("bga yuv"), source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(BGA_YUV_SHADER)),
        });
        // The original's backbuffer is opaque (the (2,1) ONE/ZERO base
        // write leaves alpha at 1). Keep the offscreen target's alpha at its
        // Clear value of 1 too: writing the D3D8 blend result into it would
        // let (5,6)/(9,8) pairs darken alpha and make the main pass's BGA
        // quad semi-transparent, changing the whole picture. The main pass
        // controls the layer's opacity through Draw::BgaGpu { alpha }.
        let rgb_only = wgpu::ColorWrites::RED | wgpu::ColorWrites::GREEN | wgpu::ColorWrites::BLUE;
        let bga_state = |blend: Option<wgpu::BlendState>| wgpu::ColorTargetState {
            format: wgpu::TextureFormat::Rgba8Unorm,
            blend,
            write_mask: rgb_only,
        };
        let bga_copy_pipeline = {
            let targets = [Some(bga_state(None))];
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("bga copy"), layout: Some(&bga_tex_pipe_layout),
                vertex: wgpu::VertexState {
                    module: &bga_vs,
                    entry_point: Some("vs"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[Some(bga_vertex_layout())],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &bga_tex_fs,
                    entry_point: Some("fs_tex"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &targets,
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None, multisample: wgpu::MultisampleState::default(),
                multiview_mask: None, cache: None,
            })
        };
        let yuv_targets = [Some(bga_state(None))];
        let bga_yuv_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("bga yuv"), layout: Some(&bga_yuv_pipe_layout),
            vertex: wgpu::VertexState {
                module: &bga_vs,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(bga_vertex_layout())],
            },
            fragment: Some(wgpu::FragmentState {
                module: &bga_yuv_fs,
                entry_point: Some("fs_yuv"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &yuv_targets,
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None, multisample: wgpu::MultisampleState::default(),
            multiview_mask: None, cache: None,
        });
        let bga_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bga uniforms"), size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&bga_uniform_buf, 0,
            bytemuck::cast_slice(&[BGA_TARGET_W as f32, BGA_TARGET_H as f32, 0.0f32, 0.0f32]));
        let bga_uni_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None, layout: &bga_uni_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: bga_uniform_buf.as_entire_binding() }],
        });
        let bga_target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("bga target"),
            size: wgpu::Extent3d { width: BGA_TARGET_W, height: BGA_TARGET_H, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: Some(wgpu::TextureViewDimension::D2),
        });
        let bga_target_view = bga_target.create_view(&wgpu::TextureViewDescriptor::default());
        let bga_clamp_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let bga_repeat_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            ..Default::default()
        });
        // Main-pass bind group: same layout as the quad pipeline, so one
        // set_bind_group(0, ..) switch draws the BGA target as the backdrop.
        let bga_target_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None, layout: &bind_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&bga_target_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&bga_clamp_sampler) },
            ],
        });
        let bga_vbuf_cap = 6usize * 512;
        let bga_vbuf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bga vertices"), size: (bga_vbuf_cap * std::mem::size_of::<BgaVertex>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bga_quad_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bga backdrop quad"), size: std::mem::size_of::<Quad>() as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let tex_bind = |view: &wgpu::TextureView, samp: &wgpu::Sampler| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None, layout: &bga_tex_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(samp) },
                ],
            })
        };
        let bga_atlas_bind = tex_bind(&atlas_view, &bga_clamp_sampler);
        let white = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("bga white"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: Some(wgpu::TextureViewDimension::D2),
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &white, mip_level: 0,
                origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &[255u8, 255, 255, 255],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        let bga_white_bind = tex_bind(
            &white.create_view(&wgpu::TextureViewDescriptor::default()), &bga_repeat_sampler);

        let gfx = Gfx {
            scale,
            glyph_px: (TXT_LARGE * scale).round().max(6.0) as u16,
            surface,
            device,
            queue,
            config,
            present_modes,
            pipeline,
            bind_group,
            uniform_buf,
            atlas,
            instance_buf,
            instance_cap,
            quads: Vec::with_capacity(instance_cap),
            glyphs: HashMap::new(),
            font_pool: Vec::new(),
            glyph_misses: HashSet::new(),
            glyph_full: false,
            pending: Vec::new(),
            batch_active: false,
            cursor_x: 2,
            cursor_y: 2,
            row_h: 0,
            bga: None,
            bga_layers: [None, None, None, None],
            bga_scaled: HashMap::new(),
            thumbs: HashMap::new(),
            thumb_next: 0,
            bga_uniform_buf,
            bga_uni_bind,
            bga_uni_layout,
            bga_tex_layout,
            bga_yuv_layout,
            bga_vs,
            bga_tex_fs,
            bga_yuv_fs,
            bga_tex_pipe_layout,
            bga_yuv_pipe_layout,
            bga_copy_pipeline,
            bga_yuv_pipeline,
            bga_pipelines: HashMap::new(),
            bga_target,
            bga_target_view,
            bga_target_bind,
            bga_clamp_sampler,
            bga_repeat_sampler,
            bga_vbuf,
            bga_vbuf_cap,
            bga_quad_buf,
            bga_sprites: HashMap::new(),
            video_textures: HashMap::new(),
            bga_atlas_bind,
            bga_white_bind,
            last_bga_snapshot: None,
            bga_gpu_alpha: None,
            perf: PerfCounters::default(),
            phase: 0,
            animating: false,
        };
        gfx.write_uniforms(size.width.max(1) as f32 / scale, size.height.max(1) as f32 / scale);
        Ok(gfx)
    }

    fn write_uniforms(&self, w: f32, h: f32) {
        self.queue.write_buffer(
            &self.uniform_buf,
            0,
            bytemuck::cast_slice(&[w, h, 0.0f32, 0.0f32]),
        );
    }

    /// Drain the counters for one debug-log window.
    pub fn take_perf(&mut self) -> PerfCounters {
        std::mem::take(&mut self.perf)
    }

    /// Pick the best concrete mode the surface actually reports. AutoNoVsync
    /// can fall back to Fifo, which made the switch appear to do nothing on
    /// backends that expose Immediate or Mailbox.
    pub fn set_vsync(&mut self, on: bool) {
        let mode = choose_present_mode(&self.present_modes, on);
        if self.config.present_mode != mode {
            self.config.present_mode = mode;
            self.surface.configure(&self.device, &self.config);
        }
    }

    /// Numeric id of the concrete present mode actually configured, for the
    /// debug log. `paced` only distinguishes Fifo-like from everything else;
    /// this distinguishes the Mailbox path from the Immediate and Fifo paths.
    pub fn present_mode_code(&self) -> u8 {
        match self.config.present_mode {
            wgpu::PresentMode::Fifo => 0,
            wgpu::PresentMode::FifoRelaxed => 1,
            wgpu::PresentMode::Mailbox => 2,
            wgpu::PresentMode::Immediate => 3,
            _ => 4,
        }
    }

    /// Whether `present()` blocks until the next display refresh. The event
    /// loop uses this to avoid adding a software gate on top of it. Mailbox
    /// presents on the refresh but does not block acquire, so it is not paced;
    /// only the Fifo fallbacks are.
    pub fn refresh_paced(&self) -> bool {
        matches!(
            self.config.present_mode,
            wgpu::PresentMode::Fifo | wgpu::PresentMode::FifoRelaxed
        )
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        let (w, h) = (w.max(1), h.max(1));
        self.config.width = w;
        self.config.height = h;
        self.surface.configure(&self.device, &self.config);
        self.write_uniforms(w as f32 / self.scale, h as f32 / self.scale);
    }

    fn write_region(&self, x: u32, y: u32, w: u32, h: u32, rgba: &[u8]) {
        if w == 0 || h == 0 || x + w > ATLAS_W || y + h > ATLAS_H {
            return;
        }
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.atlas,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
    }

    fn alloc(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if w == 0 || h == 0 {
            return None;
        }
        // First cold glyph of a frame starts a fresh row. Everything written
        // by this frame then lies in one contiguous band of atlas rows that no
        // earlier frame touched, so the batch can be uploaded as one rectangle
        // without erasing cached glyphs.
        if !self.batch_active {
            if self.cursor_x > 2 || self.row_h > 0 {
                self.cursor_x = 2;
                self.cursor_y += self.row_h + 2;
                self.row_h = 0;
            }
            self.batch_active = true;
        }
        if self.cursor_x + w + 2 > ATLAS_W {
            self.cursor_x = 2;
            self.cursor_y += self.row_h + 2;
            self.row_h = 0;
        }
        if self.cursor_y + h + 2 > BGA_Y {
            return None; // glyph area full; drop this character
        }
        let pos = (self.cursor_x, self.cursor_y);
        self.cursor_x += w + 2;
        self.row_h = self.row_h.max(h);
        Some(pos)
    }

    /// Drop the atlas glyph cache and start packing again from the top-left.
    /// `font_pool` (parsed outlines) and `glyph_misses` (real no-coverage
    /// characters) are deliberately kept: neither is a rasterised bitmap.
    fn reset_glyph_cache(&mut self) {
        self.glyphs.clear();
        self.cursor_x = 2;
        self.cursor_y = 2;
        self.row_h = 0;
        self.glyph_full = false;
        self.pending.clear();
        self.batch_active = false;
    }

    /// Blit this frame's cold glyphs into one RGBA band and upload it once.
    fn flush_glyph_batch(&mut self) {
        self.batch_active = false;
        if self.pending.is_empty() {
            return;
        }
        let y0 = self.pending.iter().map(|p| p.1).min().unwrap_or(0);
        let y1 = self.pending.iter().map(|p| p.1 + p.3).max().unwrap_or(0);
        let x1 = self.pending.iter().map(|p| p.0 + p.2).max().unwrap_or(0);
        let (w, h) = (x1, y1 - y0);
        if w == 0 || h == 0 {
            self.pending.clear();
            return;
        }
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for (x, y, gw, gh, rgba) in self.pending.drain(..) {
            for row in 0..gh {
                let dst = (((y - y0 + row) * w + x) * 4) as usize;
                let src = (row * gw * 4) as usize;
                let n = (gw * 4) as usize;
                pixels[dst..dst + n].copy_from_slice(&rgba[src..src + n]);
            }
        }
        self.write_region(0, y0, w, h, &pixels);
    }

    fn ensure_glyph(&mut self, fonts: &[FontBytes], ch: char) -> Option<Glyph> {
        let key = ch;
        let px = self.glyph_px;
        if let Some(g) = self.glyphs.get(&key) {
            return Some(*g);
        }
        // Atlas exhaustion is temporary: stop issuing cold calls for the rest
        // of this frame, but do not blacklist the character permanently.
        if self.glyph_misses.contains(&key) || self.glyph_full {
            return None;
        }
        // Take the pool out of `self` so the rest of the renderer (glyph cache,
        // atlas cursor, queue) can be borrowed freely below.
        let mut pool = std::mem::take(&mut self.font_pool);
        let out = self.rasterize_glyph(fonts, ch, px, &mut pool);
        self.font_pool = pool;
        if out.is_none() && !self.glyph_full {
            self.glyph_misses.insert(key);
        }
        out
    }

    /// Cold path: pick the first font that really has the glyph, parse that
    /// font once (reused on later frames), rasterise, and cache the result.
    fn rasterize_glyph(
        &mut self,
        fonts: &[FontBytes],
        ch: char,
        px: u16,
        pool: &mut Vec<Option<fontdue::Font>>,
    ) -> Option<Glyph> {
        if pool.len() != fonts.len() {
            pool.clear();
            pool.resize_with(fonts.len(), || None);
        }
        // A missing glyph must not be rasterised as .notdef and cached as a
        // box: `glyph_index` gives the real glyph id (0 = .notdef), which is
        // stricter than a bare cmap lookup. This is what makes mixed Han /
        // Kana / Hangul / symbol titles render correctly.
        let idx = fonts.iter().position(|fb| {
            ttf_parser::Face::parse(&fb.bytes, 0)
                .ok()
                .and_then(|face| face.glyph_index(ch))
                .map_or(false, |gid| gid.0 != 0)
        })?;
        if pool[idx].is_none() {
            let settings = fontdue::FontSettings {
                collection_index: 0,
                scale: 40.0,
                load_substitutions: false,
            };
            if let Ok(f) = fontdue::Font::from_bytes(fonts[idx].bytes.as_slice(), settings) {
                pool[idx] = Some(f);
            }
        }
        let font = pool[idx].as_ref()?;
        let (metrics, coverage) = font.rasterize(ch, px as f32);
        let (w, h) = (metrics.width as u32, metrics.height as u32);
        if w == 0 || h == 0 {
            // Whitespace: nothing to upload, but the advance still matters.
            let g = Glyph {
                uv: WHITE_UV,
                w: 0.0,
                h: 0.0,
                xmin: 0.0,
                ymin: 0.0,
                advance: metrics.advance_width / self.scale,
            };
            self.glyphs.insert(ch, g);
            return Some(g);
        }
        let (x, y) = match self.alloc(w, h) {
            Some(v) => v,
            None => {
                self.glyph_full = true;
                return None;
            }
        };
        // White RGB + coverage in alpha: one shader path handles text and solids.
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for &a in &coverage {
            rgba.extend_from_slice(&[255, 255, 255, a]);
        }
        self.pending.push((x, y, w, h, rgba));
        let g = Glyph {
            uv: [
                (x as f32 + 0.5) / ATLAS_W as f32,
                (y as f32 + 0.5) / ATLAS_H as f32,
                (x as f32 + w as f32 - 0.5) / ATLAS_W as f32,
                (y as f32 + h as f32 - 0.5) / ATLAS_H as f32,
            ],
            w: w as f32 / self.scale,
            h: h as f32 / self.scale,
            xmin: metrics.xmin as f32 / self.scale,
            ymin: metrics.ymin as f32 / self.scale,
            advance: metrics.advance_width / self.scale,
        };
        self.glyphs.insert(ch, g);
        Some(g)
    }

    fn ensure_bga(&mut self, img: &Arc<BgaImage>) -> Option<(u32, u32, u32, u32)> {
        if let Some((cached, rect)) = &self.bga {
            if Arc::ptr_eq(cached, img) {
                return Some(*rect);
            }
        }
        let src = image::RgbaImage::from_raw(img.w, img.h, img.rgba.clone())
            .unwrap_or_else(|| image::RgbaImage::new(1, 1));
        let scaled = image::DynamicImage::ImageRgba8(src)
            .resize(BGA_MAX, BGA_MAX, image::imageops::FilterType::Triangle)
            .to_rgba8();
        let (w, h) = (scaled.width(), scaled.height());
        self.write_region(0, COVER_Y, w, h, &scaled.into_raw());
        let rect = (0, COVER_Y, w, h);
        self.bga = Some((Arc::clone(img), rect));
        Some(rect)
    }

    /// Upload one BGA layer image into its fixed 512x512 quadrant of the
    /// left lower atlas half. Pointer-compared like `ensure_bga`.
    fn ensure_bga_layer(&mut self, img: &Arc<BgaImage>, layer: usize) -> Option<(u32, u32, u32, u32)> {
        if layer >= 4 {
            return None;
        }
        if let Some((cached, rect)) = &self.bga_layers[layer] {
            if Arc::ptr_eq(cached, img) {
                return Some(*rect);
            }
        }
        const TILE: u32 = 512;
        let x = (layer as u32 % 2) * TILE;
        let y = BGA_Y + (layer as u32 / 2) * TILE;
        // A #BMPxx layer image already at TILE x TILE needs one straight
        // upload: no RGBA clone and no Triangle resize on the render thread.
        // (Video BGA planes never reach this path; they go to fs_yuv.)
        if img.w == TILE && img.h == TILE && img.rgba.len() >= (TILE * TILE * 4) as usize {
            self.write_region(x, y, TILE, TILE, &img.rgba);
            let rect = (x, y, TILE, TILE);
            self.bga_layers[layer] = Some((Arc::clone(img), rect));
            return Some(rect);
        }
        // Reuse the resampled copy if this exact source became active before;
        // otherwise do the (expensive) Triangle resize once and cache it.
        let key = Arc::as_ptr(img) as usize;
        let cached = self
            .bga_scaled
            .get(&key)
            .filter(|(src, _)| Arc::ptr_eq(src, img))
            .map(|(_, out)| Arc::clone(out));
        let scaled = match cached {
            Some(out) => out,
            None => {
                // Bound the cache like the song-list thumbs: a full clear is
                // cheaper than per-entry LRU bookkeeping on the render thread.
                const SCALED_MAX: usize = 32;
                if self.bga_scaled.len() >= SCALED_MAX {
                    self.bga_scaled.clear();
                }
                let src = image::RgbaImage::from_raw(img.w, img.h, img.rgba.clone())
                    .unwrap_or_else(|| image::RgbaImage::new(1, 1));
                let s = image::DynamicImage::ImageRgba8(src)
                    .resize(TILE, TILE, image::imageops::FilterType::Triangle)
                    .to_rgba8();
                let (w, h) = (s.width(), s.height());
                let out = Arc::new(BgaImage { w, h, rgba: s.into_raw() });
                self.bga_scaled.insert(key, (Arc::clone(img), Arc::clone(&out)));
                out
            }
        };
        self.write_region(x, y, scaled.w, scaled.h, &scaled.rgba);
        let rect = (x, y, scaled.w, scaled.h);
        self.bga_layers[layer] = Some((Arc::clone(img), rect));
        Some(rect)
    }

    /// Upload a song cover into one 160px tile of the right-hand atlas half.
    /// Covers are small and few (only visible rows), so a round-robin cache
    /// with a full reset on wrap is enough -- no LRU bookkeeping.
    fn ensure_thumb(&mut self, img: &Arc<BgaImage>) -> Option<([f32; 4], u32, u32)> {
        let key = Arc::as_ptr(img) as usize;
        if let Some((cached, uv, w, h)) = self.thumbs.get(&key) {
            if Arc::ptr_eq(cached, img) {
                return Some((*uv, *w, *h));
            }
        }
        if self.thumb_next >= THUMB_SLOTS {
            self.thumbs.clear();
            self.thumb_next = 0;
        }
        let slot = self.thumb_next;
        self.thumb_next += 1;
        let tx = THUMB_X0 + (slot % THUMB_COLS) * THUMB_TILE;
        let ty = THUMB_Y0 + (slot / THUMB_COLS) * THUMB_TILE;
        let src = image::RgbaImage::from_raw(img.w, img.h, img.rgba.clone())
            .unwrap_or_else(|| image::RgbaImage::new(1, 1));
        let scaled = image::DynamicImage::ImageRgba8(src)
            .resize(THUMB_TILE, THUMB_TILE, image::imageops::FilterType::Triangle)
            .to_rgba8();
        let (w, h) = (scaled.width(), scaled.height());
        self.write_region(tx, ty, w, h, &scaled.into_raw());
        let uv = [
            (tx as f32 + 0.5) / ATLAS_W as f32,
            (ty as f32 + 0.5) / ATLAS_H as f32,
            (tx as f32 + w as f32 - 0.5) / ATLAS_W as f32,
            (ty as f32 + h as f32 - 0.5) / ATLAS_H as f32,
        ];
        self.thumbs.insert(key, (Arc::clone(img), uv, w, h));
        Some((uv, w, h))
    }

    /// Centre-crop the cover to the window's aspect ratio, in atlas UV space.
    fn bga_uv(rect: (u32, u32, u32, u32), vp: Viewport) -> [f32; 4] {
        let (x, y, w, h) = rect;
        if w == 0 || h == 0 || vp.h <= 0.0 {
            return WHITE_UV;
        }
        let target = vp.w / vp.h;
        let source = w as f32 / h as f32;
        let (sx, sy, sw, sh) = if source > target {
            let nw = h as f32 * target;
            ((w as f32 - nw) * 0.5, 0.0, nw, h as f32)
        } else {
            let nh = w as f32 / target;
            (0.0, (h as f32 - nh) * 0.5, w as f32, nh)
        };
        [
            (x as f32 + sx + 0.5) / ATLAS_W as f32,
            (y as f32 + sy + 0.5) / ATLAS_H as f32,
            (x as f32 + sx + sw - 0.5) / ATLAS_W as f32,
            (y as f32 + sy + sh - 0.5) / ATLAS_H as f32,
        ]
    }

    /// UVs covering one atlas rectangle exactly, without viewport-aspect
    /// cropping. Used by DJMAX's 800x600 D3D canvas, which is already
    /// composed into the whole quadrant with independent x/y scales.
    fn full_uv(rect: (u32, u32, u32, u32)) -> [f32; 4] {
        let (x, y, w, h) = rect;
        if w == 0 || h == 0 {
            return [WHITE_UV[0], WHITE_UV[1], WHITE_UV[0], WHITE_UV[1]];
        }
        [
            (x as f32 + 0.5) / ATLAS_W as f32,
            (y as f32 + 0.5) / ATLAS_H as f32,
            (x as f32 + w as f32 - 0.5) / ATLAS_W as f32,
            (y as f32 + h as f32 - 0.5) / ATLAS_H as f32,
        ]
    }

    fn push_quad(&mut self, x: f32, y: f32, w: f32, h: f32, uv: [f32; 4], color: Color) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        self.quads.push(Quad {
            rect: [x, y, w, h],
            uv,
            color: color.to_array(),
        });
    }

    /// Same quad, but clipped horizontally to `[x0, x1]`, with UVs adjusted so
    /// the visible part still samples the right part of the glyph bitmap.
    fn push_quad_clipped(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        uv: [f32; 4],
        color: Color,
        x0: f32,
        x1: f32,
    ) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let a = x.max(x0);
        let b = (x + w).min(x1);
        if b <= a {
            return;
        }
        let u0 = uv[0] + (uv[2] - uv[0]) * (a - x) / w;
        let u2 = uv[0] + (uv[2] - uv[0]) * (b - x) / w;
        self.push_quad(a, y, b - a, h, [u0, uv[1], u2, uv[3]], color);
    }

    /// Song-list line. Only lines that exceed `w` actually scroll, and only
    /// while `scroll` is true (the mouse is over that row). A second copy of
    /// the text follows at `span` so the loop is seamless.
    fn push_text_clipped(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        w: f32,
        size: f32,
        color: Color,
        scroll: bool,
        fonts: &[FontBytes],
    ) {
        let k = size / TXT_LARGE;
        let mut glyphs = Vec::with_capacity(text.chars().count());
        let mut total = 0.0f32;
        for ch in text.chars() {
            if let Some(g) = self.ensure_glyph(fonts, ch).map(|g| scale_glyph(g, k)) {
                total += g.advance;
                glyphs.push(Some(g));
            } else {
                total += TXT_LARGE * 0.5 * k;
                glyphs.push(None);
            }
        }
        let moving = scroll && total > w;
        if moving {
            self.animating = true;
        }
        let span = total + 32.0;
        let offset = if moving { (self.phase as f32) % span } else { 0.0 };
        let copies = if moving { 2 } else { 1 };
        let (x0, x1) = (x, x + w);
        for copy in 0..copies {
            let mut cx = x - offset + copy as f32 * span;
            for item in &glyphs {
                match item {
                    Some(g) => {
                        if g.w > 0.0 && g.h > 0.0 {
                            let top = y - (g.ymin + g.h);
                            self.push_quad_clipped(cx + g.xmin, top, g.w, g.h, g.uv, color, x0, x1);
                        }
                        cx += g.advance;
                    }
                    None => cx += TXT_LARGE * 0.5 * k,
                }
            }
        }
    }

    fn push_text(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        size: f32,
        color: Color,
        centered: bool,
        box_w: f32,
        fonts: &[FontBytes],
    ) {
        let k = size / TXT_LARGE;
        let mut glyphs = Vec::with_capacity(text.chars().count());
        let mut total = 0.0f32;
        for ch in text.chars() {
            if let Some(g) = self.ensure_glyph(fonts, ch).map(|g| scale_glyph(g, k)) {
                total += g.advance;
                glyphs.push(Some(g));
            } else {
                // No font covers it: advance by one em so the rest of the line
                // keeps its alignment instead of collapsing.
                total += TXT_LARGE * 0.5 * k;
                glyphs.push(None);
            }
        }
        let mut cx = if centered { x + (box_w - total) * 0.5 } else { x };
        for item in glyphs {
            match item {
                Some(g) => {
                    if g.w > 0.0 && g.h > 0.0 {
                        let top = y - (g.ymin + g.h);
                        self.push_quad(cx + g.xmin, top, g.w, g.h, g.uv, color);
                    }
                    cx += g.advance;
                }
                None => cx += TXT_LARGE * 0.5 * k,
            }
        }
    }

    /// Text inside a box, vertically centered on the actual glyph ink so tall
    /// CJK captions and short ASCII ones sit on the same optical centre line.
    fn push_box_text(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        size: f32,
        color: Color,
        centered: bool,
        right: bool,
        fonts: &[FontBytes],
    ) {
        let k = size / TXT_LARGE;
        let mut glyphs = Vec::with_capacity(text.chars().count());
        let mut total = 0.0f32;
        let mut above = 0.0f32; // highest ink above the baseline
        let mut below = 0.0f32; // lowest ink below the baseline (negative)
        for ch in text.chars() {
            match self.ensure_glyph(fonts, ch).map(|g| scale_glyph(g, k)) {
                Some(g) => {
                    total += g.advance;
                    if g.w > 0.0 && g.h > 0.0 {
                        above = above.max(g.ymin + g.h);
                        below = below.min(g.ymin);
                    }
                    glyphs.push(Some(g));
                }
                None => {
                    total += TXT_LARGE * 0.5 * k;
                    glyphs.push(None);
                }
            }
        }
        // No ink (spaces / empty caption): there is nothing to draw, so an
        // approximate line box is enough to keep the baseline finite. Parsing
        // a whole font just for its metrics would defeat the byte-only source.
        if above == 0.0 && below == 0.0 {
            above = TXT_LARGE * 0.8 * k;
            below = -(TXT_LARGE * 0.2) * k;
        }
        let ink_h = above - below;
        let baseline = y + (h - ink_h) * 0.5 + above;
        let mut cx = if right {
            x + w - total - 8.0
        } else if centered {
            x + (w - total) * 0.5
        } else {
            x + 8.0
        };
        for item in glyphs {
            match item {
                Some(g) => {
                    if g.w > 0.0 && g.h > 0.0 {
                        self.push_quad(cx + g.xmin, baseline - (g.ymin + g.h), g.w, g.h, g.uv, color);
                    }
                    cx += g.advance;
                }
                None => cx += TXT_LARGE * 0.5 * k,
            }
        }
    }

    fn ensure_instance_buffer(&mut self) {
        if self.quads.len() <= self.instance_cap {
            return;
        }
        let mut cap = self.instance_cap;
        while cap < self.quads.len() {
            cap *= 2;
        }
        self.instance_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("quad instances"),
            size: (cap * std::mem::size_of::<Quad>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.instance_cap = cap;
    }

    /// Turn one frame's Draw list into quads, rasterising any new glyphs into
    /// the atlas as needed. Returns the clear colour.
    /// Lazily create one render pipeline per D3DBLEND pair. The blend is done
    /// by the GPU's fixed-function blender using the original's own factors.
    fn ensure_bga_pipeline(&mut self, key: u64) {
        if self.bga_pipelines.contains_key(&key) {
            return;
        }
        let (src, dest) = ((key >> 32) as u32, key as u32);
        let comp = wgpu::BlendComponent {
            src_factor: blend_factor(src),
            dst_factor: blend_factor(dest),
            operation: wgpu::BlendOperation::Add,
        };
        let (sf, df) = (comp.src_factor, comp.dst_factor);
        let targets = [Some(wgpu::ColorTargetState {
            format: wgpu::TextureFormat::Rgba8Unorm,
            blend: Some(wgpu::BlendState {
                color: comp,
                alpha: wgpu::BlendComponent {
                    src_factor: sf,
                    dst_factor: df,
                    operation: wgpu::BlendOperation::Add,
                },
            }),
            write_mask: wgpu::ColorWrites::RED | wgpu::ColorWrites::GREEN | wgpu::ColorWrites::BLUE,
        })];
        let p = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("bga blend"), layout: Some(&self.bga_tex_pipe_layout),
            vertex: wgpu::VertexState {
                module: &self.bga_vs,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(bga_vertex_layout())],
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.bga_tex_fs,
                entry_point: Some("fs_tex"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &targets,
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None, multisample: wgpu::MultisampleState::default(),
            multiview_mask: None, cache: None,
        });
        self.bga_pipelines.insert(key, p);
    }

    /// One texture per decoded DJMAX sprite. UV WRAP is the sampler's Repeat
    /// address mode, exactly like D3DTADDRESS_WRAP on stage 0 in `0x411017`.
    fn ensure_bga_sprite(&mut self, s: &GpuSprite) -> usize {
        let key = Arc::as_ptr(&s.rgba) as usize;
        if !self.bga_sprites.contains_key(&key) {
            let w = s.w.max(1);
            let h = s.h.max(1);
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("djmax sprite"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
                texture_binding_view_dimension: Some(wgpu::TextureViewDimension::D2),
            });
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0,
                    origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                s.rgba.as_slice(),
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None, layout: &self.bga_tex_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.bga_repeat_sampler) },
                ],
            });
            self.bga_sprites.insert(key, (Arc::clone(&s.rgba), tex, bind));
        }
        key
    }

    /// (Re)create one video id's plane textures for exactly `w x h` at
    /// `format` (the `VideoPlanes::format` code). Only one of the two sets is
    /// live inside that id: native YUV planes (Y at w x h, chroma at w/2 x
    /// h/2), or the Rgb32 fallback. Called when the key changes, i.e. on a
    /// video's first frame or when its stream changes size; other ids keep
    /// their own textures so several videos can be drawn in one compose pass.
    fn ensure_video_textures(&mut self, id: u32, w: u32, h: u32, format: u8) -> bool {
        let key = (w, h, format);
        if self.video_textures.get(&id).is_some_and(|s| s.key == key) {
            return format != 0;
        }
        self.perf.video_tex_builds += 1;
        self.perf.video_tex_w = w;
        self.perf.video_tex_h = h;
        // Replace the whole entry: wgpu releases the old resources lazily, so
        // this never blocks the frame that is about to upload.
        self.video_textures.remove(&id);
        let mut set = VideoTexSet {
            key, last: None, yuv: format != 0,
            y: None, uv: None, rgb: None, yuv_bind: None, rgb_bind: None,
        };
        if format != 0 {
            let (cw, ch) = ((w / 2).max(1), (h / 2).max(1));
            let y = video_plane_tex(&self.device, "video y", w, h, wgpu::TextureFormat::R8Unorm);
            let uv = video_plane_tex(&self.device, "video uv", cw, ch, wgpu::TextureFormat::Rg8Unorm);
            let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None, layout: &self.bga_yuv_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(
                        &y.create_view(&wgpu::TextureViewDescriptor::default())) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(
                        &uv.create_view(&wgpu::TextureViewDescriptor::default())) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.bga_clamp_sampler) },
                ],
            });
            set.y = Some(y);
            set.uv = Some(uv);
            set.yuv_bind = Some(bind);
        } else {
            let rgb = video_plane_tex(&self.device, "video rgb32", w, h, wgpu::TextureFormat::Bgra8Unorm);
            let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None, layout: &self.bga_tex_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(
                        &rgb.create_view(&wgpu::TextureViewDescriptor::default())) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.bga_clamp_sampler) },
                ],
            });
            set.rgb = Some(rgb);
            set.rgb_bind = Some(bind);
        }
        self.video_textures.insert(id, set);
        format != 0
    }

    /// Upload the worker's already-split planes for one video id. The
    /// de-interleave / chroma gather happens in `VideoReader::read_one` on the
    /// BGA worker, so this render-thread function allocates nothing and runs
    /// no per-pixel loop; BT.601 conversion and the rescale are `fs_yuv` on
    /// the GPU. Returns true for YUV, false for packed Rgb32.
    fn upload_video(&mut self, id: u32, p: &Arc<VideoPlanes>) -> bool {
        let w = p.w.max(1) as usize;
        let h = p.h.max(1) as usize;
        // Sanity ceiling on a corrupt header; textures are now sized to the
        // stream, so there is no fixed extent that write_texture can overrun.
        if w > VIDEO_MAX_DIM as usize || h > VIDEO_MAX_DIM as usize {
            return self.video_textures.get(&id).is_some_and(|s| s.yuv);
        }
        let yuv = self.ensure_video_textures(id, w as u32, h as u32, p.format);
        let Some(set) = self.video_textures.get_mut(&id) else { return yuv };
        if set.last.as_ref().is_some_and(|old| Arc::ptr_eq(old, p)) {
            return yuv;
        }
        self.perf.video_uploads += 1;
        self.perf.video_w = p.w;
        self.perf.video_h = p.h;
        self.perf.video_format = p.format;
        if !yuv {
            let Some(tex) = set.rgb.as_ref() else { return false };
            let Some(d) = p.rgb.as_ref() else { return false };
            let n = (w * h * 4).min(d.len());
            if n > 0 {
                self.queue.write_texture(
                    wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0,
                        origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                    &d[..n],
                    wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some((w * 4) as u32), rows_per_image: Some(h as u32) },
                    wgpu::Extent3d { width: w as u32, height: h as u32, depth_or_array_layers: 1 },
                );
            }
            set.last = Some(Arc::clone(p));
            return false;
        }
        let Some(ytex) = set.y.as_ref() else { return true };
        let Some(uvtex) = set.uv.as_ref() else { return true };
        if let Some(ys) = p.y.as_ref() {
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: ytex, mip_level: 0,
                    origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                ys.as_slice(),
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w as u32), rows_per_image: Some(h as u32) },
                wgpu::Extent3d { width: w as u32, height: h as u32, depth_or_array_layers: 1 },
            );
        }
        let (cw, ch) = ((w / 2).max(1), (h / 2).max(1));
        if let Some(uv) = p.uv.as_ref() {
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: uvtex, mip_level: 0,
                    origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                uv.as_slice(),
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some((cw * 2) as u32), rows_per_image: Some(ch as u32) },
                wgpu::Extent3d { width: cw as u32, height: ch as u32, depth_or_array_layers: 1 },
            );
        }
        set.last = Some(Arc::clone(p));
        true
    }

    /// Build the vertex buffer and the ordered draw list for the offscreen
    /// BGA pass. All of this is O(records), not O(pixels): a heavy frame with
    /// 15 records is 90 vertices, versus ~1.4M scalar texel iterations before.
    fn prepare_bga_gpu(
        &mut self,
        frame: Option<&GpuBgaFrame>,
        cover: Option<&Arc<BgaImage>>,
    ) -> BgaPassPlan {
        let mut v: Vec<BgaVertex> = Vec::new();
        let mut plan = BgaPassPlan::default();
        // Capacity is trimmed once per compose, before any bind key is
        // taken. Clearing mid-loop would invalidate the keys already stored
        // in this frame's groups and drop those sprites from the draw.
        if self.bga_sprites.len() >= 64 {
            self.bga_sprites.clear();
        }
        if let Some(img) = cover {
            if let Some((rx, ry, rw, rh)) = self.ensure_bga(img) {
                let uv = [
                    (rx as f32 + 0.5) / ATLAS_W as f32,
                    (ry as f32 + 0.5) / ATLAS_H as f32,
                    (rx as f32 + rw as f32 - 0.5) / ATLAS_W as f32,
                    (ry as f32 + rh as f32 - 0.5) / ATLAS_H as f32,
                ];
                plan.cover = Some((v.len() as u32, 6));
                v.extend_from_slice(&bga_full_quad(uv, [1.0, 1.0, 1.0, 1.0]));
            }
        }
        // Bound the per-id texture table the same way as bga_sprites, before
        // any id is taken for this compose (clearing mid-loop would drop the
        // textures those quads bind).
        if self.video_textures.len() >= 64 {
            self.video_textures.clear();
        }
        // Several videos may be in display at once, each with its own planes,
        // size and format. The compose pass runs only on a new snapshot, so
        // emitting these quads and uploading their planes coincide.
        for vl in frame.map_or(&[][..], |f| f.videos.as_slice()) {
            self.upload_video(vl.id, &vl.planes);
            // Plane textures are created on demand at exactly this frame's
            // size, so the whole texture is the valid region: UV [0,1] on
            // both planes. fs_yuv no longer halves the chroma coordinate.
            plan.videos.push((v.len() as u32, 6, vl.id));
            v.extend_from_slice(&bga_full_quad([0.0, 0.0, 1.0, 1.0], [1.0, 1.0, 1.0, 1.0]));
        }
        if let Some(f) = frame {
            let sx = BGA_TARGET_W as f32 / BGA_LOGICAL_W;
            let sy = BGA_TARGET_H as f32 / BGA_LOGICAL_H;
            for q in &f.quads {
                let (src, dest) = blend_pair(q.blend);
                if src == 0 || dest == 0 { continue; }
                let key = ((src as u64) << 32) | dest as u64;
                self.ensure_bga_pipeline(key);
                let bind_key = match q.sprite {
                    Some(i) => f.sprites.get(i).map(|sp| self.ensure_bga_sprite(sp)).unwrap_or(0),
                    None => 0,
                };
                let start = v.len() as u32;
                // D3DPT_TRIANGLESTRIP (v0,v1,v2), (v1,v3,v2) as a triangle list.
                for &k in &[0usize, 1, 2, 1, 3, 2] {
                    v.push(BgaVertex {
                        pos: [q.v[k][0] * sx, q.v[k][1] * sy],
                        uv: q.uv[k],
                        color: q.color,
                    });
                }
                plan.groups.push(BgaGroup {
                    start, count: 6, key, bind_key, sprite: q.sprite.is_some(),
                });
            }
        }
        if v.len() > self.bga_vbuf_cap {
            let mut cap = self.bga_vbuf_cap;
            while cap < v.len() { cap *= 2; }
            self.bga_vbuf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("bga vertices"),
                size: (cap * std::mem::size_of::<BgaVertex>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.bga_vbuf_cap = cap;
        }
        if !v.is_empty() {
            self.queue.write_buffer(&self.bga_vbuf, 0, bytemuck::cast_slice(&v));
        }
        plan
    }

    fn build_frame(
        &mut self,
        frame: &[Draw],
        fonts: &[FontBytes],
        bga: Option<&Arc<BgaImage>>,
        bga_frames: &[Arc<BgaImage>],
        covers: &[CoverState],
        vp: Viewport,
    ) -> wgpu::Color {
        let mut clear = wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };
        for cmd in frame {
            match cmd {
                Draw::Clear(c) => {
                    clear = wgpu::Color {
                        r: c.r as f64,
                        g: c.g as f64,
                        b: c.b as f64,
                        a: c.a as f64,
                    };
                }
                Draw::Rect { x, y, w, h, color } => {
                    self.push_quad(*x, *y, *w, *h, WHITE_UV, *color);
                }
                Draw::Line {
                    x1,
                    y1,
                    x2,
                    y2,
                    thickness,
                    color,
                } => {
                    let (x1, y1, x2, y2, t) = (*x1, *y1, *x2, *y2, *thickness);
                    // Snap thin lines to the physical pixel grid: at 125%/175%
                    // a 1-logical-px divider is 1.25/1.75 physical px, which
                    // the non-MSAA rasteriser would otherwise round to 1 or 2
                    // rows depending on its fractional coordinate (the lane
                    // dividers looked alternately thin and thick). Pin the
                    // thickness to an integer physical px and snap both edges.
                    let s = vp.scale.max(1.0);
                    let px = |v: f32| (v * s).round() / s;
                    let th = (t * s).round().max(1.0) / s;
                    if (x2 - x1).abs() >= (y2 - y1).abs() {
                        let xa = px(x1.min(x2) - t * 0.5);
                        let xb = px(x1.max(x2) + t * 0.5);
                        self.push_quad(
                            xa,
                            px(y1.min(y2) - t * 0.5),
                            xb - xa,
                            th,
                            WHITE_UV,
                            *color,
                        );
                    } else {
                        let ya = px(y1.min(y2) - t * 0.5);
                        let yb = px(y1.max(y2) + t * 0.5);
                        self.push_quad(
                            px(x1.min(x2) - t * 0.5),
                            ya,
                            th,
                            yb - ya,
                            WHITE_UV,
                            *color,
                        );
                    }
                }
                Draw::Text { text, x, y, size, color } => {
                    self.push_text(text, *x, *y, *size, *color, false, vp.w, fonts);
                }
                Draw::Center { text, y, size, color } => {
                    self.push_text(text, 0.0, *y, *size, *color, true, vp.w, fonts);
                }
                Draw::BoxText { text, x, y, w, h, size, color, centered, right } => {
                    self.push_box_text(text, *x, *y, *w, *h, *size, *color, *centered, *right, fonts);
                }
                Draw::TextClip { text, x, y, w, size, color, scroll } => {
                    self.push_text_clipped(text, *x, *y, *w, *size, *color, *scroll, fonts);
                }
                Draw::Bga { alpha } => {
                    if let Some(img) = bga {
                        if let Some(rect) = self.ensure_bga(img) {
                            let uv = Gfx::bga_uv(rect, vp);
                            let tint = Color::new(1.0, 1.0, 1.0, *alpha);
                            self.push_quad(0.0, 0.0, vp.w, vp.h, uv, tint);
                        }
                    }
                }
                Draw::BgaFrame { image, layer, alpha, stretch } => {
                    // Each layer has its own atlas quadrant (ensure_bga_layer),
                    // so all four can be sampled in the same frame.
                    if let Some(img) = bga_frames.get(*image) {
                        if let Some(rect) = self.ensure_bga_layer(img, *layer) {
                            let uv = if *stretch { Gfx::full_uv(rect) } else { Gfx::bga_uv(rect, vp) };
                            self.push_quad(0.0, 0.0, vp.w, vp.h, uv, Color::new(1.0, 1.0, 1.0, *alpha));
                        }
                    }
                }
                Draw::BgaGpu { alpha } => {
                    // The offscreen pass has already filled the BGA target;
                    // the main pass draws it as one instanced quad with the
                    // existing pipeline (see draw()).
                    self.bga_gpu_alpha = Some(*alpha);
                }
                Draw::CoverBig { x, y, w, h } => {
                    // 复用 BGA 的 <=1024px atlas 上传，而不是列表的 160px
                    // 瓦片；render.rs 已把 x/y/w/h letterbox 到图像比例。
                    if let Some(img) = bga {
                        if let Some((rx, ry, rw, rh)) = self.ensure_bga(img) {
                            let uv = [
                                (rx as f32 + 0.5) / ATLAS_W as f32,
                                (ry as f32 + 0.5) / ATLAS_H as f32,
                                (rx as f32 + rw as f32 - 0.5) / ATLAS_W as f32,
                                (ry as f32 + rh as f32 - 0.5) / ATLAS_H as f32,
                            ];
                            self.push_quad(*x, *y, *w, *h, uv, Color::new(1.0, 1.0, 1.0, 1.0));
                        }
                    }
                }
                Draw::Cover { song, x, y, w, h } => {
                    if let Some(CoverState::Ready(img)) = covers.get(*song) {
                        if let Some((uv, sw, sh)) = self.ensure_thumb(img) {
                            // Letterbox into the w x h slot instead of
                            // stretching a cover to the slot's aspect ratio.
                            let k = (*w / sw as f32).min(*h / sh as f32);
                            let dw = sw as f32 * k;
                            let dh = sh as f32 * k;
                            self.push_quad(
                                *x + (*w - dw) * 0.5,
                                *y + (*h - dh) * 0.5,
                                dw,
                                dh,
                                uv,
                                Color::new(1.0, 1.0, 1.0, 1.0),
                            );
                        }
                    }
                }
            }
        }

        clear
    }

    /// Consume a frame, upload instances, and present. Returns a human-readable
    /// error for a lost/outdated surface instead of panicking inside winit.
    pub fn draw(
        &mut self,
        frame: &[Draw],
        fonts: &[FontBytes],
        bga: Option<&Arc<BgaImage>>,
        bga_frames: &[Arc<BgaImage>],
        covers: &[CoverState],
        vp: Viewport,
        gpu_bga: Option<&Arc<GpuBgaFrame>>,
    ) -> Result<bool, String> {
        self.phase = self.phase.wrapping_add(1);
        self.bga_gpu_alpha = None;
        // Compose the offscreen target only when the worker published a new
        // snapshot. Between two snapshots the main pass keeps sampling the
        // already-composed target; re-running the Clear + video/DJMAX quads
        // at fps_limit for identical content was pure per-frame waste.
        let snapshot_changed = match (self.last_bga_snapshot.as_ref(), gpu_bga) {
            (None, Some(_)) => true,
            (Some(old), Some(new)) => !Arc::ptr_eq(old, new),
            _ => false,
        };
        // A DJMAX VCQ frame with draw records owns the whole 800x600 canvas:
        // the Eyecatch is only the backdrop before the first clip / between
        // clip-less frames. Compositing it underneath every clip made the
        // cover show through (and tint) the BGA for the whole song.
        let backdrop = if gpu_bga.is_some_and(|f| !f.quads.is_empty()) { None } else { bga };
        let bga_plan = if snapshot_changed {
            self.perf.compose_passes += 1;
            self.prepare_bga_gpu(gpu_bga.map(|a| a.as_ref()), backdrop)
        } else {
            BgaPassPlan::default()
        };
        self.glyph_full = false;
        let mut clear = wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };

        // Glyph bitmaps are cached across frames. When the atlas half fills up,
        // reset the cache and replay this same Draw list once, so no character
        // is left blank. Quads must be rebuilt together with the cache: their
        // UVs point into atlas positions that get overwritten on replay.
        for attempt in 0..2 {
            self.quads.clear();
            self.animating = false;
            clear = self.build_frame(frame, fonts, bga, bga_frames, covers, vp);
            if self.glyph_full && attempt == 0 {
                // Discard the partial batch: after the cache reset every UV
                // is rebuilt from (2,2), so those pixels belong to no quad.
                self.perf.glyph_replays += 1;
                self.reset_glyph_cache();
                continue;
            }
            self.flush_glyph_batch();
            break;
        }
        // The offscreen compose pass only runs when a fresh worker snapshot
        // exists (see `if snapshot_changed` below). On the first frame
        // of a song or a restart, `Draw::BgaGpu` can already be in the draw
        // list while the target still holds the previous song's last frame;
        // sampling it would flash stale content. Keep both passes gated by
        // the same condition. This must sit after the glyph replay loop,
        // which re-runs build_frame and sets bga_gpu_alpha again.
        if gpu_bga.is_none() {
            self.bga_gpu_alpha = None;
        }

        self.ensure_instance_buffer();
        self.perf.quads = self.quads.len() as u32;
        if !self.quads.is_empty() {
            self.queue.write_buffer(&self.instance_buf, 0, bytemuck::cast_slice(&self.quads));
        }

        let acq0 = Instant::now();
        let output = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            other => return Err(format!("get_current_texture: {other:?}")),
        };
        let view = output.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        // Fill the BGA target on the GPU: the Eyecatch cover as the bottom
        // layer only while no DJMAX records are in display (see `backdrop`
        // above), one full-target quad per video in display (BGA layer order,
        // planes converted by fs_yuv), then DJMAX records in record order
        // with their original SRCBLEND / DESTBLEND factor pairs. Only on a
        // new worker snapshot; the main pass samples it every render frame.
        if snapshot_changed {
            self.last_bga_snapshot = gpu_bga.cloned();
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("bga compose"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.bga_target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.bga_uni_bind, &[]);
            pass.set_vertex_buffer(0, self.bga_vbuf.slice(..));
            if let Some((start, count)) = bga_plan.cover {
                pass.set_pipeline(&self.bga_copy_pipeline);
                pass.set_bind_group(1, &self.bga_atlas_bind, &[]);
                pass.draw(start..start + count, 0..1);
            }
            for (start, count, id) in &bga_plan.videos {
                // Each video keeps its own texture set and bind group; guard
                // anyway so a missing texture can never reach set_bind_group
                // with a stale layout. Quads are already in BGA layer order.
                let Some(set) = self.video_textures.get(id) else { continue };
                let bind = if set.yuv { set.yuv_bind.as_ref() } else { set.rgb_bind.as_ref() };
                if let Some(bind) = bind {
                    pass.set_pipeline(if set.yuv { &self.bga_yuv_pipeline } else { &self.bga_copy_pipeline });
                    pass.set_bind_group(1, bind, &[]);
                    pass.draw(*start..*start + *count, 0..1);
                }
            }
            for g in &bga_plan.groups {
                let Some(pipe) = self.bga_pipelines.get(&g.key) else { continue };
                let bind = if g.sprite {
                    self.bga_sprites.get(&g.bind_key).map(|(_, _, b)| b)
                } else {
                    Some(&self.bga_white_bind)
                };
                if let Some(bind) = bind {
                    pass.set_pipeline(pipe);
                    pass.set_bind_group(1, bind, &[]);
                    pass.draw(g.start..g.start + g.count, 0..1);
                }
            }
        }
        if let Some(alpha) = self.bga_gpu_alpha {
            let q = [Quad {
                rect: [0.0, 0.0, vp.w, vp.h],
                uv: [0.0, 0.0, 1.0, 1.0],
                color: [1.0, 1.0, 1.0, alpha],
            }];
            self.queue.write_buffer(&self.bga_quad_buf, 0, bytemuck::cast_slice(&q));
        }
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            if self.bga_gpu_alpha.is_some() {
                pass.set_bind_group(0, &self.bga_target_bind, &[]);
                pass.set_vertex_buffer(0, self.bga_quad_buf.slice(..));
                pass.draw(0..6, 0..1);
            }
            pass.set_bind_group(0, &self.bind_group, &[]);
            if !self.quads.is_empty() {
                pass.set_vertex_buffer(0, self.instance_buf.slice(..));
                pass.draw(0..6, 0..self.quads.len() as u32);
            }
        }
        // wgpu 31 returns Option<SubmissionIndex>: None means the submission
        // never reached the driver, in which case there is nothing to present.
        if self.queue.submit(std::iter::once(encoder.finish())).is_none() {
            return Err("queue.submit failed".to_string());
        }
        self.queue.present(output);
        let ms = acq0.elapsed().as_secs_f64() * 1000.0;
        self.perf.present_ms_sum += ms;
        self.perf.present_ms_max = self.perf.present_ms_max.max(ms);
        // The parsed-font pool is deliberately not evicted here: dropping a
        // CJK fontdue::Font frees tens of MB on the render thread, and doing
        // it on an idle timer produced a regular frame-rate dip during play.
        Ok(self.animating)
    }
}
