use o2mania_rs::bms::{base36, BmsFile};
use o2mania_rs::chart::{NoteKind, LEAD_IN_MS};
use o2mania_rs::ojn::Difficulty;
use std::path::PathBuf;

fn chart(text: &str) -> o2mania_rs::Chart {
    BmsFile::parse(text, PathBuf::new())
        .build_chart(Difficulty::Easy)
        .unwrap()
}

#[test]
fn base36_ids() {
    assert_eq!(base36("00"), Some(0));
    assert_eq!(base36("01"), Some(1));
    assert_eq!(base36("0Z"), Some(35));
    assert_eq!(base36("10"), Some(36));
    assert_eq!(base36("ZZ"), Some(1295));
    assert_eq!(base36("zz"), Some(1295));
    assert_eq!(base36(""), None);
    assert_eq!(base36("0!"), None);
}

#[test]
fn metadata_and_definitions() {
    let f = BmsFile::parse(
        "#TITLE Some Song\n#ARTIST Someone\n#GENRE Rock\n#BPM 140\n#PLAYLEVEL 7\n\
         #WAV01 kick.wav\n#WAV0Z snare.ogg\n#BPM01 180\n#STOP01 96\n#LNOBJ 0A",
        PathBuf::new(),
    );
    assert_eq!(f.title, "Some Song");
    assert_eq!(f.artist, "Someone");
    assert_eq!(f.genre, "Rock");
    assert_eq!(f.bpm, 140.0);
    assert_eq!(f.level, 7);
    assert_eq!(f.wavs.get(&1).unwrap(), "kick.wav");
    assert_eq!(f.wavs.get(&35).unwrap(), "snare.ogg");
    assert_eq!(f.bpm_defs.get(&1), Some(&180.0));
    assert_eq!(f.stop_defs.get(&1), Some(&96.0));
    assert_eq!(f.ln_obj, Some(10));
}

#[test]
fn notes_and_auto_channel_share_the_wav_ids() {
    // 120 BPM => 2000 ms per measure; four slots => 500 ms apart.
    let c = chart(
        "#BPM 120\n#00011:0100\n#00001:02\n#00031:03\n#00111:04",
    );
    assert_eq!(c.notes.len(), 2);
    assert_eq!(c.notes[0].lane, 1); // 1.2 scratch table: 16,11,12,13,14,15,18
    assert_eq!(c.notes[0].sample_ref, 1);
    assert!((c.notes[0].time_ms - LEAD_IN_MS).abs() < 1e-6);
    assert_eq!(c.notes[1].sample_ref, 4);
    assert!((c.notes[1].time_ms - (LEAD_IN_MS + 2000.0)).abs() < 1e-6);
    assert_eq!(c.auto.len(), 1);
    assert_eq!(c.auto[0].sample_ref, 2); // channel 01
    // 31..39 是 invisible notes：不进 auto、不进 notes、不计判定点，
    // 只在玩家按下对应轨时发声。
    assert_eq!(c.invisible.len(), 1);
    assert_eq!(c.invisible[0].sample_ref, 3);
    assert_eq!(c.invisible[0].lane, 1); // 31 -> visible 11 -> lane 1
    assert_eq!(c.total_judgement_points, 2);
}

#[test]
fn measure_length_and_position() {
    // 4 slots at 120 BPM: positions 0, .25, .5, .75 => 0, 500, 1000, 1500 ms.
    let c = chart("#BPM 120\n#00011:01020304");
    assert_eq!(c.notes.len(), 4);
    for (i, n) in c.notes.iter().enumerate() {
        assert!((n.time_ms - (LEAD_IN_MS + i as f64 * 500.0)).abs() < 1e-6);
    }
    // A 0.5-length measure 1 puts its first note 1000 ms after measure 0.
    let c = chart("#BPM 120\n#00102:0.5\n#00111:01");
    assert!((c.notes[0].time_ms - (LEAD_IN_MS + 2000.0)).abs() < 1e-6);
    let c2 = chart("#BPM 120\n#00102:0.5\n#00211:01");
    assert!((c2.notes[0].time_ms - (LEAD_IN_MS + 3000.0)).abs() < 1e-6);
}

#[test]
fn bpm_change_and_timing_points() {
    let c = chart("#BPM 120\n#BPM01 240\n#00011:01\n#00008:01\n#00011:02");
    assert_eq!(c.timings.len(), 2);
    assert_eq!(c.timings[1].bpm, 240.0);
    // Both objects are at position 0; the tempo point applies to the second.
    assert_eq!(c.notes.len(), 2);
    assert_eq!(c.base_bpm, 120.0);
    // At 240 BPM one second is four beats, i.e. exactly one measure.
    assert!((c.measure_at(LEAD_IN_MS + 1000.0) - 1.0).abs() < 1e-9);
}

#[test]
fn hex_bpm_channel() {
    // 03 通道是十六进制 BPM（FF = 255）。还得带一个可演奏音符，否则
    // build_chart 按约定报「没有可演奏的音符」（见 empty_chart_is_an_error）。
    let c = chart("#BPM 120\n#00003:FF\n#00011:01");
    assert_eq!(c.timings.last().unwrap().bpm, 255.0);
}

