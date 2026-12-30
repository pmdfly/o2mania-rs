//! Audio engine.
//!
//! Every keysound is decoded once into PCM and cached. On trigger we share that
//! buffer through an `Arc`-backed `Source` and hand it straight to rodio's
//! `Mixer`. A `Voice` flag pair owns the trigger: `stop` cuts it off (the three
//! rotating slots per lane), `done` tells the pool when it can be dropped.
//! Building a `Player` per note used to create a fresh mpsc queue and an
//! eight-layer `Source` chain for every hit, and every old player kept feeding
//! silence into the mixer forever -- that is what made notes stutter mid-song.
//!
//! O2Mania 1.4.2 (`0x45d970`) splits playback in two:
//! * channels 2..8 (the 7 playable lanes) use three rotating voice slots per
//!   lane (`0xa0fc` slot index, `0xa0f0`/`0xa0f6` ref tags, channel id
//!   `3*lane + slot`). A new keysound on a slot stops the old one -- that is
//!   why rapid repeated hits on one lane cut each other off.
//! * every other channel (auto-play / BGM) searches the free 48..255 channel
//!   pool and stacks without cutting.
//! The two pools are separate FMOD ChannelGroups `KeySnd` / `BGSnd` with
//! independent `KeyVol` / `BGVol` (`0x45d78a`, `0x45d79e`), so this engine
//! keeps two volume multipliers.

use crate::error::{Error, Result};
use crate::ojm::{M30Mode, SampleBank};
use rodio::mixer::Mixer;
use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, Sample, Source};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::Cursor;
use std::num::NonZero;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub(crate) struct DecodedSample {
    pub(crate) pcm: Arc<Vec<Sample>>,
    pub(crate) channels: u16,
    pub(crate) rate: u32,
    name: String,
    /// bmson slices share the stem's `pcm` and only differ in this window
    /// (sample indices). Whole-file samples use 0..pcm.len().
    start: usize,
    end: usize,
}

/// Music-rate multiplier shared with every sounding voice (f32 bits).
/// The original applies `setFrequency = default_freq x rate` to all 256
/// channels, including ones already sounding; our `Source` resamples itself
/// so a mid-song rate change reaches old and new voices alike.
type RateBits = Arc<AtomicU32>;
/// 暂停：所有在响的声道输出静音帧且不推进读指针，恢复后接着走。
type SilentFlag = Arc<AtomicBool>;

/// Per-trigger state shared with the audio thread. `Relaxed` is enough: these
/// are independent flags, no data is published through them.
struct Voice {
    stop: AtomicBool,
    done: AtomicBool,
}

impl Voice {
    fn new() -> Arc<Self> {
        Arc::new(Self { stop: AtomicBool::new(false), done: AtomicBool::new(false) })
    }
    fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
    fn done(&self) -> bool {
        self.done.load(Ordering::Relaxed)
    }
}

