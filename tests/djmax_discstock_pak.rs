//! Song paks sometimes carry their own `Song/DiscStock.csv`: the same 29
//! columns as the client table, but only the one row for that song. The
//! loader must merge those rows with (and let them refresh) the full table
//! instead of letting the first non-empty source replace everything else.
//! Fixtures are genuine XIP2 archives built with the original key tables,
//! holding the real GBK header plus one row.

use o2mania_rs::djmax::{scan_paks, DjmaxDb};
use std::path::PathBuf;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/discstock_pak");
const DISK_TABLE: &[u8] = b"\xef\xbb\xbfTag,Title,Subtitle,Genre,Composer,Artist,BPM,PlayTime,OwnBG,DiscLevel_5K,DiscLevel_7K\nAI,A_I_Disk,_,Techno,Forte_Escape,Kinys,138,146,own,3_7_11_11_14,3_7_11_11_18\nother,Other_Song,_,Pop,Someone,none,120,100,none,1_2_3_4_5,1_2_3_4_5\n";

fn fixture_dir(name: &str, disk_table: bool) -> PathBuf {
    let d = std::env::temp_dir().join(format!("o2mania_discstock_{}_{}", std::process::id(), name));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    for f in ["ai.pak", "packonly.pak"] {
        std::fs::copy(PathBuf::from(FIXTURES).join(f), d.join(f)).unwrap();
    }
    if disk_table {
        std::fs::write(d.join("di.dat"), DISK_TABLE).unwrap();
    }
    d
}

#[test]
fn per_song_discstock_rows_are_merged() {
    let dir = fixture_dir("merge", false);
    let paks = scan_paks(&dir);
    assert_eq!(paks.len(), 2);
    let db = DjmaxDb::load_near_with(&dir, &paks);
    // No disk table here, so the embedded trimmed table is the base: the
    // pak's `ai` row refreshes that entry and `packonly` adds exactly one.
    assert_eq!(db.by_tag.len(), 279, "embedded base + both one-row tables");

    // The `ai` row came from its own pak, so its 7K levels are the refreshed
    // ones rather than the shipped di.dat values.
    let ai = db.get("ai").expect("ai row");
    assert_eq!(ai.title, "A_．I");
    assert_eq!(ai.composer, "Forte_Escape");
    assert_eq!(ai.levels_5, [3, 7, 11, 11, 14]);
    assert_eq!(ai.levels_7, [1, 2, 3, 4, 5]);
    assert_eq!(ai.level(7, "mx"), 4);

    // GBK decoding of the non-ASCII title must survive the pak read pipeline.
    let pack = db.get("packonly").expect("pak-only row");
    assert_eq!(pack.title, "風にお願い(Japanese_Version)");
    assert_eq!(pack.bpm, 108.0);
    assert_eq!(pack.play_time_s, 108);
    assert!(pack.own_bg);
    assert_eq!(pack.levels_7, [2, 6, 0, 8, 0]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn per_song_rows_supplement_and_refresh_disk_table() {
    let dir = fixture_dir("disk", true);
    let paks = scan_paks(&dir);
    let db = DjmaxDb::load_near_with(&dir, &paks);
    assert_eq!(db.by_tag.len(), 3, "disk rows + pak-only row");
    assert!(db.get("other").is_some(), "full disk table is not discarded");
    assert_eq!(db.get("other").unwrap().title, "Other_Song");
    assert!(db.get("packonly").is_some(), "pak-only tag is added");
    // Pak sources are read last, so the song's own row refreshes the disk row.
    assert_eq!(db.get("ai").unwrap().levels_7, [1, 2, 3, 4, 5]);
    assert_eq!(db.get("ai").unwrap().title, "A_．I");
    std::fs::remove_dir_all(dir).unwrap();
}
