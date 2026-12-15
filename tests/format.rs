//! Golden tests for the OJN/OJM implementation.
//!
//! The bundled chart is `assets/songs/london_bridge/`. The numbers below were
//! cross-checked against an independent Python replay of the same header /
//! timeline / M30 layouts, so a Rust regression shows up here.

use o2mania_rs::chart::{Chart, NoteKind};
use o2mania_rs::judge::{JudgeDifficulty, JudgeMode, JudgeRule, ScoreBoard, MISS};
use o2mania_rs::ojm::{M30Mode, OjmFormat, SampleBank};
use o2mania_rs::ojn::{Difficulty, OjnFile};

const OJN: &[u8] = include_bytes!("../assets/songs/london_bridge/london_bridge.ojn");
const OJM: &[u8] = include_bytes!("../assets/songs/london_bridge/london_bridge.ojm");

const MASK_NAMI: [u8; 4] = [0x6E, 0x61, 0x6D, 0x69];
const MASK_0412: [u8; 4] = [0x30, 0x34, 0x31, 0x32];

fn xor4(data: &mut [u8], mask: &[u8; 4]) {
    for c in data.chunks_exact_mut(4) {
        for (b, m) in c.iter_mut().zip(mask.iter()) {
            *b ^= *m;
        }
    }
}

fn make_m30(flag: i32, payload: &[u8], codec: i16, reference: i16) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(b"M30\0");
    for v in [1i32, flag, 1, 28, (52 + payload.len()) as i32, 0] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    let mut name = [0u8; 32];
    name[..4].copy_from_slice(b"s.og");
    b.extend_from_slice(&name);
    b.extend_from_slice(&(payload.len() as i32).to_le_bytes());
    b.extend_from_slice(&codec.to_le_bytes());
    b.extend_from_slice(&0i16.to_le_bytes());
    b.extend_from_slice(&0i32.to_le_bytes());
    b.extend_from_slice(&reference.to_le_bytes());
    b.extend_from_slice(&0i16.to_le_bytes());
    b.extend_from_slice(&0i32.to_le_bytes());
    b.extend_from_slice(payload);
    assert_eq!(b.len(), 28 + 52 + payload.len());
    b
}

#[test]
fn ojn_header_layout() {
    let ojn = OjnFile::from_bytes(OJN.to_vec()).unwrap();
    let h = &ojn.header;
    assert_eq!(h.song_id, 1001);
    assert_eq!(h.title, "London Bridge Is Falling Down");
    assert_eq!(h.artist, "Traditional");
    assert_eq!(h.ojm_file, "london_bridge.ojm");
    assert!((h.bpm - 120.0).abs() < 1e-4);
    assert_eq!(h.levels, [2, 5, 9]);
    assert_eq!(h.genre_name(), "民族");
    assert_eq!(h.note_offsets, [300, 2700, 5740, 8780]);
    assert_eq!(OJN.len(), 8780);
    assert!(!ojn.encrypted);
    assert!(h.has_section(Difficulty::Easy));
    assert!(h.has_section(Difficulty::Hard));
    assert_eq!(ojn.packages(Difficulty::Hard).unwrap().len(), 76);
    assert_eq!(ojn.packages(Difficulty::Easy).unwrap().len(), 60);
}

#[test]
fn chart_timeline_matches_python_reference() {
    let ojn = OjnFile::from_bytes(OJN.to_vec()).unwrap();
    let chart = Chart::build(&ojn, Difficulty::Hard).unwrap();

    assert_eq!(chart.notes.len(), 112, "playable notes");
    assert_eq!(chart.auto.len(), 64, "autoplay keysounds");
    assert_eq!(chart.total_judgement_points, 126);
    assert_eq!(chart.timings.len(), 1, "constant 120 BPM, no tempo events");
    assert!((chart.timings[0].bpm - 120.0).abs() < 1e-4);

    assert!((chart.notes.first().unwrap().time_ms - 1500.0).abs() < 1e-6);
    assert!((chart.notes.last().unwrap().end_ms() - 33250.0).abs() < 0.01);
    assert_eq!(
        chart
            .notes
            .iter()
            .filter(|n| matches!(n.kind, NoteKind::Hold { .. }))
            .count(),
        14
    );
    assert!(chart.notes.iter().any(|n| n.sample_ref == 3));
    assert!(chart.auto.iter().any(|a| a.sample_ref == 7));
    assert!(chart.duration_ms > 30_000.0);
}