pub struct AudioEngine {
    _stream: Option<MixerDeviceSink>,
    /// Clone of `_stream.mixer()`; `Mixer` is an `Arc` handle, so it can be
    /// held separately from the stream that owns the playback sink.
    handle: Option<Mixer>,
    bank: HashMap<u32, DecodedSample>,
    master_volume: f32,
    /// `KeySnd` group volume (playable keysounds, FMOD channels 0..47).
    key_volume: f32,
    /// `BGSnd` group volume (auto-play / BGM, FMOD channels 48..255).
    bg_volume: f32,
    /// Three rotating voice slots per absolute lane (0..7 = 1P, 7..14 = 2P)
    /// so one zone's keysound cannot cut off the other's.
    lane_slots: RefCell<[Vec<Option<Arc<Voice>>>; crate::game::ZONE_LANES]>,
    lane_next: RefCell<[usize; crate::game::ZONE_LANES]>,
    /// 播放→速度的倍率，按 f32 位模式共享给所有在响的 Source。
    rate_bits: RateBits,
    /// VOS: 倍率只作用于谱面时钟（事件时刻），合成器输出的 PCM 不重采样。
    /// VOS 由 MIDI 端口发短消息（伴奏走谱面时钟、演奏轨走按键），
    /// 没有可拉伸的音频流。
    pitch_locked: Cell<bool>,
    silent: SilentFlag,
    /// Volume of the currently running BGM sink, kept for live volume edits.
    bgm_volume: Cell<f32>,
    misses: Vec<u32>,
    /// Ref id of a whole-song Ogg in a BGM-only OJM (see `SampleBank::bgm_ref`).
    bgm_ref: Option<u32>,
    /// Decoded length of the BGM sample, in seconds (0 when there is none).
    bgm_seconds: f64,
    /// Kept (not detached) so returning to the song list can stop the music.
    /// Only the whole-song BGM needs a `Player`: it is one per song, not one
    /// per note, and `set_volume` is required for live volume edits.
    bgm: RefCell<Option<Player>>,
    /// Auto-play / accompaniment voices. They stack without cutting each other.
    auto_sinks: RefCell<Vec<Arc<Voice>>>,
}

/// ASF Header Object GUID (`75B22630-668E-11CF-A6D9-00AA0062CE6C`), in the
/// little-endian byte order it appears in the file.
const ASF_HEADER: [u8; 16] = [
    0x30, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11,
    0xa6, 0xd9, 0x00, 0xaa, 0x00, 0x62, 0xce, 0x6c,
];

pub(crate) fn is_asf(data: &[u8]) -> bool {
    data.len() >= 16 && data[..16] == ASF_HEADER[..]
}

/// Some old BMS packs ship `.wav` files that are really RIFF/WAVE shells with
/// `wFormatTag = WAVE_FORMAT_MPEGLAYER3` (0x0055): the `data` chunk is a bare
/// MP3 stream. Symphonia's WAV demuxer rejects that codec outright, so peel
/// the shell and hand the MP3 payload to the (already enabled) MP3 decoder.
fn mp3_in_wav_payload(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return None;
    }
    let mut off = 12usize;
    let mut tag: Option<u16> = None;
    let mut payload: Option<(usize, usize)> = None;
    while off + 8 <= data.len() {
        let id = &data[off..off + 4];
        let sz = u32::from_le_bytes(data[off + 4..off + 8].try_into().ok()?) as usize;
        let body = off + 8;
        if body + sz > data.len() {
            break;
        }
        if id == b"fmt " && sz >= 18 {
            tag = Some(u16::from_le_bytes(data[body..body + 2].try_into().ok()?));
        }
        if id == b"data" {
            payload = Some((body, sz));
        }
        off = body + sz + (sz & 1);
    }
    if tag != Some(0x0055) {
        return None;
    }
    let (p, n) = payload?;
    Some(data[p..p + n].to_vec())
}

pub(crate) fn decode(data: &[u8], name: &str, path: Option<&Path>) -> Result<DecodedSample> {
    // ASF/WMA has no demuxer in Symphonia; on Windows decode it with the same
    // Media Foundation Source Reader the video BGA uses.
    let _ = path; // Windows-only below; keep the signature uniform.
    #[cfg(windows)]
    {
        if is_asf(data) {
            if let Some(p) = path {
                if let Some((pcm, channels, rate)) = crate::wma::decode_pcm(p) {
                    // MF gives f32; `Sample` is rodio's configured float type.
                    let pcm: Vec<Sample> = pcm.into_iter().map(|v| v as Sample).collect();
                    let n = pcm.len();
                    if n > 0 {
                        return Ok(DecodedSample {
                            pcm: Arc::new(pcm),
                            channels,
                            rate,
                            name: name.to_string(),
                            start: 0,
                            end: n,
                        });
                    }
                }
            }
            return Err(Error::Audio(format!("{name}: ASF/WMA 解码失败（Media Foundation）")));
        }
    }
    let peeled = mp3_in_wav_payload(data);
    let bytes: &[u8] = peeled.as_deref().unwrap_or(data);
    // ID3v2-wrapped FLAC: Symphonia's FLAC reader expects `fLaC` at byte 0,
    // so hand it the slice from the marker on. Plain MP3/FLAC and the peeled
    // RIFF/MP3 shell have no such wrapper and keep their original bytes.
    let off = crate::tags::flac_start(bytes).unwrap_or(0);
    let cursor = Cursor::new(bytes[off..].to_vec());
    let decoder = Decoder::new(cursor)
        .map_err(|e| Error::Audio(format!("{name}: decoder init failed: {e:?}")))?;
    let channels = decoder.channels().get();
    let rate = decoder.sample_rate().get();
    let pcm: Vec<Sample> = decoder.collect();
    if pcm.is_empty() {
        return Err(Error::Audio(format!("{name}: decoded to zero samples")));
    }
    let n = pcm.len();
    Ok(DecodedSample {
        pcm: Arc::new(pcm),
        channels,
        rate,
        name: name.to_string(),
        start: 0,
        end: n,
    })
}

