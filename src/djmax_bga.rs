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
//! `0x463ca0` consumes the same bytes as a *linear* scan from offset 0x10
//! (0x8c-stride vector via `0x466360`), so segment headers after the first
//! also land in the clip array as empty-name records; see `clip_array()`.
//! The timeline's frame axis is 60 frames per second of chart time, independent
//! of BPM: `0x45eb93` multiplies `0x4558b0`'s half-second position by
//! `[ebx+0x340]` (30.0, set by `0x45ea83`), and `0x4558b0` divides by the
//! music-rate word so the rate-scaled chart clock drives BGA, notes and
//! keysounds together. All nine shipped VCQ scripts end within a few seconds
//! of `60 * PlayTime` from `assets/di.csv` (BPM 108..155), which rules out a
//! per-beat frame axis. The `8699` frames / 146 s of the A.I pack is one.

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

fn u16le(d: &[u8], p: usize) -> Result<u16> {
    let b = d.get(p..p + 2).ok_or_else(|| parse_err("DJMAX BGA 脚本被截断"))?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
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
/// `0x410fdb` / `0x410ff2` feed them from +0xe4 / +0xe8 to `SetRenderState`
/// (0x13 / 0x14). The two device helpers only install (5,6) at `0x410190`
/// and (2,2) at `0x4101f0`, but the records carry their own words: the
/// shipped libraries also use (2,1) ONE/ZERO for opaque backdrops, (5,2)
/// SRCALPHA/ONE, (9,8) DESTCOLOR/INVDESTALPHA for multiplying gears, plus
/// a few (10,4), (4,2), (9,6), (5,5), (5,1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlendMode {
    pub src: u32,
    pub dest: u32,
}

impl BlendMode {
    pub const ALPHA: Self = Self { src: 5, dest: 6 };
    pub const ADD: Self = Self { src: 2, dest: 2 };

    /// The original's backbuffer alpha is 1: the opaque (2,1) backdrop
    /// writes alpha 255, and every following record keeps it at 255. So
    /// DESTALPHA=1 and INVDESTALPHA=0. This is what makes (9,8)
    /// DESTCOLOR/INVDESTALPHA evaluate to `dst * src` (black gear blades
    /// over the library background), as the original screenshot shows.
    const DA: f32 = 1.0;

    /// D3DBLEND in the original's d3d8types.h: ZERO=1, ONE=2,
    /// SRCCOLOR=3, INVSRCCOLOR=4, SRCALPHA=5, INVSRCALPHA=6,
    /// DESTALPHA=7, INVDESTALPHA=8, DESTCOLOR=9, INVDESTCOLOR=10,
    /// SRCALPHASAT=11, BOTHSRCALPHA=12, BOTHINVSRCALPHA=13.
    /// `sc` and `dc` are the source/destination colour channel in 0..1,
    /// `a` the source alpha. BOTHSRCALPHA / BOTHINVSRCALPHA are the legacy
    /// override forms: they set both factors and ignore `dest`.
    /// `out = src * fs + dst * fd`.
    pub fn factors(self, sc: f32, a: f32, dc: f32) -> (f32, f32) {
        let (src, dest) = self.effective();
        (Self::factor(src, sc, a, dc), Self::factor(dest, sc, a, dc))
    }

    /// True when neither factor depends on the channel's own colour, so
    /// `factors` can be called once per pixel instead of once per channel.
    pub fn channel_independent(self) -> bool {
        let (src, dest) = self.effective();
        !matches!(src, 3 | 4 | 9 | 10) && !matches!(dest, 3 | 4 | 9 | 10)
    }

    fn effective(self) -> (u32, u32) {
        match self.src {
            12 => (5, 6),  // BOTHSRCALPHA
            13 => (6, 5),  // BOTHINVSRCALPHA
            _ => (self.src, self.dest),
        }
    }

