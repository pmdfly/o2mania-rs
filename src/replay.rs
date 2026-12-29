//! Replay: deterministic input replay, NOT a result log.
//!
//! The decoded payload is an absolute-chart-time input edge stream (stored as
//! relative microsecond deltas). The engine's `Play::advance_to(t)` consumes
//! a deterministic point queue, so the same event stream produces identical
//! per-zone results at 60, 300 or 1100 Hz; no per-render-frame clock axis
//! (`now_ms`) is stored.
//!
//! Event timestamps are integer microseconds relative to chart zero, encoded
//! as ULEB128 deltas from the previous event (osu! `.osr` uses integer
//! millisecond deltas; 1100 Hz puts a frame at 0.909 ms, which millisecond
//! quantisation would visibly distort).
//!
//! The CRC32 at the end covers the header and every segment. It is a checksum
//! for "verify and refuse a modified file", not a signature: a local game has
//! no trusted private key, so it cannot provide cryptographic tamper-proofing.

use crate::error::{parse_err, Result};

pub const MAGIC: &[u8; 8] = b"O2RPLY\0\0";
/// v2: `ZoneEnv` carries the song format, so the default display name
/// can omit the difficulty bracket for formats without EX/NM/HD.
pub const VERSION: u32 = 2;
/// Display-name and player-name limits are in characters, not bytes: they only
/// protect the on-screen layout, so CJK counts the same as ASCII.
pub const MAX_DISPLAY_NAME: usize = 64;
pub const MAX_PLAYER_NAME: usize = 32;
/// Maximum number of zones (double play has two; BMS channels 11..17 / 21..27).
pub const MAX_ZONES: usize = 2;
pub const MAX_EVENTS: usize = 8_000_000;
pub const MAX_SEGMENTS: usize = 8;
pub const MAX_REPLAY_BYTES: usize = 256 * 1024 * 1024;

const SEG_ENV: u8 = 1;
const SEG_CHART: u8 = 2;
const SEG_EVENTS: u8 = 3;
const SEG_LANES: u8 = 4;
const SEG_RESOURCES: u8 = 5;

const CRC32_TABLE: &[u8] = include_bytes!("../assets/xip2/crc32.bin");

pub fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for &b in data {
        let i = ((c ^ b as u32) & 0xff) as usize;
        c = (c >> 8) ^ u32::from_le_bytes([
            CRC32_TABLE[i * 4],
            CRC32_TABLE[i * 4 + 1],
            CRC32_TABLE[i * 4 + 2],
            CRC32_TABLE[i * 4 + 3],
        ]);
    }
    !c
}

/// A compact snapshot of the original run's result. Shown in the replay
/// detail panel and available for the end-to-end result check; it never
/// drives playback, since the judge recomputes every judgement from the event
/// stream. O2Jam has three grades and Mania ten, so only grade-independent
/// counters are stored here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReplayResult {
    pub score: u32,
    pub max_combo: u32,
    pub miss: u32,
    /// Accuracy in 1/10000 units, so integer comparison avoids f64 equality issues.
    pub accuracy_e4: u32,
    pub judge_mode: u8,
    pub judge_difficulty: u8,
}

/// One zone's frozen opening state. `random_seed` is the BMS `#RANDOM` /
/// `#SWITCH` branch seed (0 = option off) and `random_perm` the actual OJN
/// column permutation; `Play::new` consumes both instead of rolling fresh
/// values. All fields are applied by `game::apply_replay_env` before the
/// deterministic point queue is rebuilt.
#[derive(Debug, Clone, PartialEq)]
pub struct ZoneEnv {
    pub zone: u8,
    pub lane_first: u8,
    pub lane_count: u8,
    pub key_count: u8,
    pub judge_mode: u8,
    pub judge_difficulty: u8,
    /// Chart difficulty segment (0 easy / 1 normal / 2 hard) and its level,
    /// needed by the default display-name formula and the results screen.
    pub difficulty: u8,
    pub level: u8,
    /// `SongFormat::index()`: 0 = O2JAM (has EX/NM/HD sections), anything
    /// else has no chart difficulty. Recorded so a replay scanned later can
    /// name itself without guessing from the chart path.
    pub format: u8,
    pub offset_ms: f64,
    pub music_gear: u8,
    pub scroll_speed: f32,
    pub random_seed: u64,
    pub random_perm: [u8; 7],
    pub note_fx: u8,
    pub fx_lane_factor: [f32; 7],
    pub survival: bool,
    pub start_life: i32,
    pub set_index: u16,
    pub set_total: u16,
    pub seg_start: f64,
    pub seg_end: f64,
    pub sel_once: bool,
    pub result: ReplayResult,
}