/// A keysound source that borrows the decoded PCM instead of owning a copy.
/// Volume and pan are plain per-sample gains, so triggering a note allocates
/// nothing beyond the `Box` the mixer needs. Pan used to allocate and copy the
/// whole PCM window on the render thread for every panned OJN note.
struct SharedSamples {
    pcm: Arc<Vec<Sample>>,
    pos: usize,
    /// Fractional read position, so a live rate change resamples without a
    /// discontinuity; `pos` is always `frac as usize`.
    frac: f64,
    end: usize,
    src_channels: u16,
    out_channels: u16,
    rate: u32,
    gain: Sample,
    pan_l: Sample,
    pan_r: Sample,
    /// Mono + panned: output stereo by emitting L then R for the same sample.
    dup: bool,
    pending: Option<Sample>,
    voice: Arc<Voice>,
    rate_bits: RateBits,
    silent: SilentFlag,
}

impl SharedSamples {
    fn new(
        s: &DecodedSample,
        voice: Arc<Voice>,
        gain: f32,
        pan: f32,
        rate_bits: RateBits,
        silent: SilentFlag,
        offset_ms: f64,
    ) -> Self {
        let panned = pan.abs() >= 1e-3 && s.channels <= 2;
        let (pan_l, pan_r) = if panned {
            let p = pan.clamp(-1.0, 1.0) as Sample;
            ((1.0 - p.max(0.0)).clamp(0.0, 1.0), (1.0 + p.min(0.0)).clamp(0.0, 1.0))
        } else {
            (1.0, 1.0)
        };
        let dup = panned && s.channels == 1;
        let mut out = Self {
            pcm: Arc::clone(&s.pcm),
            pos: {
                // bmson 切片按 (start..end) 的样本索引；整曲 BGM 重同步时
                // 从这里再偏移谱面时间对应的样本数。
                let start = s.start.min(s.end) as f64;
                let per_ms = s.rate.max(1) as f64 * s.channels.max(1) as f64 / 1000.0;
                ((start + offset_ms.max(0.0) * per_ms) as usize).min(s.end.min(s.pcm.len()))
            },
            frac: 0.0, // set from pos below
            end: s.end.min(s.pcm.len()),
            src_channels: s.channels.max(1),
            out_channels: if dup { 2 } else { s.channels.max(1) },
            rate: s.rate,
            gain: gain.clamp(0.0, 1.0) as Sample,
            pan_l,
            pan_r,
            dup,
            pending: None,
            voice,
            rate_bits,
            silent,
        };
        out.frac = out.pos as f64;
        out
    }

    fn rate_scale(&self) -> f64 {
        f32::from_bits(self.rate_bits.load(Ordering::Relaxed)).clamp(0.05, 8.0) as f64
    }

    fn output_left(&self) -> usize {
        let mult = if self.dup { 2 } else { 1 };
        let left = ((self.end as f64 - self.frac) / self.rate_scale()).max(0.0) as usize;
        left * mult + if self.pending.is_some() { 1 } else { 0 }
    }
}

