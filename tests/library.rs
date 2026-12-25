//! The things that can silently break named libraries: the default name,
//! the on-disk format (Chinese names, spaces, colons, disabled entries) and
//! the library kind (a no-chart song library must survive a restart).
//! Libraries now share settings.ini with the `[设置]` section.

use o2mania_rs::library::{exe_dir, folder_name, is_abs_path, parse, resolve, serialize, strip_verbatim_prefix, Library, LibraryKind};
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
            kind: LibraryKind::Chart,
        },
        Library {
            name: "O2Jam Songs = 2".into(),
            path: PathBuf::from("C:\\Program Files\\O2Jam"),
            enabled: false,
            kind: LibraryKind::Chart,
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
        kind: LibraryKind::Chart,
    }];
    let text = format!("{}{}", serialize_settings(&s), serialize(&libs));
    // Each parser reads only its own half, even though both live in one file.
    assert_eq!(parse_settings(&text), s);
    assert_eq!(parse(&text), libs);
    assert_eq!(parse_settings(&serialize(&libs)), Settings::default());
    assert!(parse(&serialize_settings(&s)).is_empty());
}

#[test]
fn resolve_matches_the_way_paths_are_read_back() {
    // default_songs_dir() returns a relative `assets/songs` when the cwd is
    // the exe directory, while parse() reads it back joined to exe_dir().
    // load() compares the two through resolve() so the default library is not
    // appended again on every launch.
    let rel = PathBuf::from("assets/songs");
    assert_eq!(resolve(&rel), exe_dir().join(&rel));
    assert_eq!(parse("[曲库.1]\npath = assets/songs\n")[0].path, resolve(&rel));
    // Idempotent on already-absolute and Windows drive paths.
    let abs = PathBuf::from("D:/O2Jam/Music");
    assert!(is_abs_path(&abs));
    assert_eq!(resolve(&abs), abs);
    assert_eq!(resolve(&exe_dir().join("music")), exe_dir().join("music"));
}

#[test]
fn malformed_library_sections_are_ignored() {
    assert!(parse("[曲库.1]\nname = 无路径\nenabled = 1\n").is_empty());
    assert_eq!(parse("[曲库.1]\npath = music\n")[0].name, "");
    assert!(parse("[其它]\npath = music\n").is_empty());
}

#[test]
fn song_library_kind_survives_config_roundtrip() {
    let libs = vec![Library {
        name: "我的音乐".into(),
        path: PathBuf::from("D:/Music"),
        enabled: true,
        kind: LibraryKind::Song,
    }];
    let text = serialize(&libs);
    assert!(text.contains("kind = 1"));
    assert_eq!(parse(&text), libs);
    assert_eq!(parse(&text)[0].display_name(), "我的音乐[无谱面歌曲]");
}

#[test]
fn verbatim_prefix_is_stripped_for_media_foundation() {
    // canonicalize() produces \\?\D:\... on Windows; bms.rs has already
    // normalised it to //?/D:/... before the video reader sees it. MF's
    // source resolver rejects both forms.
    let p = std::path::Path::new(r"\\?\D:\Music\明日方舟\RADIANT.mp4");
    assert_eq!(strip_verbatim_prefix(p), PathBuf::from(r"D:\Music\明日方舟\RADIANT.mp4"));
    let p = std::path::Path::new("//?/D:/Music/RADIANT.mp4");
    assert_eq!(strip_verbatim_prefix(p), PathBuf::from(r"D:\Music\RADIANT.mp4"));
    assert_eq!(strip_verbatim_prefix(std::path::Path::new(r"\\?\UNC\server\share\v.mp4")),
               PathBuf::from(r"\\server\share\v.mp4"));
    let plain = std::path::Path::new("D:/Music/RADIANT.mp4");
    assert_eq!(strip_verbatim_prefix(plain), plain);
}

#[test]
fn legacy_section_without_kind_is_a_chart_library() {
    let libs = parse("[曲库.1]\nname = old\npath = music\nenabled = 1\n");
    assert_eq!(libs.len(), 1);
    assert_eq!(libs[0].kind, LibraryKind::Chart);
    assert_eq!(libs[0].display_name(), "old");
}
