//! The song-select filter rules are pure data logic, so they are checked in
//! the headless test run: `cargo test --no-default-features`.

use o2mania_rs::filter::{song_matches, song_matches_as, SearchMode, SelectFilter};
use o2mania_rs::ojn::Difficulty;
use o2mania_rs::songdb::{audio_key, bms_genre, SongEntry, SongFormat};
use std::path::PathBuf;

fn song(path: &str, title: &str, levels: [u16; 3], sections: [bool; 3]) -> SongEntry {
    let file_stem = PathBuf::from(path)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    SongEntry {
        path: PathBuf::from(path),
        ojm_path: PathBuf::from(path).with_extension("ojm"),
        format: SongFormat::Ojn,
        library: "Music".into(),
        title: title.into(),
        title_sort: o2mania_rs::songdb::pinyin_sort_key(title).into_boxed_slice(),
        file_sort: file_stem.chars().collect::<Vec<char>>().into_boxed_slice(),
        file_stem,
        artist: "Someone".into(),
        noter: "N".into(),
        genre: "抒情".into(),
        genre_display: "抒情".into(),
        bpm: 130.0,
        levels,
        durations_s: [100, 100, 100],
        sections,
        encrypted: false,
        bgm_key: String::new(),
        djmax: None,
    }
}

fn matches(s: &SongEntry, f: &SelectFilter) -> bool {
    let q = f.search.trim().to_lowercase();
    song_matches(s, f, &q)
}

fn only(d: Difficulty) -> [bool; 3] {
    let mut a = [false; 3];
    a[d.index()] = true;
    a
}

#[test]
fn default_filter_accepts_every_song() {
    let f = SelectFilter::default();
    assert!(f.is_default());
    assert!(f.difficulties.iter().all(|&b| b));
    assert!(matches(&song("D:/Music/o2ma548.ojn", "[国服]花好月圆", [5, 12, 25], [true; 3]), &f));
}

#[test]
fn file_name_search_is_case_insensitive() {
    let s = song("D:/Music/O2MA548.ojn", "花好月圆", [5, 12, 25], [true; 3]);
    let mut f = SelectFilter { mode: SearchMode::File, ..Default::default() };
    f.search = "o2ma548".into();
    assert!(matches(&s, &f));
    f.mode = SearchMode::Title;
    assert!(!matches(&s, &f));
}

#[test]
fn title_search_handles_cjk_and_both_mode() {
    let s = song("D:/Music/o2ma548.ojn", "[国服]花好月圆", [5, 12, 25], [true; 3]);
    let mut f = SelectFilter { mode: SearchMode::Title, ..Default::default() };
    f.search = "花好".into();
    assert!(matches(&s, &f));
    f.mode = SearchMode::File;
    assert!(!matches(&s, &f));
    f.mode = SearchMode::Both;
    f.search = "O2MA548".into();
    assert!(matches(&s, &f));
    f.search = "花好".into();
    assert!(matches(&s, &f));
    f.search = "no such song".into();
    assert!(!matches(&s, &f));
}

#[test]
fn difficulty_checkboxes_filter_by_the_checked_sections() {
    // Easy / Normal sections exist, Hard does not.
    let s = song("D:/Music/a.ojn", "A", [5, 12, 25], [true, true, false]);
    let mut f = SelectFilter::default();
    f.difficulties = only(Difficulty::Easy);
    assert!(matches(&s, &f));
    f.difficulties = only(Difficulty::Hard);
    assert!(!matches(&s, &f));
    // Multi-select: either checked difficulty is enough.
    f.difficulties = [false, true, true];
    assert!(matches(&s, &f));
}

#[test]
fn unchecking_all_means_no_difficulty_restriction() {
    let s = song("D:/Music/a.ojn", "A", [5, 12, 25], [true, false, false]);
    let mut f = SelectFilter::default();
    f.difficulties = [false, false, false];
    f.level_min = 20;
    f.level_max = 30;
    // Hard=25 would be in range, but Hard has no section; Easy=5 is not.
    assert!(!matches(&s, &f));
    f.level_min = 0;
    f.level_max = 99;
    assert!(matches(&s, &f));
}

#[test]
fn level_range_applies_only_to_checked_difficulties() {
    let s = song("D:/Music/a.ojn", "A", [5, 12, 25], [true; 3]);
    let mut f = SelectFilter::default();
    f.difficulties = only(Difficulty::Hard);
    f.level_min = 20;
    f.level_max = 30;
    assert!(matches(&s, &f));
    f.difficulties = only(Difficulty::Easy);
    assert!(!matches(&s, &f));
    f.difficulties = [true, false, true];
    assert!(matches(&s, &f));
}

#[test]
fn level_99_means_no_upper_bound() {
    let s = song("D:/Music/a.ojn", "A", [5, 12, 120], [true; 3]);
    let mut f = SelectFilter::default();
    f.level_min = 100;
    assert!(matches(&s, &f)); // Hard=120 passes because max is 99 (= Any)
    assert_eq!(f.level_max, 99);
}