impl Iterator for SharedSamples {
    type Item = Sample;

    fn next(&mut self) -> Option<Sample> {
        if self.silent.load(Ordering::Relaxed) {
            // Output a silent frame but keep the source alive and its read
            // position frozen: unpausing resumes exactly where it stopped.
            return Some(0.0);
        }
        if self.voice.stop.load(Ordering::Relaxed) || self.pos >= self.end {
            self.voice.done.store(true, Ordering::Relaxed);
            return None;
        }
        if let Some(v) = self.pending.take() {
            return Some(v);
        }
        // Linear resampling against the live rate. `end` is a flat sample
        // index (channels interleaved); interpolating across a channel
        // boundary is harmless at these short window sizes.
        let a = self.pcm.get(self.pos).copied()?;
        let b = self.pcm.get((self.pos + 1).min(self.end.saturating_sub(1))).copied().unwrap_or(a);
        let t = (self.frac - self.pos as f64).clamp(0.0, 1.0);
        let v = a + (b - a) * (t as Sample);
        let ch = self.pos % self.src_channels as usize;
        self.frac += self.rate_scale();
        self.pos = (self.frac as usize).min(self.end);
        if self.dup {
            self.pending = Some(v * self.gain * self.pan_r);
            return Some(v * self.gain * self.pan_l);
        }
        let g = if self.src_channels == 2 {
            if ch == 0 { self.pan_l } else { self.pan_r }
        } else {
            1.0
        };
        Some(v * self.gain * g)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.output_left();
        (n, Some(n))
    }
}

impl Source for SharedSamples {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> NonZero<u16> {
        NonZero::new(self.out_channels).unwrap_or(NonZero::<u16>::MIN)
    }

    fn sample_rate(&self) -> NonZero<u32> {
        NonZero::new(self.rate).unwrap_or(NonZero::<u32>::MIN)
    }

    fn total_duration(&self) -> Option<Duration> {
        let n = self.output_left() as f64;
        Some(Duration::from_secs_f64(
            n / self.out_channels.max(1) as f64 / self.rate.max(1) as f64,
        ))
    }
}

impl AudioEngine {
    pub fn new(master_volume: f32) -> Self {
        let (stream, handle) = match DeviceSinkBuilder::open_default_sink() {
            Ok(sink) => {
                let mixer = sink.mixer().clone();
                (Some(sink), Some(mixer))
            }
            Err(e) => {
                eprintln!("[audio] no output device ({e:?}); running silently");
                (None, None)
            }
        };
        Self {
            _stream: stream,
            handle,
            bank: HashMap::new(),
            master_volume: master_volume.clamp(0.0, 1.0),
            key_volume: 1.0,
            bg_volume: 1.0,
            lane_slots: RefCell::new(std::array::from_fn(|_| Vec::with_capacity(3))),
            lane_next: RefCell::new([0usize; crate::game::ZONE_LANES]),
            rate_bits: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            pitch_locked: Cell::new(false),
            silent: Arc::new(AtomicBool::new(false)),
            bgm_volume: Cell::new(1.0),
            misses: Vec::new(),
            bgm_ref: None,
            bgm_seconds: 0.0,
            bgm: RefCell::new(None),
            auto_sinks: RefCell::new(Vec::new()),
        }
    }

    pub fn is_silent(&self) -> bool {
        self.handle.is_none()
    }

    /// 播放→速度：与原版 `setFrequency = default_freq x rate` 等价。倍率
    /// 立即作用于所有已在响的 keysound / 自动音 / 整曲 BGM，且伴随变调。
    /// VOS 走 `set_pitch_locked(true)`：伴奏由系统 MIDI 合成器按谱面时钟
    /// 发出，演奏轨由按键触发，波形链里没有可拉伸的音频流，倍率因此保持 1.0。
    pub fn set_music_rate(&self, rate: f32) {
        let value = if self.pitch_locked.get() {
            1.0
        } else {
            rate.clamp(0.05, 8.0)
        };
        self.rate_bits.store(value.to_bits(), Ordering::Relaxed);
    }