    fn factor(v: u32, sc: f32, a: f32, dc: f32) -> f32 {
        match v {
            1 => 0.0,
            2 => 1.0,
            3 => sc,
            4 => 1.0 - sc,
            5 => a,
            6 => 1.0 - a,
            7 => Self::DA,
            8 => 1.0 - Self::DA,
            9 => dc,
            10 => 1.0 - dc,
            11 => a.min(1.0 - Self::DA),
            _ => 0.0, // (0,0): end-of-clip sentinel, never drawn
        }
    }
}

pub fn blend_from(src: u32, dest: u32) -> BlendMode {
    BlendMode { src, dest }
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
    /// `0x45f15b` transforms the quad corners with no extra scale: the four
    /// words at +0x10..+0x1c are UV base values, not a scale factor. The
    /// field stays at [1, 1] because the original has no such channel.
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
    /// Per-draw SRCBLEND / DESTBLEND from the key's +0x70 / +0x74 words
    /// (see `BlendMode`). Discrete: `eval_at` keeps the active key's pair
    /// for its whole span.
    pub blend: BlendMode,
    /// `0x45ed34` tests bit 0 of the in-memory key record's +0x6 byte and
    /// skips the draw when it is clear. On disk that is byte +6 of the 0x7c
    /// key block (the third byte of its +4 u32).
    pub hidden: bool,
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
            blend: BlendMode::ALPHA,
            hidden: false,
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
        // `0x45f098`..`0x45f13e` convert each of the four colour words with
        // `fistp` (rounding control set to truncate at `0x45f21c`/`0x45f233`)
        // and pack them as A<<24|R<<16|G<<8|B. So 0.0 and denormal values
        // become byte 0, not 0xff: an all-zero colour word is a black draw,
        // and a zero alpha word is a transparent one. Both occur in the
        // shipped libraries.
        for i in 0..4 {
            let v = self.base[14 + i];
            self.color[i] = if v.is_finite() { v.trunc().clamp(0.0, 255.0) } else { 0.0 };
        }
        self.alpha = self.color[3] / 255.0;
    }

    /// Original evaluation: `value = base + slope * delta` on the active
    /// keyframe (`0x45ed5f`), not a lerp between two keyframes.
    pub fn eval_at(&self, delta: f32) -> Self {
        let mut t = *self;
        for j in 0..18 {
            t.base[j] = self.base[j] + self.slopes[j] * delta;
        }
        // `0x45eeea` / `0x45eef0` are plain `fmul [eax+0xdc]` / `fadd
        // [eax+0x5c]` / `fstp`: NaN propagates, with no finite-value guard.
        t.rotation = self.rotation + self.rotation_slope * delta;
        t.sync_from_base();
        t
    }
}

/// The `0x45f42c` jump table read from the PE is, by mode,
/// [0x45ef61, 0x45eff3, 0x45ef61, 0x45ef8f, 0x45ef8f, 0x45ef8f].
/// 0/2 -> 0x45ef61 (`0x45ef80` clamps to count-1), 3/4/5 -> 0x45ef8f
/// (`0x45efce` takes the remainder modulo count), 1 -> 0x45eff3, which
/// only pops the FPU stack and keeps the raw index with no upper check.
/// `0x45effa` clamps a negative index to 0 before `0x45f024` uses it.
pub fn image_index(raw: f32, count: usize, mode: u32) -> Option<usize> {
    if count == 0 || !raw.is_finite() {
        return None;
    }
    let i = if raw < 0.0 { 0 } else { raw as usize };
    match mode {
        0 | 2 => Some(i.min(count - 1)),
        3 | 4 | 5 => Some(i % count),
        1 => Some(i), // no upper check in the original; caller bounds-checks
        _ => None,
    }
}

/// One `0x463e00` segment of a `.vce`: `0x466430` appends each of them as a
/// 0x10-byte group on the clip object, and `0x45ec60` walks the group vector
/// every frame, drawing each group independently. A file with 10 segments
/// therefore produces up to 10 quads on the same frame.
#[derive(Debug, Clone)]
pub struct VcmGroup {
    pub images: Vec<String>,
    pub keys: Vec<Transform>,
}

