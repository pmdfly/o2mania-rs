//! Replay library UI helpers: list, save, rename, export / import (songs and
//! charts included), zip packs and batch import with duplicate detection.
//!
//! The replay file itself is a deterministic input replay (`replay.rs`); this
//! module only moves files around and answers "is this song already here?".
//! Content fingerprints are computed only on the import / replay-open /
//! result-save paths, never inside `collect_songs` / `rescan` / the startup
//! chain.

use crate::game::{self, App};
use crate::library::{exe_dir, Library, LibraryKind};
use crate::replay::{self, ReplayFile, ResourceEntry};
use crate::songdb::SongEntry;
use crate::tags::song_files;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub const EXT: &str = "omr";
pub const MAX_ZIP_ENTRIES: usize = 100_000;
pub const MAX_ZIP_BYTES: u64 = 4 * 1024 * 1024 * 1024;

pub fn replay_dir() -> PathBuf { exe_dir().join("replay") }

/// Sendable snapshot for the import worker: dedup needs the song list and the
/// enabled libraries, but never the audio device or the whole `App`.
#[derive(Clone, Default)]
pub struct ImportCtx {
    pub songs: Vec<SongEntry>,
    pub libraries: Vec<Library>,
}

pub fn ctx(app: &App) -> ImportCtx {
    ImportCtx { songs: app.songs.clone(), libraries: app.libraries.clone() }
}

#[derive(Debug, Clone)]
pub struct ReplayRow {
    pub path: PathBuf,
    pub display_name: String,
    pub player_name: String,
    pub file: ReplayFile,
    /// Chart identity could not be resolved in the enabled libraries.
    pub missing: bool,
}

/// Read the replay directory on replay-related actions only, never in
/// `App::new` / `rescan` / the startup chain.
pub fn scan(app: &App) -> Vec<ReplayRow> {
    let dir = replay_dir();
    let Ok(rd) = fs::read_dir(&dir) else { return Vec::new() };
    let mut out: Vec<ReplayRow> = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some(EXT) { continue; }
        let Ok(bytes) = fs::read(&p) else { continue };
        // A modified / unsupported file is refused with a notice, not shown.
        let Ok(f) = replay::decode(&bytes) else { continue };
        let title = chart_title(app, &f);
        let difficulty = (f.env[0].format == 0)
            .then(|| replay::difficulty_label(f.env[0].difficulty));
        let display_name = if f.display_name.is_empty() {
            replay::default_display_name(
                &title, difficulty, level_of(&f),
                f.env[0].lane_count as u32,
                replay::judge_mode_label(f.env[0].result.judge_mode),
                replay::judge_diff_label(f.env[0].result.judge_difficulty),
                f.env[0].result.score, &f.player_name,
            )
        } else { f.display_name.clone() };
        let missing = !chart_present(app, &f);
        out.push(ReplayRow {
            path: p, display_name, player_name: f.player_name.clone(), file: f, missing,
        });
    }
    out.sort_by(|a, b| b.file.created_unix_ms.cmp(&a.file.created_unix_ms));
    out
}

fn level_of(f: &ReplayFile) -> u32 { f.env[0].level as u32 }

