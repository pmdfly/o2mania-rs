//! Audio engine.
//!
//! Every keysound is decoded once into PCM and cached. On trigger we share that
//! buffer through an `Arc`-backed `Source` and create a short-lived `Sink` that
//! is `detach()`ed; rodio's output stream uses a dynamic mixer, so overlapping
//! sinks sum naturally -- exactly what a keysounded rhythm game needs. If no
//! audio device is available the engine degrades to silent mode instead of
//! killing the game.

use crate::error::{Error, Result};
use crate::ojm::{M30Mode, SampleBank};
use rodio::{Decoder, OutputStream, OutputStreamHandle, Sink, Source};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

struct DecodedSample {
    pcm: Arc<Vec<i16>>,
    channels: u16,
    rate: u32,
    name: String,
}

pub struct AudioEngine {
    _stream: Option<OutputStream>,
    handle: Option<OutputStreamHandle>,
    bank: HashMap<u32, DecodedSample>,
    master_volume: f32,
    misses: Vec<u32>,
    /// Ref id of a whole-song Ogg in a BGM-only OJM (see `SampleBank::bgm_ref`).
    bgm_ref: Option<u32>,
    /// Some BGM-only Oggs are a loop shorter than the chart; repeat them.
    bgm_repeats: u32,
    /// Decoded length of the BGM sample, in seconds (0 when there is none).
    bgm_seconds: f64,
    /// Kept (not detached) so returning to the song list can stop the music.
    bgm: RefCell<Option<Sink>>,
}

fn decode(data: &[u8], name: &str) -> Result<DecodedSample> {
    let cursor = Cursor::new(data.to_vec());
    let decoder = Decoder::new(cursor)
        .map_err(|e| Error::Audio(format!("{name}: decoder init failed: {e:?}")))?;
    let channels = decoder.channels().max(1);
    let rate = decoder.sample_rate().max(1);
    let pcm: Vec<i16> = decoder.collect();
    if pcm.is_empty() {
        return Err(Error::Audio(format!("{name}: decoded to zero samples")));
    }
    Ok(DecodedSample {
        pcm: Arc::new(pcm),
        channels,
        rate,
        name: name.to_string(),
    })
}

/// A keysound source that borrows the decoded PCM instead of owning a copy.
/// `SamplesBuffer::new` only accepts `Into<Vec<i16>>`, which used to clone the
/// whole buffer on every trigger (a 1.2 s stereo sample is ~200 KB, and real
/// charts fire thousands of them). rodio's `Sink::append` takes any `Source`,
/// so sharing the `Arc` removes that copy without touching playback semantics.
struct SharedSamples {
    pcm: Arc<Vec<i16>>,
    pos: usize,
    channels: u16,
    rate: u32,
}

impl SharedSamples {
    fn new(pcm: Arc<Vec<i16>>, channels: u16, rate: u32) -> Self {
        Self { pcm, pos: 0, channels, rate }
    }
}

impl Iterator for SharedSamples {
    type Item = i16;

    fn next(&mut self) -> Option<i16> {
        let v = self.pcm.get(self.pos).copied()?;
        self.pos += 1;
        Some(v)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.pcm.len().saturating_sub(self.pos);
        (n, Some(n))
    }
}

impl Source for SharedSamples {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn total_duration(&self) -> Option<Duration> {
        let frames = self.pcm.len() as f64 / self.channels.max(1) as f64;
        Some(Duration::from_secs_f64(frames / self.rate.max(1) as f64))
    }
}

