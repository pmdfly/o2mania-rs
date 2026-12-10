//! Named song libraries, persisted beside the exe so the portable build
//! remembers the folders the player added in the GUI.
//!
//! One line per field (`N name` / `P path` / `E 1`) rather than a delimiter:
//! song folders in the wild contain spaces, Chinese characters, colons and
//! `=`, none of which need escaping here.

use std::fs;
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
    let name = "libraries.cfg";
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return dir.join(name);
        }
    }
    PathBuf::from(name)
}

pub fn serialize(libs: &[Library]) -> String {
    let mut out = String::from("# o2mania-rs song libraries\n");
    for l in libs {
        out.push_str("N ");
        out.push_str(&l.name);
        out.push('\n');
        out.push_str("P ");
        out.push_str(&l.path.to_string_lossy());
        out.push('\n');
        out.push_str("E ");
        out.push_str(if l.enabled { "1" } else { "0" });
        out.push('\n');
    }
    out
}

pub fn parse(text: &str) -> Vec<Library> {
    let mut libs = Vec::new();
    let mut cur: Option<Library> = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("N ") {
            if let Some(l) = cur.take() {
                if !l.path.as_os_str().is_empty() {
                    libs.push(l);
                }
            }
            cur = Some(Library { name: v.to_string(), path: PathBuf::new(), enabled: true });
        } else if let Some(v) = line.strip_prefix("P ") {
            if let Some(l) = cur.as_mut() {
                l.path = PathBuf::from(v);
            }
        } else if let Some(v) = line.strip_prefix("E ") {
            if let Some(l) = cur.as_mut() {
                l.enabled = v == "1";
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
    let mut libs = fs::read_to_string(config_path())
        .map(|text| parse(&text))
        .unwrap_or_default();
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

pub fn save(libs: &[Library]) -> std::io::Result<()> {
    fs::write(config_path(), serialize(libs))
}

/// One entry in the in-game folder picker. `Parent` is always the first row.
#[derive(Debug, Clone)]
pub enum BrowseItem {
    Parent,
    Dir(PathBuf),
}

pub fn browse(dir: &Path) -> Vec<BrowseItem> {
    let mut items = vec![BrowseItem::Parent];
    // At a filesystem root there is no parent to walk into, so Windows shows
    // its drives instead (that is how a second library on D: gets added).
    if dir.parent().is_none() {
        items.extend(drives().into_iter().map(BrowseItem::Dir));
    }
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