#[derive(Debug, Clone)]
pub struct Vcm {
    pub fps: f64,
    pub frames: u32,
    /// Mirror of the first non-empty group, kept for direct clip inspection.
    pub images: Vec<String>,
    pub keys: Vec<Transform>,
    /// Every segment in file order, including empty ones.
    pub groups: Vec<VcmGroup>,
}

/// One record pushed by `0x460da0`, in clip-array order then group order.
#[derive(Debug, Clone)]
pub struct DrawRecord {
    pub clip: String,
    pub image: String,
    pub transform: Transform,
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
        // `0x45ef14` does `fild ebp` on the clip's local frame (already
        // reduced by start, and by the kind-3 loop length at `0x45eca0`).
        // There is no clamp to `frames - 1` here.
        let f = frame as f32;
        let Some(k) = self.key_for(frame) else {
            return None;
        };
        let raw = if k.has_slopes {
            f * k.image_step + k.image_base
        } else {
            k.image_base
        };
        let idx = image_index(raw, n, if k.has_slopes { k.image_mode } else { 0 })?;
        self.images.get(idx).map(String::as_str)
    }

    /// Last key at or before `frame` in the first non-empty group. This is a
    /// convenience view of a clip's key span; the original's per-frame
    /// schedule (including its `0x45ece9` upper bound) is `group_key_for`,
    /// used by `Timeline::records_at`.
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

/// The loader (`0x463f80`) copies one 0x7c key block into the front of a
/// 0xfc in-memory record, then a 4-byte flag, then an optional 0x7c slope
/// block. So an in-memory offset below +0x7c is exactly the key block's
/// offset, and one at or above +0x80 is the slope block's `off - 0x80`.
/// `0x45ecd9` indexes those records with `imul $0xfc`.
fn key_at(d: &[u8], b: usize, paired: bool) -> Option<Transform> {
    if b + 0x7c > d.len() || (paired && b + VCM_KEY_BLOCK > d.len()) {
        return None;
    }
    let m = |off: usize| b + off;
    let mut base = [0f32; 18];
    // 6 words at +0x8, 8 quad coords at +0x30, 4 colours at +0x60.
    for i in 0..6 { base[i] = f32le(d, m(0x8) + i * 4).ok()?; }
    for i in 0..8 { base[6 + i] = f32le(d, m(0x30) + i * 4).ok()?; }
    for i in 0..4 { base[14 + i] = f32le(d, m(0x60) + i * 4).ok()?; }
    // The block's first u32 is its frame stamp (0,1,2,... in the shipped
    // one-key-per-frame libraries); `0x463f99` uses the *next* block's
    // +4 u16 == 1 to decide whether a slope block follows.
    let stamp = u32le(d, b).ok()?;
    let frame = stamp;
    // The in-memory record inserts a 4-byte +0x7c flag between the key
    // block and the slope block; `0x463f75` sets it to 0 and `0x463fa3`
    // to 1 exactly when a slope block was appended. It is not a field in
    // the file. `0x45ed42` reads it for `base + slope*delta`, and
    // `0x45ef06` gates the image-cycle driver on the same flag.
    let has_slopes = paired;
    let mut slopes = [0f32; 18];
    if has_slopes {
        // In-memory +0x88 etc. live in the slope block at `off - 0x80`.
        let s = |off: usize| b + VCM_KEY_BLOCK / 2 + (off - 0x80);
        for i in 0..6 { slopes[i] = f32le(d, s(0x88) + i * 4).unwrap_or(0.0); }
        for i in 0..8 { slopes[6 + i] = f32le(d, s(0xb0) + i * 4).unwrap_or(0.0); }
        for i in 0..4 { slopes[14 + i] = f32le(d, s(0xe0) + i * 4).unwrap_or(0.0); }
    }
    let mut t = Transform::default_at(frame);
    t.base = base;
    t.slopes = slopes;
    t.has_slopes = has_slopes;
    t.sync_from_base();
    // +0x5c is the rotation in degrees (0x45f04a -> /180*pi -> sin/cos),
    // +0xdc its per-frame slope (0x45eeea). It is not one of the 18 base
    // channels and must survive sync_from_base() untouched.
    // `0x45f04a` divides +0x5c by 180 and multiplies by pi; `0x45eeea`
    // evaluates it as base + slope(+0xdc) * delta. No magnitude guard.
    t.rotation = f32le(d, m(0x5c)).unwrap_or(0.0);
    t.rotation_slope = if has_slopes {
        f32le(d, b + VCM_KEY_BLOCK / 2 + (0xdc - 0x80)).unwrap_or(0.0)
    } else { 0.0 };
    // 0x45ed7e / 0x45ed92 copy in-memory +0x70 (SRCBLEND) and +0x74
    // (DESTBLEND) into the draw record; 0x410fdb / 0x410ff2 feed them from
    // +0xe4 / +0xe8 to SetRenderState. Real clips carry several D3DBLEND
    // pairs, not just the two device presets; see `BlendMode`.
    t.blend = blend_from(u32le(d, m(0x70)).unwrap_or(5), u32le(d, m(0x74)).unwrap_or(6));
    // `0x45ed34` tests bit 0 of key record +0x6 and skips the draw if clear.
    t.hidden = d.get(b + 6).copied().unwrap_or(1) & 1 == 0;
    // +0x50 image base, +0x54 loop mode, +0x58 per-frame step.
    t.image_base = f32le(d, m(0x50)).unwrap_or(0.0);
    t.image_mode = u32le(d, m(0x54)).unwrap_or(0);
    t.image_step = f32le(d, m(0x58)).unwrap_or(0.0);
    Some(t)
}

