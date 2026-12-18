//! Audio engine.
//!
//! Every keysound is decoded once into PCM and cached. On trigger we share that
//! buffer through an `Arc`-backed `Source` and create a `Player`; rodio's output
//! stream uses a dynamic mixer, so overlapping sinks sum naturally. Every sink
//! stays owned by this engine so leaving a song can stop all of them -- a
//! detached sink cannot be reached by `stop()` and would play to its end.
//! If no audio device is available the engine degrades to silent mode instead
//! of killing the game.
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
//! keeps two volume multipliers. Samples are configured while paused and only
//! then started, matching `playSound(..., paused=TRUE)` -> setPan/setVolume ->
//! `setPaused(FALSE)`.

use crate::error::{Error, Result};
use crate::ojm::{M30Mode, SampleBank};
use rodio::mixer::Mixer;
use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, Sample, Source};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::Cursor;
use std::num::NonZero;
use std::sync::Arc;
use std::time::Duration;

struct DecodedSample {
    pcm: Arc<Vec<Sample>>,
    channels: u16,
    rate: u32,
    name: String,
    /// bmson slices share the stem's `pcm` and only differ in this window
    /// (sample indices). Whole-file samples use 0..pcm.len().
    start: usize,
    end: usize,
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
    /// Three rotating voice slots per playable lane (0..6).
    lane_slots: RefCell<[Vec<Option<Player>>; 7]>,
    lane_next: RefCell<[usize; 7]>,
    /// Volume of the currently running BGM sink, kept for live volume edits.
    bgm_volume: Cell<f32>,
    misses: Vec<u32>,
    /// Ref id of a whole-song Ogg in a BGM-only OJM (see `SampleBank::bgm_ref`).
    bgm_ref: Option<u32>,
    /// Decoded length of the BGM sample, in seconds (0 when there is none).
    bgm_seconds: f64,
    /// Kept (not detached) so returning to the song list can stop the music.
    bgm: RefCell<Option<Player>>,
    /// Auto-play / accompaniment players. They stack without cutting each other,
    /// but must stay owned: `clear_bank()` stops them all on EXIT / song end.
    /// Pruned by `empty()` on each trigger so the pool does not grow forever.
    auto_sinks: RefCell<Vec<Player>>,
}

