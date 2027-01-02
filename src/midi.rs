//! System MIDI output for VOS charts.
//!
//! The original O2Mania enumerates DirectMusic ports, lets the user pick one
//! in the settings dialog (`MidiPort`, `0x5016b8`), loads the VOS as
//! `.\Tmp.mid` (`0x43e670`) for the clock-driven accompaniment, and sends
//! `DMUS_PMSG` note messages for the playable notes on key press (`0x458740`).
//! There is no audio stream to stretch, which is why its music gear changes
//! timing without changing pitch. Here the same shape is kept with WinMM
//! `midiOut*`: the port is the Windows system synthesizer (Microsoft GS
//! Wavetable Synth, or a user-mode / WDM synth installed by a driver).
//! `0x43dd60` proves the message layout: `bl` -> PMSG+0x38 (status),
//! `ebx>>8` -> +0x39, `ebx>>16` -> +0x3a, i.e. exactly
//! `status | data1<<8 | data2<<16`, so `midiOutShortMsg` is a literal
//! equivalent rather than an inferred stand-in.
//!
//! `MidiEvent` lives in the dependency-light core so `vos.rs` and its tests
//! can build without a windowing stack. The OS bindings are only compiled for
//! `game` on Windows; every other target gets an empty device list and a clear
//! warning, matching the original being a Windows-only DirectMusic client.
//!
//! Port setup mirrors the original's `0x43e350` init sequence and `0x43e664`
//! master volume as WinMM short messages, while the trailing SMF's program /
//! controller events (parsed in `vos.rs`) take over instrument configuration
//! on the chart clock -- the DirectMusic loader's role for `.\Tmp.mid`.
//!
//! The settings dialog's reverb / chorus checkboxes correspond to
//! `DMUS_PORTPARAMS.dwEffectFlags`; WinMM has no such parameter, so they are
//! realised as GS effect sends (CC91 / CC93) plus a GS SysEx reverb type,
//! applied when the port is opened for the next song.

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

