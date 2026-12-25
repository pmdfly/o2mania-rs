//! VOS: four container generations (original, VOS1 rank, VOS022, VOS006),
//! the trailing SMF tempo map, and the chart-time-stamped MIDI event queue.
//! Fixtures come from `tools/make_vos_fixture.py`; expectations are
//! cross-checked by `tools/verify_vos.py`.

use o2mania_rs::chart::NoteKind;
use o2mania_rs::songdb::{scan, SongFormat, FORMAT_IMPLEMENTED, FORMAT_NAMES};
use o2mania_rs::vos::{ms_at_quarter, VosFile, VosFormat, CHANNEL_COUNT, GENRES, PLAY_CHANNEL, VOS_KEY_REF};
use std::path::PathBuf;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
/// `example.vos` channel-block start; first record's track byte.
const FIRST_TRACK: usize = 1121 + 22 + 8;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(FIXTURES).join(name)
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

fn assert_common(vos: &VosFile, chart: &o2mania_rs::chart::Chart,
                 events: &[o2mania_rs::midi::MidiEvent]) {
    assert_eq!(chart.artist, "Composer");
    assert_eq!(chart.base_bpm, 120.0);
    assert_eq!(chart.level, vos.level);
    assert_eq!(chart.title, vos.title);
    assert_eq!(vos.genre, GENRES[3]);
    assert_eq!(vos.division, 120);
    assert_eq!(chart.notes.len(), 3);
    assert!(chart.auto.is_empty(), "accompaniment comes from the MIDI port, not a bank");
    assert_eq!(chart.total_judgement_points, 4, "tap + hold(2) + tap");
    // 2 accompaniment note-on + 2 note-off + 4 program changes; the 3
    // playable notes are key-driven keysounds instead of clock events.
    assert_eq!(events.len(), 8, "2 note-on + 2 note-off + 4 program changes");
    assert_eq!(events.iter().filter(|e| e.status >> 4 == 0x9).count(), 2);
    assert_eq!(events.iter().filter(|e| e.status >> 4 == 0x8).count(), 2);
    assert_eq!(events.iter().filter(|e| e.status >> 4 == 0xc).count(), 4);
    assert!(events.iter().all(|e| e.message() >> 24 == 0), "short MIDI messages only");
    // The status nibble follows the file's track byte (0x90..0x9F): the
    // original fixture uses 0x90/0x91/0x92 while VOS022/VOS006 use
    // 0x91/0x92/0x93. Derive it from the parsed notes, as
    // tools/verify_vos.py does, so this helper covers all four generations.
    let ch: Vec<u32> = vos.notes.iter()
        .filter(|n| n.lane.is_some())
        .map(|n| (n.track & 0x0f) as u32)
        .collect();
    assert_eq!(ch.len(), 3);
    assert_eq!(chart.notes[0].sample_ref, VOS_KEY_REF | (0x90 | ch[0]) | (0x3c << 8) | (0x64 << 16));
    assert_eq!(chart.notes[1].sample_ref, VOS_KEY_REF | (0x90 | ch[1]) | (0x40 << 8) | (0x6e << 16));
    assert_eq!(chart.notes[2].sample_ref, VOS_KEY_REF | (0x90 | ch[2]) | (0x43 << 8) | (0x5a << 16));
    assert_eq!(chart.notes[0].lane, 0);
    assert_eq!(chart.notes[1].lane, 2);
    assert_eq!(chart.notes[2].lane, 6);
    assert!((chart.notes[0].volume - 100.0 / 127.0).abs() < 1e-6);
}