fn chart_title(app: &App, f: &ReplayFile) -> String {
    let rel = Path::new(&f.chart.rel_path);
    for s in &app.songs {
        if s.path.ends_with(rel) { return s.title.clone(); }
    }
    rel.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

/// Resolve the chart by its recorded relative path under each enabled
/// library, then compare size and fingerprint. The branch arrangement is not
/// part of this check: `env.random_seed` / `env.random_perm` reproduce it.
pub fn chart_present(app: &App, f: &ReplayFile) -> bool {
    let rel = Path::new(&f.chart.rel_path);
    if rel.is_absolute() || f.chart.rel_path.contains("..") { return false; }
    for lib in app.libraries.iter().filter(|l| l.enabled) {
        let root = crate::library::resolve(&lib.path);
        let p = root.join(rel);
        if let Ok(md) = fs::metadata(&p) {
            if md.len() == f.chart.size && partial_fingerprint(&p) == f.chart.fingerprint {
                return true;
            }
            // Same resolved relative path but different bytes: prefer the
            // content mismatch to a silent substitute chart.
            if md.len() == f.chart.size { return false; }
        }
    }
    false
}

/// Small, cheap content fingerprint: size + CRC32 of the head and tail 4 KiB.
/// It replaces "copy and rescan a large file" for dedup; it is not a signature.
pub fn partial_fingerprint(p: &Path) -> [u8; 16] {
    let mut out = [0u8; 16];
    let Ok(md) = fs::metadata(p) else { return out };
    out[..8].copy_from_slice(&md.len().to_le_bytes());
    let Ok(mut f) = fs::File::open(p) else { return out };
    let mut head = [0u8; 4096];
    let n = f.read(&mut head).unwrap_or(0);
    let c = replay::crc32(&head[..n]);
    out[8..12].copy_from_slice(&c.to_le_bytes());
    if md.len() > 4096 {
        use std::io::Seek;
        let _ = f.seek(std::io::SeekFrom::End(-4096));
        let mut tail = [0u8; 4096];
        let n = f.read(&mut tail).unwrap_or(0);
        let c = replay::crc32(&tail[..n]);
        out[12..16].copy_from_slice(&c.to_le_bytes());
    }
    out
}

/// Generated filename; the display name never touches it.
pub fn save(file: &ReplayFile) -> Result<PathBuf, String> {
    let dir = replay_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("无法创建回放目录: {e}"))?;
    let title = Path::new(&file.chart.rel_path)
        .file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let safe: String = title.chars().map(|c| match c {
        '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_', _ => c,
    }).collect();
    let id = replay::crc32(&replay::encode(file).map_err(|e| e.to_string())?);
    let name = format!("{safe}_{}_{id:08x}.{EXT}", file.created_unix_ms);
    let p = dir.join(name);
    let bytes = replay::encode(file).map_err(|e| e.to_string())?;
    fs::write(&p, bytes).map_err(|e| format!("无法保存回放: {e}"))?;
    Ok(p)
}

pub fn rename(path: &Path, display: &str, player: &str) -> Result<(), String> {
    let b = fs::read(path).map_err(|e| e.to_string())?;
    // Playback identity is unchanged: content_id excludes the two names.
    let fresh = replay::rename_replay(&b, display, player).map_err(|e| e.to_string())?;
    fs::write(path, fresh).map_err(|e| e.to_string())
}

pub fn delete(paths: &[PathBuf]) {
    for p in paths { let _ = fs::remove_file(p); }
}

/// Export selected replays. With `with_resources` the songs' files are copied
/// via `export_songs` (safe names + `_2` avoidance) and each exported replay
/// gets ONLY its own song's resources in its manifest, so importing a single
/// replay never drags in the other songs of the same export batch.
pub fn export_replays(app: &App, rows: &[&ReplayRow], dest: &Path,
                      with_resources: bool) -> Result<usize, String> {
    fs::create_dir_all(dest).map_err(|e| format!("无法创建导出目录: {e}"))?;
    let mut n = 0;
    // (exported copy, folder of the song this replay belongs to)
    let mut targets: Vec<(PathBuf, Option<String>)> = Vec::new();
    let row_idx: Vec<Option<usize>> = rows.iter().map(|r| {
        let rel = Path::new(&r.file.chart.rel_path);
        app.songs.iter().position(|s| s.path.ends_with(rel))
    }).collect();
    let folders = game::export_folder_names(
        app, &row_idx.iter().flatten().copied().collect::<Vec<_>>());
    let folder_of = |i: usize| folders.iter().find(|(k, _)| *k == i)
        .map(|(_, f)| f.clone());
    for (r, idx) in rows.iter().zip(row_idx.iter()) {
        let Some(name) = r.path.file_name() else { continue };
        let target = unique_path(&dest.join(name));
        fs::copy(&r.path, &target).map_err(|e| format!("复制回放失败: {e}"))?;
        targets.push((target, (*idx).and_then(folder_of)));
        n += 1;
    }
    if with_resources {
        let indices: Vec<usize> = row_idx.iter().flatten().copied().collect();
        let _ = game::export_songs(app, dest, &indices);
        let mut entries: Vec<ResourceEntry> = Vec::new();
        collect_resources(dest, dest, &mut entries);
        // The program is the only writer of a replay; rewriting the exported
        // copy refreshes its CRC and leaves the installed filename untouched.
        for (target, folder) in &targets {
            let bytes = fs::read(target).map_err(|e| e.to_string())?;
            let Ok(mut f) = replay::decode(&bytes) else { continue };
            let prefix = folder.as_ref().map(|x| format!("{x}/"));
            f.resources = entries.iter().filter(|e| prefix.as_ref()
                .map_or(false, |p| e.rel_path.starts_with(p.as_str()))).cloned().collect();
            let fresh = replay::encode(&f).map_err(|e| e.to_string())?;
            fs::write(target, fresh).map_err(|e| e.to_string())?;
        }
    }
    Ok(n)
}

