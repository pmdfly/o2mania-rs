//! DJMAX Online `.pt` / `di.dat` regression tests, in the headless core.
//!
//! The synthetic PTFF byte layout mirrors the original: 0x18-byte `PTFF`
//! header, 0x42-byte OGG records, `EZTR` + 0x4e-byte section headers, and
//! 0x0b-byte events at 192 ticks per measure.

use o2mania_rs::chart::NoteKind;
use o2mania_rs::djmax::{
    diff_index, parse_stem, snd_dirs, DjmaxDb, PtFile,
    EVENT_SIZE, OGG_RECORD, SECTION_HEADER,
};
use o2mania_rs::filter::{song_matches, SelectFilter};
use o2mania_rs::songdb::{scan, SongFormat, FORMAT_IMPLEMENTED, FORMAT_NAMES};
use std::path::{Path, PathBuf};

/// Synthetic XIP2 pak whose single entry is `Song\TestTag\SND\a.ogg`, so
/// `find_pak_resources` can pair it with `TestTag_7hd.pt`.
const RESOURCES: &[u8] = include_bytes!("fixtures/testtag_resources.pak");

fn ogg_record(id: u8, name: &str) -> Vec<u8> {
    let mut v = vec![0u8; OGG_RECORD];
    v[0] = id;
    v[2..2 + name.len().min(64)].copy_from_slice(&name.as_bytes()[..name.len().min(64)]);
    v
}

fn bpm_event(pos: u16, bpm: f32) -> Vec<u8> {
    let mut v = vec![0u8; EVENT_SIZE];
    v[0..2].copy_from_slice(&pos.to_le_bytes());
    v[4] = 3;
    v[5..9].copy_from_slice(&bpm.to_le_bytes());
    v
}

fn note_event(pos: u16, id: u8, vol: u8, pan: u8, length: u16) -> Vec<u8> {
    let mut v = vec![0u8; EVENT_SIZE];
    v[0..2].copy_from_slice(&pos.to_le_bytes());
    v[4] = 1;
    v[5] = id;
    v[6] = vol;
    v[7] = pan;
    v[9..11].copy_from_slice(&length.to_le_bytes());
    v
}

fn section(name: &str, events: &[Vec<u8>]) -> Vec<u8> {
    let mut v = vec![0u8; SECTION_HEADER];
    v[..4].copy_from_slice(b"EZTR");
    v[6..6 + name.len().min(72)].copy_from_slice(&name.as_bytes()[..name.len().min(72)]);
    for e in events {
        v.extend_from_slice(e);
    }
    v
}

fn make_pt(oggs: &[(u8, &str)], bpms: &[(u16, f32)], tracks: &[Vec<Vec<u8>>]) -> Vec<u8> {
    let mut d = vec![0u8; 0x18];
    d[..4].copy_from_slice(b"PTFF");
    d[0x16..0x18].copy_from_slice(&(oggs.len() as u16).to_le_bytes());
    for &(id, name) in oggs {
        d.extend_from_slice(&ogg_record(id, name));
    }
    let bpm_events: Vec<Vec<u8>> = bpms.iter().map(|&(p, b)| bpm_event(p, b)).collect();
    d.extend_from_slice(&section("BPM", &bpm_events));
    for (i, events) in tracks.iter().enumerate() {
        d.extend_from_slice(&section(&format!("Track{i}"), events));
    }
    d
}

fn sample_pt() -> Vec<u8> {
    // 11 tracks: 0 is the BGM/auto track, 1 another auto track, 2..6 and
    // 9..10 are the playable lanes in PTfluffy's 7K mapping.
    let mut tracks: Vec<Vec<Vec<u8>>> = (0..11).map(|_| Vec::new()).collect();
    tracks[0].push(note_event(0, 3, 0x7f, 0x7f, 0));
    tracks[1].push(note_event(96, 4, 0x7f, 0x7f, 0));
    tracks[2].push(note_event(96, 1, 0x20, 0x7f, 0));
    tracks[5].push(note_event(192, 2, 0x7f, 0x7f, 192));
    tracks[10].push(note_event(384, 5, 0x7f, 0x7f, 0));
    make_pt(&[(1, "a.ogg"), (2, "b.ogg"), (3, "bgm.ogg")], &[(0, 150.0), (192, 100.0)], &tracks)
}