impl Default for ZoneEnv {
    fn default() -> Self {
        Self {
            zone: 0, lane_first: 0, lane_count: 7, key_count: 7,
            judge_mode: 0, judge_difficulty: 0, difficulty: 0, level: 1,
            format: 0,
            offset_ms: 0.0,
            music_gear: 10, scroll_speed: 1.0, random_seed: 0,
            random_perm: [0, 1, 2, 3, 4, 5, 6], note_fx: 0,
            fx_lane_factor: [1.0; 7], survival: false, start_life: 1000,
            set_index: 0, set_total: 0, seg_start: -1.0, seg_end: -1.0,
            sel_once: false, result: ReplayResult::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChartIdentity {
    /// Path relative to the resource-manifest root; never an absolute path.
    pub rel_path: String,
    pub size: u64,
    pub mtime_ns: u64,
    /// 16-byte content fingerprint: size + CRC32 of the head and tail 4 KiB.
    pub fingerprint: [u8; 16],
    /// Generated chart: the `#WAV01` source audio, relative to the same root.
    pub source_audio: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResourceEntry {
    pub rel_path: String,
    pub size: u64,
    pub mtime_ns: u64,
}

/// One input edge. `t_us` is absolute chart microseconds; only the delta is
/// written to disk. `zone` follows BMS channel groups: 0 = 11..17 (1P),
/// 1 = 21..27 (2P). Single play is always zone 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayEvent {
    pub t_us: u64,
    pub zone: u8,
    pub lane: u8,
    pub down: bool,
}

/// A per-zone `lane_down` snapshot change. Stored for the format contract;
/// playback does not consume it yet (see `game::advance_to`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaneSnapshot {
    pub t_us: u64,
    pub zone: u8,
    pub mask: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReplayFile {
    pub created_unix_ms: u64,
    pub duration_ms: f64,
    pub zone_count: u8,
    /// Content identifier of the replay this run challenged, or all zeros.
    pub challenge_source: [u8; 16],
    pub display_name: String,
    pub player_name: String,
    pub env: Vec<ZoneEnv>,
    pub chart: ChartIdentity,
    pub events: Vec<ReplayEvent>,
    pub lane_snapshots: Vec<LaneSnapshot>,
    /// Optional: only present when exported with songs/charts included.
    pub resources: Vec<ResourceEntry>,
}

impl Default for ReplayFile {
    fn default() -> Self {
        Self {
            created_unix_ms: 0, duration_ms: 0.0, zone_count: 1,
            challenge_source: [0; 16], display_name: String::new(),
            player_name: String::new(), env: vec![ZoneEnv::default()],
            chart: ChartIdentity::default(), events: Vec::new(),
            lane_snapshots: Vec::new(), resources: Vec::new(),
        }
    }
}

/// `标题|难度|Lv.等级|键数键|判定类型判定-判定难度| - 分数 - 玩家名`。
/// `difficulty` is `None` for formats with no EX/NM/HD sections (BMS, DJMAX,
/// VOS, generated charts); that field is then omitted entirely.
/// `key_count` is the visible-lane count of the frozen env (3 / 5 / 7), so a
/// 7-key chart played in 5-key mode reads `5键`, not `7键`.
/// The player name and its separator are omitted when the player name is empty.
pub fn default_display_name(
    title: &str, difficulty: Option<&str>, level: u32, key_count: u32,
    judge_mode: &str, judge_difficulty: &str, score: u32, player: &str,
) -> String {
    let d = difficulty.map(|x| format!("{x}|")).unwrap_or_default();
    let mut s = format!(
        "{title}|{d}Lv.{level}|{key_count}键|{judge_mode}判定-{judge_difficulty}| - {score}");
    if !player.trim().is_empty() {
        s.push_str(" - ");
        s.push_str(player.trim());
    }
    s
}

/// Labels for `default_display_name`. The save path and the scan fallback
/// both call these, so an empty display name is filled in exactly as a saved
/// one (the old paths disagreed: Debug names / uppercase / numeric indices).
pub fn difficulty_label(i: u8) -> &'static str {
    crate::ojn::Difficulty::ALL[i as usize % 3].label()
}
pub fn judge_mode_label(i: u8) -> &'static str {
    crate::judge::JudgeMode::from_index(i as usize).label()
}
pub fn judge_diff_label(i: u8) -> &'static str {
    crate::judge::JudgeDifficulty::from_index(i as usize).label()
}

