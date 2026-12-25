//! XIP2 pak reading + the repaired Unicode di.csv.
//!
//! `fixtures/djmax_sample.pak` and `fixtures/djmax_chart.pak` are synthesised
//! with the original's own key tables: their secretA and crypt chunks are
//! genuinely decryptable by the RSA-like routine, and every entry is a real
//! LZO1X block. So these are end-to-end tests of the reader, not mocks.

use o2mania_rs::djmax::{djmax_pak, DjmaxDb, PtFile};
use o2mania_rs::pak::{mul_mod, pow_mod, xip_rsa_decrypt, PakArchive};
use o2mania_rs::songdb::{scan, SongFormat};
use std::path::PathBuf;

const SAMPLE: &[u8] = include_bytes!("fixtures/djmax_sample.pak");
const CHART: &[u8] = include_bytes!("fixtures/djmax_chart.pak");
const DI_CSV: &[u8] = include_bytes!("../assets/di.csv");

fn temp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("o2mania_pak_{}_{}", std::process::id(), name));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn rsa_like_decrypt_matches_community_vector() {
    // tests.py from the XIP2 reverse-engineering notes: the published
    // mul_mod / pow_mod vector. `k1` / `k2` are key-table entry 0x0c.
    let x = 0x002f97f96a02a06fu64;
    let k1 = 0x00477c427f1d0a5bu64;
    let k2 = 0x002fa82c33e83ac1u64;
    assert_eq!(mul_mod(1, x, k1), 0x2f97f96a02a06f);
    assert_eq!(pow_mod(x, k2, k1), 0xab1102);

    // Three-block secretA and its plain bytes under the *shipped* key tables:
    // the first block is the vector above; blocks 2/3 verify the key index
    // walks 0x0c -> 0x0d -> 0x0e (a constant index produces different bytes).
    // The same walk decrypts the real ai.pak secretA to (413, 368, 1).
    let input = b"o\xa0\x02j\xf9\x97/\x00\x00\x00~\x00\x00\x00\x00\x00\xbaHu\xbe?\"\x0b\x00";
    let out = xip_rsa_decrypt(input, 0x0c).unwrap();
    assert_eq!(out.as_slice(), &[0x02, 0x11, 0xab, 0x00, 0x00, 0x00, 0x7e, 0x00, 0x00, 0x00, 0x01, 0x2a]);
}

#[test]
fn xip2_single_entry_reads_keysound() {
    let pak = PakArchive::from_bytes(SAMPLE.to_vec()).unwrap();
    assert_eq!(pak.entries.len(), 1);
    let e = &pak.entries[0];
    assert_eq!(e.name, "Song\\TestTagSND\\a.ogg");
    assert_eq!(e.uncompressed_size, 4);
    assert_eq!(e.block_size, 24);
    assert_eq!(e.key_index, 0x0c);
    let data = pak.read(e).unwrap();
    assert_eq!(data, b"OggS");
    assert!(pak.crc_ok(e, &data));
    assert_eq!(pak.read_named("a.ogg").unwrap(), b"OggS");
    assert_eq!(pak.read_named("Song/TestTagSND/a.ogg").unwrap(), b"OggS");

    assert!(PakArchive::from_bytes(b"NOPE".to_vec()).is_err());
    let mut bad = SAMPLE.to_vec();
    bad[0x18] ^= 0xff;
    assert!(PakArchive::from_bytes(bad).is_err());
}

#[test]
fn chart_and_keysound_inside_pak_are_read_directly() {
    let pak = PakArchive::from_bytes(CHART.to_vec()).unwrap();
    assert_eq!(pak.entries.len(), 2);
    let chart = pak.find("Song\\Music\\TestTag_7hd.pt").unwrap();
    let pt = PtFile::from_bytes(&pak.read(chart).unwrap()).unwrap();
    assert_eq!(pt.initial_bpm(), 150.0);
    assert_eq!(pt.tracks.len(), 1);
    assert_eq!(pt.tracks[0].notes.len(), 1);
    assert_eq!(pak.read_named("Song\\TestTagSND\\a.ogg").unwrap(), b"OggSdemo");
}

#[test]
fn pak_charts_appear_in_song_scan() {
    let dir = temp_dir("scan");
    std::fs::write(dir.join("djmax_chart.pak"), CHART).unwrap();
    let songs = scan(&dir, "DJMAX", false);
    assert_eq!(songs.len(), 1);
    let s = &songs[0];
    assert_eq!(s.format, SongFormat::Djmax);
    assert_eq!(s.title, "TestTag"); // no di.dat -> tag fallback
    assert_eq!(s.file_stem(), "TestTag_7hd");
    let dj = s.djmax.as_ref().unwrap();
    assert_eq!(dj.key, 7);
    assert_eq!(dj.difficulty, "hd");
    let r = dj.pak.as_ref().expect("chart came from a pak");
    assert_eq!(r.chart.as_deref(), Some("Song\\Music\\TestTag_7hd.pt"));
    assert!(r.path.ends_with("djmax_chart.pak"));
    // The same pak also supplies the cover/keysound lookup at play time.
    let pak = djmax_pak(dj).expect("pak reopens");
    let pt = PtFile::from_bytes(&pak.read_named(r.chart.as_deref().unwrap()).unwrap()).unwrap();
    assert_eq!(pt.tracks.len(), 1);
    assert_eq!(pak.read_named("a.ogg").unwrap(), b"OggSdemo");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unicode_di_csv_has_no_mojibake() {
    assert!(DI_CSV.starts_with(&[0xef, 0xbb, 0xbf]), "UTF-8 BOM");
    let text = std::str::from_utf8(&DI_CSV[3..]).unwrap();
    assert!(!text.contains('\u{fffd}'));
    let db = DjmaxDb::parse(DI_CSV);
    let m = db.get("Baram").expect("first row");
    // The shipped table is trimmed from the Chinese DiscStock.csv (GBK), so
    // this row is the localized title rather than the EUC-KR original.
    assert_eq!(m.title, "微风祈愿");
    assert_eq!(m.title_display(), "微风祈愿");
    assert_eq!(m.composer, "Forte_Escape");
    assert_eq!(m.levels_7, [2, 6, 0, 8, 0]);
    // 281 data rows; three tags appear twice, so the tag-keyed map has 278.
    assert_eq!(db.by_tag.len(), 278);
}