#[test]
fn original_header_channels_and_tempo_map() {
    let vos = VosFile::load(fixture("example.vos")).unwrap();
    assert_eq!(vos.format, VosFormat::Original);
    assert_eq!(vos.format.label(), "VOS (original)");
    assert_eq!(vos.title, "Test Song");
    assert_eq!(vos.artist, "Composer");
    assert_eq!(vos.noter, "Charter");
    assert_eq!(vos.genre, "Rock");
    assert_eq!(vos.level, 5, "level byte 4 + 1");
    assert_eq!(vos.declared_seconds, 8);
    assert_eq!(vos.midi_addr, 1560);
    assert_eq!(vos.tempos.len(), 1);
    assert_eq!(vos.tempos[0].bpm, 120.0);
    assert_eq!(vos.notes.len(), 5, "2 accompaniment + 3 playable notes");
    assert_eq!(CHANNEL_COUNT, 17);
    assert_eq!(PLAY_CHANNEL, 16);
    let play: Vec<_> = vos.notes.iter().filter(|n| n.channel == PLAY_CHANNEL).collect();
    assert_eq!(play.len(), 3);
    assert_eq!(play[0].lane(), Some(0));
    assert_eq!(play[1].lane(), Some(2));
    assert_eq!(play[2].lane(), Some(6));
    assert!(play[1].hold);
    assert!(!play[0].hold);
    assert_eq!(vos.notes.iter().find(|n| n.channel == 0).unwrap().lane(), None);

    let (chart, events) = vos.build(1.0, 1.0).unwrap();
    assert_eq!(chart.timings.len(), 1);
    assert!(close(chart.timings[0].time_ms, 1500.0));
    assert_eq!(chart.timing_pos, vec![0.0]);
    assert!(close(chart.max_hold_ms, 1000.0));
    assert!(close(chart.duration_ms, 10000.0), "declared 8s wins over notes");
    assert!(matches!(chart.notes[0].kind, NoteKind::Tap));
    match chart.notes[1].kind {
        NoteKind::Hold { end_ms } => assert!(close(end_ms, 3000.0)),
        _ => panic!("second playable note must be a hold"),
    }
    assert_eq!(events[0].status, 0xc0, "first channel gets its GM program");
    assert_eq!(events[0].data1, 40);
    assert!(close(events[0].time_ms, 1500.0));
    assert!(close(chart.notes[0].time_ms, 1500.0));
    assert!(close(chart.notes[2].time_ms, 3000.0));
    assert!((chart.notes[1].pan - (-6.5 / 7.5 * 0.4)).abs() < 1e-6);
    assert_common(&vos, &chart, &events);
    for (q, ms) in [(0.0, 1500.0), (1.0, 2000.0), (2.0, 2500.0), (8.0, 5500.0)] {
        assert!(close(ms_at_quarter(q, &vos.tempos), ms), "quarter {q}");
    }
}

#[test]
fn vos1_rank_header_is_accepted() {
    let vos = VosFile::load(fixture("example_rank.vos")).unwrap();
    assert_eq!(vos.format, VosFormat::Rank);
    assert_eq!(vos.format.label(), "VOS1 (rank)");
    // The rank marker only changes header bytes; the body stays original.
    assert_eq!(vos.level, 6, "level byte 5 + 1");
    assert_eq!(vos.midi_addr, 1560);
    assert_eq!(vos.notes.len(), 5);
    let (chart, events) = vos.build(1.0, 1.0).unwrap();
    assert!(close(chart.duration_ms, 10000.0));
    assert_common(&vos, &chart, &events);
}

#[test]
fn smf_tempo_changes_are_piecewise() {
    let vos = VosFile::load(fixture("example_tempo.vos")).unwrap();
    assert_eq!(vos.format, VosFormat::Original);
    assert_eq!(vos.tempos.len(), 2);
    assert!(close(vos.tempos[1].quarter, 1.0));
    assert_eq!(vos.tempos[1].bpm, 60.0);
    for (q, ms) in [(0.0, 1500.0), (1.0, 2000.0), (2.0, 3000.0), (4.0, 5000.0)] {
        assert!(close(ms_at_quarter(q, &vos.tempos), ms), "quarter {q}");
    }
    let (chart, events) = vos.build(1.0, 1.0).unwrap();
    assert_eq!(chart.timings.len(), 2);
    assert!(close(chart.timings[1].time_ms, 2000.0));
    assert_eq!(chart.timings[1].bpm, 60.0);
    assert!(close(chart.timing_pos[1], 0.25), "one quarter = 1/4 measure");
    assert!(close(chart.notes[2].time_ms, 4000.0));
    match chart.notes[1].kind {
        NoteKind::Hold { end_ms } => assert!(close(end_ms, 4000.0)),
        _ => panic!("hold expected"),
    }
    assert_common(&vos, &chart, &events);
}