#[test]
fn m30_nami_decrypts_bundled_ogg() {
    let bank = SampleBank::from_bytes(OJM.to_vec(), M30Mode::Auto).unwrap();
    assert_eq!(bank.format, OjmFormat::M30);
    assert_eq!(bank.encryption_flag, 16);
    assert_eq!(bank.len(), 11);
    assert!(bank.warnings.is_empty(), "{:?}", bank.warnings);

    for id in 0u32..=10 {
        let s = bank.get(id).unwrap_or_else(|| panic!("missing ref {id}"));
        assert!(s.data.starts_with(b"OggS"), "ref {id} is not Ogg");
        assert_eq!(s.ref_id, id);
        assert_eq!(s.codec_code, 5);
    }
    assert!(bank.get(1000).is_none(), "all samples are W-bank Ogg");
}

#[test]
fn m30_flags_0_16_32() {
    let plain = b"OggS....".to_vec();

    let mut nami = plain.clone();
    xor4(&mut nami, &MASK_NAMI);
    let bank = SampleBank::from_bytes(make_m30(16, &nami, 5, 7), M30Mode::Auto).unwrap();
    assert!(bank.get(7).unwrap().data.starts_with(b"OggS"));

    let bank = SampleBank::from_bytes(make_m30(0, &plain, 5, 9), M30Mode::Auto).unwrap();
    assert!(bank.get(9).unwrap().data.starts_with(b"OggS"));

    let mut f412 = plain.clone();
    xor4(&mut f412, &MASK_0412);
    let auto = SampleBank::from_bytes(make_m30(32, &f412, 0, 42), M30Mode::Auto).unwrap();
    assert!(auto.get(1042).unwrap().data.starts_with(b"OggS"));
    let plain32 = SampleBank::from_bytes(make_m30(32, &f412, 0, 42), M30Mode::Plain32).unwrap();
    assert!(!plain32.get(1042).unwrap().data.starts_with(b"OggS"));
}

#[test]
fn korean_new_wrapper_roundtrip() {
    // Build a `new`-wrapped file whose decryption yields the bundled OJN.
    let block: usize = 8;
    let (main_key, mid_key, initial_key): (u8, u8, u8) = (0xA5, 0x3C, 0x11);
    let mut key = vec![main_key; block];
    key[0] = initial_key;
    key[block / 2] = mid_key;

    let n = OJN.len() + 7;
    let mut wrapped = vec![0u8; n];
    wrapped[0..3].copy_from_slice(b"new");
    wrapped[3] = block as u8;
    wrapped[4] = main_key;
    wrapped[5] = mid_key;
    wrapped[6] = initial_key;
    for off in 0..OJN.len() {
        wrapped[n - 1 - off] = OJN[off] ^ key[off % block];
    }
    let ojn = OjnFile::from_bytes(wrapped).unwrap();
    assert!(ojn.encrypted);
    assert_eq!(ojn.header.title, "London Bridge Is Falling Down");
    assert_eq!(ojn.header.note_offsets[3], 8780);
    assert_eq!(Chart::build(&ojn, Difficulty::Hard).unwrap().notes.len(), 112);
}

