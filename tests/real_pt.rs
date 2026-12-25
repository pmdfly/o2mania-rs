//! Regression tests against the four real DJMAX Online charts for `A.I`
//! (tag `ai`, Forte Escape). These are genuine PTFF files -- 249 / 207 OGG
//! references, 63 note tracks, BPM 138, ~3000 events -- not synthesised ones.
//! `ai_resources.pak` beside them is a small synthetic XIP2 archive that
//! supplies the tag's SND directory, so the charts are not hidden as strays.

use o2mania_rs::djmax::{DjmaxDb, PtFile};
use o2mania_rs::songdb::{scan, SongFormat};
use std::path::PathBuf;

const FILES: &[(&str, u8, &str, usize, usize, usize, u32)] = &[
    // stem, key, difficulty, ogg count, playable notes, auto events, tick_end
    ("ai_5k", 5, "hd", 249, 1023, 1962, 16038),
    ("ai_5kMX", 5, "mx", 207, 1188, 1495, 15738),
    ("ai_7k", 7, "hd", 249, 1017, 1968, 16038),
    ("ai_7kMX", 7, "mx", 207, 1270, 1413, 15738),
];

fn read_pt(stem: &str) -> PtFile {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/real")
        .join(format!("{stem}.pt"));
    PtFile::load(&path).unwrap_or_else(|e| panic!("{stem}: {e}"))
}

#[test]
fn real_ptff_layout() {
    for &(stem, _, _, ogg_n, _, _, _) in FILES {
        let pt = read_pt(stem);
        assert_eq!(pt.oggs.len(), ogg_n, "{stem} ogg table");
        assert_eq!(pt.tracks.len(), 63, "{stem} note tracks");
        assert!((pt.initial_bpm() - 138.0).abs() < 0.01, "{stem} bpm");
        assert_eq!(pt.bpm_changes.len(), 1, "{stem} has no mid-song BPM change");
        assert_eq!(pt.tracks[2].name, "(1P)Line 1", "{stem} track 2");
        assert_eq!(pt.tracks[9].name, "(1P)Scratch", "{stem} track 9");
        assert_eq!(pt.tracks[10].name, "(1P)Pedal", "{stem} track 10");
        assert_eq!(pt.oggs[0], (1, "0-ai.ogg".to_string()), "{stem} first ogg");
    }
}

#[test]
fn real_chart_lanes_and_counts() {
    for &(stem, key, diff, _, playable, auto_n, tick_end) in FILES {
        let pt = read_pt(stem);
        assert_eq!(pt.tick_end(), tick_end, "{stem} last tick");
        let chart = pt.build_chart(key, diff, 11, "♪ A ．I", "Forte Escape", 146).unwrap();
        assert_eq!(chart.notes.len(), playable, "{stem} playable notes");
        assert_eq!(chart.auto.len(), auto_n, "{stem} auto events");
        assert_eq!(chart.level, 11);
        assert!((chart.base_bpm - 138.0).abs() < 0.01);
        assert!(chart.duration_ms > 146_000.0, "{stem} duration");

        // Line 1..5 occupy the centre five lanes in both 5K and 7K.
        for lane in 1..=5 {
            assert!(chart.notes.iter().any(|n| n.lane == lane), "{stem} lane {lane}");
        }
        if key == 5 {
            assert!(chart.notes.iter().all(|n| (1..=5).contains(&n.lane)), "{stem} 5K lanes");
        } else {
            assert!(chart.notes.iter().any(|n| n.lane == 0), "{stem} scratch lane");
            assert!(chart.notes.iter().any(|n| n.lane == 6), "{stem} pedal lane");
        }
        // HD charts declare every keysound their events reference. The two MX
        // charts are a real-world exception: their event stream references 23
        // ids that are *absent* from the packed OGG table -- the 22 ids missing
        // from 1..229 plus id 230 just beyond the table. Those keysounds were
        // not shipped with the pak; the player silently drops them via
        // `SampleBank::get` like the original does. Pin the known set so a
        // parsing offset -- which would produce many new dangling ids -- still
        // fails the test.
        const MX_MISSING: &[u32] = &[
            72, 74, 93, 95, 96, 127, 128, 129, 130, 131, 132, 133, 134, 135,
            136, 137, 178, 179, 188, 207, 210, 211, 230,
        ];
        let ids: std::collections::HashSet<u32> = pt.oggs.iter().map(|x| x.0 as u32).collect();
        let dangling: std::collections::HashSet<u32> = chart
            .notes
            .iter()
            .map(|n| n.sample_ref)
            .chain(chart.auto.iter().map(|a| a.sample_ref))
            .filter(|r| !ids.contains(r))
            .collect();
        let expected: std::collections::HashSet<u32> = if diff == "mx" {
            MX_MISSING.iter().copied().collect()
        } else {
            std::collections::HashSet::new()
        };
        assert_eq!(dangling, expected, "{stem} unexpected dangling sample refs");
    }
}