pub fn trim_name(s: &str, max: usize) -> String {
    s.trim().chars().take(max).collect()
}

// ---------- little-endian writer / ULEB128 ----------

fn put_u8(v: &mut Vec<u8>, x: u8) { v.push(x); }
fn put_u32(v: &mut Vec<u8>, x: u32) { v.extend_from_slice(&x.to_le_bytes()); }
fn put_u64(v: &mut Vec<u8>, x: u64) { v.extend_from_slice(&x.to_le_bytes()); }
fn put_f64(v: &mut Vec<u8>, x: f64) { v.extend_from_slice(&x.to_le_bytes()); }
fn put_f32(v: &mut Vec<u8>, x: f32) { v.extend_from_slice(&x.to_le_bytes()); }
fn put_str(v: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    put_u32(v, b.len() as u32);
    v.extend_from_slice(b);
}
fn put_varint(v: &mut Vec<u8>, mut x: u64) {
    loop {
        let b = (x & 0x7f) as u8;
        x >>= 7;
        if x == 0 { v.push(b); break; } else { v.push(b | 0x80); }
    }
}

struct Cur<'a> { d: &'a [u8], p: usize }
impl<'a> Cur<'a> {
    fn new(d: &'a [u8]) -> Self { Self { d, p: 0 } }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let e = self.p.checked_add(n).filter(|&e| e <= self.d.len())
            .ok_or_else(|| parse_err("truncated replay segment"))?;
        let s = &self.d[self.p..e]; self.p = e; Ok(s)
    }
    fn u8(&mut self) -> Result<u8> { Ok(self.take(1)?[0]) }
    fn u32(&mut self) -> Result<u32> {
        let b: [u8; 4] = self.take(4)?.try_into().unwrap(); Ok(u32::from_le_bytes(b))
    }
    fn u64(&mut self) -> Result<u64> {
        let b: [u8; 8] = self.take(8)?.try_into().unwrap(); Ok(u64::from_le_bytes(b))
    }
    fn f64(&mut self) -> Result<f64> {
        let b: [u8; 8] = self.take(8)?.try_into().unwrap(); Ok(f64::from_le_bytes(b))
    }
    fn f32(&mut self) -> Result<f32> {
        let b: [u8; 4] = self.take(4)?.try_into().unwrap(); Ok(f32::from_le_bytes(b))
    }
    fn str(&mut self) -> Result<String> {
        let n = self.u32()? as usize;
        if n > self.d.len().saturating_sub(self.p) {
            return Err(parse_err("replay string length out of bounds"));
        }
        let b = self.take(n)?;
        Ok(String::from_utf8_lossy(b).into_owned())
    }
    fn varint(&mut self) -> Result<u64> {
        let mut x = 0u64;
        for i in 0..10 {
            let b = self.u8()?;
            x |= ((b & 0x7f) as u64) << (7 * i);
            if b & 0x80 == 0 { return Ok(x); }
        }
        Err(parse_err("malformed ULEB128 in replay event stream"))
    }
}

fn packed(zone: u8, lane: u8, down: bool) -> u8 {
    ((zone & 0x3) << 5) | ((lane & 0x7) << 1) | u8::from(down)
}
fn unpack(b: u8) -> (u8, u8, bool) {
    ((b >> 5) & 0x3, (b >> 1) & 0x7, b & 1 != 0)
}

