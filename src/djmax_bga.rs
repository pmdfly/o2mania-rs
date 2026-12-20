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

#[derive(Debug, Clone, Copy)]
pub struct Transform {
    pub frame: u32,
    pub origin: [f32; 2],
    pub scale: [f32; 2],
    /// Four (x,y) corners relative to `origin`, as D3D vertices.
    pub quad: [f32; 8],
    pub alpha: f32,
}

impl Transform {
    pub fn default_at(frame: u32) -> Self {
        Self {
            frame,
            origin: [LOGICAL_W / 2.0, LOGICAL_H / 2.0],
            scale: [1.0, 1.0],
            quad: [-128.0, -128.0, 128.0, -128.0, -128.0, 128.0, 128.0, 128.0],
            alpha: 1.0,
        }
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
    /// The clip's sprite cycle, evenly spread over its length like the
    /// original's eight-frame loops (8 sprites over 799/800 frames).
    pub fn image_at(&self, frame: u32) -> Option<&str> {
        if self.images.is_empty() {
            return None;
        }
        let n = self.images.len() as u64;
        let f = frame.min(self.frames.saturating_sub(1)) as u64;
        let idx = (f.saturating_mul(n) / self.frames.max(1) as u64).min(n - 1) as usize;
        Some(&self.images[idx])
    }

    /// Transform at `frame`. The original drives its D3D quad by
    /// interpolating between the 0xf8 keyframes (readme 1.4.0 fixes a
    /// "image displacement" bug here); before the first and after the last
    /// key the nearest one is held.
    pub fn transform_at(&self, frame: u32) -> Transform {
        let Some(first) = self.keys.first() else {
            return Transform::default_at(frame);
        };
        if frame <= first.frame {
            let mut t = *first;
            t.frame = frame;
            return t;
        }
        let last = self.keys.last().unwrap();
        if frame >= last.frame {
            let mut t = *last;
            t.frame = frame;
            return t;
        }
        let i = self.keys.partition_point(|k| k.frame <= frame) - 1;
        let a = self.keys[i];
        let b = self.keys[i + 1];
        let span = (b.frame - a.frame).max(1) as f32;
        let u = ((frame - a.frame) as f32 / span).clamp(0.0, 1.0);
        let lerp = |x: f32, y: f32| x + (y - x) * u;
        let mut t = Transform::default_at(frame);
        for j in 0..2 {
            t.origin[j] = lerp(a.origin[j], b.origin[j]);
            t.scale[j] = lerp(a.scale[j], b.scale[j]);
        }
        for j in 0..8 {
            t.quad[j] = lerp(a.quad[j], b.quad[j]);
        }
        t.alpha = lerp(a.alpha, b.alpha);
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

/// A 0xf8 keyframe block: origin at +4/+8, scale at +0x14/+0x18, four
/// (x,y) quad vertices at +0x2c..+0x48, colour/alpha words near +0x64,
/// and an end-frame u32 in the last four bytes.
fn key_at(d: &[u8], p: usize, frames: u32, fallback: u32) -> Option<Transform> {
    if p + VCM_KEY_BLOCK > d.len() {
        return None;
    }
    let origin = [f32le(d, p + 4).ok()?, f32le(d, p + 8).ok()?];
    let scale = [f32le(d, p + 0x14).ok()?, f32le(d, p + 0x18).ok()?];
    let mut quad = [0f32; 8];
    for i in 0..8 {
        quad[i] = f32le(d, p + 0x2c + i * 4).ok()?;
    }
    if !origin.iter().chain(scale.iter()).chain(quad.iter())
        .all(|v| v.is_finite() && v.abs() <= 8192.0)
    {
        return None;
    }
    // Some blocks end with a frame stamp; otherwise spread blocks evenly.
    let tail = u32le(d, p + VCM_KEY_BLOCK - 4).ok()?;
    let frame = if tail > 0 && tail <= frames.saturating_add(1) { tail } else { fallback };
    let word = u32le(d, p + 0x64).ok().unwrap_or(255);
    let alpha = if word >= 1 && word <= 255 { word as f32 / 255.0 } else { 1.0 };
    Some(Transform { frame, origin, scale, quad, alpha })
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
    // Keyframe blocks live outside the image table, on a 0xf8 grid. Clips
    // with a header-adjacent table start their keys 8 bytes after it; clips
    // with a trailing table start them right after the header.
    let mut keys = Vec::new();
    let ranges = [
        (0x30usize, table_start),
        (table_end.saturating_add(8), d.len()),
    ];
    for (start, end) in ranges {
        let mut p = start;
        let mut index = 0usize;
        while p + VCM_KEY_BLOCK <= end {
            let fallback = (index as u64 * frames as u64 / 8).min(frames as u64) as u32;
            if let Some(k) = key_at(d, p, frames, fallback) {
                keys.push(k);
            }
            p += VCM_KEY_BLOCK;
            index += 1;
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

    /// Active clip on each track at a global frame: `(track, clip name,
    /// local frame, event kind)`. The last event on a track whose clip is
    /// still running wins, mirroring the original's ten cursor arrays.
    pub fn active(&self, frame: u32) -> Vec<(usize, &str, u32, u8)> {
        let mut out = Vec::new();
        for (track, t) in self.vcq.tracks.iter().enumerate() {
            let mut best: Option<(&VcqEvent, u32)> = None;
            for e in &t.events {
                if e.frame > frame {
                    break;
                }
                let Some(name) = e.clip.as_deref() else { continue };
                let Some(clip) = self.clips.get(name) else { continue };
                let local = frame - e.frame;
                if local < clip.frames && best.map_or(true, |(b, _)| e.frame >= b.frame) {
                    best = Some((e, local));
                }
            }
            if let Some((e, local)) = best {
                if let Some(name) = e.clip.as_deref() {
                    out.push((track, name, local, e.kind));
                }
            }
        }
        out
    }
}
