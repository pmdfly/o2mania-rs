//! BMS / BME / BML (Be-Music Source) support.
//!
//! A BMS chart is a small text file of `#` commands plus `#PPPCC:...` message
//! lines. It is a keysounded format like O2Jam: playable lanes and the 01
//! channel both trigger `#WAVxx` files on hit, so the resulting `Chart` and
//! `SampleBank` feed exactly the same playback path as OJN.
//!
//! Scope: the BM98 core, the extensions O2Mania 1.4.2 carries (`#DEGREE`,
//! `#LNTYPE` 1/2, 51..59, `#BMPxx` / `#BGAxx` / `#STAGEFILE` / `#VIDEOFILE`,
//! 04/06/07/0A BGA layers), plus what this rebuild adds on top: runtime
//! branch blocks (`#RANDOM` / `#SWITCH` families), SC/SP scroll events,
//! 0B..0E layer opacity and `.bme` / `.bml`. Channels 01/02/03/08/09,
//! 11..19, 31..39, 51..59 are read into one absolute-time timeline, with
//! O2Mania 1.4.2's internal-channel remapping (IIDX-like when 19/59 appears).
//! 31-39 invisible notes follow the spec instead of the original's rejection.
//! BGA images and video are decoded by the `game` layer. A `#BMPxx` may
//! declare a video file (LR2 / beatoraja packs use this instead of
//! `#VIDEOFILE`); every such name is resolved by same-stem video extension
//! and gets its own `VideoReader`, played while its id is in display on a BGA
//! channel (Angolmois INTERNALS' "multiple movie playback" semantics).

use crate::binary::{decode_with, score, utf8_sane, TextEncoding};
use crate::chart::{
    AutoSample, Chart, InvisibleNote, Note, NoteKind, ScrollPoint, TimingPoint, LANE_COUNT,
    LEAD_IN_MS,
};
use crate::error::{Error, Result};
use crate::ojm::{OjmFormat, Sample, SampleBank};
use crate::ojn::Difficulty;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 4 beats per measure, 60000 ms per minute: `4 * 60000 / bpm`.
const MS_PER_MEASURE_NUM: f64 = 240_000.0;
/// `"SC"` / `"SP"` as base-36 channel numbers.
pub const CH_SCROLL: u16 = 1020;
pub const CH_SPEED: u16 = 1033;
/// 51..59 long-note slots in O2Mania 1.4.2's 0x452703 state machine.
const LN_SLOTS: usize = 9;
const BGA_CHANNELS: [&str; 8] = ["04", "06", "07", "0A", "0B", "0C", "0D", "0E"];
const OPACITY_CHANNELS: [&str; 4] = ["0B", "0C", "0D", "0E"];

/// 原版 0x450820 的「通道 → 内部通道」表，取自 .text 里 0x450908 的 59 项
/// 索引表与 0x4508d0 的跳转表。51..59 减 40、31..39 减 20 后复用同一张表。
/// 返回 None 表示原版会拒绝该通道。
fn internal_channel(ch: u16) -> Option<u16> {
    match ch {
        11 | 51 => Some(3),
        12 | 52 => Some(4),
        13 | 53 => Some(5),
        14 | 54 => Some(6),
        15 | 55 => Some(7),
        16 | 56 => Some(2),
        17 | 57 | 18 | 58 => Some(8),
        19 | 59 => Some(9),
        1 => Some(18),
        3 => Some(1),
        8 => Some(100),
        _ => None,
    }
}