fn seg_env(v: &mut Vec<u8>, env: &[ZoneEnv]) {
    put_u8(v, env.len() as u8);
    for z in env {
        put_u8(v, z.zone); put_u8(v, z.lane_first); put_u8(v, z.lane_count);
        put_u8(v, z.key_count); put_u8(v, z.judge_mode); put_u8(v, z.judge_difficulty);
        put_u8(v, z.difficulty); put_u8(v, z.level); put_u8(v, z.format);
        put_f64(v, z.offset_ms); put_u8(v, z.music_gear); put_f32(v, z.scroll_speed);
        put_u64(v, z.random_seed);
        for &x in &z.random_perm { put_u8(v, x); }
        put_u8(v, z.note_fx);
        for &x in &z.fx_lane_factor { put_f32(v, x); }
        put_u8(v, u8::from(z.survival));
        put_u32(v, z.start_life as u32);
        put_u32(v, z.set_index as u32); put_u32(v, z.set_total as u32);
        put_f64(v, z.seg_start); put_f64(v, z.seg_end);
        put_u8(v, u8::from(z.sel_once));
        let r = z.result;
        put_u32(v, r.score); put_u32(v, r.max_combo); put_u32(v, r.miss);
        put_u32(v, r.accuracy_e4);
        put_u8(v, r.judge_mode); put_u8(v, r.judge_difficulty);
    }
}

fn parse_env(c: &mut Cur<'_>) -> Result<Vec<ZoneEnv>> {
    let n = c.u8()? as usize;
    if n == 0 || n > MAX_ZONES { return Err(parse_err("bad zone count in replay")); }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let mut z = ZoneEnv::default();
        z.zone = c.u8()?; z.lane_first = c.u8()?; z.lane_count = c.u8()?;
        z.key_count = c.u8()?; z.judge_mode = c.u8()?; z.judge_difficulty = c.u8()?;
        z.difficulty = c.u8()?; z.level = c.u8()?; z.format = c.u8()?;
        z.offset_ms = c.f64()?; z.music_gear = c.u8()?; z.scroll_speed = c.f32()?;
        z.random_seed = c.u64()?;
        for x in &mut z.random_perm { *x = c.u8()?; }
        z.note_fx = c.u8()?;
        for x in &mut z.fx_lane_factor { *x = c.f32()?; }
        z.survival = c.u8()? != 0;
        z.start_life = c.u32()? as i32;
        z.set_index = c.u32()? as u16; z.set_total = c.u32()? as u16;
        z.seg_start = c.f64()?; z.seg_end = c.f64()?;
        z.sel_once = c.u8()? != 0;
        let r = &mut z.result;
        r.score = c.u32()?; r.max_combo = c.u32()?;
        r.miss = c.u32()?; r.accuracy_e4 = c.u32()?;
        r.judge_mode = c.u8()?; r.judge_difficulty = c.u8()?;
        out.push(z);
    }
    Ok(out)
}

fn seg_chart(v: &mut Vec<u8>, ch: &ChartIdentity) {
    put_str(v, &ch.rel_path); put_u64(v, ch.size); put_u64(v, ch.mtime_ns);
    v.extend_from_slice(&ch.fingerprint);
    put_str(v, &ch.source_audio);
}
fn parse_chart(c: &mut Cur<'_>) -> Result<ChartIdentity> {
    let mut ch = ChartIdentity::default();
    ch.rel_path = c.str()?; ch.size = c.u64()?; ch.mtime_ns = c.u64()?;
    let f: [u8; 16] = c.take(16)?.try_into().unwrap(); ch.fingerprint = f;
    ch.source_audio = c.str()?;
    Ok(ch)
}

fn seg_events(v: &mut Vec<u8>, events: &[ReplayEvent]) {
    put_u32(v, events.len() as u32);
    let mut prev = 0u64;
    for e in events {
        put_varint(v, e.t_us.saturating_sub(prev));
        prev = e.t_us;
        put_u8(v, packed(e.zone, e.lane, e.down));
    }
}
fn parse_events(c: &mut Cur<'_>) -> Result<Vec<ReplayEvent>> {
    let n = c.u32()? as usize;
    if n > MAX_EVENTS { return Err(parse_err("too many replay events")); }
    let mut out = Vec::with_capacity(n.min(65536));
    let mut t = 0u64;
    for _ in 0..n {
        t = t.checked_add(c.varint()?).ok_or_else(|| parse_err("replay event time overflow"))?;
        let (zone, lane, down) = unpack(c.u8()?);
        if lane >= 7 { return Err(parse_err("replay lane out of range")); }
        out.push(ReplayEvent { t_us: t, zone, lane, down });
    }
    Ok(out)
}

