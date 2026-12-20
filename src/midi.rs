//! System MIDI output for VOS charts.
//!
//! The original O2Mania enumerates DirectMusic ports, lets the user pick one in
//! the settings dialog (`[Config] MidiPort`), and plays VOS by sending
//! `DMUS_PMSG` note-on / note-off messages on the chart clock -- there is no
//! audio stream to stretch, which is why its music gear changes timing without
//! changing pitch. Here the same shape is kept with WinMM `midiOut*`: the port
//! is the Windows system synthesizer (Microsoft GS Wavetable Synth, or a
//! user-mode / WDM synth installed by a driver), and `midiOutShortMsg` is the
//! equivalent of the original's `DMUS_PMSG` send.
//!
//! `MidiEvent` lives in the dependency-light core so `vos.rs` and its tests
//! can build without a windowing stack. The OS bindings are only compiled for
//! `game` on Windows; every other target gets an empty device list and a clear
//! warning, matching the original being a Windows-only DirectMusic client.

/// One short MIDI message, stamped with chart time (ms).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MidiEvent {
    pub time_ms: f64,
    pub status: u8,
    pub data1: u8,
    pub data2: u8,
}

impl MidiEvent {
    /// The `u32` layout `midiOutShortMsg` expects: status, data1, data2.
    pub fn message(self) -> u32 {
        self.status as u32 | ((self.data1 as u32) << 8) | ((self.data2 as u32) << 16)
    }
}

#[derive(Debug, Clone)]
pub struct MidiDevice {
    pub id: u32,
    pub name: String,
    /// Human-readable port capabilities, like the original's DMUS_PORTCAPS
    /// description (technology + polyphony).
    pub caps: String,
}

/// Sorted order within one timestamp: instrument setup, note-off, note-on.
fn order(status: u8) -> u8 {
    match status >> 4 {
        0xc => 0,
        0x8 => 1,
        0x9 => 2,
        _ => 3,
    }
}

#[cfg(all(windows, feature = "game"))]
mod sys {
    use super::MidiDevice;
    // The Win32 metadata puts mmeapi.h's MIDI output APIs under
    // `Win32::Media::Audio` (the `Win32_Media_Audio` feature), not
    // `Win32::Media::Multimedia` (AVI / MCI / mmio).
    use windows::Win32::Media::Audio::{
        midiOutClose, midiOutGetDevCapsW, midiOutGetNumDevs, midiOutOpen,
        midiOutReset, midiOutShortMsg, HMIDIOUT, MIDI_WAVE_OPEN_TYPE, MIDIOUTCAPSW,
    };

    pub fn devices() -> Vec<MidiDevice> {
        let count = unsafe { midiOutGetNumDevs() } as usize;
        let mut out = Vec::with_capacity(count);
        for id in 0..count {
            let mut caps = unsafe { std::mem::zeroed::<MIDIOUTCAPSW>() };
            let size = std::mem::size_of::<MIDIOUTCAPSW>();
            if unsafe { midiOutGetDevCapsW(id as _, &mut caps, size as _) } != 0 {
                continue;
            }
            // MIDIOUTCAPSW is #[repr(C, packed(1))]: copy fields out by value
            // before borrowing/formatting them, or rustc rejects an unaligned
            // reference (format_args! takes a reference to each argument).
            let pname = caps.szPname;
            let technology = caps.wTechnology;
            let voices = caps.wVoices;
            let end = pname.iter().position(|&c| c == 0).unwrap_or(pname.len());
            let name = String::from_utf16_lossy(&pname[..end]);
            // MOD_MIDIPORT / MOD_SYNTH / ... from mmsystem.h. The descriptions
            // are the same ones the original builds from DMUS_PORTCAPS.dwFlags.
            let tech = match technology {
                1 => "MIDI 端口",
                2 => "合成器",
                3 => "方波合成器",
                4 => "FM 合成器",
                5 => "映射器",
                6 => "波表合成器",
                7 => "软件合成器",
                _ => "其它",
            };
            out.push(MidiDevice {
                id: id as u32,
                name,
                caps: format!("{tech} · {voices} 复音"),
            });
        }
        out
    }

    pub struct Out(HMIDIOUT);