    pub fn set_pitch_locked(&self, locked: bool) {
        self.pitch_locked.set(locked);
        // 上一首歌若停在非 1.0 档，进 VOS 前先清掉遗留的倍率。
        if locked {
            self.rate_bits.store(1.0f32.to_bits(), Ordering::Relaxed);
        }
    }

    fn rate(&self) -> RateBits {
        Arc::clone(&self.rate_bits)
    }

    fn silent_flag(&self) -> SilentFlag {
        Arc::clone(&self.silent)
    }

    /// 暂停期间冻结音频；恢复用 `set_muted(false)`。
    pub fn set_muted(&self, muted: bool) {
        self.silent.store(muted, Ordering::Relaxed);
    }

    /// 分段练习循环：把所有伴奏声部静音重放到谱面时刻 `chart_ms`。
    /// 整曲 BGM 只在 LEAD_IN_MS 触发一次，所以要从该时刻起的偏移重新挂上；
    /// 其余短音在静音重放里过期，直接丢掉。
    pub fn resync(&self, chart_ms: f64) {
        self.clear_auto();
        self.clear_lane_slots();
        let Some(r) = self.bgm_ref else { return };
        let Some(sample) = self.bank.get(&r) else { return };
        let Some(handle) = self.handle.as_ref() else { return };
        let offset_ms = (chart_ms - crate::chart::LEAD_IN_MS).max(0.0);
        let seconds = (sample.end - sample.start) as f64
            / sample.channels.max(1) as f64 / sample.rate.max(1) as f64;
        if offset_ms / 1000.0 >= seconds {
            return;
        }
        // 沿用当前 BGM 的事件音量，避免重挂后回到 1.0（用户音量设置丢失）。
        let volume = self.bgm_volume.get();
        self.stop_bgm();
        let player = Player::connect_new(handle);
        self.bgm_volume.set(volume);
        player.set_volume((volume * self.master_volume * self.bg_volume).clamp(0.0, 1.0));
        let voice = Voice::new();
        player.append(SharedSamples::new(
            sample, voice, 1.0, 0.0, self.rate(), self.silent_flag(), offset_ms,
        ));
        *self.bgm.borrow_mut() = Some(player);
    }

    /// Called from the in-game settings screen. Newly fired keysounds pick up
    /// the value on their own; the long-running BGM sink has to be updated too.
    pub fn set_master_volume(&mut self, v: f32) {
        self.master_volume = v.clamp(0.0, 1.0);
        self.update_bgm_volume();
    }

    /// `KeyVol` / `BGVol` are independent in the original -- the playable
    /// keysounds and the auto-play accompaniment have their own sliders.
    pub fn set_key_volume(&mut self, v: f32) {
        self.key_volume = v.clamp(0.0, 1.0);
    }

    pub fn set_bg_volume(&mut self, v: f32) {
        self.bg_volume = v.clamp(0.0, 1.0);
        self.update_bgm_volume();
    }

    pub fn key_volume(&self) -> f32 {
        self.key_volume
    }

    pub fn bg_volume(&self) -> f32 {
        self.bg_volume
    }

    fn update_bgm_volume(&self) {
        if let Some(sink) = self.bgm.borrow().as_ref() {
            sink.set_volume(
                (self.bgm_volume.get() * self.master_volume * self.bg_volume).clamp(0.0, 1.0),
            );
        }
    }

    /// Stop anything still held in the per-lane voice slots.
    fn clear_lane_slots(&self) {
        for slot in self.lane_slots.borrow_mut().iter_mut() {
            for old in slot.drain(..).flatten() {
                old.stop();
            }
        }
        self.lane_next.borrow_mut().fill(0);
    }

