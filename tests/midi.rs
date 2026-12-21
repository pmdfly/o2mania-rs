//! MIDI port setup and message ordering (headless core).

use o2mania_rs::midi::{MidiEvent, MidiPlayer};

fn ev(time_ms: f64, status: u8, data1: u8, data2: u8) -> MidiEvent {
    MidiEvent { time_ms, status, data1, data2 }
}

#[test]
fn port_setup_precedes_notes_at_the_same_tick() {
    // DirectMusic's loader applies SMF controller/program events before the
    // segment plays. `MidiPlayer::open` must keep that order for tick 0,
    // then note-off, then note-on, even when built in the opposite order.
    let events = vec![
        ev(1500.0, 0x90, 60, 100),
        ev(1500.0, 0xb0, 7, 100),
        ev(1500.0, 0xc0, 1, 0),
        ev(1500.0, 0x80, 60, 0),
    ];
    let player = MidiPlayer::open(None, events, 0.75, true, false);
    let statuses: Vec<u8> = player.events.iter().map(|e| e.status).collect();
    assert_eq!(statuses, [0xb0, 0xc0, 0x80, 0x90]);
}

#[test]
fn master_volume_and_seek_work_without_a_port() {
    // Non-Windows / no-game builds use the stub port: the queue and clock
    // logic still run, so volume changes and seeking must stay sound.
    let events = vec![
        ev(1500.0, 0x90, 60, 100),
        ev(1600.0, 0x80, 60, 0),
        ev(1700.0, 0x90, 62, 100),
    ];
    let mut player = MidiPlayer::open(Some("missing port"), events, 1.0, true, false);
    assert!(player.warning.is_some());
    player.set_master_volume(0.3);
    player.advance(1550.0);
    player.seek(1650.0);
    player.advance(1800.0);
    assert_eq!(player.events.len(), 3);
    assert_eq!(player.events[0].message() >> 24, 0, "short MIDI messages only");
}

#[test]
fn effect_checkboxes_gate_the_smf_sends() {
    // Real charts emit CC91 (reverb send) on their own timeline. Turning the
    // checkbox off must neutralise those messages, not just skip init_port.
    let events = vec![
        ev(1500.0, 0xb0, 0x5b, 64), // CC91 reverb send
        ev(1600.0, 0xb0, 0x5d, 80), // CC93 chorus send
        ev(1700.0, 0xb0, 0x07, 90), // CC7 volume, must survive
        ev(1800.0, 0x90, 60, 100),
    ];
    let on = MidiPlayer::open(None, events.clone(), 1.0, true, true);
    let sends: Vec<(u8, u8)> = on.events.iter()
        .filter(|e| e.status & 0xf0 == 0xb0)
        .map(|e| (e.data1, e.data2)).collect();
    assert_eq!(sends, [(0x5b, 64), (0x5d, 80), (0x07, 90)]);

    let off = MidiPlayer::open(None, events, 1.0, false, false);
    let sends: Vec<(u8, u8)> = off.events.iter()
        .filter(|e| e.status & 0xf0 == 0xb0)
        .map(|e| (e.data1, e.data2)).collect();
    assert_eq!(sends, [(0x5b, 0), (0x5d, 0), (0x07, 90)]);
}