#[test]
fn omc_plain_directory_and_riff_rebuild() {
    let ogg = b"OggSdemo".to_vec();
    let pcm = [1i16, -2, 3, -4];
    let mut pcm_bytes = Vec::new();
    for v in pcm {
        pcm_bytes.extend_from_slice(&v.to_le_bytes());
    }
    let wav_start = 20i32;
    let ogg_start = wav_start + 56 + pcm_bytes.len() as i32;

    let mut b = Vec::new();
    b.extend_from_slice(b"OJM\0"); // plain OMC-style container
    b.extend_from_slice(&1i16.to_le_bytes()); // wav count
    b.extend_from_slice(&1i16.to_le_bytes()); // ogg count
    b.extend_from_slice(&wav_start.to_le_bytes());
    b.extend_from_slice(&ogg_start.to_le_bytes());
    let file_size = ogg_start + 36 + ogg.len() as i32;
    b.extend_from_slice(&file_size.to_le_bytes());

    let mut name = [0u8; 32];
    name[..4].copy_from_slice(b"wav1");
    b.extend_from_slice(&name);
    b.extend_from_slice(&1i16.to_le_bytes()); // PCM
    b.extend_from_slice(&2i16.to_le_bytes()); // stereo
    b.extend_from_slice(&44100i32.to_le_bytes());
    b.extend_from_slice(&176400i32.to_le_bytes());
    b.extend_from_slice(&4i16.to_le_bytes());
    b.extend_from_slice(&16i16.to_le_bytes());
    b.extend_from_slice(&0i32.to_le_bytes());
    b.extend_from_slice(&(pcm_bytes.len() as i32).to_le_bytes());
    b.extend_from_slice(&pcm_bytes);

    let mut oname = [0u8; 32];
    oname[..4].copy_from_slice(b"ogg1");
    b.extend_from_slice(&oname);
    b.extend_from_slice(&(ogg.len() as i32).to_le_bytes());
    b.extend_from_slice(&ogg);
    assert_eq!(b.len(), file_size as usize);

    let bank = SampleBank::from_bytes(b, M30Mode::Auto).unwrap();
    assert_eq!(bank.format, OjmFormat::Ojm);
    assert_eq!(bank.len(), 2);
    let wav = bank.get(0).unwrap();
    assert!(wav.data.starts_with(b"RIFF"));
    assert_eq!(&wav.data[8..12], &b"WAVE"[..]);
    assert_eq!(&wav.data[40..44], &(pcm_bytes.len() as u32).to_le_bytes()[..]);
    assert!(bank.get(1000).unwrap().data.starts_with(b"OggS"));
}

/// Real bytes from a Chinese O2Jam chart header: `[国服]花好月元(圆)` in GBK.
/// EUC-KR accepts these bytes without reporting an error but produces a
/// Hangul/Han mixture, so the decoder must re-evaluate and pick GBK.
const GBK_TITLE: &[u8] = b"\x5b\xb9\xfa\xb7\xfe\x5d\xbb\xa8\xba\xc3\xd4\xc2\xd4\xaa\x28\xd4\xb2\x29";

#[test]
fn chinese_title_is_not_misread_as_korean() {
    use o2mania_rs::binary::{decode_text, detect_encoding, TextEncoding};
    assert_eq!(decode_text(GBK_TITLE), "[国服]花好月元(圆)");
    // ASCII metadata must remain untouched.
    assert_eq!(decode_text(b"Traditional\0\0"), "Traditional");
    assert_eq!(decode_text("测试曲目".as_bytes()), "测试曲目");

    // cp949's KS X 1001 Hangul block overlaps GBK's level-1 Han block: these
    // titles decode to ordinary-looking Hangul without any error, and a few
    // are byte-for-byte identical to real Korean strings ("卡农" == "엥크").
    // A Hangul bonus therefore mislabels Chinese songs as Korean.
    for (raw, want) in [
        (&b"\xbf\xa8\xc5\xa9"[..], "卡农"),
        (&b"\xbb\xc3\xcf\xeb\xbd\xf8\xd0\xd0\xc7\xfa"[..], "幻想进行曲"),
        (&b"\xb9\xfa\xb7\xfe"[..], "国服"),
        (&b"\xb3\xf6\xb0\xa3\xbc\xb0\xbc\xc7"[..], "出埃及记"),
    ] {
        assert_eq!(decode_text(raw), want);
    }
    // Whole-song detection (title + artist + noter + genre) must also pick GBK.
    let mut fields: Vec<Vec<u8>> = Vec::new();
    for (n, raw) in [(64usize, &b"\xbf\xa8\xc5\xa9"[..]), (32, &b""[..]), (32, &b""[..]), (32, &b""[..])] {
        let mut f = raw.to_vec();
        f.resize(n, 0);
        fields.push(f);
    }
    let refs: Vec<&[u8]> = fields.iter().map(Vec::as_slice).collect();
    assert_eq!(detect_encoding(&refs), TextEncoding::Gbk);
}