    impl Out {
        pub fn open(id: u32) -> Option<Self> {
            let mut h = unsafe { std::mem::zeroed::<HMIDIOUT>() };
            // No callback, no instance data, CALLBACK_NULL (0): pure output.
            // windows-rs types dwcallback/dwinstance as Option<usize> and
            // fdwopen as MIDI_WAVE_OPEN_TYPE(pub u32), so 0/0/0 won't infer.
            let r = unsafe {
                midiOutOpen(&mut h, id, None, None, MIDI_WAVE_OPEN_TYPE(0))
            };
            (r == 0).then(|| Self(h))
        }

        pub fn short(&self, msg: u32) {
            unsafe { midiOutShortMsg(self.0, msg) };
        }

        pub fn reset(&self) {
            unsafe { midiOutReset(self.0) };
        }
    }

    impl Drop for Out {
        fn drop(&mut self) {
            unsafe {
                midiOutReset(self.0);
                midiOutClose(self.0);
            }
        }
    }
}

#[cfg(not(all(windows, feature = "game")))]
mod sys {
    use super::MidiDevice;

    pub fn devices() -> Vec<MidiDevice> {
        Vec::new()
    }

    pub struct Out;

    impl Out {
        pub fn open(_id: u32) -> Option<Self> {
            None
        }
        pub fn short(&self, _msg: u32) {}
        pub fn reset(&self) {}
    }
}

pub fn devices() -> Vec<MidiDevice> {
    sys::devices()
}

/// Drives a chart-time-stamped MIDI message queue off the play clock.
/// Dropping it (leaving play / closing the window) resets and closes the port,
/// exactly as the original's `0x43e260` sends All Notes Off on stop.
pub struct MidiPlayer {
    out: Option<sys::Out>,
    pub events: Vec<MidiEvent>,
    cursor: usize,
    silenced: bool,
    pub warning: Option<String>,
}

impl MidiPlayer {
    /// Open the port whose name matches `name`, or the first one when it is
    /// absent (the original restores its saved `MidiPort` by comparing port
    /// descriptions, then falls back to enumeration).
    pub fn open(name: Option<&str>, mut events: Vec<MidiEvent>) -> Self {
        events.sort_by(|a, b| {
            a.time_ms
                .total_cmp(&b.time_ms)
                .then_with(|| order(a.status).cmp(&order(b.status)))
        });
        let list = devices();
        let dev = name
            .filter(|n| !n.is_empty())
            .and_then(|n| list.iter().find(|d| d.name == n))
            .or_else(|| list.first());
        let (out, warning) = match dev {
            None => (None, Some("未找到系统 MIDI 合成器（仅 Windows 支持）".into())),
            Some(d) => match sys::Out::open(d.id) {
                Some(o) => (Some(o), None),
                None => (None, Some(format!("MIDI 端口 {} 打开失败", d.name))),
            },
        };
        let mut player = Self { out, events, cursor: 0, silenced: false, warning };
        player.all_off();
        player
    }

    /// Send every message up to `now_ms`. The clock is already scaled by the
    /// music gear, so events move in time without any pitch/sample-rate change.
    pub fn advance(&mut self, now_ms: f64) {
        let Some(out) = &self.out else { return };
        self.silenced = false;
        while self.cursor < self.events.len() && self.events[self.cursor].time_ms <= now_ms {
            out.short(self.events[self.cursor].message());
            self.cursor += 1;
        }
    }

    /// Pause / countdown / seek: kill the sounding notes once. Unlike an audio
    /// stream, a MIDI note that already started keeps sounding until its
    /// note-off, so holding the clock still needs an explicit All Notes Off.
    pub fn all_off(&mut self) {
        if self.silenced {
            return;
        }
        if let Some(out) = &self.out {
            for ch in 0..16u32 {
                out.short(0xb0 | ch | (0x7b << 8)); // Bn 7B 00, All Notes Off
            }
            out.reset();
        }
        self.silenced = true;
    }

    /// Reposition the event cursor without replaying the messages before `t`.
    pub fn seek(&mut self, t: f64) {
        self.all_off();
        self.cursor = self.events.partition_point(|e| e.time_ms <= t);
    }
}