/// Walk the song subdirectories under `root` and record every regular file as
/// a path relative to `root`. Top-level files are the exported replay copies
/// (and anything else the user already had there), not song resources.
fn collect_resources(root: &Path, dir: &Path, out: &mut Vec<ResourceEntry>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_resources(root, &p, out);
            continue;
        }
        if dir == root { continue; }
        let Ok(md) = fs::metadata(&p) else { continue };
        let Ok(rel) = p.strip_prefix(root) else { continue };
        let mtime_ns = md.modified().ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos().min(u64::MAX as u128) as u64);
        out.push(ResourceEntry {
            rel_path: rel.to_string_lossy().replace('\\', "/"),
            size: md.len(), mtime_ns,
        });
    }
}

fn unique_path(p: &Path) -> PathBuf {
    if !p.exists() { return p.to_path_buf() }
    let stem = p.file_stem().unwrap_or_default().to_string_lossy();
    let ext = p.extension().and_then(|x| x.to_str()).unwrap_or("");
    for i in 2..1000 {
        let q = p.with_file_name(format!("{stem}_{i}.{ext}"));
        if !q.exists() { return q }
    }
    p.to_path_buf()
}

// ---------- five-kind dedup ----------

/// True when an import package is already covered by an enabled library.
/// Order: path_under -> size vector -> partial fingerprint for the few
/// same-size candidates left. Returns the existing song's index.
pub fn find_duplicate(ctx: &ImportCtx, files: &[PathBuf]) -> Option<usize> {
    for p in files {
        for lib in ctx.libraries.iter().filter(|l| l.enabled) {
            if game::path_under(&lib.path, p) { return ctx.songs.iter()
                .position(|s| s.path == *p || song_files(s).contains(p)); }
        }
    }
    let sizes: Vec<u64> = files.iter().filter_map(|p| fs::metadata(p).ok().map(|m| m.len())).collect();
    if sizes.is_empty() { return None }
    for (i, s) in ctx.songs.iter().enumerate() {
        let sf = song_files(s);
        let ss: Vec<u64> = sf.iter().filter_map(|p| fs::metadata(p).ok().map(|m| m.len())).collect();
        if ss != sizes { continue }               // cheap change key
        let a = sf.first().map(|p| partial_fingerprint(p)).unwrap_or_default();
        let b = files.first().map(|p| partial_fingerprint(p)).unwrap_or_default();
        if a == b { return Some(i) }
    }
    None
}

// ---------- zip as a transport container ----------