fn seg_lanes(v: &mut Vec<u8>, snaps: &[LaneSnapshot]) {
    put_u32(v, snaps.len() as u32);
    let mut prev = 0u64;
    for s in snaps {
        put_varint(v, s.t_us.saturating_sub(prev));
        prev = s.t_us;
        put_u8(v, ((s.zone & 0x3) << 7) | (s.mask & 0x7f));
    }
}
fn parse_lanes(c: &mut Cur<'_>) -> Result<Vec<LaneSnapshot>> {
    let n = c.u32()? as usize;
    if n > MAX_EVENTS { return Err(parse_err("too many lane snapshots")); }
    let mut out = Vec::with_capacity(n.min(65536));
    let mut t = 0u64;
    for _ in 0..n {
        t = t.checked_add(c.varint()?).ok_or_else(|| parse_err("lane snapshot time overflow"))?;
        let b = c.u8()?;
        out.push(LaneSnapshot { t_us: t, zone: (b >> 7) & 0x3, mask: b & 0x7f });
    }
    Ok(out)
}

fn seg_resources(v: &mut Vec<u8>, r: &[ResourceEntry]) {
    put_u32(v, r.len() as u32);
    for e in r {
        put_str(v, &e.rel_path); put_u64(v, e.size); put_u64(v, e.mtime_ns);
    }
}
fn parse_resources(c: &mut Cur<'_>) -> Result<Vec<ResourceEntry>> {
    let n = c.u32()? as usize;
    if n > 100_000 { return Err(parse_err("too many resource entries")); }
    let mut out = Vec::with_capacity(n.min(4096));
    for _ in 0..n {
        let rel_path = c.str()?;
        if rel_path.starts_with('/') || rel_path.starts_with('\\')
            || rel_path.contains("..") || rel_path.contains(':') {
            return Err(parse_err("unsafe resource path in replay manifest"));
        }
        out.push(ResourceEntry { rel_path, size: c.u64()?, mtime_ns: c.u64()? });
    }
    Ok(out)
}

/// Build the header + segment table + payload, then append CRC32 of all of it.
pub fn encode(r: &ReplayFile) -> Result<Vec<u8>> {
    if r.env.len() != r.zone_count as usize || r.zone_count == 0
        || r.zone_count as usize > MAX_ZONES {
        return Err(parse_err("zone_count does not match environment snapshots"));
    }
    if r.events.len() > MAX_EVENTS { return Err(parse_err("too many replay events")); }
    let mut h = Vec::new();
    h.extend_from_slice(MAGIC);
    put_u32(&mut h, VERSION);
    put_u32(&mut h, 0); // header_len patched below
    put_u64(&mut h, r.created_unix_ms);
    put_f64(&mut h, r.duration_ms);
    put_u32(&mut h, r.events.len() as u32);
    put_u8(&mut h, r.zone_count);
    h.extend_from_slice(&r.challenge_source);
    put_str(&mut h, &r.display_name);
    put_str(&mut h, &r.player_name);

    let mut segs: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut b = Vec::new(); seg_env(&mut b, &r.env); segs.push((SEG_ENV, b));
    let mut b = Vec::new(); seg_chart(&mut b, &r.chart); segs.push((SEG_CHART, b));
    let mut b = Vec::new(); seg_events(&mut b, &r.events); segs.push((SEG_EVENTS, b));
    let mut b = Vec::new(); seg_lanes(&mut b, &r.lane_snapshots); segs.push((SEG_LANES, b));
    if !r.resources.is_empty() {
        let mut b = Vec::new(); seg_resources(&mut b, &r.resources);
        segs.push((SEG_RESOURCES, b));
    }
    put_u8(&mut h, segs.len() as u8);
    for (id, body) in &segs {
        put_u8(&mut h, *id);
        put_u32(&mut h, body.len() as u32);
    }
    // header_len covers the fixed header AND the segment table: decode checks
    // its cursor against it after consuming the table.
    let hl = h.len() as u32;
    h[12..16].copy_from_slice(&hl.to_le_bytes());
    for (_, body) in &segs { h.extend_from_slice(body); }
    let crc = crc32(&h);
    put_u32(&mut h, crc);
    if h.len() > MAX_REPLAY_BYTES { return Err(parse_err("replay too large")); }
    Ok(h)
}

