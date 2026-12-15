//! Named song libraries, stored as `[曲库.N]` sections in `settings.ini`
//! alongside the `[设置]` section, so the portable build has one config file.
//!
//! One `key = value` line per field. Splitting on the first `=` (and keeping
//! the rest of the line verbatim for `path`) means song folders with spaces,
//! Chinese characters, colons, `=` and `;` all survive unchanged.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Library {
    pub name: String,
    pub path: PathBuf,
    pub enabled: bool,
}

impl Library {
    /// The default name is the folder's own name.
    pub fn new(path: PathBuf) -> Self {
        let name = folder_name(&path);
        Self { name, path, enabled: true }
    }
}

pub fn folder_name(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

pub fn config_path() -> PathBuf {
    crate::settings::path()
}

/// exe 所在目录（= settings.ini 所在目录），相对路径一律按它解析。
pub fn exe_dir() -> PathBuf {
    config_path()
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

/// `[曲库.1]`, `[曲库.2]`, ... one section per library, in list order.
pub fn serialize(libs: &[Library]) -> String {
    let mut out = String::new();
    for (i, l) in libs.iter().enumerate() {
        out.push_str(&format!("\n[曲库.{}]\n", i + 1));
        out.push_str("name = ");
        out.push_str(&l.name);
        out.push('\n');
        out.push_str("path = ");
        out.push_str(&l.path.to_string_lossy());
        out.push('\n');
        out.push_str(&format!("enabled = {}\n", if l.enabled { 1 } else { 0 }));
    }
    out
}

/// `D:/O2Jam` is absolute on Windows but not on a Linux test host; keep it
/// verbatim so the ini round-trips identically everywhere.
pub fn is_abs_path(p: &Path) -> bool {
    if p.is_absolute() {
        return true;
    }
    let b = p.to_string_lossy();
    let b = b.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':'
        && (b[2] == b'/' || b[2] == b'\\')
}

/// Only `[曲库.*]` sections are read: the same file also holds `[设置]`.
pub fn parse(text: &str) -> Vec<Library> {
    let mut libs = Vec::new();
    let mut cur: Option<Library> = None;
    let mut in_lib = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            if let Some(l) = cur.take() {
                if !l.path.as_os_str().is_empty() {
                    libs.push(l);
                }
            }
            in_lib = t.starts_with("[曲库.");
            if in_lib {
                cur = Some(Library { name: String::new(), path: PathBuf::new(), enabled: true });
            }
            continue;
        }
        if !in_lib || t.starts_with(';') || t.starts_with('#') {
            continue;
        }
        // The whole rest of the line is the value, so '=' and ';' in a
        // folder name or path are never mistaken for syntax.
        if let Some((k, rest)) = t.split_once('=') {
            let k = k.trim();
            let v = rest.trim_start();
            if let Some(l) = cur.as_mut() {
                match k {
                    "name" => l.name = v.to_string(),
                    "path" => {
                        let p = PathBuf::from(v);
                        // 相对路径按 settings.ini 所在目录（= exe 目录）解析，
                        // 这样便携包整体挪动后曲库仍然可用。
                        l.path = if is_abs_path(&p) { p } else { exe_dir().join(p) };
                    }
                    "enabled" => l.enabled = v.trim() == "1",
                    _ => {}
                }
            }
        }
    }
    if let Some(l) = cur {
        if !l.path.as_os_str().is_empty() {
            libs.push(l);
        }
    }
    libs
}

/// The bundled default folder is always one of the libraries, so a fresh
/// install has a playable demo song before the player adds anything.
pub fn load(default_dir: &Path) -> Vec<Library> {
    let mut libs = crate::settings::load_bundle().1;
    if libs.is_empty() {
        libs.push(Library::new(default_dir.to_path_buf()));
    }
    let mut dirty = !config_path().is_file();
    if !libs.iter().any(|l| l.path == default_dir) {
        libs.push(Library::new(default_dir.to_path_buf()));
        dirty = true;
    }
    if dirty {
        let _ = save(&libs);
    }
    libs
}

/// Write the whole file, preserving the settings half that lives beside it.
pub fn save(libs: &[Library]) -> io::Result<()> {
    let s = crate::settings::parse(&crate::settings::file_text());
    crate::settings::save_bundle(&s, libs)
}

/// One entry in the in-game folder picker. `Parent` is always the first row.
#[derive(Debug, Clone)]
pub enum BrowseItem {
    Parent,
    Dir(PathBuf),
}

/// `drives_view` is the virtual root of the picker: Windows shows only the
/// drives there, with no dead ".." row and no folders from the current drive.
/// Entering a drive clears it, so `browse(C:\)` then lists real subfolders.
pub fn browse(dir: &Path, drives_view: bool) -> Vec<BrowseItem> {
    if drives_view {
        let ds = drives();
        if !ds.is_empty() {
            return ds.into_iter().map(BrowseItem::Dir).collect();
        }
    }
    let mut items = vec![BrowseItem::Parent];
    if let Ok(rd) = fs::read_dir(dir) {
        let mut subs: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        subs.sort();
        items.extend(subs.into_iter().map(BrowseItem::Dir));
    }
    items
}

#[cfg(target_os = "windows")]
fn drives() -> Vec<PathBuf> {
    (b'A'..=b'Z')
        .map(|c| PathBuf::from(format!("{}:\\", c as char)))
        .filter(|p| p.is_dir())
        .collect()
}

#[cfg(not(target_os = "windows"))]
fn drives() -> Vec<PathBuf> {
    Vec::new()
}