#[test]
fn stop_inserts_time_without_moving_the_measure_cursor() {
    // #STOP01 96 = 96/192 = half a measure = 1000 ms at 120 BPM.
    let plain = chart("#BPM 120\n#STOP01 96\n#00011:0100\n#00009:0000\n#00011:0002");
    let stopped = chart("#BPM 120\n#STOP01 96\n#00011:0100\n#00009:0001\n#00011:0002");
    assert_eq!(plain.notes.len(), 2);
    assert_eq!(stopped.notes.len(), 2);
    assert!((plain.notes[0].time_ms - stopped.notes[0].time_ms).abs() < 1e-6);
    assert!((stopped.notes[1].time_ms - plain.notes[1].time_ms - 1000.0).abs() < 1e-6);
}

#[test]
fn lnobj_builds_a_hold() {
    let c = chart("#BPM 120\n#LNOBJ 0A\n#00011:010A");
    assert_eq!(c.notes.len(), 1);
    assert_eq!(c.notes[0].sample_ref, 1);
    match c.notes[0].kind {
        NoteKind::Hold { end_ms } => assert!((end_ms - (LEAD_IN_MS + 1000.0)).abs() < 1e-6),
        _ => panic!("expected a hold"),
    }
    assert_eq!(c.total_judgement_points, 2);
    assert!((c.max_hold_ms - 1000.0).abs() < 1e-6);
}

#[test]
fn paired_ln_channel_builds_a_hold() {
    let c = chart("#BPM 120\n#00051:0100\n#00151:0200");
    assert_eq!(c.notes.len(), 1);
    assert_eq!(c.notes[0].lane, 1); // 51 -> visible 11 -> lane 1 in the 1.2 table
    match c.notes[0].kind {
        NoteKind::Hold { end_ms } => assert!((end_ms - (LEAD_IN_MS + 2000.0)).abs() < 1e-6),
        _ => panic!("expected a hold"),
    }
}

#[test]
fn unfinished_pending_notes_stay_taps() {
    let c = chart("#BPM 120\n#00011:0102");
    assert_eq!(c.notes.len(), 2);
    assert!(c.notes.iter().all(|n| matches!(n.kind, NoteKind::Tap)));
    assert_eq!(c.total_judgement_points, 2);
}

#[test]
fn random_branch_is_deterministic() {
    let text = "#RANDOM 3\n#IF 1\n#00011:01\n#ENDIF\n#IF 2\n#00011:02\n#ENDIF";
    let a = chart(text);
    let b = chart(text);
    assert_eq!(a.notes.len(), 1);
    assert_eq!(a.notes[0].sample_ref, 1);
    assert_eq!(a.notes[0].time_ms, b.notes[0].time_ms);
}

