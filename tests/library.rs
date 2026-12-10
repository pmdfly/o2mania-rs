//! The two things that can silently break named libraries: the default name
//! and the on-disk format (Chinese names, spaces, colons, disabled entries).

use o2mania_rs::library::{folder_name, parse, serialize, Library};
use std::path::PathBuf;

#[test]
fn new_library_defaults_to_the_folder_name() {
    let dir = PathBuf::from("music").join("O2Jam Songs");
    let l = Library::new(dir.clone());
    assert_eq!(l.name, "O2Jam Songs");
    assert_eq!(l.path, dir);
    assert!(l.enabled);
    assert_eq!(folder_name(&dir), "O2Jam Songs");
}

#[test]
fn config_roundtrip_keeps_names_paths_and_enabled_flag() {
    let libs = vec![
        Library {
            name: "我的曲库".into(),
            path: PathBuf::from("D:/O2Jam/Music"),
            enabled: true,
        },
        Library {
            name: "O2Jam Songs = 2".into(),
            path: PathBuf::from("C:\\Program Files\\O2Jam"),
            enabled: false,
        },
    ];
    let text = serialize(&libs);
    assert_eq!(parse(&text), libs);
}

#[test]
fn header_only_config_contains_no_libraries() {
    assert!(parse("# o2mania-rs song libraries\n").is_empty());
}