/// pan in [-1, 1]: negative = left, positive = right. A centred sample keeps
/// sharing the cached buffer; only a panned one needs its own allocation.
fn apply_pan(pcm: &Arc<Vec<i16>>, channels: u16, pan: f32) -> (Arc<Vec<i16>>, u16) {
    if pan.abs() < 1e-3 || channels > 2 {
        return (Arc::clone(pcm), channels);
    }
    let p = pan.clamp(-1.0, 1.0);
    let lg = (1.0 - p.max(0.0)).clamp(0.0, 1.0);
    let rg = (1.0 + p.min(0.0)).clamp(0.0, 1.0);
    let scale = |v: i16, g: f32| -> i16 {
        ((v as f32 * g) as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16
    };
    let out = if channels == 1 {
        let mut out = Vec::with_capacity(pcm.len() * 2);
        for &v in pcm.iter() {
            out.push(scale(v, lg));
            out.push(scale(v, rg));
        }
        out
    } else {
        let mut out = Vec::with_capacity(pcm.len());
        for frame in pcm.as_ref().chunks_exact(2) {
            out.push(scale(frame[0], lg));
            out.push(scale(frame[1], rg));
        }
        out
    };
    (Arc::new(out), 2)
}

impl AudioEngine {
    pub fn new(master_volume: f32) -> Self {
        let (stream, handle) = match OutputStream::try_default() {
            Ok((s, h)) => (Some(s), Some(h)),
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
            misses: Vec::new(),
            bgm_ref: None,
            bgm_repeats: 1,
            bgm_seconds: 0.0,
            bgm: RefCell::new(None),
        }
    }

    pub fn is_silent(&self) -> bool {
        self.handle.is_none()
    }

    /// Called from the in-game settings screen. Newly fired keysounds pick up
    /// the value on their own; the long-running BGM sink has to be updated too.
    pub fn set_master_volume(&mut self, v: f32) {
        self.master_volume = v.clamp(0.0, 1.0);
        if let Some(sink) = self.bgm.borrow().as_ref() {
            sink.set_volume(self.master_volume);
        }
    }

    /// Replace the current sample bank (called when a song starts).
    pub fn load_bank(&mut self, bank: &SampleBank, _mode: M30Mode) {
        self.stop_bgm();
        self.bank.clear();
        self.misses.clear();
        self.bgm_ref = bank.bgm_ref;
        let mut ids: Vec<u32> = bank.samples.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let s = &bank.samples[&id];
            match decode(&s.data, &s.name) {
                Ok(d) => {
                    self.bank.insert(id, d);
                }
                Err(e) => {
                    eprintln!("[audio] {e}");
                    self.misses.push(id);
                }
            }
        }
        let bgm_seconds = match self.bgm_ref.and_then(|r| self.bank.get(&r)) {
            Some(s) => {
                let frames = s.pcm.len() as f64 / s.channels.max(1) as f64;
                frames / s.rate.max(1) as f64
            }
            None => 0.0,
        };
        self.bgm_seconds = bgm_seconds;
        for w in &bank.warnings {
            eprintln!("[ojm] {w}");
        }
        eprintln!(
            "[audio] {} samples decoded, {} failed, BGM {:.1}s",
            self.bank.len(),
            self.misses.len(),
            self.bgm_seconds
        );
    }

    pub fn clear_bank(&mut self) {
        self.stop_bgm();
        self.bgm_ref = None;
        self.bgm_repeats = 1;
        self.bgm_seconds = 0.0;
        self.bank.clear();
        self.misses.clear();
    }

    pub fn len(&self) -> usize {
        self.bank.len()
    }

    pub fn bgm_seconds(&self) -> f64 {
        self.bgm_seconds
    }

    /// Repeat the whole-song Ogg so it covers the whole chart. Called by the
    /// game once the chart's duration is known.
    pub fn set_bgm_repeats(&mut self, repeats: u32) {
        self.bgm_repeats = repeats.clamp(1, 16);
    }

    fn stop_bgm(&self) {
        if let Some(sink) = self.bgm.borrow_mut().take() {
            sink.stop();
        }
    }

    /// A whole-song Ogg is triggered exactly like a keysound (by an autoplay
    /// event on the chart's timeline), but it must not be detached: we keep the
    /// Sink so `clear_bank` can stop it when the player leaves the song.
    fn play_bgm(&self, handle: &OutputStreamHandle, ref_id: u32, volume: f32) {
        let Some(sample) = self.bank.get(&ref_id) else { return };
        self.stop_bgm();
        match Sink::try_new(handle) {
            Ok(sink) => {
                sink.set_volume((volume * self.master_volume).clamp(0.0, 1.0));
                // Sink::append queues sources; repeating the same PCM N times
                // covers charts longer than the Ogg (e.g. a 104s loop in a
                // 205s chart). Every repeat shares the same Arc, so a 2x loop
                // no longer copies ~18 MB twice. Stays stoppable via clear_bank().
                for _ in 0..self.bgm_repeats.max(1) {
                    sink.append(SharedSamples::new(
                        Arc::clone(&sample.pcm),
                        sample.channels,
                        sample.rate,
                    ));
                }
                *self.bgm.borrow_mut() = Some(sink);
            }
            Err(e) => eprintln!("[audio] cannot start BGM ref {ref_id}: {e:?}"),
        }
    }

    /// Fire-and-forget a keysound. `volume` comes from the OJN vol_pan nibble.
    pub fn play(&self, ref_id: u32, volume: f32, pan: f32) {
        let Some(handle) = self.handle.as_ref() else { return };
        if self.bgm_ref == Some(ref_id) {
            self.play_bgm(handle, ref_id, volume);
            return;
        }
        let Some(sample) = self.bank.get(&ref_id) else { return };
        let (pcm, channels) = apply_pan(&sample.pcm, sample.channels, pan);
        match Sink::try_new(handle) {
            Ok(sink) => {
                sink.set_volume((volume * self.master_volume).clamp(0.0, 1.0));
                sink.append(SharedSamples::new(pcm, channels, sample.rate));
                sink.detach();
            }
            Err(e) => eprintln!("[audio] cannot play ref {ref_id}: {e:?}"),
        }
    }
}