#[test]
fn clear_resets_and_mode_cycles() {
    let mut f = SelectFilter::default();
    f.difficulties = [false, true, false];
    f.level_min = 30;
    f.level_max = 40;
    f.search = "abc".into();
    f.genres[1] = true;
    assert!(!f.is_default());
    f.clear();
    assert!(f.is_default());
    assert!(f.difficulties.iter().all(|&b| b));
    assert_eq!(f.mode, SearchMode::Both);
    assert!(f.genres.iter().all(|&b| !b));

    let m = SearchMode::Both.next();
    assert_eq!(m, SearchMode::File);
    assert_eq!(m.next(), SearchMode::Title);
    assert_eq!(m.next().next(), SearchMode::Both);
    assert_eq!(SearchMode::File.label(), "文件名");
    assert_eq!(SearchMode::Title.label(), "歌曲名");
    assert_eq!(SearchMode::Both.label(), "两者");
}

#[test]
fn genre_checkboxes_filter_the_chinese_genre_name() {
    let s = song("D:/Music/a.ojn", "A", [5, 12, 25], [true; 3]);
    let mut f = SelectFilter::default();
    f.genres[0] = true; // 抒情
    assert!(matches(&s, &f));
    f.genres[2] = true; // 多选：抒情或舞曲
    assert!(matches(&s, &f));
    f.genres[0] = false; // 只选舞曲
    assert!(!matches(&s, &f));
    f.genres[2] = false; // 不选流派即全部
    assert!(matches(&s, &f));
}

#[test]
fn format_checkboxes_filter_by_parser() {
    let mut s = song("D:/Music/a.ojn", "A", [5, 12, 25], [true; 3]);
    let mut f = SelectFilter::default();
    f.formats[0] = true; // O2JAM
    assert!(matches(&s, &f));
    f.formats[0] = false;
    f.formats[1] = true; // BMS
    assert!(!matches(&s, &f));
    s.format = SongFormat::Bms;
    assert!(matches(&s, &f));
    // 多选：勾选 O2JAM 与 BMS 时两者都通过。
    f.formats[0] = true;
    assert!(matches(&s, &f));
    // 尚未实现的 DJMAX / VOS 即使被勾选也不放行已有格式。
    f.formats[0] = false;
    f.formats[1] = false;
    f.formats[2] = true;
    assert!(!matches(&s, &f));
    f.formats[2] = false;
    f.formats[3] = true;
    assert!(!matches(&s, &f));
    // 全不选 = 不限制格式。
    f.formats[3] = false;
    assert!(matches(&s, &f));
    assert!(f.is_default());
    // clear() 复位格式复选。
    f.formats[0] = true;
    f.clear();
    assert!(f.formats.iter().all(|&b| !b));
}

#[test]
fn generated_chart_answers_the_song_format_checkbox() {
    // A generated .bms is physically SongFormat::Bms but stands for a song
    // in a no-chart library, whose virtual entry the list hides once charts
    // exist. The select list passes Song's index for it.
    let mut s = song("D:/app/assets/chart/RADIANT_5.bms", "RADIANT", [5, 0, 0], [true, false, false]);
    s.format = SongFormat::Bms;
    let as_song = SongFormat::Song.index();
    let mut f = SelectFilter::default();
    f.formats[as_song] = true; // 「歌曲」
    assert!(song_matches_as(&s, &f, "", as_song));
    // The parser-format classification is exactly what used to hide it.
    assert!(!song_matches(&s, &f, ""));
    // Classifying it as 歌曲 must not make it answer the BMS checkbox.
    f.formats[as_song] = false;
    f.formats[SongFormat::Bms.index()] = true;
    assert!(!song_matches_as(&s, &f, "", as_song));
    assert!(song_matches(&s, &f, ""));
    // No format checked = no restriction, either classification passes.
    f.clear();
    assert!(song_matches_as(&s, &f, "", as_song));
}

#[test]
fn bms_genre_maps_chinese_and_english_names() {
    // 中文名精确相等（去首尾空白）；不做中文子串匹配。
    assert_eq!(bms_genre(" 抒情 "), "抒情");
    assert_eq!(bms_genre("灵魂/R&B"), "灵魂/R&B");
    assert_eq!(bms_genre("电子舞曲"), "其他");
    // 英文别名：大小写不敏感、按子串包含。
    for (raw, want) in [
        ("Trance", "电子"),
        ("HARDCORE TECHNO", "电子"),
        ("Eurobeat / Drum And Bass", "电子"),
        ("J-POP ROCK", "摇滚"),
        ("Hip-Hop", "嘻哈"),
        ("R&B", "灵魂/R&B"),
        ("Soulful", "灵魂/R&B"),
        ("JAZZ", "爵士"),
        ("Funkot", "放克"),
        ("Symphonic", "古典"),
        ("Folk", "民族"),
    ] {
        assert_eq!(bms_genre(raw), want, "{raw}");
    }
    // 多个命中按 GENRES 顺序取第一个。
    assert_eq!(bms_genre("Soulful House"), "电子");
}