/// Sorted order within one timestamp: port setup (program / controller),
/// note-off, note-on, then the remaining channel messages. The original's
/// DirectMusic loader applies SMF program and controller events before the
/// segment plays, so at tick 0 they must precede the first note-on.
fn order(status: u8) -> u8 {
    match status >> 4 {
        0xb | 0xc => 0,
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
    use windows::core::PSTR;
    use windows::Win32::Media::Audio::{
        midiOutClose, midiOutGetDevCapsW, midiOutGetNumDevs, midiOutLongMsg,
        midiOutOpen, midiOutPrepareHeader, midiOutReset, midiOutShortMsg,
        midiOutUnprepareHeader, HMIDIOUT, MHDR_DONE, MIDI_WAVE_OPEN_TYPE,
        MIDIHDR, MIDIOUTCAPSW,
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

    // The handle is opened with CALLBACK_NULL (see `Out::open`): no callback,
    // no window message, no instance data and therefore no thread affinity.
    // WinMM's short/long message, reset and close entry points are callable
    // from any thread, and `Out` is owned exclusively by one `MidiPlayer`
    // inside one `Play`. Marking it Send lets the whole prepared `Play` move
    // from the song-start worker back to the UI thread; the handle is only
    // ever used again on that thread.
    unsafe impl Send for Out {}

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

        /// GS SysEx via `midiOutLongMsg`. The header and buffer live on this
        /// stack frame, so poll MHDR_DONE before unpreparing/freeing them.
        pub fn sysex(&self, data: &[u8]) {
            let mut buf = data.to_vec();
            let mut hdr = unsafe { std::mem::zeroed::<MIDIHDR>() };
            let size = std::mem::size_of::<MIDIHDR>() as u32;
            hdr.lpData = PSTR(buf.as_mut_ptr());
            hdr.dwBufferLength = buf.len() as u32;
            if unsafe { midiOutPrepareHeader(self.0, &mut hdr, size) } != 0 {
                return;
            }
            if unsafe { midiOutLongMsg(self.0, &hdr, size) } == 0 {
                for _ in 0..1000 {
                    let flags = hdr.dwFlags; // packed(1): read by value only
                    if flags & MHDR_DONE != 0 {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
            unsafe { midiOutUnprepareHeader(self.0, &mut hdr, size) };
        }

        /// Roland GS DT1: set the reverb type to Hall 2 (`40 01 30`). The
        /// original gets the same choice from `DMUS_PORTPARAMS.dwEffectFlags`
        /// and `DMUS_WAVES_REVERB_PARAMS`; WinMM has no such parameter, so the
        /// port's GS synth is configured directly.
        fn gs_reverb_type(&self) {
            let body = [0x40, 0x01, 0x30, 0x04]; // address 40 01 30, Hall 2
            let sum: u32 = body.iter().map(|&b| b as u32).sum();
            let checksum = (0x100u32 - sum) & 0x7f;
            self.sysex(&[
                0xf0, 0x41, 0x10, 0x42, 0x12,
                body[0], body[1], body[2], body[3],
                checksum as u8, 0xf7,
            ]);
        }

        /// `0x43e350` reads up to 0x85 hexadecimal short messages from a
        /// config file and sends each through `0x43dd60` with `Sleep(10)`:
        /// a GS/DLS init sequence that puts every PChannel in a known GM
        /// state. This is the same shape over WinMM short messages, with the
        /// master volume left as CC7 so the settings slider can move it.
        pub fn init_port(&self, master: f32, reverb: bool, chorus: bool) {
            let v = (master.clamp(0.0, 1.0) * 127.0).round() as u32;
            // DMUS_EFFECT_REVERB / DMUS_EFFECT_CHORUS become the GS effect
            // sends CC91 / CC93 on every channel; 0 switches the effect off.
            let rv = if reverb { 0x7f } else { 0 };
            let cv = if chorus { 0x7f } else { 0 };
            if reverb {
                self.gs_reverb_type();
            }
            for ch in 0..16u32 {
                self.short(0xb0 | ch | (0x79 << 8)); // Reset All Controllers
                self.short(0xb0 | ch | (0x07 << 8) | (v << 16)); // volume
                self.short(0xb0 | ch | (0x0a << 8) | (0x40 << 16)); // pan centre
                // After CC121: it resets the effect sends too, so re-apply.
                self.short(0xb0 | ch | (0x5b << 8) | (rv << 16)); // CC91 reverb
                self.short(0xb0 | ch | (0x5d << 8) | (cv << 16)); // CC93 chorus
                self.short(0xb0 | ch | (0x65 << 8) | (0x00 << 16)); // RPN = 0
                self.short(0xb0 | ch | (0x64 << 8) | (0x00 << 16));
                self.short(0xb0 | ch | (0x06 << 8) | (0x0c << 16)); // bend range 12
                self.short(0xb0 | ch | (0x26 << 8) | (0x00 << 16));
                // GM reserves channel 9 for percussion; real VOS SMFs never
                // send a program there (only RPN setup), so leave the kit.
                if ch != 9 {
                    self.short(0xc0 | ch); // GM program 0
                }
            }
        }

        /// `GUID_PerfMasterVolume` in `0x43e664`, reachable at runtime too.
        pub fn set_master(&self, master: f32) {
            let v = (master.clamp(0.0, 1.0) * 127.0).round() as u32;
            for ch in 0..16u32 {
                self.short(0xb0 | ch | (0x07 << 8) | (v << 16));
            }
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
        pub fn init_port(&self, _master: f32, _reverb: bool, _chorus: bool) {}
        pub fn set_master(&self, _master: f32) {}
    }
}

pub fn devices() -> Vec<MidiDevice> {
    sys::devices()
}

/// Drives the accompaniment's chart-time-stamped MIDI queue off the play clock;
/// playable notes are sent on key press through `key_message`.
/// Dropping it (leaving play / closing the window) resets and closes the port,
/// exactly as the original's `0x43e260` sends All Notes Off on stop.
pub struct MidiPlayer {
    out: Option<sys::Out>,
    pub events: Vec<MidiEvent>,
    cursor: usize,
    silenced: bool,
    master_volume: f32,
    pub warning: Option<String>,
}

impl MidiPlayer {
    /// Open the port whose name matches `name`, or the first one when it is
    /// absent (the original restores its saved `MidiPort` by comparing port
    /// descriptions, then falls back to enumeration). `master_volume` is the
    /// settings slider, applied as CC7 just like `GUID_PerfMasterVolume`.
    /// `reverb` / `chorus` are the settings page's port-effect checkboxes.
    pub fn open(
        name: Option<&str>, mut events: Vec<MidiEvent>, master_volume: f32,
        reverb: bool, chorus: bool,
    ) -> Self {
        // Real VOS SMFs carry CC91 (reverb send) on their own timeline. If the
        // checkbox is off they would silently re-enable the effect, so force
        // that send to 0 instead of dropping the event and changing timing.
        for e in &mut events {
            if e.status & 0xf0 == 0xb0 {
                if e.data1 == 0x5b && !reverb { e.data2 = 0; }
                if e.data1 == 0x5d && !chorus { e.data2 = 0; }
            }
        }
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
        let mut player = Self {
            out, events, cursor: 0, silenced: false,
            master_volume: master_volume.clamp(0.0, 1.0), warning,
        };
        player.all_off();
        // After the reset: the init sequence is what leaves the port in GM
        // state and applies the master volume, like `0x43e350` + `0x43e664`.
        if let Some(o) = &player.out {
            o.init_port(player.master_volume, reverb, chorus);
        }
        player
    }

    /// Release the exclusive WinMM port before another `Play` opens the same
    /// device. `Out::drop` sends `midiOutReset` + `midiOutClose`, so the
    /// handle is gone by the time the new player calls `midiOutOpen`; without
    /// this, restarting a VOS song opens the new port while the old Play is
    /// still alive and WinMM returns MMSYSERR_ALLOCCATED.
    pub fn close(&mut self) {
        self.out = None;
        self.silenced = true;
    }

    /// VOS keysound: a playable-lane note-on / note-off triggered by a key
    /// press or release rather than by the chart clock. The accompaniment
    /// queue still runs through `advance`, so both share the same handle.
    pub fn key_message(&mut self, msg: u32) {
        if let Some(out) = &self.out {
            out.short(msg);
            self.silenced = false;
        }
    }

    /// Live master-volume change from the settings sliders.
    pub fn set_master_volume(&mut self, v: f32) {
        self.master_volume = v.clamp(0.0, 1.0);
        if let Some(out) = &self.out {
            out.set_master(self.master_volume);
        }
    }

    /// Send every accompaniment message up to `now_ms`. The clock is already
    /// scaled by the music gear, so events move in time without any
    /// pitch/sample-rate change.
    pub fn advance(&mut self, now_ms: f64) {
        let Some(out) = &self.out else { return };
        self.silenced = false;
        while self.cursor < self.events.len() && self.events[self.cursor].time_ms <= now_ms {
            out.short(self.events[self.cursor].message());
            self.cursor += 1;
        }
    }

    /// Stop / seek: kill the sounding notes once. Unlike an audio stream,
    /// a MIDI note that already started keeps sounding until its note-off,
    /// so repositioning the clock needs an explicit All Notes Off (`0x43e260`).
    /// No `midiOutReset` here: it would also drop the port's controller and
    /// program state set up by `init_port`, so seeking would change timbre.
    pub fn all_off(&mut self) {
        if self.silenced {
            return;
        }
        if let Some(out) = &self.out {
            for ch in 0..16u32 {
                out.short(0xb0 | ch | (0x7b << 8)); // Bn 7B 00, All Notes Off
            }
        }
        self.silenced = true;
    }

    /// Reposition the event cursor without replaying the messages before `t`.
    pub fn seek(&mut self, t: f64) {
        self.all_off();
        self.cursor = self.events.partition_point(|e| e.time_ms <= t);
    }
}
