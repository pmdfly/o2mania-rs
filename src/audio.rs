//! Audio engine.
//!
//! Every keysound is decoded once into PCM and cached. On trigger we create a
//! short-lived `Sink` and `detach()` it; rodio's output stream uses a dynamic
//! mixer, so overlapping sinks sum naturally -- exactly what a keysounded
//! rhythm game needs. If no audio device is available the engine degrades to
//! silent mode instead of killing the game.

use crate::error::{Error, Result};
use crate::ojm::{M30Mode, SampleBank};
use rodio::buffer::SamplesBuffer;
use rodio::{Decoder, OutputStream, OutputStreamHandle, Sink, Source};
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;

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

/// pan in [-1, 1]: negative = left, positive = right.
fn apply_pan(pcm: &[i16], channels: u16, pan: f32) -> (Vec<i16>, u16) {
    if pan.abs() < 1e-3 || channels > 2 {
        return (pcm.to_vec(), channels);
    }
    let p = pan.clamp(-1.0, 1.0);
    let lg = (1.0 - p.max(0.0)).clamp(0.0, 1.0);
    let rg = (1.0 + p.min(0.0)).clamp(0.0, 1.0);
    let scale = |v: i16, g: f32| -> i16 {
        ((v as f32 * g) as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16
    };
    if channels == 1 {
        let mut out = Vec::with_capacity(pcm.len() * 2);
        for &v in pcm {
            out.push(scale(v, lg));
            out.push(scale(v, rg));
        }
        (out, 2)
    } else {
        let mut out = Vec::with_capacity(pcm.len());
        for frame in pcm.chunks_exact(2) {
            out.push(scale(frame[0], lg));
            out.push(scale(frame[1], rg));
        }
        (out, 2)
    }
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
        }
    }

    pub fn is_silent(&self) -> bool {
        self.handle.is_none()
    }

    /// Replace the current sample bank (called when a song starts).
    pub fn load_bank(&mut self, bank: &SampleBank, _mode: M30Mode) {
        self.bank.clear();
        self.misses.clear();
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
        for w in &bank.warnings {
            eprintln!("[ojm] {w}");
        }
        eprintln!(
            "[audio] {} samples decoded, {} failed",
            self.bank.len(),
            self.misses.len()
        );
    }

    pub fn clear_bank(&mut self) {
        self.bank.clear();
        self.misses.clear();
    }

    pub fn len(&self) -> usize {
        self.bank.len()
    }

    /// Fire-and-forget a keysound. `volume` comes from the OJN vol_pan nibble.
    pub fn play(&self, ref_id: u32, volume: f32, pan: f32) {
        let Some(handle) = self.handle.as_ref() else { return };
        let Some(sample) = self.bank.get(&ref_id) else { return };
        let (pcm, channels) = apply_pan(&sample.pcm, sample.channels, pan);
        match Sink::try_new(handle) {
            Ok(sink) => {
                sink.set_volume((volume * self.master_volume).clamp(0.0, 1.0));
                sink.append(SamplesBuffer::new(channels, sample.rate, pcm));
                sink.detach();
            }
            Err(e) => eprintln!("[audio] cannot play ref {ref_id}: {e:?}"),
        }
    }
}