    /// Stop every still-owned auto-play voice. Called on EXIT, song end and
    /// before loading the next bank, so no accompaniment outlives the song.
    fn clear_auto(&self) {
        for v in self.auto_sinks.borrow_mut().drain(..) {
            v.stop();
        }
    }

    /// Replace the current sample bank (called when a song starts).
    pub fn load_bank(&mut self, bank: &SampleBank, _mode: M30Mode) {
        self.stop_bgm();
        self.clear_lane_slots();
        self.clear_auto();
        self.bank.clear();
        self.misses.clear();
        self.bgm_ref = bank.bgm_ref;
        let mut ids: Vec<u32> = bank.samples.keys().copied().collect();
        ids.sort_unstable();
        // Independent files: decode them on a bounded set of worker threads so
        // a large bank does not stall the song-start frame on one core. Workers
        // only write disjoint result slots; the bank and misses stay on this
        // thread (AudioEngine has RefCell/Cell and is not Send), and the id
        // order -- hence the diagnostics -- is unchanged.
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(8);
        let chunk = ((ids.len() + workers - 1) / workers).max(1);
        let mut decoded: Vec<Option<Result<DecodedSample>>> =
            (0..ids.len()).map(|_| None).collect();
        std::thread::scope(|scope| {
            for (ids_part, out_part) in ids.chunks(chunk).zip(decoded.chunks_mut(chunk)) {
                let samples = &bank.samples;
                scope.spawn(move || {
                    for (i, &id) in ids_part.iter().enumerate() {
                        let s = &samples[&id];
                        out_part[i] = Some(decode(&s.data, &s.name, s.path.as_deref()));
                    }
                });
            }
        });
        for (&id, r) in ids.iter().zip(decoded) {
            match r {
                Some(Ok(d)) => {
                    self.bank.insert(id, d);
                }
                Some(Err(e)) => {
                    eprintln!("[audio] {e}");
                    self.misses.push(id);
                }
                None => {} // every slot is written by a worker
            }
        }
        // bmson slices: share the stem's already-decoded PCM, no second
        // decode and no copy. Ids are sorted so diagnostics stay deterministic.
        let mut slice_ids: Vec<u32> = bank.slices.keys().copied().collect();
        slice_ids.sort_unstable();
        let mut slice_count = 0usize;
        for rid in slice_ids {
            let sl = &bank.slices[&rid];
            let (pcm, channels, rate, name, src_end) = match self.bank.get(&sl.source) {
                Some(s) => (Arc::clone(&s.pcm), s.channels, s.rate, s.name.clone(), s.end),
                None => continue, // stem failure is already in `misses`
            };
            let per_ms = rate.max(1) as f64 * channels.max(1) as f64 / 1000.0;
            let at = |ms: f64| -> usize { ((ms.max(0.0) * per_ms) as usize).min(src_end) };
            let start = at(sl.start_ms);
            let end = sl.end_ms.map(at).unwrap_or(src_end).clamp(start, src_end);
            if end <= start {
                self.misses.push(rid);
                continue;
            }
            self.bank.insert(
                rid,
                DecodedSample {
                    pcm,
                    channels,
                    rate,
                    name: format!("{name} [{start}..{end}]"),
                    start,
                    end,
                },
            );
            slice_count += 1;
        }
        let bgm_seconds = match self.bgm_ref.and_then(|r| self.bank.get(&r)) {
            Some(s) => {
                let frames = (s.end - s.start) as f64 / s.channels.max(1) as f64;
                frames / s.rate.max(1) as f64
            }
            None => 0.0,
        };
        self.bgm_seconds = bgm_seconds;
        for w in &bank.warnings {
            eprintln!("[audio] {w}");
        }
        eprintln!(
            "[audio] {} stems/samples decoded, {} slices, {} failed, BGM {:.1}s",
            bank.samples.len(),
            slice_count,
            self.misses.len(),
            self.bgm_seconds
        );
    }