/// Real bytes from a Japanese O2Jam chart header (o2ma1749.ojn), stored in
/// GBK rather than Shift-JIS. GB2312's 0xA4/0xA5 kana rows overlap cp949's
/// KS X 1001 compatibility-jamo rows, so EUC-KR accepts the same bytes and
/// yields a meaningless Hangul run ("1/3ㅞ펱헙ㅚ먁헙"). GBK's Han+Kana is
/// legitimate Japanese text and must not be graded as cross-script mojibake.
#[test]
fn japanese_gbk_title_is_not_misread_as_korean() {
    use o2mania_rs::binary::{decode_text, decode_text_with, detect_encoding, TextEncoding};
    let fields: [&[u8]; 3] = [b"FLOW", b"Exit", b"o2ma1749.ojm"];
    for (raw, want) in [
        (&b"\x31\x2f\x33\xa4\xce\xbc\x83\xc7\xe9\xa4\xca\xb8\xd0\xc7\xe9"[..], "1/3の純情な感情"),
        (&b"\xb2\xd0\xbf\xe1\xa4\xca\xcc\xec\xca\xb9\xa4\xce\xa5\xc6\xa9\x60\xa5\xbc"[..], "残酷な天使のテーゼ"),
        (&b"\xa5\xb5\xa5\xaf\xa5\xe9"[..], "サクラ"),
        (&b"\xbe\xfd\xa4\xce\xd6\xaa\xa4\xe9\xa4\xca\xa4\xa4\xce\xef\xd5\x5a"[..], "君の知らない物語"),
        (&b"\xa5\xc8\xa5\xea\xa5\xce\xa5\xb3\xa5\xb7\xa5\xc6\xa5\xa3"[..], "トリノコシティ"),
        (&b"\xc7\xa7\xb1\xbe\x97\x40"[..], "千本桜"),
    ] {
        // Single-field detection (OJM sample names) and the whole-song vote
        // (title + artist + noter + genre) must agree on GBK.
        assert_eq!(decode_text(raw), want);
        assert_eq!(decode_text_with(raw, TextEncoding::Gbk), want);
        let mut all: Vec<&[u8]> = vec![raw];
        all.extend_from_slice(&fields);
        assert_eq!(detect_encoding(&all), TextEncoding::Gbk);
    }
}

/// Real cp949 bytes from Korean originals in a mixed CN/KR library. GBK
/// accepts the same bytes and produces a meaningless Han soup such as
/// "辑怕瘤" for "서태지". Plain Hangul must not be rewarded (that would
/// mislabel 卡农 as 엥크), but Korean word separation / particles are
/// decisive text structure and must recover these titles.
#[test]
fn korean_original_is_recovered() {
    use o2mania_rs::binary::{decode_text, decode_text_with, detect_encoding, TextEncoding};
    let meta: [&[u8]; 3] = [b"Impact Line", b"o2jam", b"o2mania"];
    for (raw, want) in [
        (&b"\xc8\xaf\xbb\xf3\xbc\xd3\xc0\xc7\xb1\xd7\xb4\xeb"[..], "환상속의그대"),
        (&b"\xbc\xad\xc5\xc2\xc1\xf6"[..], "서태지"),
        (&b"\xc1\xd6\xc0\xc7\x20\xc0\xda\xba\xf1\xb0\xa1\x20\xb3\xbb\xb7\xc1\xbf\xcd"[..], "주의 자비가 내려와"),
        (&b"\xbc\xd2\xb3\xaa\xc6\xbc\xb3\xd7\x20\x31\x34\xb9\xf8\x20\x31\xbe\xc7\xc0\xe5"[..], "소나티네 14번 1악장"),
        (&b"\xb3\xad\xbe\xcb\xbe\xc6\xbf\xe4\x21"[..], "난알아요!"),
    ] {
        let mut all: Vec<&[u8]> = vec![raw];
        all.extend_from_slice(&meta);
        assert_eq!(detect_encoding(&all), TextEncoding::EucKr, "{want}");
        assert_eq!(decode_text_with(raw, TextEncoding::EucKr), want);
        assert_eq!(decode_text(raw), want);
    }
    // A pure ambiguous tie stays GBK: no space, no particle, both decodings
    // are equally plausible byte-for-byte ("卡农" == "엥크").
    assert_eq!(decode_text(b"\xbf\xa8\xc5\xa9"), "卡农");
    assert_eq!(decode_text(b"\x31\x2f\x33\xa4\xce\xbc\x83\xc7\xe9\xa4\xca\xb8\xd0\xc7\xe9"), "1/3の純情な感情");
}