#[test]
fn real_di_dat_row_for_ai() {
    let bytes = include_bytes!("../assets/di.csv");
    let db = DjmaxDb::parse(bytes);
    let m = db.get("ai").expect("tag AI in di.csv");
    assert_eq!(m.title, "A_．I");
    // DiscStock.csv 里就是全角句点 U+FF0E，title_display 只把下划线换成空格。
    assert_eq!(m.title_display(), "A ．I");
    assert_eq!(m.composer, "Forte_Escape");
    assert_eq!(m.genre, "Techno");
    assert_eq!(m.bpm, 138.0);
    assert_eq!(m.play_time_s, 146);
    assert_eq!(m.levels_7, [3, 7, 11, 11, 18]);
    assert_eq!(m.level(7, "mx"), 11);
    assert_eq!(m.level(5, "hd"), 11);
}

#[test]
fn real_charts_share_one_group_key() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/real");
    let songs = scan(&dir, "DJMAX", false);
    let ai: Vec<_> = songs
        .iter()
        .filter(|s| s.djmax.as_ref().is_some_and(|d| d.tag == "ai"))
        .collect();
    assert_eq!(ai.len(), 4, "four real A.I charts");

    // The old rule grouped by keysound list, which splits HD (249 oggs) from
    // MX (207 oggs). The tag-based key collapses all four into one song.
    let keys: std::collections::HashSet<_> = ai.iter().map(|s| s.group_key()).collect();
    assert_eq!(keys.len(), 1, "all four charts are one song");
    assert_eq!(ai[0].group_key().as_deref(), Some("djmax:ai"));
    let bgms: std::collections::HashSet<_> = ai.iter().map(|s| s.bgm_key.as_str()).collect();
    assert_eq!(bgms.len(), 2, "keysound lists really do differ");
    // DJMAX's tag key is namespaced, so it cannot collide with a BMS
    // keysound list (BMS now compares lists by overlap rather than equality).
    assert!(!ai[0].bgm_key.starts_with("djmax:"));
}

#[test]
fn real_charts_scan_as_djmax_songs() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/real");
    let songs = scan(&dir, "DJMAX", false);
    // `scan` deliberately also looks one directory up for paks; the synthetic
    // `tests/fixtures/djmax_chart.pak` contributes its own pak-resident chart.
    // Only the four disk charts belong to this test.
    let ai: Vec<_> = songs
        .iter()
        .filter(|s| s.djmax.as_ref().is_some_and(|d| d.tag == "ai"))
        .collect();
    assert_eq!(ai.len(), 4, "four real A.I charts");
    for s in ai {
        assert_eq!(s.format, SongFormat::Djmax);
        // No disk table next to the fixtures: the trimmed assets/di.csv
        // embedded in the binary supplies the metadata, so the title is the
        // name rather than a bare tag fallback.
        assert_eq!(s.title, "A ．I");
        assert_eq!(s.artist, "Forte_Escape");
        assert_eq!(s.genre_display, "Techno");
        assert_eq!(s.bpm, 138.0);
        assert_eq!(s.levels[0], 11, "embedded level, not 00");
        let dj = s.djmax.as_ref().unwrap();
        assert_eq!(dj.tag, "ai");
        assert!(["hd", "mx"].contains(&dj.difficulty.as_str()));
        assert!([5, 7].contains(&dj.key));
    }
    assert!(
        songs.iter().any(|s| s.file_stem() == "TestTag_7hd"),
        "pak-resident .pt charts are scanned too"
    );
}