    pub fn clear_bank(&mut self) {
        self.stop_bgm();
        self.clear_lane_slots();
        self.clear_auto();
        // 暂停中退出会把静音标志留在 true；清库时一并复位，
        // 免得下一首歌开播前音频对象仍处于冻结态。
        self.silent.store(false, Ordering::Relaxed);
        self.bgm_ref = None;
        self.bgm_seconds = 0.0;
        self.bank.clear();
        self.misses.clear();
    }

    pub fn len(&self) -> usize {
        self.bank.len()
    }

    /// Sample ids whose decoder failed on `load_bank`; used to surface a
    /// visible warning instead of only an `eprintln!` (no console on Windows).
    pub fn decode_failures(&self) -> usize {
        self.misses.len()
    }

    pub fn bgm_seconds(&self) -> f64 {
        self.bgm_seconds
    }

    fn stop_bgm(&self) {
        if let Some(sink) = self.bgm.borrow_mut().take() {
            sink.stop();
        }
    }

    /// A whole-song Ogg is triggered exactly like a keysound (by an autoplay
    /// event on the chart's timeline), but it must not be detached: we keep the
    /// Player so `clear_bank` can stop it when the player leaves the song.
    fn play_bgm(&self, handle: &Mixer, ref_id: u32, volume: f32) {
        let Some(sample) = self.bank.get(&ref_id) else { return };
        self.stop_bgm();
        let player = Player::connect_new(handle);
        self.bgm_volume.set(volume);
        player.set_volume((volume * self.master_volume * self.bg_volume).clamp(0.0, 1.0));
        let voice = Voice::new();
        player.append(SharedSamples::new(
            sample, voice, 1.0, 0.0, self.rate(), self.silent_flag(), 0.0,
        ));
        *self.bgm.borrow_mut() = Some(player);
    }

    /// A playable keysound: OJN channels 2..8, i.e. `lane = channel - 2`.
    /// O2Mania keeps three rotating voice slots per lane (`0xa0fc`); firing
    /// a slot stops the sample already sounding there. Missing refs are silent
    /// (`0x45d9b0`).
    pub fn play_key(&self, lane: usize, ref_id: u32, volume: f32, pan: f32) {
        let Some(handle) = self.handle.as_ref() else { return };
        let Some(sample) = self.bank.get(&ref_id) else { return };
        let voice = Voice::new();
        let gain = (volume * self.master_volume * self.key_volume).clamp(0.0, 1.0);
        handle.add(SharedSamples::new(
            sample, Arc::clone(&voice), gain, pan, self.rate(), self.silent_flag(), 0.0,
        ));

        let lane = lane.min(crate::game::ZONE_LANES - 1);
        let idx = {
            let mut next = self.lane_next.borrow_mut();
            let i = next[lane] % 3;
            next[lane] = (next[lane] + 1) % 3;
            i
        };
        let mut slots = self.lane_slots.borrow_mut();
        let slot = &mut slots[lane];
        while slot.len() <= idx {
            slot.push(None);
        }
        if let Some(old) = slot[idx].replace(voice) {
            old.stop();
        }
    }

    /// An auto-play / accompaniment sample (all other channels). These go to
    /// the `BGSnd` pool (48..255 in FMOD) and stack without cutting each other.
    pub fn play_auto(&self, ref_id: u32, volume: f32, pan: f32) {
        let Some(handle) = self.handle.as_ref() else { return };
        if self.bgm_ref == Some(ref_id) {
            self.play_bgm(handle, ref_id, volume);
            return;
        }
        let Some(sample) = self.bank.get(&ref_id) else { return };
        let voice = Voice::new();
        let gain = (volume * self.master_volume * self.bg_volume).clamp(0.0, 1.0);
        handle.add(SharedSamples::new(
            sample, Arc::clone(&voice), gain, pan, self.rate(), self.silent_flag(), 0.0,
        ));
        let mut pool = self.auto_sinks.borrow_mut();
        pool.retain(|v| !v.done()); // drop voices whose sound finished
        pool.push(voice);
    }
}