/// Parse an already-decrypted `VCMF` clip. `0x413300` decides the XOR stream
/// from the resource name (`.vce` / `.vci` -> `0x412ac0`, starting at table
/// index 0xed from byte 8; `.vc` starts 9 indices later), and `0x413341`
/// applies it in the resource-loading layer before `0x463da0` ever sees the
/// bytes. So decryption is not part of parsing and there is no second,
/// header-sanity guess at which form a clip is in.
pub fn parse_vcm(raw: &[u8]) -> Result<Vcm> {
    vcm_fields(raw)
}

fn vcm_fields(d: &[u8]) -> Result<Vcm> {
    if d.get(0..4) != Some(&b"VCMF"[..]) {
        return Err(Error::Unsupported("不是 VCMF 视觉剪辑".into()));
    }
    // `0x463da0` copies the first 0x18 bytes into the clip object without
    // validating them; `0x45ec21` / `0x45eca0` use the +0x10 word as the
    // kind-2 span and kind-3 loop modulus. The +0x0c fps word is metadata
    // only: `0x45eb93` uses its own 30.0 constant instead.
    let fps = u32le(d, 0x0c)? as f64;
    let frames = u32le(d, 0x10)?;
    // `0x463da0` copies the first 0x18 bytes into the clip object and starts
    // `ebx` at `data + 0x18`; `0x46400d` loops while `ebx - data < size`.
    // Each `0x463e00` iteration is one group: `0x463e02` reads the image
    // count (0 -> skip 0xc bytes, else 0x8c-byte name records), then
    // `0x463ede` reads the 0x7c key-block count. `0x463ff5` appends the
    // group to the clip's vector even when both counts are zero.
    let mut groups = Vec::new();
    let mut p = 0x18;
    while p < d.len() {
        let declared = u32le(d, p).unwrap_or(0) as usize;
        p += 4;
        let images = if declared == 0 {
            p += 0xc;
            Vec::new()
        } else {
            let count = declared.min(d.len().saturating_sub(p) / VCM_NAME_RECORD);
            let names = (0..count)
                .map(|i| field_name(&d[p + i * VCM_NAME_RECORD..p + i * VCM_NAME_RECORD + 0x80]))
                .collect::<Vec<_>>();
            p += count * VCM_NAME_RECORD;
            names
        };
        if p + 4 > d.len() {
            break;
        }
        let nblocks = u32le(d, p).unwrap_or(0) as usize;
        p += 4;
        let blocks = nblocks.min(d.len().saturating_sub(p) / 0x7c);
        let mut keys = Vec::new();
        let mut block = 0usize;
        while block < blocks {
            let b = p + block * 0x7c;
            // `0x463f82` only looks at the next block while there is one;
            // `0x463f99` pairs it when its +4 u16 == 1.
            let paired = block + 1 < blocks && b + VCM_KEY_BLOCK <= d.len()
                && u16le(d, b + 0x7c + 4).unwrap_or(0) == 1;
            if let Some(k) = key_at(d, b, paired) {
                keys.push(k);
            }
            block += if paired { 2 } else { 1 };
        }
        // `0x463f80` pushes records in file order into the group's vector;
        // `0x45ed01` scans that vector linearly. No sort or dedup happens.
        p += blocks * 0x7c;
        groups.push(VcmGroup { images, keys });
    }
    let first = groups.iter().find(|g| !g.images.is_empty() || !g.keys.is_empty());
    let images = first.map(|g| g.images.clone()).unwrap_or_default();
    let keys = first.map(|g| g.keys.clone()).unwrap_or_default();
    Ok(Vcm { fps: if fps > 0.0 { fps } else { FPS }, frames, images, keys, groups })
}