/// Unpack a store/deflate zip into `import_tmp/<id>/`. Checks entry and size
/// caps up front, then rejects path traversal, absolute paths, nested zips
/// and encrypted entries before each individual write; a refusal removes the
/// staging tree. The id is a CRC32 of the zip path, so re-importing the same
/// pack reuses and clears its staging directory.
pub fn unzip(path: &Path) -> Result<PathBuf, String> {
    let f = fs::File::open(path).map_err(|e| format!("无法打开压缩包: {e}"))?;
    let mut ar = zip::ZipArchive::new(f).map_err(|e| format!("压缩包格式不支持: {e}"))?;
    if ar.len() > MAX_ZIP_ENTRIES { return Err("压缩包条目过多".into()) }
    // Saturating: a crafted central directory can claim sizes whose plain u64
    // sum wraps past the cap.
    let total = (0..ar.len()).filter_map(|i| ar.by_index(i).ok().map(|x| x.size()))
        .fold(0u64, |a, b| a.saturating_add(b));
    if total > MAX_ZIP_BYTES { return Err("压缩包体积过大".into()) }
    let id = format!("{:08x}", replay::crc32(path.to_string_lossy().as_bytes()));
    let dest = exe_dir().join("import_tmp").join(id);
    let _ = fs::remove_dir_all(&dest);
    fs::create_dir_all(&dest).map_err(|e| format!("无法创建临时目录: {e}"))?;
    // A refused entry must not leave a half-unpacked staging tree behind.
    let unpacked: Result<(), String> = (|| {
        for i in 0..ar.len() {
            let mut e = ar.by_index(i).map_err(|e| format!("读取压缩包条目失败: {e}"))?;
            if e.encrypted() { return Err("不支持加密压缩包".into()) }
            let raw_name = e.name_raw();
            let name = decode_zip_name(raw_name, e.is_dir());
            if name.contains("..") || name.starts_with('/') || name.starts_with('\\')
                || name.contains(':') || name.to_lowercase().ends_with(".zip") {
                return Err("压缩包含不安全路径".into())
            }
            let out = dest.join(&name);
            if !game::path_under(&dest, &out) { return Err("压缩包路径越界".into()) }
            if e.is_dir() {
                fs::create_dir_all(&out).map_err(|e| e.to_string())?;
                continue;
            }
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            // Do not preallocate from the declared (untrusted) size: a 4 GiB
            // entry would allocate before a single byte is decompressed.
            let mut buf = Vec::with_capacity((e.size() as usize).min(8 * 1024 * 1024));
            e.read_to_end(&mut buf).map_err(|e| e.to_string())?;
            if buf.len() as u64 > MAX_ZIP_BYTES { return Err("压缩包体积过大".into()) }
            fs::write(&out, buf).map_err(|e| e.to_string())?;
        }
        Ok(())
    })();
    if unpacked.is_err() { let _ = fs::remove_dir_all(&dest); }
    unpacked?;
    Ok(dest)
}

/// Windows Explorer usually sets the UTF-8 flag; when it does not, the bytes
/// are GBK/CP936. Try UTF-8, then GBK, never invent a filename.
fn decode_zip_name(raw: &[u8], is_dir: bool) -> String {
    let s = if let Ok(u) = std::str::from_utf8(raw) {
        u.to_string()
    } else {
        let (g, _, bad) = encoding_rs::GBK.decode(raw);
        if bad { String::from_utf8_lossy(raw).into_owned() } else { g.into_owned() }
    };
    let mut out = s.replace('\\', "/");
    if is_dir && !out.ends_with('/') { out.push('/') }
    out
}

// ---------- batch import ----------

#[derive(Debug, Clone, Default)]
pub struct ImportOutcome {
    pub replays: usize,
    pub songs: usize,
    pub duplicates: Vec<String>,
    /// Paths of the skipped duplicates, for the aggregated "continue" answer.
    pub duplicate_items: Vec<PathBuf>,
    pub errors: Vec<String>,
}

