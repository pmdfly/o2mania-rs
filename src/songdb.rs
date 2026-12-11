//! Song library scan. Reads only the 300-byte header of each OJN, so a large
//! O2Jam `Music/` folder costs almost nothing.

use crate::ojn::{Difficulty, OjnFile};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct SongEntry {
    pub path: PathBuf,
    pub ojm_path: PathBuf,
    /// Name of the library this song came from (shown in the song list).
    pub library: String,
    pub title: String,
    pub artist: String,
    pub noter: String,
    pub genre: String,
    pub bpm: f32,
    pub levels: [u16; 3],
    pub durations_s: [u32; 3],
    pub sections: [bool; 3],
    pub encrypted: bool,
}

impl SongEntry {
    pub fn level(&self, d: Difficulty) -> u16 {
        self.levels[d.index()]
    }

    pub fn has(&self, d: Difficulty) -> bool {
        self.sections[d.index()]
    }

    /// 列表里显示的「文件名」：.ojn 的主文件名，不含扩展名。
    pub fn file_stem(&self) -> String {
        self.path
            .file_stem()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// 该难度的曲长（秒），用于列表显示。
    pub fn duration_s(&self, d: Difficulty) -> u32 {
        self.durations_s[d.index()]
    }
}

fn resolve_ojm(ojn_path: &Path, declared: &str) -> PathBuf {
    let parent = ojn_path.parent().unwrap_or_else(|| Path::new("."));
    if !declared.trim().is_empty() {
        let candidate = parent.join(declared.trim());
        if candidate.is_file() {
            return candidate;
        }
    }
    let fallback = ojn_path.with_extension("ojm");
    if fallback.is_file() {
        return fallback;
    }
    parent.join(declared.trim())
}

fn from_file(path: &Path, library: &str) -> Option<SongEntry> {
    let ojn = OjnFile::load(path).ok()?;
    let h = &ojn.header;
    let mut sections = [false; 3];
    for d in Difficulty::ALL {
        sections[d.index()] = h.has_section(d) || h.note_counts[d.index()] > 0;
    }
    Some(SongEntry {
        path: path.to_path_buf(),
        ojm_path: resolve_ojm(path, &h.ojm_file),
        library: library.to_string(),
        title: if h.title.is_empty() {
            path.file_stem()?.to_string_lossy().into_owned()
        } else {
            h.title.clone()
        },
        artist: h.artist.clone(),
        noter: h.noter.clone(),
        genre: h.genre_name().to_string(),
        bpm: h.bpm,
        levels: h.levels,
        durations_s: h.durations_s,
        sections,
        encrypted: ojn.encrypted,
    })
}

fn walk(dir: &Path, depth: usize, library: &str, out: &mut Vec<SongEntry>) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            walk(&p, depth + 1, library, out);
        } else if p.extension().and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("ojn"))
            .unwrap_or(false)
        {
            if let Some(song) = from_file(&p, library) {
                out.push(song);
            }
        }
    }
}

pub fn scan(dir: &Path, library: &str) -> Vec<SongEntry> {
    let mut songs = Vec::new();
    walk(dir, 0, library, &mut songs);
    songs.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
    songs
}