/// 原版 0x457052 起的 IIDX-like 重映射：解析完成后，把内部 2 转成 18
/// （scratch 降级为自动音），把 3..9 各减 1，于是 11..19 变成七条轨。
/// 判据见 `iidx_like`。
fn remapped(int: u16, iidx: bool) -> u16 {
    if iidx && (2..=9).contains(&int) {
        if int == 2 { 18 } else { int - 1 }
    } else {
        int
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dest {
    Lane(usize),
    /// 内部通道 >8：原版 0x45db1f 走 48..255 号 BGSnd 声道自动播放。
    Auto,
}

/// 播放侧 0x45d970 只把内部 2..8 当可击打轨（lane = int-2），其余走自动音。
fn dest(int: u16) -> Option<Dest> {
    match int {
        2..=8 => Some(Dest::Lane((int - 2) as usize)),
        9 | 18 => Some(Dest::Auto),
        _ => None,
    }
}

/// 原版 0x45701c/0x457022 用 `flags[9]`（内部通道 9 产出过音符，即出现 19
/// 或 59）加一个未还原的 songinfo 字段作为重映射开关；这里取前者，
/// 后者未还原故忽略。31-39 原版整段忽略，不参与判据。
fn iidx_like(events: &[BmsEvent]) -> bool {
    events.iter().any(|e| {
        let vis = match e.channel {
            11..=19 => e.channel,
            51..=59 => e.channel - 40,
            _ => return false,
        };
        internal_channel(vis) == Some(9)
    })
}

fn path_stem(path: &Path) -> String {
    path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string()
}

/// BMS object ids and definition ids are base-36 (0..9, A..Z).
pub fn base36(s: &str) -> Option<u16> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let mut v: u32 = 0;
    for c in s.bytes() {
        let d = match c {
            b'0'..=b'9' => c - b'0',
            b'A'..=b'Z' => c - b'A' + 10,
            b'a'..=b'z' => c - b'a' + 10,
            _ => return None,
        };
        v = v.checked_mul(36)?.checked_add(d as u32)?;
        if v > u16::MAX as u32 {
            return None;
        }
    }
    Some(v as u16)
}

/// BMS files carry no encoding declaration: the author's editor decides
/// between Shift_JIS, UTF-8, GBK, EUC-KR and BIG5. Score the strict decodings
/// of the whole file with the same script scorer used for OJN headers, but put
/// Shift_JIS first: BMS libraries are Japanese-majority, and a plain
/// "first decoder without unmappable bytes" always picked SHIFT_JIS and turned
/// Chinese/Korean titles into Japanese mojibake.
fn decode_text(bytes: &[u8]) -> String {
    // Some editors write a UTF-8 BOM; strip it before deciding (BMS has no
    // encoding declaration, so the BOM is the only explicit hint there is).
    // Generated charts (and editors that declare UTF-8) write a BOM: that is
    // an explicit encoding declaration, so never run the legacy-encoding
    // scoring on it -- a CJK title with one Latin/emoji character could
    // otherwise be decoded as GBK and mangle the absolute #WAV01 path.
    if let Some(b) = bytes.strip_prefix(b"\xEF\xBB\xBF") {
        if let Ok(s) = std::str::from_utf8(b) {
            return s.trim_start_matches('\u{FEFF}').to_string();
        }
    }
    // Legacy byte strings can accidentally be valid UTF-8 ("Ψһ" for GBK
    // "唯一"), so validity alone is not proof of a UTF-8 chart.
    if let Some(s) = utf8_reading(bytes) {
        return s.trim_start_matches('\u{FEFF}').to_string();
    }
    // Score only the metadata values. Including the ASCII command lines would
    // swamp the script evidence, and their spaces would falsely satisfy the
    // Korean "has a word space" heuristic for every file.
    let fields = metadata_fields(bytes);
    // Shift_JIS first: a tie (曲名 vs GBK 嬋柤) then keeps Japanese text.
    let candidates = [
        (TextEncoding::ShiftJis, encoding_rs::SHIFT_JIS),
        (TextEncoding::Gbk, encoding_rs::GBK),
        (TextEncoding::EucKr, encoding_rs::EUC_KR),
        (TextEncoding::Big5, encoding_rs::BIG5),
    ];
    let mut best: Option<(i32, TextEncoding, &'static encoding_rs::Encoding)> = None;
    for (e, enc) in candidates {
        let mut total = 0i32;
        let mut ok = true;
        for raw in &fields {
            match decode_with(enc, raw) {
                Some(s) => total += score(&s, e),
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if ok && best.as_ref().map_or(true, |(b, _, _)| total > *b) {
            best = Some((total, e, enc));
        }
    }
    let Some((_, _, enc)) = best else {
        return encoding_rs::SHIFT_JIS.decode(bytes).0.into_owned();
    };
    decode_with(enc, bytes)
        .unwrap_or_else(|| enc.decode(bytes).0.into_owned())
        .trim_start_matches('\u{FEFF}')
        .to_string()
}

/// A valid UTF-8 reading whose characters belong to scripts BMS charts use.
/// OJN's `utf8_sane` allowlist is CJK-only; BMS titles also use Latin accents
/// (Café, Éclat), so scrub those to ASCII before reusing it. Greek/Cyrillic
/// readings of legacy CJK bytes still fail, as they must.
fn utf8_reading(bytes: &[u8]) -> Option<&str> {
    let s = std::str::from_utf8(bytes).ok()?;
    if utf8_sane(bytes) {
        return Some(s);
    }
    let scrubbed: String = s
        .chars()
        .map(|c| {
            if (0x00a0..=0x024f).contains(&(c as u32)) {
                'a'
            } else {
                c
            }
        })
        .collect();
    utf8_sane(scrubbed.as_bytes()).then_some(s)
}

/// Non-ASCII command values (`#TITLE`, `#ARTIST`, `#GENRE`, resource paths),
/// without the command keyword. These are the only lines whose encoding can
/// be guessed; message lines are pure ASCII base-36 data.
fn metadata_fields(bytes: &[u8]) -> Vec<&[u8]> {
    bytes
        .split(|&b| b == b'\n')
        .map(|l| if l.last() == Some(&b'\r') { &l[..l.len() - 1] } else { l })
        .filter(|l| !l.is_ascii())
        .map(|l| match l.iter().position(|&b| b == b' ' || b == b'\t') {
            Some(i) => &l[i + 1..],
            None => l,
        })
        .collect()
}

/// One object in a `#PPPCC:` message line. `position = index / count` inside
/// its measure; `text` keeps the raw token for the 02/03 channels, which are
/// not base-36 object ids. `channel_text` disambiguates decimal-looking
/// channels (`11`) from base-36 ones (`0B`).
#[derive(Debug, Clone)]
pub struct BmsEvent {
    pub measure: u32,
    pub channel: u16,
    pub channel_text: String,
    pub index: usize,
    pub count: usize,
    pub value: u16,
    pub text: String,
}

/// A `#BMPxx` file, or a `#BGAxx` cropped view of another definition.
/// The file may be an image or a video; video names are filtered out of the
/// image decode and resolved through `BmsFile::bmp_video_paths` instead, so
/// the id can still appear as a BGA channel event.
/// The crop is `(x1, y1, x2, y2)` in the source image; the draw rectangle
/// from `#BGAxx` is not used (frames are letterboxed full-screen).
#[derive(Debug, Clone)]
pub struct BmpDef {
    pub file: Option<String>,
    pub bga: Option<(u16, [u32; 4])>,
}

/// BGA layers: 04 BASE, 06 POOR, 07 LAYER, 0A LAYER2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BgaLayer {
    Base,
    Poor,
    Layer,
    Layer2,
}

impl BgaLayer {
    pub fn index(self) -> usize {
        match self {
            BgaLayer::Base => 0,
            BgaLayer::Poor => 1,
            BgaLayer::Layer => 2,
            BgaLayer::Layer2 => 3,
        }
    }
    fn from_channel(ch: &str) -> Option<Self> {
        match ch {
            "04" | "0B" => Some(BgaLayer::Base),
            "06" | "0E" => Some(BgaLayer::Poor),
            "07" | "0C" => Some(BgaLayer::Layer),
            "0A" | "0D" => Some(BgaLayer::Layer2),
            _ => None,
        }
    }
}

/// A BGA switch or opacity change on the chart's absolute time axis.
#[derive(Debug, Clone)]
pub struct BgaEvent {
    pub time_ms: f64,
    pub layer: BgaLayer,
    /// `#BMPxx` / `#BGAxx` definition id, or 0 for an opacity-only event.
    pub bmp: u16,
    /// 0..1 from a 0B..0E channel (`00` = fully transparent).
    pub opacity: Option<f32>,
}

/// Everything the `game` layer needs to animate the BGA.
#[derive(Debug, Clone)]
pub struct BgaTimeline {
    pub events: Vec<BgaEvent>,
    pub bmps: HashMap<u16, BmpDef>,
    /// `#VIDEOFILE`: one global BGA video played from `#000` on the base layer.
    /// A 04-channel image/video can replace it, and nothing restores it after
    /// that (it is not a channel object).
    pub video: Option<PathBuf>,
    /// Every `#BMPxx` / `bga_header` definition whose name resolves to a video
    /// file, keyed by the same id the 04/06/07/0A channel events carry. Angolmois
    /// INTERNALS: "There may be multiple video files loaded and played"; each
    /// plays only while its id is in display on one of those layers.
    pub bmp_videos: HashMap<u16, PathBuf>,
    /// `#STAGEFILE` / `#BANNER`, used as the song-list cover.
    pub stagefile: Option<PathBuf>,
}

/// Synthetic id for `#VIDEOFILE`, which has no `#BMPxx` slot. Base-36 ids are
/// `0..1295`, so `u16::MAX` cannot collide with a real definition.
pub const VIDEOFILE_ID: u16 = u16::MAX;

#[derive(Debug, Clone)]
pub struct BmsFile {
    pub title: String,
    pub artist: String,
    pub genre: String,
    /// BM98's default is 130 BPM when `#BPM` is absent.
    pub bpm: f32,
    pub level: u16,
    /// `#DEGREE` (O2Mania's "degree" column), if present.
    pub degree: Option<u16>,
    pub wavs: HashMap<u16, String>,
    pub bpm_defs: HashMap<u16, f32>,
    /// `#STOPxx` values, in 1/192 of a measure.
    pub stop_defs: HashMap<u16, f64>,
    /// `#SCROLLxx` / `#SPEEDxx` visual multipliers.
    pub scroll_defs: HashMap<u16, f32>,
    pub speed_defs: HashMap<u16, f32>,
    /// Object id that marks the end of a long note in a lane channel.
    pub ln_obj: Option<u16>,
    /// 1 = RDM (paired 51..59), 2 = MGQ (continuous non-00 objects).
    pub ln_type: u8,
    pub bmps: HashMap<u16, BmpDef>,
    pub video: Option<String>,
    pub stagefile: Option<String>,
    pub banner: Option<String>,
    pub events: Vec<BmsEvent>,
    pub dir: PathBuf,
    /// 谱面文件主名（不含扩展名），给「同目录同名封面」兜底使用；
    /// `parse` 系列没有路径，故为空串。
    pub chart_stem: String,
    /// Scan-only: reuse the same line scan and Flow state, but do not build
    /// `events`. Only the quantities `estimate_duration_s` needs are kept, so
    /// the song-list scan never allocates one `BmsEvent` per object.
    scan: bool,
    scan_has_event: bool,
    scan_last: u32,
    /// (measure, position-in-measure, channel, object value). BPM definitions
    /// are resolved when the duration is requested: a `#BPMxx` line may appear
    /// after the message line that references it, exactly as in `load_fixed`.
    scan_changes: Vec<(u32, f64, u16, u16)>,
}

/// Control-flow stack for `#RANDOM` and `#SWITCH` blocks. Directives are
/// processed even inside a skipped branch so nesting stays balanced.
struct Frame {
    is_switch: bool,
    value: u16,
    parent_active: bool,
    current: bool,
    matched: bool,
    skip: bool,
}

impl Frame {
    fn active(&self) -> bool {
        self.parent_active && self.current && !self.skip
    }
}

struct Flow {
    stack: Vec<Frame>,
    rng: u64,
    /// `None` = always take branch 1 (deterministic, used by `parse`).
    seeded: bool,
}

impl Flow {
    fn deterministic() -> Self {
        Self { stack: Vec::new(), rng: 0, seeded: false }
    }
    fn seeded(seed: u64) -> Self {
        Self { stack: Vec::new(), rng: seed | 1, seeded: true }
    }
    fn active(&self) -> bool {
        self.stack.last().map_or(true, Frame::active)
    }
    fn roll(&mut self, n: u16) -> u16 {
        if !self.seeded || n == 0 {
            return 1;
        }
        self.rng = self
            .rng
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        1 + (self.rng >> 33) as u16 % n
    }
    fn push(&mut self, is_switch: bool, value: u16) {
        let parent_active = self.active();
        self.stack.push(Frame {
            is_switch,
            value,
            parent_active,
            current: false,
            matched: false,
            skip: false,
        });
    }
    fn num(rest: &str) -> Option<u16> {
        rest.trim().parse::<u16>().ok()
    }
    /// Returns true when the line was a control-flow directive.
    fn directive(&mut self, upper: &str) -> bool {
        if let Some(v) = upper.strip_prefix("RANDOM").or_else(|| upper.strip_prefix("RONDAM")) {
            let n = Self::num(v).unwrap_or(1);
            let r = self.roll(n);
            self.push(false, r);
            return true;
        }
        if let Some(v) = upper.strip_prefix("SETRANDOM") {
            self.push(false, Self::num(v).unwrap_or(1));
            return true;
        }
        if upper.starts_with("ENDRANDOM") {
            self.stack.pop();
            return true;
        }
        if let Some(v) = upper.strip_prefix("SWITCH") {
            let n = Self::num(v).unwrap_or(1);
            let r = self.roll(n);
            self.push(true, r);
            return true;
        }
        if let Some(v) = upper.strip_prefix("SETSWITCH") {
            self.push(true, Self::num(v).unwrap_or(1));
            return true;
        }
        if upper.starts_with("ENDSW") {
            self.stack.pop();
            return true;
        }
        // Branch markers belong to the innermost block and must be tracked
        // even when an outer block suppressed the line.
        let Some(f) = self.stack.last_mut() else { return false };
        // `parent_active` was captured at push time from the enclosing frames;
        // using `self.active()` here would include this frame's own `current`
        // flag, which is false between branches.
        let outer = f.parent_active;
        if upper.starts_with("ENDIF") || upper == "END" || upper == "END IF" || upper == "IFEND" {
            if !f.is_switch {
                f.current = false;
            }
            return true;
        }
        if upper.starts_with("SKIP") {
            // Only a SKIP inside the matching branch escapes the switch;
            // one in a skipped branch is just skipped text.
            if f.is_switch && outer && f.current {
                f.current = false;
                f.skip = true;
            }
            return true;
        }
        if f.is_switch {
            if let Some(v) = upper.strip_prefix("CASE") {
                let k = Self::num(v).unwrap_or(0);
                // Without #SKIP the previous matching case falls through.
                let fall = f.current;
                let hit = outer && k == f.value && !f.skip && !f.matched;
                f.matched |= hit;
                f.current = fall || hit;
                return true;
            }
            // Exact match: `#DEFEXRANK` is a judgement-width header, not a
            // switch default branch.
            if upper == "DEF" {
                let fall = f.current;
                f.current = outer && (!f.matched || fall) && !f.skip;
                f.matched = true;
                return true;
            }
            return false;
        }
        if let Some(v) = upper.strip_prefix("ELSEIF") {
            let k = Self::num(v).unwrap_or(0);
            let hit = outer && k == f.value && !f.matched;
            f.matched |= hit;
            f.current = hit;
            return true;
        }
        if upper.starts_with("ELSE") {
            f.current = outer && !f.matched;
            f.matched = true;
            return true;
        }
        if let Some(v) = upper.strip_prefix("IF") {
            let k = Self::num(v).unwrap_or(0);
            let hit = outer && k == f.value && !f.matched;
            f.matched |= hit;
            f.current = hit;
            return true;
        }
        false
    }
}

impl BmsFile {
    /// A fresh `#RANDOM` / `#SWITCH` branch seed for `path`. The path hash
    /// makes two different charts opened in the same tick differ anyway.
    /// `| 1` keeps it non-zero so a replay can use 0 for "option disabled".
    pub fn seed_for(path: &Path) -> u64 {
        let path_hash = path
            .to_string_lossy()
            .as_bytes()
            .iter()
            .fold(0u64, |a, &b| a.wrapping_mul(31).wrapping_add(b as u64));
        (crate::chart::fresh_seed() ^ path_hash) | 1
    }

    /// Playing a chart rolls its branches on each load, as BMS players do.
    /// The song-list scan uses `load_scan` (deterministic branch 1, no events)
    /// so metadata is stable without building a full chart for every song.
    pub fn load(path: &Path) -> Result<Self> {
        Self::load_seeded(path, Self::seed_for(path))
    }

    /// Same as `load` with an explicit branch seed: replays call this with the
    /// seed recorded from the original run so the same branches are taken.
    pub fn load_seeded(path: &Path, seed: u64) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        let dir = path.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
        let mut f = Self::parse_seeded(&decode_text(&bytes), dir, Some(seed | 1), false);
        f.chart_stem = path_stem(path);
        Ok(f)
    }

    /// Same as `load` but branch blocks always take branch 1, so metadata
    /// (title, level, duration) never flickers. Used by the full-parse side of
    /// the scan-equivalence test; playback uses `load` / `load_seeded`.
    pub fn load_fixed(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        let dir = path.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
        let mut f = Self::parse(&decode_text(&bytes), dir);
        f.chart_stem = path_stem(path);
        Ok(f)
    }

    /// Song-list scan entry: identical deterministic parse to `load_fixed`,
    /// with `scan` set so `push_message` accumulates only the duration and
    /// emptiness facts instead of retaining every `BmsEvent`.
    pub fn load_scan(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        let dir = path.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
        let mut f = Self::parse_seeded(&decode_text(&bytes), dir, None, true);
        f.chart_stem = path_stem(path);
        Ok(f)
    }

    /// Deterministic parse: branch blocks always take branch 1.
    pub fn parse(text: &str, dir: PathBuf) -> Self {
        Self::parse_seeded(text, dir, None, false)
    }

    pub fn parse_random(text: &str, dir: PathBuf, seed: u64) -> Self {
        Self::parse_seeded(text, dir, Some(seed), false)
    }

    fn parse_seeded(text: &str, dir: PathBuf, seed: Option<u64>, scan: bool) -> Self {
        let mut f = BmsFile {
            title: String::new(),
            artist: String::new(),
            genre: String::new(),
            bpm: 130.0,
            level: 0,
            degree: None,
            wavs: HashMap::new(),
            bpm_defs: HashMap::new(),
            stop_defs: HashMap::new(),
            scroll_defs: HashMap::new(),
            speed_defs: HashMap::new(),
            ln_obj: None,
            ln_type: 1,
            bmps: HashMap::new(),
            video: None,
            stagefile: None,
            banner: None,
            events: Vec::new(),
            dir,
            chart_stem: String::new(),
            scan,
            scan_has_event: false,
            scan_last: 0,
            scan_changes: Vec::new(),
        };
        let mut flow = match seed {
            Some(s) => Flow::seeded(s),
            None => Flow::deterministic(),
        };

        for line in text.lines() {
            let line = line.trim().trim_start_matches('\u{FEFF}');
            if !line.starts_with('#') {
                continue;
            }
            let body = &line[1..];
            let upper = body.to_ascii_uppercase();
            if flow.directive(&upper) {
                continue;
            }
            if !flow.active() {
                continue;
            }

            // Message line: #PPPCC:ZZZZ...
            if let Some(colon) = body.find(':') {
                let head = &body[..colon];
                if head.len() >= 5 {
                    let ct = head[3..5].trim().to_ascii_uppercase();
                    if let Ok(measure) = head[..3].trim().parse::<u32>() {
                        let channel = ct.parse::<u16>().ok().or_else(|| base36(&ct));
                        if let Some(channel) = channel {
                            f.push_message(measure, channel, &ct, body[colon + 1..].trim());
                            continue;
                        }
                    }
                }
            }

            let (key, value) = split_command(body);
            let k = key.to_ascii_uppercase();
            if let Some(id) = k.strip_prefix("WAV").and_then(base36) {
                if !value.is_empty() {
                    f.wavs.insert(id, value.to_string());
                }
                continue;
            }
            if let Some(id) = k.strip_prefix("BPM").and_then(base36) {
                if let Ok(v) = value.parse::<f32>() {
                    if v > 0.0 {
                        f.bpm_defs.insert(id, v);
                    }
                }
                continue;
            }
            if let Some(id) = k.strip_prefix("STOP").and_then(base36) {
                if let Ok(v) = value.parse::<f64>() {
                    if v >= 0.0 {
                        f.stop_defs.insert(id, v);
                    }
                }
                continue;
            }
            if let Some(id) = k.strip_prefix("SCROLL").and_then(base36) {
                if let Ok(v) = value.parse::<f32>() {
                    f.scroll_defs.insert(id, v);
                }
                continue;
            }
            if let Some(id) = k.strip_prefix("SPEED").and_then(base36) {
                if let Ok(v) = value.parse::<f32>() {
                    f.speed_defs.insert(id, v);
                }
                continue;
            }
            if let Some(id) = k.strip_prefix("BMP").and_then(base36) {
                if !value.is_empty() {
                    f.bmps.insert(id, BmpDef { file: Some(value.to_string()), bga: None });
                }
                continue;
            }
            if let Some(id) = k.strip_prefix("BGA").and_then(base36) {
                // #BGAxx src sx1 sy1 sx2 sy2 dx1 dy1 (cropped image definition)
                let mut it = value.split_whitespace();
                let src = it.next().and_then(base36);
                let nums: Vec<u32> = it.filter_map(|s| s.parse::<u32>().ok()).collect();
                if let (Some(src), true) = (src, nums.len() >= 4) {
                    f.bmps.insert(
                        id,
                        BmpDef {
                            file: None,
                            bga: Some((src, [nums[0], nums[1], nums[2], nums[3]])),
                        },
                    );
                }
                continue;
            }
            match k.as_str() {
                "TITLE" => f.title = value.to_string(),
                "ARTIST" => f.artist = value.to_string(),
                "GENRE" => f.genre = value.to_string(),
                "BPM" => {
                    if let Ok(v) = value.parse::<f32>() {
                        if v > 0.0 {
                            f.bpm = v;
                        }
                    }
                }
                "PLAYLEVEL" => f.level = value.parse::<u16>().unwrap_or(0),
                "DEGREE" => f.degree = value.parse::<u16>().ok(),
                "LNOBJ" => f.ln_obj = base36(value),
                "LNTYPE" => f.ln_type = value.parse::<u8>().unwrap_or(1),
                "VIDEOFILE" => f.video = non_empty(value),
                "STAGEFILE" => f.stagefile = non_empty(value),
                "BANNER" => f.banner = non_empty(value),
                // RANK, TOTAL, VOLWAV, DIFFICULTY, MIDIFILE, EXRANK, ARGB and
                // the rest are metadata/visual extensions without a consumer
                // in the O2Mania judgement kernel; the format lets us skip them.
                _ => {}
            }
        }
        f
    }

    fn push_message(&mut self, measure: u32, channel: u16, ct: &str, values: &str) {
        // Only 02 (measure length) is a single literal token. 03 is a stream
        // of 2-char HEX BPM objects (01-FF), and every other channel is a
        // stream of 2-char base-36 objects; all of them share BM98's
        // "objects are evenly spaced in the measure" rule.
        let raw: Vec<String> = if channel == 2 {
            vec![values.to_string()]
        } else {
            values
                .as_bytes()
                .chunks(2)
                .map(|c| String::from_utf8_lossy(c).into_owned())
                .collect()
        };
        let count = raw.len();
        // 0B..0E carry a hex 01-FF opacity, 03 a hex 01-FF BPM; neither is a
        // base-36 object id.
        let opacity_ch = OPACITY_CHANNELS.contains(&ct);
        let hex_bpm_ch = channel == 3;
        let allow_zero = opacity_ch;
        for (index, text) in raw.into_iter().enumerate() {
            let value = if opacity_ch || hex_bpm_ch {
                u16::from_str_radix(text.trim(), 16).unwrap_or(0)
            } else {
                base36(&text).unwrap_or(0)
            };
            if channel != 2 && value == 0 && !allow_zero {
                continue; // "00" = no object
            }
            if self.scan {
                // Same facts `estimate_duration_s` extracts from `events`,
                // accumulated here so the events never have to exist.
                self.scan_has_event = true;
                self.scan_last = self.scan_last.max(measure);
                if channel == 3 || channel == 8 {
                    self.scan_changes.push((
                        measure,
                        index as f64 / count.max(1) as f64,
                        channel,
                        value,
                    ));
                }
                continue;
            }
            self.events.push(BmsEvent {
                measure,
                channel,
                channel_text: ct.to_string(),
                index,
                count,
                value,
                text,
            });
        }
    }

    /// Whether the chart has any message object. Scan-only has no `events`,
    /// so the emptiness test used before adding a song to the list goes here.
    pub fn has_notes(&self) -> bool {
        if self.scan { self.scan_has_event } else { !self.events.is_empty() }
    }

    /// Upper bound on the song length, for the song-list duration column.
    /// Tempo changes (channel 03 hex / 08 #BPMxx) are integrated exactly as
    /// `build` walks the events; stops and measure-length changes are still
    /// not folded in here (the real `Chart` is).
    pub fn estimate_duration_s(&self) -> u32 {
        let last = if self.scan {
            self.scan_last
        } else {
            self.events.iter().map(|e| e.measure).max().unwrap_or(0)
        };
        let mut changes: Vec<(u32, f64, f64)> = if self.scan {
            self.scan_changes.iter()
                .filter(|&&(m, _, _, _)| m <= last)
                .filter_map(|&(m, pos, ch, v)| {
                    let b = if ch == 3 { v as f64 }
                            else { *self.bpm_defs.get(&v)? as f64 };
                    (b > 0.0).then_some((m, pos, b))
                })
                .collect()
        } else {
            self.events.iter()
                .filter(|e| e.measure <= last && (e.channel == 3 || e.channel == 8))
                .filter_map(|e| {
                    let b = if e.channel == 3 { e.value as f64 }
                            else { *self.bpm_defs.get(&e.value)? as f64 };
                    if b <= 0.0 { return None }
                    Some((e.measure, e.index as f64 / e.count.max(1) as f64, b))
                })
                .collect()
        };
        changes.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.partial_cmp(&b.1).unwrap()));
        let mut bpm = self.bpm.max(1.0) as f64;
        let (mut m, mut pos, mut ms) = (0u32, 0.0f64, 0.0f64);
        for (em, epos, b) in changes {
            ms += (em as f64 - m as f64 + epos - pos) * MS_PER_MEASURE_NUM / bpm;
            m = em; pos = epos; bpm = b;
        }
        ms += (last as f64 + 1.0 - m as f64 - pos) * MS_PER_MEASURE_NUM / bpm;
        (ms / 1000.0).ceil().max(0.0) as u32
    }

    /// Resolve a resource path against the chart's directory. BMS files often
    /// omit the extension or declare .wav for what is actually an .ogg.
    fn resolve(&self, name: &str, exts: &[&str]) -> Option<PathBuf> {
        let name = name.replace('\\', "/");
        // Generated charts declare absolute audio/video paths (they live in
        // assets/chart, the files in the song's folder); do not join those
        // onto the chart directory. `Path::join` replaces the base on Windows
        // for a drive-letter path, but being explicit also covers UNC and
        // avoids a platform-dependent silent failure.
        let base = if crate::library::is_abs_path(Path::new(&name)) {
            PathBuf::from(&name)
        } else {
            self.dir.join(&name)
        };
        let mut candidates = vec![base.clone()];
        for ext in exts {
            candidates.push(base.with_extension(ext));
        }
        candidates.into_iter().find(|p| p.is_file())
    }

    fn resolve_wav(&self, name: &str) -> Option<PathBuf> {
        // Charts routinely declare `foo.wav` when the file is `foo.ogg` (or
        // reverse), omit the extension, or use an upper-case one. Every
        // listed format is also enabled on rodio's Decoder in Cargo.toml,
        // except `wma`, which audio.rs detects by its ASF header on Windows.
        // Generated no-chart charts use this slot for the whole-song BGM.
        self.resolve(
            name,
            &[
                "wav", "ogg", "oga", "mp3", "flac", "m4a", "mp4", "aac", "wma",
                "WAV", "OGG", "OGA", "MP3", "FLAC", "M4A", "MP4", "AAC", "WMA",
            ],
        )
    }

    fn resolve_visual(&self, name: &str) -> Option<PathBuf> {
        self.resolve(name, &["bmp", "png", "jpg", "jpeg", "BMP", "PNG", "JPG", "mpg", "wmv", "avi", "mp4"])
    }

    /// Same-name lookup for a declared video (`#VIDEOFILE` or a `#BMPxx`
    /// video), restricted to video extensions. The declared path is a
    /// candidate only when its own extension is a video one, so a declaration
    /// pointing at a .jpg never resolves to that image. No folder-wide glob:
    /// when the declared video is gone, only the same stem with another video
    /// extension is tried, otherwise `None`.
    fn resolve_video(&self, name: &str) -> Option<PathBuf> {
        let norm = name.replace('\\', "/");
        let base = if crate::library::is_abs_path(Path::new(&norm)) {
            PathBuf::from(&norm)
        } else {
            self.dir.join(&norm)
        };
        let mut candidates = Vec::with_capacity(crate::bmson::VIDEO_EXTS.len() + 1);
        if is_video_name(name) {
            candidates.push(base.clone());
        }
        for ext in crate::bmson::VIDEO_EXTS {
            candidates.push(base.with_extension(ext));
        }
        candidates.into_iter().find(|p| p.is_file())
    }

    /// Every `#BMPxx` that declares a video instead of an image (LR2 / ruvit /
    /// Angolmois / beatoraja), resolved to a real file and keyed by the id the
    /// BGA channels use. Only same-stem video extensions are tried -- no image
    /// fallbacks and no folder glob. Multiple definitions are kept so each can
    /// own a reader and play while it is in display (Angolmois INTERNALS).
    fn bmp_video_paths(&self) -> HashMap<u16, PathBuf> {
        let mut out = HashMap::new();
        let mut ids: Vec<u16> = self.bmps.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            if let Some(name) = self.bmps[&id].file.as_deref().filter(|n| is_video_name(n)) {
                if let Some(path) = self.resolve_video(name) {
                    out.insert(id, path);
                }
            }
        }
        out
    }

    /// `#VIDEOFILE` first, then the best `#BMPxx` video definition (04-referenced
    /// ids win, then lowest id): the declared file, or the same stem with
    /// another video extension in the chart's directory. This is the single
    /// "primary video" used by the legacy lookup; playback itself uses the
    /// full `bmp_video_paths` set. No image fallbacks, no other names.
    pub fn video_path(&self) -> Option<PathBuf> {
        if let Some(p) = self.videofile_path() {
            return Some(p);
        }
        let paths = self.bmp_video_paths();
        let on_base = |id: u16| {
            self.events.iter().any(|e| e.channel_text.eq_ignore_ascii_case("04") && e.value == id)
        };
        let mut ids: Vec<u16> = paths.keys().copied().collect();
        ids.sort_unstable_by(|a, b| on_base(*b).cmp(&on_base(*a)).then(a.cmp(b)));
        ids.into_iter().find_map(|id| paths.get(&id).cloned())
    }

    /// `#VIDEOFILE` only; `#BMPxx` videos live in `bmp_video_paths()` so they
    /// can be tied to their channel events instead of playing from `#000`.
    fn videofile_path(&self) -> Option<PathBuf> {
        self.video.as_deref().and_then(|v| self.resolve_video(v))
    }

    /// `#STAGEFILE` / `#BANNER` fallbacks for the song-list cover, then the
    /// common folder-name conventions when neither declares a usable file.
    pub fn stagefile_path(&self) -> Option<PathBuf> {
        for s in [&self.stagefile, &self.banner] {
            if let Some(name) = s {
                if let Some(p) = self.resolve_visual(name) {
                    return Some(p);
                }
            }
        }
        // Curated BMS packs often ship a cover without declaring it. Order
        // matters: Chinese packs use 封面.jpg, western ones cover.jpg, and
        // some name it after the chart file itself. Image extensions only --
        // resolve_visual's video candidates must not swallow the lookup.
        let exts = &["jpg", "jpeg", "png", "bmp", "JPG", "JPEG", "PNG", "BMP"];
        let mut names = vec!["封面.jpg".to_string(), "cover.jpg".to_string()];
        if !self.chart_stem.is_empty() {
            names.push(format!("{}.jpg", self.chart_stem));
        }
        for name in names {
            if let Some(p) = self.resolve(&name, exts) {
                return Some(p);
            }
        }
        None
    }

    /// A `SampleBank` of the `#WAVxx` files, keyed by the same base-36 id the
    /// chart events carry. `decode_bank` decodes each one on the song-start
    /// worker, folding down only those that exceed the device's channel count.
    pub fn sample_bank(&self) -> SampleBank {
        let mut bank = SampleBank {
            format: OjmFormat::M30,
            encryption_flag: 0,
            samples: HashMap::new(),
            slices: HashMap::new(),
            warnings: Vec::new(),
            bgm_ref: None,
        };
        let mut ids: Vec<u16> = self.wavs.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let name = &self.wavs[&id];
            let Some(path) = self.resolve_wav(name) else {
                bank.warnings.push(format!("#WAV{} 未找到：{}", id36(id), name));
                continue;
            };
            match std::fs::read(&path) {
                Ok(data) => {
                    bank.samples.insert(
                        id as u32,
                        Sample {
                            ref_id: id as u32,
                            name: path
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_else(|| format!("WAV{}", id36(id))),
                            data,
                            path: Some(path.clone()),
                            codec_code: 0,
                        },
                    );
                }
                Err(e) => bank.warnings.push(format!("{} 读取失败：{e}", path.display())),
            }
        }
        bank
    }

    pub fn build_chart(&self, difficulty: Difficulty) -> Result<Chart> {
        self.build(difficulty).map(|(c, _)| c)
    }

    /// True when the file carries a BMS 2P channel group (21..29 / 41..49 /
    /// 61..69). 合奏 requires every selected song to have one; ordinary play
    /// still ignores these channels.
    pub fn has_2p(&self) -> bool {
        self.events.iter().any(|e| matches!(e.channel, 21..=29 | 41..=49 | 61..=69))
    }

    pub fn build(&self, difficulty: Difficulty) -> Result<(Chart, BgaTimeline)> {
        self.build_ex(difficulty, false)
    }

    /// `ensemble` enables the 2P channel group: 1P plays 11..19 / 51..59,
    /// 2P plays 21..29 / 61..69 on absolute lanes LANE_COUNT..2*LANE_COUNT.
    /// Both share ONE chart (one clock, one auto/BGA timeline).
    pub fn build_ex(&self, difficulty: Difficulty, ensemble: bool) -> Result<(Chart, BgaTimeline)> {
        // O2Mania 1.3.0+ 在解析完成后按 flags[9] 逐音符重映射内部通道，
        // 等价于「出现 19 或 59 就走 IIDX-like 七键布局」。
        let iidx = iidx_like(&self.events);
        let mut flat: Vec<(u32, f64, u16, &BmsEvent)> = self
            .events
            .iter()
            .map(|e| {
                let pos = if e.count == 0 {
                    0.0
                } else {
                    e.index as f64 / e.count as f64
                };
                (e.measure, pos, e.channel, e)
            })
            .collect();
        flat.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then(a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
                .then(a.2.cmp(&b.2))
        });

        let mut timer = LEAD_IN_MS;
        let mut bpm = self.bpm.max(1.0) as f64;
        let mut cur_measure = 0u32;
        let mut measure_pos = 0.0f64;
        let mut measure_len = 1.0f64;
        let mut timings = vec![TimingPoint { time_ms: timer, bpm: self.bpm.max(1.0) }];
        let mut scroll_events: Vec<ScrollPoint> = Vec::new();
        let mut spacing_events: Vec<ScrollPoint> = Vec::new();
        let mut bga_events: Vec<BgaEvent> = Vec::new();
        let mut notes: Vec<Note> = Vec::new();
        let mut invisible: Vec<InvisibleNote> = Vec::new();
        let mut auto: Vec<AutoSample> = Vec::new();
        // Ordinary 11..19 taps: one pending slot per playable lane.
        // Second half of every state array belongs to the 2P channel group;
        // ordinary play never touches it.
        let mut pending: [Option<Pending>; LANE_COUNT * 2] =
            [None; LANE_COUNT * 2];
        // Original 0x452703 keeps NINE independent long-note slots (51..59),
        // indexed by channel-51. Sharing one state per lane made an ordinary
        // note close/reopen a 51..59 hold (and vice versa), and made 57/58
        // collide because both map to internal channel 8.
        let mut pending_ln: [Option<Pending>; LN_SLOTS * 2] = [None; LN_SLOTS * 2];
        // MGQ (#LNTYPE 2): a run of consecutive non-00 objects in a 51..59
        // channel is one long note from the first to the last of the run.
        let mut mgq: [Option<MgqPending>; LN_SLOTS * 2] = [None; LN_SLOTS * 2];
        let mut mgq_step: [Option<(u32, usize)>; LN_SLOTS * 2] = [None; LN_SLOTS * 2];

        for (measure, pos, channel, ev) in flat {
            while measure > cur_measure {
                timer += MS_PER_MEASURE_NUM / bpm * measure_len * (1.0 - measure_pos).max(0.0);
                cur_measure += 1;
                measure_pos = 0.0;
                measure_len = 1.0;
                // MGQ runs never cross measure boundaries.
                flush_mgq(&mut mgq, &mut notes);
            }
            if pos > measure_pos {
                timer += MS_PER_MEASURE_NUM / bpm * measure_len * (pos - measure_pos);
                measure_pos = pos;
            }
            let t = timer;
            let ct = ev.channel_text.as_str();
            if BGA_CHANNELS.contains(&ct) {
                let Some(layer) = BgaLayer::from_channel(ct) else { continue };
                if OPACITY_CHANNELS.contains(&ct) {
                    bga_events.push(BgaEvent {
                        time_ms: t,
                        layer,
                        bmp: 0,
                        opacity: Some(ev.value as f32 / 255.0),
                    });
                } else {
                    bga_events.push(BgaEvent { time_ms: t, layer, bmp: ev.value, opacity: None });
                }
                continue;
            }
            match channel {
                2 => measure_len = ev.text.parse::<f64>().unwrap_or(1.0).clamp(0.01, 16.0),
                3 => {
                    // #xxx03 is a 2-char hex BPM object stream (01-FF); the
                    // value IS the new BPM, and "00" was dropped in
                    // push_message. Original 1.4.2 parses each object with
                    // "%x" at 0x452934.
                    bpm = (ev.value as f64).max(1.0);
                    timings.push(TimingPoint { time_ms: t, bpm: bpm as f32 });
                }
                8 => {
                    if let Some(&v) = self.bpm_defs.get(&ev.value) {
                        bpm = (v as f64).max(1.0);
                        timings.push(TimingPoint { time_ms: t, bpm: v });
                    }
                }
                9 => {
                    if let Some(&v) = self.stop_defs.get(&ev.value) {
                        // #STOPxx is in 1/192 of a measure at the current BPM.
                        timer += MS_PER_MEASURE_NUM / bpm * (v / 192.0);
                    }
                }
                CH_SCROLL | CH_SPEED => {
                    // SC (#SCROLLxx) = 滚动倍率，SP (#SPEEDxx) = 音符间距倍率。
                    // 两条独立轨：同类后者覆盖前者，不同类型相乘生效，
                    // 交错出现时不会互相覆盖（Bemuse / StepMania 的双乘数）。
                    let (defs, dest) = if channel == CH_SCROLL {
                        (&self.scroll_defs, &mut scroll_events)
                    } else {
                        (&self.speed_defs, &mut spacing_events)
                    };
                    if let Some(&v) = defs.get(&ev.value) {
                        dest.push(ScrollPoint {
                            time_ms: t,
                            factor: (v as f64).clamp(0.05, 16.0),
                        });
                    }
                }
                1 => auto.push(AutoSample {
                    time_ms: t,
                    sample_ref: ev.value as u32,
                    volume: 1.0,
                    pan: 0.0,
                }),
                // 规范里的 1P invisible notes：与 11-19 一一对应（减 20），
                // 不显示、不判定，只在玩家按下对应轨时播放 keysound。
                // 落到自动音通道或无轨的（如兼容布局下的 39）直接忽略，
                // 保证「不按不响」。
                31..=39 => {
                    if let Some(Dest::Lane(lane)) = internal_channel(channel - 20)
                        .map(|v| remapped(v, iidx))
                        .and_then(dest)
                    {
                        invisible.push(InvisibleNote {
                            time_ms: t,
                            lane,
                            sample_ref: ev.value as u32,
                            volume: 1.0,
                            pan: 0.0,
                        });
                    }
                }
                11..=19 => match internal_channel(channel).map(|v| remapped(v, iidx)).and_then(dest) {
                    Some(Dest::Lane(lane)) => lane_event(
                        &mut pending,
                        &mut notes,
                        lane,
                        lane,
                        t,
                        ev.value,
                        false,
                        self.ln_obj,
                    ),
                    // 兼容布局下的 19（内部 9）与 IIDX-like 下的 16
                    // （内部 2→18）在原版都走 BGSnd 自动音组。
                    Some(Dest::Auto) => auto.push(AutoSample {
                        time_ms: t,
                        sample_ref: ev.value as u32,
                        volume: 1.0,
                        pan: 0.0,
                    }),
                    None => continue,
                },
                // 2P 可见通道：减 10 还原成 11..19 的布局，再整体偏移到
                // 第二区。仅合奏模式启用，普通 7 轨游玩保持忽略。
                21..=29 if ensemble => match internal_channel(channel - 10)
                    .map(|v| remapped(v, iidx)).and_then(dest) {
                    Some(Dest::Lane(lane)) => lane_event(
                        &mut pending, &mut notes,
                        LANE_COUNT + lane, LANE_COUNT + lane,
                        t, ev.value, false, self.ln_obj,
                    ),
                    Some(Dest::Auto) => auto.push(AutoSample {
                        time_ms: t, sample_ref: ev.value as u32,
                        volume: 1.0, pan: 0.0,
                    }),
                    None => continue,
                },
                // 41..49 是 2P 隐藏音通道，与 31..39 同构。
                41..=49 if ensemble => {
                    if let Some(Dest::Lane(lane)) = internal_channel(channel - 30)
                        .map(|v| remapped(v, iidx)).and_then(dest) {
                        invisible.push(InvisibleNote {
                            time_ms: t, lane: LANE_COUNT + lane,
                            sample_ref: ev.value as u32,
                            volume: 1.0, pan: 0.0,
                        });
                    }
                }
                // 51..59 是九条 1P 长键通道；减 40 还原成可见通道后走同一套
                // 内部通道 / 重映射（56 = scratch LN，57 = foot pedal）。
                // #LNTYPE 1 (RDM) 成对、#LNTYPE 2 (MGQ) 连续链，二者都只
                // 作用于这一段通道（bmsrs LnNotation / 原版 0x452740）。
                51..=59 => {
                    let slot = (channel - 51) as usize;
                    match internal_channel(channel - 40).map(|v| remapped(v, iidx)).and_then(dest) {
                        Some(Dest::Lane(lane)) => {
                            if self.ln_type == 2 {
                                let step = (measure, ev.index);
                                if mgq_step[slot]
                                    .is_some_and(|(m, i)| m != measure || i + 1 != ev.index)
                                {
                                    flush_mgq_lane(&mut mgq, &mut notes, slot);
                                }
                                mgq_step[slot] = Some(step);
                                mgq_event(&mut mgq, slot, t, ev.value, lane);
                            } else {
                                lane_event(
                                    &mut pending_ln,
                                    &mut notes,
                                    slot,
                                    lane,
                                    t,
                                    ev.value,
                                    true,
                                    self.ln_obj,
                                );
                            }
                        }
                        Some(Dest::Auto) => auto.push(AutoSample {
                            time_ms: t,
                            sample_ref: ev.value as u32,
                            volume: 1.0,
                            pan: 0.0,
                        }),
                        None => continue,
                    }
                }
                // 61..69 是 2P 长键通道；状态槽用后半段，与 1P 的
                // 51..59 完全隔离，#LNTYPE 1/2 语义一致。
                61..=69 if ensemble => {
                    let slot = LN_SLOTS + (channel - 61) as usize;
                    match internal_channel(channel - 50)
                        .map(|v| remapped(v, iidx)).and_then(dest) {
                        Some(Dest::Lane(lane)) => {
                            let out_lane = LANE_COUNT + lane;
                            if self.ln_type == 2 {
                                let step = (measure, ev.index);
                                if mgq_step[slot]
                                    .is_some_and(|(m, i)| m != measure || i + 1 != ev.index)
                                {
                                    flush_mgq_lane(&mut mgq, &mut notes, slot);
                                }
                                mgq_step[slot] = Some(step);
                                mgq_event(&mut mgq, slot, t, ev.value, out_lane);
                            } else {
                                lane_event(
                                    &mut pending_ln, &mut notes,
                                    slot, out_lane, t, ev.value, true, self.ln_obj,
                                );
                            }
                        }
                        Some(Dest::Auto) => auto.push(AutoSample {
                            time_ms: t, sample_ref: ev.value as u32,
                            volume: 1.0, pan: 0.0,
                        }),
                        None => continue,
                    }
                }
                _ => {}
            }
        }
        flush_mgq(&mut mgq, &mut notes);
        for p in pending.into_iter().chain(pending_ln).flatten() {
            notes.push(Note {
                time_ms: p.time_ms,
                lane: p.lane,
                kind: NoteKind::Tap,
                sample_ref: p.sample_ref,
                volume: 1.0,
                pan: 0.0,
            });
        }
        if notes.is_empty() {
            return Err(Error::Parse("BMS 谱面里没有可演奏的音符".into()));
        }

        notes.sort_by(|a, b| a.time_ms.partial_cmp(&b.time_ms).unwrap());
        invisible.sort_by(|a, b| a.time_ms.partial_cmp(&b.time_ms).unwrap());
        auto.sort_by(|a, b| a.time_ms.partial_cmp(&b.time_ms).unwrap());
        scroll_events.sort_by(|a, b| a.time_ms.partial_cmp(&b.time_ms).unwrap());
        spacing_events.sort_by(|a, b| a.time_ms.partial_cmp(&b.time_ms).unwrap());
        bga_events.sort_by(|a, b| a.time_ms.partial_cmp(&b.time_ms).unwrap());
        let last = notes
            .iter()
            .map(|n| n.end_ms())
            .chain(auto.iter().map(|a| a.time_ms))
            .chain(invisible.iter().map(|n| n.time_ms))
            .fold(LEAD_IN_MS, f64::max);
        let duration_ms = last + 2000.0;
        let total_judgement_points = notes.iter().map(|n| n.judgement_points()).sum();
        let timing_pos = Chart::build_timing_pos(&timings);
        let max_hold_ms = notes
            .iter()
            .map(|n| n.end_ms() - n.time_ms)
            .fold(0.0, f64::max);

        let chart = Chart {
            difficulty,
            title: self.title.clone(),
            artist: self.artist.clone(),
            level: self.level,
            base_bpm: self.bpm.max(1.0),
            notes,
            invisible,
            auto,
            timings,
            scroll_events,
            spacing_events,
            timing_pos,
            max_hold_ms,
            duration_ms,
            total_judgement_points,
        };
        let timeline = BgaTimeline {
            events: bga_events,
            bmps: self.bmps.clone(),
            video: self.videofile_path(),
            bmp_videos: self.bmp_video_paths(),
            stagefile: self.stagefile_path(),
        };
        Ok((chart, timeline))
    }
}