/// Verify structure and checksum, then decode. Any failure refuses the file.
pub fn decode(data: &[u8]) -> Result<ReplayFile> {
    if data.len() < 20 || data.len() > MAX_REPLAY_BYTES {
        return Err(parse_err("bad replay size"));
    }
    if &data[0..8] != MAGIC { return Err(parse_err("bad replay magic")); }
    let body = &data[..data.len() - 4];
    let want = u32::from_le_bytes(data[data.len() - 4..].try_into().unwrap());
    if crc32(body) != want { return Err(parse_err("replay checksum mismatch")); }
    let mut c = Cur::new(body);
    c.take(8)?;
    let ver = c.u32()?;
    if ver != VERSION { return Err(parse_err("unsupported replay version")); }
    let hl = c.u32()? as usize;
    if hl > body.len() { return Err(parse_err("bad replay header length")); }
    let mut r = ReplayFile::default();
    r.created_unix_ms = c.u64()?;
    r.duration_ms = c.f64()?;
    let ev_count = c.u32()? as usize;
    if ev_count > MAX_EVENTS { return Err(parse_err("too many replay events")); }
    r.zone_count = c.u8()?;
    if r.zone_count == 0 || r.zone_count as usize > MAX_ZONES {
        return Err(parse_err("bad replay zone count"));
    }
    let cs: [u8; 16] = c.take(16)?.try_into().unwrap(); r.challenge_source = cs;
    r.display_name = c.str()?;
    r.player_name = c.str()?;
    let nseg = c.u8()? as usize;
    if nseg == 0 || nseg > MAX_SEGMENTS { return Err(parse_err("bad segment count")); }
    let mut table = Vec::with_capacity(nseg);
    for _ in 0..nseg { table.push((c.u8()?, c.u32()? as usize)); }
    if c.p != hl { return Err(parse_err("replay header/segment table size mismatch")); }
    let mut payload = c.p;
    let mut seen = [false; 8];
    for (id, len) in table {
        if id as usize >= seen.len() || seen[id as usize] {
            return Err(parse_err("duplicate or unknown replay segment"));
        }
        seen[id as usize] = true;
        let end = payload.checked_add(len).filter(|&e| e <= body.len())
            .ok_or_else(|| parse_err("replay segment out of bounds"))?;
        let mut s = Cur::new(&body[payload..end]);
        match id {
            SEG_ENV => r.env = parse_env(&mut s)?,
            SEG_CHART => r.chart = parse_chart(&mut s)?,
            SEG_EVENTS => r.events = parse_events(&mut s)?,
            SEG_LANES => r.lane_snapshots = parse_lanes(&mut s)?,
            SEG_RESOURCES => r.resources = parse_resources(&mut s)?,
            _ => return Err(parse_err("unknown replay segment")),
        }
        if s.p != s.d.len() { return Err(parse_err("trailing bytes in replay segment")); }
        payload = end;
    }
    if payload != body.len() { return Err(parse_err("replay payload size mismatch")); }
    if !seen[SEG_ENV as usize] || !seen[SEG_CHART as usize]
        || !seen[SEG_EVENTS as usize] || !seen[SEG_LANES as usize] {
        return Err(parse_err("missing mandatory replay segment"));
    }
    if r.env.len() != r.zone_count as usize {
        return Err(parse_err("zone_count does not match environment snapshots"));
    }
    if r.events.len() != ev_count { return Err(parse_err("event count mismatch")); }
    for e in &r.events {
        if e.zone >= r.zone_count { return Err(parse_err("event zone out of range")); }
        if (e.t_us as f64) / 1000.0 > r.duration_ms + 1000.0 {
            return Err(parse_err("event past declared song duration"));
        }
    }
    for s in &r.lane_snapshots {
        if s.zone >= r.zone_count { return Err(parse_err("snapshot zone out of range")); }
    }
    Ok(r)
}

/// The program is the ONLY writer of an existing replay: renaming changes the
/// display name / player name in the header and recomputes the checksum.
/// Filenames are never touched; the caller writes the returned bytes back to
/// the SAME path (the header strings may change the file's byte length).
pub fn rename_replay(data: &[u8], display: &str, player: &str) -> Result<Vec<u8>> {
    let mut file = decode(data)?;
    if display.chars().count() > MAX_DISPLAY_NAME || player.chars().count() > MAX_PLAYER_NAME {
        return Err(parse_err("replay name too long"));
    }
    file.display_name = trim_name(display, MAX_DISPLAY_NAME);
    file.player_name = trim_name(player, MAX_PLAYER_NAME);
    encode(&file)
}