#[test]
fn vos022_playing_information_assigns_lanes() {
    let vos = VosFile::load(fixture("example_vos022.vos")).unwrap();
    assert_eq!(vos.format, VosFormat::Vos022);
    assert_eq!(vos.format.label(), "VOS022");
    assert_eq!(vos.title, "Creator Song");
    assert_eq!(vos.level, 5, "difficulty divider byte 4 + 1");
    assert_eq!(vos.declared_seconds, 8, "RTIME in ms");
    assert_eq!(vos.midi_addr, 1299);
    assert_eq!(vos.notes.len(), 5);
    // Lanes come from the (track, tone) -> key segment, not from a key byte.
    let play: Vec<_> = vos.notes.iter().filter(|n| n.lane.is_some()).collect();
    assert_eq!(play.len(), 3);
    assert_eq!(play.iter().map(|n| n.lane.unwrap()).collect::<Vec<_>>(), vec![0, 2, 6]);
    assert!(play[1].hold, "long-note flag");
    assert!(!play[0].hold);
    assert_eq!(play[0].instrument, 0);
    assert_eq!(vos.notes.iter().find(|n| n.lane.is_none()).unwrap().instrument, 40);

    let (chart, events) = vos.build(1.0, 1.0).unwrap();
    assert_eq!(chart.timings.len(), 1);
    assert!(close(chart.duration_ms, 10000.0));
    assert!(close(chart.max_hold_ms, 1000.0));
    assert!(close(chart.notes[0].time_ms, 1500.0));
    assert!(close(chart.notes[2].time_ms, 3000.0));
    match chart.notes[1].kind {
        NoteKind::Hold { end_ms } => assert!(close(end_ms, 3000.0)),
        _ => panic!("hold expected"),
    }
    assert!((chart.notes[0].pan - (-6.5 / 7.5 * 0.4)).abs() < 1e-6);
    assert_common(&vos, &chart, &events);
}

#[test]
fn vos006_has_no_blank_and_keeps_tempo_changes() {
    let vos = VosFile::load(fixture("example_vos006.vos")).unwrap();
    assert_eq!(vos.format, VosFormat::Vos006);
    assert_eq!(vos.format.label(), "VOS006");
    assert_eq!(vos.title, "Creator Song");
    assert_eq!(vos.level, 5);
    assert_eq!(vos.midi_addr, 1295);
    assert_eq!(vos.tempos.len(), 2);
    assert_eq!(vos.tempos[1].bpm, 60.0);
    let (chart, events) = vos.build(1.0, 1.0).unwrap();
    assert_eq!(chart.timings.len(), 2);
    assert!(close(chart.timing_pos[1], 0.25));
    assert!(close(chart.notes[2].time_ms, 4000.0));
    match chart.notes[1].kind {
        NoteKind::Hold { end_ms } => assert!(close(end_ms, 4000.0)),
        _ => panic!("hold expected"),
    }
    assert_common(&vos, &chart, &events);
}

