//! Turns OJN packages into an absolute-time chart.
//!
//! O2Jam has no single backing track: the music is *keysounded*. Autoplay
//! channels trigger samples by themselves and playable lanes trigger a sample
//! when the player hits them. That is why every note carries a `sample_ref`.
//!
//! The timing model mirrors O2Game `OJN::ParseNoteData`: walk a globally
//! sorted event list, keep a running timer, and convert beat distance to
//! milliseconds with `4 * 60 * 1000 / bpm`. A 1500 ms lead-in is added.

use crate::error::Result;
use crate::ojn::{Difficulty, Event, OjnFile, Package};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// A different seed per call, so opening the same chart twice may (and
/// normally does) produce a different random arrangement. Time alone is not
/// enough when two loads happen in the same nanosecond tick.
static SEED_COUNTER: AtomicU64 = AtomicU64::new(0);
pub fn fresh_seed() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    nanos ^ SEED_COUNTER
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

pub const LEAD_IN_MS: f64 = 1500.0;
const BEATS_PER_MSEC: f64 = 4.0 * 60.0 * 1000.0;
pub const LANE_COUNT: usize = 7;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NoteKind {
    Tap,
    Hold { end_ms: f64 },
}

#[derive(Debug, Clone)]
pub struct Note {
    pub time_ms: f64,
    pub lane: usize,
    pub kind: NoteKind,
    /// 0..999 = W bank (PCM), >=1000 = M bank (OGG), matching OJM ref ids.
    pub sample_ref: u32,
    pub volume: f32,
    pub pan: f32,
}

impl Note {
    pub fn end_ms(&self) -> f64 {
        match self.kind {
            NoteKind::Tap => self.time_ms,
            NoteKind::Hold { end_ms } => end_ms,
        }
    }

    /// Tap = 1 judgement, hold = head + tail = 2.
    pub fn judgement_points(&self) -> u32 {
        match self.kind {
            NoteKind::Tap => 1,
            NoteKind::Hold { .. } => 2,
        }
    }
}

/// BMS 通道 31-39 的 1P invisible notes：不显示、不判定，玩家在触发窗口内
/// 按下对应轨时只播放 keysound。不进 `notes`，因此不计判定点、分数、连击或血量。
#[derive(Debug, Clone)]
pub struct InvisibleNote {
    pub time_ms: f64,
    pub lane: usize,
    pub sample_ref: u32,
    pub volume: f32,
    pub pan: f32,
}

#[derive(Debug, Clone)]
pub struct AutoSample {
    pub time_ms: f64,
    pub sample_ref: u32,
    pub volume: f32,
    pub pan: f32,
}

#[derive(Debug, Clone)]
pub struct TimingPoint {
    pub time_ms: f64,
    pub bpm: f32,
}

/// A visual scroll multiplier (`#SCROLLxx` / `#SPEEDxx` in BMS, channels SC/SP).
/// It changes how far notes are drawn from the judgement line, not the musical
/// timeline: `chart_delta` / judgement stay untouched.
#[derive(Debug, Clone)]
pub struct ScrollPoint {
    pub time_ms: f64,
    pub factor: f64,
}