/// Whether a declared resource name carries one of the video extensions the
/// BMS / bmson paths recognise. Shared by `BmsFile::resolve_video` /
/// `bmp_video_paths` and the BGA track's image-decode filter, so a video
/// definition never silently becomes an image job.
pub(crate) fn is_video_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| crate::bmson::VIDEO_EXTS.contains(&e.to_ascii_lowercase().as_str()))
}

fn non_empty(s: &str) -> Option<String> {
    let s = s.trim();
    if s.is_empty() { None } else { Some(s.to_string()) }
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    time_ms: f64,
    sample_ref: u32,
    /// Playable lane to emit on; the state slot itself is channel-based.
    lane: usize,
}

#[derive(Debug, Clone, Copy)]
struct MgqPending {
    head_ms: f64,
    tail_ms: f64,
    sample_ref: u32,
    lane: usize,
}

/// MGQ (#LNTYPE 2): chain consecutive objects in one 51..59 slot into a hold.
fn mgq_event(pending: &mut [Option<MgqPending>], slot: usize, t: f64, value: u16, lane: usize) {
    if slot >= pending.len() {
        return;
    }
    match &mut pending[slot] {
        Some(p) => p.tail_ms = t, // latest object becomes the tail
        p @ None => *p = Some(MgqPending {
            head_ms: t,
            tail_ms: t,
            sample_ref: value as u32,
            lane,
        }),
    }
}