/// `ce a8 d2 bb` is valid UTF-8 ("Ψһ", Greek + Cyrillic) but is really the
/// GBK title "唯一". A bare "is this valid UTF-8" short-circuit turns it into
/// Greek/Cyrillic mojibake; only scripts this library stores may short-circuit.
#[test]
fn utf8_short_circuit_needs_a_real_script() {
    use o2mania_rs::binary::{decode_text, detect_encoding, TextEncoding};
    let raw = b"\xce\xa8\xd2\xbb";
    assert_eq!(decode_text(raw), "唯一");
    assert_eq!(detect_encoding(&[raw]), TextEncoding::Gbk);
    // Genuine UTF-8 titles still take the short-circuit, including later
    // charts that use private-use-area glyphs for custom symbols.
    let utf8 = "奇幻旅程".as_bytes();
    assert_eq!(decode_text(utf8), "奇幻旅程");
    assert_eq!(detect_encoding(&[utf8]), TextEncoding::Utf8);
    let pua = "[迷恋]渚の小悪魔ラヴリィ\u{e067}".as_bytes();
    assert_eq!(decode_text(pua), "[迷恋]渚の小悪魔ラヴリィ\u{e067}");
    assert_eq!(detect_encoding(&[pua]), TextEncoding::Utf8);
}

#[test]
fn bgm_only_omc_is_marked() {
    let ogg = b"OggSdemo".to_vec();
    let mut b = Vec::new();
    b.extend_from_slice(b"OMC\0");
    b.extend_from_slice(&0i16.to_le_bytes()); // wav_count = 0
    b.extend_from_slice(&1i16.to_le_bytes()); // ogg_count = 1
    b.extend_from_slice(&20i32.to_le_bytes()); // wav_start
    b.extend_from_slice(&20i32.to_le_bytes()); // ogg_start
    b.extend_from_slice(&(20 + 36 + ogg.len() as i32).to_le_bytes());
    let mut name = [0u8; 32];
    name[..8].copy_from_slice(b"song.ogg");
    b.extend_from_slice(&name);
    b.extend_from_slice(&(ogg.len() as i32).to_le_bytes());
    b.extend_from_slice(&ogg);

    let bank = SampleBank::from_bytes(b, M30Mode::Auto).unwrap();
    assert_eq!(bank.format, OjmFormat::Omc);
    assert_eq!(bank.len(), 1);
    assert_eq!(bank.bgm_ref, Some(1000));
    assert!(bank.get(1000).unwrap().data.starts_with(b"OggS"));
    assert!(bank.warnings.iter().any(|w| w.contains("BGM-only")));
}