#[test]
fn scan_finds_every_generation_as_vos() {
    let dir = std::env::temp_dir().join(format!("o2mania_vos_scan_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let names = [
        "example.vos", "example_tempo.vos", "example_rank.vos",
        "example_vos022.vos", "example_vos006.vos",
    ];
    for n in names {
        std::fs::copy(fixture(n), dir.join(n)).unwrap();
    }
    // VOS Creator writes `.vow`; the library must accept that spelling too.
    std::fs::copy(fixture("example_vos022.vos"), dir.join("creator.vow")).unwrap();
    let songs = scan(&dir, "VOS", false);
    assert_eq!(songs.len(), names.len() + 1);
    assert_eq!(FORMAT_IMPLEMENTED, 5);
    assert_eq!(FORMAT_NAMES[3], "VOS");
    for s in &songs {
        assert_eq!(s.format, SongFormat::Vos);
        assert_eq!(s.format.index(), 3);
        assert!(s.format.is_single_chart());
        assert_eq!(s.genre_display, "Rock");
        assert_eq!(s.genre, "摇滚");
        assert_eq!(s.bpm, 120.0);
        assert_eq!(s.sections, [true, false, false]);
        assert!(s.group_key().is_none(), "one file is one song");
        assert!(s.djmax.is_none());
    }
    let mut by_name: std::collections::HashMap<String, _> = songs
        .into_iter()
        .map(|s| (s.display_filename().into_owned(), s))
        .collect();
    let orig = by_name.remove("example.vos").unwrap();
    assert_eq!(orig.title, "Test Song");
    assert_eq!(orig.artist, "Composer");
    assert_eq!(orig.noter, "Charter");
    assert_eq!(orig.levels, [5, 0, 0]);
    assert_eq!(orig.durations_s[0], 4);
    let rank = by_name.remove("example_rank.vos").unwrap();
    assert_eq!(rank.levels, [6, 0, 0]);
    let v22 = by_name.remove("example_vos022.vos").unwrap();
    assert_eq!(v22.title, "Creator Song");
    assert_eq!(v22.levels, [5, 0, 0]);
    let vow = by_name.remove("creator.vow").unwrap();
    assert_eq!(vow.format, SongFormat::Vos);
    assert_eq!(vow.title, "Creator Song");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Two real charts shipped in `VOS.zip`. They are the corpus that exposed the
/// `(slot << 4) | channel` key byte, the 10-entry original genre table, the
/// `0x80000000` percussion flag and the 900-sample ceiling.
const REAL: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/real_vos");

fn real(name: &str) -> PathBuf {
    PathBuf::from(REAL).join(name)
}

fn lane_counts(vos: &VosFile) -> [usize; 7] {
    let mut out = [0usize; 7];
    for n in &vos.notes {
        if let Some(l) = n.lane {
            out[l] += 1;
        }
    }
    out
}

#[test]
fn real_contra_is_fully_playable() {
    let vos = VosFile::load(real("Contra.vos")).unwrap();
    assert_eq!(vos.format, VosFormat::Original);
    assert_eq!(vos.title, "魂斗罗", "GBK metadata must win the encoding vote");
    assert_eq!(vos.artist, "Unknown");
    assert_eq!(vos.noter, "Vavay");
    assert_eq!(vos.genre, "Game & Anime", "original uses the 10-entry type table");
    assert_eq!(vos.level, 8);
    assert_eq!(vos.declared_seconds, 643);
    assert_eq!(vos.midi_addr, 375435);
    assert_eq!(vos.division, 480);
    assert_eq!(vos.tempos.len(), 14);
    assert_eq!(vos.notes.len(), 28765);
    assert_eq!(lane_counts(&vos), [613, 472, 194, 455, 543, 585, 172]);
    assert_eq!(vos.notes.iter().filter(|n| n.hold).count(), 0);

    let (chart, events) = vos.build(1.0, 1.0).unwrap();
    assert_eq!(chart.notes.len(), 3034);
    assert!(chart.auto.is_empty());
    // 95 = 89 controller + 6 program events from the trailing SMF. With SMF
    // programs present the inferred-instrument fallback is disabled.
    // 3034 playable notes are key-driven; only the 25731 accompaniment
    // notes contribute clock note-on / note-off events.
    assert_eq!(events.len(), 51557, "25731 note-on + 25731 note-off + 95 SMF events");
    assert_eq!(events.iter().filter(|e| e.status >> 4 == 0xc).count(), 6);
    assert_eq!(events.iter().filter(|e| e.status >> 4 == 0xb).count(), 89);
    assert_eq!(chart.total_judgement_points, 3034);
    assert_eq!(chart.timings.len(), 14);
    assert!(chart.duration_ms > 643_000.0 && chart.duration_ms < 650_000.0);
    assert!(chart.notes.last().unwrap().time_ms > 643_000.0);
    assert!(events.iter().all(|e| e.data1 <= 127 && e.data2 <= 127));
}

#[test]
fn real_salamander_holds_and_tempo_changes() {
    let vos = VosFile::load(real("salamander(沙罗曼蛇)super ver.vos")).unwrap();
    assert_eq!(vos.format, VosFormat::Original);
    assert_eq!(vos.title, "Salamander (沙罗曼蛇) Super.ver");
    assert_eq!(vos.artist, "konami");
    assert_eq!(vos.noter, "C.leaf & momoko");
    assert_eq!(vos.genre, "Game & Anime");
    assert_eq!(vos.level, 9);
    assert_eq!(vos.declared_seconds, 562);
    assert_eq!(vos.midi_addr, 323574);
    assert_eq!(vos.division, 480);
    assert_eq!(vos.tempos.len(), 10);
    assert_eq!(vos.notes.len(), 24771);
    assert_eq!(lane_counts(&vos), [729, 848, 839, 893, 909, 847, 730]);
    assert_eq!(vos.notes.iter().filter(|n| n.hold).count(), 1328);

    let (chart, events) = vos.build(1.0, 1.0).unwrap();
    assert_eq!(chart.notes.len(), 5795);
    assert!(chart.auto.is_empty());
    // 5795 playable notes are key-driven; 18976 accompaniment notes remain
    // on the clock alongside the 303 SMF events.
    assert_eq!(events.len(), 38255, "18976 note-on + 18976 note-off + 303 SMF events");
    assert_eq!(events.iter().filter(|e| e.status >> 4 == 0xc).count(), 42);
    assert_eq!(events.iter().filter(|e| e.status >> 4 == 0xb).count(), 261);
    // tap = 1, hold = head + tail = 2
    assert_eq!(chart.total_judgement_points, 5795 + 664);
    assert_eq!(chart.timings.len(), 10);
    assert!(chart.max_hold_ms > 1000.0);
    assert!(chart.duration_ms > 562_000.0 && chart.duration_ms < 570_000.0);
    assert!(chart.notes.last().unwrap().time_ms > 562_000.0);
}

#[test]
fn real_charts_scan_into_the_library() {
    let songs = scan(std::path::Path::new(REAL), "VOS", false);
    // `scan` deliberately also looks one directory up for XIP2 paks; the
    // synthetic `tests/fixtures/djmax_chart.pak` and `djmax_alt_chart.pak`
    // each contribute a pak-resident DJMAX chart. Only the two real `.vos`
    // files belong to this test (same filter as `tests/real_pt.rs`).
    let vos: Vec<_> = songs
        .iter()
        .filter(|s| s.format == SongFormat::Vos)
        .collect();
    assert_eq!(vos.len(), 2);
    let mut titles: Vec<String> = vos.iter().map(|s| s.title.clone()).collect();
    titles.sort();
    assert_eq!(titles, vec!["Salamander (沙罗曼蛇) Super.ver", "魂斗罗"]);
    for &s in &vos {
        assert_eq!(s.format, SongFormat::Vos);
        assert_eq!(s.genre_display, "Game & Anime");
        assert!((100.0..250.0).contains(&s.bpm), "first tempo of the chart");
        assert!(s.levels[0] >= 8);
        assert!(s.durations_s[0] >= 560);
    }
}

#[test]
fn damaged_files_are_rejected() {
    let good = std::fs::read(fixture("example.vos")).unwrap();
    let mut no_marker = good.clone();
    no_marker[0x08] = b'X';
    assert!(VosFile::from_bytes(&no_marker).is_err());

    let mut bad_addr = good.clone();
    bad_addr[0x18..0x1c].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(VosFile::from_bytes(&bad_addr).is_err());

    let mut bad_track = good.clone();
    assert_eq!(good[FIRST_TRACK], 0x90);
    bad_track[FIRST_TRACK] = 0x42;
    assert!(VosFile::from_bytes(&bad_track).is_err(), "channel block no longer aligns");

    let mut bad_magic = std::fs::read(fixture("example_vos022.vos")).unwrap();
    bad_magic[0x18..0x1e].copy_from_slice(b"VOS999");
    assert!(VosFile::from_bytes(&bad_magic).is_err());

    let mut bad_divider = std::fs::read(fixture("example_vos006.vos")).unwrap();
    let marker = bad_divider
        .windows(10)
        .position(|w| w == &b"Mixed Mode"[..])
        .expect("difficulty divider present");
    bad_divider[marker] = 0x42;
    assert!(VosFile::from_bytes(&bad_divider).is_err());

    assert!(VosFile::from_bytes(&good[..100]).is_err());
}

#[test]
fn volume_sliders_scale_the_two_note_groups() {
    // The original has one performance master volume; this port keeps the
    // playable / accompaniment split by scaling each group's velocity. The
    // playable group's velocity now lives in the key-driven note-on refs.
    let vos = VosFile::load(fixture("example.vos")).unwrap();
    let bg_ons = |events: &[o2mania_rs::midi::MidiEvent]| -> Vec<u8> {
        events.iter().filter(|e| e.status >> 4 == 0x9).map(|e| e.data2).collect()
    };
    let key_vels = |chart: &o2mania_rs::chart::Chart| -> Vec<u8> {
        chart.notes.iter().map(|n| ((n.sample_ref >> 16) & 0xff) as u8).collect()
    };
    let (full_chart, full) = vos.build(1.0, 1.0).unwrap();
    assert_eq!(bg_ons(&full), [80, 70]);
    assert_eq!(key_vels(&full_chart), [100, 110, 90]);
    let (half_key_chart, half_key) = vos.build(0.5, 1.0).unwrap();
    assert_eq!(bg_ons(&half_key), [80, 70]);
    assert_eq!(key_vels(&half_key_chart), [50, 55, 45], "key slider hits playable notes");
    let (half_bg_chart, half_bg) = vos.build(1.0, 0.5).unwrap();
    assert_eq!(bg_ons(&half_bg), [40, 35], "bg slider hits accompaniment");
    assert_eq!(key_vels(&half_bg_chart), [100, 110, 90]);
}