fn temp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("o2mania_djmax_{}_{}", std::process::id(), name));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn ptff_header_and_sections() {
    let d = sample_pt();
    assert_eq!(&d[..4], b"PTFF");
    assert_eq!(u16::from_le_bytes([d[0x16], d[0x17]]), 3);

    let p = PtFile::from_bytes(&d).unwrap();
    assert_eq!(p.oggs, vec![
        (1, "a.ogg".to_string()),
        (2, "b.ogg".to_string()),
        (3, "bgm.ogg".to_string()),
    ]);
    assert_eq!(p.bpm_changes, vec![(0, 150.0), (192, 100.0)]);
    assert_eq!(p.tracks.len(), 11);
    assert_eq!(p.tracks[2].name, "Track2");
    assert_eq!(p.tracks[2].notes.len(), 1);
    assert_eq!(p.tracks[2].notes[0].id, 1);
    assert_eq!(p.tracks[2].notes[0].vol, 0x20);
    assert_eq!(p.tracks[5].notes[0].length, 192);
    assert_eq!(p.tick_end(), 384);

    assert!(PtFile::from_bytes(b"NOPE").is_err());
    assert!(PtFile::from_bytes(&d[..0x20]).is_err());
}

#[test]
fn pt_time_integrates_bpm_changes() {
    let p = PtFile::from_bytes(&sample_pt()).unwrap();
    assert_eq!(p.initial_bpm(), 150.0);
    assert!((p.time_at(0) - 1500.0).abs() < 1e-6);
    assert!((p.time_at(96) - 2300.0).abs() < 1e-6); // 96 * 1250 / 150
    assert!((p.time_at(192) - 3100.0).abs() < 1e-6);
    assert!((p.time_at(384) - 5500.0).abs() < 1e-6); // +192 * 1250 / 100
}

#[test]
fn pt_build_chart_maps_lanes_and_holds() {
    let p = PtFile::from_bytes(&sample_pt()).unwrap();
    let c = p.build_chart(7, "hd", 8, "Song", "Artist", 108).unwrap();
    assert_eq!(c.notes.len(), 3, "three playable notes");
    assert_eq!(c.auto.len(), 2, "tracks 0 and 1 are BGM/auto");
    assert_eq!(c.base_bpm, 150.0);
    assert_eq!(c.level, 8);
    assert_eq!(c.timings.len(), 2);
    assert!((c.timings[1].time_ms - 3100.0).abs() < 1e-6);
    // The chart's own measure coordinate must agree with the tick division.
    assert!((c.measure_at(c.timings[1].time_ms) - 1.0).abs() < 1e-9);

    let tap = c.notes.iter().find(|n| n.sample_ref == 1).unwrap();
    assert_eq!(tap.lane, 1, "7K track 2 -> lane 1");
    assert!(matches!(tap.kind, NoteKind::Tap));
    assert!((tap.volume - 32.0 / 63.0).abs() < 1e-6);
    assert_eq!(tap.pan, 0.0);

    let hold = c.notes.iter().find(|n| n.sample_ref == 2).unwrap();
    assert_eq!(hold.lane, 4);
    match hold.kind {
        NoteKind::Hold { end_ms } => assert!((end_ms - 5500.0).abs() < 1e-6),
        _ => panic!("length 192 must be a hold"),
    }
    assert_eq!(c.total_judgement_points, 4); // 2 taps + hold head/tail
    assert!(c.duration_ms > 5500.0);

    assert_eq!(PtFile::lane_of(9, 7), Some(0));
    assert_eq!(PtFile::lane_of(10, 7), Some(6));
    assert_eq!(PtFile::lane_of(2, 5), Some(1), "5K 从中间五轨的第 1 轨开始");
    assert_eq!(PtFile::lane_of(6, 5), Some(5));
    assert_eq!(PtFile::lane_of(9, 5), None);
    assert_eq!(PtFile::lane_of(0, 7), None);

    // 5K only exposes tracks 2..6 as playable (centre lanes 1..5); track 10
    // and all other tracks become autoplay.
    let c5 = p.build_chart(5, "nm", 3, "Song", "Artist", 0).unwrap();
    assert_eq!(c5.notes.len(), 2);
    assert_eq!(c5.auto.len(), 3);
    assert_eq!(c5.notes.iter().find(|n| n.sample_ref == 1).unwrap().lane, 1);
}