#[derive(Debug, Clone)]
pub struct Chart {
    pub difficulty: Difficulty,
    pub title: String,
    pub artist: String,
    pub level: u16,
    pub base_bpm: f32,
    pub notes: Vec<Note>,
    /// BMS 31-39 隐藏音；OJN 谱面为空。见 [`InvisibleNote`]。
    pub invisible: Vec<InvisibleNote>,
    pub auto: Vec<AutoSample>,
    pub timings: Vec<TimingPoint>,
    /// BMS SC 通道（`#SCROLLxx`）的滚动倍率事件，按 time_ms 排好序。
    /// OJN 谱面为空。只影响绘制坐标，不进入判定窗口。
    pub scroll_events: Vec<ScrollPoint>,
    /// BMS SP 通道（`#SPEEDxx`）的音符间距倍率事件，独立的一条轨。
    /// 与 SC 同类型事件各自「后者覆盖前者」，不同类型则相乘，互不覆盖。
    pub spacing_events: Vec<ScrollPoint>,
    /// `timings[i]` 处的绝对谱面坐标（以首个 tempo 点为 0），由
    /// `Chart::build_timing_pos` 一次算出。`measure_at` 靠它二分定位段，
    /// 判定与绘制共用同一份坐标，不再逐段积分。
    pub timing_pos: Vec<f64>,
    /// 谱面里最长长键的真实时长（ms）。绘制裁剪的下界按它回看，
    /// 以免漏掉"头已过判定线、尾还在窗口内"的活跃长键。
    pub max_hold_ms: f64,
    /// Last event plus tail room; also covers the declared duration when it
    /// under-reports the real chart length (which real charts do).
    pub duration_ms: f64,
    pub total_judgement_points: u32,
}

#[derive(Debug, Clone, Copy)]
struct PendingHold {
    time_ms: f64,
    volume: f32,
    pan: f32,
}

enum Payload {
    Fraction(f32),
    Bpm(f32),
    Note {
        value: u16,
        vol_pan: u8,
        note_type: u8,
    },
}

struct FlatEvent {
    sort_key: f64,
    measure: u32,
    position: f64,
    channel: u16,
    payload: Payload,
}

fn flatten(packages: &[Package]) -> Vec<FlatEvent> {
    let mut out = Vec::new();
    for pkg in packages {
        let count = pkg.events.len();
        if count == 0 {
            continue;
        }
        for (i, ev) in pkg.events.iter().enumerate() {
            let position = i as f64 / count as f64;
            let payload = match *ev {
                Event::Fraction(v) => {
                    if v == 0.0 {
                        continue;
                    }
                    Payload::Fraction(v)
                }
                Event::Bpm(v) => {
                    if v == 0.0 {
                        continue;
                    }
                    Payload::Bpm(v)
                }
                Event::Note { value, vol_pan, note_type } => {
                    if value == 0 {
                        continue; // padding event
                    }
                    Payload::Note { value, vol_pan, note_type }
                }
            };
            out.push(FlatEvent {
                sort_key: pkg.measure as f64 + position,
                measure: pkg.measure,
                position,
                channel: pkg.channel,
                payload,
            });
        }
    }
    // Stable sort; channel is the tie-breaker so timing events take effect
    // before notes that share the same subdivision.
    out.sort_by(|a, b| {
        a.sort_key
            .partial_cmp(&b.sort_key)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.channel.cmp(&b.channel))
    });
    out
}

/// OJN `vol_pan` byte: high nibble = volume (0 = max), low nibble = pan
/// (1..7 left, 0/8 centre, 9..15 right). Verified against open2jam issue #12.
pub fn decode_vol_pan(vol_pan: u8) -> (f32, f32) {
    let mut volume = ((vol_pan >> 4) & 0x0F) as f32 / 16.0;
    if volume == 0.0 {
        volume = 1.0;
    }
    let mut pan = (vol_pan & 0x0F) as f32;
    if pan == 0.0 {
        pan = 8.0;
    }
    pan = (pan - 8.0) / 8.0;
    (volume, pan)
}

/// OJN note `value` is 1-based; type >= 4 (mod 8) switches to the M/OGG bank.
pub fn note_to_ref(value: u16, note_type: u8) -> u32 {
    let mut v = (value as i32 - 1).max(0);
    if note_type % 8 > 3 {
        v += 1000;
    }
    v as u32
}