#[test]
fn judge_windows_and_score() {
    // O2Jam / NORMAL: cool 22.5, good 57, bad 91 ms, upper bounds excluded.
    let rule = JudgeRule::new(JudgeMode::O2Jam, JudgeDifficulty::Normal);
    assert_eq!(rule.judge(0.0), Some(3));
    assert_eq!(rule.judge(-20.0), Some(3));
    assert_eq!(rule.judge(22.5), Some(2)); // equality -> worse grade
    assert_eq!(rule.judge(40.0), Some(2));
    assert_eq!(rule.judge(57.0), Some(1));
    assert_eq!(rule.judge(90.9), Some(1));
    assert_eq!(rule.judge(91.0), None); // equality -> outside the window

    let mut s = ScoreBoard::with_rule(rule);
    s.apply(3);
    s.apply(3);
    // 原版 O2Jam 的 +0x10 从 -1 起步，两个 COOL 后 combo = 1。
    assert_eq!(s.combo, 1);
    assert_eq!(s.max_combo, 1);
    assert_eq!(s.score, 400); // 2 * (100 + 5*0) per COOL
    assert!((s.accuracy() - 1.0).abs() < 1e-9);
    s.apply(MISS);
    assert_eq!(s.combo, 0);
    assert_eq!(s.max_combo, 1);
    assert_eq!(s.score, 390); // MISS subtracts 10
    assert!((s.accuracy() - 2.0 / 3.0).abs() < 1e-9);
}

#[test]
fn reported_encoding_overrides_are_per_file_and_per_field() {
    use o2mania_rs::binary::{
        decode_text_with, field_override, forced_euckr, TextEncoding,
    };
    use o2mania_rs::ojn::OjnFile;

    // Big5 fields the song-wide vote would call GBK.
    let title570 = [0xbd, 0x73, 0xb8, 0xb9, b'8', b'9', b'7', b'5', b'7'];
    assert_eq!(field_override("o2ma570.ojn", 0), Some(TextEncoding::Big5));
    assert_eq!(decode_text_with(&title570, TextEncoding::Big5), "編號89757");
    assert_eq!(decode_text_with(&title570, TextEncoding::Gbk), "絪腹89757");

    // cp949 fields the vote would call GBK.
    let na = [0xb3, 0xaa];
    assert_eq!(field_override("o2ma221.ojn", 0), Some(TextEncoding::EucKr));
    assert_eq!(decode_text_with(&na, TextEncoding::EucKr), "나");
    assert_eq!(decode_text_with(&na, TextEncoding::Gbk), "唱");

    // Whole-file override only fires for listed names whose fields EUC-KR
    // can strictly decode.
    let empty: &[u8] = &[];
    let fields: [&[u8]; 4] = [&na[..], empty, empty, empty];
    assert!(forced_euckr("o2ma205.ojn", &fields));
    assert!(!forced_euckr("o2ma110.ojn", &fields));

    // End-to-end through OjnFile::load: Chinese title keeps the voted GBK,
    // Korean artist uses only its own override.
    let title = [
        0xd3, 0xa3, 0xbb, 0xa8, 0xb4, 0xf3, 0xd5, 0xbd, 0x32,
    ]; // GBK 樱花大战2
    let artist = [
        0xbb, 0xe7, 0xc4, 0xed, 0xb6, 0xf3, 0xb4, 0xeb, 0xc0, 0xfc, 0x32, 0x20,
        0x72, 0x65, 0x6d, 0x69, 0x78,
    ]; // cp949 사쿠라대전2 remix, read as GBK gives 荤捻扼措傈2 remix
    let mut h = vec![0u8; 300];
    h[4..8].copy_from_slice(b"ojn\0");
    h[82..82 + title.len()].copy_from_slice(&title);
    h[140..140 + artist.len()].copy_from_slice(&artist);

    let dir = std::env::temp_dir().join(format!("o2mania_ovr_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let named = dir.join("o2ma1532.ojn");
    let other = dir.join("o2ma9999.ojn");
    std::fs::write(&named, &h).unwrap();
    std::fs::write(&other, &h).unwrap();
    let a = OjnFile::load(&named).unwrap();
    let b = OjnFile::load(&other).unwrap();
    assert_eq!(a.header.title, "樱花大战2");
    assert_eq!(a.header.artist, "사쿠라대전2 remix");
    assert_eq!(b.header.title, "樱花大战2");
    assert_eq!(b.header.artist, "荤捻扼措傈2 remix");
    std::fs::remove_file(named).unwrap();
    std::fs::remove_file(other).unwrap();
}