#[test]
fn every_format_displays_the_filename_with_extension() {
    // 歌曲信息里显示的文件名一律含扩展名，OJN 也不例外。
    let ojn = song("D:/Music/O2MA548.ojn", "花好月圆", [5, 12, 25], [true; 3]);
    assert_eq!(ojn.display_filename().as_ref(), "O2MA548.ojn");
    assert_eq!(ojn.file_stem(), "O2MA548");

    // BMS/BME/BML 共用 Bms 格式，.bmson 单独一个解析器；四种后缀都显示完整
    // 文件名以便区分同目录下的不同谱面。
    for (path, fmt) in [
        ("D:/Aragami/_Aragami_A.bml", SongFormat::Bms),
        ("D:/Aragami/_Gorigami.bme", SongFormat::Bms),
        ("D:/Aragami/_1_BAKA.bms", SongFormat::Bms),
        ("D:/Bmson/inf_fields_SPA.bmson", SongFormat::Bmson),
    ] {
        let mut s = song(path, "Aragami", [12, 0, 0], [true, false, false]);
        s.format = fmt;
        let want = PathBuf::from(path).file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(s.display_filename().as_ref(), want.as_str(), "{path}");
        // 排序 / 跳转锚点 / 文件名搜索不被显示口径牵动。
        assert_eq!(s.file_stem(), want.rsplit_once('.').unwrap().0);
    }
}

#[test]
fn file_name_search_ignores_the_extension() {
    let mut s = song("D:/Aragami/_Aragami_A.bml", "Aragami", [12, 0, 0], [true, false, false]);
    s.format = SongFormat::Bms;
    let mut f = SelectFilter { mode: SearchMode::File, ..Default::default() };
    // 显示的是 `_Aragami_A.bml`，但搜索只匹配文件名部分。
    f.search = "aragami_a".into();
    assert!(matches(&s, &f));
    f.search = ".bml".into();
    assert!(!matches(&s, &f));
    f.search = "aragami_a.bml".into();
    assert!(!matches(&s, &f));
    f.search = ".bme".into();
    assert!(!matches(&s, &f));
    // OJN 也是同一口径：显示 `O2MA548.ojn`，搜后缀不命中、搜主名命中。
    let ojn = song("D:/Music/O2MA548.ojn", "花好月圆", [5, 12, 25], [true; 3]);
    f.search = ".ojn".into();
    assert!(!matches(&ojn, &f));
    f.search = "o2ma548".into();
    assert!(matches(&ojn, &f));
    // 歌曲名模式不受影响。
    let mut f2 = SelectFilter { mode: SearchMode::Title, ..Default::default() };
    f2.search = "aragami".into();
    assert!(matches(&s, &f2));
}

#[test]
fn bms_genre_falls_back_to_other_and_closes_the_filter_loop() {
    for raw in ["", "J-POP", "VOCALOID", "発狂BMS", "Ren'ai"] {
        assert_eq!(bms_genre(raw), "其他", "{raw}");
    }
    // 归一化后的字符串必须能被流派复选精确命中。
    let mut s = song("D:/Music/a.bms", "A", [5, 12, 25], [true; 3]);
    s.format = SongFormat::Bms;
    s.genre = bms_genre("Trance").to_string();
    s.genre_display = "Trance".to_string(); // 归一化只进筛选值，显示仍是谱面原样
    assert_eq!(s.genre, "电子");
    assert_eq!(s.genre_display, "Trance");
    let mut f = SelectFilter::default();
    f.formats[1] = true;
    f.genres[3] = true; // 电子
    assert!(matches(&s, &f));
    f.genres[3] = false;
    f.genres[10] = true; // 其他
    assert!(!matches(&s, &f));
    s.genre = bms_genre("VOCALOID").to_string();
    assert_eq!(s.genre, "其他");
    assert!(matches(&s, &f));
}

#[test]
fn audio_key_identifies_the_same_background_music() {
    // 斜杠方向、目录前缀、大小写与定义顺序都不影响「同一批音源」判定。
    let a = audio_key(["sub\\Kick.ogg".into(), "Mdrd.mp3".into(), "SUB/Bass.OGG".into()]);
    let b = audio_key(["MDRD.MP3".into(), "sub/bass.ogg".into(), "sub/Kick.ogg".into()]);
    assert_eq!(a, b);
    assert_eq!(a, "bass.ogg|kick.ogg|mdrd.mp3");
    // 少一个音源就是另一首歌；空清单不参与聚合。
    let c = audio_key(["mdrd.mp3".into(), "sub/kick.ogg".into()]);
    assert_ne!(a, c);
    assert_eq!(audio_key(Vec::<String>::new()), "");
}