#[test]
fn shift_jis_text_is_decoded() {
    // "曲名" in Shift_JIS is 8B C8 96 BC (8B C9 would be "極名");
    // load() is the byte-level entry that picks a decoder.
    let mut bytes = b"#TITLE ".to_vec();
    bytes.extend_from_slice(&[0x8B, 0xC8, 0x96, 0xBC]);
    bytes.extend_from_slice(b"\n#BPM 120\n#00011:01");
    let path = std::env::temp_dir().join(format!("o2mania_bms_sjis_{}.bms", std::process::id()));
    std::fs::write(&path, &bytes).unwrap();
    let f = BmsFile::load(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(f.title, "曲名");
    assert_eq!(f.events.len(), 1);
}

#[test]
fn load_resolves_wav_paths_relative_to_the_chart() {
    let dir = std::env::temp_dir().join(format!("o2mania_bms_dir_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // One declared with an extension, one without (BMS charts do both).
    std::fs::write(dir.join("kick.wav"), b"RIFFdummy").unwrap();
    std::fs::write(dir.join("snare.ogg"), b"OggSdummy").unwrap();
    let path = dir.join("test.bms");
    std::fs::write(
        &path,
        "#TITLE Path Test\n#BPM 120\n#WAV01 kick\n#WAV02 snare.ogg\n#00011:0102",
    )
    .unwrap();

    let f = BmsFile::load(&path).unwrap();
    let bank = f.sample_bank();
    let c = f.build_chart(Difficulty::Easy).unwrap();
    assert_eq!(bank.samples.len(), 2);
    assert_eq!(bank.samples[&1].data, b"RIFFdummy".to_vec());
    assert_eq!(bank.samples[&2].data, b"OggSdummy".to_vec());
    assert_eq!(c.notes.len(), 2);
    assert_eq!(c.notes[0].sample_ref, 1);
    assert_eq!(c.notes[1].sample_ref, 2);
    assert!(bank.warnings.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn gbk_title_is_not_read_as_japanese_mojibake() {
    // Chinese BMS charts are often saved as GBK; the old "first decoder without
    // unmappable bytes" always picked SHIFT_JIS and produced Japanese kanji.
    let mut bytes = b"#TITLE ".to_vec();
    bytes.extend_from_slice(&[0xB6, 0xAB, 0xB7, 0xBD, 0xD6, 0xAE, 0xD6, 0xE9]);
    bytes.extend_from_slice(b"\n#BPM 120\n#00011:01");
    let path = std::env::temp_dir().join(format!("o2mania_bms_gbk_{}.bms", std::process::id()));
    std::fs::write(&path, &bytes).unwrap();
    let f = BmsFile::load(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(f.title, "东方之珠");
    assert_eq!(f.events.len(), 1);
}

#[test]
fn utf8_latin_title_is_not_read_as_mojibake() {
    let path = std::env::temp_dir().join(format!("o2mania_bms_latin_{}.bms", std::process::id()));
    std::fs::write(&path, "#TITLE Café\n#BPM 120\n#00011:01").unwrap();
    let f = BmsFile::load(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(f.title, "Café");
}

#[test]
fn gbk_bytes_that_look_like_utf8_are_not_short_circuited() {
    // GBK "唯一" is valid UTF-8 for "Ψһ"; the short-circuit must not take it.
    let mut bytes = b"#TITLE ".to_vec();
    bytes.extend_from_slice(&[0xCE, 0xA8, 0xD2, 0xBB]);
    bytes.extend_from_slice(b"\n#BPM 120\n#00011:01");
    let path = std::env::temp_dir().join(format!("o2mania_bms_fakeutf8_{}.bms", std::process::id()));
    std::fs::write(&path, &bytes).unwrap();
    let f = BmsFile::load(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(f.title, "唯一");
}

#[test]
fn utf8_bom_title_is_decoded() {
    let mut bytes = b"\xEF\xBB\xBF#TITLE ".to_vec();
    bytes.extend_from_slice("歌曲名称".as_bytes());
    bytes.extend_from_slice(b"\n#BPM 120\n#00011:01");
    let path = std::env::temp_dir().join(format!("o2mania_bms_bom_{}.bms", std::process::id()));
    std::fs::write(&path, &bytes).unwrap();
    let f = BmsFile::load(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(f.title, "歌曲名称");
    assert_eq!(f.events.len(), 1);
}

#[test]
fn sample_bank_finds_common_keysound_formats() {
    // Modern BMS charts ship keysounds as mp3 / m4a / flac / ogg, often
    // declaring .wav (or no extension) for the actual file.
    let dir = std::env::temp_dir().join(format!("o2mania_bms_formats_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (name, data) in [
        ("a.mp3", b"ID3dummy".as_slice()),
        ("b.m4a", b"ftypdummy".as_slice()),
        ("c.flac", b"fLaCdummy".as_slice()),
        ("d.OGG", b"OggSdummy".as_slice()),
        ("e.wav", b"RIFFdummy".as_slice()),
    ] {
        std::fs::write(dir.join(name), data).unwrap();
    }
    let f = BmsFile::parse(
        "#BPM 120\n#WAV01 a\n#WAV02 b.wav\n#WAV03 c.mp3\n#WAV04 d\n#WAV05 e\n\
         #00011:0102030405",
        dir.clone(),
    );
    let bank = f.sample_bank();
    assert!(bank.warnings.is_empty(), "{:?}", bank.warnings);
    assert_eq!(bank.samples.len(), 5);
    assert_eq!(bank.samples[&1].data, b"ID3dummy".to_vec());
    assert_eq!(bank.samples[&2].data, b"ftypdummy".to_vec());
    assert_eq!(bank.samples[&3].data, b"fLaCdummy".to_vec());
    assert_eq!(bank.samples[&4].data, b"OggSdummy".to_vec());
    assert_eq!(bank.samples[&5].data, b"RIFFdummy".to_vec());
    let c = f.build_chart(Difficulty::Easy).unwrap();
    assert_eq!(c.notes.len(), 5);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stagefile_falls_back_to_folder_covers() {
    let dir = std::env::temp_dir().join(format!("o2mania_bms_cover_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("Mdrd_[B].bms");
    std::fs::write(&path, "#TITLE Madrid\n#BPM 120\n#00011:01").unwrap();

    // Nothing to fall back to yet.
    let f = BmsFile::load_fixed(&path).unwrap();
    assert_eq!(f.chart_stem, "Mdrd_[B]");
    assert!(f.stagefile_path().is_none());

    // Third convention: named after the chart file.
    std::fs::write(dir.join("Mdrd_[B].jpg"), b"jpg").unwrap();
    assert_eq!(f.stagefile_path().unwrap(), dir.join("Mdrd_[B].jpg"));

    // cover.jpg outranks the chart-name convention.
    std::fs::write(dir.join("cover.jpg"), b"cover").unwrap();
    assert_eq!(f.stagefile_path().unwrap(), dir.join("cover.jpg"));

    // 封面.jpg outranks both.
    std::fs::write(dir.join("封面.jpg"), b"fengmian").unwrap();
    assert_eq!(f.stagefile_path().unwrap(), dir.join("封面.jpg"));

    // A declared #STAGEFILE wins over the folder conventions, and the
    // extension-replacement behaviour is unchanged.
    let p2 = dir.join("declared.bms");
    std::fs::write(&p2, "#BPM 120\n#STAGEFILE stage\n#00011:01").unwrap();
    std::fs::write(dir.join("stage.png"), b"png").unwrap();
    assert_eq!(BmsFile::load_fixed(&p2).unwrap().stagefile_path().unwrap(), dir.join("stage.png"));

    // A declared-but-missing file still falls through to the conventions.
    let p3 = dir.join("missing.bms");
    std::fs::write(&p3, "#BPM 120\n#STAGEFILE nowhere.png\n#00011:01").unwrap();
    assert_eq!(BmsFile::load_fixed(&p3).unwrap().stagefile_path().unwrap(), dir.join("封面.jpg"));

    // Video-looking files must not swallow the cover lookup.
    let dir2 = std::env::temp_dir().join(format!("o2mania_bms_cover2_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir2);
    std::fs::create_dir_all(&dir2).unwrap();
    std::fs::write(dir2.join("封面.mpg"), b"vid").unwrap();
    std::fs::write(dir2.join("cover.jpg"), b"cover").unwrap();
    let p4 = dir2.join("x.bms");
    std::fs::write(&p4, "#BPM 120\n#00011:01").unwrap();
    assert_eq!(BmsFile::load_fixed(&p4).unwrap().stagefile_path().unwrap(), dir2.join("cover.jpg"));

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

#[test]
fn sample_bank_reports_missing_files_without_panicking() {
    let f = BmsFile::parse("#WAV01 missing_file_xyz.wav", PathBuf::from("/nonexistent"));
    let bank = f.sample_bank();
    assert!(bank.samples.is_empty());
    assert_eq!(bank.warnings.len(), 1);
    assert!(bank.bgm_ref.is_none());
}

#[test]
fn empty_chart_is_an_error() {
    let f = BmsFile::parse("#TITLE Empty", PathBuf::new());
    assert!(f.build_chart(Difficulty::Easy).is_err());
}

#[test]
fn chart_refs_match_wav_ids_and_duration_is_estimated() {
    let f = BmsFile::parse(
        "#BPM 120\n#WAV01 a.wav\n#WAV0Z b.ogg\n#00011:010Z\n#00001:0Z",
        PathBuf::new(),
    );
    assert_eq!(f.estimate_duration_s(), 2);
    let c = f.build_chart(Difficulty::Easy).unwrap();
    assert_eq!(c.notes.len(), 2);
    assert_eq!(c.notes[0].sample_ref, 1);
    assert_eq!(c.notes[1].sample_ref, 35);
    assert_eq!(c.auto[0].sample_ref, 35);
    // The bank is keyed by the same ids the chart triggers.
    let mut ids: Vec<u32> = f.wavs.keys().map(|&k| k as u32).collect();
    ids.sort_unstable();
    assert_eq!(ids, vec![1, 35]);
}

#[test]
fn default_bpm_is_bm98s_130() {
    let f = BmsFile::parse("#00011:01", PathBuf::new());
    assert_eq!(f.bpm, 130.0);
}

#[test]
fn switch_block_selects_one_case_with_skip() {
    let text = "#BPM 120\n#SWITCH 3\n#CASE 1\n#00011:01\n#SKIP\n\
                #CASE 2\n#00011:02\n#SKIP\n#DEF\n#00011:03\n#ENDSW";
    let c = chart(text);
    assert_eq!(c.notes.len(), 1);
    assert_eq!(c.notes[0].sample_ref, 1);
}

#[test]
fn switch_case_falls_through_without_skip() {
    let text = "#BPM 120\n#SWITCH 2\n#CASE 1\n#00011:01\n#CASE 2\n#00011:02\n#ENDSW";
    let c = chart(text);
    assert_eq!(c.notes.len(), 2);
    assert_eq!(c.notes[0].sample_ref, 1);
    assert_eq!(c.notes[1].sample_ref, 2);
}

#[test]
fn setswitch_forces_a_branch() {
    let text = "#BPM 120\n#SETSWITCH 2\n#CASE 1\n#00011:01\n#SKIP\n\
                #CASE 2\n#00011:02\n#SKIP\n#ENDSW";
    let c = chart(text);
    assert_eq!(c.notes.len(), 1);
    assert_eq!(c.notes[0].sample_ref, 2);
}

#[test]
fn random_branch_can_be_seeded() {
    let text = "#BPM 120\n#RANDOM 2\n#IF 1\n#00011:01\n#ENDIF\n\
                #IF 2\n#00011:02\n#ENDIF\n#ENDRANDOM";
    let mut seen = std::collections::HashSet::new();
    for seed in 0..64u64 {
        let f = BmsFile::parse_random(text, PathBuf::new(), seed);
        seen.insert(f.build_chart(Difficulty::Easy).unwrap().notes[0].sample_ref);
    }
    assert_eq!(seen.len(), 2);
    // parse() / load_fixed() stay deterministic on branch 1.
    assert_eq!(chart(text).notes[0].sample_ref, 1);
}

#[test]
fn nested_random_and_switch_blocks() {
    let text = "#BPM 120\n#RANDOM 2\n#IF 1\n#SWITCH 2\n#CASE 1\n#00011:01\n\
                #SKIP\n#CASE 2\n#00011:02\n#SKIP\n#ENDSW\n#ENDIF\n\
                #IF 2\n#00011:03\n#ENDIF";
    let c = chart(text);
    assert_eq!(c.notes.len(), 1);
    assert_eq!(c.notes[0].sample_ref, 1);
}

#[test]
fn scroll_and_speed_channels_produce_visual_events() {
    let f = BmsFile::parse(
        "#BPM 120\n#SCROLL01 2.0\n#SPEED01 0.5\n\
         #000SC:01\n#001SP:01\n#00011:01\n#00111:02",
        PathBuf::new(),
    );
    assert_eq!(f.scroll_defs.get(&1), Some(&2.0));
    assert_eq!(f.speed_defs.get(&1), Some(&0.5));
    let c = f.build_chart(Difficulty::Easy).unwrap();
    // SC and SP live on independent tracks; neither overrides the other.
    assert_eq!(c.scroll_events.len(), 1);
    assert_eq!(c.scroll_events[0].factor, 2.0);
    assert_eq!(c.spacing_events.len(), 1);
    assert_eq!(c.spacing_events[0].factor, 0.5);
    // At 1500 ms only SC is active (2.0); SP starts at 3500 ms.
    assert_eq!(c.scroll_at(LEAD_IN_MS), 2.0);
    assert_eq!(c.spacing_at(LEAD_IN_MS), 1.0);
    assert_eq!(c.scroll_at(LEAD_IN_MS + 2000.0), 2.0);
    assert_eq!(c.spacing_at(LEAD_IN_MS + 2000.0), 0.5);
    // First measure: 1.0 chart measure * 2.0 = 2.0 visual measures.
    assert!((c.visual_delta(LEAD_IN_MS, LEAD_IN_MS + 2000.0) - 2.0).abs() < 1e-9);
    // Second measure: both factors active, 2.0 * 0.5 = 1.0.
    assert!((c.visual_delta(LEAD_IN_MS + 2000.0, LEAD_IN_MS + 4000.0) - 1.0).abs() < 1e-9);
    // Visual distance is scaled, the judgement timeline is not.
    assert!(c.visual_delta(LEAD_IN_MS, LEAD_IN_MS + 2000.0)
        > c.chart_delta(LEAD_IN_MS, LEAD_IN_MS + 2000.0));
}

#[test]
fn scroll_and_speed_are_not_overridden_by_each_other() {
    // Interleaved SC and SP events: the last event overall must not clobber
    // the other factor, and same-track events still override earlier ones.
    let f = BmsFile::parse(
        "#BPM 120\n#SCROLL01 2.0\n#SCROLL02 4.0\n#SPEED01 3.0\n\
         #000SC:01\n#001SP:01\n#002SC:02\n\
         #00011:01\n#00111:02\n#00211:03",
        PathBuf::new(),
    );
    let c = f.build_chart(Difficulty::Easy).unwrap();
    assert_eq!(c.scroll_events.len(), 2);
    assert_eq!(c.spacing_events.len(), 1);
    let t = |m: f64| LEAD_IN_MS + m * 2000.0;
    // 0..1: SC 2.0; 1..2: SC 2.0 * SP 3.0; 2..3: SC 4.0 * SP 3.0.
    assert!((c.visual_delta(t(0.0), t(1.0)) - 2.0).abs() < 1e-9);
    assert!((c.visual_delta(t(1.0), t(2.0)) - 6.0).abs() < 1e-9);
    assert!((c.visual_delta(t(2.0), t(3.0)) - 12.0).abs() < 1e-9);
    // Reversed direction stays monotone in magnitude.
    assert!((c.visual_delta(t(3.0), t(0.0)) + 20.0).abs() < 1e-9);
}

#[test]
fn lntype2_chains_consecutive_objects_into_a_hold() {
    // MGQ (#LNTYPE 2) applies to the 51..59 long-note channels, not 11..19.
    let f = BmsFile::parse("#BPM 120\n#LNTYPE 2\n#00051:01020304", PathBuf::new());
    assert_eq!(f.ln_type, 2);
    let c = f.build_chart(Difficulty::Easy).unwrap();
    assert_eq!(c.notes.len(), 1);
    assert_eq!(c.notes[0].lane, 1); // 51 -> internal 3 -> lane 1
    match c.notes[0].kind {
        NoteKind::Hold { end_ms } => {
            assert!((c.notes[0].time_ms - LEAD_IN_MS).abs() < 1e-6);
            assert!((end_ms - (LEAD_IN_MS + 1500.0)).abs() < 1e-6);
        }
        _ => panic!("expected an MGQ hold"),
    }
    // A gap splits the run into a tap and a new run.
    let c2 = chart("#BPM 120\n#LNTYPE 2\n#00051:01000203");
    assert_eq!(c2.notes.len(), 2);
    // Ordinary notes stay individual taps under #LNTYPE 2.
    let c3 = chart("#BPM 120\n#LNTYPE 2\n#00011:01020304");
    assert_eq!(c3.notes.len(), 4);
    assert!(c3.notes.iter().all(|n| matches!(n.kind, NoteKind::Tap)));
}

#[test]
fn hex_bpm_channel_is_an_object_stream() {
    // #xxx03 is a 2-char hex BPM object stream, evenly spaced like 11.
    // 3C=60 at 0, 00 = rest, 28=40 at 1/2, 78=120 at 3/4.
    let c = chart("#BPM 120\n#00003:3C002878\n#00011:01");
    assert_eq!(c.timings.len(), 4);
    assert_eq!(c.timings[1].bpm, 60.0);
    assert_eq!(c.timings[2].bpm, 40.0);
    assert_eq!(c.timings[3].bpm, 120.0);
    // 120 -> 60 BPM makes the first half-measure 2000 ms.
    assert!((c.timings[2].time_ms - (LEAD_IN_MS + 2000.0)).abs() < 1e-6);
    // 60 -> 40 BPM makes the next quarter-measure 1500 ms.
    assert!((c.timings[3].time_ms - (LEAD_IN_MS + 3500.0)).abs() < 1e-6);
    // A long multi-value line must not be dropped as one literal token.
    let c2 = chart("#BPM 120\n#00003:3C280000000000000000000000000000\n#00011:01");
    assert_eq!(c2.timings.len(), 3);
    assert_eq!(c2.timings[1].bpm, 60.0);
    assert_eq!(c2.timings[2].bpm, 40.0);
}

#[test]
fn ordinary_and_long_note_states_are_independent() {
    // 11 and 51 both map to lane 1 in the compatible layout; a shared
    // pending slot let an ordinary tap close/reopen the 51 hold.
    let c = chart("#BPM 120\n#LNTYPE 1\n#00051:01\n#00011:02\n#00151:03\n#00111:04");
    assert_eq!(c.notes.len(), 3);
    let holds: Vec<_> = c.notes.iter().filter(|n| matches!(n.kind, NoteKind::Hold { .. })).collect();
    assert_eq!(holds.len(), 1);
    assert_eq!(holds[0].lane, 1);
    assert_eq!(holds[0].sample_ref, 1);
    let refs: Vec<u32> = c.notes.iter().filter(|n| matches!(n.kind, NoteKind::Tap)).map(|n| n.sample_ref).collect();
    assert_eq!(refs, vec![2, 4]);
}

#[test]
fn long_note_slots_are_per_channel() {
    // 57 and 58 both map to internal channel 8 (lane 6), so the nine
    // channel slots must not be collapsed into the seven playable lanes.
    let c = chart("#BPM 120\n#00057:01\n#00058:02\n#00157:03\n#00158:04");
    let holds: Vec<_> = c.notes.iter().filter(|n| matches!(n.kind, NoteKind::Hold { .. })).collect();
    assert_eq!(holds.len(), 2);
    assert!(holds.iter().all(|n| n.lane == 6));
    assert_eq!(holds[0].sample_ref, 1);
    assert_eq!(holds[1].sample_ref, 2);
}

#[test]
fn long_note_channels_follow_the_visible_lane_table() {
    let f = BmsFile::parse(
        "#BPM 120\n#LNTYPE 1\n#00058:0100\n#00158:0200\n#00011:03",
        PathBuf::new(),
    );
    let c = f.build_chart(Difficulty::Easy).unwrap();
    // 58 -> visible 18 -> lane 6 in the 1.2 scratch table, so the pair is a
    // hold; the ordinary 11 note is a separate tap on lane 1.
    assert_eq!(c.notes.len(), 2);
    let hold = c.notes.iter().find(|n| n.lane == 6).unwrap();
    assert_eq!(hold.sample_ref, 1);
    assert!(matches!(hold.kind, NoteKind::Hold { .. }));
    let tap = c.notes.iter().find(|n| n.lane == 1).unwrap();
    assert_eq!(tap.sample_ref, 3);
    assert!(f.events.iter().any(|e| e.channel == 58));
}

#[test]
fn iidx_like_channels_when_19_appears() {
    // Channel 19 switches to the IIDX-like 7-key table. Use distinct measures
    // so the notes are unambiguously ordered by time.
    let f = BmsFile::parse(
        "#BPM 120\n#00011:01\n#00112:02\n#00213:03\n#00314:04\n\
         #00415:05\n#00518:06\n#00619:07\n#00716:08\n#00817:09",
        PathBuf::new(),
    );
    let c = f.build_chart(Difficulty::Easy).unwrap();
    // 16 (scratch) 被重映射降级为自动音；17 与 18 在原版同落内部通道 8，
    // 因此重映射后都到 lane 5，19 落 lane 6。
    assert_eq!(c.notes.len(), 8);
    let lanes: Vec<usize> = c.notes.iter().map(|n| n.lane).collect();
    assert_eq!(&lanes[..7], &[0, 1, 2, 3, 4, 5, 6]);
    assert_eq!(lanes[7], 5);
    assert!(c.auto.iter().any(|a| a.sample_ref == 8));
}

#[test]
fn scratch_layout_when_19_is_absent() {
    let f = BmsFile::parse(
        "#BPM 120\n#00016:01\n#00111:02\n#00212:03\n#00313:04\n\
         #00414:05\n#00515:06\n#00618:07",
        PathBuf::new(),
    );
    let c = f.build_chart(Difficulty::Easy).unwrap();
    // No channel 19 anywhere: scratch (16) takes lane 0, then 11..15, 18.
    assert_eq!(c.notes.len(), 7);
    let lanes: Vec<usize> = c.notes.iter().map(|n| n.lane).collect();
    assert_eq!(lanes, vec![0, 1, 2, 3, 4, 5, 6]);
    let refs: Vec<u32> = c.notes.iter().map(|n| n.sample_ref).collect();
    assert_eq!(refs, vec![1, 2, 3, 4, 5, 6, 7]);
}

#[test]
fn long_note_channels_use_iidx_table_with_19() {
    let f = BmsFile::parse(
        "#BPM 120\n#00059:0200\n#00159:0300\n#00256:0400\n#00356:0500\n#00419:01",
        PathBuf::new(),
    );
    let c = f.build_chart(Difficulty::Easy).unwrap();
    // 59 -> visible 19 -> 内部 9 -> 8 -> lane 6；56 -> 内部 2 -> 18
    // （scratch 长键降级为自动音），不进可击打轨。
    let holds: Vec<_> = c.notes.iter().filter(|n| matches!(n.kind, NoteKind::Hold { .. })).collect();
    assert_eq!(holds.len(), 1);
    assert_eq!(holds[0].lane, 6);
    assert_eq!(holds[0].sample_ref, 2);
}

#[test]
fn bga_and_opacity_channels_build_a_timeline() {
    let f = BmsFile::parse(
        "#BPM 120\n#BMP01 bg.bmp\n#STAGEFILE stage.png\n#VIDEOFILE movie.mpg\n\
         #00004:01\n#0000B:80\n#00107:01\n#00011:01",
        PathBuf::new(),
    );
    assert_eq!(f.stagefile.as_deref(), Some("stage.png"));
    assert_eq!(f.video.as_deref(), Some("movie.mpg"));
    assert!(f.bmps.contains_key(&1));
    let (_, tl) = f.build(Difficulty::Easy).unwrap();
    assert_eq!(tl.video, None); // movie.mpg is only declared, not on disk
    assert!(tl.bmp_videos.is_empty());
    assert_eq!(tl.events.len(), 3);
    assert_eq!(tl.events[0].bmp, 1);
    assert_eq!(tl.events[0].layer.index(), 0);
    assert!(tl.events[1].opacity.unwrap() > 0.49 && tl.events[1].opacity.unwrap() < 0.51);
    assert_eq!(tl.events[2].layer.index(), 2);
}

#[test]
fn bmp_video_definition_resolves() {
    // `#BMPxx` may declare a video instead of an image; LR2 / beatoraja
    // packs place that id on channel 04 exactly like an image.
    let dir = std::env::temp_dir().join(format!("o2mania_bms_bmpvideo_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["_bga.mpg", "cover.jpg", "other.mp4", "declared.avi"] {
        std::fs::write(dir.join(name), b"dummy").unwrap();
    }
    // build() requires at least one playable note, so every fixture that
    // calls it carries a #00011 event (channel 11 is not a BGA channel and
    // therefore does not change the timeline assertions below).
    let f = BmsFile::parse("#BPM 120\n#BMP01 _bga.mpg\n#00004:01\n#00011:01", dir.clone());
    assert_eq!(f.video_path(), Some(dir.join("_bga.mpg")));
    let (_, tl) = f.build(Difficulty::Easy).unwrap();
    assert_eq!(tl.video, None);
    assert_eq!(tl.bmp_videos.get(&1), Some(&dir.join("_bga.mpg")));

    // Angolmois INTERNALS: "There may be multiple video files loaded and
    // played". Every `#BMPxx` video is resolved by id, not just the best one,
    // so 04/06/07/0A events can switch between them and overlay them.
    let multi = BmsFile::parse(
        "#BPM 120\n#BMP01 _bga.mpg\n#BMP02 declared.avi\n#BMP03 cover.jpg\n\
         #00004:01\n#00107:02\n#0020A:03\n#00011:01",
        dir.clone(),
    );
    assert_eq!(multi.video_path(), Some(dir.join("_bga.mpg")));
    let (_, mtl) = multi.build(Difficulty::Easy).unwrap();
    assert_eq!(mtl.bmp_videos.len(), 2);
    assert_eq!(mtl.bmp_videos.get(&1), Some(&dir.join("_bga.mpg")));
    assert_eq!(mtl.bmp_videos.get(&2), Some(&dir.join("declared.avi")));
    assert!(!mtl.bmp_videos.contains_key(&3));
    assert_eq!(mtl.events.len(), 3);

    // Same stem, another video extension.
    let alt = BmsFile::parse("#BPM 120\n#BMP01 _bga.wmv\n#00004:01", dir.clone());
    assert_eq!(alt.video_path(), Some(dir.join("_bga.mpg")));

    // An image declaration is not a video, and no folder glob picks another
    // name's video file.
    let img = BmsFile::parse("#BPM 120\n#BMP01 cover.jpg\n#00004:01", dir.clone());
    assert_eq!(img.video_path(), None);
    let bare = BmsFile::parse("#BPM 120\n#00004:01", dir.clone());
    assert_eq!(bare.video_path(), None);

    // `#VIDEOFILE` wins; when it is missing the `#BMPxx` video is the fallback.
    let both = BmsFile::parse(
        "#BPM 120\n#BMP01 _bga.mpg\n#VIDEOFILE declared.avi\n#00004:01\n#00011:01",
        dir.clone(),
    );
    assert_eq!(both.video_path(), Some(dir.join("declared.avi")));
    let (_, btl) = both.build(Difficulty::Easy).unwrap();
    assert_eq!(btl.video, Some(dir.join("declared.avi")));
    assert_eq!(btl.bmp_videos.get(&1), Some(&dir.join("_bga.mpg")));
    let fallback = BmsFile::parse(
        "#BPM 120\n#BMP01 _bga.mpg\n#VIDEOFILE gone.wmv\n#00004:01",
        dir.clone(),
    );
    assert_eq!(fallback.video_path(), Some(dir.join("_bga.mpg")));
}

#[test]
fn degree_and_header_extensions_are_parsed() {
    let f = BmsFile::parse(
        "#PLAYLEVEL 0\n#DEGREE 12\n#RANK 2\n#TOTAL 200\n#VOLWAV 100\n\
         #DIFFICULTY 3\n#PLAYER 1\n#MIDIFILE bgm.mid\n#BANNER b.png",
        PathBuf::new(),
    );
    assert_eq!(f.level, 0);
    assert_eq!(f.degree, Some(12));
    assert_eq!(f.banner.as_deref(), Some("b.png"));
}

#[test]
fn fixed_load_always_takes_random_1_and_case_1() {
    let text = "#BPM 120\n#RANDOM 3\n#IF 1\n#00011:01\n#ENDIF\n\
                #IF 2\n#00011:02\n#ENDIF\n#ENDRANDOM\n\
                #SWITCH 3\n#CASE 1\n#00111:03\n#SKIP\n\
                #CASE 2\n#00111:04\n#SKIP\n#ENDSW";
    let f = BmsFile::parse(text, PathBuf::new());
    let c = f.build_chart(Difficulty::Easy).unwrap();
    assert_eq!(c.notes.len(), 2);
    assert_eq!(c.notes[0].sample_ref, 1);
    assert_eq!(c.notes[1].sample_ref, 3);
    // Seeded loads may take a different random branch / switch case.
    let mut seen = std::collections::HashSet::new();
    for seed in 0..64u64 {
        let f = BmsFile::parse_random(text, PathBuf::new(), seed);
        // 有的 seed 命中谱面没写内容的分支，build_chart 会报错；这里只关心
        // 能成谱的分支组合是否随种子变化。
        if let Ok(c) = f.build_chart(Difficulty::Easy) {
            seen.insert(c.notes.iter().map(|n| n.sample_ref).collect::<Vec<_>>());
        }
    }
    assert!(seen.len() > 1);
}

#[test]
fn invisible_notes_follow_the_spec() {
    // 31-39 与 11-19 一一对应（减 20）：不显示、不判定、不计判定点，
    // 也不落到自动音轨上（不按就不响）。
    let c = chart(
        "#BPM 120\n#00011:01\n#00131:02\n#00232:03\n#00333:04\n\
         #00434:05\n#00535:06\n#00636:07\n#00737:08\n#00838:09\n#00939:0A",
    );
    assert_eq!(c.notes.len(), 1); // 只有 11 是可见音符
    assert_eq!(c.total_judgement_points, 1);
    assert!(c.auto.is_empty());
    // 兼容布局：31..35 -> lane 1..5，36 -> lane 0，37/38 -> lane 6，
    // 39 无对应按键轨（内部通道 9 是自动音），按规范忽略。
    assert_eq!(c.invisible.len(), 8);
    let lanes: Vec<usize> = c.invisible.iter().map(|n| n.lane).collect();
    assert_eq!(lanes, vec![1, 2, 3, 4, 5, 0, 6, 6]);
    let refs: Vec<u32> = c.invisible.iter().map(|n| n.sample_ref).collect();
    assert_eq!(refs, vec![2, 3, 4, 5, 6, 7, 8, 9]);
    // 隐藏音也参与歌曲时长，末尾的 39 被忽略后最后一个是 38。
    assert!(c.duration_ms > LEAD_IN_MS + 8.0 * 2000.0);
}

#[test]
fn invisible_notes_use_iidx_lanes_when_19_appears() {
    let c = chart("#BPM 120\n#00019:01\n#00131:02\n#00239:03\n#00336:04");
    // 31 -> lane 0，39 -> lane 6；36 在 IIDX-like 下降级为自动音，忽略。
    assert_eq!(c.invisible.len(), 2);
    assert_eq!(c.invisible[0].lane, 0);
    assert_eq!(c.invisible[1].lane, 6);
    assert!(c.auto.is_empty()); // 36 的隐藏音不按就不响
}

#[test]
fn channel_17_and_18_share_a_lane_like_the_original() {
    // 原版 0x450820：17 与 18 都映射到内部通道 8，即同一条轨。
    let c = chart("#BPM 120\n#00017:01\n#00118:02");
    assert_eq!(c.notes.len(), 2);
    assert!(c.notes.iter().all(|n| n.lane == 6));
}

#[test]
fn channel_19_is_not_dropped_and_selects_iidx_layout() {
    // 19 自身置位 flags[9] 触发重映射，内部 9 → 8 → lane 6；
    // 兼容布局里那个「内部 9 走 BGSnd」的分支需要未还原的 songinfo
    // 条件挡住重映射才会出现，本项目不模拟该条件，故 19 不再被静默丢弃。
    let c = chart("#BPM 120\n#00011:01\n#00119:02");
    assert_eq!(c.notes.len(), 2);
    assert_eq!(c.notes[0].lane, 0); // 11 重映射后到 lane 0
    assert_eq!(c.notes[1].lane, 6); // 19 重映射后到 lane 6
    assert!(c.auto.is_empty());
}

#[test]
fn channel_59_alone_selects_iidx_layout() {
    // 原版重映射开关是 flags[9]，19 或 59 产出音符都会置位；
    // 只看 19 会把「只有 59」的谱面落在兼容布局并丢掉 59。
    let c = chart("#BPM 120\n#00011:01\n#00159:0200\n#00259:0300");
    let lanes: Vec<usize> = c.notes.iter().map(|n| n.lane).collect();
    // 11 -> 内部 3 -> 2 -> lane 0；59 对 -> 内部 9 -> 8 -> lane 6。
    assert_eq!(lanes, vec![0, 6]);
    assert!(c.auto.is_empty());
}

#[test]
fn iidx_layout_downgrades_scratch_to_auto() {
    // 0x45706a：内部 2（通道 16）在重映射后变 18，即自动音组。
    let c = chart("#BPM 120\n#00019:01\n#00116:02");
    assert_eq!(c.notes.len(), 1);
    assert_eq!(c.notes[0].lane, 6); // 19
    assert!(c.auto.iter().any(|a| a.sample_ref == 2));
}
