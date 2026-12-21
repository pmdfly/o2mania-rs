//! DJMAX Online BGA scripts.
//!
//! The original keeps its background animation in two layers: a `VCQF` /
//! `SCR0` timeline (`Song/<Tag>/BGA/<Tag>_ORG.vcq`) that schedules `VCMF`
//! visual clips (`.vce`) on ten tracks, and the clips themselves, which list
//! PNG/JPG sprites plus per-keyframe quad transforms.  There is no encoded
//! video stream: VMR/DirectShow in the original is for BMS `#VIDEOFILE`.
//!
//! The timeline layout matches `0x57ce01` in O2Mania 1.4.2: `SCR0` reads two
//! leading u32s, `VCQF` one, then exactly ten segments of `(u32, count)`,
//! each followed by `count` records.  A record is an 8-byte `(frame, kind)`
//! header; kind 1 has no payload, kinds 2/3 carry a 0x80-byte clip name.
//! Frames are 1/60 s from the first beat (`8699` frames for the 145 s real
//! pack), and the ten segments are the BGA tracks.

use crate::error::{parse_err, Error, Result};
use std::collections::HashMap;

const CRC32_TABLE: &[u8] = include_bytes!("../assets/xip2/crc32.bin");

/// Timeline frame rate; VCMF header `0x0c` carries the same value (60).
pub const FPS: f64 = 60.0;
pub const TRACKS: usize = 10;
/// Logical Direct3D canvas of the original (`400,300` is its centre).
pub const LOGICAL_W: f32 = 800.0;
pub const LOGICAL_H: f32 = 600.0;
const VCQ_RECORD_NAME: usize = 0x80;
const VCM_NAME_RECORD: usize = 0x8c;
const VCM_KEY_BLOCK: usize = 0xf8;

