//! wgpu renderer. Replaces the old macroquad/miniquad (OpenGL) backend.
//!
//! Everything on screen is an instanced quad sampled from one RGBA8 atlas:
//!   * a single white texel for solid rectangles,
//!   * lazily rasterised glyphs (fontdue),
//!   * the OJN cover (BGA), or four 512px BMS BGA layer quadrants, in the
//!     lower half of the atlas.
//! That keeps the whole frame to ONE pipeline, ONE bind group and ONE draw
//! call, with all blending done by the GPU in submission order.

use crate::color::Color;
use crate::draw::{BgaImage, CoverState, Draw, Viewport, TXT_LARGE};
use bytemuck::{Pod, Zeroable};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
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
const ATLAS_H: u32 = 2048;
const BGA_Y: u32 = 1024;
const BGA_MAX: u32 = 1024;
/// The full-screen OJN cover occupies x 0..1024 of the lower atlas half; for
/// BMS the same 1024x1024 area is split into four 512px BGA layer quadrants.
/// The right half is a grid of 160px cover tiles; both can be live in the same
/// frame without overwriting each other.
const THUMB_X0: u32 = 1024;
const THUMB_Y0: u32 = BGA_Y;
const THUMB_TILE: u32 = 160;
const THUMB_COLS: u32 = 6;
// Matches `App::COVER_CACHE_MAX`: `thumbs` holds an Arc to each decoded image,
// so it too must be bounded or evicted covers would stay resident anyway.
const THUMB_SLOTS: u32 = 24;
/// Parsed `fontdue::Font`s are kept for the lifetime of the renderer. They
/// expand every outline in a CJK face, so both parsing and dropping them are
/// multi-megabyte jobs; a timed idle eviction showed up as periodic frame drops
/// during long O2Jam songs even though audio playback was unaffected.
const WHITE_UV: [f32; 4] = {
    let u = 0.5 / ATLAS_W as f32;
    let v = 0.5 / ATLAS_H as f32;
    [u, v, u, v]
};

/// One glyph bitmap per character, rasterised once at `TXT_LARGE` in physical
/// pixels (`TXT_LARGE * scale`). `TXT_SMALL` draws the same UVs with logically
/// scaled metrics, so the cache key is just `char`: no per-size bitmaps, no
/// 4px quantisation, and no multi-size replay stall when the atlas fills.
/// Choose a concrete present mode from the surface capabilities. AutoNoVsync
/// silently falls back to Fifo when the backend has no no-vsync mode, which
/// makes the GUI switch look like a no-op; pick Immediate / Mailbox explicitly
/// when available. FifoRelaxed is still refresh-aligned, but avoids a strict
/// queue on backends that expose no Immediate mode.
fn choose_present_mode(caps: &[wgpu::PresentMode], vsync: bool) -> wgpu::PresentMode {
    use wgpu::PresentMode as P;
    // OFF must never land on Fifo unless the backend has nothing else: Fifo
    // is refresh-synchronised and would make the switch (and the fps cap)
    // look like a no-op. Auto* modes are deliberately absent -- wgpu resolves
    // them to whatever it likes, so the main loop could not know whether
    // present() paces the frame or not.
    let want: &[P] = if vsync {
        &[P::Fifo, P::FifoRelaxed]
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

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Quad {
    rect: [f32; 4],
    uv: [f32; 4],
    color: [f32; 4],
}

#[derive(Clone, Copy)]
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
    /// Last uploaded cover (pointer-compared) and its rect inside the atlas.
    bga: Option<(Arc<BgaImage>, (u32, u32, u32, u32))>,
    /// BMS BGA layers: one fixed 512x512 quadrant of the left lower atlas
    /// half each, so up to four different images coexist in one frame.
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

    /// Whether `present()` blocks until the next display refresh. The event
    /// loop uses this to avoid adding a software gate on top of it.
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
        self.write_region(0, BGA_Y, w, h, &scaled.into_raw());
        let rect = (0, BGA_Y, w, h);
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
        // Video frames arrive already at TILE x TILE: one straight upload,
        // no RGBA clone and no Triangle resize on the render thread.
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
    ) -> Result<bool, String> {
        self.phase = self.phase.wrapping_add(1);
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
                self.reset_glyph_cache();
                continue;
            }
            self.flush_glyph_batch();
            break;
        }

        self.ensure_instance_buffer();
        if !self.quads.is_empty() {
            self.queue.write_buffer(&self.instance_buf, 0, bytemuck::cast_slice(&self.quads));
        }

        let output = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            other => return Err(format!("get_current_texture: {other:?}")),
        };
        let view = output.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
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
        // The parsed-font pool is deliberately not evicted here: dropping a
        // CJK fontdue::Font frees tens of MB on the render thread, and doing
        // it on an idle timer produced a regular frame-rate dip during play.
        Ok(self.animating)
    }
}