impl Chart {
    pub fn build(ojn: &OjnFile, difficulty: Difficulty) -> Result<Chart> {
        let head = &ojn.header;
        let packages = ojn.packages(difficulty)?;
        let flat = flatten(&packages);

        let mut timer = LEAD_IN_MS;
        let mut bpm = head.bpm as f64;
        let mut fraction = 1.0f64;
        let mut measure_pos = 0.0f64;
        let mut current_measure: u32 = 0;

        let mut timings = vec![TimingPoint { time_ms: timer, bpm: head.bpm }];
        let mut notes: Vec<Note> = Vec::new();
        let mut auto: Vec<AutoSample> = Vec::new();
        let mut holds: [Option<PendingHold>; LANE_COUNT] = [None; LANE_COUNT];

        for ev in flat {
            while ev.measure > current_measure {
                let remain = (fraction - measure_pos).max(0.0);
                timer += BEATS_PER_MSEC * remain / bpm.max(1.0);
                current_measure += 1;
                measure_pos = 0.0;
                fraction = 1.0;
            }
            let pos = ev.position * fraction;
            timer += BEATS_PER_MSEC * (pos - measure_pos) / bpm.max(1.0);
            measure_pos = pos;

            match ev.payload {
                Payload::Fraction(v) => {
                    fraction = (v as f64).clamp(0.01, 16.0);
                }
                Payload::Bpm(v) => {
                    bpm = (v as f64).max(1.0);
                    timings.push(TimingPoint { time_ms: timer, bpm: v });
                }
                Payload::Note { value, vol_pan, note_type } => {
                    let (volume, pan) = decode_vol_pan(vol_pan);
                    let sample_ref = note_to_ref(value, note_type);
                    let kind = note_type % 4;

                    if ev.channel >= 9 {
                        auto.push(AutoSample { time_ms: timer, sample_ref, volume, pan });
                        continue;
                    }
                    let lane = (ev.channel.saturating_sub(2)) as usize;
                    if lane >= LANE_COUNT {
                        auto.push(AutoSample { time_ms: timer, sample_ref, volume, pan });
                        continue;
                    }
                    match kind {
                        2 => {
                            holds[lane] = Some(PendingHold {
                                time_ms: timer,
                                volume,
                                pan,
                            });
                        }
                        3 => {
                            if let Some(start) = holds[lane].take() {
                                notes.push(Note {
                                    time_ms: start.time_ms,
                                    lane,
                                    kind: NoteKind::Hold { end_ms: timer.max(start.time_ms) },
                                    sample_ref,
                                    volume: start.volume,
                                    pan: start.pan,
                                });
                            }
                        }
                        _ => notes.push(Note {
                            time_ms: timer,
                            lane,
                            kind: NoteKind::Tap,
                            sample_ref,
                            volume,
                            pan,
                        }),
                    }
                }
            }
        }

        notes.sort_by(|a, b| a.time_ms.partial_cmp(&b.time_ms).unwrap());
        auto.sort_by(|a, b| a.time_ms.partial_cmp(&b.time_ms).unwrap());

        let last = notes
            .iter()
            .map(|n| n.end_ms())
            .chain(auto.iter().map(|a| a.time_ms))
            .fold(LEAD_IN_MS, f64::max);
        let declared = head.durations_s[difficulty.index()] as f64 * 1000.0;
        let duration_ms = last.max(declared) + 2000.0;
        let total_judgement_points = notes.iter().map(|n| n.judgement_points()).sum();
        let timing_pos = Chart::build_timing_pos(&timings);
        let max_hold_ms = notes
            .iter()
            .map(|n| n.end_ms() - n.time_ms)
            .fold(0.0, f64::max);

        Ok(Chart {
            difficulty,
            title: head.title.clone(),
            artist: head.artist.clone(),
            level: head.levels[difficulty.index()],
            base_bpm: head.bpm,
            notes,
            invisible: Vec::new(),
            auto,
            timings,
            scroll_events: Vec::new(),
            spacing_events: Vec::new(),
            timing_pos,
            max_hold_ms,
            duration_ms,
            total_judgement_points,
        })
    }