fn u32le(d: &[u8], p: usize) -> Result<u32> {
    let b = d.get(p..p + 4).ok_or_else(|| parse_err("DJMAX BGA 脚本被截断"))?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn f32le(d: &[u8], p: usize) -> Result<f32> {
    let b = d.get(p..p + 4).ok_or_else(|| parse_err("DJMAX BGA 脚本被截断"))?;
    Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Names are ASCII / Shift-JIS byte strings inside fixed-size fields.
fn field_name(d: &[u8]) -> String {
    let end = d.iter().position(|&b| b == 0).unwrap_or(d.len());
    String::from_utf8_lossy(&d[..end]).replace('\\', "/").to_ascii_lowercase()
}

#[derive(Debug, Clone)]
pub struct VcqEvent {
    pub frame: u32,
    pub kind: u8,
    pub clip: Option<String>,
}

#[derive(Debug, Clone)]
pub struct VcqTrack {
    pub param: u32,
    pub events: Vec<VcqEvent>,
}

#[derive(Debug, Clone)]
pub struct Vcq {
    pub magic: [u8; 4],
    pub header: u32,
    pub header2: u32,
    pub tracks: Vec<VcqTrack>,
}

/// Normalize a pak entry name for BGA lookups: Windows separators to `/`,
/// lower case. The original stores `Song\<Tag>\BGA\<Tag>_ORG.vcq` and refers
/// to clips by bare file name, so every comparison goes through this.
pub fn norm_bga_name(s: &str) -> String {
    s.replace('\\', "/").to_ascii_lowercase()
}

/// True for an `_ORG.vcq` timeline. Some packs name the BGA folder differently
/// from the `.pt` tag, so the tag match is a *preference* applied by the
/// caller, not a filter here: accepting any `_ORG.vcq` in the song's archives
/// is what keeps those songs' BGA from silently disappearing.
pub fn is_vcq_name(name: &str) -> bool {
    norm_bga_name(name).ends_with("_org.vcq")
}

/// Directory prefix of an entry, including the trailing `/`, for looking up
/// sibling clips / sprites in the same pak folder.
pub fn entry_dir(name: &str) -> Option<String> {
    let n = norm_bga_name(name);
    let (pre, _) = n.rsplit_once('/')?;
    Some(format!("{pre}/"))
}

/// Lookup keys for a clip / sprite name, best first: the VCQ's own directory
/// plus the bare name, the original (possibly path-qualified) name, then the
/// bare name. `PakArchive::find` is case- and separator-insensitive, so the
/// names need only be normalized here, not matched exactly.
pub fn resource_keys(name: &str, dir: Option<&str>) -> Vec<String> {
    let n = norm_bga_name(name);
    let bare = n.rsplit('/').next().unwrap_or("").to_string();
    let mut out = Vec::with_capacity(3);
    if let Some(d) = dir {
        out.push(format!("{d}{bare}"));
    }
    if n != bare {
        out.push(n);
    }
    out.push(bare);
    out.dedup();
    out
}

/// Parse a VCQ timeline, consuming the file exactly (as the original does).
pub fn parse_vcq(d: &[u8]) -> Result<Vcq> {
    let magic: [u8; 4] = d.get(0..4)
        .ok_or_else(|| parse_err("VCQ 太短"))?
        .try_into()
        .map_err(|_| parse_err("VCQ 魔数"))?;
    let scr0 = &magic == b"SCR0";
    if !scr0 && &magic != b"VCQF" {
        return Err(Error::Unsupported("不是 SCR0 / VCQF 时间轴".into()));
    }
    let header = u32le(d, 4)?;
    // SCR0 has a second leading u32; VCQF leaves it at zero.
    let header2 = if scr0 { u32le(d, 8)? } else { 0 };
    let mut p = if scr0 { 12 } else { 8 };
    let mut tracks = Vec::with_capacity(TRACKS);
    for seg in 0..TRACKS {
        let param = u32le(d, p)?;
        let count = u32le(d, p + 4)? as usize;
        p += 8;
        if count > 4096 || count.saturating_mul(8) > d.len().saturating_sub(p) {
            return Err(parse_err(format!("VCQ 第 {seg} 轨记录数异常")));
        }
        let mut events = Vec::with_capacity(count);
        for i in 0..count {
            let frame = u32le(d, p)?;
            let kind = u32le(d, p + 4)?;
            p += 8;
            if kind > 3 {
                return Err(parse_err(format!("VCQ 第 {seg} 轨第 {i} 条记录类型异常")));
            }
            let clip = if kind == 2 || kind == 3 {
                let name = d.get(p..p + VCQ_RECORD_NAME)
                    .ok_or_else(|| parse_err("VCQ 记录被截断"))?;
                p += VCQ_RECORD_NAME;
                Some(field_name(name))
            } else {
                None
            };
            events.push(VcqEvent { frame, kind: kind as u8, clip });
        }
        tracks.push(VcqTrack { param, events });
    }
    if p != d.len() {
        return Err(parse_err("VCQ 尾部有多余数据"));
    }
    Ok(Vcq { magic, header, header2, tracks })
}

/// `.vce` files extracted from an XIP2 pak still carry the pak's visual-clip
/// XOR stream (`0x412ac0`, table index 0xed, starting at byte 8).
pub fn unmask_vce(d: &[u8]) -> Vec<u8> {
    let mut out = d.to_vec();
    for i in 8..out.len() {
        let k = (0xed + i - 8) & 255;
        out[i] ^= CRC32_TABLE[k * 4];
    }
    out
}

/// D3D blend preset carried by a keyframe. `0x45ed7e` / `0x45ed92` copy the
/// key's +0x70 (SRCBLEND) and +0x74 (DESTBLEND) words into the draw record;
/// `0x410f60` feeds them to `SetRenderState`. Shipped clips use (5,6) =
/// SRCALPHA/INVSRCALPHA and (2,2) = ONE/ONE.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlendMode {
    Alpha,
    Add,
}

pub fn blend_from(src: u32, dest: u32) -> BlendMode {
    if src == 2 && dest == 2 { BlendMode::Add } else { BlendMode::Alpha }
}

#[derive(Debug, Clone, Copy)]
pub struct Transform {
    pub frame: u32,
    /// 18 base channels, in the order the original's `0x45ed7e`..`0x45ee8e`
    /// reads them: 6 at +0x8, 8 quad coords at +0x30, 4 colours at +0x60.
    pub base: [f32; 18],
    /// Per-frame slopes for the same 18 channels, at +0x88 / +0xb0 / +0xe0
    /// (base + 0x80). Only present when the keyframe's +0x7c flag is set.
    /// `0x45ef06` also gates the image-cycle driver on this same flag.
    pub slopes: [f32; 18],
    pub has_slopes: bool,
    pub origin: [f32; 2],
    /// Kept for API compatibility. `0x45f15b` transforms the quad corners
    /// with no extra scale: the four words at +0x10..+0x1c are UV base
    /// values, not a scale factor. Always [1, 1].
    pub scale: [f32; 2],
    /// UV rect (u0, v0, du, dv) from the four base words (+0x10..+0x1c).
    /// `0x45f33e`..`0x45f3d1` expands them into the four vertex slots as
    /// (u0,v0), (u0+du,v0), (u0,v0+dv), (u0+du,v0+dv). Real clips hold
    /// (0,0,1,1), the full texture; `0x45f2e3` adds per-image UV fixups.
    pub uv: [f32; 4],
    /// Four (x,y) corners relative to `origin`, as D3D vertices. The
    /// original writes them in the order 0,1,3,2 (`0x45f15b`), so the
    /// stored corners become a TRIANGLESTRIP with the odd triangle flipped.
    pub quad: [f32; 8],
    pub alpha: f32,
    /// Vertex colour R,G,B,A as 0..255 floats (`0x45f098`..`0x45f13e`
    /// packs them into one D3D `D3DCOLOR`).
    pub color: [f32; 4],
    /// Rotation in degrees, read from the key's +0x5c (NOT base[5], which is
    /// the UV dv word). `0x45f04a` converts it with deg/180*pi and takes
    /// sin/cos before transforming the corners.
    pub rotation: f32,
    /// Per-frame rotation slope at key +0xdc; `0x45eeea` evaluates
    /// `rotation + slope * (frame - key.frame)`.
    pub rotation_slope: f32,
    /// Per-draw blend preset from the key's +0x70 word (see `BlendMode`).
    /// Discrete: `eval_at` keeps the active key's preset for its whole span.
    pub blend: BlendMode,
    /// Image-index driver: `raw = local_frame * step + base`, mode selects
    /// one of the six cases in the `0x45f42c` jump table.
    pub image_base: f32,
    pub image_mode: u32,
    pub image_step: f32,
}

impl Transform {
    pub fn default_at(frame: u32) -> Self {
        let mut base = [0.0f32; 18];
        base[0] = LOGICAL_W / 2.0; // origin x
        base[1] = LOGICAL_H / 2.0; // origin y
        base[2] = 0.0; // uv u0
        base[3] = 0.0; // uv v0
        base[4] = 1.0; // uv du
        base[5] = 1.0; // uv dv
        // Quad corners in the order the original's loop writes them (esi 0..3
        // -> vertex slots 0,1,3,2): TL, TR, BR, BL.
        base[6..10].copy_from_slice(&[-128.0, 128.0, 128.0, -128.0]); // quad x
        base[10..14].copy_from_slice(&[-128.0, -128.0, 128.0, 128.0]); // quad y
        base[14..18].copy_from_slice(&[255.0; 4]); // RGBA
        let mut t = Self {
            frame,
            base,
            slopes: [0.0; 18],
            has_slopes: false,
            origin: [LOGICAL_W / 2.0, LOGICAL_H / 2.0],
            scale: [1.0, 1.0],
            uv: [0.0, 0.0, 1.0, 1.0],
            quad: [-128.0, -128.0, 128.0, -128.0, 128.0, 128.0, -128.0, 128.0],
            alpha: 1.0,
            color: [255.0, 255.0, 255.0, 255.0],
            rotation: 0.0,
            rotation_slope: 0.0,
            blend: BlendMode::Alpha,
            image_base: 0.0,
            image_mode: 0,
            image_step: 0.0,
        };
        t.sync_from_base();
        t
    }

    /// Re-derive the friendly fields from `base`. Base channel layout, per
    /// `0x45eb50`: 0..2 origin (+0x8), 2..6 UV rect (+0x10), 6..10 quad x
    /// (+0x30), 10..14 quad y (+0x40), 14..18 RGBA (+0x60). Rotation lives
    /// outside this array at +0x5c and is handled by `eval_at` / `key_at`.
    fn sync_from_base(&mut self) {
        self.origin = [self.base[0], self.base[1]];
        self.scale = [1.0, 1.0];
        self.uv = [self.base[2], self.base[3], self.base[4], self.base[5]];
        for i in 0..4 {
            self.quad[i * 2] = self.base[6 + i];
            self.quad[i * 2 + 1] = self.base[10 + i];
        }
        for i in 0..4 {
            self.color[i] = self.base[14 + i];
        }
        // The fourth channel is a packed D3DCOLOR word read back as f32, not a
        // normalised alpha. Real clips carry denormal bit patterns there
        // (e.g. 2.8e-45 from 0x00000002), i.e. "no vertex modulation": the
        // original forces alpha to 0xff on that draw path. Treat anything
        // outside a plausible 0..255 byte value as that case; otherwise the
        // composite alpha is ~1e-47 and every BGA frame comes out black.
        if self.color.iter().all(|v| *v <= 0.0) {
            self.color = [255.0; 4];
        } else if self.color[3] < 1.0 {
            self.color[3] = 255.0;
        }
        self.alpha = (self.color[3] / 255.0).clamp(0.0, 1.0);
    }

    /// Original evaluation: `value = base + slope * delta` on the active
    /// keyframe (`0x45ed5f`), not a lerp between two keyframes.
    pub fn eval_at(&self, delta: f32) -> Self {
        let mut t = *self;
        for j in 0..18 {
            t.base[j] = self.base[j] + self.slopes[j] * delta;
        }
        let rot = self.rotation + self.rotation_slope * delta;
        t.rotation = if rot.is_finite() { rot } else { self.rotation };
        t.sync_from_base();
        t
    }
}

/// The original's six image-index loop modes (`0x45f42c` jump table):
/// 0/2 clamp to the last sprite, 3/4/5 wrap modulo the sprite count,
/// 1 uses the raw value and drops the frame when it leaves the table.
/// `0x45effa` compares the index against 0 before `0x45f024` uses it, so a
/// negative index becomes 0 rather than being dropped.
pub fn image_index(raw: f32, count: usize, mode: u32) -> Option<usize> {
    if count == 0 || !raw.is_finite() {
        return None;
    }
    let i = if raw < 0.0 { 0 } else { raw as usize };
    match mode {
        0 | 2 => Some(i.min(count - 1)),
        3 | 4 | 5 => Some(i % count),
        1 => (i < count).then_some(i),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct Vcm {
    pub fps: f64,
    pub frames: u32,
    pub images: Vec<String>,
    pub keys: Vec<Transform>,
}

impl Vcm {
    /// The clip's sprite cycle. `0x45ef06` tests the active key's +0x7c
    /// flag: when zero the step/base computation is skipped entirely and
    /// `0x45eff5` clamps the still-live `+0x50` image base to >= 0, then
    /// `0x45f024` indexes the 0x9c image-record array with it. Otherwise
    /// `0x45ef14` computes `raw = local_frame * step + base` and `0x45f42c`
    /// picks one of six loop behaviours. There is no fallback that spreads
    /// sprites evenly over the clip length -- that produced the slide show.
    pub fn image_at(&self, frame: u32) -> Option<&str> {
        let n = self.images.len();
        if n == 0 {
            return None;
        }
        let f = frame.min(self.frames.saturating_sub(1)) as f32;
        let Some(k) = self.key_for(frame) else {
            return None;
        };
        let raw = if k.has_slopes {
            f * k.image_step + k.image_base
        } else {
            k.image_base
        };
        let idx = image_index(raw, n, if k.has_slopes { k.image_mode } else { 0 })?;
        Some(&self.images[idx])
    }

    /// Active keyframe: the last one whose frame stamp is <= `frame`
    /// (`0x45ecd9`..`0x45ed2e` binary search over the 0xfc key array).
    /// Before the first key the original skips the draw entirely.
    pub fn key_for(&self, frame: u32) -> Option<&Transform> {
        let i = self.keys.partition_point(|k| k.frame <= frame);
        if i == 0 { None } else { self.keys.get(i - 1) }
    }

    /// Transform at `frame`: hold the nearest key before/after the range,
    /// else evaluate `base + slope * (frame - key.frame)` on the active key.
    pub fn transform_at(&self, frame: u32) -> Transform {
        let Some(k) = self.key_for(frame) else {
            return Transform::default_at(frame);
        };
        let delta = frame.saturating_sub(k.frame) as f32;
        let mut t = k.eval_at(delta);
        t.frame = frame;
        t
    }
}

/// A sprite name lives at the start of a 0x8c-byte image-table record.
fn is_name_at(d: &[u8], p: usize) -> bool {
    if p + 0x80 > d.len() || p % 4 != 0 {
        return false;
    }
    let f = &d[p..p + 0x80];
    let end = match f.iter().position(|&b| b == 0) {
        Some(e) if (4..64).contains(&e) => e,
        _ => return false,
    };
    let s = String::from_utf8_lossy(&f[..end]).to_ascii_lowercase();
    (s.ends_with(".png") || s.ends_with(".jpg") || s.ends_with(".jpeg") || s.ends_with(".bmp"))
        && f[..end].iter().all(|&b| b == b' ' || (0x21..=0x7e).contains(&b))
}

fn image_table(d: &[u8]) -> (usize, Vec<String>) {
    let mut starts: Vec<usize> = (0x30..d.len().saturating_sub(0x80))
        .step_by(4)
        .filter(|&p| is_name_at(d, p))
        .collect();
    starts.sort_unstable();
    // Prefer the longest chain of 0x8c-spaced names; tie-break to the
    // earliest (the header-adjacent table, as in real clips).
    let mut best: (usize, usize) = (0, 0);
    for &s in &starts {
        let mut n = 0;
        while is_name_at(d, s + n * VCM_NAME_RECORD) {
            n += 1;
        }
        if n > best.1 {
            best = (s, n);
        }
    }
    let (start, count) = best;
    let images = (0..count)
        .map(|i| field_name(&d[start + i * VCM_NAME_RECORD..start + i * VCM_NAME_RECORD + 0x80]))
        .collect();
    (start, images)
}

/// A 0xf8 on-disk keyframe block. The in-memory record is 0xfc
/// (`imul $0xfc` at `0x45ecd9`): a leading frame stamp (copied from the
/// block's +0xf4 tail) plus this whole block. So an in-memory offset `X`
/// lives on disk at `X - 4`; the disassembly's `+0x8`, `+0x30`, `+0x60` etc.
/// must all be shifted by 4 when reading the file.
fn key_at(d: &[u8], p: usize, frames: u32, fallback: u32, paired: bool) -> Option<Transform> {
    if p + 0x7c > d.len() || (paired && p + VCM_KEY_BLOCK > d.len()) {
        return None;
    }
    // In-memory offset -> disk offset.
    let m = |off: usize| p + off - 4;
    let mut base = [0f32; 18];
    // 6 words at +0x8, 8 quad coords at +0x30, 4 colours at +0x60.
    for i in 0..6 { base[i] = f32le(d, m(0x8) + i * 4).ok()?; }
    for i in 0..8 { base[6 + i] = f32le(d, m(0x30) + i * 4).ok()?; }
    for i in 0..4 { base[14 + i] = f32le(d, m(0x60) + i * 4).ok()?; }
    if !base.iter().all(|v| v.is_finite() && v.abs() <= 8192.0) {
        return None;
    }
    // The frame stamp lives in the tail of the slopes block; a lone key
    // block carries its own at +0x78 instead.
    let tail_at = if paired { p + VCM_KEY_BLOCK - 4 } else { p + 0x78 };
    let tail = u32le(d, tail_at).ok()?;
    let frame = if tail > 0 && tail <= frames.saturating_add(1) { tail } else { fallback };
    // The in-memory record inserts a 4-byte +0x7c flag between the key
    // block and the slope block; `0x463f75` sets it to 0 and `0x463fa3`
    // to 1 exactly when a slope block was appended. It is not a field in
    // the file. `0x45ed42` reads it for `base + slope*delta`, and
    // `0x45ef06` gates the image-cycle driver on the same flag.
    let has_slopes = paired;
    let mut slopes = [0f32; 18];
    if has_slopes {
        for i in 0..6 { slopes[i] = f32le(d, m(0x88) + i * 4).unwrap_or(0.0); }
        for i in 0..8 { slopes[6 + i] = f32le(d, m(0xb0) + i * 4).unwrap_or(0.0); }
        for i in 0..4 { slopes[14 + i] = f32le(d, m(0xe0) + i * 4).unwrap_or(0.0); }
        if !slopes.iter().all(|v| v.is_finite() && v.abs() <= 8192.0) {
            return None;
        }
    }
    let mut t = Transform::default_at(frame);
    t.base = base;
    t.slopes = slopes;
    t.has_slopes = has_slopes;
    t.sync_from_base();
    // +0x5c is the rotation in degrees (0x45f04a -> /180*pi -> sin/cos),
    // +0xdc its per-frame slope (0x45eeea). It is not one of the 18 base
    // channels and must survive sync_from_base() untouched.
    let rot = f32le(d, m(0x5c)).unwrap_or(0.0);
    t.rotation = if rot.is_finite() && rot.abs() <= 8192.0 { rot } else { 0.0 };
    let rot_slope = if has_slopes { f32le(d, m(0xdc)).unwrap_or(0.0) } else { 0.0 };
    t.rotation_slope = if rot_slope.is_finite() && rot_slope.abs() <= 8192.0 { rot_slope } else { 0.0 };
    // 0x45ed7e / 0x45ed92 copy in-memory +0x70 (SRCBLEND) and +0x74
    // (DESTBLEND) into the draw record; 0x410f60 feeds them to
    // SetRenderState. Real clips use (5,6) = SRCALPHA/INVSRCALPHA and
    // (2,2) = ONE/ONE.
    t.blend = blend_from(u32le(d, m(0x70)).unwrap_or(5), u32le(d, m(0x74)).unwrap_or(6));
    // +0x50 image base, +0x54 loop mode, +0x58 per-frame step.
    t.image_base = f32le(d, m(0x50)).unwrap_or(0.0);
    t.image_mode = u32le(d, m(0x54)).unwrap_or(0);
    t.image_step = f32le(d, m(0x58)).unwrap_or(0.0);
    if !t.image_step.is_finite() || t.image_mode > 5 {
        t.image_step = 0.0;
        t.image_mode = 0;
    }
    Some(t)
}

/// Parse a `VCMF` clip. The XOR stream only touches byte 8 onward, so the
/// first 8 bytes of a masked clip already read `VCMF <version>`; header
/// sanity (fps / frame count) is what tells masked and plain clips apart.
pub fn parse_vcm(raw: &[u8]) -> Result<Vcm> {
    let masked = unmask_vce(raw);
    match vcm_fields(&masked) {
        Ok(v) => Ok(v),
        Err(_) => vcm_fields(raw),
    }
}

fn vcm_fields(d: &[u8]) -> Result<Vcm> {
    if d.get(0..4) != Some(&b"VCMF"[..]) {
        return Err(Error::Unsupported("不是 VCMF 视觉剪辑".into()));
    }
    let fps = u32le(d, 0x0c)? as f64;
    let frames = u32le(d, 0x10)?;
    if fps < 1.0 || fps > 240.0 || frames == 0 || frames > 1_000_000 {
        return Err(parse_err("VCMF 头部异常"));
    }
    let (table_start, images) = image_table(d);
    let table_end = table_start + images.len() * VCM_NAME_RECORD;
    // `0x463ede` reads the 0x7c-block count right after the image table,
    // then `0x463f80` copies each block into a 0xfc in-memory keyframe
    // record (frame stamp + key block + slope block). So the pairs are on a
    // 0xf8 grid starting 8 bytes past the count; scanning to EOF picked up
    // unrelated trailing data as phantom keyframes.
    let start = table_end + 8;
    let blocks = (u32le(d, table_end).unwrap_or(0) as usize)
        .min(d.len().saturating_sub(start) / 0x7c + 1);
    let mut keys = Vec::new();
    for index in 0..(blocks + 1) / 2 {
        let p = start + index * VCM_KEY_BLOCK;
        let paired = 2 * index + 1 < blocks && p + VCM_KEY_BLOCK <= d.len();
        let fallback = (index as u64 * frames as u64 / 8).min(frames as u64) as u32;
        if let Some(k) = key_at(d, p, frames, fallback, paired) {
            keys.push(k);
        }
    }
    keys.sort_by_key(|k| k.frame);
    keys.dedup_by_key(|k| k.frame);
    Ok(Vcm { fps: if fps > 0.0 { fps } else { FPS }, frames, images, keys })
}

/// VCQ timeline plus the clips it references, resolved by lower-case name.
#[derive(Debug, Clone)]
pub struct Timeline {
    pub vcq: Vcq,
    pub clips: HashMap<String, Vcm>,
}

impl Timeline {
    pub fn new(vcq: Vcq, clips: HashMap<String, Vcm>) -> Self {
        Self { vcq, clips }
    }

    pub fn has_events(&self) -> bool {
        self.vcq.tracks.iter().any(|t| t.events.iter().any(|e| e.clip.is_some()))
    }

    /// The flat clip array `0x466430` builds from the VCQ events, in track
    /// order then event order. `0x45eb50` walks this array *every frame* and
    /// clears entries' active bytes in place -- the schedule is stateful, not
    /// a pure "last event per track wins" query.
    pub fn clip_array(&self) -> ClipArray {
        let mut entries = Vec::new();
        for (track, t) in self.vcq.tracks.iter().enumerate() {
            for e in &t.events {
                let name = e.clip.clone().unwrap_or_default();
                let length = self.clips.get(&name).map(|c| c.frames.max(1)).unwrap_or(1);
                entries.push(ClipEntry {
                    active: true, track, start: e.frame, kind: e.kind, name, length,
                });
            }
        }
        ClipArray { entries }
    }

    /// Advance the clip array by one frame and return the draw records
    /// `0x460da0` would push, in array order. Mirrors `0x45eb50`:
    /// - kind 1 clears itself and the preceding entry (`0x45ebfd`), when the
    ///   preceding entry started earlier (`cmp [eax+0x34],ecx; jae`);
    /// - kind 2/3 need `frame >= start`, `kind 2` also `frame < start+len`;
    /// - a clip without an active keyframe (`0x45ec54`) is skipped;
    /// - the first drawn key clears the preceding array entry if that one is
    ///   an active kind-2/3 clip (`0x45ec8c`). So a newly scheduled clip does
    ///   NOT preempt the running one until it actually starts drawing.
    pub fn records_at(&self, arr: &mut ClipArray, frame: u32) -> Vec<(String, Transform)> {
        let mut out = Vec::new();
        for i in 0..arr.entries.len() {
            if !arr.entries[i].active {
                continue;
            }
            let (start, kind) = (arr.entries[i].start, arr.entries[i].kind);
            if kind < 2 {
                if frame >= start {
                    if i > 0 && arr.entries[i - 1].start < start {
                        arr.entries[i - 1].active = false;
                    }
                    arr.entries[i].active = false;
                }
                continue;
            }
            if frame < start || (kind != 3 && frame >= start + arr.entries[i].length) {
                continue;
            }
            if kind > 3 {
                continue;
            }
            let name = arr.entries[i].name.clone();
            let Some(clip) = self.clips.get(&name) else { continue };
            let delta = frame - start;
            let local = if kind == 3 { delta % clip.frames.max(1) } else { delta };
            if clip.key_for(local).is_none() {
                continue;
            }
            out.push((name, clip.transform_at(local)));
            if i > 0 && arr.entries[i - 1].active
                && (2..=3).contains(&arr.entries[i - 1].kind)
            {
                arr.entries[i - 1].active = false;
            }
        }
        out
    }
}

/// Mutable clip-array state, kept across frames like `CVCXBGA`'s `0x34c`.
#[derive(Debug, Clone)]
pub struct ClipArray {
    pub entries: Vec<ClipEntry>,
}

#[derive(Debug, Clone)]
pub struct ClipEntry {
    pub active: bool,
    pub track: usize,
    pub start: u32,
    pub kind: u8,
    pub name: String,
    pub length: u32,
}