fn decode(data: &[u8], name: &str) -> Result<DecodedSample> {
    let cursor = Cursor::new(data.to_vec());
    let decoder = Decoder::new(cursor)
        .map_err(|e| Error::Audio(format!("{name}: decoder init failed: {e:?}")))?;
    let channels = decoder.channels().get();
    let rate = decoder.sample_rate().get();
    // 0.23 decodes to `Sample` (f32 by default, [-1, 1]); cache that
    // directly, with no i16 round-trip or per-sample conversion on the
    // audio thread. Costs 4 bytes/sample instead of 2 in the bank.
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
/// `Player::append` takes any `Source`, so sharing the `Arc` avoids copying
/// the buffer on every trigger (real charts fire thousands of them).
struct SharedSamples {
    pcm: Arc<Vec<Sample>>,
    pos: usize,
    end: usize,
    channels: u16,
    rate: u32,
}

impl SharedSamples {
    fn new(pcm: Arc<Vec<Sample>>, start: usize, end: usize, channels: u16, rate: u32) -> Self {
        Self { pcm, pos: start, end, channels, rate }
    }
}

impl Iterator for SharedSamples {
    type Item = Sample;

    fn next(&mut self) -> Option<Sample> {
        if self.pos >= self.end {
            return None;
        }
        let v = self.pcm.get(self.pos).copied()?;
        self.pos += 1;
        Some(v)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.end.saturating_sub(self.pos);
        (n, Some(n))
    }
}

impl Source for SharedSamples {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> NonZero<u16> {
        NonZero::new(self.channels).unwrap_or(NonZero::<u16>::MIN)
    }

    fn sample_rate(&self) -> NonZero<u32> {
        NonZero::new(self.rate).unwrap_or(NonZero::<u32>::MIN)
    }

    fn total_duration(&self) -> Option<Duration> {
        let frames = self.end.saturating_sub(self.pos) as f64 / self.channels.max(1) as f64;
        Some(Duration::from_secs_f64(frames / self.rate.max(1) as f64))
    }
}

/// pan in [-1, 1]: negative = left, positive = right. A centred sample keeps
/// sharing the cached buffer; only a panned one needs its own allocation, and
/// that allocation covers just the slice window, never the whole stem.
/// Returns the buffer and the window to hand to `SharedSamples`.
fn apply_pan(
    pcm: &Arc<Vec<Sample>>,
    start: usize,
    end: usize,
    channels: u16,
    pan: f32,
) -> (Arc<Vec<Sample>>, u16, usize, usize) {
    if pan.abs() < 1e-3 || channels > 2 {
        return (Arc::clone(pcm), channels, start, end);
    }
    let p = pan.clamp(-1.0, 1.0) as Sample;
    let lg = (1.0 - p.max(0.0)).clamp(0.0, 1.0);
    let rg = (1.0 + p.min(0.0)).clamp(0.0, 1.0);
    // Gains are in [0, 1] and decoded samples in [-1, 1], so the product
    // stays in range; no i16 clamp is needed any more.
    let scale = |v: Sample, g: Sample| -> Sample { v * g };
    let a = start.min(pcm.len());
    let b = end.min(pcm.len());
    let range = &pcm.as_ref()[a..b];
    let out = if channels == 1 {
        let mut out = Vec::with_capacity(range.len() * 2);
        for &v in range {
            out.push(scale(v, lg));
            out.push(scale(v, rg));
        }
        out
    } else {
        let mut out = Vec::with_capacity(range.len());
        for frame in range.chunks_exact(2) {
            out.push(scale(frame[0], lg));
            out.push(scale(frame[1], rg));
        }
        out
    };
    let len = out.len();
    (Arc::new(out), 2, 0, len)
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
            lane_next: RefCell::new([0usize; 7]),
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

    /// Stop every still-owned auto-play sink. Called on EXIT, song end and
    /// before loading the next bank, so no accompaniment outlives the song.
    fn clear_auto(&self) {
        for sink in self.auto_sinks.borrow_mut().drain(..) {
            sink.stop();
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
                        out_part[i] = Some(decode(&s.data, &s.name));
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
        // 整曲 BGM 只播一遍：音频先于谱面结束时后面保持静音，
        // 不再把同一段 Ogg 循环排进 Player。
        player.append(SharedSamples::new(
            Arc::clone(&sample.pcm),
            sample.start,
            sample.end,
            sample.channels,
            sample.rate,
        ));
        *self.bgm.borrow_mut() = Some(player);
    }

    /// A playable keysound: OJN channels 2..8, i.e. `lane = channel - 2`.
    /// O2Mania keeps three rotating voice slots per lane (`0xa0fc`); firing
    /// a slot stops the sample already sounding there. Missing refs are silent
    /// (`0x45d9b0`), and the sample is configured before it is started.
    pub fn play_key(&self, lane: usize, ref_id: u32, volume: f32, pan: f32) {
        let Some(handle) = self.handle.as_ref() else { return };
        let Some(sample) = self.bank.get(&ref_id) else { return };
        let (pcm, channels, start, end) =
            apply_pan(&sample.pcm, sample.start, sample.end, sample.channels, pan);
        let sink = Player::connect_new(handle);
        sink.set_volume((volume * self.master_volume * self.key_volume).clamp(0.0, 1.0));
        sink.append(SharedSamples::new(pcm, start, end, channels, sample.rate));

        let lane = lane.min(6);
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
        if let Some(old) = slot[idx].take() {
            old.stop();
        }
        slot[idx] = Some(sink);
    }

    /// An auto-play / accompaniment sample (all other channels). These go to
    /// the `BGSnd` pool (48..255 in FMOD) and stack without cutting each other.
    /// The sinks stay in `auto_sinks` instead of being detached, otherwise a
    /// whole-song Ogg would keep playing after EXIT / the results screen.
    pub fn play_auto(&self, ref_id: u32, volume: f32, pan: f32) {
        let Some(handle) = self.handle.as_ref() else { return };
        if self.bgm_ref == Some(ref_id) {
            self.play_bgm(handle, ref_id, volume);
            return;
        }
        let Some(sample) = self.bank.get(&ref_id) else { return };
        let (pcm, channels, start, end) =
            apply_pan(&sample.pcm, sample.start, sample.end, sample.channels, pan);
        let sink = Player::connect_new(handle);
        sink.set_volume((volume * self.master_volume * self.bg_volume).clamp(0.0, 1.0));
        sink.append(SharedSamples::new(pcm, start, end, channels, sample.rate));
        let mut pool = self.auto_sinks.borrow_mut();
        pool.retain(|s| !s.empty()); // drop players whose sound finished
        pool.push(sink);
    }
}
