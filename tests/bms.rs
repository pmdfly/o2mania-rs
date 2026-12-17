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
    assert_eq!(c.notes[0].lane, 0);
    assert_eq!(c.notes[0].sample_ref, 1);
    assert!((c.notes[0].time_ms - LEAD_IN_MS).abs() < 1e-6);
    assert_eq!(c.notes[1].sample_ref, 4);
    assert!((c.notes[1].time_ms - (LEAD_IN_MS + 2000.0)).abs() < 1e-6);
    assert_eq!(c.auto.len(), 2);
    assert_eq!(c.auto[0].sample_ref, 2); // channel 01
    assert_eq!(c.auto[1].sample_ref, 3); // channel 31..39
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
    assert_eq!(c.notes[0].lane, 0);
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
    assert_eq!(c.scroll_events.len(), 2);
    assert_eq!(c.scroll_events[0].factor, 2.0);
    assert_eq!(c.scroll_events[1].factor, 0.5);
    // Visual distance is scaled, the judgement timeline is not.
    assert!(c.visual_delta(LEAD_IN_MS, LEAD_IN_MS + 2000.0)
        > c.chart_delta(LEAD_IN_MS, LEAD_IN_MS + 2000.0));
}

#[test]
fn lntype2_chains_consecutive_objects_into_a_hold() {
    let f = BmsFile::parse("#BPM 120\n#LNTYPE 2\n#00011:01020304", PathBuf::new());
    assert_eq!(f.ln_type, 2);
    let c = f.build_chart(Difficulty::Easy).unwrap();
    assert_eq!(c.notes.len(), 1);
    match c.notes[0].kind {
        NoteKind::Hold { end_ms } => {
            assert!((c.notes[0].time_ms - LEAD_IN_MS).abs() < 1e-6);
            assert!((end_ms - (LEAD_IN_MS + 1500.0)).abs() < 1e-6);
        }
        _ => panic!("expected an MGQ hold"),
    }
    // A gap splits the run into a tap and a new run.
    let c2 = chart("#BPM 120\n#LNTYPE 2\n#00011:01000203");
    assert_eq!(c2.notes.len(), 2);
}

#[test]
fn long_note_channels_cover_nine_slots() {
    let f = BmsFile::parse(
        "#BPM 120\n#LNTYPE 1\n#00058:0100\n#00158:0200\n#00011:03",
        PathBuf::new(),
    );
    let c = f.build_chart(Difficulty::Easy).unwrap();
    // Channel 58 maps to lane 7, which a 7-lane layout drops; the normal
    // lane note is still playable.
    assert_eq!(c.notes.len(), 1);
    assert_eq!(c.notes[0].sample_ref, 3);
    assert!(f.events.iter().any(|e| e.channel == 58));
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
    assert_eq!(tl.events.len(), 3);
    assert_eq!(tl.events[0].bmp, 1);
    assert_eq!(tl.events[0].layer.index(), 0);
    assert!(tl.events[1].opacity.unwrap() > 0.49 && tl.events[1].opacity.unwrap() < 0.51);
    assert_eq!(tl.events[2].layer.index(), 2);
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
