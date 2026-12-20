//! Optional end-to-end check against the real 15 MB `ai.pak`.
//!
//! The archive is too large to ship in the source tree, so set
//! `DJMAX_REAL_PAK=/path/to/ai.pak` to enable this test; without it the test
//! is a documented no-op. Set `DJMAX_REAL_PAK_FULL=1` to verify every one of
//! the 368 entries instead of a representative sample.

use o2mania_rs::djmax::{find_pak_resources, parse_stem, PtFile};
use o2mania_rs::pak::PakArchive;
use std::path::PathBuf;

fn real_pak() -> Option<PathBuf> {
    let p = std::env::var_os("DJMAX_REAL_PAK")?;
    let p = PathBuf::from(p);
    if !p.is_file() {
        eprintln!("DJMAX_REAL_PAK does not exist: {}", p.display());
        return None;
    }
    Some(p)
}

#[test]
fn real_pak_directory_and_entries() {
    let Some(path) = real_pak() else {
        eprintln!("skip: set DJMAX_REAL_PAK to a real XIP2 .pak to run");
        return;
    };
    let pak = PakArchive::open(&path).expect("XIP2 opens");
    assert!(!pak.entries.is_empty());
    let last = pak.entries.last().unwrap();
    let end = last.base + o2mania_rs::pak::FILE_HEADER_LENGTH + last.block_size;
    // `secretA` normally sits inside the directory stream (already skipped),
    // but revival "alt" archives can append it at the very end.
    let bytes = std::fs::read(&path).unwrap();
    let skip = bytes[9] as usize | ((bytes[7] as usize) << 8);
    let size = bytes.len();
    assert!(end == size || end + skip == size, "directory ends at EOF");

    let names: Vec<&str> = pak.entry_names().collect();
    assert!(names.iter().any(|n| n.ends_with("song\\ai\\SND\\0-AI.ogg")));
    assert!(names.iter().any(|n| n.contains("EYECATCH\\AI_ORG_hd.jpg")));
    assert!(names.iter().any(|n| n.contains("BGA\\AI_ORG.vcq")));

    // Every descriptor in this archive uses an 80-byte crypt chunk with a
    // 40-byte RSA-decrypted prefix -- the layout handled by `PakArchive::read`.
    let sample = [
        "song\\ai\\SND\\0-AI.ogg",
        "song\\ai\\SND\\2-clap-01.ogg",
        "song\\ai\\BGA\\BG_1_1.vce",
        "song\\ai\\EYECATCH\\AI_ORG_hd.jpg",
        "song\\ai\\BGA\\Anu_001.png",
    ];
    for name in sample {
        let e = pak.find(name).unwrap_or_else(|| panic!("missing {name}"));
        let data = pak.read(e).unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!(data.len(), e.uncompressed_size, "{name} size");
        if name.ends_with(".ogg") {
            assert_eq!(&data[..4], b"OggS", "{name} magic");
        } else if name.ends_with(".jpg") {
            assert_eq!(&data[..3], b"\xff\xd8\xff", "{name} magic");
        } else if name.ends_with(".png") {
            assert_eq!(&data[..4], b"\x89PNG", "{name} magic");
        }
    }
    if std::env::var_os("DJMAX_REAL_PAK_FULL").is_some() {
        for e in &pak.entries {
            pak.read(e).unwrap_or_else(|err| panic!("{}: {err}", e.name));
        }
    }
}

#[test]
fn real_pak_supplies_keysounds_and_cover() {
    let Some(path) = real_pak() else { return };
    let pak = PakArchive::open(&path).unwrap();
    let paks = vec![(path.clone(), pak)];
    let (r, eye, mini) = find_pak_resources(&paks, "ai", "hd");
    let r = r.expect("ai resources found in pak");
    assert_eq!(r.path, path);
    assert!(r.chart.is_none(), "chart is a plain .pt, not inside the pak");
    assert!(r.extra.is_empty(), "only one pak in this fixture");
    assert_eq!(eye.as_deref(), Some("song\\ai\\EYECATCH\\AI_ORG_hd.jpg"));
    assert!(mini.is_none(), "this fixture has no MiniEyecatch tree");
    assert_eq!(
        find_pak_resources(&paks, "ai", "mx").1.as_deref(),
        Some("song\\ai\\EYECATCH\\AI_ORG_mx.jpg")
    );

    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/real");
    let stem = parse_stem("ai_7k");
    assert_eq!((stem.tag.as_str(), stem.key, stem.difficulty.as_str()), ("ai", 7, "hd"));
    let pt = PtFile::load(&dir.join("ai_7k.pt")).unwrap();
    let bank = pt.sample_bank_with(&[], std::slice::from_ref(&paks[0].1));
    assert_eq!(bank.len(), pt.oggs.len(), "every keysound resolved from the pak");
    assert!(bank.warnings.is_empty());
    assert_eq!(&bank.get(1).unwrap().data[..4], b"OggS");
    assert!(bank.get(1).unwrap().path.is_none(), "pak samples have no disk path");
}