#[test]
fn pt_sample_bank_reads_unpacked_snd_tree() {
    let dir = temp_dir("bank");
    let snd = dir.join("Song").join("TestTagSND");
    std::fs::create_dir_all(&snd).unwrap();
    std::fs::write(snd.join("a.ogg"), b"OggSdemo").unwrap();

    let dirs = snd_dirs(&dir, "TestTag");
    assert!(dirs.iter().any(|p| p == &snd));
    let p = PtFile::from_bytes(&sample_pt()).unwrap();
    let bank = p.sample_bank(&dirs);
    assert_eq!(bank.len(), 1);
    assert_eq!(bank.get(1).unwrap().data, b"OggSdemo");
    assert_eq!(bank.get(1).unwrap().path.as_deref(), Some(snd.join("a.ogg").as_path()));
    assert_eq!(bank.warnings.len(), 2);
    assert_eq!(p.bgm_key(), "a.ogg|b.ogg|bgm.ogg");

    std::fs::remove_dir_all(dir).unwrap();
}

/// The first real `di.dat` row: `♪_바람에게_부탁해` in EUC-KR.
const DI_ROW_TITLE: &[u8] = b"\xa2\xdc\x5f\xb9\xd9\xb6\xf7\xbf\xa1\xb0\xd4\x5f\xba\xce\xc5\xb9\xc7\xd8";

fn di_bytes() -> Vec<u8> {
    let mut line = Vec::new();
    line.extend_from_slice(b"1,");
    line.extend_from_slice(DI_ROW_TITLE);
    line.extend_from_slice(b",_,Original,R&B_Fantasy,hr,150,Forte_Escape,Forte_Escape,Forte_Escape,Tako_Ashin,Miya,108,TestTag,ORG,own,Pentavision,onair,_,2_3_6_7_99,1_1_1_3_99,2_6_99_8_99,1_6_99_3_99,0");
    let mut all = b"ID_,Title,Subtitle,Version,Genre,Genre2,BPM,Composer,Writer,Arranger,Artist,Singer,PlayTime,Tag,VersionTag,OwnBG,License,Status,Remark,DiscLevel_EZ_NM_HD_MX_SC,UserLevel_EZ_NM_HD_MX_SC,DiscLevel_EZ_NM_HD_MX_SC,UserLevel_EZ_NM_HD_MX_SC,Premium\n".to_vec();
    all.extend_from_slice(&line);
    all.push(b'\n');
    all
}

#[test]
fn di_dat_decodes_metadata_and_levels() {
    let db = DjmaxDb::parse(&di_bytes());
    let m = db.get("testtag").expect("tag is matched case-insensitively");
    assert_eq!(m.title_display(), "♪ 바람에게 부탁해");
    assert_eq!(m.composer, "Forte_Escape");
    assert_eq!(m.genre, "R&B_Fantasy");
    assert_eq!(m.bpm, 150.0);
    assert_eq!(m.play_time_s, 108);
    assert!(m.own_bg);
    assert_eq!(m.levels_5, [2, 3, 6, 7, 0]);
    assert_eq!(m.levels_7, [2, 6, 0, 8, 0]);
    assert_eq!(m.level(7, "nm"), 6);
    assert_eq!(m.level(7, "hd"), 0, "99 means no such pattern");
    assert_eq!(m.level(5, "mx"), 7);
    assert_eq!(diff_index("sc"), 4);
    assert!(db.get("missing").is_none());
}

