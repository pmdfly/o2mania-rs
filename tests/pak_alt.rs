//! Regression tests for the recovered "XIP2 alt" key tables.
//!
//! The two fixtures are byte-for-byte the official synthetic paks with only
//! secretA and each crypt chunk re-encrypted under the revived client's key
//! tables. The official tables cannot decrypt them; `PakArchive` must detect
//! the variant from secretA and read every entry through the same pipeline.

use o2mania_rs::djmax::{djmax_pak, PtFile};
use o2mania_rs::pak::{xip_rsa_decrypt, xip_rsa_decrypt_variant, PakArchive, PakVariant};
use o2mania_rs::songdb::{scan, SongFormat};

const ALT_SAMPLE: &[u8] = include_bytes!("fixtures/djmax_alt_sample.pak");
const ALT_CHART: &[u8] = include_bytes!("fixtures/djmax_alt_chart.pak");
const OFFICIAL_SAMPLE: &[u8] = include_bytes!("fixtures/djmax_sample.pak");
const OFFICIAL_CHART: &[u8] = include_bytes!("fixtures/djmax_chart.pak");

#[test]
fn secret_a_detects_the_alt_table() {
    // secretA lives at the scattered offset 0x18 in the synthetic paks.
    let secret = &ALT_SAMPLE[0x18..0x18 + 24];
    let official = xip_rsa_decrypt(secret, 0x0c).unwrap();
    assert!(u32::from_le_bytes(official[2..6].try_into().unwrap()) > 0x3000);
    let alt = xip_rsa_decrypt_variant(secret, 0x0c, PakVariant::Alt).unwrap();
    assert_eq!(alt.as_slice(), &[0, 0, 0x18, 0, 0, 0, 1, 0, 0, 0, 0x18, 0]);
}

#[test]
fn alt_sample_reads_keysound() {
    let pak = PakArchive::from_bytes(ALT_SAMPLE.to_vec()).unwrap();
    assert_eq!(pak.variant, PakVariant::Alt);
    assert_eq!(pak.entries.len(), 1);
    let e = &pak.entries[0];
    assert_eq!(e.name, "Song\\TestTagSND\\a.ogg");
    assert_eq!(e.key_index, 0x0c);
    assert_eq!(pak.read(e).unwrap(), b"OggS");
    assert_eq!(pak.read_named("a.ogg").unwrap(), b"OggS");
}

#[test]
fn alt_chart_and_keysound_inside_pak_are_read_directly() {
    let pak = PakArchive::from_bytes(ALT_CHART.to_vec()).unwrap();
    assert_eq!(pak.variant, PakVariant::Alt);
    assert_eq!(pak.entries.len(), 2);
    let chart = pak.find("Song\\Music\\TestTag_7hd.pt").unwrap();
    let pt = PtFile::from_bytes(&pak.read(chart).unwrap()).unwrap();
    assert_eq!(pt.initial_bpm(), 150.0);
    assert_eq!(pt.tracks.len(), 1);
    assert_eq!(pt.tracks[0].notes.len(), 1);
    assert_eq!(pak.read_named("Song\\TestTagSND\\a.ogg").unwrap(), b"OggSdemo");
}

#[test]
fn official_fixtures_still_use_the_official_table() {
    for bytes in [OFFICIAL_SAMPLE, OFFICIAL_CHART] {
        let pak = PakArchive::from_bytes(bytes.to_vec()).unwrap();
        assert_eq!(pak.variant, PakVariant::Official);
    }
}

#[test]
fn alt_charts_appear_in_song_scan() {
    let dir = std::env::temp_dir().join(format!("o2mania_pak_alt_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("djmax_alt_chart.pak"), ALT_CHART).unwrap();
    let songs = scan(&dir, "DJMAX", false);
    assert_eq!(songs.len(), 1);
    let s = &songs[0];
    assert_eq!(s.format, SongFormat::Djmax);
    let dj = s.djmax.as_ref().unwrap();
    let r = dj.pak.as_ref().expect("chart came from a pak");
    assert_eq!(r.chart.as_deref(), Some("Song\\Music\\TestTag_7hd.pt"));
    let pak = djmax_pak(dj).expect("pak reopens");
    assert_eq!(pak.variant, PakVariant::Alt);
    let pt = PtFile::from_bytes(&pak.read_named(r.chart.as_deref().unwrap()).unwrap()).unwrap();
    assert_eq!(pt.tracks.len(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}
