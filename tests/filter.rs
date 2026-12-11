//! The song-select filter rules are pure data logic, so they are checked in
//! the headless test run: `cargo test --no-default-features`.

use o2mania_rs::filter::{song_matches, SearchMode, SelectFilter};
use o2mania_rs::ojn::Difficulty;
use o2mania_rs::songdb::SongEntry;
use std::path::{Path, PathBuf};

fn song(path: &str, title: &str, levels: [u16; 3], sections: [bool; 3]) -> SongEntry {
    SongEntry {
        path: PathBuf::from(path),
        ojm_path: PathBuf::from(path).with_extension("ojm"),
        library: "Music".into(),
        title: title.into(),
        artist: "Someone".into(),
        noter: "N".into(),
        genre: "抒情".into(),
        bpm: 130.0,
        levels,
        durations_s: [100, 100, 100],
        sections,
        encrypted: false,
    }
}

fn matches(s: &SongEntry, f: &SelectFilter) -> bool {
    let q = f.search.trim().to_lowercase();
    song_matches(s, f, None, &q)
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
fn library_filter_is_path_based() {
    let s = song("D:/O2Jam/Music/a.ojn", "A", [5, 12, 25], [true; 3]);
    let f = SelectFilter::default();
    assert!(song_matches(&s, &f, Some(Path::new("D:/O2Jam/Music")), ""));
    assert!(!song_matches(&s, &f, Some(Path::new("D:/Other")), ""));
}

#[test]
fn clear_resets_and_mode_cycles() {
    let mut f = SelectFilter::default();
    f.difficulties = [false, true, false];
    f.level_min = 30;
    f.level_max = 40;
    f.library = Some(2);
    f.search = "abc".into();
    f.genre = Some(1);
    assert!(!f.is_default());
    f.clear();
    assert!(f.is_default());
    assert!(f.difficulties.iter().all(|&b| b));
    assert_eq!(f.mode, SearchMode::Both);
    assert!(f.genre.is_none());

    let m = SearchMode::Both.next();
    assert_eq!(m, SearchMode::File);
    assert_eq!(m.next(), SearchMode::Title);
    assert_eq!(m.next().next(), SearchMode::Both);
    assert_eq!(SearchMode::File.label(), "文件名");
    assert_eq!(SearchMode::Title.label(), "歌曲名");
    assert_eq!(SearchMode::Both.label(), "两者");
}

#[test]
fn genre_filter_matches_the_chinese_genre_name() {
    let s = song("D:/Music/a.ojn", "A", [5, 12, 25], [true; 3]);
    let mut f = SelectFilter::default();
    f.genre = Some(0); // 抒情
    assert!(matches(&s, &f));
    f.genre = Some(2); // 舞曲
    assert!(!matches(&s, &f));
    f.genre = None;
    assert!(matches(&s, &f));
}