#[test]
fn di_dat_utf8_and_euckr_parse_the_same() {
    let euc = di_bytes();
    // Replace the EUC-KR title with its UTF-8 form, as in the repaired
    // `assets/di.csv` shipped with this project.
    let utf8_title = "♪_바람에게_부탁해".as_bytes();
    let pos = euc.windows(DI_ROW_TITLE.len()).position(|w| w == DI_ROW_TITLE).unwrap();
    let mut uni = Vec::new();
    uni.extend_from_slice(&euc[..pos]);
    uni.extend_from_slice(utf8_title);
    uni.extend_from_slice(&euc[pos + DI_ROW_TITLE.len()..]);
    assert!(std::str::from_utf8(&uni).is_ok());
    let a = DjmaxDb::parse(&euc);
    let b = DjmaxDb::parse(&uni);
    assert_eq!(a.get("testtag").unwrap().title, b.get("testtag").unwrap().title);
    assert_eq!(b.get("testtag").unwrap().title_display(), "♪ 바람에게 부탁해");
    // BOM-prefixed Unicode files are accepted too.
    let mut bom = vec![0xef, 0xbb, 0xbf];
    bom.extend_from_slice(&uni);
    assert_eq!(DjmaxDb::parse(&bom).get("testtag").unwrap().composer, "Forte_Escape");
}

#[test]
fn pt_stem_forms() {
    assert_eq!(parse_stem("TestTag_7hd"), o2mania_rs::djmax::PtStem {
        tag: "TestTag".into(), key: 7, difficulty: "hd".into(),
    });
    assert_eq!(parse_stem("damascus_hd_5").key, 5);
    assert_eq!(parse_stem("damascus_hd_5").difficulty, "hd");
    assert_eq!(parse_stem("elasticstar_remix_5mx").tag, "elasticstar_remix");
    assert_eq!(parse_stem("elasticstar_remix_5mx").difficulty, "mx");
    assert_eq!(parse_stem("unknown").key, 7);
    assert_eq!(parse_stem("unknown").difficulty, "hd");
}