/// `force=true` imports duplicate song folders under the `_2` rule (the
/// "continue" answer); `force=false` skips them. Replay files themselves are
/// always deduplicated by content, independent of `force`.
pub fn import_batch(ctx: &ImportCtx, items: &[PathBuf], target: &Path,
                    force: bool, counter: Option<&std::sync::Arc<std::sync::atomic::AtomicUsize>>)
    -> ImportOutcome {
    use std::sync::atomic::Ordering::Relaxed;
    let mut out = ImportOutcome::default();
    let mut queue: Vec<PathBuf> = items.to_vec();
    queue.reverse();
    let mut guard = 0;
    while let Some(p) = queue.pop() {
        guard += 1;
        if let Some(c) = counter { c.fetch_add(1, Relaxed); }
        if guard > 10_000 { out.errors.push("批量条目过多".into()); break }
        let ext = p.extension().and_then(|x| x.to_str()).unwrap_or("").to_ascii_lowercase();
        if ext == "zip" {
            match unzip(&p) {
                Ok(dir) => {
                    if let Ok(rd) = fs::read_dir(&dir) {
                        for e in rd.flatten() { queue.push(e.path()); }
                    }
                }
                Err(e) => out.errors.push(e),
            }
            continue;
        }
        if ext == EXT {
            let bytes = match fs::read(&p) {
                Ok(b) => b,
                Err(e) => { out.errors.push(format!("回放读取失败: {e}")); continue }
            };
            // Verify structure + checksum before any copy, then dedup by
            // content (an identical replay is never duplicated).
            let f = match replay::decode(&bytes) {
                Ok(f) => f,
                Err(e) => { out.errors.push(format!("回放导入失败: {e}")); continue }
            };
            let rd = replay_dir();
            let _ = fs::create_dir_all(&rd);
            let already = fs::read_dir(&rd).ok().into_iter().flatten().flatten()
                .any(|e| fs::read(e.path()).ok().as_deref() == Some(bytes.as_slice()));
            if !already {
                let dst = unique_path(&rd.join(p.file_name().unwrap_or_default()));
                if let Err(e) = fs::write(&dst, &bytes) {
                    out.errors.push(format!("回放保存失败: {e}"));
                    continue;
                }
            }
            // Resource manifest pairs by relative path, never by guessed name.
            // Resources accompanying a replay dedup silently; song folders
            // themselves are offered the one aggregated prompt afterwards.
            if !f.resources.is_empty() {
                let root = p.parent().unwrap_or(target);
                for r in &f.resources {
                    let rp = root.join(&r.rel_path);
                    if !rp.is_file() || find_duplicate(ctx, &[rp.clone()]).is_some() { continue }
                    let dst = target.join(&r.rel_path);
                    if let Some(par) = dst.parent() { let _ = fs::create_dir_all(par); }
                    let _ = fs::copy(&rp, &dst);
                }
            }
            out.replays += 1;
            continue;
        }
        if p.is_dir() {
            let Ok(rd) = fs::read_dir(&p) else { continue };
            let files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|x| x.is_file()).collect();
            if files.is_empty() { continue }
            let dup = find_duplicate(ctx, &files);
            if dup.is_some() && !force {
                out.duplicates.push(p.file_name().unwrap_or_default().to_string_lossy().into_owned());
                out.duplicate_items.push(p.clone());
                continue;
            }
            let name = p.file_name().unwrap_or_default();
            let dst = unique_path(&target.join(name));
            if let Err(e) = copy_tree(&p, &dst) {
                out.errors.push(format!("歌曲导入失败: {e}"));
                continue;
            }
            // Absolute declarations in generated charts must be relativised.
            relativise_generated(&dst);
            out.songs += 1;
        }
    }
    out
}

fn copy_tree(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for e in fs::read_dir(src).map_err(|e| e.to_string())?.flatten() {
        let p = e.path();
        let q = dst.join(e.file_name());
        if p.is_dir() { copy_tree(&p, &q)?; }
        else { fs::copy(&p, &q).map_err(|e| e.to_string())?; }
    }
    Ok(())
}

/// `export_songs` already does this for exports; imports need the same step or
/// every copied generated chart would look unique (absolute `#WAV01`).
fn relativise_generated(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("bms") { continue }
        let Ok(text) = fs::read_to_string(&p) else { continue };
        let fixed = crate::chartgen::relative_declarations(&text);
        if fixed != text { let _ = fs::write(&p, fixed); }
    }
}

/// Create or reuse a library for song import. `dir` already exists on disk.
pub fn ensure_library(app: &mut App, dir: &Path, kind: LibraryKind) -> bool {
    if let Some(l) = app.libraries.iter_mut().find(|l| game::path_under(&l.path, dir)) {
        if !l.enabled { l.enabled = true; }
        return false;
    }
    let mut l = Library::new(dir.to_path_buf());
    l.kind = kind;
    app.libraries.push(l);
    true
}
