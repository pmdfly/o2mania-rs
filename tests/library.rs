//! The two things that can silently break named libraries: the default name
//! and the on-disk format (Chinese names, spaces, colons, disabled entries).
//! Libraries now share settings.ini with the `[设置]` section.

use o2mania_rs::library::{folder_name, parse, serialize, Library};
use o2mania_rs::settings::{parse as parse_settings, serialize as serialize_settings, Settings};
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
    assert!(text.contains("[曲库.1]"));
    assert!(text.contains("[曲库.2]"));
    assert_eq!(parse(&text), libs);
}

#[test]
fn header_only_config_contains_no_libraries() {
    assert!(parse("; o2mania-rs 设置与曲库\n[设置]\nmaster_volume = 80%\n").is_empty());
    assert!(serialize(&[]).is_empty());
}

#[test]
fn settings_and_libraries_share_one_file_without_colliding() {
    let s = Settings { master_volume: 0.37, vsync: true, ..Settings::default() };
    let libs = vec![Library {
        name: "音乐 = 库; 一".into(),
        path: PathBuf::from("D:/O2Jam/Music = A; B"),
        enabled: false,
    }];
    let text = format!("{}{}", serialize_settings(&s), serialize(&libs));
    // Each parser reads only its own half, even though both live in one file.
    assert_eq!(parse_settings(&text), s);
    assert_eq!(parse(&text), libs);
    assert_eq!(parse_settings(&serialize(&libs)), Settings::default());
    assert!(parse(&serialize_settings(&s)).is_empty());
}

#[test]
fn malformed_library_sections_are_ignored() {
    assert!(parse("[曲库.1]\nname = 无路径\nenabled = 1\n").is_empty());
    assert_eq!(parse("[曲库.1]\npath = music\n")[0].name, "");
    assert!(parse("[其它]\npath = music\n").is_empty());
}