    /// O2Jam's Random / Chaos (混乱) ring: the whole-song column permutation
    /// derived from `seed` (7! = 5040 arrangements, original included).
    /// Keeping it separate from `apply_lane_perm` lets a replay store the
    /// ACTUAL permutation instead of rolling it again on load.
    pub fn lane_permutation(seed: u64) -> [u8; LANE_COUNT] {
        let mut perm = [0u8; LANE_COUNT];
        for (i, p) in perm.iter_mut().enumerate() { *p = i as u8; }
        let mut s = seed | 1;
        for i in (1..LANE_COUNT).rev() {
            s = s
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let j = ((s >> 33) as usize) % (i + 1);
            perm.swap(i, j);
        }
        perm
    }

    /// Apply a frozen column permutation. Keysounds travel with their notes,
    /// so only `lane` changes; timing, judgement and auto samples are
    /// untouched. The identity permutation is a no-op.
    pub fn apply_lane_perm(&mut self, perm: &[u8; LANE_COUNT]) {
        for n in &mut self.notes {
            if n.lane < LANE_COUNT {
                n.lane = perm[n.lane] as usize;
            }
        }
    }

    /// Roll a fresh arrangement, as the original does on every opening. The
    /// replay path uses `lane_permutation` + `apply_lane_perm` directly so it
    /// can freeze the ACTUAL permutation instead of rolling again; this
    /// convenience wrapper stays for live play and the chart tests.
    pub fn shuffle_lanes(&mut self, seed: u64) {
        self.apply_lane_perm(&Self::lane_permutation(seed));
    }

    pub fn beat_ms_at(&self, time_ms: f64) -> f64 {
        let mut bpm = self.base_bpm.max(1.0) as f64;
        for t in &self.timings {
            if t.time_ms > time_ms {
                break;
            }
            bpm = (t.bpm as f64).max(1.0);
        }
        60_000.0 / bpm
    }

    /// 当前 BPM 下一个小节占用的毫秒数 = 4 × 60000 / BPM = 240000 / BPM。
    ///
    /// O2Mania 的 tempo 表里 `div[k] = 240 / BPM`（秒/小节），判定窗口常量
    /// 也是小节单位；`0x455bf0` 把真实毫秒差按当前段的 div 换算成谱面坐标
    /// 差之后才比较。窗口随 BPM 变化，不是固定的毫秒数。
    pub fn measure_ms_at(&self, time_ms: f64) -> f64 {
        4.0 * self.beat_ms_at(time_ms)
    }

    /// tempo 表的前缀和：`timing_pos[i]` = `timings[i].time_ms` 处的绝对
    /// 谱面坐标。斜率与原逐段积分完全一致（`bpm.max(1.0)`、末段无限延长）。
    pub fn build_timing_pos(timings: &[TimingPoint]) -> Vec<f64> {
        let mut out = Vec::with_capacity(timings.len());
        let mut acc = 0.0;
        for (i, t) in timings.iter().enumerate() {
            out.push(acc);
            if let Some(n) = timings.get(i + 1) {
                acc += (n.time_ms - t.time_ms) * (t.bpm as f64).max(1.0) / 240000.0;
            }
        }
        out
    }

    /// 绝对谱面坐标（小节），以第一个 tempo 点为 0。分段斜率：
    /// `t < anchor` 用基准 BPM 外推，`t` 落在第 i 段用 `timings[i].bpm`，
    /// 末段之后沿用最后一个 BPM。O(log T) 二分定位，不扫 tempo 点。
    pub fn measure_at(&self, time_ms: f64) -> f64 {
        let anchor = self.timings.first().map_or(LEAD_IN_MS, |t| t.time_ms);
        if time_ms < anchor {
            return (time_ms - anchor) * (self.base_bpm.max(1.0) as f64) / 240000.0;
        }
        let i = self
            .timings
            .partition_point(|t| t.time_ms <= time_ms)
            .saturating_sub(1);
        match self.timings.get(i) {
            // 空 tempo 表：anchor 之后斜率为 0，与原积分口径一致。
            None => 0.0,
            Some(t) => self.timing_pos[i]
                + (time_ms - t.time_ms) * (t.bpm as f64).max(1.0) / 240000.0,
        }
    }

