//! Pure song-select filter rules. This lives in the feature-free core so the
//! headless `cargo test --no-default-features` run covers the search and
//! filtering behaviour without a window or an audio device.

use crate::ojn::{Difficulty, OjnHeader};
use crate::songdb::SongEntry;
use std::path::Path;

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

#[derive(Debug, Clone)]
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
    /// `None` = all genres; `Some(i)` = `OjnHeader::GENRES[i]`.
    pub genre: Option<usize>,
    /// Index into `App::libraries`; `None` = all libraries.
    pub library: Option<usize>,
    pub search: String,
    pub mode: SearchMode,
}

impl Default for SelectFilter {
    fn default() -> Self {
        Self {
            difficulties: [true, true, true],
            level_min: 0,
            level_max: 99,
            genre: None,
            library: None,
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
            && self.genre.is_none()
            && self.library.is_none()
            && self.search.is_empty()
    }
}

pub fn level_matches(v: u16, f: &SelectFilter) -> bool {
    v >= f.level_min && (f.level_max >= 99 || v <= f.level_max)
}

/// `q` must already be trimmed and lower-cased by the caller. `lib_path` is
/// the resolved path of the selected library, if any.
pub fn song_matches(s: &SongEntry, f: &SelectFilter, lib_path: Option<&Path>, q: &str) -> bool {
    if let Some(p) = lib_path {
        if !s.path.starts_with(p) {
            return false;
        }
    }
    if let Some(g) = f.genre {
        if OjnHeader::GENRES.get(g).copied() != Some(s.genre.as_str()) {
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
    let file = s.file_stem().to_lowercase();
    let title = s.title.to_lowercase();
    match f.mode {
        SearchMode::File => file.contains(q),
        SearchMode::Title => title.contains(q),
        SearchMode::Both => file.contains(q) || title.contains(q),
    }
}