/// The active key inside one group: `0x45ecc5` gives a one-key group its own
/// branch (`0x45eccd`) that draws only on the exact stamp; with two or more
/// keys `0x45ecd9`..`0x45ed2e` scan linearly for the last key at or before
/// `frame` and `0x45ece9` skips past the last stamp.
fn group_key_for(g: &VcmGroup, frame: u32) -> Option<&Transform> {
    let keys = &g.keys;
    if keys.is_empty() {
        return None; // 0x45ecba
    }
    if keys.len() == 1 {
        return (keys[0].frame == frame).then_some(&keys[0]); // 0x45eccd
    }
    if frame < keys[0].frame || frame > keys.last()?.frame {
        return None; // 0x45ecd9 / 0x45ece9
    }
    // `0x45ed01` scans adjacent stamps for the first i with
    // `keys[i].frame <= frame < keys[i+1].frame`, else uses the last key.
    // On the loader's file order (non-decreasing stamps, duplicates kept)
    // that is exactly "the last key at or before frame".
    let i = keys.partition_point(|k| k.frame <= frame);
    if i == 0 { None } else { keys.get(i - 1) }
}

fn group_transform_at(g: &VcmGroup, frame: u32) -> Option<Transform> {
    let k = group_key_for(g, frame)?;
    let mut t = k.eval_at(frame.saturating_sub(k.frame) as f32);
    t.frame = frame;
    Some(t)
}