/// Short content identifier used by `challenge_source` and dedup: CRC32 of
/// the re-encoded payload with the two mutable display fields cleared, plus
/// the chart size and event count. Renaming does not change it.
pub fn content_id(data: &[u8]) -> Result<[u8; 16]> {
    let mut r = decode(data)?;
    r.display_name.clear();
    r.player_name.clear();
    let mut out = [0u8; 16];
    let c = crc32(&encode(&r)?);
    out[..4].copy_from_slice(&c.to_le_bytes());
    out[4..12].copy_from_slice(&r.chart.size.to_le_bytes());
    out[12..16].copy_from_slice(&(r.events.len() as u32).to_le_bytes());
    Ok(out)
}

/// Absolute chart microseconds -> chart milliseconds, for the replay
/// engine's event injection.
pub fn event_time_ms(e: &ReplayEvent) -> f64 { e.t_us as f64 / 1000.0 }

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ReplayFile {
        let mut r = ReplayFile::default();
        r.created_unix_ms = 1_700_000_000_000;
        r.duration_ms = 140_000.0;
        r.display_name = default_display_name("Radiant", Some("EX"), 25, 7, "COOL", "NORMAL", 987654, "P1");
        r.player_name = "P1".into();
        r.chart.rel_path = "Music/Radiant/o2ma100.ojn".into();
        r.chart.size = 123456;
        r.chart.fingerprint = [7; 16];
        r.events = vec![
            ReplayEvent { t_us: 0, zone: 0, lane: 0, down: true },
            ReplayEvent { t_us: 909, zone: 0, lane: 0, down: false }, // 1100 Hz frame
            ReplayEvent { t_us: 16_667, zone: 0, lane: 3, down: true },
        ];
        r.lane_snapshots = vec![LaneSnapshot { t_us: 0, zone: 0, mask: 1 }];
        r.resources = vec![ResourceEntry {
            rel_path: "Music/Radiant/o2ma100.ojm".into(), size: 999, mtime_ns: 1,
        }];
        r
    }

    #[test]
    fn round_trip() {
        let r = sample();
        let b = encode(&r).unwrap();
        assert_eq!(decode(&b).unwrap(), r);
    }

    #[test]
    fn checksum_refuses_modification() {
        let b = encode(&sample()).unwrap();
        let mut bad = b.clone();
        let i = bad.len() - 40;
        bad[i] ^= 1;
        assert!(decode(&bad).is_err());
    }

    #[test]
    fn default_name_formula() {
        assert_eq!(
            default_display_name("Radiant", Some("EX"), 25, 7, "COOL", "NORMAL", 987654, "P1"),
            "Radiant|EX|Lv.25|7键|COOL判定-NORMAL| - 987654 - P1"
        );
        assert_eq!(
            default_display_name("Radiant", Some("EX"), 25, 5, "COOL", "NORMAL", 987654, ""),
            "Radiant|EX|Lv.25|5键|COOL判定-NORMAL| - 987654"
        );
        // No-difficulty formats (BMS / DJMAX / VOS / generated charts).
        assert_eq!(
            default_display_name("Radiant", None, 25, 7, "COOL", "NORMAL", 987654, "P1"),
            "Radiant|Lv.25|7键|COOL判定-NORMAL| - 987654 - P1"
        );
        assert_eq!(
            default_display_name("Radiant", None, 12, 3, "COOL", "HARD", 42, ""),
            "Radiant|Lv.12|3键|COOL判定-HARD| - 42"
        );
        assert_eq!(
            default_display_name("花好月元(圆)", Some("简单"), 4, 7, "O2Jam", "普通", 50000, "abc"),
            "花好月元(圆)|简单|Lv.4|7键|O2Jam判定-普通| - 50000 - abc"
        );
    }

    #[test]
    fn rename_keeps_file_identity() {
        let b = encode(&sample()).unwrap();
        let id_before = content_id(&b).unwrap();
        let renamed = rename_replay(&b, "我的回放", "玩家甲").unwrap();
        let r = decode(&renamed).unwrap();
        assert_eq!(r.display_name, "我的回放");
        assert_eq!(r.player_name, "玩家甲");
        assert_eq!(content_id(&renamed).unwrap(), id_before);
        assert_eq!(r.events, sample().events);
    }

    #[test]
    fn microsecond_deltas_preserve_1100hz_step() {
        let b = encode(&sample()).unwrap();
        let r = decode(&b).unwrap();
        assert_eq!(r.events[1].t_us - r.events[0].t_us, 909);
        assert_eq!(r.events[2].t_us - r.events[1].t_us, 15_758);
    }
}
