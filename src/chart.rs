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

#[derive(Debug, Clone)]
pub struct Chart {
    pub difficulty: Difficulty,
    pub title: String,
    pub artist: String,
    pub level: u16,
    pub base_bpm: f32,
    pub notes: Vec<Note>,
    pub auto: Vec<AutoSample>,
    pub timings: Vec<TimingPoint>,
    /// Last event plus tail room; also covers the declared duration when it
    /// under-reports the real chart length (which real charts do).
    pub duration_ms: f64,
    pub total_judgement_points: u32,
}

#[derive(Debug, Clone, Copy)]
struct PendingHold {
    time_ms: f64,
    sample_ref: u32,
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
                                sample_ref,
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

        Ok(Chart {
            difficulty,
            title: head.title.clone(),
            artist: head.artist.clone(),
            level: head.levels[difficulty.index()],
            base_bpm: head.bpm,
            notes,
            auto,
            timings,
            duration_ms,
            total_judgement_points,
        })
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

    /// `t0..t1` 的谱面坐标增量（小节）。原版 tempo 表是分段线性的
    /// 时间↔坐标映射，`div[k] = 240/BPM` 秒每小节，即 `BPM/240000`
    /// 小节每毫秒；这里按 `timings` 逐段积分，而不是用判定线所在那一段
    /// 的 BPM 一次性换算。跨变速点的绘制与判定都必须走这一条路径。
    /// 结果为正表示 `t1` 在 `t0` 之后。
    pub fn chart_delta(&self, t0: f64, t1: f64) -> f64 {
        let (a, z, sign) = if t1 >= t0 {
            (t0, t1, 1.0)
        } else {
            (t1, t0, -1.0)
        };
        let anchor = self.timings.first().map_or(LEAD_IN_MS, |t| t.time_ms);
        let mut pos = 0.0;
        // LEAD_IN 之前没有谱面事件，沿用基准 BPM 外推负坐标。
        if a < anchor {
            pos += (anchor.min(z) - a) * (self.base_bpm.max(1.0) as f64) / 240000.0;
        }
        // Start at the segment containing `a` instead of scanning all tempo
        // points: this runs twice per note per frame, and a dense tempo chart
        // (o2ma4095 has 536 points) otherwise costs millions of iterations
        // per frame and stalls play. Only the segments inside [a, z] matter.
        let mut i = self.timings.partition_point(|t| t.time_ms <= a).saturating_sub(1);
        while i < self.timings.len() {
            let t = &self.timings[i];
            if t.time_ms >= z {
                break;
            }
            let end = self.timings.get(i + 1).map_or(f64::INFINITY, |n| n.time_ms);
            let lo = a.max(t.time_ms);
            let hi = z.min(end);
            if hi > lo {
                pos += (hi - lo) * (t.bpm as f64).max(1.0) / 240000.0;
            }
            i += 1;
        }
        pos * sign
    }

    /// 以第一个 tempo 点（LEAD_IN_MS）为坐标 0 的绝对谱面坐标。
    pub fn chart_pos(&self, time_ms: f64) -> f64 {
        let anchor = self.timings.first().map_or(LEAD_IN_MS, |t| t.time_ms);
        self.chart_delta(anchor, time_ms)
    }
}