#[test]
fn scan_adds_djmax_entry_and_filter() {
    let dir = temp_dir("scan");
    std::fs::write(dir.join("di.dat"), di_bytes()).unwrap();
    std::fs::write(dir.join("TestTag_7hd.pt"), sample_pt()).unwrap();
    // Charts and keysounds ship together: without a .pak carrying this
    // tag's resources, the stray .pt is hidden from the song list.
    std::fs::write(dir.join("testtag_resources.pak"), RESOURCES).unwrap();
    let snd = dir.join("Song").join("TestTagSND");
    std::fs::create_dir_all(&snd).unwrap();
    std::fs::write(snd.join("a.ogg"), b"OggSdemo").unwrap();

    let songs = scan(&dir, "DJMAX", false);
    assert_eq!(songs.len(), 1);
    let s = &songs[0];
    assert_eq!(s.format, SongFormat::Djmax);
    assert_eq!(s.format.index(), 2);
    assert_eq!(FORMAT_NAMES[2], "DJMAX");
    assert_eq!(FORMAT_IMPLEMENTED, 5);
    assert_eq!(FORMAT_NAMES[4], "歌曲");
    assert_eq!(s.title, "♪ 바람에게 부탁해");
    assert_eq!(s.artist, "Forte_Escape");
    assert_eq!(s.genre_display, "R&B_Fantasy");
    assert_eq!(s.genre, "灵魂/R&B");
    assert_eq!(s.bpm, 150.0);
    assert_eq!(s.levels, [0, 0, 0]); // 7K HD is 99 in di.dat
    assert_eq!(s.durations_s, [108, 0, 0]);
    assert!(s.format.is_single_chart());
    let dj = s.djmax.as_ref().unwrap();
    assert_eq!(dj.tag, "TestTag");
    assert_eq!(dj.key, 7);
    assert_eq!(dj.difficulty, "hd");
    assert!(dj.snd_dirs.iter().any(|p| p == &snd));

    let mut f = SelectFilter::default();
    f.formats[2] = true;
    assert!(song_matches(s, &f, ""));
    f.formats[2] = false;
    f.formats[0] = true;
    assert!(!song_matches(s, &f, ""));
    f.clear();
    assert!(song_matches(s, &f, "바람"));

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn stray_pt_without_pak_is_hidden() {
    let dir = temp_dir("nodb");
    std::fs::write(dir.join("MyTag_5nm.pt"), sample_pt()).unwrap();
    assert!(scan(&dir, "DJMAX", false).is_empty(), "no .pak -> no playable keysounds");

    // Tag-matched pak restores the chart, still without a di.dat row.
    std::fs::write(dir.join("testtag_resources.pak"), RESOURCES).unwrap();
    std::fs::write(dir.join("TestTag_5nm.pt"), sample_pt()).unwrap();
    let songs = scan(&dir, "DJMAX", false);
    assert_eq!(songs.len(), 1, "only the pak-backed chart appears");
    assert_eq!(songs[0].title, "TestTag");
    assert_eq!(songs[0].levels, [0, 0, 0]);
    assert_eq!(songs[0].bpm, 150.0, "falls back to the .pt BPM track");
    assert_eq!(songs[0].djmax.as_ref().unwrap().key, 5);
    assert!(songs[0].durations_s[0] > 0);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn eyecatch_resolution() {
    let dir = temp_dir("eye");
    let eye = dir.join("Song").join("TestTag").join("Eyecatch");
    let mini = dir.join("Song").join("TestTag").join("MiniEyecatch");
    std::fs::create_dir_all(&eye).unwrap();
    std::fs::create_dir_all(&mini).unwrap();
    std::fs::write(eye.join("TestTag_ORG_HD.jpg"), b"not really a jpeg").unwrap();
    std::fs::write(mini.join("TestTag_ORG_HD.jpg"), b"not really a jpeg either").unwrap();
    assert_eq!(
        o2mania_rs::djmax::eyecatch_path(&dir, "TestTag", false).as_deref(),
        Some(eye.join("TestTag_ORG_HD.jpg").as_path())
    );
    assert_eq!(
        o2mania_rs::djmax::eyecatch_path(&dir, "TestTag", true).as_deref(),
        Some(mini.join("TestTag_ORG_HD.jpg").as_path())
    );
    assert!(o2mania_rs::djmax::eyecatch_path(Path::new("/does/not/exist"), "X", false).is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn real_stem_names() {
    for (stem, key, diff) in [
        ("ai_5k", 5u8, "hd"),
        ("ai_5kMX", 5, "mx"),
        ("ai_7k", 7, "hd"),
        ("ai_7kMX", 7, "mx"),
    ] {
        let s = parse_stem(stem);
        assert_eq!(s.tag, "ai", "{stem}");
        assert_eq!(s.key, key, "{stem}");
        assert_eq!(s.difficulty, diff, "{stem}");
    }
}

/// One row of the client's 29-column GBK `Song/DiscStock.csv`, with the
/// billing / version / user-level / reference-speed fields intact so the
/// parser has to locate columns by header name and drop what it cannot use.
fn discstock_bytes() -> Vec<u8> {
    let mut v = b"ID_,Title,Subtitle,Version,Genre,Genre2,BPM,Composer,Writer,Arranger,Artist,Singer,PlayTime,Tag,VersionTag,OwnBG,MVFee,License,Status,Remark,DiscLevel_EZ_NM_HD_MX_SC,UserLevel_EZ_NM_HD_MX_SC,DiscLevel_EZ_NM_HD_MX_SC,UserLevel_EZ_NM_HD_MX_SC,PlayFeeSingle,PlayFeeMultiple,Premium,RefSpeed_5K,RefSpeed_7K\n".to_vec();
    v.extend_from_slice(b"2,A_");
    v.extend_from_slice(&[0xa3, 0xae]); // GBK fullwidth full stop in A_．I
    v.extend_from_slice(b"I,_,Original,Techno,te,138,Forte_Escape,none,Forte_Escape,Kinys,none,146,AI,ORG,own,0,Pentavision,onair,_,3_7_11_11_14,1_7_11_15_3,3_7_11_11_18,1_7_11_15_3,0_0_0_50_50,0_0_0_50_50,0,3.5_3.5_3.5_3.5_3.5,4_4_4_4_4\n");
    v
}

#[test]
fn discstock_csv_layout_matches_the_trimmed_table() {
    let db = DjmaxDb::parse(&discstock_bytes());
    let m = db.get("ai").expect("tag AI");
    assert_eq!(m.title_display(), "A ．I");
    assert_eq!(m.composer, "Forte_Escape");
    assert_eq!(m.genre, "Techno");
    assert_eq!(m.artist, "Kinys");
    assert_eq!(m.bpm, 138.0);
    assert_eq!(m.play_time_s, 146);
    assert!(m.own_bg);
    assert_eq!(m.levels_5, [3, 7, 11, 11, 14]);
    assert_eq!(m.levels_7, [3, 7, 11, 11, 18]);

    // The shipped `assets/di.csv` is this table with unused columns removed
    // and transcoded to UTF-8; both layouts must produce the same metadata.
    let shipped = DjmaxDb::parse(include_bytes!("../assets/di.csv"));
    let s = shipped.get("ai").unwrap();
    assert_eq!(s.title_display(), m.title_display());
    assert_eq!(s.levels_5, m.levels_5);
    assert_eq!(s.levels_7, m.levels_7);
    assert_eq!(s.composer, m.composer);
    assert_eq!(s.genre, m.genre);
    assert_eq!(s.bpm, m.bpm);
    assert_eq!(s.play_time_s, m.play_time_s);
    assert_eq!(s.own_bg, m.own_bg);
    assert_eq!(shipped.by_tag.len(), 278);
}

#[test]
fn load_near_prefers_discstock_csv() {
    let dir = temp_dir("discstock");
    std::fs::write(dir.join("DiscStock.csv"), discstock_bytes()).unwrap();
    std::fs::write(dir.join("di.dat"), di_bytes()).unwrap();
    let db = DjmaxDb::load_near(&dir);
    assert!(db.get("ai").is_some(), "DiscStock.csv wins over di.dat");
    assert!(db.get("testtag").is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn embedded_song_table_supplies_djmax_metadata() {
    // A portable exe moved away from its `assets/` folder still has the
    // embedded table as the base for artist / genre / level / BPM.
    let db = o2mania_rs::djmax::DjmaxDb::load_near_with(
        Path::new("/does/not/exist/o2mania-rs-embedded-table"),
        &[],
    );
    assert_eq!(db.by_tag.len(), 278);
    let ai = db.get("AI").expect("AI row in the embedded table");
    assert_eq!(ai.composer, "Forte_Escape");
    assert_eq!(ai.genre, "Techno");
    assert_eq!(ai.level(7, "hd"), 11);
    assert_eq!(ai.bpm, 138.0);
}

#[test]
fn djmax_large_cover_crops_top_left_800x600() {
    use o2mania_rs::draw::{crop_bga, BgaImage};
    // 820x620: mark (0,0) and (819,619) so the crop's origin and its right /
    // bottom cut are both observable without decoding a real JPEG.
    let (w, h) = (820u32, 620u32);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    rgba[3] = 255;
    let last = ((h - 1) * w + (w - 1)) as usize * 4;
    rgba[last + 3] = 255;
    let img = BgaImage { w, h, rgba };
    let cropped = crop_bga(&img, 0, 0, 800, 600).unwrap();
    assert_eq!((cropped.w, cropped.h), (800, 600));
    assert_eq!(cropped.rgba[3], 255, "top-left origin kept");
    assert_eq!(cropped.rgba[(599 * 800 + 799) as usize * 4 + 3], 0);
    assert!(crop_bga(&img, 900, 700, 1000, 800).is_none(), "empty crop rejected");
}