/// `0x45ef06`..`0x45f024`: the active key's +0x7c flag gates the image cycle;
/// when clear the still-live +0x50 image base is used directly. The raw index
/// is clamped at >= 0 by `0x45effa` and fed through `0x45f42c`'s loop modes.
fn group_image_at(g: &VcmGroup, frame: u32) -> Option<&str> {
    let k = group_key_for(g, frame)?;
    let raw = if k.has_slopes { frame as f32 * k.image_step + k.image_base } else { k.image_base };
    let idx = image_index(raw, g.images.len(), if k.has_slopes { k.image_mode } else { 0 })?;
    g.images.get(idx).map(String::as_str)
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

    /// The flat clip array `[this+0x34c]` built by `0x45f5e0`:
    /// `0x463ca0` copies the first 0x10 bytes of the VCQ into the object
    /// header and then scans the file linearly from offset 0x10, pushing
    /// every 8-byte record header (plus its 0x80-byte name when kind is 2/3)
    /// into a 0x8c-stride vector via `0x466360` (plain push_back, no sort).
    /// That linear scan also picks up the *segment headers* `(param, count)`
    /// of segments 1..9 as ordinary records: their name field is empty, so
    /// `0x45f6f0` finds no `.vce` and `0x45fc89` still appends an entry with
    /// no groups. `0x45f550` creates each entry with active=1.
    ///
    /// Those head entries are the reason `0x45ec8c` can clear just `i-1`:
    /// its guard requires `2 <= prev.kind <= 3` and `prev.active == 1`,
    /// while a head entry carries `kind = count` (0 or >3 in real scripts),
    /// never draws (no clip -> `0x45ec52` skips it), and therefore separates
    /// one track's last clip from the next track's first clip. Without them
    /// the first clip of a later track deactivates a *future* clip of the
    /// previous track (e.g. Baram's `twilight.vce` at f=1739 killing
    /// `end.vce` at f=5939), and the ending scene never plays.
    ///
    /// `0x45eb50` walks this array *every frame* and clears entries' active
    /// bytes in place -- the schedule is stateful, not a pure "last event per
    /// track wins" query. `0x463da0` copies the VCE's first 0x18 header
    /// bytes into the clip object at `entry+4`, so `entry+0x14` is exactly
    /// the VCE's +0x10 `frames` word -- the length `0x45ec21` uses for kind 2
    /// and the modulus `0x45eca0` uses for kind 3.
    pub fn clip_array(&self) -> ClipArray {
        let mut entries = Vec::new();
        for (track, t) in self.vcq.tracks.iter().enumerate() {
            // 0x463ca0 starts at file offset 0x10, so the first segment
            // header was consumed as object-header bytes and is not a
            // record. Every later one is: (param, count) becomes a record
            // with an empty name and kind = count (u8 here; clipping a
            // count > 255 still leaves kind > 3, which 0x45ec1c skips).
            if track > 0 {
                let kind = t.events.len().min(u8::MAX as usize) as u8;
                entries.push(ClipEntry {
                    active: true, track, start: 0, kind, name: String::new(), length: 1,
                });
            }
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
    /// `0x460da0` would push, in clip-array order then group order.
    /// Mirrors `0x45eb50`:
    /// - kind 1 clears itself and the preceding entry (`0x45ebfd`), when the
    ///   preceding entry started earlier (`cmp [eax+0x34],ecx; jae`);
    /// - kind 2/3 need `frame >= start`, `kind 2` also `frame < start+len`;
    ///   `[esi+0x14]` is the clip object's VCE-header `frames` word;
    /// - `0x45ec52` skips an entry whose group vector is empty;
    /// - `0x45ec60` walks every group, pushing one quad per group that has an
    ///   active, non-hidden key (`0x45ed34` tests key +0x6 bit 0);
    /// - `0x45ec8c` clears the preceding array entry as soon as the group
    ///   loop starts, not only after a successful draw.
    pub fn records_at(&self, arr: &mut ClipArray, frame: u32) -> Vec<DrawRecord> {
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
            if clip.groups.is_empty() {
                continue;
            }
            if i > 0 && arr.entries[i - 1].active
                && (2..=3).contains(&arr.entries[i - 1].kind)
            {
                arr.entries[i - 1].active = false;
            }
            for g in &clip.groups {
                let Some(key) = group_key_for(g, local) else { continue };
                if key.hidden {
                    continue;
                }
                let Some(t) = group_transform_at(g, local) else { continue };
                // `0x45f042` still draws the quad when the group has no image;
                // only the texture slot stays empty.
                let image = group_image_at(g, local).unwrap_or("").to_string();
                out.push(DrawRecord { clip: name.clone(), image, transform: t });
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