fn flush_mgq_lane(pending: &mut [Option<MgqPending>], notes: &mut Vec<Note>, slot: usize) {
    if slot >= pending.len() {
        return;
    }
    if let Some(p) = pending[slot].take() {
        notes.push(Note {
            time_ms: p.head_ms,
            lane: p.lane,
            kind: if p.tail_ms > p.head_ms {
                NoteKind::Hold { end_ms: p.tail_ms }
            } else {
                NoteKind::Tap
            },
            sample_ref: p.sample_ref,
            volume: 1.0,
            pan: 0.0,
        });
    }
}

/// MGQ runs end at a gap (a dropped `00` object) or a measure boundary.
fn flush_mgq(pending: &mut [Option<MgqPending>], notes: &mut Vec<Note>) {
    for slot in 0..pending.len() {
        flush_mgq_lane(pending, notes, slot);
    }
}

/// Long notes: `#LNOBJ` marks the tail with a dedicated object id on the
/// ordinary 11..19 channels; 51..59 come in (head, tail) pairs instead.
/// `slot` indexes the state array, `lane` is where the note is emitted; they
/// differ for the nine long-note slots, which map onto seven lanes.
fn lane_event(
    pending: &mut [Option<Pending>],
    notes: &mut Vec<Note>,
    slot: usize,
    lane: usize,
    t: f64,
    value: u16,
    pair_channel: bool,
    ln_obj: Option<u16>,
) {
    if slot >= pending.len() || lane >= LANE_COUNT * 2 {
        return;
    }
    // A bare #LNOBJ object with no preceding note is a virtual marker, not a
    // playable note: drop it instead of sending a phantom keysound.
    if !pair_channel && ln_obj == Some(value) && pending[slot].is_none() {
        return;
    }
    let is_tail = if pair_channel {
        pending[slot].is_some()
    } else {
        ln_obj == Some(value)
    };
    if is_tail {
        if let Some(p) = pending[slot].take() {
            notes.push(Note {
                time_ms: p.time_ms,
                lane: p.lane,
                kind: NoteKind::Hold { end_ms: t.max(p.time_ms) },
                sample_ref: p.sample_ref,
                volume: 1.0,
                pan: 0.0,
            });
        }
        return;
    }
    if let Some(p) = pending[slot].take() {
        notes.push(Note {
            time_ms: p.time_ms,
            lane: p.lane,
            kind: NoteKind::Tap,
            sample_ref: p.sample_ref,
            volume: 1.0,
            pan: 0.0,
        });
    }
    pending[slot] = Some(Pending { time_ms: t, sample_ref: value as u32, lane });
}

fn split_command(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    let i = s.find(char::is_whitespace).unwrap_or(s.len());
    (&s[..i], s[i..].trim())
}

/// Two-char base-36 rendering, for warning messages only.
fn id36(id: u16) -> String {
    const DIGITS: &[u8; 36] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let v = id as usize;
    format!("{}{}", DIGITS[(v / 36) % 36] as char, DIGITS[v % 36] as char)
}
