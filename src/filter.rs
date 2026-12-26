//! Pure song-select filter rules. This lives in the feature-free core so the
//! headless `cargo test --no-default-features` run covers the search and
//! filtering behaviour without a window or an audio device.

use crate::ojn::{Difficulty, OjnHeader, GENRE_COUNT};
use crate::songdb::{SongEntry, FORMAT_COUNT};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchMode {
    /// Match the .ojn file name.
    File,
    /// Match the decoded song title.
    Title,
    Both,
}

impl SearchMode {
    pub fn label(self) -> &'static str {
        match self {
            SearchMode::File => "文件名",
            SearchMode::Title => "歌曲名",
            SearchMode::Both => "两者",
        }
    }

    pub fn next(self) -> Self {
        match self {
            SearchMode::File => SearchMode::Title,
            SearchMode::Title => SearchMode::Both,
            SearchMode::Both => SearchMode::File,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectFilter {
    /// Checkbox per difficulty, indexed by `Difficulty::index()`.
    /// A song passes when ANY checked difficulty has a note section whose
    /// Level is in range. Unchecking all means "no difficulty restriction"
    /// (all three are considered), so the list can never dead-end on an empty
    /// checkbox set.
    pub difficulties: [bool; 3],
    /// Inclusive level range; 0..99 with 99 meaning "no upper bound".
    pub level_min: u16,
    pub level_max: u16,
    /// Checkbox per chart format, indexed by `songdb::FORMAT_NAMES`.
    /// No checked format means "no format restriction"; checked ones are OR'ed.
    /// All five boxes are enabled (`FORMAT_IMPLEMENTED == FORMAT_COUNT`);
    /// the no-chart "song" entry is built by `tags::song_entry`.
    pub formats: [bool; FORMAT_COUNT],
    /// Checkbox per genre, indexed by `OjnHeader::GENRES`.
    /// No checked genre means "no genre restriction"; checked genres are OR'ed.
    pub genres: [bool; GENRE_COUNT],
    pub search: String,
    pub mode: SearchMode,
}

impl Default for SelectFilter {
    fn default() -> Self {
        Self {
            difficulties: [true, true, true],
            level_min: 0,
            level_max: 99,
            formats: [false; FORMAT_COUNT],
            genres: [false; GENRE_COUNT],
            search: String::new(),
            mode: SearchMode::Both,
        }
    }
}

impl SelectFilter {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn is_default(&self) -> bool {
        self.difficulties.iter().all(|&b| b)
            && self.level_min == 0
            && self.level_max == 99
            && self.formats.iter().all(|&b| !b)
            && self.genres.iter().all(|&b| !b)
            && self.search.is_empty()
    }
}

pub fn level_matches(v: u16, f: &SelectFilter) -> bool {
    v >= f.level_min && (f.level_max >= 99 || v <= f.level_max)
}

/// `q` must already be trimmed and lower-cased by the caller. Disabled
/// libraries are excluded earlier, when the song list is collected.
pub fn song_matches(s: &SongEntry, f: &SelectFilter, q: &str) -> bool {
    song_matches_as(s, f, q, s.format.index())
}

/// Same as `song_matches`, but the format checkbox is chosen by `format_idx`.
/// The select list uses this for generated charts: they are written as `.bms`
/// into `assets/chart`, yet they stand for a song in a no-chart library, so
/// they must answer the 「歌曲」 checkbox rather than 「BMS」. `filter` is part
/// of the headless core and cannot name `chartgen`, so the caller does the
/// classification and passes the index in.
pub fn song_matches_as(s: &SongEntry, f: &SelectFilter, q: &str, format_idx: usize) -> bool {
    if f.formats.iter().any(|&b| b) && !f.formats[format_idx] {
        return false;
    }
    if f.genres.iter().any(|&b| b) {
        let idx = OjnHeader::GENRES.iter().position(|&g| g == s.genre.as_str());
        if !idx.map(|i| f.genres[i]).unwrap_or(false) {
            return false;
        }
    }
    let any_checked = f.difficulties.iter().any(|&b| b);
    let lv_ok = Difficulty::ALL.iter().any(|&d| {
        let considered = !any_checked || f.difficulties[d.index()];
        considered && s.has(d) && level_matches(s.level(d), f)
    });
    if !lv_ok {
        return false;
    }
    if q.is_empty() {
        return true;
    }
    // 只搜文件名部分，不含扩展名；显示用的 `display_filename()` 另带后缀。
    let file = s.file_stem().to_lowercase();
    let title = s.title.to_lowercase();
    match f.mode {
        SearchMode::File => file.contains(q),
        SearchMode::Title => title.contains(q),
        SearchMode::Both => file.contains(q) || title.contains(q),
    }
}