    /// `measure_at` 的反函数：把谱面坐标换算回时刻（ms）。绘制裁剪用它
    /// 把像素窗口反解成时间区间。O(log T)。
    pub fn time_at_measure(&self, m: f64) -> f64 {
        let anchor = self.timings.first().map_or(LEAD_IN_MS, |t| t.time_ms);
        if m <= 0.0 {
            return anchor + m * 240000.0 / (self.base_bpm.max(1.0) as f64);
        }
        if self.timings.is_empty() {
            // 空表时 anchor 之后坐标恒为 0，正坐标不可达；返回无穷，
            // 裁剪上界取全表即可（宁可多遍历也不漏画）。
            return f64::INFINITY;
        }
        let i = self.timing_pos.partition_point(|&p| p <= m).saturating_sub(1);
        let t = &self.timings[i];
        t.time_ms + (m - self.timing_pos[i]) * 240000.0 / (t.bpm as f64).max(1.0)
    }

    /// `t0..t1` 的谱面坐标增量（小节）。原版 tempo 表是分段线性的
    /// 时间↔坐标映射，`div[k] = 240/BPM` 秒每小节，即 `BPM/240000`
    /// 小节每毫秒。跨变速点的绘制与判定都走这一条路径。
    /// 结果为正表示 `t1` 在 `t0` 之后。
    pub fn chart_delta(&self, t0: f64, t1: f64) -> f64 {
        self.measure_at(t1) - self.measure_at(t0)
    }

    /// 当前生效的 SC 滚动倍率；没有事件或还在首个事件之前时恒为 1。
    /// 同类事件后者覆盖前者。
    pub fn scroll_at(&self, time_ms: f64) -> f64 {
        let n = self.scroll_events.partition_point(|e| e.time_ms <= time_ms);
        n.checked_sub(1)
            .and_then(|i| self.scroll_events.get(i))
            .map_or(1.0, |e| e.factor)
    }

    /// 当前生效的 SP 间距倍率；独立轨，与 SC 不互相覆盖。
    pub fn spacing_at(&self, time_ms: f64) -> f64 {
        let n = self.spacing_events.partition_point(|e| e.time_ms <= time_ms);
        n.checked_sub(1)
            .and_then(|i| self.spacing_events.get(i))
            .map_or(1.0, |e| e.factor)
    }

    /// 绘制用的坐标增量：把 `chart_delta` 按两类视觉事件分段积分，每段乘上
    /// 该段起点的 SC 滚动倍率 × SP 间距倍率。判定仍只用 `chart_delta`，
    /// 所以变速不会动判定窗；两个乘数始终为正，`visual_delta` 保持单调。
    pub fn visual_delta(&self, t0: f64, t1: f64) -> f64 {
        if self.scroll_events.is_empty() && self.spacing_events.is_empty() {
            return self.chart_delta(t0, t1);
        }
        let (a, b, sign) = if t0 <= t1 { (t0, t1, 1.0) } else { (t1, t0, -1.0) };
        let mut cuts = Vec::with_capacity(
            self.scroll_events.len() + self.spacing_events.len() + 2,
        );
        cuts.push(a);
        for e in self.scroll_events.iter().chain(&self.spacing_events) {
            if e.time_ms > a && e.time_ms < b {
                cuts.push(e.time_ms);
            }
        }
        cuts.push(b);
        cuts.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
        cuts.dedup();
        let mut total = 0.0;
        for w in cuts.windows(2) {
            total += self.chart_delta(w[0], w[1]) * self.scroll_at(w[0]) * self.spacing_at(w[0]);
        }
        sign * total
    }

    /// 以第一个 tempo 点（LEAD_IN_MS）为坐标 0 的绝对谱面坐标。
    pub fn chart_pos(&self, time_ms: f64) -> f64 {
        self.measure_at(time_ms)
    }
}
