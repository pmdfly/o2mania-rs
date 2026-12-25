//! Multi-pak DJMAX songs: the original enumerates `<tag>.pak` and
//! `<tag>_%04d.pak`, and keysounds / artwork may be split between them.
//! The fixture is synthesised with the original's own XIP2 key tables:
//! `testtag.pak` holds `a.ogg`, `testtag_0001.pak` holds `b.ogg`, and the
//! disk chart `testtag_7hd.pt` references both.

use o2mania_rs::djmax::{djmax_paks, find_pak_resources, scan_paks, PtFile};
use o2mania_rs::songdb::{scan, SongFormat};
use std::path::PathBuf;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/multipak");

fn fixture_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("o2mania_multipak_{}_{}", std::process::id(), name));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    for f in ["testtag.pak", "testtag_0001.pak", "testtag_7hd.pt"] {
        std::fs::copy(PathBuf::from(FIXTURES).join(f), d.join(f)).unwrap();
    }
    d
}

#[test]
fn find_pak_resources_collects_numbered_siblings() {
    let dir = fixture_dir("find");
    let paks = scan_paks(&dir);
    assert_eq!(paks.len(), 2, "both archives of the song are scanned");
    let (r, eye, mini) = find_pak_resources(&paks, "testtag", "hd");
    let r = r.expect("resources found");
    assert!(r.path.ends_with("testtag.pak"), "primary is the base pak");
    assert!(r.chart.is_none(), "chart is a plain .pt on disk");
    assert_eq!(r.extra.len(), 1);
    assert!(r.extra[0].ends_with("testtag_0001.pak"));
    assert!(eye.is_none(), "no Eyecatch in this fixture");
    assert!(mini.is_none(), "no MiniEyecatch in this fixture");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn keysounds_resolve_across_both_paks() {
    let dir = fixture_dir("play");
    let songs = scan(&dir, "DJMAX", false);
    assert_eq!(songs.len(), 1);
    let s = &songs[0];
    assert_eq!(s.format, SongFormat::Djmax);
    let dj = s.djmax.as_ref().unwrap();
    let r = dj.pak.as_ref().unwrap();
    assert_eq!(r.extra.len(), 1, "the numbered sibling is attached");
    let paks = djmax_paks(dj);
    assert_eq!(paks.len(), 2, "both archives are opened");

    let pt = PtFile::load(&s.path).unwrap();
    assert_eq!(pt.oggs.len(), 2);
    let bank = pt.sample_bank_with(&[], &paks);
    assert_eq!(bank.len(), 2, "each pak supplies one of the two keysounds");
    assert!(bank.warnings.is_empty());
    assert_eq!(bank.get(1).unwrap().data, b"OggS-A");
    assert_eq!(bank.get(2).unwrap().data, b"OggS-B");

    // With only the primary archive the second keysound is missing: proves
    // the sibling is really what resolves it.
    let only_primary = std::slice::from_ref(&paks[0]);
    let partial = pt.sample_bank_with(&[], only_primary);
    assert_eq!(partial.len(), 1);
    assert_eq!(partial.warnings.len(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}
