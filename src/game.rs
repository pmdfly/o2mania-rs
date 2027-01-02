//! Game state machine: song select -> play -> results.
//!
//! The clock is a monotonic `Instant` shared by visuals and audio triggers;
//! The in-game offset setting shifts it as a whole, which is the usual way to
//! calibrate a rhythm game without a device-latency API.

use crate::audio::{AudioEngine, AudioPrep};
use crate::bga_gpu::{BgaWorker, GpuBgaFrame, GpuBlend, GpuQuad, GpuSprite};
#[cfg(windows)]
use crate::bga_gpu::{VideoLayer, VideoPlanes};
use crate::bms::{BgaTimeline, BmsFile};
#[cfg(windows)]
use crate::bms::VIDEOFILE_ID;
use crate::bmson::BmsonFile;
use crate::chart::{AutoSample, Chart, NoteKind, LANE_COUNT, LEAD_IN_MS};
/// Absolute lane space for double play: zone 0 owns 0..7, zone 1 owns 7..14.
/// `LANE_COUNT` stays the per-zone / on-disk semantic in chart.rs.
pub const ZONE_LANES: usize = LANE_COUNT * crate::replay::MAX_ZONES;
/// Which zone an absolute lane belongs to; single play is always zone 0.
pub fn zone_of(lane: usize) -> usize { (lane / LANE_COUNT).min(crate::replay::MAX_ZONES - 1) }

/// Role of one side in a double-play session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneRole { Player, Auto, Replay }
/// The four double-play shapes derived from the two roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoubleMode { Versus, VsAuto, Challenge, Ensemble }
/// Frozen per-run double-play setup handed to Play::new.
#[derive(Debug, Clone, Copy)]
pub struct PlayDouble {
    pub zone_count: u8,
    pub mode: DoubleMode,
    pub roles: [ZoneRole; 2],
    /// Challenging an ensemble replay: its two zone charts differ.
    pub split_chart: bool,
    /// Which of those two charts (0 = 1P side, 1 = 2P side) the player uses.
    pub side: u8,
}

use crate::config::Config;
use crate::djmax::{djmax_paks, DjmaxSong, PtFile};
use crate::djmax_bga;
use crate::draw::{crop_bga, hit_at, Action, CoverState, Hit};
use crate::error::{Error, Result};
use crate::filter::{song_matches_as, SelectFilter};
use crate::judge::{JudgeDifficulty, JudgeMode, JudgeRule, ScoreBoard, MISS};
use crate::library::{browse, exe_dir, folder_name, is_abs_path, load as load_libraries, save as save_libraries, BrowseItem, Library, LibraryKind};
use crate::midi::MidiPlayer;
use crate::ojm::{M30Mode, SampleBank};
use crate::ojn::{Difficulty, OjnFile};
use crate::draw::BgaImage;
use crate::gfx::FontBytes;
use crate::settings::{FPS_MAX, FPS_MIN, FPS_STEP, MAX_SPEED, MIN_SPEED, SPEED_STEP};
use crate::skin::Skin;
use crate::songdb::{scan, SongEntry, SongFormat, PINYIN_BOUNDS, PINYIN_INITIALS};
use crate::vos::{VosFile, VOS_KEY_REF};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// Debug-log counters for the hypotheses raised while chasing play-frame
/// stalls: Media Foundation startup, the 60 Hz BGA worker, video decode /
/// plane splitting, video texture rebuilds, and select-list layout rebuilds.
/// Each field is read by exactly one log line; no title, path or user text is
/// stored. Producers are worker / render threads, consumers the event loop,
/// so every counter is a relaxed atomic with a single `take()` drain.
pub mod diag {
    use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering::Relaxed};

    /// -1 = MFStartup never requested, 0 = success, other = HRESULT low 16 bits.
    pub static MF_CODE: AtomicI32 = AtomicI32::new(-1);
    /// BGA worker `advance` calls in the window (the 60 Hz clock).
    pub static WORKER_TICKS: AtomicU32 = AtomicU32::new(0);
    /// Fresh `GpuBgaFrame` Arc snapshots published by `BgaTrack::advance`.
    pub static SNAPSHOTS: AtomicU32 = AtomicU32::new(0);
    /// Decoded video frames (a new `VideoPlanes`, not a `frame_at` call).
    pub static DECODE_FRAMES: AtomicU32 = AtomicU32::new(0);
    /// Worker-side `ReadSample` + plane-split wall time, summed microseconds.
    pub static DECODE_US_SUM: AtomicU64 = AtomicU64::new(0);
    pub static DECODE_US_MAX: AtomicU32 = AtomicU32::new(0);
    /// Full `list_rows` + `build_groups` + `jump_groups` recomputations.
    pub static LAYOUT_REBUILDS: AtomicU32 = AtomicU32::new(0);

    pub struct Diag {
        pub mf: i32,
        pub wk: u32,
        pub snap: u32,
        pub dec: u32,
        pub dec_us_sum: u64,
        pub dec_us_max: u32,
        pub layout: u32,
    }

    pub fn note_decode(us: u32) {
        DECODE_FRAMES.fetch_add(1, Relaxed);
        DECODE_US_SUM.fetch_add(us as u64, Relaxed);
        DECODE_US_MAX.fetch_max(us, Relaxed);
    }

    /// Drain one log window. `MF_CODE` is a lasting state, not a counter.
    pub fn take() -> Diag {
        Diag {
            mf: MF_CODE.load(Relaxed),
            wk: WORKER_TICKS.swap(0, Relaxed),
            snap: SNAPSHOTS.swap(0, Relaxed),
            dec: DECODE_FRAMES.swap(0, Relaxed),
            dec_us_sum: DECODE_US_SUM.swap(0, Relaxed),
            dec_us_max: DECODE_US_MAX.swap(0, Relaxed),
            layout: LAYOUT_REBUILDS.swap(0, Relaxed),
        }
    }
}

/// Windowing-neutral input snapshot. winit edge events are folded into this by
/// `main.rs`; the game state machine never sees a `PhysicalKey` or `KeyCode`.
#[derive(Debug, Clone, Default)]
pub struct Input {
    /// Held snapshot, read every frame. Alone it loses a press that goes down
    /// and up between two frames (fast tapping), so `lane_events` carries edges.
    pub lane_down: [bool; ZONE_LANES],
    /// Every lane key edge in arrival order: (lane, down, chart-time ms).
    /// The original dispatches each keyboard event with its own timestamp
    /// (0x458440 -> 0x44236f), so judgement never waits for a frame.
    pub lane_events: Vec<(u8, bool, f64)>,
    /// 选曲界面上/下翻页，一次滚动一整页可见行。
    pub page_up: bool,
    pub page_down: bool,
    pub enter: bool,
    pub escape: bool,
    pub backspace: bool,
    /// 游玩界面 `-` / `=` 调整音符下落倍率（每次按下一步，不动时间轴）。
    /// 双打时按发出按键的键盘分区；两个玩家共用同一对快捷键。
    pub slower: [bool; crate::replay::MAX_ZONES],
    pub faster: [bool; crate::replay::MAX_ZONES],
    /// 播放→速度：方向键左 / 右 / 下（减速 / 加速 / 正常）。
    pub rate_down: bool,
    pub rate_up: bool,
    pub rate_normal: bool,
    /// F5 自动播放 / F6 播放 / F7 暂停 / F8 加入收藏。
    pub auto_play: bool,
    pub play_start: bool,
    pub pause: bool,
    pub favorite: bool,
    /// `[` / `]`：切换连播队列中的上 / 下一首。
    pub prev_song: bool,
    pub next_song: bool,
    /// 分段练习：播放中按 1 / 2 / 3。
    pub seg_start: bool,
    pub seg_end: bool,
    pub seg_clear: bool,
    /// Committed characters (control chars are filtered in main.rs). Consumed
    /// by every text field: the `EditField` set on Select, the library rename
    /// box and the folder picker's path input.
    pub typed: Vec<char>,
    /// Physical key names pressed since the last frame, in arrival order. Only
    /// used while the key-binding panel is capturing a key; empty otherwise.
    pub key_presses: Vec<String>,
    /// Pointer position in viewport pixels (same space as `Draw::Rect`).
    pub mouse: (f32, f32),
    /// Left button currently held: volume sliders follow the pointer while set.
    pub mouse_held: bool,
    pub click: Option<(f32, f32)>,
    /// A second left press within 350 ms and 8 px of the first one.
    pub double_click: Option<(f32, f32)>,
    /// Wheel / touchpad notches: positive = down the list.
    pub wheel: i32,
    /// Right button with its position: on a song row it opens the context
    /// menu, elsewhere it is the universal "back" (same as Escape).
    pub right_click: Option<(f32, f32)>,
    /// winit `DroppedFile` payloads: replay files, song folders or zip packs.
    pub dropped_files: Vec<std::path::PathBuf>,
    /// Chart-time stamp of a focus loss, so the release fallback is an
    /// explicit timed edge instead of the frame's `now`.
    pub focus_lost_at: Option<f64>,
}

/// Load a FALLBACK CHAIN of font *files*, not parsed font objects.
///
/// No one font covers every script a song library throws at the UI: the bundled
/// subset has all 6763 GB2312 Han characters but zero Hangul; Windows ships
/// malgun.ttf (Hangul) and meiryo.ttf (Kana) next to simhei/msyh (Han). Take
/// one usable file per script so Japanese / Korean titles do not fall through
/// to a Chinese face (or to .notdef boxes). `gfx.rs` picks the first face with
/// a real glyph id per character and rasterises it on demand.
pub fn load_cjk_font() -> Vec<FontBytes> {
    // One group per script; the first parseable file in each group wins.
    // Windows-only: system fonts come from %WINDIR%\Fonts, with the bundled
    // offline fallbacks below for machines without CJK faces installed.
    let windir = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let fonts = windir.join("Fonts");
    // TTF only: TTC collections / CFF OTFs are not reliably handled.
    let groups: Vec<Vec<PathBuf>> = vec![
        vec!["msyh.ttf", "simhei.ttf", "msyhbd.ttf", "NotoSansCJK-Regular.ttf"],
        vec!["meiryo.ttf", "msgothic.ttf", "YuGothM.ttf", "NotoSansJP-Regular.ttf"],
        vec!["malgun.ttf", "malgunbd.ttf", "NotoSansKR-Regular.ttf"],
        vec!["arialuni.ttf", "seguisym.ttf", "segoeui.ttf"],
    ]
    .iter()
    .map(|g| g.iter().map(|n| fonts.join(n)).collect())
    .collect();

    // Bundled offline fallbacks. The first covers 简体中文 + 日文假名,
    // the second covers 11172 个韩文音节以及 ♥ / · 等界面符号；两者合起来
    // 保证任何没装 CJK 系统字体的机器上仍能显示中英日韩。
    let mut bundled: Vec<PathBuf> = Vec::new();
    for name in ["assets/fonts/o2mania-cjk.ttf", "assets/fonts/o2mania-cjk-ko.ttf"] {
        bundled.push(PathBuf::from(name));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in ["assets/fonts/o2mania-cjk.ttf", "assets/fonts/o2mania-cjk-ko.ttf"] {
                bundled.push(dir.join(name));
            }
        }
    }

    fn parse(path: &Path, fonts: &mut Vec<FontBytes>) {
        let Ok(bytes) = fs::read(path) else { return };
        // Just validate the face; do NOT expand outlines here. `fontdue::Font`
        // is constructed only for a frame that needs a new glyph (see gfx.rs).
        if ttf_parser::Face::parse(&bytes, 0).is_err() {
            eprintln!("[font] {} rejected: not a usable TTF", path.display());
            return;
        }
        eprintln!("[font] #{} {}", fonts.len() + 1, path.display());
        fonts.push(FontBytes { bytes });
    }

    let mut fonts: Vec<FontBytes> = Vec::new();
    for group in &groups {
        let before = fonts.len();
        for path in group {
            parse(path, &mut fonts);
            if fonts.len() > before {
                break;
            }
        }
    }
    // 兜底字体无条件尝试，不受系统字体分组上限影响。
    let mut got_cjk = false;
    let mut got_ko = false;
    for path in &bundled {
        let is_ko = path.to_string_lossy().contains("cjk-ko");
        if (is_ko && got_ko) || (!is_ko && got_cjk) {
            continue;
        }
        let before = fonts.len();
        parse(path, &mut fonts);
        if fonts.len() > before {
            if is_ko { got_ko = true; } else { got_cjk = true; }
        }
    }
    if fonts.is_empty() {
        eprintln!("[font] no CJK font found; non-ASCII titles may show as boxes");
    }
    fonts
}


/// Decode OJN cover/thumbnail bytes into raw RGBA for the wgpu atlas.
/// A bad/truncated image means "no backdrop", not a crash.
pub fn decode_bga(bytes: &[u8]) -> Option<Arc<BgaImage>> {
    if bytes.is_empty() {
        return None;
    }
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    Some(Arc::new(BgaImage {
        w: img.width(),
        h: img.height(),
        rgba: img.into_raw(),
    }))
}

/// Bundled 800x600 fallback artwork, compiled into the exe so a lone binary
/// still has a cover for songs without one (VOS, OJN with an empty cover
/// segment, DJMAX without Eyecatch). This is the large-slot / full-size
/// viewer / play-screen cover. Decoded once and shared by every song:
/// `gfx::ensure_bga` and `gfx::ensure_thumb` cache on `Arc::ptr_eq`, so a
/// stable pointer means one texture upload for the whole session instead of
/// one per frame or one per coverless song.
pub fn default_cover() -> Arc<BgaImage> {
    static COVER: OnceLock<Arc<BgaImage>> = OnceLock::new();
    COVER.get_or_init(|| {
        decode_bga(include_bytes!("../assets/default_cover.png"))
            .expect("bundled default cover must decode")
    }).clone()
}

/// The 80x80 centre crop of `default_cover`, pre-scaled so the small / medium
/// list slots never decode the 800x600 original. Shares the same stable-Arc
/// caching property as the full-size fallback.
pub fn default_cover_thumb() -> Arc<BgaImage> {
    static COVER: OnceLock<Arc<BgaImage>> = OnceLock::new();
    COVER.get_or_init(|| {
        decode_bga(include_bytes!("../assets/default_cover_thumb.png"))
            .expect("bundled default cover thumbnail must decode")
    }).clone()
}

/// Which bundled fallback belongs to a cover slot: 40/80 slots use the
/// pre-scaled thumbnail, the 160x120 slot the full 800x600 artwork.
pub fn default_cover_for(use_thumbnail: bool) -> Arc<BgaImage> {
    if use_thumbnail { default_cover_thumb() } else { default_cover() }
}

/// The song's cover: OJN's embedded JPEG/BMP, BMS/bmson's `#STAGEFILE` /
/// `#BANNER` image, DJMAX's Eyecatch, or a no-chart song's embedded picture
/// followed by `cover.jpg` / `封面.jpg` / `<stem>.jpg` in its folder. A
/// generated chart resolves its `#WAV01` source audio and uses that same
/// chain, because the chart itself lives in `assets/chart`.
/// `None` lets the caller fall back to the bundled default artwork.
/// Used by the list preview and the full-size viewer.
pub fn load_song_cover(song: &SongEntry, prefer_thumb: bool) -> Option<Arc<BgaImage>> {
    match song.format {
        SongFormat::Ojn => {
            let o = OjnFile::load(&song.path).ok()?;
            // 40/80 slots fit the embedded 80x80 BMP; only 160x120 needs
            // the full 800x600 JPEG. The other one is the fallback.
            let (first, second) = if prefer_thumb {
                (&o.thumbnail, &o.cover)
            } else {
                (&o.cover, &o.thumbnail)
            };
            decode_bga(first).or_else(|| decode_bga(second))
        }
        SongFormat::Bms => {
            // A generated chart sits in assets/chart, but its cover belongs
            // to the source audio: an embedded picture or a jpg beside it.
            // The ordinary #STAGEFILE lookup below would search assets/chart,
            // find nothing, and leave the play screen on the bundled default.
            if crate::chartgen::is_generated_chart(song) {
                let cover = crate::chartgen::generated_audio_path(&song.path)
                    .and_then(|a| crate::tags::cover_bytes_for(&a))
                    .and_then(|b| decode_bga(&b));
                if cover.is_some() { return cover; }
            }
            let f = BmsFile::load_fixed(&song.path).ok()?;
            let p = f.stagefile_path()?;
            decode_bga(&fs::read(&p).ok()?)
        }
        SongFormat::Bmson => {
            let f = BmsonFile::load_fixed(&song.path).ok()?;
            let p = f.stagefile_path()?;
            decode_bga(&fs::read(&p).ok()?)
        }
        SongFormat::Djmax => {
            let dj = song.djmax.as_ref()?;
            // Small / medium slots use the MiniEyecatch tree; the large slot
            // uses the full Eyecatch cropped to its top-left 800x600 region.
            let (on_disk, in_pak) = if prefer_thumb {
                (&dj.mini_eyecatch, &dj.mini_eyecatch_pak)
            } else {
                (&dj.eyecatch, &dj.eyecatch_pak)
            };
            let img = on_disk
                .as_ref()
                .and_then(|p| fs::read(p).ok())
                .and_then(|b| decode_bga(&b))
                .or_else(|| {
                    // The cover may live in a numbered sibling archive, not
                    // the one the chart came from.
                    let name = in_pak.as_ref()?;
                    djmax_paks(dj)
                        .iter()
                        .find_map(|p| decode_bga(&p.read_named(name).ok()?))
                });
            if prefer_thumb {
                img
            } else {
                img.map(|i| crop_bga(&i, 0, 0, 800, 600).unwrap_or(i))
            }
        }
        // VOS files carry no artwork; the play screen keeps its plain backdrop.
        SongFormat::Vos => None,
        SongFormat::Song => crate::tags::cover_bytes(song).and_then(|b| decode_bga(&b)),
    }
}

#[derive(Debug, Clone)]
pub struct Clock {
    last: Instant,
    /// Accumulated chart time in milliseconds; real time scaled by `rate`.
    elapsed_ms: f64,
    /// Audio / judgement-clock offset. The separate `display_offset_ms` in
    /// `Play` only shifts note drawing and never reaches this Clock, so
    /// judgement, input stamping and replay streams share one time axis.
    offset_ms: f64,
    /// 音乐速度倍率：谱面时间按真实时间 x rate 推进，与音符下落倍率无关。
    rate: f32,
}

impl Clock {
    pub fn new(offset_ms: f64, rate: f32) -> Self {
        Self { last: Instant::now(), elapsed_ms: 0.0, offset_ms, rate }
    }

    pub fn set_rate(&mut self, rate: f32) {
        self.rate = rate;
    }

    /// Freeze the clock without losing real time (pause / countdown): return
    /// the real milliseconds since the last tick, then move the anchor.
    pub fn hold(&mut self) -> f64 {
        let t = Instant::now();
        let dt = t.duration_since(self.last).as_secs_f64() * 1000.0;
        self.last = t;
        dt
    }

    /// Current chart time without advancing.
    pub fn peek(&self) -> f64 {
        self.elapsed_ms + self.offset_ms
    }

    /// Jump the chart-time axis (segment practice loops / seeks).
    pub fn seek(&mut self, chart_ms: f64) {
        self.elapsed_ms = chart_ms - self.offset_ms;
        self.last = Instant::now();
    }

    /// Advance by this frame's real elapsed time. `now_ms` stays on the
    /// chart's own time axis, so notes, auto samples, judgement and song
    /// duration all advance at 1x regardless of the scroll-speed setting.
    pub fn tick(&mut self) -> f64 {
        let t = Instant::now();
        self.elapsed_ms += t.duration_since(self.last).as_secs_f64() * 1000.0 * self.rate as f64;
        self.last = t;
        self.elapsed_ms + self.offset_ms
    }

    /// Chart-time coordinate of an absolute real-time instant, without
    /// advancing the clock. `elapsed_ms` is the total real time at `last`, so
    /// this is exact for any instant after the last tick and independent of
    /// frame boundaries. Used to stamp keyboard events as they arrive.
    pub fn at(&self, t: Instant) -> f64 {
        self.elapsed_ms
            + t.saturating_duration_since(self.last).as_secs_f64() * 1000.0 * self.rate as f64
            + self.offset_ms
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteState {
    Pending,
    Holding,
    /// 长音符开头漏击：不再消除，只把颜色变淡继续下落，也不再参与判定 / 发声。
    Missed,
    Done,
}

#[derive(Debug, Clone)]
pub struct PlayNote {
    pub note: crate::chart::Note,
    pub state: NoteState,
}

/// 列表里的一行 = 一首歌的一个可播放难度段。
/// 普通排序下每首歌一行（难度取设置里的谱面难度）；按等级排序时
/// 同一首歌的每个难度段各自成行。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Row {
    pub song: usize,
    pub difficulty: Difficulty,
}

/// 同一分组根下属于同一首歌的多张谱面合成的一行。歌曲名排序是单层；
/// 文件夹排序是两层：先按文件夹折成组，展开后组内再按「同一首歌」折。
/// BMS / bmson 按 keysound 清单的重叠度认歌（不要求清单完全相同），
/// DJMAX 按 `di.dat` 的 tag 认歌；OJN 一个文件已经是「一首歌」，
/// 不参与聚合，否则 O2Jam 曲库那个扁平 Music 目录会被整包并成一组。
#[derive(Debug, Clone)]
pub struct GroupView {
    /// 按 (分组根, 歌曲键) 排序后的稳定编号，供展开状态与命中矩形使用。
    pub id: u16,
    /// 组第一次出现时的代表行（供跳转锚点等按下标取 Row 的旧逻辑）。
    pub first: Row,
    /// 组内谱面索引，按当前列表顺序。
    pub songs: Vec<usize>,
    /// 文件夹排序的第一层组行；第二层（歌曲）组行为 false。
    pub is_folder: bool,
    pub name: String,
    pub artist: String,
    pub genre: String,
    pub level: String,
    pub bpm: String,
    /// 堆叠封面使用的前几张（渲染时按 CoverState 决定画哪几层）。
    pub covers: Vec<usize>,
}

/// 选曲列表实际显示的一行：聚合行或单曲行。光标 / 滚动 / 跳转锚点
/// 的下标都按这份序列，不再按底层 `list_rows()` 的谱面行。
#[derive(Debug, Clone)]
pub enum DisplayRow {
    Group(GroupView),
    Song(Row),
}

impl DisplayRow {
    pub fn row(&self) -> Option<Row> {
        match self {
            DisplayRow::Song(r) => Some(*r),
            DisplayRow::Group(_) => None,
        }
    }
}

/// 组名 = 在大部分谱面名中都出现的最长子串。不要求每首都包含：
/// 覆盖率取严格多数（n/2+1），同长度时覆盖率更高、再按字典序取稳定结果。
/// 首尾的难度分隔符不算有效结果，去掉后至少还要有 2 个字符。
fn common_name(names: &[String]) -> String {
    let Some(first) = names.first() else { return String::new() };
    if names.len() == 1 {
        return first.clone();
    }
    // 用局部 fn 而非闭包：返回 &str 的闭包无法表达「输出与输入同寿」，
    // rustc 会把返回引用的生命周期钉在捕获环境上而报 E0521 类错误。
    fn trim(s: &str) -> &str {
        s.trim_matches(|c: char| c.is_whitespace() || "[]()（）-_~:：".contains(c))
    }
    // Most folded groups (same-tag DJMAX charts, same-song BMS difficulties)
    // share one exact title. The substring enumeration below is O(title_len^2)
    // allocations per name; skip it when the answer is already known. Same
    // result as taking the longest (trimmed) substring of an all-identical set.
    if names.iter().all(|n| n == first) {
        let t = trim(first);
        return if t.chars().count() >= 2 { t.to_string() } else { first.clone() };
    }
    let threshold = names.len() / 2 + 1;
    // 每个名称的子串先局部去重，再累计出现在多少个名称里。
    let mut counts: HashMap<String, usize> = HashMap::new();
    for name in names {
        let chars: Vec<char> = name.chars().collect();
        let n = chars.len();
        let mut local: HashSet<String> = HashSet::new();
        for len in 2..=n {
            for start in 0..=n - len {
                let sub: String = chars[start..start + len].iter().collect();
                // Trim BEFORE counting: "[Title]" and "Title-" contribute
                // the SAME shared name, so their coverage must be pooled.
                // Trimming later would compare a pooled key against a
                // single-substring count and miss a strict majority.
                let t = trim(&sub);
                if t.chars().count() >= 2 { local.insert(t.to_string()); }
            }
        }
        for sub in local {
            *counts.entry(sub).or_insert(0) += 1;
        }
    }
    let mut best: Option<(String, usize)> = None;
    for (t, count) in counts {
        if count < threshold {
            continue;
        }
        let better = match &best {
            None => true,
            Some((bt, bc)) => {
                let (a, b) = (t.chars().count(), bt.chars().count());
                a > b || (a == b && (count > *bc || (count == *bc && t.as_str() < bt.as_str())))
            }
        };
        if better {
            best = Some((t, count));
        }
    }
    best.map(|(t, _)| t).unwrap_or_else(|| first.clone())
}

/// Folded-group level text: identical bounds show the plain number.
fn level_range_text(lo: u16, hi: u16) -> String {
    if lo == hi { lo.to_string() } else { format!("{lo}~{hi}") }
}

/// Folded-group BPM text, same rule with one decimal.
fn bpm_range_text(lo: f32, hi: f32) -> String {
    if lo == hi { format!("{lo:.1}") } else { format!("{lo:.1}~{hi:.1}") }
}

fn same_or(names: impl Iterator<Item = String>, fallback: &str) -> String {
    let mut it = names.map(|s| s.trim().to_string());
    let Some(first) = it.next() else { return String::new() };
    if it.all(|s| s == first) { first } else { fallback.to_string() }
}

/// 聚合行的分组根：一般取谱面所在目录。DJMAX 的 pak 内谱面用的是虚拟路径
/// （pak 目录 / 内部名），与同曲包里磁盘 `.pt` 的目录不同，统一到 pak 所在
/// 目录，两种来源才能聚成同一首歌。
fn group_root(s: &SongEntry) -> PathBuf {
    if s.format == SongFormat::Djmax {
        if let Some(r) = s.djmax.as_ref().and_then(|d| d.pak.as_ref()) {
            return r.path.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
        }
    }
    s.path.parent().unwrap_or_else(|| Path::new(".")).to_path_buf()
}

type GroupKey = (PathBuf, String);

/// BMS 谱面判为同一首歌所需的最低音源重叠度：两张谱面共用音源数 /
/// 较小清单音源数。0.8 允许同一首歌的不同难度多出或少了几个采样，
/// 又不至于把同目录里只共用一两个通用鼓点的两首歌并成一组。
const BMS_AUDIO_OVERLAP_MIN: f32 = 0.8;

/// 两个已排序去重、以 `|` 拼接的 keysound 清单的重叠系数（Szymkiewicz–
/// Simpson coefficient）：交集大小 / 较小集合大小。用双指针归并，零分配。
fn audio_overlap(a: &str, b: &str) -> f32 {
    let mut ia = a.split('|').filter(|s| !s.is_empty());
    let mut ib = b.split('|').filter(|s| !s.is_empty());
    let (mut x, mut y) = (ia.next(), ib.next());
    let (mut na, mut nb, mut shared) = (0usize, 0usize, 0usize);
    while x.is_some() || y.is_some() {
        match (x, y) {
            (Some(sa), Some(sb)) => match sa.cmp(sb) {
                std::cmp::Ordering::Less => { na += 1; x = ia.next(); }
                std::cmp::Ordering::Greater => { nb += 1; y = ib.next(); }
                std::cmp::Ordering::Equal => {
                    na += 1; nb += 1; shared += 1;
                    x = ia.next(); y = ib.next();
                }
            },
            (Some(_), None) => { na += 1; x = ia.next(); }
            (None, Some(_)) => { nb += 1; y = ib.next(); }
            (None, None) => break,
        }
    }
    let denom = na.min(nb);
    if denom == 0 { 0.0 } else { shared as f32 / denom as f32 }
}

/// 把同一分组根内、keysound 清单重叠达标的谱面归到同一桶；返回与输入等长
/// 的桶编号（按首次出现顺序）。桶的代表清单固定为创建时的第一张，不与后续
/// 成员合并，避免一张张漂移把不相干的谱面串成一组。
fn cluster_audio(entries: &[(PathBuf, String)]) -> Vec<usize> {
    // Reps are only ever compared within the same group root, but the old
    // flat vector still walked every earlier chart and ran `audio_overlap`
    // (a full keysound-list merge) on each one. Cost was O(N^2 * list_len),
    // driven by *what* the library contains -- a few BMS charts with 800+
    // keysounds each -- not by the song count. Index by root so the match
    // only scans the reps that could ever match; ids stay globally increasing
    // so "same list in another directory" remains a different group.
    let mut by_root: HashMap<&PathBuf, Vec<(usize, &String)>> = HashMap::new();
    let mut ids = Vec::with_capacity(entries.len());
    let mut next_id = 0usize;
    for (root, audio) in entries {
        let reps = by_root.entry(root).or_default();
        let found = reps
            .iter()
            .find(|(_, a)| audio_overlap(a.as_str(), audio.as_str()) >= BMS_AUDIO_OVERLAP_MIN)
            .map(|(id, _)| *id);
        let id = match found {
            Some(i) => i,
            None => {
                let id = next_id;
                next_id += 1;
                reps.push((id, audio));
                id
            }
        };
        ids.push(id);
    }
    ids
}

/// 给每个显示行分配分组键；`None` 表示不参与聚合。DJMAX 用 tag 精确匹配，
/// BMS / bmson 走 keysound 重叠聚类，OJN / VOS 不参与。生成谱面按 `#WAV01`
/// 的源音频路径构造键（与虚拟歌曲同一个 helper），因此同一首歌的多难度
/// 谱面折叠成一组，即使虚拟歌曲条目已被隐藏。
fn assign_group_keys(app: &App, rows: &[Row], pinned_len: usize) -> Vec<Option<GroupKey>> {
    let mut keys = vec![None; rows.len()];
    let mut bms: Vec<(usize, PathBuf, String)> = Vec::new();
    for (i, &r) in rows.iter().enumerate().skip(pinned_len) {
        let s = &app.songs[r.song];
        match s.format {
            SongFormat::Ojn | SongFormat::Vos => {}
            SongFormat::Djmax => {
                if let Some(k) = s.group_key() {
                    keys[i] = Some((group_root(s), k));
                }
            }
            SongFormat::Bms | SongFormat::Bmson => {
                // Generated charts fold by their #WAV01 source-audio path.
                // The virtual song entry is hidden once its charts exist, so
                // this cannot look it up in app.songs; the key helper keeps
                // both sides identical.
                if crate::chartgen::is_generated_chart(s) {
                    if let Some(audio) = crate::chartgen::generated_audio_path(&s.path) {
                        let root = audio.parent().unwrap_or_else(|| std::path::Path::new(".")).to_path_buf();
                        keys[i] = Some((root, crate::songdb::song_group_key(&audio)));
                        continue;
                    }
                }
                if let Some(audio) = s.group_key() {
                    bms.push((i, group_root(s), audio));
                }
            }
            SongFormat::Song => {
                if let Some(k) = s.group_key() { keys[i] = Some((group_root(s), k)); }
            }
        }
    }
    let entries: Vec<(PathBuf, String)> = bms
        .iter()
        .map(|(_, root, audio)| (root.clone(), audio.clone()))
        .collect();
    for ((i, root, _), id) in bms.iter().zip(cluster_audio(&entries)) {
        keys[*i] = Some((root.clone(), format!("bms:{id:04}")));
    }
    keys
}

/// 文件夹名排序的分组键：同名文件夹下的行折成一组（用文件夹名而非路径，
/// 与表头显示的名称一致）。已置顶的「已选」段不参与聚合。
fn folder_group_keys(app: &App, rows: &[Row], pinned_len: usize) -> Vec<Option<GroupKey>> {
    let mut keys = vec![None; rows.len()];
    for (i, &r) in rows.iter().enumerate().skip(pinned_len) {
        let name: String = app.song_folders.get(r.song).map(|c| c.iter().collect()).unwrap_or_default();
        keys[i] = Some((PathBuf::new(), format!("folder:{name}")));
    }
    keys
}

/// 第一层分组键：歌曲名排序按「同一首歌」（DJMAX tag / BMS keysound
/// 重叠 / 生成谱面的源音频），文件夹名排序按所在文件夹，其它排序不聚合。
/// 文件夹排序的第二层由 `build_groups` 用同一套 `assign_group_keys` 认歌。
fn group_keys(app: &App, rows: &[Row], pinned_len: usize) -> Vec<Option<GroupKey>> {
    match app.sort {
        SortKey::Title => assign_group_keys(app, rows, pinned_len),
        SortKey::Folder => folder_group_keys(app, rows, pinned_len),
        _ => vec![None; rows.len()],
    }
}

/// 展开层的成员区间及收起按钮 action。文件夹排序分两层：先按文件夹
/// 折叠，展开后该文件夹内再按「同一首歌」折叠；歌曲层展开时只显示歌曲
/// 级收起按钮，不再显示文件夹级的（否则一次点击会把整个文件夹收掉）。
type ExpandedRange = Option<(usize, usize, u16)>;

/// 第二层（歌曲）组的稳定编号：高位 0x8000 与文件夹层区分，低位由
/// (文件夹键, 歌曲键) 的 FNV-1a 哈希得出，跨帧不漂移。
const SONG_GROUP_ID_BIT: u16 = 0x8000;

fn song_group_id(folder: &GroupKey, song: &Option<GroupKey>) -> u16 {
    let text = format!("{:?}|{:?}", folder, song);
    let mut h = 2_166_136_261u32;
    for b in text.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(16_777_619);
    }
    SONG_GROUP_ID_BIT | (h & 0x7fff) as u16
}

/// 由一组行索引构造聚合行视图。`is_folder` 决定组名取文件夹名还是
/// 组内谱面名的最长公共名。
fn group_view(app: &App, rows: &[Row], idxs: &[usize], id: u16,
              is_folder: bool, folder_name: &str) -> GroupView {
    let songs: Vec<usize> = idxs.iter().map(|&i| rows[i].song).collect();
    let names: Vec<String> = songs.iter().map(|&i| app.songs[i].title.clone()).collect();
    let name = if is_folder { folder_name.to_string() } else { common_name(&names) };
    let artist = same_or(songs.iter().map(|&i| app.songs[i].artist.clone()), "多位");
    let genre = same_or(songs.iter().map(|&i| app.songs[i].genre_display.clone()), "多种");
    let levels: Vec<u16> = idxs.iter().map(|&i| app.songs[rows[i].song].level(rows[i].difficulty)).collect();
    let bpms: Vec<f32> = songs.iter().map(|&i| app.songs[i].bpm).collect();
    let lo_l = levels.iter().copied().min().unwrap_or(0);
    let hi_l = levels.iter().copied().max().unwrap_or(0);
    let lo = bpms.iter().copied().fold(f32::INFINITY, f32::min);
    let hi = bpms.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    GroupView {
        id,
        first: rows[idxs[0]],
        covers: songs.iter().take(3).copied().collect(),
        songs,
        is_folder,
        name,
        artist,
        genre,
        level: level_range_text(lo_l, hi_l),
        bpm: bpm_range_text(lo, hi),
    }
}

/// 生成聚合行；歌曲名排序是单层（同一首歌），文件夹排序是两层
/// （文件夹 → 该文件夹内同一首歌）。只在同键至少两行时才折叠。
/// 同时返回当前展开层的成员区间与收起按钮 id。
fn build_groups(app: &App, rows: &[Row], pinned_len: usize,
                expanded_folder: Option<u16>, expanded_song: Option<u16>)
    -> (Vec<DisplayRow>, ExpandedRange) {
    let keys = group_keys(app, rows, pinned_len);
    let two_level = app.sort == SortKey::Folder;
    // 第二层键：与「歌曲名」排序同一套认歌逻辑（DJMAX tag / BMS keysound
    // 重叠 / 生成谱面源音频），但只在所属文件夹内部生效。
    let song_keys = if two_level {
        assign_group_keys(app, rows, pinned_len)
    } else {
        vec![None; rows.len()]
    };
    let mut dirs: BTreeMap<GroupKey, Vec<usize>> = BTreeMap::new();
    for (i, _) in rows.iter().enumerate().skip(pinned_len) {
        if let Some(key) = keys[i].clone() {
            dirs.entry(key).or_default().push(i);
        }
    }
    // 第一层视图（按分组键排序的稳定编号）。
    let mut first_of_key: HashMap<GroupKey, (u16, GroupView)> = HashMap::new();
    let mut next_id = 0u16;
    for (key, idxs) in &dirs {
        if idxs.len() < 2 { continue }
        let folder = key.1.strip_prefix("folder:").unwrap_or(&key.1);
        let view = group_view(app, rows, idxs, next_id, two_level, folder);
        first_of_key.insert(key.clone(), (next_id, view));
        next_id += 1;
    }
    // 第二层视图：只为当前展开的文件夹构建。
    let mut second: Vec<(Option<GroupKey>, u16, GroupView, Vec<Row>)> = Vec::new();
    let mut folder_rows: Option<(GroupKey, Vec<usize>)> = None;
    if two_level {
        if let Some(fid) = expanded_folder {
            if let Some((key, idxs)) = dirs.iter()
                .find(|(k, _)| first_of_key.get(*k).is_some_and(|(id, _)| *id == fid)) {
                let mut sub: Vec<(Option<GroupKey>, Vec<usize>)> = Vec::new();
                let mut pos: HashMap<Option<GroupKey>, usize> = HashMap::new();
                for &i in idxs {
                    let sk = song_keys[i].clone();
                    let at = *pos.entry(sk.clone()).or_insert_with(|| {
                        sub.push((sk.clone(), Vec::new()));
                        sub.len() - 1
                    });
                    sub[at].1.push(i);
                }
                for (sk, members) in sub {
                    let v: Vec<Row> = members.iter().map(|&i| rows[i]).collect();
                    let id = song_group_id(key, &sk);
                    let view = if members.len() >= 2 {
                        group_view(app, rows, &members, id, false, "")
                    } else {
                        GroupView {
                            id, is_folder: false,
                            first: rows[members[0]],
                            songs: vec![rows[members[0]].song],
                            covers: vec![rows[members[0]].song],
                            name: String::new(), artist: String::new(),
                            genre: String::new(), level: String::new(),
                            bpm: String::new(),
                        }
                    };
                    second.push((sk, id, view, v));
                }
                folder_rows = Some((key.clone(), idxs.clone()));
            }
        }
    }
    let mut out: Vec<DisplayRow> = rows[..pinned_len]
        .iter().map(|&r| DisplayRow::Song(r)).collect();
    let mut emitted: HashSet<GroupKey> = HashSet::new();
    let mut range: ExpandedRange = None;
    for (i, &r) in rows.iter().enumerate().skip(pinned_len) {
        let Some(key) = &keys[i] else {
            out.push(DisplayRow::Song(r));
            continue;
        };
        if let Some((fid, view)) = first_of_key.get(key) {
            if emitted.insert(key.clone()) {
                // 只有两层（文件夹排序）才由 expanded_folder 决定第一层
                // 是否展开；歌曲名排序是单层，靠下面的 expanded_song 展开，
                // 否则这一行会永远收起，点击聚合行没有任何效果。
                if two_level && expanded_folder != Some(*fid) {
                    out.push(DisplayRow::Group((*view).clone()));
                    continue;
                }
                if two_level && folder_rows.as_ref().is_some_and(|(k, _)| k == key) {
                    // 文件夹已展开：按第二层（歌曲）逐组显示。
                    let start = out.len();
                    for (_, sid, view2, members) in &second {
                        if expanded_song == Some(*sid) {
                            let at = out.len();
                            for &m in members { out.push(DisplayRow::Song(m)); }
                            range = Some((at, members.len(), *sid));
                        } else if view2.songs.len() >= 2 {
                            out.push(DisplayRow::Group(view2.clone()));
                        } else {
                            for &m in members { out.push(DisplayRow::Song(m)); }
                        }
                    }
                    // 没有歌曲层展开时，整个第二层就是文件夹层的收起区。
                    if range.is_none() {
                        range = Some((start, out.len() - start, *fid));
                    }
                } else if let Some(members) = dirs.get(key) {
                    // 单层（歌曲名排序）展开：成员逐行显示。
                    if expanded_song == Some(*fid) {
                        let at = out.len();
                        for &m in members { out.push(DisplayRow::Song(rows[m])); }
                        range = Some((at, members.len(), *fid));
                    } else {
                        out.push(DisplayRow::Group((*view).clone()));
                    }
                }
            }
            continue;
        }
        out.push(DisplayRow::Song(r));
    }
    (out, range)
}

/// 列表显示行序列（含聚合 / 展开）。导航、渲染、跳转锚点共用。
pub fn display_rows(app: &App) -> Vec<DisplayRow> {
    let (rows, pinned_len) = list_rows(app);
    if app.sort.grouped() {
        build_groups(app, &rows, pinned_len, app.expanded_folder, app.expanded_group).0
    } else {
        rows.iter().map(|&r| DisplayRow::Song(r)).collect()
    }
}

/// 与显示行等长的「代表谱面行」：聚合行取组内第一张谱面。
/// `jump_groups` 等按下标工作、又需要 `Row` 的旧逻辑用它，无需另写一套。
pub fn display_repr(app: &App) -> Vec<Row> {
    display_rows(app)
        .iter()
        .map(|d| match d {
            DisplayRow::Song(r) => *r,
            DisplayRow::Group(g) => g.first,
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Title,
    File,
    /// 按歌曲所在文件夹名排序；快速跳转按文件夹名首字分组。
    Folder,
    Level,
    /// 按谱面基准 BPM 排序；快速跳转按 BPM 每 10 一档分组。
    Bpm,
    /// 按当前难度段的曲长排序；不设快速跳转。
    Duration,
    Favorite,
}

impl SortKey {
    /// Name-based sorts use the two-level quick-jump bar (script class then
    /// anchor); the numeric sorts keep a single anchor list.
    pub fn two_level(self) -> bool {
        matches!(self, SortKey::Title | SortKey::File | SortKey::Folder)
    }
    /// Sorts whose rows are folded into per-song / per-folder group rows.
    pub fn grouped(self) -> bool {
        matches!(self, SortKey::Title | SortKey::Folder)
    }
    pub fn from_index(i: u8) -> Self {
        match i {
            0 => SortKey::Title,
            1 => SortKey::File,
            2 => SortKey::Folder,
            3 => SortKey::Level,
            4 => SortKey::Bpm,
            5 => SortKey::Duration,
            _ => SortKey::Favorite,
        }
    }
    pub fn index(self) -> u8 {
        match self {
            SortKey::Title => 0,
            SortKey::File => 1,
            SortKey::Folder => 2,
            SortKey::Level => 3,
            SortKey::Bpm => 4,
            SortKey::Duration => 5,
            SortKey::Favorite => 6,
        }
    }
    /// 所有列统一默认升序；点同一列表头才切换升 / 降序。
    pub fn default_desc(self) -> bool {
        false
    }
}

/// 当前获得键盘输入的文本框（搜索 / 等级上下限 / 下落速度 / 判定偏移）。
/// 搜索框支持输入法提交的 CJK 字符。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditField {
    Search,
    LevelMin,
    LevelMax,
    Speed,
    Offset,
    DisplayOffset,
    /// 生成谱面等级输入框：逗号分隔的多个整数，只收数字与逗号。
    ChartDiff,
    /// 设置页「默认玩家名」与回放命名弹窗的两个文本框。
    PlayerName,
    ReplayName,
    ReplayPlayer,
    ReplayPlayer2,
}

/// 等级输入框允许的字符：ASCII 数字，以及英文 / 中文逗号。中文输入法
/// 提交的汉字、空格、字母、其它标点都进不来，粘贴的文本也走这条过滤。
fn chart_diff_char_ok(ch: char) -> bool {
    ch.is_ascii_digit() || ch == ',' || ch == '，'
}

#[derive(Debug, Clone, Copy)]
pub struct ContextMenu {
    pub x: f32,
    pub y: f32,
    pub song: usize,
    /// 删除是不可恢复的，菜单里再点一次「确认删除」才真正动手。
    pub confirm_delete: bool,
    /// 多选态「删除已选」的二次确认。
    pub confirm_bulk_delete: bool,
}

/// 数字段按数值比较（去前导零后先比长度再比字典序），其余字符按小写
/// 逐字比较。于是 o2ma100 后面是 o2ma101，而不是 o2ma1000。
fn natural_cmp(ca: &[char], cb: &[char]) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (mut i, mut j) = (0usize, 0usize);
    while i < ca.len() && j < cb.len() {
        if ca[i].is_ascii_digit() && cb[j].is_ascii_digit() {
            let (si, sj) = (i, j);
            while i < ca.len() && ca[i].is_ascii_digit() { i += 1; }
            while j < cb.len() && cb[j].is_ascii_digit() { j += 1; }
            let na: String = ca[si..i].iter().collect();
            let nb: String = cb[sj..j].iter().collect();
            let ta = na.trim_start_matches('0');
            let tb = nb.trim_start_matches('0');
            let o = ta.len().cmp(&tb.len())
                .then_with(|| ta.cmp(tb))
                .then_with(|| na.len().cmp(&nb.len()));
            if o != Ordering::Equal { return o; }
        } else {
            let o = ca[i].to_ascii_lowercase().cmp(&cb[j].to_ascii_lowercase());
            if o != Ordering::Equal { return o; }
            i += 1;
            j += 1;
        }
    }
    (ca.len() - i).cmp(&(cb.len() - j))
}

/// 文件夹名排序键：无谱面歌曲库的歌曲（含它生成的谱面）用源音频所在
/// 文件夹，其它类型用谱面文件所在文件夹。生成谱面存在 `assets/chart`，
/// 但代表的是源歌曲，所以按 `#WAV01` 声明反查源目录，否则所有生成谱面
/// 都会挤在同一个 "chart" 文件夹里。
fn folder_sort_of(s: &SongEntry) -> Box<[char]> {
    let path = if crate::chartgen::is_generated_chart(s) {
        crate::chartgen::generated_audio_path(&s.path).unwrap_or_else(|| s.path.clone())
    } else {
        s.path.clone()
    };
    let name = path.parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    name.chars().collect::<Vec<char>>().into_boxed_slice()
}

/// 通过筛选的行，按当前表头排序。渲染与键盘导航共用这份顺序。
pub fn visible(app: &App) -> Vec<Row> {
    // 难度复选只在按等级排序时出现，其它排序下不应留下隐藏的筛选状态。
    let mut filter = app.filter.clone();
    if app.sort != SortKey::Level {
        filter.difficulties = [true; 3];
    }
    let f = &filter;
    let q = f.search.trim().to_lowercase();
    let songs: Vec<usize> = app
        .songs
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            // Generated .bms charts are physically BMS files but represent a
            // song in a no-chart library (whose virtual entry is hidden once
            // its charts exist). Classify them as 「歌曲」 so the checkbox for
            // that song type still shows them; otherwise selecting 「歌曲」
            // produces an empty list for every generated song.
            let idx = if crate::chartgen::is_generated_chart(s) {
                crate::songdb::SongFormat::Song.index()
            } else {
                s.format.index()
            };
            song_matches_as(s, f, &q, idx)
        })
        .map(|(i, _)| i)
        .collect();

    let mut rows: Vec<Row> = if app.sort == SortKey::Level {
        let any_checked = f.difficulties.iter().any(|&b| b);
        let mut v = Vec::new();
        for i in songs {
            let s = &app.songs[i];
            for d in Difficulty::ALL {
                let considered = !any_checked || f.difficulties[d.index()];
                if considered && s.has(d) && crate::filter::level_matches(s.level(d), f) {
                    v.push(Row { song: i, difficulty: d });
                }
            }
        }
        v
    } else {
        songs
            .into_iter()
            .map(|i| {
                let wanted = app
                    .song_difficulty
                    .get(i)
                    .copied()
                    .unwrap_or(app.select.difficulty);
                let d = pick_difficulty(&app.songs[i], wanted).unwrap_or(Difficulty::Hard);
                Row { song: i, difficulty: d }
            })
            .collect()
    };

    let tie = |a: Row, b: Row| {
        a.song
            .cmp(&b.song)
            .then_with(|| a.difficulty.index().cmp(&b.difficulty.index()))
    };
    match app.sort {
        SortKey::Title => rows.sort_by(|&a, &b| {
            app.songs[a.song]
                .title_sort
                .cmp(&app.songs[b.song].title_sort)
                .then_with(|| tie(a, b))
        }),
        SortKey::File => rows.sort_by(|&a, &b| {
            natural_cmp(&app.songs[a.song].file_sort, &app.songs[b.song].file_sort)
                .then_with(|| tie(a, b))
        }),
        SortKey::Folder => rows.sort_by(|&a, &b| {
            let fa: &[char] = app.song_folders.get(a.song).map(|c| &c[..]).unwrap_or_default();
            let fb: &[char] = app.song_folders.get(b.song).map(|c| &c[..]).unwrap_or_default();
            natural_cmp(fa, fb).then_with(|| tie(a, b))
        }),
        SortKey::Level => rows.sort_by(|&a, &b| {
            app.songs[a.song]
                .level(a.difficulty)
                .cmp(&app.songs[b.song].level(b.difficulty))
                .then_with(|| tie(a, b))
        }),
        SortKey::Bpm => rows.sort_by(|&a, &b| {
            app.songs[a.song]
                .bpm
                .partial_cmp(&app.songs[b.song].bpm)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| tie(a, b))
        }),
        SortKey::Duration => rows.sort_by(|&a, &b| {
            app.songs[a.song]
                .duration_s(a.difficulty)
                .cmp(&app.songs[b.song].duration_s(b.difficulty))
                .then_with(|| tie(a, b))
        }),
        SortKey::Favorite => rows.sort_by(|&a, &b| {
            let fa = app.favorites.contains(&app.songs[a.song].path);
            let fb = app.favorites.contains(&app.songs[b.song].path);
            (!fa).cmp(&!fb).then_with(|| tie(a, b))
        }),
    }
    if app.sort_desc {
        rows.reverse();
    }
    rows
}

#[derive(Debug, Clone)]
pub struct SelectState {
    /// 当前选中行（点击 / 回车才更新），索引进 `list_rows()`，不是 `songs`。
    pub cursor: usize,
    /// 列表顶部可见行：只由滚轮 / 方向键 / 跳转 / 滚动条改变，与选择解耦。
    pub scroll: usize,
    /// 左侧快速跳转锚点栏自己的滚动位置（鼠标移入后滚轮改变），索引进
    /// `jump_items` 的可见条目。
    pub jump_scroll: usize,
    /// 名称排序时当前展开的第一层分类；一次只展开一个。
    pub jump_open: Option<u8>,
    /// 新扫描到的歌曲默认使用的谱面难度。
    pub difficulty: Difficulty,
}

#[derive(Debug, Clone)]
pub struct ResultState {
    pub title: String,
    /// Parser that produced the chart; BMS has no EX / NM / HD sections.
    pub format: SongFormat,
    /// The chart's own EX / NM / HD difficulty (song difficulty).
    pub difficulty: Difficulty,
    pub level: u16,
    pub score: u64,
    pub max_combo: u32,
    /// Exact raw-grade counts (index 1..10); MISS is separate.
    pub counts: [u32; 11],
    pub misses: u32,
    pub accuracy: f64,
    pub total_points: u32,
    /// Which judgement engine produced this result.
    pub judge_mode: JudgeMode,
    /// Timing-window difficulty used (NOT the chart difficulty above).
    pub judge_difficulty: JudgeDifficulty,
}

pub enum Screen {
    Select,
    Libraries,
    Settings,
    /// 回放管理：列表 / 查看 / 播放 / 导出 / 删除 / 导入，支持多选。
    Replays,
    Playing(Play),
    /// All results live in `App::set_results`; the screen itself carries no
    /// data so 重新开始 can return here without losing the other songs.
    Results,
}

/// State of the in-game library manager. `rename` and `browse` are mutually
/// exclusive: when both are `None` the list is being shown.
#[derive(Debug, Clone)]
pub struct BrowseState {
    pub dir: PathBuf,
    pub cursor: usize,
    pub items: Vec<BrowseItem>,
    /// 虚拟根视图：只列盘符，不列当前盘的子目录。
    pub drives_view: bool,
    /// 直接输入路径的编辑框；None 表示显示当前目录标签。
    pub path_edit: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LibUi {
    pub cursor: usize,
    pub rename: Option<(usize, String)>,
    pub browse: Option<BrowseState>,
    pub error: Option<String>,
    /// Folder picker is also used to choose an export destination; holds the
    /// song indices to export (single or multi-select), or None normally.
    pub export: Option<Vec<usize>>,
    /// Folder picker opened from the replay manager (export destination).
    pub replay_export: bool,
    /// 0 = not picking, 1 = replay import, 2 = song import.
    pub import_kind: u8,
}

/// An export waiting for its ungenerated songs to get charts. The indices
/// address `App::songs` *before* the final rescan, which drops the virtual
/// song entries once their charts exist.
#[derive(Debug, Clone)]
pub struct ExportAfter {
    pub dest: PathBuf,
    pub indices: Vec<usize>,
}

/// Prompt before generating charts for a song: the levels typed here
/// decide which charts are written. Generation returns to the refocused song
/// list; no playback is started. Existing charts at other levels are kept.
/// `export_after` is set when the exporter asked for levels first; generation
/// then continues into the pending export instead of just refocusing.
#[derive(Debug, Clone)]
pub struct ChartPrompt {
    pub row: Row,
    pub text: String,
    pub export_after: Option<ExportAfter>,
    /// Difficulty-slot style (0=简单 / 1=普通 / 2=困难), chosen in the
    /// prompt independently of the typed levels.
    pub diff_style: u8,
    /// Also write the BMS 2P channels for 合奏 mode.
    pub with_2p: bool,
}

/// Chart generation runs off the UI thread: the worker decodes each song
/// once (serially), then every (song, level) write is distributed over a
/// shared queue. `done` counts completed steps (one analyse + one step per
/// level, for every song) and is the single source for the modal
/// progress panel. `finishing` buys one frame at 100% before the final
/// rescan, so the bar actually reaches the end.
#[derive(Debug, Clone)]
pub struct ChartJob {
    pub songs: Vec<SongEntry>,
    pub diffs: Vec<u32>,
    pub done: Arc<AtomicUsize>,
    pub finishing: bool,
    pub export_after: Option<ExportAfter>,
    pub diff_style: u8,
    pub with_2p: bool,
}

impl ChartJob {
    /// One analyse + one step per level, per song. Text and bar share this
    /// denominator; for a single song this is the old `diffs.len() + 1`.
    pub fn total(&self) -> usize { self.songs.len() * (self.diffs.len() + 1) }
    /// Completed steps and total, both read from the worker's counter.
    pub fn progress(&self) -> (usize, usize) {
        (self.done.load(Relaxed).min(self.total()), self.total())
    }
}

/// Text for the generation progress panel. The stage counts *completed*
/// worker steps, so every line and the bar share the same denominator.
pub fn chart_progress_text(job: &ChartJob) -> String {
    let (stage, total) = job.progress();
    if stage == 0 {
        format!("正在分析音频… 0 / {}", total)
    } else if stage < total {
        if job.songs.len() > 1 {
            format!("正在生成谱面 {} / {}（{} 首 × {} 个等级）",
                    stage, total, job.songs.len(), job.diffs.len())
        } else {
            format!("正在生成谱面 {} / {}（{} 个等级并行）",
                    stage, total, job.diffs.len())
        }
    } else {
        format!("正在刷新曲库… {} / {}", total, total)
    }
}

impl LibUi {
    fn new() -> Self {
        Self {
            cursor: 0, rename: None, browse: None, error: None, export: None,
            replay_export: false, import_kind: 0,
        }
    }
}

/// Song-list cover size. The three sizes carry 1 / 2 / 3 rows of text so the
/// extra pixels buy information, not just a bigger picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverSize {
    Small,
    Medium,
    Large,
}

impl CoverSize {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => CoverSize::Medium,
            2 => CoverSize::Large,
            _ => CoverSize::Small,
        }
    }

    pub fn index(self) -> u8 {
        match self {
            CoverSize::Small => 0,
            CoverSize::Medium => 1,
            CoverSize::Large => 2,
        }
    }

    /// (width, height) of the cover slot in the song list. Only the large
    /// slot is non-square; it matches the 4:3 aspect of OJN full covers.
    pub fn size(self) -> (f32, f32) {
        match self {
            CoverSize::Small => (40.0, 40.0),
            CoverSize::Medium => (80.0, 80.0),
            CoverSize::Large => (160.0, 120.0),
        }
    }

    pub fn h(self) -> f32 {
        self.size().1
    }

    /// The 40/80 slots are no larger than the OJN's embedded 80x80 BMP, so
    /// they use that tiny thumbnail first and avoid decoding the 800x600
    /// JPEG. The 160x120 slot must use the full cover.
    pub fn use_thumbnail(self) -> bool {
        !matches!(self, CoverSize::Large)
    }

    pub fn label(self) -> &'static str {
        match self {
            CoverSize::Small => "小",
            CoverSize::Medium => "中",
            CoverSize::Large => "大",
        }
    }

    pub fn lines(self) -> usize {
        match self {
            CoverSize::Small => 1,
            CoverSize::Medium => 2,
            CoverSize::Large => 3,
        }
    }

    pub fn row_h(self) -> f32 {
        self.h() + 8.0
    }

    pub fn next(self) -> Self {
        match self {
            CoverSize::Small => CoverSize::Medium,
            CoverSize::Medium => CoverSize::Large,
            CoverSize::Large => CoverSize::Small,
        }
    }
}

/// State of the replay manager screen. The replay directory is read on
/// replay-related actions only, never in `App::new` / `rescan` / startup.
#[derive(Default)]
pub struct ReplayUi {
    pub rows: Vec<crate::replay_ui::ReplayRow>,
    pub selected: HashSet<usize>,
    pub scroll: usize,
    pub confirm_delete: bool,
    /// (row index, display name, 1P player name) while the rename dialog is
    /// open. The stripped multi-song dialog uses usize::MAX as its index.
    pub rename: Option<(usize, String, String)>,
    /// Only the results-screen naming window may edit the player name.
    pub rename_player: bool,
    /// 2P name edited by the results-screen / stripped naming window.
    pub rename_player2: String,
    /// Whether that window should offer the 2P name field (two human zones).
    pub rename_two: bool,
    /// Multi-song double save: a stripped dialog with only the 1P / 2P names.
    /// Must be cleared on EVERY dialog dismissal (Esc, cancel, F5/F6, close).
    pub rename_names_only: bool,
    /// Export path picker's "also export songs and charts" switch (default off).
    pub export_with_resources: bool,
    /// Song import path picker's "new library" switch (default off).
    pub import_new_lib: bool,
    /// Destination directory kept for the aggregated duplicate prompt.
    pub import_target_dir: PathBuf,
    /// One aggregated confirmation for duplicate song imports. The worker
    /// already imported the non-duplicate part, so `duplicate_items` /
    /// `duplicate_paths` hold only the skipped folders: "continue" imports
    /// them under the `_2` rule, "skip" imports nothing further.
    pub duplicate_items: Vec<PathBuf>,
    pub duplicate_paths: Vec<PathBuf>,
    pub duplicate_names: Vec<String>,
}

/// Batch import runs on a worker with a shared completion counter, the same
/// shape as `ChartJob`; the progress panel mirrors `done / total`.
/// One song kind's share of a batch: the library is asked for separately for
/// each kind, so a mixed import never silently lands one kind in the other's
/// library. `options` holds the resolved roots of enabled libraries of this
/// kind only.
#[derive(Debug, Clone)]
pub struct LibPickGroup {
    pub want: crate::library::LibraryKind,
    pub folders: Vec<PathBuf>,
    pub options: Vec<PathBuf>,
    pub choice: Option<usize>,
}

/// Pending import awaiting one destination library per song kind. Both import
/// buttons and drag-and-drop go through this one picker; replay files always
/// land in `assets/replay`, independently of these choices.
#[derive(Debug, Clone)]
pub struct LibPick {
    pub items: Vec<PathBuf>,
    pub groups: Vec<LibPickGroup>,
}

pub struct ImportJob {
    pub done: Arc<AtomicUsize>,
    /// Set only after `outcome` is published. `done` reaches `total` while the
    /// LAST item is still being copied (import_batch increments it on pop), so
    /// it must not be used as the completion signal: finishing on it rescans
    /// before the last song folder exists and reports an empty outcome.
    pub finished: Arc<std::sync::atomic::AtomicBool>,
    pub total: usize,
    /// Kept only for the aggregated duplicate "continue" answer, which
    /// restarts the worker with the same path; song destinations live in
    /// `import_targets` now.
    pub target: PathBuf,
    pub outcome: Arc<std::sync::Mutex<Option<crate::replay_ui::ImportOutcome>>>,
}

/// A long operation runs on a worker and hands back Send data. `App`
/// owns the audio engine and is deliberately not Send, so the worker never
/// touches it: it decodes into `AudioPrep`, and the completion frame installs
/// the result on the UI thread.
pub enum BgResult {
    Songs(Vec<SongEntry>),
    Replays(Vec<crate::replay_ui::ReplayRow>),
    Text(String),
    Prep(Box<ImportPrep>),
    /// A prepared `Play` plus the audio bank decoded on the worker.
    Play(Box<PlayStart>),
}

/// Classification of a dropped / picked import batch. Unzipping, walking the
/// tree and decoding every `.omr` header used to run on the event loop before
/// the picker could even be drawn.
pub struct ImportPrep {
    pub warnings: Vec<String>,
    pub notice: Option<String>,
    pub lib_pick: Option<LibPick>,
    /// (items, target) when no library question is needed.
    pub direct: Option<(Vec<PathBuf>, PathBuf)>,
}

/// What the completion frame does with a `BgResult`.
pub enum BgAfter {
    None,
    Notice,
    /// Stash a Text result in `bg_text` for a later job in the queue.
    KeepText,
    /// Install a fresh song table, then run the tail that used to sit right
    /// after the synchronous `rescan`.
    Rescan(RescanTail),
    /// Install the replay rows, then run the tail.
    Replays(ReplaysTail),
    /// Show the picker or start the worker import from `ImportPrep`.
    Prep,
    /// Install the prepared Play into `app.screen` on the UI thread.
    Play,
}

pub enum RescanTail {
    None,
    /// Generation finished: focus the new charts, preferring the export text.
    FocusCharts { charts: Vec<PathBuf> },
    /// Batch import finished: report, refresh replay rows, clear selection.
    ImportDone { msg: String },
}

pub enum ReplaysTail {
    None,
    /// SaveReplay: select the just-written files and open the naming dialog.
    SaveReplay {
        saved: std::collections::HashSet<PathBuf>,
        err: String,
        set_total: usize,
    },
    /// Role window: map requested replay paths to the freshly scanned rows,
    /// then build the per-song candidate lists and open the prompt.
    OpenDouble {
        songs: Vec<Row>,
        picks: Vec<Option<PathBuf>>,
        roles: [ZoneRole; crate::replay::MAX_ZONES],
    },
}

/// Serial queue: only the head job owns a running worker. A tail may push
/// the next job (export -> rescan -> replay scan), and it starts after the
/// head's result is applied, so a rescan can never miss files the preceding
/// export is still writing.
pub struct BgJob {
    pub title: &'static str,
    pub done: Arc<AtomicUsize>,
    /// 0 until the worker knows the total.
    pub total: Arc<AtomicUsize>,
    pub finished: Arc<std::sync::atomic::AtomicBool>,
    pub result: Arc<std::sync::Mutex<Option<BgResult>>>,
    pub after: BgAfter,
    /// Taken once, when this job becomes the queue head.
    pub work: Option<Box<dyn FnOnce(Arc<AtomicUsize>, Arc<AtomicUsize>) -> BgResult
                         + Send + 'static>>,
}

pub struct App {
    pub config: Config,
    pub songs: Vec<SongEntry>,
    /// 非等级排序下每首歌代表行的谱面难度，按 `songs` 索引；
    /// 由设置里的谱面难度推出，遇到缺该段的歌自动挑一个存在的段。
    pub song_difficulty: Vec<Difficulty>,
    /// 文件夹名排序键，按 `songs` 索引；`rescan` 时算一次，与 `file_sort`
    /// 一样交给 `natural_cmp` 比较。
    pub song_folders: Vec<Box<[char]>>,
    /// 勾选的行。筛选外的行仍留在集合里，由 `list_rows` 置顶显示。
    pub selected: HashSet<Row>,
    /// 收藏歌曲的 .ojn 路径（持久化到 favorites.cfg）。
    pub favorites: HashSet<PathBuf>,
    pub cover_size: CoverSize,
    /// Which size the decoded `covers` were built for. Small/Medium read the
    /// OJN thumbnail while Large reads the full JPEG, so switching sizes must
    /// invalidate the cache instead of reusing the wrong image.
    pub cover_cache_size: CoverSize,
    /// Whether the decoded cover cache used thumbnails (see ensure_covers).
    pub cover_cache_thumb: bool,
    /// Cover cache, one slot per song index. Only the rows actually drawn are
    /// decoded; `cover_lru` bounds how many decoded RGBA images stay alive.
    pub covers: Vec<CoverState>,
    /// Most-recently drawn song indices, newest first, capped at
    /// `COVER_CACHE_MAX`. Entries past the cap go back to `Pending`.
    pub cover_lru: Vec<usize>,
    /// 选曲页封面大图查看：(歌曲索引, 原始大封面 RGBA)。None 表示未打开。
    /// 与 `covers` 分开存，因为小/中档列表封面是 80x80 缩略图，
    /// 放大到全屏会糊；查看时单独读 OJN 的大封面段。
    pub cover_big: Option<(usize, Arc<BgaImage>)>,
    /// The whole PLAY / AUTO set in list order. `set_index` (1-based) points
    /// at the current song, so 上一首 / 下一首 / 重新开始 are plain indexing.
    pub set_list: Vec<(Row, bool)>,
    pub set_index: usize,
    pub set_total: usize,
    /// Best (latest) result for each set_list slot; None = not played yet.
    /// Kept on App so a 重新开始 from the results screen can overwrite the
    /// slot and still show every other song's score afterwards.
    pub set_results: Vec<Option<ResultState>>,
    /// 2P result for each slot, parallel to `set_results`; empty in single
    /// play. The multi-song table splits every metric column by this.
    pub set_results_2p: Vec<Option<ResultState>>,
    /// 选曲页的生存模式开关；血量归零时终止播放进结算页。
    pub survival: bool,
    /// 随机谱面：开启时 BMS 重摇 #RANDOM / #SWITCH 分支，OJN 用混乱戒指
    /// 式的 7 轨随机置换；关闭时 BMS 固定 RANDOM 1 / CASE 1。实际 seed 与
    /// 置换记进回放 env，回放与结算页重开都按冻结值复现。
    pub random_chart: bool,
    /// 选曲页三态特效：0 正常下落 / 1 4D Notes / 2 Speed Bat。
    pub note_fx: u8,
    /// 播放→速度档位（1..20 对应 0.3x..4.0x，5 = 正常 1.0x）。纯会话
    /// 状态：多选连播跨曲目保留，不写 settings.ini。
    pub music_gear: u8,
    /// 手动演奏轨道数（3 / 5 / 7），默认 7。少于 7 时保留中间轨道，
    /// 其余轨道隐藏并由原版等价的逐通道 AUTO 演奏。
    pub key_count: u8,
    /// 连播当前血量，跨曲目继承。
    pub set_life: i32,
    /// 进入当前曲时的血量；播放页「重新开始」回到这个值。
    pub set_entry_life: i32,
    /// First row shown in the multi-song results table.
    pub results_scroll: usize,
    pub libraries: Vec<Library>,
    pub lib_ui: LibUi,
    /// 等级输入弹框：首次播放无谱面歌曲、右键「生成谱面」、或导出
    /// 时遇到未生成谱面的歌曲都会打开它。
    pub chart_prompt: Option<ChartPrompt>,
    /// 生成谱面的后台任务；Some 时显示进度面板并吞掉输入。
    pub chart_job: Option<ChartJob>,
    /// 当前获得键盘输入的文本框（搜索 / 等级上下限 / 下落速度 / 判定偏移 /
    /// 生成谱面的等级）。
    pub edit: Option<(EditField, String)>,
    /// 短状态 / 警告文字，在选曲页的「已选歌曲信息」处显示。
    pub notice: Option<String>,
    /// 本次警告出现的时间，超过 3 秒即恢复已选歌曲信息。
    pub notice_at: Instant,
    /// 设置页「重置为默认」的二次确认窗体。
    pub confirm_reset: bool,
    /// 重置确认窗体里的「同时恢复默认键位」是否勾选。
    pub reset_keybinds: bool,
    /// 设置页「按键设置」面板是否展开。
    pub keybind_open: bool,
    /// 正在等待用户按下某个键的槽位（0..SLOT_COUNT-1）；Some 时吞掉其它输入。
    pub keybind_capture: Option<u8>,
    /// 启动时枚举到的系统 MIDI 输出端口，供设置页循环选择与能力展示。
    pub midi_devices: Vec<crate::midi::MidiDevice>,
    /// 音量拖动中只改内存/音频，松手后统一写一次 settings.ini，避免每个
    /// 1% 步长都做一次同步读盘+写盘。
    pub volume_dirty: bool,
    /// 拖动中的音量轨道 kind（0/1/2）；按下时锁定，松手时清空。
    pub volume_drag: Option<u8>,
    pub filter: SelectFilter,
    pub select: SelectState,
    pub sort: SortKey,
    pub sort_desc: bool,
    /// 布局输入版本号；`game::update` 发现筛选/排序等变化时递增，
    /// `ListCache` 据此决定是否需要重算列表，主循环据此决定是否需要
    /// 重建本帧的 Draw 列表。
    /// 文件夹排序的第一层（文件夹）展开编号；`0..0x7fff`。
    pub expanded_folder: Option<u16>,
    /// 当前展开的歌曲层组编号；文件夹排序的第二层用 `0x8000 | hash`，
    /// 其它排序（歌曲名）仍是单层组编号。滚出可见区会自动清掉。
    pub expanded_group: Option<u16>,
    /// 上一帧列表的可见窗口 (start, max_rows)，供「滚出后重新聚合」判定。
    pub list_visible: (usize, usize),
    pub layout_rev: u64,
    pub multi_select: bool,
    /// 多选连播的顺序模式；false=顺序，true=随机（开播时洗牌一次）。
    pub random_order: bool,
    pub context: Option<ContextMenu>,
    /// 0.5 秒测量窗口结算出的帧率，由 main.rs 的 about_to_wait 写入；
    /// 静态屏无帧时显示 0，游玩界面 HUD 显示。
    pub fps: f64,
    /// 当前显示器的刷新率（Hz），由 main.rs 在窗口创建 / 跨屏移动时写入。
    /// 垂直同步开启时帧率上限跟随它，设置页也据此显示「跟随显示器」。
    /// 0 表示平台未报告。
    pub refresh_hz: u32,
    pub screen: Screen,
    /// 拖拽悬停提示（HoveredFile / HoveredFileCancelled）。
    pub drop_hint: bool,
    /// 回放管理页状态；只在打开该页时填列表。
    pub replay_ui: ReplayUi,
    /// Recorded replays of the current PLAY set, in play order, not yet on
    /// disk (an AUTO set records none). Only the results-screen "save replay"
    /// button writes them; leaving the results screen discards them silently.
    pub pending_replays: Vec<crate::replay::ReplayFile>,
    /// Frozen replay for each slot of a replay set; multi-select replay play
    /// is a real set, so 联播 and 上一首/下一首 reuse the normal queue paths.
    pub replay_set: Vec<Option<crate::replay::ReplayFile>>,
    /// This run is a replay viewing, not a live run: results must not offer
    /// "save replay" and the play screen hides the segment-practice hint.
    pub replay_viewing: bool,
    /// 批量导入后台任务；Some 时显示进度面板并吞掉输入。
    pub import_job: Option<ImportJob>,
    /// Long file / decode / export work, serialised off the event loop.
    pub bg_jobs: Vec<BgJob>,
    /// One Text result handed from an export job to a later rescan job.
    pub bg_text: Option<String>,
    /// Destination-library picker shared by song and companion-replay import.
    pub lib_pick: Option<LibPick>,
    /// Per-song-folder library roots chosen in that picker; consumed by the
    /// import worker through `ImportCtx`.
    pub import_targets: HashMap<PathBuf, PathBuf>,
    /// Refusals from the per-kind library check, folded into the completion
    /// notice so a later "import finished" message cannot hide them.
    pub import_warnings: Vec<String>,
    pub audio: AudioEngine,
    /// Ordered fallback chain; `gfx.rs` picks the first font with the glyph.
    pub font: Vec<FontBytes>,
    pub skin: Skin,
    /// 双打角色选择窗口（选曲页红色「双打」按钮 / 回放管理页「挑战」）。
    pub double_prompt: Option<DoublePrompt>,
    /// 当前连播组的双打设置；None 表示普通单区游玩。
    pub double: Option<DoubleSetup>,
    /// 单曲结算时并列的 2P 成绩。
    pub double_result: Option<ResultState>,
}

/// 收藏列表：一行一个 .ojn 路径，UTF-8，写坏的行忽略。
fn favorites_path() -> PathBuf {
    let name = "favorites.cfg";
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return dir.join(name);
        }
    }
    PathBuf::from(name)
}

fn load_favorites() -> HashSet<PathBuf> {
    fs::read_to_string(favorites_path())
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default()
}

fn save_favorites(set: &HashSet<PathBuf>) -> std::io::Result<()> {
    let mut lines: Vec<String> = set.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    lines.sort();
    let mut text = String::from("# o2mania-rs 收藏歌曲（每行一个 .ojn 路径）\n");
    for l in lines {
        text.push_str(&l);
        text.push('\n');
    }
    fs::write(favorites_path(), text)
}

/// 播放→速度：原版 `0xa0368` 是 0.2 步进的全局 float，0.3 下限保护、
/// 4.0 上限，正常档 1.0。用整数档位（1..20）表达，避免浮点累积漂移；
/// 下两档被 0.3 钳住，正好对应原版的下限保护。
pub fn music_rate(gear: u8) -> f32 {
    (0.2 * gear.clamp(1, 20) as f32).max(0.3)
}

/// 正常速度对应的档位（1.0x）。
pub const MUSIC_GEAR_NORMAL: u8 = 5;

pub fn note_fx_label(fx: u8) -> &'static str {
    match fx {
        1 => "4D Notes",
        2 => "Speed Bat",
        _ => "正常下落",
    }
}

/// Chart-millisecond timestamp for an input event arriving at `t`. `None`
/// when no song is running; those events never reach `Play::update`.
pub fn chart_time_at(app: &App, t: Instant) -> Option<f64> {
    match &app.screen {
        Screen::Playing(p) => Some(p.clock.at(t)),
        _ => None,
    }
}

/// Visible lane range for a key count: the centre `n` of the 7 OJN channels.
pub fn lane_range(key_count: u8) -> (usize, usize) {
    let n = match key_count {
        3 => 3,
        5 => 5,
        _ => LANE_COUNT,
    };
    ((LANE_COUNT - n) / 2, n)
}

impl App {
    /// 多选右键菜单「收藏已选」的标签与动作共用这个判定：按歌曲去重后
    /// 全部已收藏才为 true。空选、混合、全未收藏都为 false（显示「收藏已选」）。
    pub fn selected_all_favorited(&self) -> bool {
        if self.selected.is_empty() {
            return false;
        }
        self.selected.iter().all(|r| {
            self.songs
                .get(r.song)
                .map(|s| self.favorites.contains(&s.path))
                .unwrap_or(false)
        })
    }

    pub fn new(config: Config) -> Self {
        let font = load_cjk_font();
        let skin = Skin::load();
        let libraries = load_libraries(&config.songs_dir);
        // The full library walk moved to `main.rs::resumed`, once the window
        // and GPU exist. Build the empty state here so the shell can appear
        // before the scan; `rescan` fills every songs-derived field below.
        let songs = Vec::new();
        let difficulty = config.difficulty;
        let mut audio = AudioEngine::new(config.master_volume);
        audio.set_key_volume(config.key_volume);
        audio.set_bg_volume(config.bg_volume);
        let covers = (0..songs.len()).map(|_| CoverState::Pending).collect();
        let song_difficulty = songs
            .iter()
            .map(|s| pick_difficulty(s, difficulty).unwrap_or(Difficulty::Hard))
            .collect();
        let song_folders = songs.iter().map(folder_sort_of).collect();
        let cover_size = CoverSize::from_u8(config.cover_size);
        let midi_devices = crate::midi::devices();
        let life_max = JudgeRule::new(config.judge_mode, config.judge_difficulty).life_max();
        App {
            config,
            songs,
            song_difficulty,
            song_folders,
            selected: HashSet::new(),
            favorites: load_favorites(),
            cover_size,
            cover_cache_size: cover_size,
            cover_cache_thumb: cover_size.use_thumbnail(),
            midi_devices,
            covers,
            cover_lru: Vec::new(),
            cover_big: None,
            set_list: Vec::new(),
            set_index: 0,
            set_total: 0,
            set_results: Vec::new(),
            set_results_2p: Vec::new(),
            survival: false,
            random_chart: false,
            note_fx: 0,
            music_gear: 5,
            key_count: 7,
            set_life: life_max,
            set_entry_life: life_max,
            results_scroll: 0,
            libraries,
            lib_ui: LibUi::new(),
            chart_prompt: None,
            chart_job: None,
            edit: None,
            notice: None,
            notice_at: Instant::now(),
            confirm_reset: false,
            reset_keybinds: false,
            keybind_open: false,
            keybind_capture: None,
            volume_dirty: false,
            volume_drag: None,
            filter: SelectFilter::default(),
            select: SelectState {
                cursor: 0, scroll: 0, jump_scroll: 0, jump_open: None,
                difficulty,
            },
            sort: SortKey::Title,
            sort_desc: false,
            expanded_folder: None,
            expanded_group: None,
            list_visible: (0, 0),
            layout_rev: 0,
            multi_select: false,
            random_order: false,
            context: None,
            fps: 60.0,
            refresh_hz: 0,
            screen: Screen::Select,
            drop_hint: false,
            replay_ui: ReplayUi::default(),
            double_prompt: None,
            double: None,
            double_result: None,
            pending_replays: Vec::new(),
            replay_set: Vec::new(),
            replay_viewing: false,
            import_job: None,
            bg_jobs: Vec::new(),
            bg_text: None,
            lib_pick: None,
            import_targets: HashMap::new(),
            import_warnings: Vec::new(),
            audio,
            font,
            skin,
        }
    }

    /// Bounds the decoded-cover cache; kept in sync with `THUMB_SLOTS` in
    /// `gfx.rs`, which also holds one Arc per cached cover.
    const COVER_CACHE_MAX: usize = 24;
    /// 一帧最多提交几张封面解码。窗口拉高会一次露出很多新行；解码放到
    /// `thread::scope` 的 worker 上并行（本帧最多 2 个），限量避免一次
    /// 读盘 + 解 JPEG 堆积。
    const COVER_DECODE_PER_FRAME: usize = 2;

    /// Drop the decoded select-screen RGBA once, on the Select -> another
    /// screen transition. Called from the two screen-assignment points in
    /// `update` / `apply_action`; `ensure_covers` only runs on Select frames,
    /// so doing it here replaces a full O(songs.len()) pass every render
    /// frame during playback. `CoverState::Pending` costs no memory, so the
    /// pass is pure bookkeeping and must happen exactly once.
    pub fn drop_select_covers(&mut self) {
        for c in &mut self.covers {
            if matches!(c, CoverState::Ready(_)) {
                *c = CoverState::Pending;
            }
        }
        self.cover_lru.clear();
    }

    /// Decode covers for the rows actually drawn (at most COVER_DECODE_PER_FRAME
    /// per frame, on scoped worker threads), and evict decoded RGBA past the
    /// LRU cap. A coverless chart gets the shared bundled default in `Ready`,
    /// so its atlas upload is cached and it is never re-decoded. Returns true
    /// when a state changed and the frame must be drawn again for the cover.
    pub fn ensure_covers(&mut self, drawn_songs: &[usize]) -> bool {
        let replays = matches!(self.screen, Screen::Replays);
        if !matches!(self.screen, Screen::Select | Screen::Replays) {
            // Playing / results need only `Play::bga`. The decoded covers are
            // dropped once on leaving Select (see `drop_select_covers`), not
            // by an O(library size) scan on every render frame.
            return false;
        }
        // The replay detail panel always shows the full (Large-size) cover,
        // independent of the song list's current cover-size setting.
        let want_thumb = !replays && self.cover_size.use_thumbnail();
        if self.covers.len() != self.songs.len() {
            self.covers = (0..self.songs.len()).map(|_| CoverState::Pending).collect();
            self.cover_lru.clear();
        }
        // Switching sizes also switches the source bytes (thumbnail vs full
        // JPEG), so already-decoded RGBA is the wrong image -- including the
        // bundled fallback, which has its own 80x80 and 800x600 variants.
        if self.cover_cache_size != self.cover_size
            || self.cover_cache_thumb != want_thumb {
            for c in &mut self.covers {
                if matches!(c, CoverState::Ready(_)) {
                    *c = CoverState::Pending;
                }
            }
            self.cover_lru.clear();
            self.cover_cache_size = self.cover_size;
            self.cover_cache_thumb = want_thumb;
        }
        let mut want: Vec<usize> = drawn_songs.to_vec();
        want.sort_unstable();
        want.dedup(); // 按等级排序时同一首歌有多行，封面只需解码一次

        for &i in &want {
            self.cover_lru.retain(|&x| x != i);
            self.cover_lru.insert(0, i);
        }
        if self.cover_lru.len() > Self::COVER_CACHE_MAX {
            for &i in &self.cover_lru[Self::COVER_CACHE_MAX..] {
                if matches!(self.covers[i], CoverState::Ready(_)) {
                    self.covers[i] = CoverState::Pending;
                }
            }
            self.cover_lru.truncate(Self::COVER_CACHE_MAX);
        }
        // Up to two independent image decodes per frame; run them on worker
        // threads so a large 800x600 JPEG cannot stall the render frame.
        let todo: Vec<usize> = want.into_iter()
            .filter(|&i| matches!(self.covers[i], CoverState::Pending))
            .take(Self::COVER_DECODE_PER_FRAME)
            .collect();
        let changed = !todo.is_empty();
        if changed {
            let use_thumb = want_thumb;
            let songs = &self.songs;
            let mut out: Vec<Option<Arc<BgaImage>>> = (0..todo.len()).map(|_| None).collect();
            std::thread::scope(|scope| {
                for (&i, slot) in todo.iter().zip(out.iter_mut()) {
                    scope.spawn(move || {
                        // Charts with no artwork (VOS, empty OJN cover
                        // segment, DJMAX without Eyecatch) show the bundled
                        // default. The stable shared Arc keeps every such
                        // song on one cached thumbnail in gfx's atlas.
                        *slot = Some(load_song_cover(&songs[i], use_thumb)
                            .unwrap_or_else(|| default_cover_for(use_thumb)));
                    });
                }
            });
            for (&i, img) in todo.iter().zip(out) {
                if let Some(img) = img {
                    self.covers[i] = CoverState::Ready(img);
                }
            }
        }
        changed
    }
}

/// One BGA switch / opacity event with the image already resolved to an
/// index in `BgaTrack::frames`. A `#BMPxx` video definition carries `video`
/// instead of `image`; both `None` means an opacity-only event.
struct TrackEvent {
    time_ms: f64,
    layer: usize,
    image: Option<usize>,
    video: Option<u32>,
    opacity: Option<f32>,
}

/// One video file and its playback state, keyed by the `#BMPxx` / `bga_header`
/// id (or `VIDEOFILE_ID` for `#VIDEOFILE`). Angolmois INTERNALS: a video
/// "plays while it is in display", so the reader exists only while some BGA
/// layer shows this id; re-entering display restarts it from the beginning,
/// unless the file failed to open in the first place. `since_ms` is the chart
/// time at which the current display began.
/// `open_failed` keeps a missing/corrupt file from being retried on every
/// 60 Hz tick (and printing an error each time) while its id stays displayed.
#[cfg(windows)]
struct VideoSlot {
    path: std::path::PathBuf,
    reader: Option<crate::video::VideoReader>,
    since_ms: f64,
    last: Option<Arc<VideoPlanes>>,
    open_failed: bool,
}

/// Runtime state of the BMS BGA: the decoded `#BMPxx` images, the layer
/// timeline, and (on Windows) one Media Foundation reader per video in display.
pub struct BgaTrack {
    /// Decoded `#BMPxx` images; `TrackEvent.image` / `Draw::BgaFrame` index
    /// into this vector, so its order stays stable across frames. Video
    /// frames no longer occupy a slot here: they travel as GPU planes.
    frames: Vec<Arc<BgaImage>>,
    events: Vec<TrackEvent>,
    cursor: usize,
    active: [Option<usize>; 4],
    /// Video definition id in display on each BGA layer.
    active_video: [Option<u32>; 4],
    opacity: [f32; 4],
    #[cfg(windows)]
    videos: std::collections::HashMap<u32, VideoSlot>,
    /// VCQ/VCM script player for DJMAX Online BGA (pure Rust, all platforms).
    djmax: Option<DjmaxBgaPlayer>,
    /// Latest 60 Hz GPU draw records, published for the render thread.
    gpu: Option<Arc<GpuBgaFrame>>,
}

/// Find a BMS resource file: charts often omit the extension or declare a
/// different one than the file on disk.
fn find_bms_resource(dir: &Path, name: &str) -> Option<PathBuf> {
    let base = dir.join(name.replace('\\', "/"));
    let mut candidates = vec![base.clone()];
    for ext in ["bmp", "png", "jpg", "jpeg", "BMP", "PNG", "JPG"] {
        candidates.push(base.with_extension(ext));
    }
    candidates.into_iter().find(|p| p.is_file())
}

fn decode_bms_image(path: &Path, crop: Option<[u32; 4]>) -> Option<Arc<BgaImage>> {
    let img = decode_bga(&fs::read(path).ok()?)?;
    let Some([x1, y1, x2, y2]) = crop else { return Some(img) };
    Some(crop_bga(&img, x1, y1, x2, y2).unwrap_or(img))
}

/// Video ids are only meaningful where Media Foundation readers exist.
/// On other platforms `video_layers()` must stay all-None so the BASE atlas
/// layer is drawn (and a video-only chart falls back to the cover).
#[cfg(windows)]
fn track_video_id(t: &BgaTimeline, bmp: u16) -> Option<u32> {
    t.bmp_videos.contains_key(&bmp).then_some(bmp as u32)
}
#[cfg(not(windows))]
fn track_video_id(_t: &BgaTimeline, _bmp: u16) -> Option<u32> { None }

/// One decoded DJMAX BGA sprite (PNG / JPEG -> RGBA8).
struct DjmaxSprite {
    w: u32,
    h: u32,
    rgba: Arc<Vec<u8>>,
}

/// The original's DJMAX BGA is script-driven: `VCQF` schedules `VCMF` clips
/// on ten tracks, and each clip cycles its sprites through quad keyframes.
/// This player resolves sprites from `Song/<Tag>/BGA` or straight out of the
/// XIP2 pak, and publishes one `GpuBgaFrame` of rotated-quad records per
/// 60 fps frame. The GPU rasterises them; the CPU never walks pixels. Records
/// are only rebuilt when the frame number or the record signature changes.
struct DjmaxBgaPlayer {
    timeline: djmax_bga::Timeline,
    disk_bga: Option<PathBuf>,
    /// All archives of the song; scripts and sprites may be split across them.
    paks: Vec<crate::pak::PakArchive>,
    /// Normalized `song/<tag>/bga/` prefix for exact pak lookups.
    pak_bga: Option<String>,
    sprites: HashMap<String, Option<Arc<DjmaxSprite>>>,
    /// `CVCXBGA`'s stateful clip array (`0x34c`), advanced once per BGA frame.
    clip_array: djmax_bga::ClipArray,
    last_frame: Option<u32>,
    last: Option<Arc<GpuBgaFrame>>,
    /// Signature of the records that produced `last`. Clips without slopes
    /// repeat the same draw records for many VCQ frames; rebuilding those
    /// vertex lists (and re-uploading sprites) is avoided by the cache.
    last_jobs: Option<u64>,
    /// Eyecatch cover used before the first clip / between clips.
    cover: Option<Arc<BgaImage>>,
}

/// Hash only the fields that the two draw functions actually consume.
fn jobs_key(jobs: &[(String, djmax_bga::Transform)]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    jobs.len().hash(&mut h);
    for (name, t) in jobs {
        name.hash(&mut h);
        for v in t.origin.iter().chain(t.quad.iter()).chain(t.uv.iter()).chain(t.color.iter()) {
            v.to_bits().hash(&mut h);
        }
        t.alpha.to_bits().hash(&mut h);
        t.rotation.to_bits().hash(&mut h);
        (t.blend.src, t.blend.dest).hash(&mut h);
    }
    h.finish()
}

fn norm_path(s: &str) -> String {
    s.replace('\\', "/").to_ascii_lowercase()
}

/// Look a BGA script / sprite up in every pak of the song. The original
/// enumerates `<tag>.pak` then `<tag>_%04d.pak`, so a script's clips and
/// sprites need not live in the same archive as the `.vcq` itself.
fn read_pak_resource(
    paks: &[crate::pak::PakArchive],
    pak_bga: Option<&str>,
    name: &str,
) -> Option<Vec<u8>> {
    let keys = djmax_bga::resource_keys(name, pak_bga);
    for key in &keys {
        for p in paks {
            if let Ok(b) = p.read_named(key) {
                return Some(b);
            }
        }
    }
    None
}

/// Find the `BGA` folder of a song in the layouts the original and an
/// unpacked `.pak` produce: `Song/<Tag>/BGA`, `<Tag>/BGA`, `BGA`, and the
/// unpacked `ai/song/ai/BGA` shape where the pak's own folder sits between
/// the chart and the `Song` tree. Bounded so a huge library cannot stall the
/// play screen.
fn find_bga_dir(base: &Path, tag: &str) -> Option<PathBuf> {
    let mut queue = vec![base.to_path_buf()];
    let mut best: Option<((usize, usize), PathBuf)> = None;
    let mut visited = 0usize;
    while let Some(d) = queue.pop() {
        if visited >= 512 {
            break;
        }
        visited += 1;
        let Ok(rd) = fs::read_dir(&d) else { continue };
        let mut children = Vec::new();
        for e in rd.flatten() {
            let p = e.path();
            if !p.is_dir() {
                continue;
            }
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let parent = p.parent().and_then(|n| n.file_name()).and_then(|n| n.to_str()).unwrap_or("");
            if name.eq_ignore_ascii_case("BGA") {
                // Prefer the one whose parent is the song's tag folder, then
                // the shallowest remaining candidate.
                let rank = if parent.eq_ignore_ascii_case(tag) { 0 } else { 1 };
                let depth = p.components().count();
                let key = (rank, depth);
                if best.as_ref().map_or(true, |(b, _)| key < *b) {
                    best = Some((key, p.clone()));
                }
            }
            if p.components().count().saturating_sub(base.components().count()) < 4 {
                children.push(p);
            }
        }
        queue.extend(children);
    }
    best.map(|(_, p)| p)
}

fn case_file(dir: &Path, want: &str) -> Option<PathBuf> {
    let exact = dir.join(want);
    if exact.is_file() {
        return Some(exact);
    }
    let rd = fs::read_dir(dir).ok()?;
    for e in rd.flatten() {
        let p = e.path();
        if p.is_file() && p.file_name().and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(want))
        {
            return Some(p);
        }
    }
    None
}

impl DjmaxBgaPlayer {
    /// Look for `Song/<Tag>/BGA/<Tag>_ORG.vcq` (or the same inside the pak)
    /// and load every `.vce` clip the timeline references.
    fn open(
        chart: &Path,
        dj: &DjmaxSong,
        paks: Vec<crate::pak::PakArchive>,
        cover: Option<Arc<BgaImage>>,
    ) -> Option<Self> {
        let dir = chart.parent().unwrap_or_else(|| Path::new("."));
        // The chart may sit at the client root, in an unpacked pak folder, or
        // in a `Song` subtree; search both it and its parent.
        let mut disk_bga = None;
        for base in [dir.to_path_buf(), dir.parent().unwrap_or(dir).to_path_buf()] {
            if let Some(p) = find_bga_dir(&base, &dj.tag) {
                disk_bga = Some(p);
                break;
            }
        }
        let vcq_name = format!("{}_ORG.vcq", dj.tag);
        let mut vcq_bytes = disk_bga.as_ref()
            .and_then(|d| case_file(d, &vcq_name))
            .and_then(|p| fs::read(p).ok());
        // Otherwise find any `*_ORG.vcq` in the BGA directory.
        if vcq_bytes.is_none() {
            if let Some(d) = &disk_bga {
                if let Ok(rd) = fs::read_dir(d) {
                    for e in rd.flatten() {
                        let p = e.path();
                        let n = p.file_name().and_then(|x| x.to_str()).unwrap_or("").to_ascii_lowercase();
                        if n.ends_with("_org.vcq") {
                            vcq_bytes = fs::read(&p).ok();
                            if vcq_bytes.is_some() {
                                break;
                            }
                        }
                    }
                }
            }
        }
        let mut pak_bga = None;
        if vcq_bytes.is_none() {
            // Prefer the song's own BGA folder, but accept any `_ORG.vcq` in
            // the song's archives: some packs name the folder differently
            // from the `.pt` tag, and requiring an exact prefix silently
            // disabled the whole BGA.
            let folder = format!("song/{}/bga/", dj.tag.to_ascii_lowercase());
            let mut fallback: Option<(usize, String)> = None;
            'outer: for (pi, p) in paks.iter().enumerate() {
                for e in &p.entries {
                    let n = norm_path(&e.name);
                    if !djmax_bga::is_vcq_name(&n) {
                        continue;
                    }
                    let dir_pre = djmax_bga::entry_dir(&n);
                    if n.contains(&folder) {
                        vcq_bytes = p.read_named(&e.name).ok();
                        pak_bga = dir_pre;
                        if vcq_bytes.is_some() {
                            break 'outer;
                        }
                    } else if fallback.is_none() {
                        fallback = Some((pi, e.name.clone()));
                    }
                }
            }
            if vcq_bytes.is_none() {
                if let Some((pi, name)) = fallback {
                    vcq_bytes = paks[pi].read_named(&name).ok();
                    pak_bga = djmax_bga::entry_dir(&name);
                }
            }
        }
        let Some(vcq_bytes) = vcq_bytes else {
            eprintln!("[djmax-bga] {}: no VCQ timeline (disk={:?}, {} pak(s))",
                dj.tag, disk_bga, paks.len());
            return None;
        };
        let vcq = match djmax_bga::parse_vcq(&vcq_bytes) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[djmax-bga] {}: VCQ rejected: {e}", dj.tag);
                return None;
            }
        };
        let mut clips = HashMap::new();
        for t in &vcq.tracks {
            for ev in &t.events {
                let Some(name) = ev.clip.as_deref() else { continue };
                if clips.contains_key(name) {
                    continue;
                }
                // `0x413300` / `0x413341`: every `.vce` / `.vci` resource
                // gets the `0x412ac0` XOR stream in the resource layer,
                // whether it came from a pak or from disk. `PakArchive::read`
                // already does it for pak entries; disk files need it here.
                let bytes = disk_bga.as_ref()
                    .and_then(|d| case_file(d, name))
                    .and_then(|p| fs::read(p).ok())
                    .map(|b| djmax_bga::unmask_vce(&b))
                    .or_else(|| read_pak_resource(&paks, pak_bga.as_deref(), name));
                match bytes.and_then(|b| djmax_bga::parse_vcm(&b).ok()) {
                    Some(clip) => { clips.insert(name.to_string(), clip); }
                    None => eprintln!("[djmax-bga] {}: clip {name} missing or unreadable", dj.tag),
                }
            }
        }
        let timeline = djmax_bga::Timeline::new(vcq, clips);
        if !timeline.has_events() || timeline.clips.is_empty() {
            eprintln!("[djmax-bga] {}: no usable clip events ({} clips)", dj.tag, timeline.clips.len());
            return None;
        }
        let clip_array = timeline.clip_array();
        Some(Self {
            timeline,
            clip_array,
            disk_bga,
            paks,
            pak_bga,
            sprites: HashMap::new(),
            last_frame: None,
            last: None,
            last_jobs: None,
            cover,
        })
    }

    fn read_resource(&self, name: &str) -> Option<Vec<u8>> {
        if let Some(d) = &self.disk_bga {
            if let Some(p) = case_file(d, name) {
                if let Ok(b) = fs::read(p) {
                    return Some(b);
                }
            }
        }
        read_pak_resource(&self.paks, self.pak_bga.as_deref(), name)
    }

    fn sprite(&mut self, name: &str) -> Option<Arc<DjmaxSprite>> {
        if let Some(v) = self.sprites.get(name) {
            return v.clone();
        }
        let img = self.read_resource(name)
            .and_then(|b| image::load_from_memory(&b).ok())
            .map(|i| {
                let r = i.to_rgba8();
                Arc::new(DjmaxSprite { w: r.width(), h: r.height(), rgba: Arc::new(r.into_raw()) })
            });
        self.sprites.insert(name.to_string(), img.clone());
        img
    }

    /// Frame of the VCQ timeline (1/60 s of rate-scaled chart time after the
    /// lead-in). `None` means no clip is active, so the cover stays as the
    /// backdrop. The result is a list of GPU draw records, not pixels: the
    /// clip array and the four rotated vertices per record are all the CPU
    /// work done here (a few microseconds), on the BGA worker thread.
    fn frame_at(&mut self, frame: u32) -> Option<Arc<GpuBgaFrame>> {
        if self.last_frame == Some(frame) {
            return self.last.clone();
        }
        // `0x45eb50` advances a stateful clip array one frame at a time.
        // Rebuild and replay only on seek / backwards jumps; normal playback
        // (including a few skipped BGA frames at high render fps) fast-
        // forwards from the previous frame instead.
        let from = match self.last_frame {
            Some(prev) if frame > prev && frame - prev <= 64 => prev + 1,
            _ => 0,
        };
        if from == 0 {
            self.clip_array = self.timeline.clip_array();
        }
        for f in from..frame {
            self.timeline.records_at(&mut self.clip_array, f);
        }
        self.last_frame = Some(frame);
        let t_records = self.timeline.records_at(&mut self.clip_array, frame);
        // `0x45f024` resolves each group's sprite from its active keyframe
        // before `0x460da0` pushes the record, so the name is already part of
        // the draw record. Records arrive in clip-array then group order.
        let jobs: Vec<(String, djmax_bga::Transform)> = t_records
            .into_iter().map(|r| (r.image, r.transform)).collect();
        let key = jobs_key(&jobs);
        if self.last_jobs == Some(key) {
            // Identical records produce identical vertices; keeping the last
            // frame means the GPU can simply re-draw the same cached texture
            // set without any re-upload.
            return self.last.clone().or_else(|| self.cover_frame());
        }
        self.last_jobs = Some(key);
        if jobs.is_empty() {
            // `0x460d40` draws the record array and clears it; no Clear()
            // was found in that path. With no records the previous composed
            // frame (or the Eyecatch cover before the first clip) is held.
            return self.last.clone().or_else(|| self.cover_frame());
        }
        let mut quads = Vec::with_capacity(jobs.len());
        let mut sprites: Vec<GpuSprite> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        for (name, t) in jobs {
            if name.is_empty() {
                // `0x45f042`: an imageless group still pushes a draw record,
                // rendered as the fixed 800x600 rectangle with no texture.
                quads.push(gpu_quad(&t, None));
            } else if let Some(s) = self.sprite(&name) {
                let idx = match index.get(&name) {
                    Some(&i) => i,
                    None => {
                        let i = sprites.len();
                        sprites.push(GpuSprite {
                            w: s.w,
                            h: s.h,
                            rgba: Arc::clone(&s.rgba),
                        });
                        index.insert(name.clone(), i);
                        i
                    }
                };
                quads.push(gpu_quad(&t, Some(idx)));
            }
        }
        let frame = Arc::new(GpuBgaFrame { quads, sprites, videos: Vec::new() });
        self.last = Some(frame.clone());
        Some(frame)
    }

    /// Before the first clip the panel shows the Eyecatch. The cover is
    /// uploaded once as a plain BGA layer by the renderer, so an empty GPU
    /// record list means "keep the previous frame".
    fn cover_frame(&self) -> Option<Arc<GpuBgaFrame>> {
        None
    }
}

/// The original's D3D canvas is 800x600 stretched to the backbuffer
/// (`0x4fbd3c` = 800.0, `0x4fe3d8` = 600.0 in the no-image draw path).
/// GPU records keep that logical space; `gfx.rs` scales them into its 4:3
/// BGA target (1024x768) with one uniform 1.28 factor (sx == sy), then a
/// full-screen quad stretches the target to the viewport. A uniform scale +
/// pad would letterbox a second time and crop the top/bottom on non-4:3
/// windows. The old square target needed independent x/y factors; it no
/// longer does.
/// Build one D3DPT_TRIANGLESTRIP draw record from an evaluated keyframe.
/// `0x45f06a`..`0x45f1cd` rotates the keyframe quad about its origin and
/// writes four vertices in slot order 0,1,3,2 (`0x45f15b`):
///   x = origin.x + cos*qx - sin*qy
///   y = origin.y + sin*qx + cos*qy
/// `0x45f33e`..`0x45f3d1` expands the UV rect (u0,v0,du,dv) into
/// (u0,v0),(u0+du,v0),(u0,v0+dv),(u0+du,v0+dv) by vertex slot. The GPU
/// sampler is set to Repeat, which is exactly D3DTADDRESS_WRAP installed by
/// `0x411017` / `0x41102a`, so UVs outside [0,1) tile the sprite.
fn gpu_quad(t: &djmax_bga::Transform, sprite: Option<usize>) -> GpuQuad {
    if sprite.is_none() {
        // `0x45f04a` branches on the clip's image count: imageless clips go
        // through `0x45f1d4` and draw the fixed 800x600 canvas rectangle
        // (`0x4fbd3c` / `0x4fe3d8`), NOT the rotated keyframe quad. Feeding
        // `t.quad` here painted the 1x1 white texel as whatever shape the
        // slopes produced -- small white squares and hair-thin horizontal
        // lines over the BGA, which the original never drew.
        let (w, h) = (djmax_bga::LOGICAL_W, djmax_bga::LOGICAL_H);
        return GpuQuad {
            v: [[0.0, 0.0], [w, 0.0], [0.0, h], [w, h]],
            uv: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            // `0x45f23f` forces the imageless record's D3DCOLOR alpha to 0xff.
            color: [t.color[0] / 255.0, t.color[1] / 255.0, t.color[2] / 255.0, 1.0],
            alpha: 1.0,
            blend: GpuBlend { src: t.blend.src, dest: t.blend.dest },
            sprite: None,
        };
    }
    let rad = t.rotation.to_radians();
    let (c, sn) = (rad.cos(), rad.sin());
    let mut v = [[0.0f32; 2]; 4];
    for esi in 0..4usize {
        let slot = [0usize, 1, 3, 2][esi];
        let qx = t.quad[esi * 2];
        let qy = t.quad[esi * 2 + 1];
        v[slot] = [
            t.origin[0] + c * qx - sn * qy,
            t.origin[1] + sn * qx + c * qy,
        ];
    }
    let (u0, v0, du, dv) = (t.uv[0], t.uv[1], t.uv[2], t.uv[3]);
    // Textured records use the truncated alpha word (`0x45f098`); the
    // imageless branch above already forced 0xff per `0x45f23f`.
    let alpha = t.alpha;
    GpuQuad {
        v,
        uv: [[u0, v0], [u0 + du, v0], [u0, v0 + dv], [u0 + du, v0 + dv]],
        color: [
            t.color[0] / 255.0,
            t.color[1] / 255.0,
            t.color[2] / 255.0,
            alpha,
        ],
        alpha,
        blend: GpuBlend { src: t.blend.src, dest: t.blend.dest },
        sprite,
    }
}

impl BgaTrack {
    fn from_timeline(t: &BgaTimeline, dir: &Path) -> Self {
        let mut ids: Vec<u16> = t.bmps.keys().copied().collect();
        ids.sort_unstable();
        // Resolve every definition's file name here: a #BMPxx crop may point
        // at another definition, so this step is order-dependent. The actual
        // file lookup + decode is independent and runs on bounded workers,
        // like the keysound decode in audio.rs. Both now run inside
        // the song-start worker, never on the event loop.
        let mut jobs: Vec<(u16, String, Option<[u32; 4]>)> = Vec::new();
        for id in ids {
            let def = &t.bmps[&id];
            let (name, crop) = match (&def.file, def.bga) {
                (Some(f), _) => (f.clone(), None),
                (None, Some((src, c))) => match t.bmps.get(&src).and_then(|d| d.file.clone()) {
                    Some(f) => (f, Some(c)),
                    None => continue,
                },
                _ => continue,
            };
            // A `#BMPxx` may declare a video file (LR2 / beatoraja packs do
            // this instead of `#VIDEOFILE`). It goes to its own VideoReader via
            // BgaTimeline.bmp_videos; feeding it to image::load_from_memory
            // would read the whole movie and always fail.
            if crate::bms::is_video_name(&name) {
                continue;
            }
            jobs.push((id, name, crop));
        }
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(8);
        let chunk = ((jobs.len() + workers - 1) / workers).max(1);
        let mut frames: Vec<Option<Arc<BgaImage>>> = (0..jobs.len()).map(|_| None).collect();
        std::thread::scope(|scope| {
            for (jobs_part, out_part) in jobs.chunks(chunk).zip(frames.chunks_mut(chunk)) {
                scope.spawn(move || {
                    for (i, (_, name, crop)) in jobs_part.iter().enumerate() {
                        let Some(path) = find_bms_resource(dir, name) else { continue };
                        out_part[i] = decode_bms_image(&path, *crop);
                    }
                });
            }
        });
        // Indices must stay stable: TrackEvent.image and frame_images() both
        // index into `images`, so assign them on this thread in job order.
        let mut images = Vec::new();
        let mut index = std::collections::HashMap::new();
        for ((id, _, _), img) in jobs.iter().zip(frames) {
            let Some(img) = img else { continue };
            index.insert(*id, images.len());
            images.push(img);
        }
        let events = t
            .events
            .iter()
            .map(|e| TrackEvent {
                time_ms: e.time_ms,
                layer: e.layer.index(),
                image: index.get(&e.bmp).copied(),
                video: track_video_id(t, e.bmp),
                opacity: e.opacity,
            })
            .collect();
        // Every declared video gets its own slot, so multiple `#BMPxx` videos
        // can be loaded and played (Angolmois INTERNALS). `#VIDEOFILE` uses a
        // synthetic id and is in display on the base layer from `#000`.
        #[cfg(windows)]
        let videos: HashMap<u32, VideoSlot> = t
            .bmp_videos
            .iter()
            .map(|(&id, path)| (id as u32, VideoSlot {
                path: path.clone(), reader: None, since_ms: 0.0, last: None, open_failed: false,
            }))
            .chain(t.video.as_deref().map(|path| (VIDEOFILE_ID as u32, VideoSlot {
                path: path.to_path_buf(), reader: None, since_ms: LEAD_IN_MS as f64,
                last: None, open_failed: false,
            })))
            .collect();
        #[cfg(windows)]
        let mut active_video: [Option<u32>; 4] = [None; 4];
        #[cfg(windows)]
        if videos.contains_key(&(VIDEOFILE_ID as u32)) {
            active_video[0] = Some(VIDEOFILE_ID as u32);
        }
        Self {
            frames: images,
            events,
            cursor: 0,
            active: [None; 4],
            #[cfg(windows)]
            active_video,
            #[cfg(not(windows))]
            active_video: [None; 4],
            opacity: [1.0; 4],
            #[cfg(windows)]
            videos,
            djmax: None,
            gpu: None,
        }
    }

    /// A DJMAX BGA has no `#BMPxx` events: the script player publishes a
    /// `GpuBgaFrame` of draw records for the 60 fps clock, reusing the same
    /// `Arc` while the frame number or record signature is unchanged.
    fn from_djmax(player: DjmaxBgaPlayer) -> Self {
        // Before the first VCQ clip the panel shows the Eyecatch, not an
        // empty 1x1 pixel stretched across the screen.
        let frames = vec![player.cover.clone().unwrap_or_else(|| {
            Arc::new(BgaImage { w: 1, h: 1, rgba: vec![0, 0, 0, 255] })
        })];
        Self {
            frames,
            events: Vec::new(),
            cursor: 0,
            // `advance` runs on the BGA worker; light the cover slot now so
            // the first frame has its Eyecatch backdrop (GPU mode samples it
            // from the atlas as the bottom layer).
            active: [Some(0), None, None, None],
            active_video: [None; 4],
            opacity: [1.0; 4],
            #[cfg(windows)]
            videos: HashMap::new(),
            djmax: Some(player),
            // The cover is the backdrop until the first clip; the GPU pass
            // samples it from the atlas as the bottom layer.
            gpu: Some(Arc::new(GpuBgaFrame { quads: Vec::new(), sprites: Vec::new(), videos: Vec::new() })),
        }
    }

    /// True when no event ever lights a BGA frame or video and there is no
    /// DJMAX player. Pure opacity/0B-0E events do not count: they only
    /// modulate a layer. Used to fall back to the song cover as the playing
    /// background.
    pub fn is_empty(&self) -> bool {
        if self.djmax.is_some() {
            return false;
        }
        if self.has_video() {
            return false;
        }
        self.events.iter().all(|e| e.image.is_none() && e.video.is_none())
    }

    /// True when a video will actually be in display at some point: seeded by
    /// `#VIDEOFILE`, or referenced by a channel event. A `#BMPxx` video that
    /// is declared but never placed must NOT turn on GPU mode, or the offscreen
    /// target would be cleared with neither a video nor a cover to fill it.
    /// Always false off Windows, where no Media Foundation reader exists.
    pub fn has_video(&self) -> bool {
        #[cfg(windows)]
        if self.active_video.iter().any(|v| v.is_some())
            || self.events.iter().any(|e| e.video.is_some()) { return true; }
        false
    }

    /// True when no video will ever reach the screen: either no video is in
    /// display anywhere on the timeline, or every declared reader failed to
    /// open. This, not "a video file exists", is what releases the LRC
    /// fallback: a declared HEVC file the system cannot decode -- or a chart
    /// whose `<stem>.mp4` is simply absent -- must not leave the play screen
    /// with neither video nor lyrics. `all()` is true for an empty `videos`
    /// map, so the no-video case needs no separate branch. Off Windows no
    /// Media Foundation reader exists, so the fallback is always allowed.
    pub fn video_playback_failed(&self) -> bool {
        #[cfg(windows)]
        let failed = !self.has_video() || self.videos.values().all(|s| s.open_failed);
        #[cfg(not(windows))]
        let failed = true;
        failed
    }

    /// Video definition id in display on each BGA layer (BASE..LAYER2).
    pub fn video_layers(&self) -> [Option<u32>; 4] {
        self.active_video
    }

    /// True for DJMAX / video charts: their BGA is assembled on the GPU.
    pub fn gpu_mode(&self) -> bool {
        self.djmax.is_some() || self.has_video()
    }

    /// Snapshot of the four BMS layers for the render thread.
    pub fn layers(&self) -> [Option<(usize, f32)>; 4] {
        let mut out = [None; 4];
        for i in 0..4 {
            out[i] = self.active.get(i).copied().flatten().map(|image| (image, self.opacity[i]));
        }
        out
    }

    /// Latest GPU draw records; the worker publishes an Arc snapshot.
    pub fn gpu_frame(&self) -> Option<Arc<GpuBgaFrame>> {
        self.gpu.clone()
    }

    /// Apply every event up to `now_ms`, then refresh every video in display.
    pub fn advance(&mut self, now_ms: f64) {
        while let Some(e) = self.events.get(self.cursor) {
            if e.time_ms > now_ms {
                break;
            }
            let l = e.layer.min(3);
            if let Some(i) = e.image {
                self.active[l] = Some(i);
                self.active_video[l] = None;
            } else if let Some(v) = e.video {
                self.active_video[l] = Some(v);
                self.active[l] = None;
            }
            if let Some(a) = e.opacity {
                self.opacity[l] = a;
            }
            self.cursor += 1;
        }
        #[cfg(windows)]
        if !self.videos.is_empty() {
            // `#VIDEOFILE` was seeded onto the base layer in `from_timeline`
            // and plays from `#000`; it is not a channel object, so once an
            // image or another video replaces it on 04 nothing brings it back.
            // Angolmois INTERNALS: "There may be multiple video files loaded
            // and played. It plays while it is 'in display', that is, not
            // replaced by other image or video via data command ... If one
            // video is shared among multiple layers, the playback status is
            // shared among them and may restart unexpectedly." Keep one reader
            // per id, shared by every layer showing it, and only while shown.
            let mut shown: Vec<(u32, usize)> = Vec::new();
            for l in 0..4 {
                if let Some(id) = self.active_video[l] {
                    if self.videos.contains_key(&id) && !shown.iter().any(|&(x, _)| x == id) {
                        shown.push((id, l));
                    }
                }
            }
            for (id, slot) in self.videos.iter_mut() {
                let displayed = shown.iter().any(|&(x, _)| x == *id);
                if displayed && slot.reader.is_none() && !slot.open_failed {
                    match crate::video::VideoReader::open(&slot.path) {
                        Some(reader) => {
                            slot.reader = Some(reader);
                            // `#VIDEOFILE` plays from `#000`; a `#BMPxx` video
                            // starts at the chart time its id came into display.
                            slot.since_ms = if *id == VIDEOFILE_ID as u32 {
                                LEAD_IN_MS as f64
                            } else { now_ms };
                            slot.last = None;
                        }
                        None => slot.open_failed = true,
                    }
                } else if !displayed && slot.reader.is_some() {
                    slot.reader = None;
                    slot.last = None;
                }
            }
            let mut layers: Vec<VideoLayer> = Vec::new();
            let mut fresh = false;
            for (id, layer) in shown {
                let Some(slot) = self.videos.get_mut(&id) else { continue };
                let Some(reader) = slot.reader.as_mut() else { continue };
                let planes = reader.frame_at((now_ms - slot.since_ms).max(0.0));
                let Some(planes) = planes else { continue };
                // `frame_at` reuses the same Arc between decoded frames; a new
                // GpuBgaFrame at every 60 Hz worker tick would make gfx's
                // Arc::ptr_eq compose gate fire every tick instead of at the
                // video's own 15/29.97 Hz cadence.
                if slot.last.as_ref().map_or(true, |old| !Arc::ptr_eq(old, &planes)) {
                    slot.last = Some(Arc::clone(&planes));
                    fresh = true;
                }
                layers.push(VideoLayer { id, layer, planes });
            }
            // Entering/leaving display changes the draw list even when no new
            // frame was decoded, so compare the displayed set as well.
            let same_set = self.gpu.as_ref().is_some_and(|f| {
                f.videos.len() == layers.len()
                    && f.videos.iter().zip(&layers).all(|(a, b)| a.id == b.id && a.layer == b.layer)
            });
            if (fresh || !same_set) && self.djmax.is_none() {
                self.gpu = Some(GpuBgaFrame::video_only(layers));
                diag::SNAPSHOTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        // VCQ frames stay on the rate-scaled chart clock at 60 frames per
        // second: `0x45eb93` multiplies `0x4558b0`'s half-second position by
        // 30.0, and `0x4558b0` divides by the music-rate word, so BGA, notes
        // and keysounds share one clock at any BPM or playback rate.
        if let Some(p) = &mut self.djmax {
            let frame = ((now_ms - LEAD_IN_MS).max(0.0) / 1000.0 * djmax_bga::FPS) as u32;
            if let Some(gpu) = p.frame_at(frame) {
                if self.gpu.as_ref().map_or(true, |old| !Arc::ptr_eq(old, &gpu)) {
                    diag::SNAPSHOTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                self.gpu = Some(gpu);
            }
            // Keep the layer lit even when the player has no records yet:
            // the GPU pass uses the Eyecatch cover as its bottom layer for
            // the gaps between clips.
        }
    }

    /// The list `Draw::BgaFrame` indexes into; no per-frame allocation.
    pub fn frame_images(&self) -> &[Arc<BgaImage>] {
        &self.frames
    }

    pub fn layer(&self, i: usize) -> Option<(usize, f32)> {
        self.active.get(i).copied().flatten().map(|image| (image, self.opacity[i]))
    }
}

/// Rank within one chart timestamp; a fixed order keeps same-time points
/// deterministic across frame groupings. Input edges are rank 2.
const RANK_AUTO: u8 = 0;
const RANK_AUTO_EVENT: u8 = 1;
const RANK_INPUT: u8 = 2;
const RANK_HOLD_TAIL: u8 = 3;
const RANK_EXPIRE: u8 = 4;
const RANK_SEGMENT_END: u8 = 5;
const RANK_DURATION: u8 = 6;

/// A state change with its OWN chart time. The engine consumes these in chart
/// time order; nothing reads the render frame's `now` as a judgement argument.
/// That is what makes 60 / 300 / 1100 Hz produce identical results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PointKind {
    Auto(usize),
    AutoEvent(usize),
    HoldTail(usize),
    Expire(usize),
    SegmentEnd,
    Duration,
}

#[derive(Debug, Clone, Copy)]
struct TimePoint {
    t: f64,
    rank: u8,
    kind: PointKind,
}

/// One merged step: either a deterministic point or a real player's edge.
#[derive(Debug, Clone, Copy)]
enum Step {
    Point(PointKind),
    Input(u8, bool),
}

/// Role-selection window for double play. Songs are frozen when it opens,
/// so the per-song replay pairing cannot drift while the modal is up.
#[derive(Debug, Clone)]
pub struct DoublePrompt {
    pub roles: [ZoneRole; 2],
    /// Frozen `playback_targets` at open time.
    pub songs: Vec<Row>,
    /// Replay scan rows (snapshot), and the indices available for each song.
    pub rows: Vec<crate::replay_ui::ReplayRow>,
    pub candidates: Vec<Vec<usize>>,
    pub picks: Vec<Option<usize>>,
    pub ensemble: bool,
    /// Side of a two-zone opponent replay to challenge (0 = 1P, 1 = 2P).
    pub challenge_side: u8,
    /// Open per-song replay dropdown, if any (global song index).
    pub pick_open: Option<u8>,
    /// Page of five songs shown by the per-song replay pairing list.
    pub pick_page: u8,
    /// 1 = waiting for the 1P keyboard, then 2, ...; > player count = done.
    /// Never 0: device_event only accepts a device when `device_step > 0`.
    pub device_step: u8,
}

/// Frozen setup for a whole double-play set; `challenge` is per-song and
/// stays aligned with `set_list` (including after random-order shuffle).
#[derive(Debug, Clone)]
pub struct DoubleSetup {
    pub mode: DoubleMode,
    pub roles: [ZoneRole; 2],
    pub challenge: Vec<Option<crate::replay::ReplayFile>>,
    /// Which side of a two-zone opponent replay to challenge (0 = 1P, 1 = 2P).
    pub challenge_side: u8,
}

/// Frozen chart-level randomisation for one run. `seed == 0` means the
/// "random chart" option was off (BMS fixed branch 1, identity OJN lanes).
/// Otherwise `seed` is the BMS `#RANDOM` / `#SWITCH` branch seed and `perm`
/// is the ACTUAL OJN 7-column permutation; neither is re-rolled on replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayRandom {
    pub seed: u64,
    pub perm: [u8; LANE_COUNT],
}

impl Default for PlayRandom {
    fn default() -> Self { Self { seed: 0, perm: [0, 1, 2, 3, 4, 5, 6] } }
}

impl PlayRandom {
    /// Roll a fresh arrangement when the random-chart option is on.
    fn fresh(enabled: bool, path: &std::path::Path) -> Self {
        if !enabled { return Self::default(); }
        Self {
            seed: BmsFile::seed_for(path),
            perm: Chart::lane_permutation(crate::chart::fresh_seed()),
        }
    }
}

/// Replay input source. `zone` matches the two absolute-lane halves: 0 owns
/// 0..7, 1 owns 7..14 (BMS 11..19 / 21..29 in 合奏). Single play is zone 0;
/// double play lands here without a new path.
#[derive(Debug, Clone)]
pub struct ReplayState {
    pub file: crate::replay::ReplayFile,
    pub cursor: usize,
    /// Target zone for a challenged replay's injected events, in LANE_COUNT
    /// units. 0 for normal replay viewing; a challenge uses the Replay side's
    /// zone, which can be either the left or the right one.
    pub zone_offset: u8,
    /// When challenging a two-zone replay, only events from this side are
    /// injected, into `zone_offset`. None = every event keeps its own zone.
    pub zone_filter: Option<u8>,
}

impl ReplayState {
    /// Absolute lane for (zone, lane-in-zone) from the frozen env snapshot.
    pub fn lane(&self, zone: u8, lane: u8) -> usize {
        let z = self.file.env.get(zone as usize);
        let first = z.map_or(0, |e| e.lane_first as usize);
        first + lane as usize + self.zone_offset as usize * LANE_COUNT
    }
}

/// Records this run's input edges. Injected replay edges take the same
/// `Step::Input` path, so a challenge run can reuse the recorder.
#[derive(Debug, Clone, Default)]
pub struct ReplayRecorder {
    pub events: Vec<crate::replay::ReplayEvent>,
    pub zone_count: u8,
}

/// Autosync needs enough live hits for a stable median; outliers (|delta| >
/// 200 ms) are dropped as mis-hits rather than latency evidence.
pub const AUTOSYNC_SAMPLES: usize = 24;
const AUTOSYNC_OUTLIER_MS: f64 = 200.0;

pub struct Play {
    pub song: SongEntry,
    pub chart: Chart,
    pub clock: Clock,
    pub notes: Vec<PlayNote>,
    pub lane_index: [Vec<usize>; ZONE_LANES],
    pub lane_cursor: [usize; ZONE_LANES],
    /// 31-39 隐藏音：不进 `notes`，只在按下时按触发窗口取一次 keysound。
    invisible_index: [Vec<usize>; ZONE_LANES],
    invisible_cursor: [usize; ZONE_LANES],
    invisible_done: Vec<bool>,
    pub holding: [Option<usize>; ZONE_LANES],
    pub down: [bool; ZONE_LANES],
    /// One scoreboard per zone; single play only ever uses [0].
    pub scores: [ScoreBoard; crate::replay::MAX_ZONES],
    /// Life at the START of this run. The survival-mode threshold and the
    /// result screen need the opening value, not `score.life` after the run.
    pub start_life: i32,
    /// Judgement mode + difficulty, fixed when the song starts.
    pub rule: JudgeRule,
    /// Raw grade (1..3 / 1..10 / MISS), i.e. what O2Mania's OnJudge receives.
    /// Latest judgement shown over each zone's track; indexed by zone so two
    /// zones never overwrite or duplicate each other's judgement text.
    pub last_judge: [Option<u32>; crate::replay::MAX_ZONES],
    pub last_judge_ms: [f64; crate::replay::MAX_ZONES],
    /// This run's frozen chart randomisation, recorded into the replay env.
    pub random: PlayRandom,
    /// 可见轨道范围 [lane_first, lane_first + lane_count)；其余隐藏。
    pub lane_first: usize,
    pub lane_count: usize,
    /// 自动演奏事件，按谱面时刻排序：(时刻 ms, 音符索引, 按下, -1 哨兵模式)。
    /// `autoplay` 时全部音符走与手动相同的判定路径；3/5 键时只有隐藏轨道
    /// 的音符走原版 -1 哨兵（绕过判定窗口直接最高档）。
    pub auto_events: Vec<(f64, usize, bool, bool)>,
    /// Deterministic state-change queue, sorted by (chart time, rank).
    points: Vec<TimePoint>,
    point_cursor: usize,
    /// Chart time consumed by the last `advance_to`; the merge window is
    /// `(last_advanced_t, now]`, so no point is skipped or repeated.
    last_advanced_t: f64,
    /// Replay input source (every zone's events are injected by `update`), or
    /// None for live play. Re-simulated through the same judgement path.
    pub replay: Option<ReplayState>,
    /// 回放挑战: the challenged replay drives the non-player zone while the
    /// live keyboard still drives the player's zone.
    pub opponent: Option<ReplayState>,
    /// Present for a recorded live / challenge run; absent for AUTO and for a
    /// plain replay viewing (which must not record a replay of itself).
    pub recorder: Option<ReplayRecorder>,
    /// 原版 -1 哨兵持有的长键尾（按轨道存音符索引）。
    auto_holding: [Option<usize>; ZONE_LANES],
    /// Per-lane feedback: when the key was last pressed / released, and when
    /// / with what grade the lane was last judged. `-10_000` means "never this
    /// run"; `release_ms < press_ms` means the key is still down.
    pub press_ms: [f64; ZONE_LANES],
    pub release_ms: [f64; ZONE_LANES],
    pub hit_fx: [(f64, u32); ZONE_LANES],
    pub done: bool,
    pub abort: bool,
    /// 生存模式下血量归零：终止整组播放并直接进结算页。
    pub failed: bool,
    pub survival: bool,
    pub warning: Option<String>,
    /// 音符下落倍率，缩放提前可见时间（BPM × speed × T ≈ 275，
    /// approach = 275000 / (BPM × speed) 毫秒，v(s)/v(1) = s）。
    /// 游玩中按 `-` / `=` 修改；不影响 now_ms，因此音乐、自动音轨、判定、
    /// 进度和歌曲时长都不随它变化。
    /// Per-zone note-fall multiplier; both zones share one shortcut pair.
    pub speeds: [f32; crate::replay::MAX_ZONES],
    /// 1 for single play, 2 for every double-play mode.
    pub zone_count: u8,
    /// 合奏: one shared life bar mirrored into both scoreboards.
    pub shared_life: Option<i32>,
    /// Zones played by AUTO (as opposed to a challenged replay's events).
    pub zone_auto: [bool; crate::replay::MAX_ZONES],
    /// Identity shown above each zone's track: 玩家1 / 玩家2 / 玩家回放 /
    /// 自动播放 / 自动回放. Frozen for the whole run, including replay viewing.
    pub zone_labels: [&'static str; crate::replay::MAX_ZONES],
    /// Non-player zones (AUTO / challenged replay) stay silent; the player
    /// zone keeps its keysounds. BGM / auto track is never muted.
    pub zone_silent: [bool; crate::replay::MAX_ZONES],
    /// 合奏: 1P plays the 1P chart, 2P the 2P channels of the same BMS.
    pub ensemble: bool,
    /// Frozen mode label for the play screen's upper info block; None = single.
    pub double_mode: Option<DoubleMode>,
    pub offset_ms: f64,
    /// Display-only lag in ms. Shifts the note-drawing clock, never the
    /// judgement clock, input stamping, audio or replay input streams.
    pub display_offset_ms: f64,
    pub now_ms: f64,
    /// Autosync: judgement deltas (now_ms - note.time_ms) of successful live
    /// hits, collected this run. Once AUTOSYNC_SAMPLES are in, the median is
    /// published as `autosync_result` for the App layer to apply to offset_ms.
    pub autosync_samples: Vec<f64>,
    pub autosync_result: Option<f64>,
    /// Position in a multi-song PLAY / AUTO set (1-based); 0 means single song.
    pub set_index: usize,
    pub set_total: usize,
    pub bgm_ref: Option<u32>,
    /// Started from the AUTO button: the program plays the chart itself,
    /// through the same judgement path as the player (exact chart-time edges).
    pub autoplay: bool,
    /// OJN cover decoded once at song start, uploaded into the wgpu atlas.
    pub bga: Option<Arc<BgaImage>>,
    /// BMS BGA layers + video / DJMAX timeline, owned by a worker thread.
    pub bga_track: Option<BgaWorker>,
    /// 播放→速度的档位（1..20）。Clock 与音频倍率都由它派生。
    pub music_gear: u8,
    /// 选曲页特效：0 正常 / 1 4D Notes / 2 Speed Bat。
    pub note_fx: u8,
    /// 4D Notes：7 条轨各自的随机下落倍率（0.5..1.5），开局定死。
    pub fx_lane_factor: [f32; ZONE_LANES],
    /// Speed Bat：按谱面时间解析求值的第二乘数（1.0..0.1）。
    pub bat_factor: f32,
    /// 分段练习：谱面时刻（毫秒）的起点 / 终点。
    pub seg_start: Option<f64>,
    pub seg_end: Option<f64>,
    /// 本局设置过区间练习；这类局不生成回放。
    pub seg_used: bool,
    /// LRC lyrics, shown only when the declared video BGA cannot be played.
    /// Each entry is (time in ms, text); the renderer picks the current line.
    pub lyrics: Vec<(f64, String)>,
    /// F5 / F6 触发的选区单次播放：播完暂停而不是循环。
    pub sel_once: bool,
    /// Static cover shown when BGA playback is switched off; always present,
    /// falling back to the bundled default artwork for charts with none.
    pub cover: Arc<BgaImage>,
    /// F7 暂停。
    pub paused: bool,
    /// VOS 专用：伴奏谱面事件与演奏轨按键音共用系统 MIDI 端口；其它格式为 None。
    pub midi: Option<MidiPlayer>,
    /// VOS 按键音：每条轨当前在响的 (note-off 短消息, 结束的谱面时刻)。
    /// 原版 `0x45e2d0` 的 `+0xa1d0/+0xa1d4` 槽表就是这 8 字节一对
    /// (float 结束时刻 + note-off 消息)，`0x45e560` 每 tick 按结束时刻
    /// 自动发 note-off。
    vos_keys: [Option<(u32, f64)>; ZONE_LANES],
}

impl Play {
    pub fn new(
        song: SongEntry,
        difficulty: Difficulty,
        config: &Config,
        audio: &mut AudioPrep,
        autoplay: bool,
        set_index: usize,
        set_total: usize,
        life: i32,
        survival: bool,
        key_count: u8,
        random_chart: bool,
        music_gear: u8,
        note_fx: u8,
        random: Option<PlayRandom>,
        double: Option<PlayDouble>,
    ) -> Result<Self> {
        // A replay carries the exact branch seed and lane permutation; a live
        // run rolls them once, here, and keeps them for replay_from_play.
        let random = random.unwrap_or_else(|| PlayRandom::fresh(random_chart, &song.path));
        // Frozen double-play setup must exist before the chart is built:
        // build_ex needs to know whether to emit the BMS 2P channels.
        let dbl = double.unwrap_or(PlayDouble {
            zone_count: 1, mode: DoubleMode::Versus,
            roles: [ZoneRole::Player; crate::replay::MAX_ZONES],
            split_chart: false, side: 0,
        });
        let mode = M30Mode::Auto;
        // 与原版 `0x455670 -> 0x45d880` 一样，倍率在开局就作用于音频对象；
        // 已在响的声道也通过共享的 rate_bits 立即跟上。VOS 例外：原版只把
        // 倍率乘在谱面时钟上，MIDI 消息按该时刻发出，合成器输出不变调。
        audio.set_pitch_locked(song.format == SongFormat::Vos);
        audio.set_music_rate(music_rate(music_gear));
        audio.set_muted(false);
        // 4D Notes：载入时给 7 条轨各摇一个 0.5..1.5 的固定倍率，整曲不变。
        let mut seed = crate::chart::fresh_seed();
        let mut fx_lane_factor = [1.0f32; ZONE_LANES];
        if note_fx == 1 {
            for f in &mut fx_lane_factor {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed |= 1;
                *f = 0.5 + (seed % 32768) as f32 / 32767.0;
            }
        }
        let mut midi_player: Option<MidiPlayer> = None;
        let (mut chart, bga, bga_track, warning, bgm_ref): (
            Chart,
            Option<Arc<BgaImage>>,
            Option<BgaTrack>,
            Option<String>,
            Option<u32>,
        ) = match song.format {
            SongFormat::Ojn => {
                let ojn = OjnFile::load(&song.path)?;
                let mut warning = None;
                let mut bgm_ref = None;
                let mut available = std::collections::HashSet::new();
                match SampleBank::load_with(&song.ojm_path, mode) {
                    Ok(bank) => {
                        bgm_ref = bank.bgm_ref;
                        available = bank.samples.keys().copied().collect();
                        audio.load_bank(&bank, mode);
                    }
                    Err(e) => {
                        // 路径与错误详情只进诊断输出，界面用精简标签。
                        eprintln!("[ojm] OJM 不可用（{}）：{e}", song.ojm_path.display());
                        warning = Some("OJM 不可用".to_string());
                        audio.clear_bank();
                    }
                }
                let mut chart = Chart::build(&ojn, difficulty)?;
                // 混乱戒指：整曲 7 轨置换。现场开播时重摇，回放时用冻结值。
                chart.apply_lane_perm(&random.perm);

                // OJN cover is a full-size JPEG, thumbnail a small BMP. Decode
                // once here and keep the GPU texture for the whole song.
                let bga = decode_bga(&ojn.cover).or_else(|| decode_bga(&ojn.thumbnail));

                // O2Jam charts often reference keysound ids that are absent
                // from the paired OJM (sparse M30 directories).
                let missing: Vec<u32> = chart
                    .notes
                    .iter()
                    .map(|n| n.sample_ref)
                    .filter(|r| !available.contains(r))
                    .collect();
                if !missing.is_empty() {
                    let mut uniq = missing.clone();
                    uniq.sort_unstable();
                    uniq.dedup();
                    eprintln!(
                        "[ojm] OJM 缺少 {} 个按键音引用（{} 种）：{:?}",
                        missing.len(),
                        uniq.len(),
                        &uniq[..uniq.len().min(6)]
                    );
                }

                if let Some(r) = bgm_ref {
                    // Trigger the whole-song Ogg on the chart's own timeline,
                    // so the --offset calibration applies to the music too.
                    if !chart.auto.iter().any(|a| a.sample_ref == r) {
                        chart.auto.push(AutoSample {
                            time_ms: LEAD_IN_MS,
                            sample_ref: r,
                            volume: 1.0,
                            pan: 0.0,
                        });
                        chart.auto.sort_by(|a, b| a.time_ms.partial_cmp(&b.time_ms).unwrap());
                    }
                }
                (chart, bga, None, warning, bgm_ref)
            }
            SongFormat::Bms => {
                // 随机谱面开启时用带种子的加载：#RANDOM / #SWITCH 每次
                // 重摇；关闭时用固定加载，一律走 RANDOM 1 / CASE 1。回放
                // 用 env 里冻结的 seed，分支与原局完全一致。
                let bms = if random.seed != 0 {
                    BmsFile::load_seeded(&song.path, random.seed)?
                } else {
                    BmsFile::load_fixed(&song.path)?
                };
                // #WAVxx files are the keysound bank; the 01 channel is the
                // backing track, so no whole-song BGM sample is needed.
                let bank = bms.sample_bank();
                let missing_files = bank.warnings.len();
                audio.load_bank(&bank, mode);
                let failed = audio.decode_failures();
                let warning = if missing_files + failed > 0 {
                    let mut parts = Vec::new();
                    if missing_files > 0 {
                        parts.push(format!("{missing_files} 个按键音未找到"));
                    }
                    if failed > 0 {
                        parts.push(format!("{failed} 个解码失败"));
                    }
                    Some(format!("BMS 按键音：{}", parts.join("、")))
                } else {
                    None
                };
                // A challenge against an ensemble replay also needs
                // the 2P channel group emitted, to pick the chosen side's
                // chart before replicating it for both zones.
                let (chart, timeline) = bms.build_ex(difficulty,
                    dbl.mode == DoubleMode::Ensemble || dbl.split_chart)?;
                let dir = song.path.parent().unwrap_or_else(|| Path::new("."));
                let track = BgaTrack::from_timeline(&timeline, dir);
                // Without any BGA/video event, use the same #STAGEFILE /
                // #BANNER image the song list shows. Reuse the already-parsed
                // chart instead of re-reading the .bms text.
                let bga = if track.is_empty() {
                    bms.stagefile_path()
                        .and_then(|p| fs::read(p).ok())
                        .and_then(|bytes| decode_bga(&bytes))
                } else {
                    None
                };
                (chart, bga, Some(track), warning, None)
            }
            SongFormat::Bmson => {
                // bmson has no #RANDOM / #SWITCH, so load is deterministic.
                // build() reads the stems' bytes and describes every slice;
                // AudioEngine decodes each stem once and shares its PCM.
                let file = BmsonFile::load(&song.path)?;
                let (chart, timeline, bank) = file.build(difficulty)?;
                let missing_files = bank.warnings.len();
                audio.load_bank(&bank, mode);
                let failed = audio.decode_failures();
                let warning = if missing_files + failed > 0 {
                    let mut parts = Vec::new();
                    if missing_files > 0 {
                        parts.push(format!("{missing_files} 个音源未找到"));
                    }
                    if failed > 0 {
                        parts.push(format!("{failed} 个解码失败"));
                    }
                    Some(format!("BMSON 音源：{}", parts.join("、")))
                } else {
                    None
                };
                let dir = song.path.parent().unwrap_or_else(|| Path::new("."));
                let track = BgaTrack::from_timeline(&timeline, dir);
                let bga = if track.is_empty() {
                    timeline
                        .stagefile
                        .as_deref()
                        .and_then(|p| fs::read(p).ok())
                        .and_then(|bytes| decode_bga(&bytes))
                } else {
                    None
                };
                (chart, bga, Some(track), warning, None)
            }
            SongFormat::Djmax => {
                // The .pt chart, its unpacked OGG keysounds and the di.dat
                // metadata are three separate inputs, exactly as in the
                // original client. `.vcq` schedules `.vce` clips for the BGA
                // player; the Eyecatch title image is the fallback backdrop.
                let dj = song
                    .djmax
                    .as_ref()
                    .ok_or_else(|| Error::Parse("DJMAX 曲目资源缺失".into()))?;
                // `0x412e40` / `0x4130e0` in the original: open the pak and
                // decrypt the requested file block in place. Disk `.pt` and
                // unpacked OGG trees remain supported as a fallback.
                let paks = djmax_paks(dj);
                let pak = paks.first();
                let pt = match pak.zip(dj.pak.as_ref().and_then(|r| r.chart.as_ref())) {
                    Some((p, chart)) => PtFile::from_bytes(&p.read_named(chart)?)?,
                    None => PtFile::load(&song.path)?,
                };
                let bank = pt.sample_bank_with(&dj.snd_dirs, &paks);
                let missing = bank.warnings.len();
                audio.load_bank(&bank, mode);
                let failed = audio.decode_failures();
                let warning = if missing + failed > 0 {
                    let mut parts = Vec::new();
                    if missing > 0 {
                        parts.push(format!("{missing} 个音源未找到"));
                    }
                    if failed > 0 {
                        parts.push(format!("{failed} 个解码失败"));
                    }
                    Some(format!("DJMAX 音源：{}", parts.join("、")))
                } else {
                    None
                };
                let chart = pt.build_chart(
                    dj.key,
                    &dj.difficulty,
                    song.level(Difficulty::Easy),
                    &song.title,
                    &song.artist,
                    song.duration_s(Difficulty::Easy),
                )?;
                // The play-screen backdrop uses the EYECATCH tree (never
                // MiniEyecatch), cropped to its top-left 800x600 region just
                // like the large cover slot in the song list.
                let bga = dj
                    .eyecatch
                    .as_ref()
                    .and_then(|p| fs::read(p).ok())
                    .and_then(|bytes| decode_bga(&bytes))
                    .or_else(|| {
                        let name = dj.eyecatch_pak.as_ref()?;
                        paks.iter().find_map(|p| decode_bga(&p.read_named(name).ok()?))
                    })
                    .map(|i| crop_bga(&i, 0, 0, 800, 600).unwrap_or(i));
                let bga_track = DjmaxBgaPlayer::open(&song.path, dj, paks, bga.clone())
                    .map(BgaTrack::from_djmax);
                (chart, bga, bga_track, warning, None)
            }
            SongFormat::Vos => {
                // Like the original: VOS has no waveform files. The clock
                // queue drives the accompaniment; playable notes are sent on
                // key press from their packed `sample_ref` (see VOS_KEY_REF).
                // No bank and no resampling, so music gear only moves the
                // event times without changing pitch.
                let vos = VosFile::load(&song.path)?;
                let (chart, events) = vos.build(config.key_volume, config.bg_volume)?;
                audio.clear_bank();
                let player = MidiPlayer::open(
                    Some(&config.midi_port), events, config.master_volume,
                    config.midi_reverb, config.midi_chorus,
                );
                let warning = player.warning.clone();
                midi_player = Some(player);
                (chart, None, None, warning, None)
            }
            // A virtual song is never played directly: `start_song` swaps the
            // row for one of its generated charts before calling `Play::new`.
            SongFormat::Song => {
                return Err(Error::Parse("无谱面歌曲需要先生成谱面".into()));
            }
        };
        if chart.notes.is_empty() {
            return Err(Error::Parse("该难度没有可演奏的音符".into()));
        }

        let mut notes: Vec<PlayNote> = chart
            .notes
            .iter()
            .cloned()
            .map(|note| PlayNote { note, state: NoteState::Pending })
            .collect();
        // Double play runs ONE clock and ONE chart's auto track, but two
        // independent note copies. Zone 1's absolute lanes are +LANE_COUNT,
        // matching replay::ZoneEnv's lane_first and ReplayState::lane.
        // 合奏 instead keeps the BMS 2P channels (bms.rs puts them there).
        if dbl.zone_count == 2 && dbl.mode != DoubleMode::Ensemble {
            if dbl.split_chart {
                // The challenged ensemble replay had DIFFERENT charts per
                // zone. Keep only the selected side's seven lanes, shift them
                // back to 0..LANE_COUNT, then duplicate below so the player
                // and the injected opponent run on the same chart.
                let base = dbl.side as usize * LANE_COUNT;
                notes.retain(|pn| (base..base + LANE_COUNT).contains(&pn.note.lane));
                for pn in &mut notes { pn.note.lane -= base; }
                chart.invisible.retain(|n| (base..base + LANE_COUNT).contains(&n.lane));
                for n in &mut chart.invisible { n.lane -= base; }
            }
            let n = notes.len();
            for i in 0..n {
                let mut pn = notes[i].clone();
                pn.note.lane += LANE_COUNT;
                notes.push(pn);
            }
            // `play.notes` is consumed by partition_point() in draw_play and
            // by lane_cursor scans, both of which require a time-ordered vec.
            // Appending a second copy breaks that order; a stable sort keeps
            // each timestamp's original lane order, so lane_index / auto_events
            // (built from enumerate() below) stay correct for both zones.
            notes.sort_by(|a, b| a.note.time_ms.total_cmp(&b.note.time_ms));
        }
        // The chart's derived indices / auto-play event queue (pure reads of
        // `notes` and `chart`) and the cover image decode are independent.
        // `AudioEngine` has RefCell/Cell and cannot cross threads, but its
        // sample-bank decode already uses bounded workers in audio.rs.
        let rule = JudgeRule::new(config.judge_mode, config.judge_difficulty);
        let mut score = ScoreBoard::with_rule(rule);
        score.total_points = chart.total_judgement_points;
        // 多选连播在不同曲目间继承血量；开局由 start_playback 设为满血。
        score.life = life.clamp(0, score.life_max);
        let (lane_first, lane_count) = lane_range(key_count);
        let mut auto_lanes = [false; ZONE_LANES];
        // A non-player zone is played by the same AUTO path as hidden lanes,
        // but through the full judgement path (never the -1 sentinel).
        let mut zone_auto = [false; crate::replay::MAX_ZONES];
        for z in 0..dbl.zone_count as usize {
            zone_auto[z] = dbl.roles[z] == ZoneRole::Auto;
        }
        for lane in 0..ZONE_LANES {
            let local = lane % LANE_COUNT;
            auto_lanes[lane] = !autoplay && (local < lane_first || local >= lane_first + lane_count);
        }
        let (lane_index, invisible_index, invisible_done, auto_events, cover) =
            std::thread::scope(|scope| {
                let derived = scope.spawn(|| {
                    let mut lane_index: [Vec<usize>; ZONE_LANES] =
                        std::array::from_fn(|_| Vec::new());
                    for (i, n) in notes.iter().enumerate() {
                        if n.note.lane < ZONE_LANES {
                            lane_index[n.note.lane].push(i);
                        }
                    }
                    let mut invisible_index: [Vec<usize>; ZONE_LANES] =
                        std::array::from_fn(|_| Vec::new());
                    for (i, n) in chart.invisible.iter().enumerate() {
                        if n.lane < ZONE_LANES {
                            invisible_index[n.lane].push(i);
                        }
                    }
                    let invisible_done = vec![false; chart.invisible.len()];
                    // 两套自动演奏共用一条按谱面时刻排序的事件队列：
                    //   autoplay  -> 所有音符，走与手动相同的 on_press / on_release；
                    //   3/5 键    -> 隐藏轨道的音符，走原版 -1 哨兵（直接最高档）。
                    // 短音符合成按住 66ms（原版 0x45871c 的 push $0x42），长键在尾端松开。
                    let mut auto_events: Vec<(f64, usize, bool, bool)> = Vec::new();
                    for (i, pn) in notes.iter().enumerate() {
                        let lane = pn.note.lane;
                        if lane >= ZONE_LANES || !(autoplay || auto_lanes[lane]
                            || zone_auto[zone_of(lane)]) {
                            continue;
                        }
                        let sentinel = auto_lanes[lane] && !zone_auto[zone_of(lane)];
                        let t = pn.note.time_ms;
                        let release = match pn.note.kind {
                            NoteKind::Tap => t + 66.0,
                            NoteKind::Hold { .. } => pn.note.end_ms(),
                        };
                        auto_events.push((t, i, true, sentinel));
                        auto_events.push((release, i, false, sentinel));
                    }
                    // 同一时刻先按下再松开；sort_by 保持稳定，邻轨顺序不影响判定。
                    auto_events.sort_by(|a, b| {
                        a.0.partial_cmp(&b.0)
                            .unwrap()
                            .then_with(|| u8::from(!a.2).cmp(&u8::from(!b.2)))
                    });
                    (lane_index, invisible_index, invisible_done, auto_events)
                });
                // Static artwork for the play screen, used both when BGA
                // playback is switched off and when the song has no BGA
                // events at all (VOS, a BMS chart without #BMPxx, an OJN
                // with an empty cover segment). Reuse the already-decoded
                // `bga` when the chart carries one; otherwise read the cover
                // from disk, and finally the bundled 800x600 artwork.
                let cover = bga
                    .clone()
                    .or_else(|| load_song_cover(&song, false))
                    .unwrap_or_else(default_cover);
                let (lane_index, invisible_index, invisible_done, auto_events) =
                    derived.join().unwrap();
                (lane_index, invisible_index, invisible_done, auto_events, cover)
            });
        // `Draw::Bga` (the no-BGA-event path in render::draw_play) reads
        // `play.bga`; without this fallback a chart with neither BGA nor
        // cover falls through to a plain black panel even with BGA on.
        let bga = Some(bga.unwrap_or_else(|| cover.clone()));

        let start_life = score.life;
    let score_2 = score.clone();
        let mut play = Play {
            song,
            chart,
            lyrics: Vec::new(),
            clock: Clock::new(config.offset_ms, music_rate(music_gear)),
            notes,
            lane_index,
            lane_cursor: [0; ZONE_LANES],
            invisible_index,
            invisible_cursor: [0; ZONE_LANES],
            invisible_done,
            holding: [None; ZONE_LANES],
            down: [false; ZONE_LANES],
            scores: [score, score_2],
            start_life,
            rule,
            last_judge: [None; crate::replay::MAX_ZONES],
            last_judge_ms: [-10_000.0; crate::replay::MAX_ZONES],
            random,
            lane_first,
            lane_count,
            auto_events,
            points: Vec::new(),
            point_cursor: 0,
            last_advanced_t: 0.0,
            replay: None,
            opponent: None,
            recorder: None,
            auto_holding: [None; ZONE_LANES],
            press_ms: [-10_000.0; ZONE_LANES],
            release_ms: [-10_000.0; ZONE_LANES],
            hit_fx: [(-10_000.0, 0); ZONE_LANES],
            done: false,
            abort: false,
            failed: false,
            survival,
            warning,
            speeds: [config.scroll_speed; crate::replay::MAX_ZONES],
            zone_count: dbl.zone_count,
            shared_life: if dbl.mode == DoubleMode::Ensemble { Some(start_life) } else { None },
            zone_auto: zone_auto,
            zone_labels: {
                let pair = dbl.mode == DoubleMode::Versus || dbl.mode == DoubleMode::Ensemble;
                [0usize, 1].map(|z| match dbl.roles[z] {
                    ZoneRole::Auto => "自动播放",
                    ZoneRole::Replay => "玩家回放",
                    ZoneRole::Player if pair => if z == 0 { "玩家1" } else { "玩家2" },
                    ZoneRole::Player => "玩家",
                })
            },
            zone_silent: [0usize, 1].map(|z| dbl.roles[z] != ZoneRole::Player),
            ensemble: dbl.mode == DoubleMode::Ensemble,
            double_mode: (dbl.zone_count == 2).then_some(dbl.mode),
            offset_ms: config.offset_ms,
            display_offset_ms: config.display_offset_ms,
            now_ms: 0.0,
            autosync_samples: if config.autosync_arm { Vec::with_capacity(AUTOSYNC_SAMPLES) } else { Vec::new() },
            autosync_result: None,
            set_index,
            set_total,
            bgm_ref,
            autoplay,
            bga,
            bga_track: bga_track.map(BgaWorker::new),
            cover,
            music_gear,
            note_fx,
            fx_lane_factor,
            bat_factor: 1.0,
            seg_start: None,
            seg_end: None,
            seg_used: false,
            sel_once: false,
            paused: false,
            midi: midi_player,
            vos_keys: [None; ZONE_LANES],
        };
        play.rebuild_points();
        Ok(play)
    }

    /// Survival ends the whole set when either zone runs out (合奏 shares
    /// one life bar, mirrored into both boards).
    fn life_gone(&self) -> bool {
        if let Some(v) = self.shared_life { return v <= 0; }
        self.scores.iter().take(self.zone_count as usize).any(|b| b.life <= 0)
    }

    /// Every grade goes through here so 合奏's single life bar stays the
    /// source of truth for both boards. Judgement and scoring are untouched.
    /// Clock used purely for note drawing. `display_offset_ms` compensates
    /// monitor / compositor lag: a positive value draws the chart at a later
    /// chart time so notes reach the judgement line earlier on screen.
    pub fn draw_now_ms(&self) -> f64 {
        self.now_ms + self.display_offset_ms
    }

    /// Collect one live hit's timing error for autosync. Only real player
    /// presses on a judged note are evidence; AUTO, replay injection and
    /// hold tails have no human latency to measure.
    fn autosync_note(&mut self, delta_ms: f64) {
        // Vec::with_capacity(AUTOSYNC_SAMPLES) is the armed marker; a
        // disarmed run has capacity 0. `std::mem::take` on completion also
        // drops capacity to 0, and autosync_result then stops further samples.
        if self.autosync_samples.capacity() == 0 || self.autosync_result.is_some() {
            return;
        }
        if delta_ms.abs() > AUTOSYNC_OUTLIER_MS {
            return;
        }
        self.autosync_samples.push(delta_ms);
        if self.autosync_samples.len() >= AUTOSYNC_SAMPLES {
            let mut v = std::mem::take(&mut self.autosync_samples);
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let mid = v.len() / 2;
            let median = if v.len() % 2 == 0 { (v[mid - 1] + v[mid]) * 0.5 } else { v[mid] };
            self.autosync_result = Some(median);
        }
    }

    fn apply_grade(&mut self, zone: usize, grade: u32) {
        if let Some(v) = self.shared_life {
            let before = self.scores[zone].life;
            self.scores[zone].apply(grade);
            let max = self.scores[zone].life_max;
            let v = (v + self.scores[zone].life - before).clamp(0, max);
            self.shared_life = Some(v);
            for b in self.scores.iter_mut() { b.life = v; }
        } else {
            self.scores[zone].apply(grade);
        }
    }

    /// Build the deterministic point queue once. Judgement windows are in
    /// chart measures, so their deadline is `time_at_measure(measure_at(t)+w)`
    /// instead of "the frame where chart_delta(t, now) first exceeds w".
    fn rebuild_points(&mut self) {
        let mut pts = Vec::with_capacity(
            self.chart.auto.len() + self.auto_events.len() + self.notes.len() * 2 + 2,
        );
        for i in 0..self.chart.auto.len() {
            pts.push(TimePoint { t: self.chart.auto[i].time_ms, rank: RANK_AUTO, kind: PointKind::Auto(i) });
        }
        for i in 0..self.auto_events.len() {
            pts.push(TimePoint { t: self.auto_events[i].0, rank: RANK_AUTO_EVENT, kind: PointKind::AutoEvent(i) });
        }
        let w = self.rule.outer_window() as f64;
        let chart = &self.chart;
        // `lane_index` only contains notes with lane < ZONE_LANES (both zones).
        // Any lane outside the 14-track absolute space must not get expire
        // points: they would score phantom MISSes and index `holding` /
        // `lane_cursor` out of bounds.
        for lane in 0..ZONE_LANES {
            for &idx in &self.lane_index[lane] {
                let pn = &self.notes[idx];
                let t = pn.note.time_ms;
                let deadline = chart.time_at_measure(chart.measure_at(t) + w);
                pts.push(TimePoint { t: deadline, rank: RANK_EXPIRE, kind: PointKind::Expire(idx) });
                if matches!(pn.note.kind, crate::chart::NoteKind::Hold { .. }) {
                    let end = pn.note.end_ms();
                    let tail = chart.time_at_measure(chart.measure_at(end) + w);
                    pts.push(TimePoint { t: tail, rank: RANK_HOLD_TAIL, kind: PointKind::HoldTail(idx) });
                }
            }
        }
        if let Some((_, end)) = self.segment() {
            pts.push(TimePoint { t: end, rank: RANK_SEGMENT_END, kind: PointKind::SegmentEnd });
        }
        pts.push(TimePoint { t: chart.duration_ms, rank: RANK_DURATION, kind: PointKind::Duration });
        pts.sort_by(|a, b| a.t.partial_cmp(&b.t).unwrap().then(a.rank.cmp(&b.rank)));
        self.points = pts;
        self.point_cursor = 0;
        self.last_advanced_t = self.now_ms.max(0.0);
    }

    /// Keep `lane_cursor[lane]` on the first Pending note of the lane.
    /// Every path that changes a note's state calls this; without it the
    /// cursor stalls on already-judged notes and `on_press` cannot see the
    /// next ones, so correctly hit notes later expire as MISS. Monotonic,
    /// so the total work across a song is O(notes).
    fn advance_lane_cursor(&mut self, lane: usize) {
        let mut c = self.lane_cursor[lane];
        while c < self.lane_index[lane].len()
            && self.notes[self.lane_index[lane][c]].state != NoteState::Pending {
            c += 1;
        }
        self.lane_cursor[lane] = c;
    }

    fn flash(&mut self, grade: u32, lane: usize, t: f64) {
        // Grade 0 is O2Mania's "outside the window": no judgement is shown.
        // Feedback is stamped with the judgement's own chart time, not the
        // frame boundary: frame grouping must not change any state.
        if grade == 0 {
            return;
        }
        let z = zone_of(lane);
        self.last_judge[z] = Some(grade);
        self.last_judge_ms[z] = t;
        if lane < ZONE_LANES {
            self.hit_fx[lane] = (t, grade);
        }
    }

    /// Hold tails: graded by the chart-coordinate distance between `now` and
    /// the tail. `on_release` supplies the release time; a hold kept down past
    /// the outer window is instead closed here with `now` well beyond the tail,
    /// so it scores MISS rather than being handed COOL for free. `held_to_end`
    /// only decides the note's final state (Done vs Missed).
    fn finish_hold(&mut self, lane: usize, now: f64, held_to_end: bool) {
        // Also covers the forced tail judgement when the key was never
        // released; a held VOS note must not keep ringing past its window.
        self.vos_key_off(lane);
        if let Some(idx) = self.holding[lane].take() {
            let end = self.notes[idx].note.end_ms();
            // 持到尾、提前松开、过晚松开都按「松开时与尾端的谱面距离」
            // 判定：chart_delta 对 now > end 给负值，judge_chart 取 abs，
            // 所以过晚不会再被强制记成 COOL / MAX100%。
            let dc = self.chart.chart_delta(now, end) as f32;
            let g = self.rule.judge_chart(dc);
            // Mania reports an out-of-window hit as Some(0) ("no judgement"),
            // O2Jam as None. Both mean the window was missed.
            let missed_window = g.is_none() || g == Some(0);
            let grade = if missed_window { MISS } else { g.unwrap() };
            self.notes[idx].state = if held_to_end {
                NoteState::Done
            } else {
                NoteState::Missed
            };
            self.apply_grade(zone_of(lane), grade);
            self.flash(grade, lane, now);
            self.advance_lane_cursor(lane);
        }
    }

    /// `VOS_KEY_REF` 的 note-on 派生 note-off：原版 `0x45e342` 的
    /// `and ebp,0xffffff8f; or ebp,0x80`（0x9n -> 0x8n），pitch 与
    /// velocity 字节原样保留，只有 status 字节变。
    fn vos_note_off(msg: u32) -> u32 {
        ((msg & !VOS_KEY_REF) & 0xffff_ff8f) | 0x80
    }

    /// `0x458740` 的 chart-type 1 分支：先关本轨旧音，再关其它轨上
    /// 同 (MIDI channel, pitch) 的音（`0x45e30a` 的 `test 0xff0f`），
    /// 然后发 note-on，并登记 note-off 与结束时刻。`0x45dd60(1)` 取
    /// KeySnd 组音量缩放 velocity 已在 `VosFile::build` 里等价实现。
    fn vos_key_on(&mut self, lane: usize, r: u32, end_ms: f64) {
        self.vos_key_off(lane);
        let on = r & !VOS_KEY_REF;
        let same = on & 0x0000_ff0f; // channel (status low nibble) + pitch
        for other in 0..ZONE_LANES {
            if other == lane { continue; }
            if let Some((off, _)) = self.vos_keys[other] {
                if off & 0x0000_ff0f == same {
                    if let Some(midi) = &mut self.midi { midi.key_message(off); }
                    self.vos_keys[other] = None;
                }
            }
        }
        if let Some(midi) = &mut self.midi {
            midi.key_message(on);
        }
        self.vos_keys[lane] = Some((Self::vos_note_off(r), end_ms));
    }

    fn vos_key_off(&mut self, lane: usize) {
        if let Some((off, _)) = self.vos_keys[lane].take() {
            if let Some(midi) = &mut self.midi {
                midi.key_message(off);
            }
        }
    }

    /// `0x45e560`: every tick scans the eight sounding-note slots and sends
    /// the note-off once the slot's chart-time stamp has passed. A VOS
    /// keysound ends with the note's length, not only with a key release.
    fn vos_expire(&mut self, now: f64) {
        for lane in 0..ZONE_LANES {
            if self.vos_keys[lane].is_some_and(|(_, end)| end <= now) {
                self.vos_key_off(lane);
            }
        }
    }

    /// 该轨当前应响的 keysound：从游标起第一个仍 Pending 的音符。
    /// 原版 `0x457ed0` 把 Key0..Key6 映射到通道 2..8；`0x458740` 在
    /// `[esi+0x24]==1`（VOS）且参数为 -1 时直接经 `0x45e2b0`/`0x43dd60`
    /// 发短消息，不查判定窗口、不做「已播过」去重。`0x45d970` 属于另一条
    /// 波形 keysound 分支。音符过期后被 expire 循环置 Done，漏掉的音不再取到。
    fn current_keysound(&self, lane: usize) -> Option<(u32, f32, f32, f64)> {
        let list = &self.lane_index[lane];
        for k in self.lane_cursor[lane]..list.len() {
            let idx = list[k];
            if self.notes[idx].state == NoteState::Pending {
                let n = &self.notes[idx].note;
                // `0x45876c` stamps the slot with current music time +
                // note length, not the note's absolute chart end: an early
                // (extra) press must not ring until the note itself arrives.
                return Some((n.sample_ref, n.volume, n.pan, n.end_ms() - n.time_ms));
            }
        }
        None
    }

    /// 规范里的 1P invisible note（BMS 31-39）：不显示、不算判定点、
    /// 不加分/连击/回血，也不因漏按扣血或断连。只在按下时刻落进
    /// 与判定最外层窗口同口径的触发窗口时取一次 keysound 并消费。
    /// 过期的隐藏音在这里静默丢弃，不产生任何 ScoreBoard 事件。
    fn take_invisible(&mut self, lane: usize, now: f64) -> Option<(u32, f32, f32)> {
        if lane >= ZONE_LANES {
            return None;
        }
        let w = self.rule.outer_window() as f64;
        let mut c = self.invisible_cursor[lane];
        let mut out = None;
        while c < self.invisible_index[lane].len() {
            let idx = self.invisible_index[lane][c];
            let d = self.chart.chart_delta(self.chart.invisible[idx].time_ms, now);
            if d > w {
                // 过期：只丢弃，不判 MISS、不扣血、不断连击。
                self.invisible_done[idx] = true;
                c += 1;
                continue;
            }
            if d < -w {
                break; // 还没到触发窗口
            }
            if !self.invisible_done[idx] {
                self.invisible_done[idx] = true;
                let n = &self.chart.invisible[idx];
                out = Some((n.sample_ref, n.volume, n.pan));
                c += 1;
            } else {
                c += 1;
            }
            break;
        }
        self.invisible_cursor[lane] = c;
        out
    }

    fn on_press(&mut self, lane: usize, now: f64, audio: &AudioEngine, live_input: bool) {
        // 隐藏音只由真人按下触发，完全不进入判定路径。AUTO 演奏、
        // 3/5 键隐藏轨道的 -1 哨兵都不触发，因此自动代打时隐藏音保持静默。
        // Only the player's zone sounds; 玩家对自动播放 / 回放挑战 keep
        // the opponent's keysounds silent while its judgement stays exact.
        let audible = !self.zone_silent[zone_of(lane)];
        if audible && !self.autoplay {
            if let Some((r, v, p)) = self.take_invisible(lane, now) {
                audio.play_key(lane, r, v, p);
            }
        }
        // 发声与判定彻底解耦：按下即响，且每次按下都响（多按多音）；
        // 不按就没有任何自动触发（漏键少音）。keysound 由玩家手速决定，
        // 倍率只改音符下落，不改变按键音之间的间隔。
        if audible {
            if let Some((r, v, p, length)) = self.current_keysound(lane) {
                if r & VOS_KEY_REF != 0 {
                    self.vos_key_on(lane, r, now + length);
                } else {
                    audio.play_key(lane, r, v, p);
                }
            }
        }

        // 判定独立进行，只更新分数 / 连击 / 音符状态，与发声无关。
        // `0x455bf0` 把真实毫秒差按 tempo 段逐段折算成谱面坐标差，再与
        // 小节单位的窗口比较；跨变速点时不能用单一 BPM 换算。
        let w = self.rule.outer_window() as f64;
        let found = {
            let start = self.lane_cursor[lane];
            let list = &self.lane_index[lane];
            let mut found = None;
            for k in start..list.len() {
                let idx = list[k];
                if self.notes[idx].state != NoteState::Pending {
                    continue;
                }
                let dc = self.chart.chart_delta(self.notes[idx].note.time_ms, now);
                if dc < -w {
                    break;
                }
                // Upper bound is exclusive, exactly like the original fcomp.
                if dc < w {
                    found = Some((idx, dc));
                    break;
                }
            }
            found
        };
        let Some((idx, dc)) = found else { return };
        let grade = self.rule.judge_chart(dc as f32).unwrap_or(0);
        if grade != 0 && live_input && !self.autoplay
            && self.opponent.is_none() && self.replay.is_none() {
            // `now` and `note.time_ms` are both chart-time ms, so their
            // difference is the player's real early/late error in ms.
            let note_time = self.notes[idx].note.time_ms;
            self.autosync_note(now - note_time);
        }
        if grade == 0 {
            // Original grade 0: no score, no display, note NOT consumed.
            return;
        }
        self.apply_grade(zone_of(lane), grade);
        self.flash(grade, lane, now);
        let n = self.notes[idx].note.clone();
        match n.kind {
            NoteKind::Tap => self.notes[idx].state = NoteState::Done,
            NoteKind::Hold { .. } => {
                self.notes[idx].state = NoteState::Holding;
                self.holding[lane] = Some(idx);
            }
        }
        self.advance_lane_cursor(lane);
    }

    fn on_release(&mut self, lane: usize, now: f64) {
        // VOS keysound: the note sustains until the key is released, exactly
        // like a keysounded waveform whose press starts the sample.
        self.vos_key_off(lane);
        // The press feedback fades out from here; short taps that had no hold
        // still need a release timestamp.
        self.release_ms[lane] = now;
        if let Some(idx) = self.holding[lane] {
            let end = self.notes[idx].note.end_ms();
            self.finish_hold(lane, now, now >= end);
        }
    }

    /// 播放→速度切档：谱面时间轴与所有在响的音频同时缩放。
    pub fn set_music_gear(&mut self, gear: u8, audio: &AudioEngine) {
        self.music_gear = gear.clamp(1, 20);
        let rate = music_rate(self.music_gear);
        self.clock.set_rate(rate);
        audio.set_music_rate(rate);
    }

    /// 当前有效的练习选区（起点 < 终点）。
    pub fn segment(&self) -> Option<(f64, f64)> {
        match (self.seg_start, self.seg_end) {
            (Some(a), Some(b)) if b > a => Some((a, b)),
            _ => None,
        }
    }

    /// 播放中按 1：把当前谱面时刻设为起点，并保持原选区长度整段平移。
    pub fn set_segment_start(&mut self, t: f64) {
        let len = self.segment().map(|(a, b)| b - a);
        let t = t.clamp(0.0, self.chart.duration_ms);
        self.seg_start = Some(t);
        if let Some(len) = len {
            self.seg_end = Some((t + len).min(self.chart.duration_ms));
        }
        self.sel_once = false;
        self.seg_used = true;
        self.rebuild_points();
    }

    /// 播放中按 2：只在晚于起点（至少 1 秒）时设为终点。
    pub fn set_segment_end(&mut self, t: f64) {
        if let Some(a) = self.seg_start {
            if t > a + 1000.0 {
                self.seg_end = Some(t.min(self.chart.duration_ms));
                self.sel_once = false;
                self.seg_used = true;
            }
        }
        self.rebuild_points();
    }

    /// 播放中按 3：取消设置。
    pub fn clear_segment(&mut self) {
        self.seg_start = None;
        self.seg_end = None;
        self.sel_once = false;
        self.rebuild_points();
    }

    /// 重建自动演奏队列；切换玩家 / 自动演奏时需要它。
    fn rebuild_auto_events(&mut self) {
        let mut auto_lanes = [false; ZONE_LANES];
        for lane in 0..ZONE_LANES {
            let local = lane % LANE_COUNT;
            auto_lanes[lane] = !self.autoplay
                && (local < self.lane_first || local >= self.lane_first + self.lane_count);
        }
        let mut events: Vec<(f64, usize, bool, bool)> = Vec::new();
        for (i, pn) in self.notes.iter().enumerate() {
            let lane = pn.note.lane;
            if lane >= ZONE_LANES || !(self.autoplay || auto_lanes[lane]
                || self.zone_auto[zone_of(lane)]) {
                continue;
            }
            let sentinel = auto_lanes[lane] && !self.zone_auto[zone_of(lane)];
            let t = pn.note.time_ms;
            let release = match pn.note.kind {
                NoteKind::Tap => t + 66.0,
                NoteKind::Hold { .. } => pn.note.end_ms(),
            };
            events.push((t, i, true, sentinel));
            events.push((release, i, false, sentinel));
        }
        events.sort_by(|a, b| {
            a.0.partial_cmp(&b.0)
                .unwrap()
                .then_with(|| u8::from(!a.2).cmp(&u8::from(!b.2)))
        });
        self.auto_events = events;
        self.auto_holding = [None; ZONE_LANES];
        self.rebuild_points();
    }

    /// 静音重放到 `t`：把 t 之前的音符 / 自动音 / 隐藏音游标标成已消费，
    /// 判定状态与各区分数清零、保留每区当前血量（连播继承），再把时间轴
    /// 直接设到 t。合奏的共享血条同样保留，由 apply_grade 继续同步两板。
    /// 原版 0x456560 做的是同一件事（遍历 19 类事件槽静默重放），
    /// 这里不重新解码音频。
    pub fn seek(&mut self, t: f64, audio: &AudioEngine) {
        let t = t.clamp(0.0, self.chart.duration_ms);
        audio.resync(t);
        self.clock.seek(t);
        self.now_ms = t;
        self.point_cursor = self.points.partition_point(|p| p.t < t);
        self.last_advanced_t = t;
        for pn in self.notes.iter_mut() {
            pn.state = if pn.note.end_ms() < t { NoteState::Done } else { NoteState::Pending };
        }
        self.invisible_done.fill(false);
        for i in 0..self.chart.invisible.len() {
            if self.chart.invisible[i].time_ms < t {
                self.invisible_done[i] = true;
            }
        }
        for lane in 0..ZONE_LANES {
            let c = self.lane_index[lane]
                .partition_point(|&i| self.notes[i].note.time_ms < t);
            self.lane_cursor[lane] = c;
            let c = self.invisible_index[lane]
                .partition_point(|&i| self.chart.invisible[i].time_ms < t);
            self.invisible_cursor[lane] = c;
            self.holding[lane] = None;
            self.auto_holding[lane] = None;
            self.down[lane] = false;
            self.press_ms[lane] = -10_000.0;
            self.release_ms[lane] = -10_000.0;
            self.hit_fx[lane] = (-10_000.0, 0);
        }
        // midi.seek() sends All Notes Off, so the key-driven notes are gone
        // too; drop their note-off bookkeeping rather than sending stale ones.
        self.vos_keys = [None; ZONE_LANES];
        if let Some(midi) = &mut self.midi {
            midi.seek(t);
        }
        self.last_judge = [None; crate::replay::MAX_ZONES];
        self.last_judge_ms = [-10_000.0; crate::replay::MAX_ZONES];
        let rule = self.rule;
        let total = self.chart.total_judgement_points;
        let lives = [0, 1].map(|z| self.scores[z].life);
        for (z, b) in self.scores.iter_mut().enumerate() {
            *b = ScoreBoard::with_rule(rule);
            b.total_points = total;
            b.life = lives[z];
        }
        self.done = false;
        self.failed = false;
    }

    /// F5 / F6：有选区时从起点重放一次选区，播完暂停。
    pub fn start_selection(&mut self, autoplay: bool, audio: &AudioEngine) -> bool {
        let Some((start, _)) = self.segment() else { return false };
        self.autoplay = autoplay;
        self.rebuild_auto_events();
        self.seek(start, audio);
        self.sel_once = true;
        self.paused = false;
        true
    }

    pub fn update(&mut self, audio: &AudioEngine, _config: &Config, input: &Input) {
        // `-` / `=` change the falling speed only: the render layer's approach
        // time, never the chart clock, judgement, auto track or duration.
        // game::update skips the config write-back while replay is Some.
        for z in 0..self.zone_count as usize {
            if input.slower[z] || input.faster[z] {
                let step = if input.slower[z] { -SPEED_STEP } else { SPEED_STEP };
                self.speeds[z] = (self.speeds[z] + step).clamp(MIN_SPEED, MAX_SPEED);
            }
        }
        // F7 pause: the clock loses real time instead of advancing, and the
        // shared mute flag freezes samples already sounding. A window drag is
        // NOT a pause: the chart clock keeps real time and the audio thread
        // keeps playing, so playback simply continues.
        if self.paused {
            self.clock.hold();
            audio.set_muted(true);
            self.now_ms = self.clock.peek();
            return;
        }
        audio.set_muted(false);
        let now = self.clock.tick();
        self.now_ms = now;

        // Replay source: inject every event whose chart time has arrived into
        // the SAME judgement path. Live keyboard input is ignored while a
        // replay is driving the run (ESC / pause / hi-speed still work).
        let mut edges: Vec<(u8, bool, f64)> = Vec::new();
        if let Some(rs) = &mut self.replay {
            while rs.cursor < rs.file.events.len() {
                let e = rs.file.events[rs.cursor];
                let t = crate::replay::event_time_ms(&e);
                if t > now { break; }
                rs.cursor += 1;
                edges.push((rs.lane(e.zone, e.lane) as u8, e.down, t));
            }
        } else {
            edges.extend_from_slice(&input.lane_events);
        }
        // A challenge injects the opponent's events alongside live input.
        // Both go through the same timed Step::Input path, so the resulting
        // replay of the whole match is recordable.
        if let Some(opp) = &mut self.opponent {
            while opp.cursor < opp.file.events.len() {
                let e = opp.file.events[opp.cursor];
                let t = crate::replay::event_time_ms(&e);
                if t > now { break; }
                opp.cursor += 1;
                if opp.zone_filter.is_some_and(|z| z != e.zone) { continue; }
                // A two-zone opponent replay already has +LANE_COUNT in its
                // env[1].lane_first. Reusing lane() here would add the target
                // zone offset a second time and drop every opponent edge.
                // Use the CHOSEN side's frozen lane_first, not this run's:
                // recorded `e.lane` is relative to that visible-lane start,
                // so a 3/5-key opponent must not be shifted by the current
                // key-count setting.
                let abs = if let Some(side) = opp.zone_filter {
                    let first = opp.file.env.get(side as usize)
                        .map_or(0, |e| e.lane_first as usize);
                    opp.zone_offset as usize * LANE_COUNT + first + e.lane as usize
                } else {
                    opp.lane(e.zone, e.lane)
                };
                edges.push((abs as u8, e.down, t));
            }
        }
        self.advance_to(now, audio, input, &edges);
    }

    /// Deterministic state machine. Merge the point queue with this frame's
    /// input edges and consume in (chart time, rank) order. Every judgement
    /// uses its own `t`; `now` is only the upper bound of the merge window.
    /// 60 / 300 / 1100 Hz therefore differ only in how many steps one frame
    /// happens to consume, never in the resulting state.
    fn advance_to(&mut self, now: f64, audio: &AudioEngine,
                  input: &Input, edges: &[(u8, bool, f64)]) {
        let from = self.last_advanced_t;
        let mut steps: Vec<(f64, u8, Step)> = Vec::new();
        while self.point_cursor < self.points.len() {
            let p = self.points[self.point_cursor];
            if p.t > now { break; }
            self.point_cursor += 1;
            if p.t > from {
                steps.push((p.t, p.rank, Step::Point(p.kind)));
            }
        }
        for &(lane, down, t) in edges {
            if t > from && t <= now {
                steps.push((t, RANK_INPUT, Step::Input(lane, down)));
            }
        }
        steps.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap().then(a.1.cmp(&b.1)));
        self.last_advanced_t = now;
        for (t, _, step) in steps {
            if self.apply_step(t, step, audio) {
                break;
            }
            // Time-driven bookkeeping is also a function of the step's own
            // chart time, not of the render frame that consumed it.
            self.vos_expire(t);
            if let Some(midi) = &mut self.midi {
                midi.advance(t);
            }
            if self.note_fx == 2 {
                self.bat_factor = Self::bat_factor_at(t, self.music_gear);
            }
            if self.survival && self.life_gone() {
                // Original 0x4611a0 terminates the whole set when life hits 0
                // outside AUTO; the check is attached to a state change here.
                self.failed = true;
                self.done = true;
            }
        }
        if self.survival && self.life_gone() && !self.done {
            self.failed = true;
            self.done = true;
        }
        // Focus-loss fallback: `main.rs` stamps the loss with `clock.at`, so
        // the synthetic release is an explicit timed edge, not `now`.
        if self.replay.is_none() {
            if let Some(ft) = input.focus_lost_at {
                for z in 0..self.zone_count as usize {
                    let base = z * LANE_COUNT;
                    for lane in base + self.lane_first..base + self.lane_first + self.lane_count {
                        let held = input.lane_down[lane];
                        if self.down[lane] && !held && self.holding[lane].is_some() {
                            self.on_release(lane, ft);
                        }
                        self.down[lane] = held;
                    }
                }
            }
        }
    }

    /// Speed Bat as an analytic function of chart time. The old per-frame
    /// ±0.7·dt multiplicative swing is a log-domain triangle wave here, so
    /// it cannot depend on how frames are grouped.
    fn bat_factor_at(t: f64, gear: u8) -> f32 {
        let s = (t - LEAD_IN_MS).max(0.0) / music_rate(gear) as f64 / 1000.0;
        let lo = 0.1f64.ln();
        let period = 2.0 * (lo.abs()) / 0.7;
        let x = (s / period).rem_euclid(1.0) * 2.0;
        let lf = if x < 1.0 { x * lo } else { (2.0 - x) * lo };
        lf.exp().clamp(0.1, 1.0) as f32
    }

    /// Which zone an absolute lane belongs to. Replay env lane_first values
    /// for zone 1 already include the +LANE_COUNT offset, so the same
    /// division serves live play, replay injection and recording.
    fn zone_for(&self, lane: usize) -> u8 { zone_of(lane) as u8 }

    /// Apply ONE deterministic step. Returns true when the frame must stop
    /// consuming (segment loop / single-shot selection ended).
    fn apply_step(&mut self, t: f64, step: Step, audio: &AudioEngine) -> bool {
        match step {
            Step::Point(PointKind::Auto(i)) => {
                // The point itself carries the chart time, so the whole-song
                // BGM cannot be dropped by a slow frame; no 250 ms guard.
                let (r, v, p) = {
                    let a = &self.chart.auto[i];
                    (a.sample_ref, a.volume, a.pan)
                };
                audio.play_auto(r, v, p);
            }
            Step::Point(PointKind::AutoEvent(i)) => {
                let (et, idx, down, sentinel) = self.auto_events[i];
                let lane = self.notes[idx].note.lane;
                if lane >= ZONE_LANES { return false; }
                if sentinel {
                    if down {
                        if self.notes[idx].state != NoteState::Pending { return false; }
                        let n = self.notes[idx].note.clone();
                        if !self.zone_silent[zone_of(lane)] {
                            if n.sample_ref & VOS_KEY_REF != 0 {
                                self.vos_key_on(lane, n.sample_ref, et + n.end_ms() - n.time_ms);
                            } else {
                                audio.play_key(lane, n.sample_ref, n.volume, n.pan);
                            }
                        }
                        self.apply_grade(zone_of(lane), self.rule.max_grade());
                        match n.kind {
                            NoteKind::Tap => self.notes[idx].state = NoteState::Done,
                            NoteKind::Hold { .. } => {
                                self.notes[idx].state = NoteState::Holding;
                                self.auto_holding[lane] = Some(idx);
                            }
                        }
                        self.advance_lane_cursor(lane);
                    } else if self.auto_holding[lane] == Some(idx) {
                        self.vos_key_off(lane);
                        self.auto_holding[lane] = None;
                        self.notes[idx].state = NoteState::Done;
                        self.advance_lane_cursor(lane);
                        self.apply_grade(zone_of(lane), self.rule.max_grade());
                    } else {
                        self.vos_key_off(lane);
                    }
                    return false;
                }
                if down {
                    self.press_ms[lane] = et;
                    self.release_ms[lane] = -10_000.0;
                    self.down[lane] = true;
                    self.on_press(lane, et, audio, false);
                } else {
                    if self.holding[lane] == Some(idx) {
                        self.on_release(lane, et);
                    }
                    let still_held = self.holding[lane].is_some();
                    self.down[lane] = still_held;
                    if !still_held { self.release_ms[lane] = et; }
                }
            }
            Step::Input(lane8, down) => {
                if self.autoplay { return false; }
                let lane = lane8 as usize;
                if lane >= ZONE_LANES { return false; }
                // 3/5 key hidden lanes are played by the original AUTO path
                // during LIVE play. Replay events carry an explicit zone id,
                // so each zone's own lane range is authoritative (double play).
                let local = lane % LANE_COUNT;
                if self.replay.is_none()
                    && (local < self.lane_first || local >= self.lane_first + self.lane_count) {
                    return false;
                }
                if down {
                    self.press_ms[lane] = t;
                    self.release_ms[lane] = -10_000.0;
                    self.down[lane] = true;
                    self.on_press(lane, t, audio, true);
                } else {
                    self.down[lane] = false;
                    self.on_release(lane, t);
                }
                // Resolve the zone before taking the &mut recorder borrow.
                // A replay zone's lane base is its own env snapshot, not the
                // Play's lane_first; saturating_sub avoids a usize underflow.
                let zone = self.zone_for(lane);
                let base = self.replay.as_ref()
                    .and_then(|rs| rs.file.env.get(zone as usize))
                    .map_or(zone as usize * LANE_COUNT + self.lane_first,
                            |e| e.lane_first as usize);
                let lane_in_zone = lane.saturating_sub(base).min(6) as u8;
                // An AUTO zone is re-simulated from the note queue at playback
                // time; recording its edges would double-fire and, on a replay
                // that has no auto events at all, leave the zone with MISSes.
                if self.zone_auto[zone as usize] { return false }
                if let Some(rec) = &mut self.recorder {
                    rec.events.push(crate::replay::ReplayEvent {
                        t_us: (t.max(0.0) * 1000.0).round() as u64,
                        zone, lane: lane_in_zone, down,
                    });
                }
            }
            Step::Point(PointKind::HoldTail(idx)) => {
                // Held past the outer window: close with the deadline's own
                // chart time, so dc == -tail_w and the tail scores MISS.
                let lane = self.notes[idx].note.lane;
                if lane < ZONE_LANES && self.holding[lane] == Some(idx) {
                    self.finish_hold(lane, t, true);
                    self.release_ms[lane] = t;
                }
            }
            Step::Point(PointKind::Expire(idx)) => {
                let lane = self.notes[idx].note.lane;
                if lane >= ZONE_LANES { return false; }
                // The deadline has passed for this note: skip every note in
                // this lane that is no longer Pending, hit or missed alike.
                self.advance_lane_cursor(lane);
                if self.notes[idx].state != NoteState::Pending {
                    return false;
                }
                let faded = matches!(self.notes[idx].note.kind, NoteKind::Hold { .. });
                self.notes[idx].state = if faded { NoteState::Missed } else { NoteState::Done };
                self.apply_grade(zone_of(lane), MISS);
                if self.holding[lane] == Some(idx) { self.holding[lane] = None; }
                self.flash(MISS, lane, t);
                self.advance_lane_cursor(lane);
            }
            Step::Point(PointKind::SegmentEnd) => {
                if let Some((_, end)) = self.segment() {
                    if t >= end {
                        if self.sel_once {
                            self.sel_once = false;
                            self.paused = true;
                        } else {
                            let start = self.seg_start.unwrap();
                            self.seek(start, audio);
                        }
                        return true;
                    }
                }
            }
            Step::Point(PointKind::Duration) => {
                if t >= self.chart.duration_ms { self.done = true; }
            }
        }
        false
    }

    /// 2P's result for double-play settlement; mirrors `to_result`.
    pub fn to_result_zone(&self, zone: usize) -> ResultState {
        let b = &self.scores[zone.min(crate::replay::MAX_ZONES - 1)];
        ResultState {
            title: self.chart.title.clone(),
            format: self.song.format,
            difficulty: self.chart.difficulty,
            level: self.chart.level,
            score: b.score,
            max_combo: b.max_combo,
            counts: b.counts,
            misses: b.misses,
            accuracy: b.final_accuracy(),
            total_points: b.total_points,
            judge_mode: self.rule.mode,
            judge_difficulty: self.rule.difficulty,
        }
    }

    pub fn to_result(&self) -> ResultState {
        ResultState {
            title: self.chart.title.clone(),
            format: self.song.format,
            difficulty: self.chart.difficulty,
            level: self.chart.level,
            score: self.scores[0].score,
            max_combo: self.scores[0].max_combo,
            counts: self.scores[0].counts,
            misses: self.scores[0].misses,
            accuracy: self.scores[0].final_accuracy(),
            total_points: self.scores[0].total_points,
            judge_mode: self.rule.mode,
            judge_difficulty: self.rule.difficulty,
        }
    }
}

fn pick_difficulty(song: &SongEntry, wanted: Difficulty) -> Option<Difficulty> {
    if song.has(wanted) {
        return Some(wanted);
    }
    Difficulty::ALL.into_iter().find(|&d| song.has(d))
}

/// Is `p` inside (or equal to) `root`? Relative roots resolve against the
/// settings.ini directory the way `library::load` resolves them, and both
/// sides are canonicalised when they exist. The comparison checks a path
/// boundary, so `Music2` is not "inside" `Music`; Windows paths compare
/// case-insensitively.
pub(crate) fn path_under(root: &Path, p: &Path) -> bool {
    fn norm(p: &Path) -> String {
        let q = crate::library::resolve(p);
        let q = std::fs::canonicalize(&q).unwrap_or(q);
        let s = q.to_string_lossy().replace('\\', "/");
        let s = s.strip_prefix("//?/").unwrap_or(&s).trim_end_matches('/');
        if cfg!(windows) { s.to_lowercase() } else { s.to_string() }
    }
    let a = norm(root);
    let b = norm(p);
    b == a || b.strip_prefix(&a).is_some_and(|rest| rest.starts_with('/'))
}

pub fn collect_songs(libraries: &[Library]) -> Vec<SongEntry> {
    // Each library is an independent directory walk + pak read; the old
    // sequential loop stalled startup on one core for big packs. A shared
    // queue lets a fast library finish and pick up more work instead of being
    // pinned to a static chunk with the slowest one.
    let enabled: Vec<&Library> = libraries.iter().filter(|l| l.enabled).collect();
    // `parallel_jobs` takes its job vector by value, so collect the roots
    // before handing `enabled` over.
    let song_lib_roots: Vec<&Path> = enabled.iter().copied()
        .filter(|l| l.kind == LibraryKind::Song)
        .map(|l| l.path.as_path())
        .collect();
    // Resolve relative library paths against the exe directory: the import
    // picker writes song folders to that same resolved root, so scanning the
    // raw (possibly relative) path against the process CWD would miss them.
    let parts = crate::songdb::parallel_jobs(enabled, |l| {
        scan(&crate::library::resolve(&l.path), &l.name,
             l.kind == LibraryKind::Song)
    });
    // Nested libraries each walk the same files, so `parts` can contain the
    // identical path twice with different `library` names. Keep the first one
    // in library-list order: dedup here, before the generated-chart pass, so
    // the row count, cover cache, grouping and progress all see one song.
    let mut songs: Vec<SongEntry> = Vec::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();
    for s in parts.into_iter().flatten() {
        if seen_paths.insert(s.path.clone()) { songs.push(s); }
    }
    // Generated charts live in assets/chart, an implicit scan source that is
    // deliberately NOT an entry in the library manager. They belong to the
    // no-chart song library that produced them: disabling that library must
    // disable its charts too, or the song stays playable from a library the
    // user switched off. `#WAV01` gives the source audio, so one read of the
    // chart serves both the enable check and the virtual-song suppression below.
    let mut generated: HashSet<String> = HashSet::new();
    let chart_root = crate::chartgen::chart_dir();
    if chart_root.is_dir() {
        for s in scan(&chart_root, "生成谱面", false) {
            if !crate::chartgen::is_generated_chart(&s) {
                songs.push(s);
                continue;
            }
            let Some(audio) = crate::chartgen::generated_audio_path(&s.path) else { continue };
            if !song_lib_roots.iter().any(|root| path_under(root, &audio)) { continue }
            if let Some(n) = audio.file_name() {
                generated.insert(n.to_string_lossy().into_owned());
            }
            songs.push(s);
        }
    }
    // A hidden song is kept on disk; only its virtual entry is suppressed.
    // Once charts exist, the virtual song is hidden too: the generated .bms
    // entries (folded by source path) represent the song in the list, so the
    // same track never appears twice.
    let hidden = crate::settings::load_hidden_songs();
    songs.retain(|s| !s.format.is_song() || (!hidden.iter().any(|p| p == &s.path)
        && !s.path.file_name().is_some_and(|n| generated.contains(&n.to_string_lossy().into_owned()))));
    // A no-chart song shows no BPM until its first chart has been generated:
    // the detected tempo is written as that chart's #BPM. Reading one text
    // line is O(1); decoding the whole audio here used to stall every rescan
    // (and especially adding a song library, where the cache was empty).
    #[cfg(feature = "game")]
    for s in songs.iter_mut().filter(|s| s.format.is_song()) {
        s.bpm = crate::chartgen::generated_bpm(&*s).unwrap_or(0.0);
    }
    // Keep the deterministic order regardless of worker completion order.
    songs.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
    songs
}

/// Queue one long job. The worker gets only Send snapshots and two atomics
/// for the progress panel; its result is applied by `pump_bg` on the UI
/// thread, so no `App` state ever crosses the thread boundary.
pub fn spawn_bg<F>(app: &mut App, title: &'static str, after: BgAfter, f: F)
where F: FnOnce(Arc<AtomicUsize>, Arc<AtomicUsize>) -> BgResult + Send + 'static {
    let done = Arc::new(AtomicUsize::new(0));
    let total = Arc::new(AtomicUsize::new(0));
    let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let result = Arc::new(std::sync::Mutex::new(None));
    app.bg_jobs.push(BgJob {
        title, done, total, finished, result, after, work: Some(Box::new(f)),
    });
    start_bg_head(app);
}

/// Launch the queue head's worker exactly once. Idempotent, so a completion
/// frame that pushes another job does not start it before the head finishes.
pub fn start_bg_head(app: &mut App) {
    let Some(job) = app.bg_jobs.first_mut() else { return };
    let Some(f) = job.work.take() else { return };
    let (d, t, fin, res) = (job.done.clone(), job.total.clone(),
                            job.finished.clone(), job.result.clone());
    std::thread::spawn(move || {
        // A panic in file IO / decoding must not leave `finished` false
        // forever: that would pin the modal progress panel on screen.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(d, t)))
            .unwrap_or_else(|_| BgResult::Text("后台作业失败，可重试该操作".into()));
        if let Ok(mut g) = res.lock() { *g = Some(r); }
        fin.store(true, Relaxed);
    });
}

/// Replay-directory scan on a worker, with a real done/total for the panel.
pub fn spawn_replay_scan(app: &mut App, tail: ReplaysTail) {
    let songs = app.songs.clone();
    let libs = app.libraries.clone();
    spawn_bg(app, "正在读取回放列表", BgAfter::Replays(tail), move |done, total| {
        BgResult::Replays(crate::replay_ui::scan_with(
            &songs, &libs, Some(&total), Some(&done)))
    });
}

/// Apply the queue head's result. Jobs are strictly serial: a tail may queue
/// the next one, and `update` keeps the modal open until the queue drains.
fn pump_bg(app: &mut App) {
    if !app.bg_jobs.first().is_some_and(|j| j.finished.load(Relaxed)) { return }
    let job = app.bg_jobs.remove(0);
    let r = job.result.lock().ok().and_then(|mut g| g.take())
        .unwrap_or(BgResult::Text(String::new()));
    // A Text on a non-text tail is a failure: a panicked / poisoned worker,
    // or `Play::new` reporting a chart / bank read error. Publish it before
    // running the tail (which may overwrite the notice); the tail's `if let`
    // then matches nothing and the queue keeps draining.
    if matches!(&r, BgResult::Text(_)) && !matches!(
        &job.after, BgAfter::None | BgAfter::Notice | BgAfter::KeepText) {
        if let BgResult::Text(msg) = &r { set_notice(app, msg.clone()); }
    }
    match job.after {
        BgAfter::None => {}
        BgAfter::Notice => if let BgResult::Text(s) = r { set_notice(app, s); },
        BgAfter::KeepText => if let BgResult::Text(s) = r { app.bg_text = Some(s); },
        BgAfter::Rescan(tail) => {
            if let BgResult::Songs(songs) = r { apply_rescan(app, songs); }
            match tail {
                RescanTail::None => {}
                RescanTail::FocusCharts { charts } => finish_chart_job(app, charts),
                RescanTail::ImportDone { msg } => {
                    set_notice(app, msg);
                    spawn_replay_scan(app, ReplaysTail::None);
                    app.replay_ui.selected.clear();
                }
            }
        }
        BgAfter::Replays(tail) => {
            if let BgResult::Replays(rows) = r { app.replay_ui.rows = rows; }
            match tail {
                ReplaysTail::None => {}
                ReplaysTail::SaveReplay { saved, err, set_total } =>
                    finish_save_replay(app, saved, err, set_total),
                ReplaysTail::OpenDouble { songs, picks, roles } =>
                    finish_open_double(app, songs, picks, roles),
            }
        }
        BgAfter::Prep => if let BgResult::Prep(p) = r { apply_import_prep(app, *p); },
        BgAfter::Play => if let BgResult::Play(start) = r { finish_start_song(app, *start); },
    }
    // Only after this result (and any tail it queued) is applied does the
    // next worker start, so its input sees the completed previous step.
    start_bg_head(app);
}

/// Generation's completion tail, after the fresh song table is installed.
fn finish_chart_job(app: &mut App, charts: Vec<PathBuf>) {
    let new_idx: Vec<usize> = charts.iter()
        .filter_map(|c| app.songs.iter().position(|q| &q.path == c))
        .collect();
    if !new_idx.is_empty() {
        // A generated chart may be hidden inside a collapsed group; scroll to
        // that group's row instead of leaving the cursor on row 0.
        if let Some(pos) = display_rows(app).iter().position(|d| match d {
            DisplayRow::Song(r) => new_idx.contains(&r.song),
            DisplayRow::Group(g) => g.songs.iter().any(|i| new_idx.contains(i)),
        }) {
            app.select.scroll = pos;
            app.select.cursor = pos;
        }
    }
    if let Some(msg) = app.bg_text.take() {
        set_notice(app, msg);
    } else if new_idx.is_empty() {
        set_notice(app, "谱面已生成，请刷新曲库".to_string());
    } else {
        set_notice(app, "谱面已生成，请选择难度播放".to_string());
    }
}

/// SaveReplay's tail: rows are fresh, so the new files can be selected and
/// the naming dialog opened here rather than on the event loop.
fn finish_save_replay(app: &mut App, saved: std::collections::HashSet<PathBuf>,
                      err: String, set_total: usize) {
    app.replay_ui.selected = app.replay_ui.rows.iter().enumerate()
        .filter(|(_, r)| saved.contains(&r.path))
        .map(|(i, _)| i).collect();
    let newest = app.replay_ui.selected.iter().copied()
        .max_by_key(|&i| app.replay_ui.rows[i].file.created_unix_ms);
    let Some(i) = newest else {
        // Keep a real write error; "no replay was produced" applies only when
        // there was nothing to write in the first place.
        if err.is_empty() {
            set_notice(app, "本局没有生成回放（自动演奏不录制或设置过区间练习）".into());
        }
        return;
    };
    if set_total > 1 {
        // Only the files that actually landed need the two names.
        let two_zone_saved = app.replay_ui.selected.iter()
            .any(|&i| app.replay_ui.rows[i].file.zone_count == 2);
        if two_zone_saved {
            app.replay_ui.rename_names_only = true;
            app.replay_ui.rename = Some((
                usize::MAX, String::new(), app.config.player_name.clone()));
            app.replay_ui.rename_player = true;
            app.replay_ui.rename_two = true;
            app.replay_ui.rename_player2.clear();
            open_edit(app, EditField::ReplayPlayer);
        }
        return;
    }
    let (display, player) = {
        let r = &app.replay_ui.rows[i];
        (r.display_name.clone(), r.player_name.clone())
    };
    app.replay_ui.rename = Some((i, display, player));
    app.replay_ui.rename_player2 = String::new();
    app.replay_ui.rename_player = true;
    app.replay_ui.rename_two = if let Some(d) = app.double.as_ref() {
        matches!(d.mode, DoubleMode::Versus | DoubleMode::Ensemble)
    } else {
        replay_at(app, app.set_index.max(1))
            .map_or(false, |f| f.zone_count == 2 && f.auto_zones == 0)
    };
    open_edit(app, EditField::ReplayName);
}

/// Role window's tail: the replay list was scanned on a worker, so candidate
/// lists and the per-song pairing can be built without stalling the event loop.
fn finish_open_double(app: &mut App, songs: Vec<Row>, picks: Vec<Option<PathBuf>>,
                      roles: [ZoneRole; crate::replay::MAX_ZONES]) {
    let mut candidates = Vec::with_capacity(songs.len());
    for r in &songs {
        let mut c = Vec::new();
        for (i, rr) in app.replay_ui.rows.iter().enumerate() {
            if rr.missing { continue }
            if replay_row(app, &rr.file) == Some(*r) { c.push(i); }
        }
        candidates.push(c);
    }
    let picks0: Vec<Option<usize>> = picks.iter().map(|p| p.as_ref()
        .and_then(|path| app.replay_ui.rows.iter().position(|q| q.path == *path)))
        .collect();
    let picks = if picks0.len() == songs.len() { picks0 }
        else { candidates.iter().map(|c| c.first().copied()).collect() };
    app.double_prompt = Some(DoublePrompt {
        roles,
        songs, candidates, picks, rows: app.replay_ui.rows.clone(),
        ensemble: false,
        challenge_side: 0,
        pick_open: None,
        pick_page: 0,
        device_step: double_device_step(roles),
    });
}

fn apply_import_prep(app: &mut App, p: ImportPrep) {
    if let Some(msg) = p.notice { set_notice(app, msg); }
    app.import_warnings.extend(p.warnings);
    if let Some(pick) = p.lib_pick { app.lib_pick = Some(pick); }
    if let Some((items, target)) = p.direct {
        start_import(app, items, target, false);
    }
}

/// 曲库增删 / 歌曲文件删除后重建整张表，启动时也走这里（`resumed` 中窗口
/// 与 GPU 就绪后调用一次）。整库目录遍历放到 worker；调用方不能再假设
/// 返回时 `app.songs` 已更新，依赖新表的动作由 `RescanTail` 在完成帧执行。
pub fn rescan(app: &mut App) {
    let libs = app.libraries.clone();
    spawn_bg(app, "正在扫描曲库", BgAfter::Rescan(RescanTail::None), move |_, _| {
        BgResult::Songs(collect_songs(&libs))
    });
}

/// Install a fresh song table on the UI thread. Row indices, the selection
/// set and the cover cache are all reset against the new `songs` order.
fn apply_rescan(app: &mut App, songs: Vec<SongEntry>) {
    // 曲库增删可能换掉整张表而歌曲数量恰好不变：显式让布局缓存失效。
    app.layout_rev = app.layout_rev.wrapping_add(1);
    app.songs = songs;
    app.song_difficulty = app
        .songs
        .iter()
        .map(|s| pick_difficulty(s, app.select.difficulty).unwrap_or(Difficulty::Hard))
        .collect();
    app.song_folders = app.songs.iter().map(folder_sort_of).collect();
    app.covers = (0..app.songs.len()).map(|_| CoverState::Pending).collect();
    app.cover_lru.clear();
    app.selected.clear();
    app.select.cursor = 0;
    app.select.scroll = 0;
    app.select.jump_scroll = 0;
    app.select.jump_open = None;
    app.context = None;
    sync_selection(app);
}

fn persist(libraries: &[Library], ui: &mut LibUi) {
    ui.error = match save_libraries(libraries) {
        Ok(()) => None,
        Err(e) => Some(format!(
            "无法保存曲库配置 {}: {e}",
            crate::library::config_path().display()
        )),
    };
}

/// 曲库管理只碰库列表和 UI 状态；歌曲表是否要重建用 `dirty` 通知外层，
/// 这样键盘与鼠标两条路径都走同一个 `rescan`。
struct LibCtx<'a> {
    libs: &'a mut Vec<Library>,
    ui: &'a mut LibUi,
    dirty: bool,
}

fn persist_ctx(c: &mut LibCtx) {
    persist(c.libs.as_slice(), c.ui);
    c.dirty = true;
}

/// 文件夹选择默认显示根目录；Windows 上 `drives_view` 让这一屏只列盘符，
/// 另一块盘上的曲库也能一步点到。相对路径从 exe 所在目录解析。
fn fs_root() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.ancestors().last().map(|a| a.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn open_browse(c: &mut LibCtx) {
    let dir = fs_root();
    let items = browse(&dir, true);
    c.ui.browse = Some(BrowseState {
        items,
        dir,
        cursor: 0,
        drives_view: true,
        path_edit: None,
    });
}

/// 路径输入框接受绝对路径与相对路径；相对路径按 exe 所在目录解析，
/// 与 settings.ini 里相对 `path` 的口径一致。
fn resolve_browse_path(text: &str) -> PathBuf {
    let t = text.trim();
    if t.is_empty() {
        return exe_dir();
    }
    let p = PathBuf::from(t);
    if is_abs_path(&p) { p } else { exe_dir().join(p) }
}

fn rename_apply(c: &mut LibCtx, idx: usize, text: &str) {
    if idx >= c.libs.len() {
        return;
    }
    // An empty name falls back to the folder's own name.
    let name = if text.trim().is_empty() {
        folder_name(&c.libs[idx].path)
    } else {
        text.trim().to_string()
    };
    c.libs[idx].name = name;
    c.ui.rename = None;
    persist_ctx(c);
}

fn toggle_lib(c: &mut LibCtx, k: usize) {
    if k < c.libs.len() {
        c.libs[k].enabled = !c.libs[k].enabled;
        persist_ctx(c);
    }
}

fn delete_lib(c: &mut LibCtx, k: usize) {
    if k < c.libs.len() {
        let removed = c.libs.remove(k);
        // Clear hidden-song records covered by this library, but keep those
        // still covered by another one: with nested libraries the old
        // "clear everything under root" also erased the inner library's
        // hidden songs, making them reappear on the next rescan. No audio
        // or generated chart file is deleted here.
        let keep: Vec<PathBuf> = crate::settings::load_hidden_songs().into_iter()
            .filter(|p| !(path_under(&removed.path, p)
                && !c.libs.iter().any(|l| path_under(&l.path, p))))
            .collect();
        let _ = crate::settings::save_hidden_songs(&keep);
        c.ui.cursor = c.ui.cursor.min(c.libs.len().saturating_sub(1));
        persist_ctx(c);
    }
}

fn browse_enter(c: &mut LibCtx, k: usize) {
    let Some(b) = c.ui.browse.as_mut() else { return };
    // (dir, drives_view)。盘根没有 parent，所以「..」在那里回到盘符视图。
    let next = match b.items.get(k) {
        Some(BrowseItem::Parent) => match b.dir.parent() {
            Some(p) => Some((p.to_path_buf(), false)),
            None if !b.drives_view => Some((b.dir.clone(), true)),
            None => None,
        },
        Some(BrowseItem::Dir(p)) => Some((p.clone(), false)),
        None => None,
    };
    if let Some((dir, drives_view)) = next {
        b.dir = dir;
        b.drives_view = drives_view;
        b.items = browse(&b.dir, drives_view);
        b.cursor = 0;
        b.path_edit = None;
    }
}

fn browse_up(c: &mut LibCtx) {
    let Some(b) = c.ui.browse.as_mut() else { return };
    if let Some(p) = b.dir.parent() {
        b.dir = p.to_path_buf();
        b.drives_view = false;
    } else if !b.drives_view {
        b.drives_view = true;
    } else {
        return;
    }
    b.items = browse(&b.dir, b.drives_view);
    b.cursor = 0;
    b.path_edit = None;
}

fn browse_add(c: &mut LibCtx) { browse_add_kind(c, LibraryKind::Chart); }

fn browse_add_song_lib(c: &mut LibCtx) { browse_add_kind(c, LibraryKind::Song); }

fn browse_add_kind(c: &mut LibCtx, kind: LibraryKind) {
    // 输入框里打了路径但还没回车时，直接按「添加此文件夹」也生效。
    let mut bad: Option<String> = None;
    let dir: Option<PathBuf> = match &mut c.ui.browse {
        Some(b) => match b.path_edit.take() {
            Some(text) => {
                let p = resolve_browse_path(&text);
                if p.is_dir() {
                    Some(p)
                } else {
                    b.path_edit = Some(text);
                    bad = Some(format!("不是有效文件夹：{}", p.display()));
                    None
                }
            }
            None if b.drives_view => {
                bad = Some("请先进入一个盘符再添加文件夹".to_string());
                None
            }
            None => Some(b.dir.clone()),
        },
        None => return,
    };
    if let Some(msg) = bad {
        c.ui.error = Some(msg);
        return;
    }
    let Some(dir) = dir else { return };
    c.ui.error = None;
    let mut lib = Library::new(dir);
    lib.kind = kind;
    c.libs.push(lib);
    c.ui.cursor = c.libs.len() - 1;
    c.ui.browse = None;
    persist_ctx(c);
}

/// Mouse actions on the library screen.
fn lib_action(c: &mut LibCtx, a: Action) {
    match a {
        Action::SelectLibrary(k) => c.ui.cursor = k,
        Action::AddLibrary => {
            c.ui.export = None;
            open_browse(c);
        },
        Action::RenameLibrary(k) => {
            if k < c.libs.len() {
                c.ui.cursor = k;
                c.ui.rename = Some((k, c.libs[k].name.clone()));
            }
        }
        Action::ToggleLibrary(k) => toggle_lib(c, k),
        Action::DeleteLibrary(k) => delete_lib(c, k),
        Action::BrowseSelect(k) => browse_enter(c, k),
        Action::BrowseUp => browse_up(c),
        Action::BrowseAdd => browse_add(c),
        Action::BrowseAddSongLib => browse_add_song_lib(c),
        Action::FocusBrowsePath => {
            // 点路径显示区开始一次全新输入；已处于编辑状态时不覆盖内容。
            if let Some(b) = c.ui.browse.as_mut() {
                if b.path_edit.is_none() {
                    b.path_edit = Some(String::new());
                }
            }
        }
        Action::RenameConfirm => {
            if let Some((idx, text)) = c.ui.rename.clone() {
                rename_apply(c, idx, &text);
            }
        }
        Action::RenameCancel => c.ui.rename = None,
        _ => {}
    }
}

/// Returns true when the manager should close and go back to song select.
fn update_libraries(c: &mut LibCtx, input: &Input) -> bool {
    // Rename field. `take` moves the text out so we can freely reassign it.
    if let Some((idx, mut text)) = std::mem::take(&mut c.ui.rename) {
        for &ch in &input.typed {
            text.push(ch);
        }
        if input.backspace {
            text.pop();
        }
        if input.escape {
            return false;
        }
        if input.enter {
            rename_apply(c, idx, &text);
            return false;
        }
        c.ui.rename = Some((idx, text));
        return false;
    }

    // Folder picker.
    if let Some(mut b) = std::mem::take(&mut c.ui.browse) {
        // 路径输入框优先：编辑期间方向键 / 回车 / 快捷键都不生效，
        // 打字与粘贴走 input.typed（与主编辑框同一条输入链）。
        if let Some(mut text) = b.path_edit.take() {
            for &ch in &input.typed {
                text.push(ch);
            }
            if input.backspace {
                text.pop();
            }
            if input.enter {
                let dir = resolve_browse_path(&text);
                if dir.is_dir() {
                    b.dir = dir;
                    b.drives_view = false;
                    b.items = browse(&b.dir, false);
                    b.cursor = 0;
                    c.ui.error = None;
                } else {
                    c.ui.error = Some(format!("不是有效文件夹：{}", dir.display()));
                    b.path_edit = Some(text);
                }
            } else if !input.escape {
                b.path_edit = Some(text);
            }
            c.ui.browse = Some(b);
            return false;
        }
        if input.escape {
            // Esc closes the folder picker. Coming from "导出歌曲" it should
            // also leave the library screen and go back to song select.
            let was_export = c.ui.export.take().is_some();
            return was_export;
        }
        if input.enter {
            let k = b.cursor;
            c.ui.browse = Some(b);
            browse_enter(c, k);
        } else if input.backspace {
            c.ui.browse = Some(b);
            browse_up(c);
        } else {
            c.ui.browse = Some(b);
        }
        return false;
    }

    // Library list.
    if input.escape {
        return true;
    }
    if input.enter && !c.libs.is_empty() {
        let k = c.ui.cursor;
        c.ui.rename = Some((k, c.libs[k].name.clone()));
    }
    false
}

/// 发出一条警告，记录出现时刻。
fn set_notice(app: &mut App, text: String) {
    app.notice = Some(text);
    app.notice_at = Instant::now();
}

/// 当前仍应显示在选曲页「已选歌曲信息」处的警告文字：超过 3 秒即恢复。
/// 触发选择 / 取消选择时由 apply_action 直接清空 notice，无需每帧比较
/// 已选集合签名或重建已选信息文字。
pub fn notice_text(app: &App) -> Option<&str> {
    if app.notice.is_none() || app.notice_at.elapsed() >= Duration::from_secs(3) {
        return None;
    }
    app.notice.as_deref()
}

fn save_cfg(app: &mut App) {
    match app.config.save() {
        Ok(()) => app.notice = None,
        Err(e) => set_notice(app, format!("无法保存设置 {}: {e}", crate::settings::path().display())),
    }
}

fn set_speed(app: &mut App, v: f32) {
    let value = v.clamp(MIN_SPEED, MAX_SPEED);
    // Snap step changes onto the 0.5 grid; a custom value can be any decimal.
    app.config.scroll_speed = (value * 100.0).round() / 100.0;
    save_cfg(app);
}

/// Ctrl+C 要复制的内容：当前获得键盘输入的文本，或文件夹选择页显示的路径。
/// 剪贴板对象由 main.rs 持有，这里只给出要复制的字符串。
pub fn text_for_clipboard(app: &App) -> Option<String> {
    if let Some((_, text)) = &app.edit {
        return Some(text.clone());
    }
    if let Some((_, text)) = &app.lib_ui.rename {
        return Some(text.clone());
    }
    if let Some(b) = &app.lib_ui.browse {
        return Some(b.path_edit.clone().unwrap_or_else(|| b.dir.to_string_lossy().into_owned()));
    }
    None
}

/// 打开一个文本输入框。先把上一个框提交，避免切换时丢输入。
fn open_edit(app: &mut App, field: EditField) {
    commit_edit(app);
    let text = match field {
        EditField::Search => app.filter.search.clone(),
        EditField::LevelMin => app.filter.level_min.to_string(),
        EditField::LevelMax => app.filter.level_max.to_string(),
        EditField::Speed => format!("{:.2}", app.config.scroll_speed),
        EditField::Offset => format!("{:+.0}", app.config.offset_ms),
        EditField::DisplayOffset => format!("{:+.0}", app.config.display_offset_ms),
        EditField::ChartDiff => String::new(),
        EditField::PlayerName => app.config.player_name.clone(),
        EditField::ReplayName => app.replay_ui.rename.as_ref().map(|x| x.1.clone()).unwrap_or_default(),
        EditField::ReplayPlayer => app.replay_ui.rename.as_ref().map(|x| x.2.clone()).unwrap_or_default(),
        EditField::ReplayPlayer2 => app.replay_ui.rename_player2.clone(),
    };
    app.edit = Some((field, text));
    app.context = None;
}

/// 提交当前编辑框。搜索框在输入时已实时同步到 filter，这里只收尾；
/// 等级上下限、下落速度与判定偏移在回车 / 失焦时解析生效。
fn commit_edit(app: &mut App) {
    let Some((field, text)) = app.edit.take() else { return };
    match field {
        EditField::Search => {
            app.filter.search = text;
        }
        EditField::LevelMin | EditField::LevelMax => {
            let v = text.trim().parse::<u16>().unwrap_or(0).min(99);
            if field == EditField::LevelMin {
                app.filter.level_min = v;
                if app.filter.level_max < v {
                    app.filter.level_max = v;
                }
            } else {
                app.filter.level_max = v;
                if app.filter.level_min > v {
                    app.filter.level_min = v;
                }
            }
            app.notice = None;
        }
        EditField::Speed => match text.trim().parse::<f32>() {
            Ok(v) if (MIN_SPEED..=MAX_SPEED).contains(&v) => {
                app.config.scroll_speed = v;
                app.notice = None;
                save_cfg(app);
            }
            _ => {
                set_notice(app, format!("请输入 {:.1} ~ {:.1} 之间的数字", MIN_SPEED, MAX_SPEED));
            }
        },
        // The chart-difficulty box is committed by its own prompt action.
        EditField::PlayerName => {
            app.config.player_name = crate::replay::trim_name(&text, 32);
            save_cfg(app);
        },
        EditField::ReplayName | EditField::ReplayPlayer | EditField::ReplayPlayer2 => {
            // Only the results-screen naming window may edit the player name.
            let can_edit_player = app.replay_ui.rename_player;
            // End the &mut borrow of `rename` before save_cfg(&mut App).
            let mut new_player: Option<String> = None;
            if let Some((_, d, p)) = &mut app.replay_ui.rename {
                if field == EditField::ReplayName {
                    *d = crate::replay::trim_name(&text, crate::replay::MAX_DISPLAY_NAME);
                } else if field == EditField::ReplayPlayer && can_edit_player {
                    *p = crate::replay::trim_name(&text, crate::replay::MAX_PLAYER_NAME);
                    new_player = Some(p.clone());
                }
            }
            // The 2P field has its own slot: writing it into `p` (as the
            // ReplayPlayer branch does) would overwrite 1P's name AND the
            // default player-name setting with the 2P text.
            if field == EditField::ReplayPlayer2 && can_edit_player {
                app.replay_ui.rename_player2 =
                    crate::replay::trim_name(&text, crate::replay::MAX_PLAYER_NAME);
            }
            if let Some(p) = new_player {
                app.config.player_name = p;
                save_cfg(app);
            }
        },
        EditField::DisplayOffset => match text.trim().parse::<i32>() {
            Ok(v) if (-500..=500).contains(&v) => {
                app.config.display_offset_ms = v as f64;
                save_cfg(app);
                app.notice = None;
            }
            _ => {
                set_notice(app, "请输入 -500 ~ 500 之间的整数".to_string());
            }
        },
        EditField::ChartDiff => {},
        EditField::Offset => match text.trim().parse::<i32>() {
            Ok(v) if (-500..=500).contains(&v) => {
                set_offset(app, v as f64);
                app.notice = None;
            }
            _ => {
                set_notice(app, "请输入 -500 ~ 500 之间的整数".to_string());
            }
        },
    }
    scroll_to_selection(app, false);
}

fn set_offset(app: &mut App, v: f64) {
    app.config.offset_ms = v.clamp(-500.0, 500.0);
    save_cfg(app);
}

/// 把设置页选项复位为默认值，并立即应用到音频与设置文件。自定义按键只在
/// 确认面板勾选「同时恢复默认键位」时才复位。下落速度、封面尺寸、谱面难度
/// 与曲库列表不在设置页内，保持不变。
fn reset_settings(app: &mut App) {
    let d = crate::settings::Settings::default();
    app.config.master_volume = d.master_volume;
    app.config.key_volume = d.key_volume;
    app.config.bg_volume = d.bg_volume;
    app.config.offset_ms = d.offset_ms;
    app.config.display_offset_ms = d.display_offset_ms;
    app.config.judge_mode = d.judge_mode;
    app.config.judge_difficulty = d.judge_difficulty;
    app.config.fps_limit = d.fps_limit;
    app.config.vsync = d.vsync;
    app.config.show_fps = d.show_fps;
    app.config.play_bga = d.play_bga;
    // 会话态三项不进 settings.ini，复位时也一并关掉。
    app.config.debug_level = 0;
    app.config.autosync_arm = false;
    app.config.field_position = d.field_position;
    app.config.midi_port = d.midi_port;
    // Default off: the confirmation panel's 「同时恢复默认键位」 toggle is
    // unchecked, so resetting the settings page leaves custom bindings alone.
    if app.reset_keybinds {
        app.config.keybinds = d.keybinds.clone();
    }
    app.reset_keybinds = false;
    app.keybind_capture = None;
    app.audio.set_master_volume(d.master_volume);
    app.audio.set_key_volume(d.key_volume);
    app.audio.set_bg_volume(d.bg_volume);
    app.notice = None;
    save_cfg(app);
}

fn set_volume(app: &mut App, v: f32) {
    let value = v.clamp(0.0, 1.0);
    app.config.master_volume = value;
    app.audio.set_master_volume(value);
    app.volume_dirty = true;
}

fn set_key_volume(app: &mut App, v: f32) {
    let value = v.clamp(0.0, 1.0);
    app.config.key_volume = value;
    app.audio.set_key_volume(value);
    app.volume_dirty = true;
}

fn set_bg_volume(app: &mut App, v: f32) {
    let value = v.clamp(0.0, 1.0);
    app.config.bg_volume = value;
    app.audio.set_bg_volume(value);
    app.volume_dirty = true;
}

/// 已选但不在筛选结果里的行按 (song, difficulty) 稳定排序，置顶显示；
/// 返回 (全部行, 置顶段长度)。渲染据此给置顶行加标记，并单独统计筛选结果数。
fn merge_pinned(rows: Vec<Row>, selected: &HashSet<Row>) -> (Vec<Row>, usize) {
    let in_rows: HashSet<Row> = rows.iter().copied().collect();
    let mut pinned: Vec<Row> = selected
        .iter()
        .copied()
        .filter(|r| !in_rows.contains(r))
        .collect();
    pinned.sort_by_key(|r| (r.song, r.difficulty.index()));
    let pinned_len = pinned.len();
    pinned.extend(rows);
    (pinned, pinned_len)
}

/// 列表实际显示的行 = 已选但不在筛选结果里的行（置顶）+ 筛选结果。
/// 返回 (行, 置顶段长度)。切换排序/筛选不清空已选；光标由 `sync_selection` 限制。
pub fn list_rows(app: &App) -> (Vec<Row>, usize) {
    merge_pinned(visible(app), &app.selected)
}

fn pinyin_initial(c: char) -> Option<char> {
    let mut src = [0u8; 4];
    let s = c.encode_utf8(&mut src);
    let mut dst = [0u8; 32];
    let (_, _, written, unmappable) =
        encoding_rs::GBK.new_encoder().encode_from_utf8(s, &mut dst, true);
    if unmappable || written != 2 {
        return None;
    }
    let code = (dst[0] as i32 - 0xA0) * 100 + (dst[1] as i32 - 0xA0);
    if !(PINYIN_BOUNDS[0]..PINYIN_BOUNDS[23]).contains(&code) {
        return None;
    }
    for i in 0..PINYIN_INITIALS.len() {
        if (PINYIN_BOUNDS[i]..PINYIN_BOUNDS[i + 1]).contains(&code) {
            return Some(PINYIN_INITIALS[i] as char);
        }
    }
    None
}

/// 三种名称排序（歌曲名 / 文件名 / 文件夹名）的首字分组键：日文假名合并成「日」，
/// 韩文音节合并成「韩」，GB2312 一级汉字按拼音声母（小写，与英文大写锚点
/// 区分），英文与 ASCII 数字用大写；除此之外非中英日韩文字及非数字的
/// 字符（标点、符号、其它语种字符）一律并入标点组「#」。
/// 歌曲名排序的第一层分类：标点 / 数字 / 中文 / 英文 / 日文 / 韩文。
/// 序号就是 `songdb::title_rank`，排序键与锚点分类共用同一套脚本判定。
pub const JUMP_SECTIONS: [&str; 6] = ["#", "0", "中", "英", "日", "韩"];

/// (锚点标签, 第一层分类序号)。日文假名与韩文谚文按各自首字给锚点，
/// 不再把整类塞进单个「日」/「韩」锚点。
fn jump_key(c: char) -> (String, u8) {
    let section = crate::songdb::title_rank(c);
    match section {
        4 | 5 => (c.to_string(), section),
        2 => {
            // 拼音声母必须是小写，否则与 ASCII 首字的大写锚点同键合并。
            // GB2312 一级之外的汉字（繁体 / 生僻 / 扩展区）没有声母，
            // 统一收进一个 ASCII「~」锚点，中文栏里不会再冒出单个汉字。
            let label = pinyin_initial(c)
                .map(|i| i.to_ascii_lowercase().to_string())
                .unwrap_or_else(|| "~".to_string());
            (label, section)
        }
        3 => (c.to_ascii_uppercase().to_string(), section),
        1 => (c.to_string(), section),
        _ => ("#".to_string(), 0),
    }
}

#[derive(Debug, Clone)]
pub struct JumpGroup {
    pub label: String,
    /// 该组首行在 list_rows 中的位置。
    pub pos: usize,
    /// 名称排序时归属的第一层分类；其它排序恒为 0（单层栏）。
    pub section: u8,
}

/// 列表内快速跳转的分组。三种名称排序（歌曲名 / 文件名 / 文件夹名）都是
/// 两层：第一层是首字脚本分类，第二层是该分类下的锚点；等级每 5 级、
/// BPM 每 10 一档；收藏按收藏/未收藏；时长排序不设快速跳转。
/// 相同键只取第一次出现的位置。
pub fn jump_groups(app: &App, rows: &[Row]) -> Vec<JumpGroup> {
    if app.sort == SortKey::Duration {
        return Vec::new();
    }
    let key = |r: &Row| -> (String, u8) {
        match app.sort {
            SortKey::Level => (
                app.songs
                    .get(r.song)
                    .map(|s| (s.level(r.difficulty) / 5 * 5).to_string())
                    .unwrap_or_default(),
                0,
            ),
            SortKey::Bpm => (
                app.songs
                    .get(r.song)
                    .map(|s| ((s.bpm / 10.0).floor() as u32 * 10).to_string())
                    .unwrap_or_default(),
                0,
            ),
            SortKey::Favorite => {
                let fav = app
                    .songs
                    .get(r.song)
                    .map(|s| app.favorites.contains(&s.path))
                    .unwrap_or(false);
                ((if fav { "★" } else { "○" }).to_string(), 0)
            }
            SortKey::Duration | SortKey::Title | SortKey::File | SortKey::Folder => {
                let text: String = match app.sort {
                    // 与 title_sort 同一口径：忽略开头的 [...] 标签，锚点
                    // 分类才会落在列表顺序里那首歌实际的首字上。
                    SortKey::Title => app.songs.get(r.song)
                        .map(|x| crate::songdb::title_sort_text(x.title.as_str()).to_string())
                        .unwrap_or_default(),
                    SortKey::Folder => app.song_folders.get(r.song)
                        .map(|c| c.iter().collect())
                        .unwrap_or_default(),
                    _ => app.songs.get(r.song)
                        .map(|x| x.file_stem().to_string())
                        .unwrap_or_default(),
                };
                match text.chars().next() {
                    Some(c) => jump_key(c),
                    None => ("#".to_string(), 0),
                }
            }
        }
    };
    let mut out: Vec<JumpGroup> = Vec::new();
    let mut seen: HashSet<(u8, String)> = HashSet::new();
    for (i, r) in rows.iter().enumerate() {
        let (label, section) = key(r);
        if seen.insert((section, label.clone())) {
            out.push(JumpGroup { label, pos: i, section });
        }
    }
    out
}

/// 快速跳转栏的一个可见条目。名称排序是两层栏：6 个第一层分类，加上
/// 当前展开分类下的第二层锚点；其它排序仍是单层锚点列表。
#[derive(Debug, Clone)]
pub struct JumpItem {
    pub label: String,
    pub action: Action,
    /// 第一层分类条目（level 0）记序号；第二层 / 单层锚点记 None。
    pub section: Option<u8>,
    /// 当前列表滚动位置所属的锚点，高亮显示。
    pub active: bool,
    /// 第一层分类处于展开态。
    pub expanded: bool,
    /// 0 = 第一层分类，1 = 锚点。
    pub level: u8,
}

pub fn jump_items(app: &App, groups: &[JumpGroup]) -> Vec<JumpItem> {
    if groups.is_empty() {
        return Vec::new();
    }
    let active_gi = groups
        .iter()
        .rposition(|g| g.pos <= app.select.scroll)
        .unwrap_or(0);
    let mut items = Vec::new();
    if app.sort.two_level() {
        for (s, name) in JUMP_SECTIONS.iter().enumerate() {
            let expanded = app.select.jump_open == Some(s as u8);
            items.push(JumpItem {
                label: (*name).to_string(),
                action: Action::JumpSection(s as u8),
                section: Some(s as u8),
                active: false,
                expanded,
                level: 0,
            });
            if !expanded {
                continue;
            }
            for (gi, g) in groups.iter().enumerate() {
                if g.section != s as u8 {
                    continue;
                }
                items.push(JumpItem {
                    label: g.label.clone(),
                    action: Action::QuickJump(gi as u16),
                    section: None,
                    active: gi == active_gi,
                    expanded: false,
                    level: 1,
                });
            }
        }
    } else {
        for (gi, g) in groups.iter().enumerate() {
            items.push(JumpItem {
                label: g.label.clone(),
                action: Action::QuickJump(gi as u16),
                section: None,
                active: gi == active_gi,
                expanded: false,
                level: 1,
            });
        }
    }
    items
}

/// 选曲列表的一次布局结果。仅选曲页每帧取用；`render::build` 通常每帧只
/// 调一次，只有 `game::update` 改了布局输入或切换屏幕时才再调一次。无论
/// 哪种情况，只有布局输入变化时才重算 `list_rows` + `jump_groups`，多次
/// 调用共用同一份。
#[derive(Debug, Clone)]
pub struct ListCache {
    rev: u64,
    pub rows: Vec<Row>,
    /// 实际显示行（含聚合 / 展开），光标、滚动、渲染共用这份序列。
    pub display: Vec<DisplayRow>,
    /// 与 display 等长的代表行，供按下标工作的旧逻辑使用。
    pub repr: Vec<Row>,
    /// 当前展开层的成员在 display 中的区间 [start, count) 与该层收起按钮
    /// 的组 id，用于缩进和折叠按钮（文件夹层或歌曲层，二者不同时存在）。
    pub expanded_range: Option<(usize, usize, u16)>,
    /// 顶端「已选但不在筛选结果里」那一段的长度；其后是筛选结果。
    pub pinned_len: usize,
    pub groups: Vec<JumpGroup>,
}

impl Default for ListCache {
    fn default() -> Self {
        // u64::MAX 保证首帧一定重算；layout_rev 从 0 起。
        Self {
            rev: u64::MAX, rows: Vec::new(), display: Vec::new(),
            repr: Vec::new(), expanded_range: None,
            pinned_len: 0, groups: Vec::new(),
        }
    }
}

/// 版本号不变就直接复用缓存。调用点在每次 `render::build` 之前，
/// 所以 `game::update` 若改了筛选/排序，重建的那次 build 会自动拿到新布局。
pub fn ensure_list_cache(app: &App, cache: &mut ListCache) {
    if cache.rev == app.layout_rev {
        return;
    }
    diag::LAYOUT_REBUILDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (rows, pinned_len) = list_rows(app);
    let grouping = app.sort.grouped();
    let (display, expanded_range) = if grouping {
        build_groups(app, &rows, pinned_len, app.expanded_folder, app.expanded_group)
    } else {
        (rows.iter().map(|&r| DisplayRow::Song(r)).collect(), None)
    };
    let repr: Vec<Row> = display.iter().map(|d| match d {
        DisplayRow::Song(r) => *r,
        DisplayRow::Group(g) => g.first,
    }).collect();
    let groups = jump_groups(app, &repr);
    cache.rows = rows;
    cache.display = display;
    cache.repr = repr;
    cache.expanded_range = expanded_range;
    cache.pinned_len = pinned_len;
    cache.groups = groups;
    cache.rev = app.layout_rev;
}

/// 展开层的成员行都滚出当前显示区域时自动收起：歌曲层展开回到文件夹
/// 内的歌曲组列表，文件夹层展开回到文件夹组行。
fn collapse_offscreen(app: &mut App) {
    // Called from Select-only bookkeeping; keep the guard here too so a future
    // caller cannot reintroduce an O(library) walk into the play frame.
    if !matches!(app.screen, Screen::Select) {
        return;
    }
    if !app.sort.grouped() {
        app.expanded_folder = None;
        app.expanded_group = None;
        return;
    }
    let (rows, pinned_len) = list_rows(app);
    let (_, range) = build_groups(app, &rows, pinned_len,
                                  app.expanded_folder, app.expanded_group);
    let Some((pos, n, _)) = range else { return };
    let (start, rows) = app.list_visible;
    if rows == 0 { return }
    let end = start.saturating_add(rows);
    if pos >= end || pos.saturating_add(n) <= start {
        // 收起当前层：歌曲层展开只收歌曲，文件夹层展开收整个文件夹。
        if app.expanded_group.is_some() && app.sort == SortKey::Folder {
            app.expanded_group = None;
        } else {
            app.expanded_folder = None;
            app.expanded_group = None;
        }
    }
}

/// 布局输入（`list_rows`）的全部输入。仅在选曲页帧初/帧末比较它来决定是否
/// 让缓存失效，比在每个 Action 分支里手工标记更不容易漏；播放页根本不取指纹。
#[derive(PartialEq)]
struct LayoutFingerprint {
    sort: SortKey,
    sort_desc: bool,
    filter: SelectFilter,
    songs_len: usize,
    song_difficulty: Vec<Difficulty>,
    favorites_len: usize,
    /// 完整集合而非长度：单选换歌时长度仍是 1，但置顶段内容已变。
    selected: HashSet<Row>,
    /// 两层聚合组展开会改变显示行数，缓存必须随之重算。
    expanded_folder: Option<u16>,
    expanded_group: Option<u16>,
    select_difficulty: Difficulty,
}

fn layout_fingerprint(app: &App) -> LayoutFingerprint {
    LayoutFingerprint {
        sort: app.sort,
        sort_desc: app.sort_desc,
        filter: app.filter.clone(),
        songs_len: app.songs.len(),
        song_difficulty: app.song_difficulty.clone(),
        favorites_len: app.favorites.len(),
        selected: app.selected.clone(),
        expanded_folder: app.expanded_folder,
        expanded_group: app.expanded_group,
        select_difficulty: app.select.difficulty,
    }
}

/// 清空已选集合，并让单选态的光标不再停在此前选中的那首：单选态的
/// 「>」标记与播放目标都取光标行，只清 selected 会留下「又被选中」的假象。
fn clear_selection(app: &mut App) {
    app.selected.clear();
    if !app.multi_select {
        app.select.cursor = app.select.scroll;
    }
}

fn sync_selection(app: &mut App) {
    let v = display_repr(app);
    app.select.cursor = app.select.cursor.min(v.len().saturating_sub(1));
    app.select.scroll = app.select.scroll.min(v.len().saturating_sub(1));
    let groups = jump_groups(app, &v);
    let n = jump_items(app, &groups).len();
    app.select.jump_scroll = app.select.jump_scroll.min(n.saturating_sub(1));
}

/// 锚点栏一屏能放几个条目。render 只把可见条目压进 hits，所以从 hits
/// 反推容量，与绘制端用同一个数字，不用重复一份布局常量。
fn jump_capacity(hits: &[Hit]) -> usize {
    hits.iter()
        .filter(|h| matches!(h.action, Action::QuickJump(_) | Action::JumpSection(_)))
        .count()
}

/// 列表滚动后，两层栏自动展开到当前所属分类，并把锚点栏滚到该锚点，
/// 使 `jump_items` 标出的高亮落在可见范围内。
fn sync_jump(app: &mut App, hits: &[Hit]) {
    if !matches!(&app.screen, Screen::Select) {
        return;
    }
    let v = display_repr(app);
    let groups = jump_groups(app, &v);
    if groups.is_empty() {
        app.select.jump_open = None;
        app.select.jump_scroll = 0;
        return;
    }
    let gi = groups
        .iter()
        .rposition(|g| g.pos <= app.select.scroll)
        .unwrap_or(0);
    app.select.jump_open = if app.sort.two_level() {
        Some(groups[gi].section)
    } else {
        None
    };
    let items = jump_items(app, &groups);
    if let Some(i) = items.iter().position(|it| it.active) {
        app.select.jump_scroll = i.min(items.len().saturating_sub(jump_capacity(hits)));
    }
}

/// 切换排序 / 筛选后把列表滚到首个已选歌曲，不动已选集合。
/// `top_when_unselected` 为真时，当前列表里没有已选歌曲就回到列表顶部。
fn scroll_to_selection(app: &mut App, top_when_unselected: bool) {
    // 从全收起态重新定位，避免旧的展开层把目标歌曲藏起来。
    app.expanded_folder = None;
    app.expanded_group = None;
    let v = display_repr(app);
    if let Some(pos) = v.iter().position(|r| app.selected.contains(r)) {
        app.select.scroll = pos;
        app.select.cursor = pos;
    } else {
        // 选中的谱面可能被收在聚合行里：先展开所在文件夹，再展开所在
        // 歌曲组，否则搜索/换筛选后看不到。
        let target = app.selected.iter().next().copied();
        if let Some(r) = target {
            let rows_now = display_rows(app);
            if let Some(g) = rows_now.iter().find_map(|d| match d {
                DisplayRow::Group(g) if g.is_folder && g.songs.contains(&r.song) => Some(g.id),
                _ => None,
            }) {
                app.expanded_folder = Some(g);
                app.expanded_group = None;
            }
            let rows_now = display_rows(app);
            if let Some(g) = rows_now.iter().find_map(|d| match d {
                DisplayRow::Group(g) if g.songs.contains(&r.song) => Some(g.id),
                _ => None,
            }) {
                app.expanded_group = Some(g);
                let v = display_repr(app);
                if let Some(pos) = v.iter().position(|x| app.selected.contains(x)) {
                    app.select.scroll = pos;
                    app.select.cursor = pos;
                    return;
                }
            }
        }
        if top_when_unselected {
            app.select.scroll = 0;
            app.select.cursor = 0;
        }
        sync_selection(app);
    }
}

/// 播放按钮要启动的行：多选模式下取所有勾选项（按显示顺序），
/// 没有勾选时回退到光标所在行；单选模式只播放真正选中的行，
/// 未选择时返回空，由 start_playback 给出「没有选中的歌曲」提示，
/// 不再把光标默认所在的顶端歌曲当成已选。
fn playback_targets(app: &App) -> Vec<Row> {
    let v = display_repr(app);
    if app.multi_select {
        let checked: Vec<Row> = v
            .iter()
            .copied()
            .filter(|r| app.selected.contains(r))
            .collect();
        if !checked.is_empty() {
            return checked;
        }
        return v.get(app.select.cursor).copied().into_iter().collect();
    }
    v.iter().copied().find(|r| app.selected.contains(r)).into_iter().collect()
}

/// Read `<song stem>.lrc` when the generated chart's video BGA is missing.
/// Accepts `[mm:ss.xx]` and `[mm:ss:xx]` (centiseconds), multiple stamps on
/// one line, and `[offset:±ms]` (positive shifts lyrics earlier). Other
/// bracketed tags (`[ti:]`, `[ar:]`, ...) are metadata, not timestamps.
pub fn parse_lrc(text: &str) -> Vec<(f64, String)> {
    let mut out = Vec::new();
    let mut offset_ms = 0.0f64;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() { continue }
        let mut stamps = Vec::new();
        let mut rest = line;
        while rest.starts_with('[') {
            let Some(end) = rest.find(']') else { break };
            let tag = &rest[1..end];
            if let Some(v) = tag.to_ascii_lowercase().strip_prefix("offset:") {
                if let Ok(ms) = v.trim().replace(' ', "").parse::<f64>() { offset_ms = ms; }
            } else {
                let parts: Vec<&str> = tag.split(':').collect();
                let m = parts.first().and_then(|s| s.trim().parse::<f64>().ok());
                let sec = parts.get(1).and_then(|s| s.trim().parse::<f64>().ok());
                if let (Some(m), Some(sec)) = (m, sec) {
                    // [mm:ss:xx] carries centiseconds in a third field;
                    // [mm:ss.xx] already has them as the fraction of sec.
                    let sub = parts.get(2)
                        .and_then(|s| s.trim().parse::<f64>().ok()).unwrap_or(0.0) / 100.0;
                    stamps.push((m * 60.0 + sec + sub) * 1000.0);
                }
            }
            rest = &rest[end + 1..];
        }
        let text = rest.trim();
        if text.is_empty() { continue }
        for t in stamps { out.push((t, text.to_string())); }
    }
    if offset_ms != 0.0 {
        for (t, _) in &mut out { *t -= offset_ms; }
    }
    out.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    out
}

fn maybe_lyrics(audio: &std::path::Path) -> Vec<(f64, String)> {
    // Priority is decided at draw time by BgaWorker::video_playback_failed()
    // (the worker publishes BgaTrack's failure state): parse the LRC now, but
    // show it only once no video can reach the screen.
    // Checking file existence here would suppress lyrics for a declared video
    // that Media Foundation cannot decode (e.g. HEVC without its extension).
    let p = audio.with_extension("lrc");
    std::fs::read_to_string(&p).ok().map(|s| parse_lrc(&s)).unwrap_or_default()
}

/// Apply one zone's frozen environment to a freshly built `Play`, before the
/// deterministic point queue is rebuilt: deadlines and the AUTO lane set both
/// derive from these values. Shared by replay viewing and every restart that
/// keeps the frozen arrangement (button or play/auto-play shortcut).
fn apply_replay_env(audio: &AudioEngine, p: &mut Play,
                    e: &crate::replay::ZoneEnv) {
    let mode = JudgeMode::from_index(e.judge_mode as usize);
    let jd = JudgeDifficulty::from_index(e.judge_difficulty as usize);
    p.rule = JudgeRule::new(mode, jd);
    for b in p.scores.iter_mut() {
        *b = ScoreBoard::with_rule(p.rule);
        b.total_points = p.chart.total_judgement_points;
        b.life = e.start_life;
    }
    p.start_life = e.start_life;
    p.clock = Clock::new(e.offset_ms, music_rate(e.music_gear));
    audio.set_music_rate(music_rate(e.music_gear));
    p.offset_ms = e.offset_ms;
    p.music_gear = e.music_gear;
    p.lane_first = e.lane_first as usize;
    p.lane_count = e.lane_count as usize;
    p.speeds = [e.scroll_speed; crate::replay::MAX_ZONES];
    p.note_fx = e.note_fx;
    for (i, &v) in e.fx_lane_factor.iter().enumerate() {
        for z in 0..crate::replay::MAX_ZONES {
            p.fx_lane_factor[z * LANE_COUNT + i] = v;
        }
    }
    p.survival = e.survival;
    p.seg_start = (e.seg_start >= 0.0).then_some(e.seg_start);
    p.seg_end = (e.seg_end >= 0.0).then_some(e.seg_end);
    p.seg_used = e.seg_start >= 0.0 || e.seg_end >= 0.0;
    p.sel_once = e.sel_once;
    p.rebuild_auto_events();
    p.rebuild_points();
}

/// Everything the completion frame needs after the worker built a `Play`.
/// The replay / challenge data is cloned into the job so the worker closure
/// owns every input and `Play::new` never touches `App` or `AudioEngine`.
pub struct PlayTail {
    pub replay: Option<(crate::replay::ReplayFile, bool)>,
    pub challenge: Option<crate::replay::ReplayFile>,
    pub autoplay: bool,
    /// Lyrics of a virtual song's source, parsed on the UI thread (one .lrc).
    pub lyrics: Option<Vec<(f64, String)>>,
}

pub struct PlayStart {
    pub play: Play,
    pub audio: AudioPrep,
    pub tail: PlayTail,
}

/// `replay` carries a frozen environment: `(file, view)`. `view=true` plays
/// the recorded input stream (the results-screen "restart" button keeps it);
/// `view=false` starts a LIVE run with the same chart arrangement, used by the
/// play/auto-play shortcuts when a replay is being watched.
///
/// `Play::new` runs on a background worker: it reads and decodes the whole
/// keysound bank, all BGA images, the chart and the MIDI port. Returning
/// `None` here is now the NORMAL path -- the completion frame installs the
/// prepared `Play` into `app.screen`, so callers must not treat None as
/// "this song failed, try the next one".
fn start_song(app: &mut App, row: Row, autoplay: bool,
              replay: Option<(&crate::replay::ReplayFile, bool)>,
              challenge: Option<crate::replay::ReplayFile>) -> Option<Screen> {
    let env = replay.and_then(|(f, _)| f.env.first().cloned());
    if row.song >= app.songs.len() {
        return None;
    }
    let mut row = row;
    let mut extra_lyrics: Option<Vec<(f64, String)>> = None;
    // Virtual "song library" entry: first play asks for levels, then
    // generates them and returns to the list. Any later play reuses them.
    if app.songs[row.song].format.is_song() {
        let charts = crate::chartgen::charts_for(&app.songs[row.song]);
        if charts.is_empty() {
            app.chart_prompt = Some(ChartPrompt {
                row, text: String::new(), export_after: None,
                diff_style: 1, with_2p: false,
            });
            app.edit = Some((EditField::ChartDiff, String::new()));
            return None;
        }
        let source = app.songs[row.song].clone();
        let idx = app.songs.iter().position(|q| q.path == charts[0]);
        if let Some(i) = idx {
            row.song = i;
            extra_lyrics = Some(maybe_lyrics(&source.path));
        } else {
            set_notice(app, "生成谱面尚未进入曲库，请刷新曲库".to_string());
            return None;
        }
    }
    // 追加显示的「筛选外已选歌曲」也必须能播放，所以查完整列表而非筛选结果。
    let vis = display_repr(app);
    if let Some(pos) = vis.iter().position(|&r| r == row) {
        app.select.cursor = pos;
    }
    app.edit = None;
    // WinMM opens a MIDI output device exclusively. The outgoing Play is
    // still held in `app.screen` until `update` assigns the new screen, so
    // its port must be closed here or `MidiPlayer::open` for a restarted /
    // next VOS song fails with MMSYSERR_ALLOCCATED and the new song is mute.
    if let Screen::Playing(old) = &mut app.screen {
        if let Some(midi) = &mut old.midi {
            midi.close();
        }
    }
    let song = app.songs[row.song].clone();
    let (set_index, set_total) = (app.set_index, app.set_total);
    // A challenge has no `replay` env, but its opponent events were recorded
    // with the challenged run's own lane range. Freezing the key count to
    // that env keeps `lane_first` in Step::Input's hidden-lane filter aligned
    // with the injected events; otherwise a 3/5-key setting challenging a
    // 7-key replay silently drops the opponent's edges into phantom MISSes.
    let challenge_env = challenge.as_ref().and_then(|f| {
        let side = app.double.as_ref()
            .map(|d| d.challenge_side as usize).unwrap_or(0);
        f.env.get(side.min(f.env.len().saturating_sub(1)))
    });
    let key_count = env.as_ref().or(challenge_env)
        .map(|e| e.lane_count as u8).unwrap_or(app.key_count);
    let double = app.double.as_ref().map(|d| PlayDouble {
        zone_count: 2, mode: d.mode, roles: d.roles,
        split_chart: challenge.as_ref().is_some_and(|f| f.ensemble != 0),
        side: if challenge.as_ref().is_some_and(|f| f.ensemble != 0) {
            d.challenge_side
        } else { 0 },
    }).or_else(|| replay.and_then(|(f, view)| (f.zone_count == 2).then_some(
        // A two-zone replay that recorded an Ensemble run must be viewed
        // with the BMS 2P chart group and one shared life bar. Treating it
        // as Versus would duplicate the 1P chart into zone 1. F5/F6
        // restarts (view=false) keep the existing single-chart live run.
        PlayDouble { zone_count: 2,
                     mode: if f.ensemble != 0 && view { DoubleMode::Ensemble }
                           else { DoubleMode::Versus },
                     roles: [ZoneRole::Player; crate::replay::MAX_ZONES],
                     split_chart: false, side: 0 },
    )));
    // Owned snapshots for the worker. Nothing below borrows `app`.
    let config = app.config.clone();
    let music_gear = env.as_ref().map_or(app.music_gear, |e| e.music_gear);
    let note_fx = env.as_ref().map_or(app.note_fx, |e| e.note_fx);
    let random = env.as_ref().map(|e| PlayRandom { seed: e.random_seed, perm: e.random_perm });
    let tail = PlayTail {
        replay: replay.map(|(f, v)| (f.clone(), v)),
        challenge, autoplay, lyrics: extra_lyrics,
    };
    let life = app.set_life;
    let survival = app.survival;
    let random_chart = app.random_chart;
    let difficulty = row.difficulty;
    let out_channels = app.audio.output_channels();
    spawn_bg(app, "正在读取谱面", BgAfter::Play, move |_, _| {
        let mut audio = AudioPrep::new(out_channels);
        match Play::new(
            song, difficulty, &config, &mut audio, autoplay,
            set_index, set_total, life, survival, key_count,
            random_chart, music_gear, note_fx, random, double,
        ) {
            Ok(play) => BgResult::Play(Box::new(PlayStart { play, audio, tail })),
            // A read / decode failure is a notice, not a panic. pump_bg's
            // existing Text-on-non-text-tail branch publishes it.
            Err(e) => BgResult::Text(format!("无法读取谱面：{e}")),
        }
    });
    None
}

/// Completion frame: install the decoded bank and the prepared Play, then
/// apply the replay / challenge / lyrics tails that used to sit right after
/// the synchronous `Play::new` call. All of it is O(1) or O(notes) pure
/// in-memory work; no disk or decode happens here.
fn finish_start_song(app: &mut App, mut start: PlayStart) {
    app.audio.install_prep(&mut start.audio);
    let PlayStart { mut play, tail, .. } = start;
    let env = tail.replay.as_ref().and_then(|(f, _)| f.env.first().cloned());
    let replay = tail.replay.as_ref().map(|(f, v)| (f, *v));
    let challenge = tail.challenge;
    app.replay_viewing = replay.map_or(false, |(_, view)| view);
    // A live finish records a replay. AUTO skips this, and plain
    // replay viewing clears it again (do not record a replay of a
    // replay). A shortcut restart is a live run, so its new attempt
    // is itself saveable.
    if !tail.autoplay {
        play.recorder = Some(ReplayRecorder {
            events: Vec::new(), zone_count: play.zone_count,
        });
    }
    // 回放挑战：对手事件驱动非真人区，玩家键盘仍走真人区。
    if let Some(f) = challenge {
        let z = app.double.as_ref()
            .and_then(|d| d.roles.iter().position(|&r| r == ZoneRole::Replay))
            .unwrap_or(1);
        let side = app.double.as_ref().map(|d| d.challenge_side).unwrap_or(0);
        let two = f.zone_count == 2;
        play.opponent = Some(ReplayState {
            file: f, cursor: 0, zone_offset: z as u8,
            zone_filter: two.then_some(side),
        });
        if two {
            play.zone_labels[z as usize] =
                if side == 0 { "玩家1回放" } else { "玩家2回放" };
        }
    }
    if let Some((f, view)) = replay {
        if let Some(e) = &env {
            apply_replay_env(&app.audio, &mut play, e);
        }
        if let Some(e2) = f.env.get(1).copied() {
            play.speeds[1] = e2.scroll_speed;
            play.start_life = play.start_life.max(e2.start_life);
        }
        if view {
            play.replay = Some(ReplayState { file: f.clone(), cursor: 0, zone_offset: 0, zone_filter: None });
            play.recorder = None;
            let pair = f.zone_count == 2;
            for z in 0..f.zone_count as usize {
                let auto = f.auto_zones & (1 << z) != 0;
                play.zone_auto[z] = auto;
                play.zone_silent[z] = auto;
                play.zone_labels[z] = if auto { "自动回放" }
                    else if pair && z == 0 { "玩家1回放" }
                    else if pair { "玩家2回放" }
                    else { "玩家回放" };
            }
            if f.auto_zones != 0 { play.rebuild_auto_events(); }
        }
    }
    if let Some(l) = tail.lyrics {
        play.lyrics = l;
    }
    app.screen = Screen::Playing(play);
}

fn reset_set(app: &mut App) {
    app.pending_replays.clear();
    app.replay_set.clear();
    app.replay_viewing = false;
    app.set_list.clear();
    app.set_index = 0;
    app.set_total = 0;
    app.set_results.clear();
    app.set_results_2p.clear();
    app.double_result = None;
    app.results_scroll = 0;
}

/// Overwrite this slot's result. Called on every natural finish, so a retry
/// (重新开始 from the results screen) replaces the old score instead of
/// appending a second row.
fn record_result(app: &mut App, r: ResultState, r2: Option<ResultState>) {
    let idx = app.set_index.max(1);
    app.set_results.resize_with(app.set_total, || None);
    app.set_results_2p.resize_with(app.set_total, || None);
    if idx >= 1 && idx <= app.set_results.len() {
        app.set_results[idx - 1] = Some(r);
        app.set_results_2p[idx - 1] = r2;
    }
}

/// Fisher-Yates with a time-seeded xorshift, so no extra dependency.
/// Used only when a new set starts. `other` MUST be as long as `rows`: every
/// swap in `rows` is mirrored at the same indices. `start_playback` only
/// calls this when the challenge vector matches the song list.
fn shuffle_rows_with<T>(rows: &mut [Row], other: &mut [T]) {
    let mut state = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e37_79b9_7f4a_7c15)
        | 1;
    for i in (1..rows.len()).rev() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let j = (state % (i as u64 + 1)) as usize;
        rows.swap(i, j);
        if i < other.len() && j < other.len() { other.swap(i, j); }
    }
}

fn shuffle_rows(rows: &mut [Row]) {
    shuffle_rows_with::<()>(rows, &mut []);
}

/// 2P 通道是否存在：合奏的前置条件，只在角色窗口打开时读所选歌曲。
pub fn song_has_2p(song: &SongEntry) -> bool {
    if song.format != SongFormat::Bms { return false }
    crate::bms::BmsFile::load_fixed(&song.path).map(|b| b.has_2p()).unwrap_or(false)
}

/// 左右角色唯一推导出的模式；合奏必须显式开启且两侧都是玩家。
pub fn double_mode(roles: [ZoneRole; 2], ensemble: bool) -> Option<DoubleMode> {
    if ensemble {
        return (roles == [ZoneRole::Player, ZoneRole::Player])
            .then_some(DoubleMode::Ensemble);
    }
    let non: Vec<ZoneRole> = roles.iter().copied()
        .filter(|r| *r != ZoneRole::Player).collect();
    if non.len() > 1 || roles.iter().all(|r| *r != ZoneRole::Player) { return None }
    Some(match non.first() {
        None => DoubleMode::Versus,
        Some(ZoneRole::Auto) => DoubleMode::VsAuto,
        Some(ZoneRole::Replay) => DoubleMode::Challenge,
        _ => return None,
    })
}

/// 每首歌都有回放时，回放角色才可用。
pub fn replays_available(pr: &DoublePrompt) -> bool {
    pr.candidates.iter().all(|c| !c.is_empty())
}

/// Identification step for a role pair: two Player zones must be told apart,
/// a single Player zone needs no keyboard identification at all (device_event
/// sends every keyboard there). "> player count" means done.
pub fn double_device_step(roles: [ZoneRole; 2]) -> u8 {
    let players = roles.iter().filter(|r| **r == ZoneRole::Player).count() as u8;
    if players > 1 { 1 } else { players + 1 }
}

/// 打开角色选择窗口：冻结已选歌曲、回放候选与逐首配对。
fn open_double_prompt(app: &mut App,
                      prefill: Option<(Vec<Row>, Vec<Option<usize>>, [ZoneRole; 2])>)
    -> Option<Screen> {
    let (songs, picks0, roles) = prefill.unwrap_or_else(||
        (playback_targets(app), Vec::new(), [ZoneRole::Player; 2]));
    if songs.is_empty() {
        set_notice(app, "没有选中的歌曲".into());
        return None;
    }
    // Row indices from the manager refer to the currently displayed list;
    // carry their paths so the worker's fresh scan can re-resolve them.
    let picks: Vec<Option<PathBuf>> = picks0.iter().map(|p| p.and_then(|i|
        app.replay_ui.rows.get(i).map(|r| r.path.clone()))).collect();
    spawn_replay_scan(app, ReplaysTail::OpenDouble { songs, picks, roles });
    None
}

/// 从「开始」按钮落成一个连播组。
fn confirm_double_prompt(app: &mut App) -> Option<Screen> {
    let pr = match app.double_prompt.clone() {
        Some(p) => p,
        None => return None,
    };
    let Some(mode) = double_mode(pr.roles, pr.ensemble) else {
        set_notice(app, "至少需要一名玩家，且自动播放 / 回放只能由一侧选择".into());
        return None;
    };
    let players = pr.roles.iter().filter(|r| **r == ZoneRole::Player).count() as u8;
    // Only a two-player session needs device identification to tell the
    // keyboards apart; with one Player zone every keyboard drives that zone.
    if players > 1 && pr.device_step <= players {
        set_notice(app, "请先按提示依次按下玩家的键盘".into());
        return None;
    }
    if mode == DoubleMode::Challenge
        && (pr.picks.len() != pr.songs.len() || pr.picks.iter().any(|p| p.is_none())) {
        set_notice(app, "请为每首歌选择对应的回放".into());
        return None;
    }
    let mut challenge = Vec::with_capacity(pr.songs.len());
    for p in pr.picks.iter() {
        let f = if mode == DoubleMode::Challenge {
            p.and_then(|k| pr.rows.get(k)).map(|r| r.file.clone())
        } else { None };
        challenge.push(f);
    }
    app.double_prompt = None;
    let challenge_side = pr.challenge_side;
    app.double = Some(DoubleSetup { mode, roles: pr.roles, challenge, challenge_side });
    start_playback(app, pr.songs.clone(), false)
}

/// Start a PLAY / AUTO set: first song now, the whole list kept for stepping.
fn start_playback(app: &mut App, mut list: Vec<Row>, autoplay: bool) -> Option<Screen> {
    app.pending_replays.clear();
    app.replay_set.clear();
    app.replay_viewing = false;
    if list.is_empty() {
        set_notice(app, "没有选中的歌曲".into());
        return None;
    }
    // 随机顺序只在这里、即按下播放 / 自动播放的那一刻决定。上一首、下一首、
    // 连播自动推进与结算页重新开始都直接复用已洗好的 set_list，不再重洗。
    if app.random_order && list.len() > 1 {
        // 每首挑战来源必须跟着同一份洗好的 set_list 重排。
        let mut ch = app.double.as_ref().map(|d| d.challenge.clone()).unwrap_or_default();
        if ch.len() == list.len() {
            shuffle_rows_with(&mut list, &mut ch);
        } else {
            shuffle_rows(&mut list);
        }
        if let Some(d) = app.double.as_mut() { d.challenge = ch; }
    }
    app.set_list = list.into_iter().map(|r| (r, autoplay)).collect();
    app.set_total = app.set_list.len();
    app.set_index = 1;
    app.set_results.clear();
    app.set_results_2p.clear();
    app.double_result = None;
    app.results_scroll = 0;
    // 新的一组从满血开始；血量上限按当前判定方式 / 判定难度决定。
    let max = JudgeRule::new(app.config.judge_mode, app.config.judge_difficulty).life_max();
    app.set_life = max;
    app.set_entry_life = max;
    let screen = start_at(app, 1);
    if screen.is_none() && app.chart_prompt.is_none() && app.chart_job.is_none() {
        reset_set(app);
    }
    screen
}

/// Start the 1-based song `idx`, skipping forward over ones that fail to load.
/// `start_song` replaces the audio bank, which also stops the outgoing song.
fn start_at(app: &mut App, mut idx: usize) -> Option<Screen> {
    // 进入这一首时的血量：播放页「重新开始」回到它，而不是回满。
    app.set_entry_life = app.set_life;
    while idx >= 1 && idx <= app.set_total {
        app.set_index = idx;
        let rf = replay_at(app, idx);
        if let Some(f) = &rf {
            app.set_life = f.env[0].start_life;
            app.set_entry_life = app.set_life;
        }
        let (row, autoplay) = app.set_list[idx - 1];
        let setup = rf.as_ref().map(|f| (f, true));
        // 每首挑战来源与 set_list 同序；start_playback 洗牌时一起重排。
        let opp = app.double.as_ref()
            .and_then(|d| d.challenge.get(idx - 1))
            .and_then(|x| x.clone());
        if let Some(s) = start_song(app, row, autoplay, setup, opp) {
            return Some(s);
        }
        // A no-chart song opened the level prompt: hold the queue here
        // instead of stepping to the next song. The job clears the set when
        // it finishes, since generation no longer starts playback.
        // start_song now returns None as its NORMAL path: the Play is being
        // built on a worker. Do not walk to the next queue entry.
        if !app.bg_jobs.is_empty() || app.chart_prompt.is_some()
            || app.chart_job.is_some() {
            return None;
        }
        idx += 1;
    }
    set_notice(app, "队列中的歌曲无法加载".into());
    reset_set(app);
    Some(Screen::Select)
}

fn start_prev(app: &mut App) -> Option<Screen> {
    app.set_entry_life = app.set_life;
    let mut idx = app.set_index.saturating_sub(1);
    while idx >= 1 {
        app.set_index = idx;
        let (row, autoplay) = app.set_list[idx - 1];
        let rf = replay_at(app, idx);
        // Same as start_at: a replay-slot entry inherits its frozen life, and
        // a challenge slot must keep its opponent. Dropping `opp` here left
        // the previous song of a challenge set with an unplayed Replay zone
        // whose Expire queue produced nothing but MISSes.
        if let Some(f) = &rf {
            app.set_life = f.env[0].start_life;
            app.set_entry_life = app.set_life;
        }
        let opp = double_challenge_at(app, idx);
        if let Some(s) = start_song(app, row, autoplay,
                                    rf.as_ref().map(|f| (f, true)), opp) {
            return Some(s);
        }
        // A queued Play job is a successful start in progress, not a miss.
        if !app.bg_jobs.is_empty() { return None; }
        idx -= 1;
    }
    None
}

/// Restart the current song (play screen's button and single-song results).
/// 单曲时 set_entry_life 是满血，所以血量回满；多选时回到进入该曲时的血量。
fn restart_current(app: &mut App) -> Option<Screen> {
    let idx = app.set_index.max(1);
    let (row, autoplay) = *app.set_list.get(idx - 1)?;
    app.set_life = app.set_entry_life;
    // Playback/auto-play shortcuts use restart_with_autoplay instead: they
    // keep the SAME frozen chart arrangement but open a live run. The button
    // replays the replay itself when the current run is replay viewing.
    let rf = replay_at(app, idx);
    let view = app.replay_viewing;
    let challenge = double_challenge_at(app, idx);
    start_song(app, row, autoplay, rf.as_ref().map(|f| (f, view)), challenge)
}

/// Opponent replay for a set slot, kept alive across restarts. Without it a
/// challenge restart builds an unplayed Replay zone, which the Expire queue
/// then turns into nothing but MISSes.
fn double_challenge_at(app: &App, idx: usize) -> Option<crate::replay::ReplayFile> {
    app.double.as_ref()
        .and_then(|d| d.challenge.get(idx.saturating_sub(1)))
        .cloned().flatten()
}

/// Frozen replay for a set slot; None for ordinary PLAY / AUTO slots.
fn replay_at(app: &App, idx: usize) -> Option<crate::replay::ReplayFile> {
    app.replay_set.get(idx.saturating_sub(1)).cloned().flatten()
}

fn row_from(song: usize, d: u8) -> Row {
    Row { song, difficulty: Difficulty::ALL[(d as usize).min(2)] }
}

/// 在系统文件管理器里定位歌曲文件：Windows 用 `explorer /select,`，
/// macOS 用 `open -R`，其余平台退化为打开所在目录。
fn open_file_location(path: &Path) -> std::io::Result<()> {
    // spawn (not status) so a slow Explorer never stalls the render loop;
    // each branch is cfg'd so no platform sees a dead command name.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Explorer's /select, needs an absolute path. canonicalize also
        // resolves `..` and returns a \\?\-prefixed long path, which
        // Explorer does not accept -- strip just that prefix.
        let abs = std::fs::canonicalize(path).unwrap_or_else(|_| {
            std::env::current_dir().unwrap_or_default().join(path)
        });
        let mut text = abs.to_string_lossy().into_owned();
        // Long-path prefix is not a valid Explorer path; UNC needs the
        // `\\?\UNC\` form converted back to `\\server\share\...`.
        text = if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{}", rest)
        } else if let Some(rest) = text.strip_prefix(r"\\?\") {
            rest.to_string()
        } else {
            text
        };
        // Rust's normal arg quoting wraps the WHOLE `/select,C:\...` in
        // quotes when the path has spaces; Explorer then fails to parse it
        // and falls back to "This PC" / "My Files". raw_arg keeps the
        // canonical form: /select,"C:\..." (only the path is quoted).
        // OsString args go to CreateProcessW as UTF-16, so full-width and
        // other non-ASCII characters survive intact.
        let select = format!("/select,\"{}\"", text);
        if std::process::Command::new("explorer")
            .raw_arg(&select)
            .spawn()
            .is_ok()
        {
            return Ok(());
        }
        // Last resort: open the containing folder, never "This PC".
        let dir = abs.parent().unwrap_or(&abs).to_string_lossy().into_owned();
        std::process::Command::new("explorer")
            .raw_arg(format!("\"{}\"", dir))
            .spawn()?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg("-R").arg(path).spawn()?;
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        std::process::Command::new("xdg-open").arg(dir).spawn()?;
    }
    Ok(())
}

/// 删除歌曲文件：OJN 连同配对的 .ojm，BMS 只删谱面文件本身（`#WAVxx`
/// 样本可能由多份谱面共用，一律不动）。无谱面歌曲例外：只删它生成的
/// 谱面，还没生成过就持久化隐藏，音频文件永不删除。
fn delete_song_files(app: &mut App, song: usize) {
    let Some(entry) = app.songs.get(song).cloned() else { return };
    if entry.format.is_song() {
        // "Delete" on a no-chart song only removes its generated charts; the
        // audio file is never touched. With no chart yet, hide the entry
        // (persisted) instead of deleting the file.
        let charts = crate::chartgen::charts_for(&entry);
        if charts.is_empty() {
            let mut hidden = crate::settings::load_hidden_songs();
            if !hidden.contains(&entry.path) { hidden.push(entry.path.clone()); }
            let _ = crate::settings::save_hidden_songs(&hidden);
            set_notice(app, "已从歌曲列表隐藏（文件未删除）".to_string());
        } else {
            for c in &charts { let _ = fs::remove_file(c); }
            set_notice(app, format!("已删除 {} 份谱面（歌曲文件保留）", charts.len()));
        }
        app.context = None;
        app.edit = None;
        rescan(app);
        return;
    }
    let (ojn, ojm) = (entry.path.clone(), entry.ojm_path.clone());
    let mut failed = Vec::new();
    if let Err(e) = fs::remove_file(&ojn) {
        failed.push(format!("{}: {e}", ojn.display()));
    }
    if ojm != ojn && ojm.is_file() {
        if let Err(e) = fs::remove_file(&ojm) {
            failed.push(format!("{}: {e}", ojm.display()));
        }
    }
    app.favorites.remove(&ojn);
    let msg = match save_favorites(&app.favorites) {
        Err(e) => format!("收藏列表保存失败：{e}"),
        Ok(()) if failed.is_empty() => format!("已删除 {}", ojn.display()),
        Ok(()) => format!("部分文件未能删除：{}", failed.join("; ")),
    };
    set_notice(app, msg);
    app.context = None;
    app.edit = None;
    rescan(app);
}

/// 批量删除已选歌曲的文件；按歌曲去重，规则与单曲删除相同。
/// 无谱面歌曲走同一套「删谱面 / 持久化隐藏」分流，不进文件删除链。
/// 与单曲删除共用同一套失败收集与收藏清理，但收藏列表只保存一次。
fn delete_selected_files(app: &mut App, songs: &[usize]) {
    let mut failed = Vec::new();
    let mut deleted = 0usize;
    let mut chart_only = Vec::new();
    let mut hidden = crate::settings::load_hidden_songs();
    for &song in songs {
        let Some(entry) = app.songs.get(song).cloned() else { continue };
        if entry.format.is_song() {
            let charts = crate::chartgen::charts_for(&entry);
            if charts.is_empty() {
                if !hidden.contains(&entry.path) { hidden.push(entry.path.clone()); }
            } else {
                chart_only.extend(charts);
            }
            deleted += 1;
            continue;
        }
        let (ojn, ojm) = (entry.path.clone(), entry.ojm_path.clone());
        let mut ok = true;
        if let Err(e) = fs::remove_file(&ojn) {
            failed.push(format!("{}: {e}", ojn.display()));
            ok = false;
        }
        if ojm != ojn && ojm.is_file() {
            if let Err(e) = fs::remove_file(&ojm) {
                failed.push(format!("{}: {e}", ojm.display()));
                ok = false;
            }
        }
        if ok {
            deleted += 1;
        }
        // 有文件删掉了才从收藏里摘掉；部分失败时仍保留收藏项。
        if ok {
            app.favorites.remove(&ojn);
        }
    }
    let _ = crate::settings::save_hidden_songs(&hidden);
    for c in &chart_only { let _ = fs::remove_file(c); }
    let msg = match save_favorites(&app.favorites) {
        Err(e) => format!("收藏列表保存失败：{e}"),
        Ok(()) if failed.is_empty() => format!("已删除 {} 首", deleted),
        Ok(()) => format!("已删除 {} 首；部分文件未能删除：{}", deleted, failed.join("; ")),
    };
    set_notice(app, msg);
    app.context = None;
    app.edit = None;
    rescan(app);
}

/// 收藏开关：播放页 F8 / 右键菜单共用。
fn toggle_favorite_path(app: &mut App, path: &Path) {
    if !app.favorites.remove(path) {
        app.favorites.insert(path.to_path_buf());
    }
    if let Err(e) = save_favorites(&app.favorites) {
        set_notice(app, format!("收藏列表保存失败：{e}"));
    }
}

/// F5 / F6 在播放页且没有选区时：沿用当前连播槽位，只改演奏方式重开。
/// F5 / F6 on the play or results screen: re-open the current song with the
/// same frozen chart arrangement (env) but as a live PLAY / AUTO run, so the
/// new attempt can itself be saved. Replay viewing keeps its own button path.
fn restart_with_autoplay(app: &mut App, autoplay: bool) -> Option<Screen> {
    let idx = app.set_index.max(1);
    let (row, auto) = {
        let Some(entry) = app.set_list.get_mut(idx - 1) else { return None };
        entry.1 = autoplay;
        *entry
    };
    app.set_life = app.set_entry_life;
    let rf = replay_at(app, idx);
    let challenge = double_challenge_at(app, idx);
    start_song(app, row, auto, rf.as_ref().map(|f| (f, false)), challenge)
}

/// Folder name for each distinct song index, in the exact order used by
/// `export_songs`: safe title + `_2` avoidance. This is the single source of
/// truth for export / replay-manifest pairing, so the two cannot drift.
/// `app.selected` holds Rows, so one song may appear under several
/// difficulties; indices are deduplicated here.
pub fn export_folder_names(songs: &[SongEntry], indices: &[usize]) -> Vec<(usize, String)> {
    let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for &i in indices.iter().filter(|&&i| seen.insert(i)) {
        let Some(song) = songs.get(i) else { continue };
        let name = if song.title.trim().is_empty() {
            song.path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
        } else {
            song.title.trim().to_string()
        };
        let safe: String = name.chars().map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            _ => c,
        }).collect();
        // Same title in two folders still gets its own subdirectory.
        let mut folder = safe.clone();
        let mut n = 2;
        while !used.insert(folder.clone()) {
            folder = format!("{}_{}", safe, n);
            n += 1;
        }
        out.push((i, folder));
    }
    out
}

/// Song export on a worker; the result text is the completion notice (or is
/// handed to a later rescan job through `bg_text`).
pub fn spawn_export_songs(app: &mut App, dest: PathBuf, indices: Vec<usize>, after: BgAfter) {
    let songs = app.songs.clone();
    spawn_bg(app, "正在导出歌曲", after, move |_, _| {
        BgResult::Text(export_songs(&songs, &dest, &indices))
    });
}

/// Copy every file a song uses into its own subdirectory of `dest`.
/// Missing files are skipped. Ungenerated no-chart songs are handled by the
/// export flow's level prompt before this is called, so no chart is written
/// here and no level is silently chosen on the user's behalf.
pub fn export_songs(songs: &[SongEntry], dest: &std::path::Path, indices: &[usize]) -> String {
    let mut copied = 0usize;
    let mut dirs = 0usize;
    for (i, folder) in export_folder_names(songs, indices) {
        let Some(song) = songs.get(i) else { continue };
        let dir = dest.join(&folder);
        if std::fs::create_dir_all(&dir).is_err() { continue }
        dirs += 1;
        for src in crate::tags::song_files(song) {
            let Some(n) = src.file_name() else { continue };
            if !src.is_file() { continue }
            if std::fs::copy(&src, dir.join(n)).is_ok() {
                copied += 1;
                // Exported generated charts are flattened into `dir` next to
                // their audio/video, so their absolute `#WAV01` / `#BMP01`
                // declarations must become relative to the copy. The original
                // in assets/chart is never touched.
                if crate::chartgen::is_generated_chart_path(&src) {
                    let dst = dir.join(n);
                    if let Ok(text) = fs::read_to_string(&dst) {
                        let rewritten = crate::chartgen::relative_declarations(&text);
                        if rewritten != text { let _ = fs::write(&dst, rewritten); }
                    }
                }
            }
        }
    }
    format!("已导出 {} 首 / {} 个文件", dirs, copied)
}

/// Confirm the level prompt: generate the requested levels in place (never
/// deleting the existing ones), then refresh the list. When the prompt came
/// from the exporter, one job covers every ungenerated song it selected and
/// the export resumes once the job finishes.
fn confirm_chart_prompt(app: &mut App) -> Option<Screen> {
    let p = app.chart_prompt.clone()?;
    let diffs = crate::chartgen::parse_difficulties(&p.text);
    if diffs.is_empty() {
        // Keep the prompt and the typed text so the user can fix it in place.
        set_notice(app, "请输入至少一个等级".to_string());
        return None;
    }
    app.chart_prompt = None;
    app.edit = None;
    // An export asked for levels: generate them for every ungenerated
    // no-chart song it selected, then resume the export. Otherwise this is
    // the single song from the right-click / play prompt.
    let (songs, export_after) = if let Some(req) = p.export_after.clone() {
        let songs: Vec<SongEntry> = req.indices.iter()
            .filter_map(|&i| app.songs.get(i))
            .filter(|s| s.format.is_song() && crate::chartgen::charts_for(s).is_empty())
            .cloned()
            .collect();
        (songs, Some(req))
    } else {
        let Some(entry) = app.songs.get(p.row.song).cloned() else { return None };
        // Right-click on a generated chart rebuilds its virtual song entry;
        // right-click on a still-ungenerated virtual song uses it directly.
        let song = if entry.format.is_song() { Some(entry) }
                   else { crate::chartgen::generated_song_entry(&entry) };
        (song.into_iter().collect(), None)
    };
    // If the exporter's songs changed underneath us, just finish the copy.
    if let Some(req) = &export_after {
        if songs.is_empty() {
            spawn_export_songs(app, req.dest.clone(), req.indices.clone(), BgAfter::Notice);
            return None;
        }
    }
    if songs.is_empty() { return None }
    // Analyse each song once and write all its levels on worker threads;
    // pump_chart_job only mirrors `done` into the panel and, on completion,
    // queues the pending export and the library rescan as background jobs.
    let done = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&done);
    let bg_songs = songs.clone();
    let bg_diffs = diffs.clone();
    let bg_style = p.diff_style as usize;
    let bg_2p = p.with_2p;
    std::thread::spawn(move || {
        let mut analyses = Vec::with_capacity(bg_songs.len());
        let mut jobs: Vec<(usize, u32)> = Vec::new();
        for (i, s) in bg_songs.iter().enumerate() {
            analyses.push(crate::chartgen::analyze(&s.path));
            counter.fetch_add(1, Relaxed);
            for &d in &bg_diffs { jobs.push((i, d)); }
        }
        let _ = crate::songdb::parallel_jobs(jobs, |&(i, d)| {
            let r = crate::chartgen::generate(&bg_songs[i], d, &analyses[i], bg_style, bg_2p);
            counter.fetch_add(1, Relaxed);
            r
        });
    });
    app.chart_job = Some(ChartJob {
        songs, diffs, done, finishing: false, export_after,
        diff_style: p.diff_style, with_2p: p.with_2p,
    });
    None
}

/// Mirror the worker's completed-step counter into the panel every frame.
/// The modal update branch swallows input while it is running. On completion
/// this thread only queues the export and the library rescan: their results
/// are applied by `pump_bg` (including the list focus in `finish_chart_job`).
fn pump_chart_job(app: &mut App) {
    let Some(mut job) = app.chart_job.take() else { return };
    let (done, total) = job.progress();
    if done >= total && !job.finishing {
        // One frame showing a full bar before the panel disappears.
        job.finishing = true;
        app.chart_job = Some(job);
        return;
    }
    if done < total {
        app.chart_job = Some(job);
        return;
    }
    // Export indices address the pre-rescan list: the virtual song entries
    // are hidden once their charts exist, so the export job is queued BEFORE
    // the rescan job. Its text is picked up by the rescan's completion tail.
    if let Some(req) = job.export_after.clone() {
        spawn_export_songs(app, req.dest, req.indices, BgAfter::KeepText);
    }
    let charts: Vec<PathBuf> = job.songs.iter()
        .flat_map(|s| crate::chartgen::charts_for(s))
        .collect();
    let libs = app.libraries.clone();
    spawn_bg(app, "正在扫描曲库",
        BgAfter::Rescan(RescanTail::FocusCharts { charts }), move |_, _| {
            BgResult::Songs(collect_songs(&libs))
        });
    // Generation never starts playback: the set that was kept alive
    // while the prompt was open is dropped, and the list is left on
    // the new charts so the user picks a difficulty to play.
    reset_set(app);
}

/// Open the folder picker with the songs to export queued up.
fn open_export(app: &mut App, idx: Vec<usize>) -> Option<Screen> {
    if idx.is_empty() {
        set_notice(app, "没有可导出的歌曲".to_string());
        return None;
    }
    app.lib_ui.export = Some(idx);
    app.screen = Screen::Libraries;
    open_browse(&mut LibCtx {
        libs: &mut app.libraries, ui: &mut app.lib_ui, dirty: false,
    });
    None
}

/// Default song-import target: the first enabled library, or the bundled
/// songs folder. Replay files themselves always go to `replay/`.
fn default_import_target(app: &App) -> PathBuf {
    app.libraries.iter().find(|l| l.enabled)
        .map(|l| crate::library::resolve(&l.path))
        .unwrap_or_else(|| crate::library::exe_dir().join("assets").join("songs"))
}

/// Folder picker kind: 1 = replay files only, 2 = song folders only.
pub const IMPORT_REPLAY: u8 = 1;
pub const IMPORT_SONG: u8 = 2;

/// Expand zip transport packs before type classification. `unzip` rejects
/// nested zips, so one level is enough; a bad pack becomes a notice.
fn expand_zips(items: Vec<PathBuf>, warnings: &mut Vec<String>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in items {
        if p.extension().and_then(|x| x.to_str())
            .map_or(false, |e| e.eq_ignore_ascii_case("zip")) {
            match crate::replay_ui::unzip(&p) {
                Ok(d) => {
                    if let Ok(rd) = fs::read_dir(&d) {
                        for e in rd.flatten() { out.push(e.path()); }
                    }
                }
                Err(e) => warnings.push(e),
            }
        } else {
            out.push(p);
        }
    }
    out
}

/// Automatic classification for every import path. A picked or dropped
/// directory may be a PARENT of several song folders, a single song folder
/// that also holds replay exports, or any mix of those; walk its tree once
/// and collect `.omr` files and song folders independently. A folder under a
/// chart song's own tree is not a second song folder (BMS keysound folders
/// contain audio files too).
fn split_import(items: Vec<PathBuf>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    fn walk(dir: &Path, depth: usize, under_chart: bool,
            replays: &mut Vec<PathBuf>, songs: &mut Vec<PathBuf>) {
        if depth > 8 { return }
        let Ok(rd) = fs::read_dir(dir) else { return };
        let mut files = Vec::new();
        let mut subs = Vec::new();
        for e in rd.flatten() {
            if e.path().is_dir() { subs.push(e.path()) } else { files.push(e.path()) }
        }
        for p in &files {
            if p.extension().and_then(|x| x.to_str())
                .map_or(false, |e| e.eq_ignore_ascii_case(crate::replay_ui::EXT)) {
                replays.push(p.clone());
            }
        }
        let rest: Vec<PathBuf> = files.iter().filter(|p| !p.extension()
            .and_then(|x| x.to_str())
            .map_or(false, |e| e.eq_ignore_ascii_case(crate::replay_ui::EXT)))
            .cloned().collect();
        let kind = crate::replay_ui::folder_kind(&rest);
        let chart = !under_chart && kind == Some(crate::library::LibraryKind::Chart);
        if !under_chart && kind.is_some() { songs.push(dir.to_path_buf()); }
        for s in subs { walk(&s, depth + 1, under_chart || chart, replays, songs); }
    }
    let mut replays = Vec::new();
    let mut songs = Vec::new();
    for p in items {
        if p.is_dir() { walk(&p, 0, false, &mut replays, &mut songs); }
        else if p.extension().and_then(|x| x.to_str())
            .map_or(false, |e| e.eq_ignore_ascii_case(crate::replay_ui::EXT)) {
            replays.push(p);
        }
    }
    (replays, songs)
}

/// Resolved roots of enabled libraries of one kind. The picker shows at most
/// six per kind so two kinds still fit inside a 768-high window.
fn enabled_libs_of(libs: &[crate::library::Library], want: crate::library::LibraryKind) -> Vec<PathBuf> {
    libs.iter().filter(|l| l.enabled && l.kind == want)
        .take(6).map(|l| crate::library::resolve(&l.path)).collect()
}

fn kind_name(want: crate::library::LibraryKind) -> &'static str {
    if want == crate::library::LibraryKind::Song { "无谱面歌曲" } else { "谱面歌曲" }
}

/// Single entry for every import path. Song folders are grouped by their kind
/// (chart formats vs no-chart audio songs) and each group gets its OWN library
/// question. A kind with no enabled library of that kind is refused with a
/// notice and contributes nothing -- neither its folders nor the replay files
/// that would need its companion songs.
/// Single entry for import buttons and drag-and-drop. Unzipping, the 8-level
/// tree walk, `.omr` decoding and the chart fingerprint checks all used to
/// freeze the event loop before the picker appeared; they now run in one
/// worker and come back as an `ImportPrep` value.
fn request_import(app: &mut App, items: Vec<PathBuf>, kind: u8) {
    if items.is_empty() { return }
    let ctx = crate::replay_ui::ctx(app);
    let target = default_import_target(app);
    spawn_bg(app, "正在准备导入", BgAfter::Prep, move |done, total| {
        total.store(items.len(), Relaxed);
        BgResult::Prep(Box::new(classify_import(items, kind, &ctx, target, &done, &total)))
    });
}

/// Pure classification over Send snapshots; no `App` is touched here.
fn classify_import(items: Vec<PathBuf>, kind: u8, ctx: &crate::replay_ui::ImportCtx,
                   target: PathBuf, done: &Arc<AtomicUsize>,
                   total: &Arc<AtomicUsize>) -> ImportPrep {
    let mut warnings: Vec<String> = Vec::new();
    let expanded = expand_zips(items, &mut warnings);
    let (replays, songs) = split_import(expanded);
    let picked: Vec<PathBuf> = if kind == IMPORT_REPLAY { replays }
        else if kind == IMPORT_SONG { songs }
        else { let mut all = replays; all.extend(songs); all };
    // The walk above may expand one dropped parent into many song folders.
    total.store(picked.len(), Relaxed);

    let mut plain: Vec<PathBuf> = Vec::new();
    let mut by_kind: std::collections::HashMap<
        crate::library::LibraryKind, (Vec<PathBuf>, Vec<PathBuf>)> =
        std::collections::HashMap::new();

    let mut add_folder = |dir: PathBuf, files: Vec<PathBuf>,
                          replay: Option<PathBuf>| {
        let Some(want) = crate::replay_ui::folder_kind(&files) else {
            warnings.push(format!("无可识别的谱面或歌曲：{}", dir.display()));
            return;
        };
        let (folders, replays) = by_kind.entry(want).or_default();
        if !folders.contains(&dir) { folders.push(dir); }
        if let Some(r) = replay { if !replays.contains(&r) { replays.push(r); } }
    };

    for p in picked {
        done.fetch_add(1, Relaxed);
        if p.is_dir() {
            let files: Vec<PathBuf> = fs::read_dir(&p).ok().into_iter().flatten().flatten()
                .map(|e| e.path()).filter(|q| q.is_file()
                    && !q.extension().and_then(|x| x.to_str())
                        .map_or(false, |e| e.eq_ignore_ascii_case(crate::replay_ui::EXT)))
                .collect();
            add_folder(p, files, None);
        } else if p.extension().and_then(|x| x.to_str())
            .map_or(false, |e| e.eq_ignore_ascii_case(crate::replay_ui::EXT)) {
            let f = fs::read(&p).ok().and_then(|b| crate::replay::decode(&b).ok());
            let companion = f.as_ref().filter(|f| !crate::replay_ui::song_present(ctx, f))
                .and_then(|f| p.parent()
                    .and_then(|d| crate::replay_ui::beside_song_files(f, d))
                    .map(|files| (p.parent().unwrap().to_path_buf(), files)));
            match companion {
                Some((dir, files)) => add_folder(dir, files, Some(p)),
                None => plain.push(p),
            }
        }
    }

    // Without any enabled library the companion songs have nowhere to go at
    // all. This one notice covers both import buttons and drag-and-drop; a
    // later "missing <kind> library" notice must not stand in for it.
    if !by_kind.is_empty() && !ctx.libraries.iter().any(|l| l.enabled) {
        return ImportPrep {
            notice: Some("请先添加曲库，再导入歌曲".into()),
            warnings: Vec::new(), lib_pick: None, direct: None,
        };
    }
    let mut groups: Vec<LibPickGroup> = Vec::new();
    let mut all: Vec<PathBuf> = plain;
    // Stable order: chart formats first, then no-chart audio songs.
    for want in [crate::library::LibraryKind::Chart,
                 crate::library::LibraryKind::Song] {
        let Some((folders, replays)) = by_kind.remove(&want) else { continue };
        let options = enabled_libs_of(&ctx.libraries, want);
        if options.is_empty() {
            warnings.push(format!("缺少{}曲库，{} 首歌曲、{} 个回放未导入",
                kind_name(want), folders.len(), replays.len()));
            continue;
        }
        all.extend(replays.iter().cloned());
        all.extend(folders.iter().cloned());
        groups.push(LibPickGroup { want, folders, options, choice: None });
    }
    // The picker is modal; fold refusals into the completion notice instead
    // of showing a toast that the dialog would cover.
    let (warnings, notice) = if groups.is_empty() && !warnings.is_empty() {
        (Vec::new(), Some(warnings.join("；")))
    } else { (warnings, None) };
    // `all` and `groups` are moved into exactly one of the two branches. A
    // `bool::then(|| ...)` closure would move them unconditionally (even when
    // the bool is false), so the other branch could no longer borrow them.
    if !groups.is_empty() {
        ImportPrep {
            warnings, notice,
            lib_pick: Some(LibPick { items: all, groups }),
            direct: None,
        }
    } else {
        ImportPrep {
            warnings, notice, lib_pick: None,
            direct: if all.is_empty() { None } else { Some((all, target)) },
        }
    }
}

/// Start a worker-driven batch import; the progress panel mirrors `done/total`.
pub fn start_import(app: &mut App, items: Vec<PathBuf>, target: PathBuf, force: bool) {
    let total = items.len();
    if total == 0 { return }
    let ctx = crate::replay_ui::ctx(app);
    let done = Arc::new(AtomicUsize::new(0));
    let outcome = Arc::new(std::sync::Mutex::new(None));
    let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let d = done.clone();
    let o = outcome.clone();
    let f = finished.clone();
    std::thread::spawn(move || {
        let r = crate::replay_ui::import_batch(&ctx, &items, force, Some(&d));
        if let Ok(mut g) = o.lock() { *g = Some(r); }
        d.store(total, Relaxed);
        f.store(true, Relaxed);
    });
    app.import_job = Some(ImportJob { done, finished, total, target, outcome });
}

/// Mirror the worker's counter; on completion rescan and repopulate the list.
fn pump_import_job(app: &mut App) {
    // `finished` is set after the outcome and after the last file copy. The
    // progress counter alone can reach `total` one item early, which used to
    // rescan too soon: the imported song only appeared after a manual rescan.
    if !app.import_job.as_ref()
        .is_some_and(|j| j.finished.load(Relaxed)) { return }
    let Some(job) = app.import_job.take() else { return };
    let out = job.outcome.lock().ok().and_then(|mut x| x.take()).unwrap_or_default();
    if !out.duplicates.is_empty() {
        app.replay_ui.duplicate_names = out.duplicates.clone();
        app.replay_ui.duplicate_paths = out.duplicate_items.clone();
        // Worker already imported the rest, so only the skipped items await
        // the "continue" answer.
        app.replay_ui.duplicate_items = out.duplicate_items.clone();
        app.replay_ui.import_target_dir = job.target.clone();
    }
    let mut msg = if !out.errors.is_empty() {
        format!("导入完成：回放 {} / 歌曲 {}，{} 条错误",
            out.replays, out.songs, out.errors.len())
    } else {
        format!("导入完成：回放 {} / 歌曲 {}", out.replays, out.songs)
    };
    if out.duplicates.is_empty() {
        // The duplicate "continue" answer starts another worker that needs
        // these choices, so only clear them when the batch is really done.
        if !app.import_warnings.is_empty() {
            msg.push_str("；");
            msg.push_str(&app.import_warnings.join("；"));
            app.import_warnings.clear();
        }
        app.import_targets.clear();
    }
    let libs = app.libraries.clone();
    spawn_bg(app, "正在扫描曲库",
        BgAfter::Rescan(RescanTail::ImportDone { msg }), move |_, _| {
            BgResult::Songs(collect_songs(&libs))
        });
}

/// A path relative to an enabled library root, written into the chart
/// identity segment. Moving the library later does not rewrite the replay.
/// Nested libraries all match, so pick the outermost (shallowest) root: the
/// identity then no longer depends on the library list order, and disabling
/// an inner library leaves the outer one able to resolve the same relative
/// path.
fn identity_rel(libs: &[crate::library::Library], p: &Path) -> String {
    let mut best: Option<(usize, String)> = None;
    for l in libs.iter().filter(|l| l.enabled) {
        let root = crate::library::resolve(&l.path);
        if let Ok(r) = p.strip_prefix(&root) {
            let depth = root.components().count();
            if best.as_ref().map_or(true, |(d, _)| depth < *d) {
                best = Some((depth, r.to_string_lossy().replace('\\', "/")));
            }
        }
    }
    best.map(|(_, s)| s)
        .unwrap_or_else(|| p.file_name().unwrap_or_default().to_string_lossy().into_owned())
}

/// Build the replay file from a finished run; the result is a verification
/// copy only, never a source of playback state.
fn replay_from_play(p: &Play, player: &str, libs: &[crate::library::Library])
    -> Option<crate::replay::ReplayFile> {
    // A run that used segment practice has a truncated / looping chart time
    // axis, so its event stream is not a complete replay.
    if p.seg_used { return None }
    let rec = p.recorder.as_ref()?;
    if rec.events.is_empty() { return None }
    let r = p.to_result();
    // Only O2JAM has EX/NM/HD sections; every other format drops the bracket.
    let has_difficulty = r.format.index() == 0;
    let diff_label = crate::replay::difficulty_label(r.difficulty.index() as u8);
    let mut f = crate::replay::ReplayFile::default();
    f.created_unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64;
    f.duration_ms = p.chart.duration_ms;
    f.zone_count = rec.zone_count.max(1);
    f.player_name = crate::replay::trim_name(player, 32);
    f.display_name = crate::replay::default_display_name(
        &r.title,
        has_difficulty.then_some(diff_label),
        r.level as u32,
        p.lane_count as u32,
        crate::replay::judge_mode_label(r.judge_mode.index() as u8),
        crate::replay::judge_diff_label(r.judge_difficulty.index() as u8),
        r.score as u32,
        &f.player_name,
    );
    let mut env = crate::replay::ZoneEnv::default();
    env.lane_first = p.lane_first as u8;
    env.lane_count = p.lane_count as u8;
    env.judge_mode = r.judge_mode.index() as u8;
    env.judge_difficulty = r.judge_difficulty.index() as u8;
    env.difficulty = r.difficulty.index() as u8;
    env.level = r.level.min(255) as u8;
    env.format = r.format.index() as u8;
    env.offset_ms = p.offset_ms;
    env.music_gear = p.music_gear;
    env.scroll_speed = p.speeds[0];
    env.random_seed = p.random.seed;
    env.random_perm = p.random.perm;
    env.note_fx = p.note_fx;
    env.fx_lane_factor = p.fx_lane_factor[..LANE_COUNT].try_into().unwrap();
    env.survival = p.survival;
    env.start_life = p.start_life;
    env.seg_start = p.seg_start.unwrap_or(-1.0);
    env.seg_end = p.seg_end.unwrap_or(-1.0);
    env.sel_once = p.sel_once;
    env.result = crate::replay::ReplayResult {
        score: r.score as u32, max_combo: r.max_combo, miss: r.misses,
        accuracy_e4: (r.accuracy * 10000.0).round() as u32,
        counts: r.counts,
    };
    f.env = vec![env];
    // Zone 1's env shares every frozen option; only its absolute lane base
    // moves by one zone so ReplayState::lane and zone_for agree.
    if f.zone_count == 2 {
        let mut e2 = env;
        e2.lane_first = env.lane_first.saturating_add(LANE_COUNT as u8);
        e2.scroll_speed = p.speeds[1];
        e2.result = crate::replay::ReplayResult {
            score: p.scores[1].score as u32,
            max_combo: p.scores[1].max_combo,
            miss: p.scores[1].misses,
            accuracy_e4: (p.scores[1].final_accuracy() * 10000.0).round() as u32,
            counts: p.scores[1].counts,
        };
        f.env.push(e2);
    }
    f.chart.rel_path = identity_rel(libs, &p.song.path);
    if let Ok(md) = fs::metadata(&p.song.path) { f.chart.size = md.len() }
    f.chart.fingerprint = crate::replay_ui::partial_fingerprint(&p.song.path);
    f.auto_zones = (0..crate::replay::MAX_ZONES)
        .fold(0u8, |m, z| m | ((p.zone_auto[z] as u8) << z));
    // An Ensemble run is the only one where the two zones played different
    // charts (BMS 2P channel group). Keep it so a challenge can pick the
    // side's chart instead of silently reusing the 1P one.
    f.ensemble = u8::from(p.ensemble);
    // Only a player-vs-player / ensemble run has a second human name to show;
    // AUTO and Replay opponents never fill `player_name_2`.
    f.pvp = u8::from(matches!(p.double_mode,
        Some(DoubleMode::Versus) | Some(DoubleMode::Ensemble)));
    // player_name_2 is left empty here: the results-screen naming dialog
    // (or the stripped multi-song one) enters both names afterwards and
    // rewrites only the header fields.
    f.events = rec.events.clone();
    Some(f)
}

/// Open the folder picker for replay export (`lib_ui.replay_export`).
fn open_replay_export(app: &mut App) -> Option<Screen> {
    if app.replay_ui.selected.is_empty() {
        set_notice(app, "请先选择要导出的回放".into());
        return None;
    }
    app.lib_ui.replay_export = true;
    app.screen = Screen::Libraries;
    open_browse(&mut LibCtx { libs: &mut app.libraries, ui: &mut app.lib_ui, dirty: false });
    None
}

/// Open the folder picker for replay / song import. Each button imports
/// ONLY its own type; drag-and-drop uses `split_import` to decide both.
fn open_import_picker(app: &mut App, kind: u8) -> Option<Screen> {
    app.lib_ui.import_kind = kind;
    app.replay_ui.import_new_lib = false;
    app.screen = Screen::Libraries;
    open_browse(&mut LibCtx { libs: &mut app.libraries, ui: &mut app.lib_ui, dirty: false });
    None
}

/// Folder picker confirmed: dispatch to replay export / replay import /
/// song import, each with only its own file types.
fn confirm_replay_import(app: &mut App) -> Option<Screen> {
    let dir = app.lib_ui.browse.as_ref().map(|b| b.dir.clone());
    app.lib_ui.browse = None;
    let kind = app.lib_ui.import_kind;
    let was_export = app.lib_ui.replay_export;
    app.lib_ui.import_kind = 0;
    app.lib_ui.replay_export = false;
    if let Some(d) = dir {
        if was_export {
            let rows: Vec<&crate::replay_ui::ReplayRow> = app.replay_ui.selected.iter()
                .filter_map(|&i| app.replay_ui.rows.get(i)).collect();
            let songs = app.songs.clone();
            let owned: Vec<crate::replay_ui::ReplayRow> =
                rows.iter().map(|r| (*r).clone()).collect();
            let with = app.replay_ui.export_with_resources;
            spawn_bg(app, "正在导出回放", BgAfter::Notice, move |_, _| {
                let refs: Vec<&crate::replay_ui::ReplayRow> = owned.iter().collect();
                BgResult::Text(match crate::replay_ui::export_replays(
                    &songs, &refs, &d, with) {
                    Ok(n) => format!("已导出 {n} 个回放"),
                    Err(e) => e,
                })
            });
        } else if kind != 0 {
            if kind == IMPORT_SONG && app.replay_ui.import_new_lib {
                if crate::replay_ui::ensure_library(app, &d,
                                                    crate::library::LibraryKind::Song) {
                    let _ = save_libraries(&app.libraries);
                }
            }
            let items = fs::read_dir(&d).ok().into_iter()
                .flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
            // Same entry as drag-and-drop: song folders need a destination
            // library of their own kind. Passing the picked folder as the
            // target would copy each song folder back into its own parent.
            request_import(app, items, kind);
        }
    }
    if kind == IMPORT_SONG { Some(Screen::Libraries) } else { Some(Screen::Replays) }
}

/// Resolve a recorded chart identity to a playable row.
fn replay_row(app: &App, f: &crate::replay::ReplayFile) -> Option<Row> {
    let rel = std::path::Path::new(&f.chart.rel_path);
    let idx = app.songs.iter().position(|s| s.path.ends_with(rel))?;
    let diff = crate::ojn::Difficulty::ALL
        .get(f.env[0].difficulty as usize).copied()
        .unwrap_or(crate::ojn::Difficulty::Easy);
    Some(Row { song: idx, difficulty: diff })
}

/// Start selected replays as a real set: 联播 and 上一首/下一首 go through
/// the same `set_list` / `start_at` paths as a multi-select PLAY set.
fn start_replay(app: &mut App) -> Option<Screen> {
    let indices: Vec<usize> = app.replay_ui.selected.iter().copied()
        .filter(|&i| i < app.replay_ui.rows.len()).collect();
    if indices.is_empty() {
        set_notice(app, "请先选择要播放的回放".into());
        return None;
    }
    let mut list: Vec<(Row, bool)> = Vec::new();
    let mut set: Vec<Option<crate::replay::ReplayFile>> = Vec::new();
    let mut skipped = 0usize;
    for i in indices {
        let row = app.replay_ui.rows[i].clone();
        let target = (!row.missing).then(|| replay_row(app, &row.file)).flatten();
        if let Some(t) = target {
            list.push((t, false));
            set.push(Some(row.file));
        } else {
            skipped += 1;
        }
    }
    if list.is_empty() {
        set_notice(app, "找不到该回放对应的谱面，请先导入歌曲".into());
        return None;
    }
    if skipped > 0 { set_notice(app, format!("已跳过 {skipped} 份谱面缺失的回放")); }
    // Replay viewing is not a double run: start_song reads `double` to decide
    // zone_count, so a leftover setup from the last match would build an empty
    // opponent zone (phantom misses) and split the multi-song results table.
    app.double = None;
    app.set_list = list;
    app.set_total = app.set_list.len();
    app.set_index = 1;
    app.set_results.clear();
    app.set_results_2p.clear();
    app.double_result = None;
    app.results_scroll = 0;
    app.pending_replays.clear();   // replay viewing must not record replays
    app.replay_set = set;
    app.replay_viewing = true;
    app.set_life = replay_at(app, 1).map_or(1000, |f| f.env[0].start_life);
    app.set_entry_life = app.set_life;
    start_at(app, 1)
}


/// Mouse actions on the whole app. Returns a screen switch when one is needed.
/// Visible replay rows in this frame: draw_replays emits exactly one
/// `ReplayToggleRow` hit per drawn row, so wheel / ▲▼ / track conversion all
/// share the renderer's `max_rows` without duplicating the viewport math.
fn replay_visible_rows(hits: &[Hit]) -> usize {
    hits.iter().filter(|h| matches!(h.action, Action::ReplayToggleRow(_))).count()
}

/// Largest start row that still fills the list; every scroll source clamps here.
fn replay_max_scroll(app: &App, hits: &[Hit]) -> usize {
    app.replay_ui.rows.len().saturating_sub(replay_visible_rows(hits))
}

/// Leave the results screen to Select with the whole set state cleared.
fn leave_results(app: &mut App) {
    app.replay_set.clear();
    app.replay_viewing = false;
    app.pending_replays.clear();
    app.audio.clear_bank();
    app.set_list.clear();
    app.set_index = 0;
    app.set_total = 0;
    app.set_results.clear();
    app.set_results_2p.clear();
    app.double_result = None;
    app.results_scroll = 0;
}

fn apply_action(app: &mut App, a: Action, hits: &[Hit]) -> Option<Screen> {
    // 「触发选择或取消选择即视为已选信息变化」：动作发生时清掉正在显示的
    // 警告，让它立刻恢复已选歌曲信息。事件驱动，不产生每帧成本。
    if matches!(
        a,
        Action::ToggleRow(..)
            | Action::SetSongDifficulty(..)
            | Action::ToggleMultiSelect
            | Action::ToggleSelectAll
            | Action::ClearSelection
            | Action::BulkDifficulty(..)
    ) {
        app.notice = None;
    }
    match a {
        Action::Noop => None,
        Action::OpenReplays => {
            spawn_replay_scan(app, ReplaysTail::None);
            app.replay_ui.selected.clear();
            app.replay_ui.scroll = 0;
            Some(Screen::Replays)
        }
        Action::CloseReplays => {
            // A notice raised here (missing chart, import result) belongs to
            // the replay page; the select page must not show it a moment later.
            app.notice = None;
            Some(Screen::Select)
        }
        Action::ReplayToggleRow(i) => {
            if i < app.replay_ui.rows.len() && !app.replay_ui.selected.insert(i) {
                app.replay_ui.selected.remove(&i);
            }
            None
        }
        Action::ReplaySelectAll => {
            let n = app.replay_ui.rows.len();
            if app.replay_ui.selected.len() == n { app.replay_ui.selected.clear() }
            else { app.replay_ui.selected = (0..n).collect() }
            None
        }
        Action::ReplayPlay => start_replay(app),
        Action::ReplayExport => open_replay_export(app),
        Action::ReplayExportResources => {
            app.replay_ui.export_with_resources = !app.replay_ui.export_with_resources;
            None
        }
        Action::ReplayDelete => { app.replay_ui.confirm_delete = true; None }
        Action::ReplayDeleteConfirm => {
            let paths: Vec<PathBuf> = app.replay_ui.selected.iter()
                .filter_map(|&i| app.replay_ui.rows.get(i).map(|r| r.path.clone())).collect();
            crate::replay_ui::delete(&paths);
            app.replay_ui.selected.clear();
            app.replay_ui.confirm_delete = false;
            spawn_replay_scan(app, ReplaysTail::None);
            None
        }
        Action::ReplayDeleteCancel => { app.replay_ui.confirm_delete = false; None }
        Action::ReplayImport => open_import_picker(app, IMPORT_REPLAY),
        Action::ImportSongs => open_import_picker(app, IMPORT_SONG),
        Action::ReplayImportNewLib => {
            app.replay_ui.import_new_lib = !app.replay_ui.import_new_lib;
            None
        }
        Action::ReplayImportConfirm => confirm_replay_import(app),
        Action::LibPick(g, i) => {
            if let Some(pick) = app.lib_pick.as_mut() {
                if let Some(group) = pick.groups.get_mut(g as usize) {
                    if (i as usize) < group.options.len() { group.choice = Some(i as usize); }
                }
            }
            None
        }
        Action::LibPickConfirm => {
            // Check before taking: a confirm arriving with a group still
            // unchosen must leave the picker open, not silently drop it.
            if app.lib_pick.as_ref()
                .is_none_or(|p| p.groups.iter().any(|g| g.choice.is_none())) { return None }
            let Some(pick) = app.lib_pick.take() else { return None };
            let mut targets = HashMap::new();
            for g in &pick.groups {
                let root = g.options[g.choice.unwrap()].clone();
                for f in &g.folders { targets.insert(f.clone(), root.clone()); }
            }
            app.import_targets = targets;
            let target = default_import_target(app);
            start_import(app, pick.items, target, false);
            None
        }
        Action::LibPickCancel => {
            app.lib_pick = None;
            app.import_targets.clear();
            app.import_warnings.clear();
            None
        }
        Action::ReplayName => {
            let i = app.replay_ui.selected.iter().copied().next().unwrap_or(0);
            if let Some(r) = app.replay_ui.rows.get(i) {
                app.replay_ui.rename = Some((i, r.display_name.clone(), r.player_name.clone()));
                app.replay_ui.rename_player2 = r.file.player_name_2.clone();
                // Renaming in the manager must not change the player name.
                app.replay_ui.rename_player = false;
                app.replay_ui.rename_two = false;
                open_edit(app, EditField::ReplayName);
            }
            None
        }
        Action::ReplayNameConfirm => {
            // Results-screen naming returns to Select after the save; the
            // manager's rename stays on the manager page.
            let from_results = matches!(&app.screen, Screen::Results);
            let can_edit_player = app.replay_ui.rename_player;
            // A click on 保存 does not go through the Enter-key commit path.
            if let Some((field, text)) = app.edit.take() {
                if let Some((_, d, p)) = &mut app.replay_ui.rename {
                    if field == EditField::ReplayName {
                        *d = crate::replay::trim_name(&text, crate::replay::MAX_DISPLAY_NAME);
                    } else if field == EditField::ReplayPlayer && can_edit_player {
                        *p = crate::replay::trim_name(&text, crate::replay::MAX_PLAYER_NAME);
                    }
                }
                // A click on 保存 does not go through commit_edit: without
                // this, typing in the 2P box and pressing 保存 loses the 2P
                // name (the stripped multi-song dialog starts it empty).
                if field == EditField::ReplayPlayer2 && can_edit_player {
                    app.replay_ui.rename_player2 =
                        crate::replay::trim_name(&text, crate::replay::MAX_PLAYER_NAME);
                }
            }
            if let Some((i, d, p)) = app.replay_ui.rename.take() {
                if app.replay_ui.rename_names_only {
                    // The whole batch was saved under default display names;
                    // only the two player names are rewritten here.
                    let p2 = app.replay_ui.rename_player2.clone();
                    let batch: Vec<(PathBuf, String)> = app.replay_ui.selected.iter()
                        .filter_map(|&i| app.replay_ui.rows.get(i)
                            .map(|r| (r.path.clone(), r.file.display_name.clone())))
                        .collect();
                    for (path, d) in batch {
                        let _ = crate::replay_ui::rename(&path, &d, &p, &p2);
                    }
                    app.config.player_name = p;
                    save_cfg(app);
                    spawn_replay_scan(app, ReplaysTail::None);
                    app.replay_ui.rename_names_only = false;
                    app.edit = None;
                    if from_results { leave_results(app); return Some(Screen::Select) }
                    return None;
                }
                if let Some(r) = app.replay_ui.rows.get(i) {
                    // Manager rename touches ONLY the display name: pass the
                    // file's own 1P / 2P names back unchanged, rather than the
                    // dialog's edit buffers (which could hold stale text).
                    let (p1, p2) = if can_edit_player {
                        (p.clone(), app.replay_ui.rename_player2.clone())
                    } else {
                        (r.file.player_name.clone(), r.file.player_name_2.clone())
                    };
                    match crate::replay_ui::rename(&r.path, &d, &p1, &p2) {
                        Ok(()) => set_notice(app, "回放名称已保存".into()),
                        Err(e) => set_notice(app, e),
                    }
                }
                if can_edit_player {
                    app.config.player_name = p;
                    save_cfg(app);
                }
                spawn_replay_scan(app, ReplaysTail::None);
            }
            app.replay_ui.rename_names_only = false;
            app.edit = None;
            if from_results {
                leave_results(app);
                Some(Screen::Select)
            } else {
                None
            }
        }
        Action::ReplayNameCancel => {
            app.replay_ui.rename = None;
            app.replay_ui.rename_names_only = false;
            app.edit = None;
            None
        }
        Action::SaveReplay => {
            // The only write path: recorded files are kept in memory until
            // this button is pressed. Single-song runs open the full naming
            // dialog; multi-song sets keep default display names, with a
            // stripped 1P/2P-name dialog only when a two-zone run was saved.
            // There is no jump to the replay manager, and leaving results
            // without pressing it discards them silently.
            let mut paths: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
            let mut failed = Vec::new();
            let mut err_text = String::new();
            for f in std::mem::take(&mut app.pending_replays) {
                match crate::replay_ui::save(&f) {
                    Ok(path) => { paths.insert(path); }
                    Err(e) => { err_text = e; failed.push(f); }
                }
            }
            // Keep failures available for another press; successes are gone.
            app.pending_replays = failed;
            if !err_text.is_empty() {
                set_notice(app, format!("回放保存失败: {err_text}"));
            }
            spawn_replay_scan(app, ReplaysTail::SaveReplay {
                saved: paths, err: err_text, set_total: app.set_total,
            });
            None
        }
        Action::ImportDuplicatesContinue => {
            let items = std::mem::take(&mut app.replay_ui.duplicate_items);
            let target = app.replay_ui.import_target_dir.clone();
            app.replay_ui.duplicate_names.clear();
            start_import(app, items, target, true);
            None
        }
        Action::ImportDuplicatesCancel => {
            // The worker already imported every non-duplicate item; only the
            // skipped folders await this answer, so do not import them again.
            let skipped = app.replay_ui.duplicate_paths.len();
            app.replay_ui.duplicate_names.clear();
            app.replay_ui.duplicate_paths.clear();
            app.replay_ui.duplicate_items.clear();
            app.replay_ui.import_target_dir = PathBuf::new();
            app.import_targets.clear();
            app.import_warnings.clear();
            set_notice(app, format!("已跳过 {skipped} 首重复歌曲"));
            None
        }
        Action::FocusPlayerName => { open_edit(app, EditField::PlayerName); None }
        Action::FocusReplayName => { open_edit(app, EditField::ReplayName); None }
        Action::FocusReplayPlayer => { open_edit(app, EditField::ReplayPlayer); None }
        Action::FocusReplayPlayer2 => { open_edit(app, EditField::ReplayPlayer2); None }
        Action::DoublePick(i) => {
            if let Some(pr) = &mut app.double_prompt {
                pr.pick_open = (pr.pick_open != Some(i)).then_some(i);
            }
            None
        }
        Action::DoublePickSelect(i, k) => {
            if let Some(pr) = &mut app.double_prompt {
                let row = pr.candidates.get(i as usize)
                    .and_then(|c| c.get(k as usize)).copied();
                if let Some(r) = row {
                    if let Some(p) = pr.picks.get_mut(i as usize) { *p = Some(r); }
                }
                pr.pick_open = None;
            }
            None
        }
        Action::DoubleChallengeSide(z) => {
            if let Some(pr) = &mut app.double_prompt { pr.challenge_side = z.min(1); }
            None
        }
        Action::DoublePickPage(dir) => {
            if let Some(pr) = &mut app.double_prompt {
                let pages = pr.songs.len().div_ceil(5).max(1);
                pr.pick_page = if dir == 0 { pr.pick_page.saturating_sub(1) }
                    else { (pr.pick_page + 1).min(pages as u8 - 1) };
                pr.pick_open = None;
            }
            None
        }
        Action::ChartGenStyle(d) => {
            if let Some(pr) = &mut app.chart_prompt { pr.diff_style = d.min(2); }
            None
        }
        Action::ChartGenToggle2P => {
            if let Some(pr) = &mut app.chart_prompt { pr.with_2p = !pr.with_2p; }
            None
        }
        Action::OpenDouble => open_double_prompt(app, None),
        Action::ReplayChallenge => {
            // 把选中回放按歌曲顺序去重，预填成联播式挑战集。
            let sel = app.replay_ui.selected.clone();
            if sel.is_empty() {
                set_notice(app, "请先选择回放".into());
                return None;
            }
            let rows = app.replay_ui.rows.clone();
            let mut songs: Vec<Row> = Vec::new();
            let mut picks: Vec<Option<usize>> = Vec::new();
            // HashSet iteration order would reshuffle the challenge set on
            // every press; the manager's row order is the visible order.
            let mut order: Vec<usize> = sel.iter().copied().collect();
            order.sort_unstable();
            for idx in order {
                let Some(r) = rows.get(idx) else { continue };
                if r.missing {
                    set_notice(app, "谱面缺失，无法挑战".into());
                    return None;
                }
                let Some(row) = replay_row(app, &r.file) else { continue };
                if songs.iter().any(|x| *x == row) { continue }
                songs.push(row);
                picks.push(Some(idx));
            }
            if songs.is_empty() {
                set_notice(app, "所选回放没有可用谱面".into());
                return None;
            }
            // Manager row indices are re-resolved against a fresh replay
            // scan on the worker, then the role window opens on Select.
            let _ = open_double_prompt(app,
                Some((songs, picks, [ZoneRole::Player, ZoneRole::Replay])));
            Some(Screen::Select)
        }
        Action::DoubleRole(z, r) => {
            let z = (z as usize).min(1);
            let role = match r { 1 => ZoneRole::Auto, 2 => ZoneRole::Replay, _ => ZoneRole::Player };
            if let Some(pr) = app.double_prompt.as_mut() {
                if pr.ensemble && role != ZoneRole::Player { return None }
                if role == ZoneRole::Replay && !replays_available(pr) {
                    set_notice(app, "所选歌曲并非全都有回放".into());
                    return None;
                }
                // Auto / Replay 合计至多占一侧，另一侧必须是玩家。
                if role != ZoneRole::Player { pr.roles[1 - z] = ZoneRole::Player; }
                pr.roles[z] = role;
                // The dropdown outlives the role block in draw_double_prompt;
                // leaving it open after the Replay side disappears would draw
                // a floating list over an unrelated modal.
                if !pr.roles.contains(&ZoneRole::Replay) {
                    pr.pick_open = None;
                    pr.pick_page = 0;
                }
                pr.device_step = double_device_step(pr.roles);
            }
            None
        }
        Action::DoubleEnsemble => {
            if let Some(pr) = app.double_prompt.as_mut() {
                let all = pr.songs.iter().all(|r| app.songs.get(r.song)
                    .map(song_has_2p).unwrap_or(false));
                if !all || pr.roles != [ZoneRole::Player, ZoneRole::Player] {
                    set_notice(app, "合奏需要所选歌曲均含 2P 轨道且两区都是玩家".into());
                    return None;
                }
                pr.ensemble = !pr.ensemble;
            }
            None
        }
        Action::DoubleRescanDevices => {
            if let Some(pr) = app.double_prompt.as_mut() {
                pr.device_step = double_device_step(pr.roles);
            }
            None
        }
        Action::DoubleStart => confirm_double_prompt(app),
        Action::DoubleCancel => { app.double_prompt = None; None }
        Action::ChartGenConfirm => confirm_chart_prompt(app),
        Action::ChartGenCancel => {
            // Also drops a pending `export_after`: cancelling the level
            // prompt means the export does not proceed.
            app.chart_prompt = None;
            app.edit = None;
            None
        }
        Action::ContextGenerateCharts => {
            let song = app.context.map(|m| m.song);
            app.context = None;
            if let Some(i) = song.filter(|&i| app.songs.get(i).is_some_and(|s| {
                s.format.is_song() || crate::chartgen::is_generated_chart(s)
            })) {
                app.chart_prompt = Some(ChartPrompt {
                    row: Row { song: i, difficulty: app.select.difficulty },
                    text: String::new(), export_after: None,
                    diff_style: 1, with_2p: false,
                });
                app.edit = Some((EditField::ChartDiff, String::new()));
            }
            None
        }
        Action::ContextExport => {
            let idx = app.context.map(|m| m.song)
                .map(|s| vec![s])
                .unwrap_or_else(|| {
                    app.selected.iter().map(|r| r.song).collect::<Vec<usize>>()
                });
            app.context = None;
            open_export(app, idx)
        }
        Action::ContextExportSelected => {
            let idx: Vec<usize> = app.selected.iter().map(|r| r.song).collect();
            app.context = None;
            open_export(app, idx)
        }
        Action::ExportCancel => {
            let kind = app.lib_ui.import_kind;
            let was_export = app.lib_ui.replay_export;
            app.lib_ui.export = None;
            app.lib_ui.browse = None;
            app.lib_ui.replay_export = false;
            app.lib_ui.import_kind = 0;
            app.screen = Screen::Select;
            if was_export || kind == IMPORT_REPLAY { return Some(Screen::Replays); }
            if kind == IMPORT_SONG { return Some(Screen::Libraries); }
            None
        }
        Action::ExportConfirm => {
            let dest = app.lib_ui.browse.as_ref().map(|b| b.dir.clone());
            let idx = app.lib_ui.export.take().unwrap_or_default();
            app.lib_ui.browse = None;
            app.screen = Screen::Select;
            if let Some(d) = dest {
                // An ungenerated no-chart song needs levels before its charts
                // can be copied. Ask for them instead of silently writing lv1;
                // the chosen levels generate in the background; completion
                // queues the pending export before the library rescan.
                let needs = idx.iter().any(|&i| app.songs.get(i).is_some_and(|s| {
                    s.format.is_song() && crate::chartgen::charts_for(s).is_empty()
                }));
                if needs {
                    app.chart_prompt = Some(ChartPrompt {
                        row: Row { song: idx[0], difficulty: app.select.difficulty },
                        text: String::new(),
                        export_after: Some(ExportAfter { dest: d, indices: idx }),
                        diff_style: 1, with_2p: false,
                    });
                    app.edit = Some((EditField::ChartDiff, String::new()));
                } else {
                    spawn_export_songs(app, d, idx, BgAfter::Notice);
                }
            }
            None
        }
        Action::ViewCover(s) => {
            // 列表缓存里小/中档是 80x80 缩略图，大图必须单独读 cover 段；
            // 只在点击那一刻解一次，之后由 cover_big 持有。
            let img = app.songs.get(s)
                .and_then(|s| load_song_cover(s, false))
                .unwrap_or_else(default_cover);
            app.cover_big = Some((s, img));
            None
        }
        Action::CloseCover => {
            app.cover_big = None;
            None
        }
        Action::ToggleRow(s, d) => {
            let row = row_from(s, d);
            let v = display_repr(app);
            if let Some(pos) = v.iter().position(|&r| r == row) {
                app.select.cursor = pos;
            }
            if app.multi_select {
                if !app.selected.remove(&row) {
                    app.selected.insert(row);
                }
            } else {
                app.selected.clear();
                app.selected.insert(row);
            }
            None
        }
        Action::ToggleGroup(g) => {
            // 0x8000 以上是文件夹排序的第二层（歌曲）组；以下是文件夹
            // 层，或歌曲名排序的单层组。一次只展开同层的一组。
            let song_layer = g & SONG_GROUP_ID_BIT != 0;
            let folder_layer = app.sort == SortKey::Folder && !song_layer;
            if folder_layer {
                if app.expanded_folder == Some(g) {
                    app.expanded_folder = None;
                    app.expanded_group = None;
                } else {
                    let (rows, pinned_len) = list_rows(app);
                    let (collapsed, _) = build_groups(app, &rows, pinned_len, None, None);
                    if let Some(pos) = collapsed.iter()
                        .position(|d| matches!(d, DisplayRow::Group(v) if v.id == g && v.is_folder)) {
                        app.select.scroll = pos;
                    }
                    app.expanded_folder = Some(g);
                    app.expanded_group = None;
                }
            } else if app.expanded_group == Some(g) {
                app.expanded_group = None;
            } else {
                // 歌曲层组行在当前显示里（文件夹已展开），直接定位它；
                // 单层排序则按全收起态定位，与旧行为一致。
                let disp = display_rows(app);
                if let Some(pos) = disp.iter()
                    .position(|d| matches!(d, DisplayRow::Group(v) if v.id == g)) {
                    app.select.scroll = pos;
                } else if !song_layer {
                    let (rows, pinned_len) = list_rows(app);
                    let (collapsed, _) = build_groups(app, &rows, pinned_len, None, None);
                    if let Some(pos) = collapsed.iter()
                        .position(|d| matches!(d, DisplayRow::Group(v) if v.id == g)) {
                        app.select.scroll = pos;
                    }
                }
                app.expanded_group = Some(g);
            }
            None
        }
        Action::PlayRow(s, d) => { app.double = None; start_playback(app, vec![row_from(s, d)], false) },
        Action::SetSongDifficulty(s, d) => {
            if s < app.song_difficulty.len() {
                let want = Difficulty::ALL[(d as usize).min(2)];
                app.song_difficulty[s] = want;
                // visible() 在非等级排序下会按新的 song_difficulty 产生新行；
                // 已选集合里旧难度的 Row 必须跟着改，否则会被 list_rows 当成
                // 「已选但被筛选排除」追加到列表末尾，多选时尤其明显。
                let got = pick_difficulty(&app.songs[s], want).unwrap_or(Difficulty::Hard);
                let old: Vec<Row> = app
                    .selected
                    .iter()
                    .copied()
                    .filter(|r| r.song == s)
                    .collect();
                if !old.is_empty() {
                    for r in old {
                        app.selected.remove(&r);
                    }
                    app.selected.insert(Row { song: s, difficulty: got });
                }
                // 只把滚动/光标钳到新列表范围内；不跳到首个已选歌曲，
                // 否则改一首歌的难度会把当前查看的列表位置整个拽走。
                sync_selection(app);
            }
            None
        }
        Action::SortBy(i) => {
            let key = SortKey::from_index(i);
            if app.sort == key {
                app.sort_desc = !app.sort_desc;
            } else {
                app.sort = key;
                app.sort_desc = key.default_desc();
            }
            scroll_to_selection(app, true);
            // 新排序的分组完全不同，锚点栏回到第一个锚点。
            app.select.jump_scroll = 0;
            app.select.jump_open = None;
            None
        }
        Action::CycleCoverSize => {
            app.cover_size = app.cover_size.next();
            app.config.cover_size = app.cover_size.index();
            save_cfg(app);
            None
        }
        Action::ToggleMultiSelect => {
            app.multi_select = !app.multi_select;
            if !app.multi_select {
                clear_selection(app);
            }
            None
        }
        Action::ToggleSelectAll => {
            app.selected = visible(app).into_iter().collect();
            None
        }
        Action::ClearSelection => {
            clear_selection(app);
            None
        }
        Action::BulkDifficulty(d) => {
            let want = Difficulty::ALL[(d as usize).min(2)];
            let songs: Vec<usize> = app.selected.iter().map(|r| r.song).collect();
            let mut next = HashSet::new();
            for s in songs {
                if s >= app.song_difficulty.len() {
                    continue;
                }
                app.song_difficulty[s] = want;
                // 该曲若没有这一段，pick_difficulty 落到实际存在的段。
                if let Some(got) = pick_difficulty(&app.songs[s], want) {
                    next.insert(Row { song: s, difficulty: got });
                }
            }
            app.selected = next;
            scroll_to_selection(app, false);
            None
        }
        Action::QuickJump(g) => {
            let v = display_repr(app);
            let groups = jump_groups(app, &v);
            if let Some(g) = groups.get(g as usize) {
                app.select.scroll = g.pos;
            }
            None
        }
        Action::JumpSection(s) => {
            // 一次只展开一个分类；再点已展开的分类就收起。
            if app.select.jump_open == Some(s) {
                app.select.jump_open = None;
            } else if (s as usize) < JUMP_SECTIONS.len() {
                app.select.jump_open = Some(s);
            }
            app.select.jump_scroll = 0;
            None
        }
        // 轨道分段只用于给出命中矩形；实际位置在 update() 里按同帧指针
        // 在轨道 y 范围内的比例算，这样点击与按住拖动都只滚动列表，
        // 不改动选择。
        Action::ScrollBar(_) => None,
        Action::ScrollTop => {
            if matches!(&app.screen, Screen::Replays) {
                app.replay_ui.scroll = 0;
            } else {
                app.select.scroll = 0;
            }
            None
        }
        Action::ScrollBottom => {
            if matches!(&app.screen, Screen::Replays) {
                app.replay_ui.scroll = replay_max_scroll(app, hits);
            } else {
                let v = display_repr(app);
                app.select.scroll = v.len().saturating_sub(1);
            }
            None
        }
        Action::ToggleOrder => {
            app.random_order = !app.random_order;
            None
        }
        Action::ToggleSurvival => {
            app.survival = !app.survival;
            None
        }
        Action::ToggleRandomChart => {
            app.random_chart = !app.random_chart;
            None
        }
        Action::ToggleFormat(i) => {
            // 置灰的格式不注册命中矩形，这里再挡一次越界索引。
            let i = i as usize;
            if i < crate::songdb::FORMAT_IMPLEMENTED {
                app.filter.formats[i] = !app.filter.formats[i];
                scroll_to_selection(app, true);
            }
            None
        }
        Action::KeyCountSet(n) => {
            // 互斥单选，只影响下一首开播时的可见轨道与自动演奏轨道。
            if matches!(n, 3 | 5 | 7) {
                app.key_count = n;
            }
            None
        }
        Action::CycleNoteFx => {
            app.note_fx = (app.note_fx + 1) % 3;
            None
        }
        Action::TogglePause => {
            if let Screen::Playing(p) = &mut app.screen {
                p.paused = !p.paused;
            }
            None
        }
        Action::TogglePlayFavorite => {
            let path = match &app.screen {
                Screen::Playing(p) => Some(p.song.path.clone()),
                _ => None,
            };
            if let Some(path) = path {
                toggle_favorite_path(app, &path);
            }
            None
        }
        Action::PlaySelected => { app.double = None; start_playback(app, playback_targets(app), false) },
        Action::AutoSelected => { app.double = None; start_playback(app, playback_targets(app), true) },
        Action::ToggleDifficulty(i) => {
            let i = (i as usize).min(2);
            app.filter.difficulties[i] = !app.filter.difficulties[i];
            scroll_to_selection(app, true);
            None
        }
        Action::FocusLevelMin => {
            open_edit(app, EditField::LevelMin);
            None
        }
        Action::FocusLevelMax => {
            open_edit(app, EditField::LevelMax);
            None
        }
        Action::ToggleGenre(i) => {
            let i = (i as usize).min(app.filter.genres.len().saturating_sub(1));
            app.filter.genres[i] = !app.filter.genres[i];
            scroll_to_selection(app, true);
            None
        }
        Action::Search => {
            // 搜索词本来就是边打边筛的；按钮负责收起输入框（占位符恢复）
            // 并定位列表：有已选歌曲就滚到它，未选择则回到顶部看结果。
            commit_edit(app);
            app.context = None;
            scroll_to_selection(app, true);
            None
        }
        Action::FocusSearch => {
            // 点搜索框接着已有搜索词编辑，不清空：搜索后输入仍保留。
            // 占位符只在聚焦时隐藏，空且失焦 / 重置时才恢复「搜索歌曲」。
            open_edit(app, EditField::Search);
            None
        }
        Action::ClearFilters => {
            app.filter.clear();
            app.edit = None;
            scroll_to_selection(app, true);
            None
        }
        Action::CloseContext => {
            app.context = None;
            None
        }
        Action::ContextFavorite => {
            if let Some(m) = app.context {
                if m.song < app.songs.len() {
                    let path = app.songs[m.song].path.clone();
                    if !app.favorites.remove(&path) {
                        app.favorites.insert(path);
                    }
                    if let Err(e) = save_favorites(&app.favorites) {
                        set_notice(app, format!("收藏列表保存失败：{e}"));
                    }
                }
            }
            app.context = None;
            None
        }
        Action::ContextDelete => {
            if let Some(m) = app.context.as_mut() {
                m.confirm_delete = true;
            }
            None
        }
        Action::ContextOpenLocation => {
            // A generated chart sits in assets/chart; "the song's location"
            // is its source audio, declared by `#WAV01`.
            let path = app.context.and_then(|m| app.songs.get(m.song)).and_then(|s| {
                if crate::chartgen::is_generated_chart(s) {
                    crate::chartgen::generated_audio_path(&s.path).or_else(|| Some(s.path.clone()))
                } else {
                    Some(s.path.clone())
                }
            });
            if let Some(path) = path {
                if let Err(e) = open_file_location(&path) {
                    set_notice(app, format!("无法打开文件所在位置：{e}"));
                }
            }
            app.context = None;
            None
        }
        Action::ContextDeleteConfirm => {
            let song = app.context.map(|m| m.song);
            if let Some(s) = song {
                delete_song_files(app, s);
            }
            None
        }
        Action::ContextFavoriteSelected => {
            // 混合/全未收藏时补齐未收藏的（已在集合里的 insert 无副作用）；
            // 全部已收藏时按钮写成「取消收藏已选」，这里就整批移除。
            let paths: Vec<PathBuf> = app
                .selected
                .iter()
                .filter_map(|r| app.songs.get(r.song).map(|s| s.path.clone()))
                .collect();
            let unfavorite = app.selected_all_favorited();
            for path in paths {
                if unfavorite {
                    app.favorites.remove(&path);
                } else {
                    app.favorites.insert(path);
                }
            }
            if let Err(e) = save_favorites(&app.favorites) {
                set_notice(app, format!("收藏列表保存失败：{e}"));
            }
            app.context = None;
            None
        }
        Action::ContextDeleteSelected => {
            if app.selected.is_empty() {
                app.context = None;
            } else if let Some(m) = app.context.as_mut() {
                m.confirm_bulk_delete = true;
            }
            None
        }
        Action::ContextDeleteSelectedConfirm => {
            // 按歌曲去重：等级排序下同一首歌可能勾了多个难度行。
            let mut songs: Vec<usize> = app.selected.iter().map(|r| r.song).collect();
            songs.sort_unstable();
            songs.dedup();
            delete_selected_files(app, &songs);
            None
        }
        Action::SpeedDown => {
            set_speed(app, app.config.scroll_speed - SPEED_STEP);
            None
        }
        Action::SpeedUp => {
            set_speed(app, app.config.scroll_speed + SPEED_STEP);
            None
        }
        Action::FocusSpeed => {
            // 已聚焦时点框不重开，免得把正在输入的文本替换回当前速度。
            if !matches!(app.edit, Some((EditField::Speed, _))) {
                open_edit(app, EditField::Speed);
            }
            None
        }
        Action::BackToSelect => {
            if matches!(&app.screen, Screen::Playing(_)) {
                if let Screen::Playing(p) = &mut app.screen { p.abort = true; }
                None
            } else if matches!(&app.screen, Screen::Results) {
                leave_results(app);
                Some(Screen::Select)
            } else {
                None
            }
        },
        Action::RestartSong => {
            // 多选结算页的「重新开始」= 从第一首重播整个连播（回放集仍是
            // 回放观看）；播放页按钮和单曲结算页重开当前曲，回放观看时
            // 也重播该回放。旧成绩保留在槽位里，逐首覆盖。
            // Restarting from results discards the unsaved recordings of the
            // previous run; only an explicit "save replay" writes them.
            if matches!(&app.screen, Screen::Results) { app.pending_replays.clear(); }
            if matches!(&app.screen, Screen::Results) && app.set_total > 1 {
                app.results_scroll = 0;
                app.set_life = JudgeRule::new(app.config.judge_mode, app.config.judge_difficulty).life_max();
                start_at(app, 1)
            } else {
                restart_current(app)
            }
        }
        // 单选（连播队列只有一首）时这两个动作不生效：start_at 越过队尾会
        // reset_set 并返回选曲页，而音频不会被停掉，造成"回选曲但歌还在放"。
        Action::PrevSong if app.set_total > 1 => start_prev(app),
        // On the last song there is no next entry; start_at would walk past
        // the queue tail, reset the set and drop back to the select screen.
        Action::NextSong if app.set_total > 1 && app.set_index < app.set_total => {
            let idx = app.set_index + 1;
            start_at(app, idx)
        }
        Action::PrevSong | Action::NextSong => None,
        // 选曲页的警告只在选曲页显示，进入 / 退出设置或曲库页时清掉，
        // 避免一条「请输入 0.5 ~ 99.0 之间的数字」被带到设置页。
        Action::OpenLibraries => {
            app.notice = None;
            Some(Screen::Libraries)
        }
        Action::OpenSettings => {
            app.notice = None;
            Some(Screen::Settings)
        }
        Action::ClosePanel => {
            // Inside a library sub-dialog, Back first dismisses that dialog.
            if app.lib_ui.rename.is_some() || app.lib_ui.browse.is_some() {
                app.lib_ui.rename = None;
                app.lib_ui.browse = None;
                app.lib_ui.export = None;
                None
            } else {
                app.notice = None;
                app.confirm_reset = false;
                app.reset_keybinds = false;
                app.keybind_open = false;
                app.keybind_capture = None;
                Some(Screen::Select)
            }
        }
        Action::FocusOffset => {
            open_edit(app, EditField::Offset);
            None
        }
        Action::FocusDisplayOffset => {
            open_edit(app, EditField::DisplayOffset);
            None
        }
        Action::AutosyncOffset => {
            // 会话态：只武装下一局，不写 settings.ini。采集在播放页完成，
            // 结果由 game::update 应用到 offset_ms。
            app.config.autosync_arm = !app.config.autosync_arm;
            set_notice(app, if app.config.autosync_arm {
                format!("自动校准已开启：下一局采集 {} 次命中后自动调整判定偏移", AUTOSYNC_SAMPLES)
            } else {
                "自动校准已关闭".to_string()
            });
            None
        }
        // 实际取值在 update() 里按命中矩形和鼠标 x 计算，这里不重复处理。
        Action::VolumeSlider(_) => None,
        // Judgement settings. They are captured when a song starts, so a
        // change takes effect on the next play (the HUD always shows the
        // rule that is actually in force).
        Action::JudgeModeSet(i) => {
            app.config.judge_mode = JudgeMode::from_index(i as usize);
            save_cfg(app);
            None
        }
        Action::JudgeDifficultySet(i) => {
            app.config.judge_difficulty = JudgeDifficulty::from_index(i as usize);
            save_cfg(app);
            None
        }
        Action::FpsDown | Action::FpsUp => {
            // Vsync owns the cadence: present() aligns it to the monitor's
            // refresh, so the cap is ignored and the buttons are greyed out.
            // Guard here too in case an older hit region is still in flight.
            if app.config.vsync {
                return None;
            }
            let step = if a == Action::FpsDown { -(FPS_STEP as i32) } else { FPS_STEP as i32 };
            app.config.fps_limit = ((app.config.fps_limit as i32 + step)
                .clamp(FPS_MIN as i32, FPS_MAX as i32)) as u32;
            save_cfg(app);
            None
        }
        Action::VsyncToggle => {
            app.config.vsync = !app.config.vsync;
            save_cfg(app);
            None
        }
        Action::ToggleShowFps => {
            app.config.show_fps = !app.config.show_fps;
            save_cfg(app);
            None
        }
        Action::TogglePlayBga => {
            app.config.play_bga = !app.config.play_bga;
            save_cfg(app);
            None
        }
        Action::ToggleDebugLog => {
            // 会话态分级：不调用 save_cfg，settings.ini 不记录它。
            // 0 关 / 1 基础 / 2 详细，循环切换。
            let was_off = app.config.debug_level == 0;
            app.config.debug_level = (app.config.debug_level + 1) % 3;
            // Only starting a session truncates the file: switching 1 <-> 2
            // must keep the samples already collected in this session.
            if was_off {
                // Start a clean session. The header explains every field;
                // the log itself only ever receives numbers and internal
                // enum values -- no titles, paths, filenames or user text.
                let _ = std::fs::write(
                    crate::settings::log_path(),
                    "; o2mania-rs 性能记录（每 0.5 秒一行，仅数值与内部枚举，不含歌曲名/路径等隐私信息）\n\
                     ; 级别：1 基础=最小性能列；2 详细=下列全部字段\n\
                     ; t=相对毫秒 fps=实测帧率 frames=窗口内绘制帧数 span=窗口实测时长(ms)\n\
                     ; limit=帧率上限 vsync=垂直同步 paced=后端是否为Fifo(仅播放页据此决定谁节流)\n\
                     ; pmode=实际present模式(0 Fifo/1 FifoRelaxed/2 Mailbox/3 Immediate/4其它/255未知)\n\
                     ; refresh=实读显示器刷新率 gate_us=软件节流周期(us,非播放页固定33333,0=无)\n\
                     ; gate_skip=窗口内因落后被跳过节流的帧数\n\
                     ; timer=1ms定时器请求结果(-1未请求/0成功/其它失败码)\n\
                     ; dt_avg/dt_min/dt_max=相邻绘制帧周期均值/最小/最大(ms)\n\
                     ; build_avg/build_max=场景构建耗时均值/最大(ms)，拆为三段：\n\
                     ; cache_avg=列表缓存+首次render构建 / upd_avg=game::update / post_avg=重建与快照获取\n\
                     ; cpu_avg/cpu_max=gfx.draw耗时均值/最大(ms)\n\
                     ; acq_avg/acq_max=获取纹理到present耗时均值/最大(ms)\n\
                     ; gate_avg=软件节流等待均值(ms)；无绘制帧的窗口各均值可能为 0\n\
                     ; dt = build + cpu + gate + 事件循环其余部分；cpu 内含 acq\n\
                     ; 事件循环其余部分 = dt_avg - build_avg - cpu_avg - gate_avg（可由现有列相减得到）\n\
                     ; quads=主pass实例数 compose=窗口内离屏合成次数 uploads=视频上传次数(各视频id分别计)\n\
                     ; video=最后一次上传的视频宽x高 fmt=平面格式码 screen=界面枚举(0选曲/1曲库/2设置/3播放/4结算/5回放管理)\n\
                     ; bga=背景类型枚举(0无/1静态封面/2视频或DJMAX的GPU目标/3BMS图层)\n\
                     ; mf=MFStartup结果(-1未请求/0成功/其它失败码低16位) songs=曲库歌曲数\n\
                     ; libs=启用曲库数 bank=keysound样本数 lrev=窗口内layout_rev增量\n\
                     ; layout=窗口内列表布局重算次数(播放页应为0，非零即选曲布局遍历在播放帧复发)\n\
                     ; wk=BGA worker advance次数 snap=发布的新GpuBgaFrame快照数(新解码帧或显示视频集合变化)\n\
                     ; dec=解码帧数 dec_avg/dec_max=worker侧ReadSample+平面拆分耗时均值/最大(ms)\n\
                     ; vtex=视频纹理重建次数(每个视频id一套) vtw/vth=最近一次按需纹理宽/高(0=本窗口无视频quad)\n\
                     ; glyph=字形atlas满触发的Draw列表重放次数\n\
                     ; silent=窗口内无帧可出的静默唤醒次数(走快速路径,不构建Input也不重绘)\n",
                );
            }
            None
        }
        Action::ToggleMidiReverb => {
            app.config.midi_reverb = !app.config.midi_reverb;
            save_cfg(app);
            None
        }
        Action::ToggleMidiChorus => {
            app.config.midi_chorus = !app.config.midi_chorus;
            save_cfg(app);
            None
        }
        Action::FieldPositionSet(i) => {
            app.config.field_position = crate::settings::FieldPosition::from_index(i as usize);
            save_cfg(app);
            None
        }
        Action::MidiPrev | Action::MidiNext => {
            // 列表第 0 项「系统默认」对应空串；其余是启动时枚举到的端口名。
            let mut ports: Vec<&str> = vec![""];
            ports.extend(app.midi_devices.iter().map(|d| d.name.as_str()));
            if ports.len() > 1 {
                let cur = ports
                    .iter()
                    .position(|&p| p == app.config.midi_port)
                    .unwrap_or(0);
                let step = if a == Action::MidiPrev { ports.len() - 1 } else { 1 };
                app.config.midi_port = ports[(cur + step) % ports.len()].to_string();
                save_cfg(app);
            }
            None
        }
        Action::ResetSettings => {
            app.confirm_reset = true;
            app.reset_keybinds = false;
            None
        }
        Action::ResetSettingsCancel => {
            app.confirm_reset = false;
            app.reset_keybinds = false;
            None
        }
        Action::ToggleResetKeybinds => {
            app.reset_keybinds = !app.reset_keybinds;
            None
        }
        Action::ResetSettingsConfirm => {
            app.confirm_reset = false;
            reset_settings(app);
            None
        }
        Action::OpenKeybinds => {
            app.keybind_open = true;
            None
        }
        Action::CloseKeybinds => {
            app.keybind_open = false;
            app.keybind_capture = None;
            None
        }
        Action::KeybindSlot(slot) => {
            if (slot as usize) < crate::keys::SLOT_COUNT {
                app.keybind_capture = Some(slot);
            }
            None
        }
        Action::KeybindCaptureCancel => {
            app.keybind_capture = None;
            None
        }
        Action::KeybindReset => {
            app.keybind_capture = None;
            app.config.keybinds = crate::keys::KeyBindings::default();
            save_cfg(app);
            None
        }
        // Everything below belongs to the library screen.
        Action::SelectLibrary(_)
        | Action::AddLibrary
        | Action::RenameLibrary(_)
        | Action::ToggleLibrary(_)
        | Action::DeleteLibrary(_)
        | Action::BrowseSelect(_)
        | Action::BrowseUp
        | Action::BrowseAdd
        | Action::BrowseAddSongLib
        | Action::FocusBrowsePath
        | Action::RenameConfirm
        | Action::RenameCancel => {
            let dirty = {
                let mut c = LibCtx { libs: &mut app.libraries, ui: &mut app.lib_ui, dirty: false };
                lib_action(&mut c, a);
                c.dirty
            };
            if dirty {
                rescan(app);
            } else {
                sync_selection(app);
            }
            None
        }
    }
}

fn apply_wheel(app: &mut App, wheel: i32, hits: &[Hit]) {
    // Replay-manager wheel uses the SAME "start row that still fills the
    // list" bound as its scrollbar, ▲▼ and track dragging. Without this
    // branch the wheel did nothing at all on the replay page.
    if matches!(&app.screen, Screen::Replays) {
        let max_scroll = replay_max_scroll(app, hits);
        app.replay_ui.scroll = (app.replay_ui.scroll as i32 + wheel)
            .clamp(0, max_scroll as i32) as usize;
        return;
    }
    if matches!(&app.screen, Screen::Select) {
        let v = display_repr(app);
        if !v.is_empty() {
            let p = (app.select.scroll as i32 + wheel).clamp(0, v.len() as i32 - 1) as usize;
            app.select.scroll = p;
        }
        return;
    }
    if matches!(&app.screen, Screen::Results) && app.set_total > 1 {
        let max_scroll = app.set_total.saturating_sub(1);
        let p = (app.results_scroll as i32 + wheel).clamp(0, max_scroll as i32) as usize;
        app.results_scroll = p;
        return;
    }
    if matches!(&app.screen, Screen::Libraries) {
        let ui = &mut app.lib_ui;
        if let Some(b) = &mut ui.browse {
            let c = b.cursor as i32 + wheel;
            b.cursor = c.clamp(0, b.items.len() as i32 - 1) as usize;
        } else if !app.libraries.is_empty() {
            let c = ui.cursor as i32 + wheel;
            ui.cursor = c.clamp(0, app.libraries.len() as i32 - 1) as usize;
        }
    }
}

/// 右键落在歌曲行上时，找出这首歌。行内小按钮与聚合行也算；聚合行
/// 用组内第一首歌作菜单目标，这样堆叠行右键不会毫无反应。
fn context_song_at(app: &App, hits: &[Hit], x: f32, y: f32) -> Option<usize> {
    for h in hits.iter().rev() {
        if !h.contains(x, y) {
            continue;
        }
        match h.action {
            Action::ToggleRow(s, _)
            | Action::PlayRow(s, _)
            | Action::SetSongDifficulty(s, _)
            | Action::ViewCover(s) => return Some(s),
            Action::ToggleGroup(g) => {
                return display_rows(app).iter().find_map(|d| match d {
                    DisplayRow::Group(v) if v.id == g => Some(v.first.song),
                    _ => None,
                });
            }
            _ => {}
        }
    }
    None
}

pub fn update(app: &mut App, input: &Input, hits: &[Hit]) {
    // Autosync publishes its median hit error on the Play; apply it here on
    // the UI thread. A positive median means the player hit late, so the same
    // real instant must map to a smaller chart time (offset_ms decreases).
    // The running Play keeps its own Clock, so this takes effect next song.
    let autosync = match &mut app.screen {
        Screen::Playing(p) => p.autosync_result.take(),
        _ => None,
    };
    if let Some(median) = autosync {
        app.config.autosync_arm = false;
        let v = (app.config.offset_ms - median).clamp(-500.0, 500.0);
        set_offset(app, v);
        set_notice(app, format!(
            "自动校准：判定偏移 {:+.0} ms（{} 次命中，中位偏差 {:+.1} ms，下一首歌生效）",
            v, AUTOSYNC_SAMPLES, median));
    }
    // Long file / decode / export work is queued off the event loop. While it
    // runs, the progress panel swallows input exactly like the generation and
    // import modals; pump_bg applies the result on this (UI) thread.
    if !app.bg_jobs.is_empty() {
        start_bg_head(app);
        pump_bg(app);
        return;
    }
    // 目标曲库选择是模态：除弹窗自身按钮与 Escape 外吞掉所有输入，
    // 避免点击穿透到下面的曲库管理 / 回放管理页。
    if app.lib_pick.is_some() {
        if input.escape {
            app.lib_pick = None;
            app.import_targets.clear();
            app.import_warnings.clear();
            return;
        }
        if let Some((x, y)) = input.click {
            if let Some(a) = hit_at(hits, x, y) {
                if matches!(a, Action::LibPick(..) | Action::LibPickConfirm
                            | Action::LibPickCancel) {
                    apply_action(app, a, hits);
                }
            }
        }
        return;
    }
    // 封面大图是模态：除关闭外吞掉所有输入。滚轮、滚动条拖动、方向键
    // 和右键菜单不走 hit_at 的常规分支，不早退就会穿透背板生效。
    if app.cover_big.is_some() {
        let close = input.escape
            || input
                .click
                .and_then(|(x, y)| hit_at(hits, x, y))
                .map_or(false, |a| matches!(a, Action::CloseCover));
        if close {
            app.cover_big = None;
        }
        return;
    }
    // 角色选择窗口是模态：键盘识别走 device_event 的原始设备事件，这里
    // 只放行弹窗自身的点击与 Escape，其它输入不穿透背板。
    if app.double_prompt.is_some() {
        if input.escape {
            app.double_prompt = None;
            return;
        }
        if let Some((x, y)) = input.click {
            if let Some(a) = hit_at(hits, x, y) {
                let ok = matches!(a,
                    Action::DoubleRole(..) | Action::DoubleEnsemble
                    | Action::DoublePick(..) | Action::DoubleStart
                    | Action::DoubleCancel | Action::DoubleRescanDevices);
                if ok {
                    if let Some(s) = apply_action(app, a, hits) {
                        app.screen = s;
                    }
                }
            }
        }
        return;
    }
    // Generation progress is modal: workers do the whole-song decode and
    // write the levels, no input leaks through the backdrop while they run.
    if app.chart_job.is_some() {
        pump_chart_job(app);
        return;
    }
    // Batch import is modal like generation: a worker does the file work and
    // the panel mirrors its atomic completion counter.
    if app.import_job.is_some() {
        pump_import_job(app);
        return;
    }
    // Capturing a binding is modal for keyboard input: the next physical key
    // belongs to that slot, and every key stays bindable (including Escape).
    // Mouse cancellation is handled here because the early return below would
    // otherwise swallow it before apply_action: clicking any slot, the blank
    // backdrop or the close button just cancels, never re-arms on another slot.
    if let Some(slot) = app.keybind_capture {
        if let Some(a) = input.click.and_then(|(x, y)| hit_at(hits, x, y)) {
            match a {
                Action::KeybindCaptureCancel | Action::KeybindSlot(_) | Action::CloseKeybinds => {
                    app.keybind_capture = None;
                    if a == Action::CloseKeybinds {
                        app.keybind_open = false;
                    }
                }
                Action::KeybindReset => {
                    app.keybind_capture = None;
                    app.config.keybinds = crate::keys::KeyBindings::default();
                    save_cfg(app);
                }
                _ => {}
            }
        }
        // Only consume a physical key while still capturing: a click that
        // cancelled this frame must not also write a binding.
        if app.keybind_capture.is_some() {
            if let Some(name) = input.key_presses.first().map(|s| s.as_str()) {
                if crate::keys::KeyBindings::is_valid(name) {
                    app.config.keybinds.assign(slot, name);
                    app.keybind_capture = None;
                    save_cfg(app);
                }
            }
        }
        return;
    }
    // Layout fingerprinting clones `song_difficulty` (O(song count)), while
    // `collapse_offscreen` runs `list_rows` + `build_groups`: that path does
    // BMS keysound-list clustering and longest-common-substring group names,
    // so its cost tracks *what the library contains* (BMS charts in one folder,
    // keysound list length, title length), not the number of songs. Both only
    // mean anything on Select. On Playing they used to run every frame and
    // bump layout_rev, which made ensure_list_cache redo the same work: a
    // small library with heavy BMS charts pinned the play loop near 22 fps
    // while a larger OJN-only library did not. Gate the whole block by screen.
    let on_select = matches!(app.screen, Screen::Select);
    let fp_before = on_select.then(|| layout_fingerprint(app));
    let scroll_before = app.select.scroll;
    let sort_before = app.sort;
    // 切上一首 / 下一首在下面的点击分支就 early-return，走不到 Playing
    // 分支，所以先把本曲血量同步给 App，保证跨曲目继承。
    if let Screen::Playing(p) = &app.screen {
        app.set_life = p.scores[0].life;
    }
    let mut next: Option<Screen> = None;
    // 非选曲界面的右键仍等同 Esc（返回）；选曲界面交给下面的菜单逻辑。
    let mut input = input.clone();
    // Drag-and-drop: a Vec of paths is a batch by construction. Only the
    // select / library / replay screens accept drops; a running modal task
    // gets a clear notice instead of silently dropping the payload.
    if !input.dropped_files.is_empty() {
        if app.chart_prompt.is_some() || app.cover_big.is_some() {
            set_notice(app, "请先完成当前操作再拖入文件".into());
        } else if matches!(app.screen, Screen::Select | Screen::Libraries | Screen::Replays) {
            // The worker dispatches `.omr` to replay import and directories to
            // song import by file type; a parent folder may contain both.
            request_import(app, std::mem::take(&mut input.dropped_files), 0);
        }
    }
    let right = input.right_click.take();
    if right.is_some() && !matches!(&app.screen, Screen::Select) {
        input.escape = true;
    }

    // 右键：选曲界面且落在歌曲行上 → 打开菜单；再点一次关掉。
    // 难度弹框是模态：它的背板只吞左键点击，右键若不在这里挡住会穿透
    // 到下面的列表行，关掉输入框或弹出菜单，而弹框本身还挂在屏幕上。
    if app.chart_prompt.is_none() {
        if let Some((x, y)) = right {
            if matches!(&app.screen, Screen::Select) {
                if app.context.is_some() {
                    app.context = None;
                } else if let Some(song) = context_song_at(&*app, hits, x, y) {
                    commit_edit(app);
                    app.context = Some(ContextMenu {
                        x, y, song, confirm_delete: false, confirm_bulk_delete: false,
                    });
                } else {
                    app.edit = None;
                }
            }
        }
    }

    // Mouse actions run before the keyboard/state pass: a click may switch
    // screen, and the hit regions were built from the pre-click scene.
    let mut clicked = input.click.and_then(|(x, y)| hit_at(hits, x, y));
    // 与上 / 下一首按钮走同一条点击分支：apply_action 之后 early-return，
    // 不会让本曲的 done / abort 逻辑再覆盖切歌结果。
    // 单选态不把上/下一首快捷键转成动作，保持"无响应"而不是走进
    // apply_action 后覆盖本帧的 next。
    let can_step = matches!(&app.screen, Screen::Playing(_)) && app.set_total > 1;
    if clicked.is_none() && can_step {
        if input.prev_song {
            clicked = Some(Action::PrevSong);
        } else if input.next_song {
            clicked = Some(Action::NextSong);
        }
    }
    if let Some(a) = clicked {
        next = apply_action(app, a, hits);
    }
    // 音量滑块：按下时锁定轨道 kind，拖动期间只按指针 x 取值（忽略 y），
    // 松手那一帧再取一次最终值后解锁。快速拖动时指针常在两帧之间越过
    // 整条轨道，或按下/松开落在同一帧；若只判断「本帧命中区是否包含
    // 最后一个指针位置」，中间位置全被覆盖、整段拖动会被丢掉。
    if matches!(&app.screen, Screen::Settings) && !app.confirm_reset {
        if let Some((cx, cy)) = input.click {
            if let Some(h) = hits.iter().rev().find(|h| {
                matches!(h.action, Action::VolumeSlider(_)) && h.contains(cx, cy)
            }) {
                if let Action::VolumeSlider(kind) = h.action {
                    app.volume_drag = Some(kind);
                }
            }
        }
        if let Some(kind) = app.volume_drag {
            if let Some(h) = hits.iter().rev().find(|h| h.action == Action::VolumeSlider(kind)) {
                let frac = ((input.mouse.0 - h.rect[0]) / h.rect[2]).clamp(0.0, 1.0);
                let v = (frac * 100.0).round() / 100.0;
                let old = match kind {
                    0 => app.config.master_volume,
                    1 => app.config.key_volume,
                    _ => app.config.bg_volume,
                };
                if (v - old).abs() > 1e-6 {
                    match kind {
                        0 => set_volume(app, v),
                        1 => set_key_volume(app, v),
                        _ => set_bg_volume(app, v),
                    }
                }
            }
            if !input.mouse_held {
                app.volume_drag = None;
            }
        }
    } else {
        app.volume_drag = None;
    }
    // 点击其它控件或空白处视为输入框失焦：提交并按字段规则验证。
    // 切换输入框由 open_edit 接管；点当前输入框则保持焦点不重开。
    let keeps_edit = clicked.is_some_and(|a| {
        matches!(
            a,
            Action::FocusSearch
                | Action::FocusLevelMin
                | Action::FocusLevelMax
                | Action::FocusOffset
                | Action::FocusSpeed
                | Action::FocusPlayerName
                | Action::FocusReplayName
                | Action::FocusReplayPlayer2
                | Action::DoublePick(..)
                | Action::DoublePickSelect(..)
                | Action::DoubleChallengeSide(..)
                | Action::FocusReplayPlayer
        ) || (app.chart_prompt.is_some()
            && !matches!(a, Action::ChartGenConfirm | Action::ChartGenCancel))
    });
    if !keeps_edit && app.edit.is_some() && (clicked.is_some() || input.click.is_some()) {
        commit_edit(app);
    }
    if let Some((x, y)) = input.double_click {
        if let Some(Action::ToggleRow(s, d)) = hit_at(hits, x, y) {
            // Double-click a row to play just that difficulty, regardless of
            // how many rows are checked.
            next = apply_action(app, Action::PlayRow(s, d), hits);
        }
    }
    // 右侧滚动条：点击某段或按住拖动都按指针 y 在整条轨道上的位置换算，
    // 只改列表滚动位置，不触碰选择。命中外缘以画出来的轨道为界：点击帧
    // 严格落在轨道内，纯拖动帧最多放宽 8px，横纵都不许超出这个范围。
    // 否则轨道上方/下方的任意点击会被 clamp 成"滚到最上/最下"，等于把
    // ▲▼ 两个按钮的响应范围放大到整条竖带。
    // 按下那一帧的换算坐标取 input.click，与 apply_action 的 clicked 同源：
    // winit 的 CursorMoved 和 MouseInput 是同一批里的独立事件，鼠标位置可能
    // 已经更新，若换算仍用 input.mouse，点在歌曲行上也会把列表滚走。
    if matches!(&app.screen, Screen::Select | Screen::Replays)
        && (input.click.is_some() || input.mouse_held)
    {
        let (px, py) = input.click.unwrap_or(input.mouse);
        let track: Vec<&Hit> = hits
            .iter()
            .filter(|h| matches!(h.action, Action::ScrollBar(_)))
            .collect();
        if track.len() >= 2 {
            let x0 = track[0].rect[0];
            let x1 = x0 + track[0].rect[2];
            let y0 = track.iter().map(|h| h.rect[1]).fold(f32::INFINITY, f32::min);
            let y1 = track
                .iter()
                .map(|h| h.rect[1] + h.rect[3])
                .fold(f32::NEG_INFINITY, f32::max);
            // 只有"纯拖动"帧（没有新按下的 click）才放宽 8px；按下那一帧
            // mouse_held 也为 true，但必须严格落在画出来的轨道内，否则
            // 轨道外 8px 的一圈会变成隐形的响应范围。
            let tol = if input.click.is_none() && input.mouse_held { 8.0 } else { 0.0 };
            let in_track = px >= x0 - tol
                && px <= x1 + tol
                && py >= y0 - tol
                && py <= y1 + tol;
            // 落在 ▲▼ 按钮上时不换算：点击帧由 apply_action 处理，拖到按钮
            // 上方则按钮与换算都不动作。
            let on_button = matches!(
                hit_at(hits, px, py),
                Some(Action::ScrollTop | Action::ScrollBottom)
            );
            if in_track && !on_button {
                let frac = ((py - y0) / (y1 - y0)).clamp(0.0, 1.0);
                if matches!(&app.screen, Screen::Replays) {
                    let max_scroll = replay_max_scroll(app, hits);
                    app.replay_ui.scroll = (frac * max_scroll as f32).round() as usize;
                } else {
                    let v = display_repr(app);
                    let max_scroll = v.len().saturating_sub(1);
                    app.select.scroll = (frac * max_scroll as f32).round() as usize;
                }
            }
        }
    }
    if input.wheel != 0 {
        // 鼠标移入左侧锚点栏时，滚轮只滚动锚点栏；否则照常滚动歌曲列表。
        let over_jump = matches!(&app.screen, Screen::Select)
            && hits.iter().any(|h| {
                matches!(h.action, Action::QuickJump(_) | Action::JumpSection(_))
                    && h.contains(input.mouse.0, input.mouse.1)
            });
        if over_jump {
            let v = display_repr(app);
            let groups = jump_groups(app, &v);
            let n = jump_items(app, &groups).len();
            // 最大可滚位置是「条目数 - 一屏容量」；按 n-1 夹紧会让前
            // capacity-1 次滚轮全部落在 clamp 之外，看起来就是滚不动。
            let max_j = n.saturating_sub(jump_capacity(hits));
            app.select.jump_scroll = (app.select.jump_scroll as i32 + input.wheel)
                .clamp(0, max_j as i32) as usize;
        } else {
            apply_wheel(app, input.wheel, hits);
        }
    }
    if next.is_some() {
        if matches!(&app.screen, Screen::Select)
            && !matches!(&next, Some(Screen::Select))
        {
            app.drop_select_covers();
        }
        app.screen = next.unwrap();
        return;
    }

    let has_queue = app.set_index < app.set_total;
    let vis_len = if matches!(&app.screen, Screen::Select) {
        display_repr(app).len()
    } else {
        0
    };
    let mut need_commit = false;
    let mut need_clamp = false;
    let mut need_rescan = false;
    let mut need_save_speed = false;
    let mut speed_step: f32 = 0.0;
    let mut recorded: Option<ResultState> = None;
    let mut recorded_2p: Option<ResultState> = None;
    let mut advance = false;
    // 需要 &mut App 的动作不能在 `match &mut app.screen` 里直接调用，
    // 先记下来，等借用结束后统一执行。
    let mut select_play: Option<bool> = None;
    let mut restart_auto: Option<bool> = None;
    let mut favorite_path: Option<PathBuf> = None;
    let mut recorded_replay: Option<crate::replay::ReplayFile> = None;
    // Building the replay file happens inside the `&mut app.screen` arm; these
    // snapshots avoid a second borrow of App.
    let replay_player = app.config.player_name.clone();
    let replay_libs = app.libraries.clone();

    match &mut app.screen {
        Screen::Select => {
            if let Some((field, mut text)) = app.edit.take() {
                // KeyEvent::text / Ime::Commit 把输入法提交的中文、日文、
                // 韩文字符原样送进来；编辑框激活时快捷键分派不生效。
                for &ch in &input.typed {
                    // 难度框按字段过滤：只让数字和逗号进入文本，其余字符
                    // （含输入法提交的中文）直接丢弃，从源头保证内容合法。
                    if field == EditField::ChartDiff && !chart_diff_char_ok(ch) {
                        continue;
                    }
                    text.push(ch);
                }
                if input.backspace {
                    text.pop();
                }
                if field == EditField::ChartDiff {
                    if let Some(pr) = &mut app.chart_prompt { pr.text = text.clone(); }
                    if input.enter {
                        if let Some(screen) = confirm_chart_prompt(app) { app.screen = screen; }
                        return;
                    }
                    if input.escape {
                        app.chart_prompt = None;
                        return;
                    }
                    app.edit = Some((field, text));
                    return;
                }
                // 搜索框不因返回快捷键失焦：它是边打边筛的，按返回键时
                // 保留文本与光标，走下面的普通分支继续持有 edit。其余字段
                // 仍按返回快捷键取消，只收起光标并保留最后一次文本。
                if input.escape && field != EditField::Search {
                    need_clamp = true;
                } else if input.enter {
                    app.edit = Some((field, text));
                    need_commit = true;
                } else {
                    if field == EditField::Search {
                        app.filter.search = text.clone();
                    }
                    app.edit = Some((field, text));
                    need_clamp = true;
                }
            } else {
                if vis_len > 0 {
                    // 方向键已不再绑定任何功能；PgUp/PgDn 只滚动列表，
                    // 不改选中行，勾选/展开只由点击完成。
                    // 一页 = 上一帧渲染出的可见行数（尚未渲染时退化为 1 行）。
                    let page = app.list_visible.1.max(1);
                    if input.page_up {
                        app.select.scroll = app.select.scroll.saturating_sub(page);
                    }
                    if input.page_down {
                        app.select.scroll = (app.select.scroll + page).min(vis_len - 1);
                    }
                }
                // 下落速度调节快捷键：等价于下方 - / + 按钮，按一次走一步。
                // 放在编辑态分支之外，编辑速度框时 "-" 仍是输入字符。
                // set_speed 需要 &mut App，记下步进等 match 借用结束后执行。
                if input.slower[0] || input.faster[0] {
                    speed_step = if input.slower[0] { -SPEED_STEP } else { SPEED_STEP };
                }
                // F5 自动播放 / F6 播放：等价于按下界面上那两个主按钮。
                if input.auto_play {
                    select_play = Some(true);
                } else if input.play_start {
                    select_play = Some(false);
                }
            }
        }
        Screen::Libraries => {
            let (close, dirty) = {
                let mut c = LibCtx { libs: &mut app.libraries, ui: &mut app.lib_ui, dirty: false };
                let close = update_libraries(&mut c, &input);
                (close, c.dirty)
            };
            if close {
                next = Some(Screen::Select);
            }
            need_rescan = dirty;
        }
        Screen::Settings => {
            // 默认玩家名输入框走通用 typed 链；数字/逗号过滤只在选曲页的
            // ChartDiff 框里做。Esc 先收起输入框焦点，再处理面板 / 返回。
            let had_edit = app.edit.is_some();
            if let Some((field, mut text)) = app.edit.take() {
                for &ch in &input.typed { text.push(ch); }
                if input.backspace { text.pop(); }
                if input.enter {
                    app.edit = Some((field, text));
                    need_commit = true;
                } else if !input.escape {
                    app.edit = Some((field, text));
                }
            }
            if input.escape && !had_edit {
                if app.keybind_open {
                    app.keybind_open = false;
                } else if app.confirm_reset {
                    app.confirm_reset = false;
                    app.reset_keybinds = false;
                } else {
                    next = Some(Screen::Select);
                }
            }
        }
        Screen::Replays => {
            // Wheel pages the replay list; Esc closes the topmost dialog,
            // otherwise it returns to Select.
            if input.wheel != 0 {
                // 一屏一翻，上界由本帧实际画出的行数决定，矮窗口也不会
                // 有滚不到的末尾行；与 ▲▼ 和轨道拖动共用同一 clamp。
                let vis = replay_visible_rows(hits).max(1);
                let max_scroll = app.replay_ui.rows.len().saturating_sub(vis);
                app.replay_ui.scroll = (app.replay_ui.scroll as i32
                    + input.wheel * vis as i32).clamp(0, max_scroll as i32) as usize;
            }
            // The rename dialog's two fields use the generic typed path; only
            // ChartDiff has its own digit/comma filter. Esc closes ONE layer:
            // edit focus first, then the dialog, then the screen.
            let had_edit = app.edit.is_some();
            if let Some((field, mut text)) = app.edit.take() {
                for &ch in &input.typed { text.push(ch); }
                if input.backspace { text.pop(); }
                if input.enter {
                    app.edit = Some((field, text));
                    need_commit = true;
                } else if !input.escape {
                    app.edit = Some((field, text));
                }
            }
            if input.escape && !had_edit {
                if app.replay_ui.confirm_delete {
                    app.replay_ui.confirm_delete = false;
                } else if app.replay_ui.rename.is_some() {
                    app.replay_ui.rename = None;
                    app.replay_ui.rename_names_only = false;
                } else {
                    next = Some(Screen::Select);
                }
            }
        }
        Screen::Playing(p) => {
            // An EXIT click already set `abort` this frame: skip the update
            // so no keysound or judgement fires on the way out.
            if !p.abort {
                // 播放→速度：档位放在 App 上，多选连播跨曲目保留，不写设置。
                if input.rate_down || input.rate_up || input.rate_normal {
                    let g = if input.rate_normal {
                        MUSIC_GEAR_NORMAL
                    } else if input.rate_up {
                        (app.music_gear + 1).min(20)
                    } else {
                        app.music_gear.saturating_sub(1).max(1)
                    };
                    app.music_gear = g;
                    p.set_music_gear(g, &app.audio);
                }
                // F7 暂停 / 继续。
                if input.pause {
                    p.paused = !p.paused;
                }
                // 分段练习：1 起点 / 2 终点 / 3 取消，取当前谱面时刻。
                let t = p.now_ms;
                if input.seg_start {
                    p.set_segment_start(t);
                }
                if input.seg_end {
                    p.set_segment_end(t);
                }
                if input.seg_clear {
                    p.clear_segment();
                }
                // F5 / F6：有选区就从起点单次播放选区，播完暂停；没有选区
                // 则按新演奏方式重开当前曲，播完照常下一曲 / 结算。
                if input.auto_play || input.play_start {
                    let auto = input.auto_play;
                    if !p.start_selection(auto, &app.audio) {
                        restart_auto = Some(auto);
                    }
                }
                // F8 加入收藏。
                if input.favorite {
                    favorite_path = Some(p.song.path.clone());
                }
                p.update(&app.audio, &app.config, &input);
                // 两个开关任一关闭时不驱动 BGA worker：worker 里的 advance()
                // 才求值 VCQ 记录 / 读视频帧，白算出的 GPU 快照没人引用。
                // 与 main.rs 传 bms/gpu 快照、render.rs 发 BgaGpu 的条件
                // 保持一致。
                if app.config.play_bga && app.skin.show_bga {
                    if let Some(track) = &p.bga_track {
                        track.tick(p.now_ms);
                    }
                }
                // 局内调速写回 config 并持久化：Play::new 每次都从
                // config.scroll_speed 取初值，因此既对本组后续曲目生效，
                // 也带回选曲界面。单曲与多选连播一致。
                if (input.slower[0] || input.faster[0]) && p.replay.is_none()
                    && p.zone_count == 1 {
                    app.config.scroll_speed = p.speeds[0];
                    need_save_speed = true;
                }
            }
            if p.done {
                recorded_replay = replay_from_play(p, &replay_player, &replay_libs);
                recorded = Some(p.to_result());
                app.double_result = (p.zone_count == 2).then(|| p.to_result_zone(1));
                recorded_2p = app.double_result.clone();
                app.set_life = p.scores[0].life;
                if p.failed {
                    // 生存模式血量归零：终止整组，不再推进下一首。
                    app.audio.clear_bank();
                    next = Some(Screen::Results);
                } else if has_queue {
                    advance = true;
                } else {
                    // The song is over: release the decoded PCM before showing
                    // the results screen, which can sit open indefinitely.
                    app.audio.clear_bank();
                    next = Some(Screen::Results);
                }
            } else if p.abort {
                // 播放页点「退出」也交出当前局的成绩，进结算页；
                // 结算页的返回按钮再清连播状态回选曲。
                recorded = Some(p.to_result());
                app.double_result = (p.zone_count == 2).then(|| p.to_result_zone(1));
                recorded_2p = app.double_result.clone();
                app.set_life = p.scores[0].life;
                app.audio.clear_bank();
                next = Some(Screen::Results);
            }
        }
        Screen::Results => {
            // 命名窗口的两个输入框走通用 typed 路径；与管理页一样，Esc
            // 一次只关一层：焦点 -> 弹窗 -> 返回选曲。回车提交文本但不关窗。
            let had_edit = app.edit.is_some();
            if let Some((field, mut text)) = app.edit.take() {
                for &ch in &input.typed { text.push(ch); }
                if input.backspace { text.pop(); }
                if input.enter {
                    app.edit = Some((field, text));
                    need_commit = true;
                } else if !input.escape {
                    app.edit = Some((field, text));
                }
            }
            if input.escape && !had_edit {
                if app.replay_ui.rename.is_some() {
                    app.replay_ui.rename = None;
                    app.replay_ui.rename_names_only = false;
                } else {
                    // Esc / 右键返回；回车不再返回选曲。
                    leave_results(app);
                    next = Some(Screen::Select);
                }
            } else if input.auto_play || input.play_start {
                // F5 自动播放 / F6 播放：与播放页同义，按新演奏方式重开
                // 当前曲；连播队列与槽位成绩都保留，逐首覆盖。命名弹窗
                // 属于结算页，重开前必须关掉，否则编辑焦点会带进播放页。
                app.replay_ui.rename = None;
                app.replay_ui.rename_names_only = false;
                app.edit = None;
                app.pending_replays.clear();
                app.results_scroll = 0;
                restart_auto = Some(input.auto_play);
            }
        }
    }
    // The match borrow has ended here. Each finished song of a multi-select
    // set appends its own recorded file; none of them touch the disk yet.
    if let Some(f) = recorded_replay { app.pending_replays.push(f); }
    if speed_step != 0.0 {
        set_speed(app, app.config.scroll_speed + speed_step);
    }
    // 先落成绩：重试时覆盖同一槽位，结算表读到的就是最新一次。
    if let Some(r) = recorded {
        record_result(app, r, recorded_2p);
    }
    if need_save_speed {
        save_cfg(app);
    }
    if need_commit {
        commit_edit(app);
    }
    if need_clamp {
        sync_selection(app);
    }
    // 音量拖动只在松手后写一次配置，不与每个鼠标移动帧争主线程。
    if app.volume_dirty && !input.mouse_held {
        save_cfg(app);
        app.volume_dirty = false;
    }
    if need_rescan {
        rescan(app);
    }
    if let Some(path) = favorite_path {
        toggle_favorite_path(app, &path);
    }
    if let Some(auto) = select_play {
        let targets = playback_targets(app);
        app.double = None;
        next = start_playback(app, targets, auto);
    }
    if let Some(auto) = restart_auto {
        next = restart_with_autoplay(app, auto);
    }
    if advance && restart_auto.is_none() && select_play.is_none() {
        let idx = app.set_index + 1;
        next = start_at(app, idx);
    }
    if let Some(screen) = next {
        if matches!(&app.screen, Screen::Select) && !matches!(&screen, Screen::Select) {
            app.drop_select_covers();
        }
        app.screen = screen;
    }
    // Select-only layout bookkeeping. `collapse_offscreen` runs list_rows +
    // build_groups and the fingerprint clones O(library) state; neither is
    // needed while playing. Their cost tracks what a library *contains*
    // (clustered BMS keysound lists, title lengths), not how many songs or
    // libraries are enabled: a small BMS-heavy library pinned every play
    // frame near 22 fps, a larger OJN-only one did not.
    if let Some(fp_before) = fp_before {
        // 展开的组滚出当前显示区域后重新聚合；它会改布局指纹，下面自然会重算缓存。
        collapse_offscreen(app);
        // 布局输入变了就作废列表缓存，让本次帧的第二次 build 重算一次。
        let layout_changed = layout_fingerprint(app) != fp_before;
        if layout_changed {
            app.layout_rev = app.layout_rev.wrapping_add(1);
        }
        // 滚动列表 / 换排序后自动展开到所属锚点并高亮它。
        if layout_changed || app.select.scroll != scroll_before || app.sort != sort_before {
            sync_jump(app, hits);
        }
    }
}

#[cfg(test)]
mod chart_diff_input_tests {
    use super::chart_diff_char_ok;

    #[test]
    fn only_digits_and_commas_are_accepted() {
        for ch in "0123456789,,12,6".chars() {
            assert!(chart_diff_char_ok(ch), "应允许 {ch:?}");
        }
        for ch in "abc 难度、;.-_/\n１２３".chars() {
            assert!(!chart_diff_char_ok(ch), "应拒绝 {ch:?}");
        }
        // 实际打字 / 粘贴走的就是这条过滤。
        let typed = "6, １２难度abc7，3\n";
        let text: String = typed.chars().filter(|&c| chart_diff_char_ok(c)).collect();
        assert_eq!(text, "6,7，3");
        assert_eq!(crate::chartgen::parse_difficulties(&text), vec![6, 7, 3]);
    }
}

#[cfg(test)]
mod group_name_tests {
    use super::{common_name, same_or};

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn common_name_keeps_the_longest_shared_part() {
        assert_eq!(
            common_name(&strings(&["Aragami [B]", "Aragami [I]", "Aragami [V1]", "Aragami [V2]"])),
            "Aragami"
        );
        assert_eq!(
            common_name(&strings(&["∞ Fields (SPA)", "∞ Fields (BMS ver.)"])),
            "∞ Fields"
        );
        assert_eq!(common_name(&strings(&["Only One"])), "Only One");
        // Same title with different difficulty decorations still pools to a
        // strict majority once the separators are trimmed.
        assert_eq!(common_name(&strings(&["Aragami [B]", "Aragami -N", "Aragami_H"])),
                   "Aragami");
        // 只有单字符交集或完全不交集时退回第一首的标题。
        assert_eq!(common_name(&strings(&["Alpha", "Beta"])), "Alpha");
        assert_eq!(common_name(&strings(&["Alpha", "XYZ"])), "Alpha");
    }

    #[test]
    fn common_name_only_needs_a_majority() {
        // 4 张里 3 张含 Aragami，仍用它当组名；第 4 张写法完全不同也没关系。
        assert_eq!(
            common_name(&strings(&[
                "Aragami [B]", "Aragami [I]", "Aragami [V1]", "Gorigami"
            ])),
            "Aragami"
        );
        // 最长的候选只出现在少数谱面里时不被选中。
        assert_eq!(
            common_name(&strings(&[
                "Song A [H]", "Song A [N]", "Song A [A]", "Totally Different Long Name"
            ])),
            "Song A"
        );
    }

    #[test]
    fn artist_and_genre_collapse_only_when_different() {
        let same = strings(&["xi", "xi"]);
        let diff = strings(&["xi", "Ice"]);
        assert_eq!(same_or(same.into_iter(), "多位"), "xi");
        assert_eq!(same_or(diff.into_iter(), "多位"), "多位");
        assert_eq!(same_or(strings(&["Chiptune", "Chiptune"]).into_iter(), "多种"), "Chiptune");
        assert_eq!(same_or(strings(&["Chiptune", "Trance"]).into_iter(), "多种"), "多种");
        // 首尾空白不影响「相同」判定。
        assert_eq!(same_or(strings(&[" xi ", "xi"]).into_iter(), "多位"), "xi");
    }
}

#[cfg(test)]
mod group_key_tests {
    use super::{audio_overlap, cluster_audio, group_root, BMS_AUDIO_OVERLAP_MIN};
    use crate::djmax::{DjmaxSong, PakRef};
    use crate::songdb::{audio_key, pinyin_sort_key, SongEntry, SongFormat};
    use std::path::{Path, PathBuf};

    fn base(path: &str, format: SongFormat) -> SongEntry {
        let title = "A.I";
        let file_stem = Path::new(path)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        SongEntry {
            path: PathBuf::from(path),
            ojm_path: PathBuf::new(),
            format,
            library: "DJMAX".into(),
            title: title.into(),
            title_sort: pinyin_sort_key(title).into_boxed_slice(),
            file_sort: file_stem.chars().collect::<Vec<char>>().into_boxed_slice(),
            file_stem,
            artist: "Forte Escape".into(),
            noter: String::new(),
            genre: "电子".into(),
            genre_display: "Techno".into(),
            bgm_key: String::new(),
            bpm: 138.0,
            levels: [11, 0, 0],
            durations_s: [146, 0, 0],
            sections: [true, false, false],
            encrypted: false,
            djmax: None,
        }
    }

    fn dj(path: &str, tag: &str, bgm: &str, pak: Option<&str>) -> SongEntry {
        let mut s = base(path, SongFormat::Djmax);
        s.bgm_key = bgm.into();
        s.djmax = Some(DjmaxSong {
            tag: tag.into(),
            key: 7,
            difficulty: "hd".into(),
            snd_dirs: Vec::new(),
            eyecatch: None,
            mini_eyecatch: None,
            pak: pak.map(|p| PakRef { path: PathBuf::from(p), chart: None, extra: Vec::new() }),
            eyecatch_pak: None,
            mini_eyecatch_pak: None,
        });
        s
    }

    /// `audio_key` 保证排序去重，正好是 `audio_overlap` 要求的输入形态。
    fn key(names: &[&str]) -> String {
        audio_key(names.iter().map(|s| s.to_string()))
    }

    #[test]
    fn audio_overlap_is_the_shared_part_of_the_smaller_list() {
        assert_eq!(audio_overlap("a|b|c", "a|b|c"), 1.0);
        // 一方多几个采样不该判成两首歌。
        assert_eq!(audio_overlap("a|b|c", "a|b|c|d|e"), 1.0);
        assert_eq!(audio_overlap("a|b|c|d|e", "a|b|c"), 1.0);
        let ten = key(&["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]);
        let eight = key(&["a", "b", "c", "d", "e", "f", "g", "h", "x", "y"]);
        assert_eq!(audio_overlap(&ten, &eight), 0.8);
        assert!(audio_overlap(&ten, &eight) >= BMS_AUDIO_OVERLAP_MIN);
        let seven = key(&["a", "b", "c", "d", "e", "f", "g", "x", "y", "z"]);
        assert_eq!(audio_overlap(&ten, &seven), 0.7);
        assert!(audio_overlap(&ten, &seven) < BMS_AUDIO_OVERLAP_MIN);
        assert_eq!(audio_overlap("a|b", "c|d"), 0.0);
        assert_eq!(audio_overlap("", "a"), 0.0);
    }

    #[test]
    fn bms_charts_group_when_keysounds_only_partly_overlap() {
        let root = PathBuf::from("D:/BMS");
        let full = key(&["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]);
        let variant = key(&["a", "b", "c", "d", "e", "f", "g", "h", "extra"]);
        let unrelated = key(&["kick", "snare", "hat", "ride", "tom"]);
        let entries = vec![
            (root.clone(), full.clone()),
            (root.clone(), variant.clone()),
            (root.clone(), unrelated),
            (PathBuf::from("D:/Other"), full),
        ];
        let ids = cluster_audio(&entries);
        assert_eq!(ids[0], ids[1], "different keysound lists still one song");
        assert_ne!(ids[0], ids[2], "unrelated keysounds stay separate");
        assert_ne!(ids[0], ids[3], "same list in another directory stays separate");
        assert_eq!(ids.len(), entries.len());
    }

    #[test]
    fn cluster_representative_does_not_drift() {
        // A~B 达标、B~C 达标，但 C 与组代表 A 不达标时不应被串进来。
        let root = PathBuf::from("D:/BMS");
        let a = key(&["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]);
        let b = key(&["a", "b", "c", "d", "e", "f", "g", "h", "i", "x"]);
        let c = key(&["a", "b", "c", "d", "e", "f", "g", "x", "y", "z"]);
        assert!(audio_overlap(&a, &b) >= BMS_AUDIO_OVERLAP_MIN);
        assert!(audio_overlap(&b, &c) >= BMS_AUDIO_OVERLAP_MIN);
        assert!(audio_overlap(&a, &c) < BMS_AUDIO_OVERLAP_MIN);
        let ids = cluster_audio(&[(root.clone(), a), (root.clone(), b), (root, c)]);
        assert_eq!(ids[0], ids[1]);
        assert_ne!(ids[0], ids[2]);
    }

    #[test]
    fn only_single_chart_formats_can_group() {
        assert!(base("D:/Music/x.ojn", SongFormat::Ojn).group_key().is_none());
        // BMS 没有任何 keysound 引用时无法判定「同一首歌」。
        assert!(base("D:/BMS/x.bms", SongFormat::Bms).group_key().is_none());
        let mut bms = base("D:/BMS/x.bms", SongFormat::Bms);
        bms.bgm_key = "a.ogg|b.ogg".into();
        assert_eq!(bms.group_key().as_deref(), Some("a.ogg|b.ogg"));
        let mut bmson = base("D:/BMS/x.bmson", SongFormat::Bmson);
        bmson.bgm_key = "a.ogg|b.ogg".into();
        assert_eq!(bmson.group_key(), bms.group_key());
    }

    #[test]
    fn djmax_groups_by_tag_even_when_keysounds_differ() {
        let hd = dj("D:/Songs/ai_7k.pt", "ai", "0-ai.ogg|a.ogg|b.ogg", None);
        let mx = dj("D:/Songs/ai_7kMX.pt", "ai", "0-ai.ogg|a.ogg", None);
        assert_ne!(hd.bgm_key, mx.bgm_key, "old rule would split these");
        assert_eq!(hd.group_key(), mx.group_key());
        assert_eq!(hd.group_key().as_deref(), Some("djmax:ai"));

        let other = dj("D:/Songs/ai_5k.pt", "other", "0-ai.ogg|a.ogg", None);
        assert_ne!(hd.group_key(), other.group_key());
        // 同 tag 不同曲包仍分开（分组根不同）。
        let pack_b = dj("D:/Other/ai_7k.pt", "ai", "0-ai.ogg|a.ogg", None);
        assert_eq!(hd.group_key(), pack_b.group_key());
        assert_ne!(group_root(&hd), group_root(&pack_b));
    }

    #[test]
    fn pak_charts_share_the_pack_root() {
        // pak 内谱面用的是虚拟路径（pak 目录 / 内部名）。
        let in_pak = dj("D:/Songs/Song/Music/ai_5k.pt", "ai", "x.ogg", Some("D:/Songs/ai.pak"));
        let on_disk = dj("D:/Songs/ai_7k.pt", "ai", "y.ogg", Some("D:/Songs/ai.pak"));
        assert_eq!(group_root(&in_pak), PathBuf::from("D:/Songs"));
        assert_eq!(group_root(&in_pak), group_root(&on_disk));
        assert_eq!(in_pak.group_key(), on_disk.group_key());
        assert!(group_root(&base("D:/BMS/x.bms", SongFormat::Bms)).ends_with("BMS"));
    }
}

#[cfg(test)]
mod bga_track_tests {
    use super::{BgaTrack, TrackEvent};

    fn event(image: Option<usize>, opacity: Option<f32>) -> TrackEvent {
        TrackEvent { time_ms: 0.0, layer: 0, image, opacity }
    }

    fn track(events: Vec<TrackEvent>) -> BgaTrack {
        BgaTrack {
            frames: Vec::new(),
            events,
            cursor: 0,
            active: [None; 4],
            opacity: [1.0; 4],
            #[cfg(windows)]
            video: None,
            djmax: None,
            gpu: None,
        }
    }

    #[test]
    fn no_events_or_opacity_only_events_are_empty() {
        assert!(track(vec![]).is_empty());
        assert!(track(vec![event(None, Some(0.5))]).is_empty());
    }

    #[test]
    fn an_image_event_makes_the_track_non_empty() {
        assert!(!track(vec![event(Some(0), None)]).is_empty());
        // An image event wins even when mixed with opacity-only events.
        assert!(!track(vec![event(None, Some(1.0)), event(Some(0), None)]).is_empty());
    }
}

#[cfg(test)]
mod pinned_tests {
    use super::{merge_pinned, Row};
    use crate::ojn::Difficulty;
    use std::collections::HashSet;

    fn row(song: usize, d: Difficulty) -> Row {
        Row { song, difficulty: d }
    }

    #[test]
    fn selected_outside_filter_goes_on_top_in_stable_order() {
        let d = Difficulty::Hard;
        let filtered = vec![row(1, d), row(3, d)];
        // 9 and 7 are outside the filter; 1 is already in it and must not be
        // duplicated. HashSet iteration is unordered, so 9 comes before 7
        // here only to prove the result is sorted, not by insertion order.
        let selected: HashSet<Row> = [row(9, d), row(1, d), row(7, d)].into_iter().collect();
        let (all, pinned_len) = merge_pinned(filtered.clone(), &selected);
        assert_eq!(pinned_len, 2);
        assert_eq!(all, vec![row(7, d), row(9, d), row(1, d), row(3, d)]);
        // The count shown in the UI is the filtered part only.
        assert_eq!(all.len() - pinned_len, filtered.len());
        assert!(all[..pinned_len].iter().all(|r| !filtered.contains(r)));
        assert_eq!(&all[pinned_len..], &filtered[..]);
    }

    #[test]
    fn difficulty_is_the_tie_breaker_and_no_pins_keeps_the_list_untouched() {
        let filtered = vec![
            row(2, Difficulty::Easy),
            row(2, Difficulty::Normal),
            row(4, Difficulty::Hard),
        ];
        let none: HashSet<Row> = HashSet::new();
        let (all, pinned_len) = merge_pinned(filtered.clone(), &none);
        assert_eq!(pinned_len, 0);
        assert_eq!(all, filtered);

        let selected: HashSet<Row> = [
            row(2, Difficulty::Hard),
            row(2, Difficulty::Easy),
            row(5, Difficulty::Normal),
        ]
        .into_iter()
        .collect();
        let (all, pinned_len) = merge_pinned(vec![row(4, Difficulty::Hard)], &selected);
        assert_eq!(pinned_len, 3);
        assert_eq!(
            all,
            vec![
                row(2, Difficulty::Easy),
                row(2, Difficulty::Hard),
                row(5, Difficulty::Normal),
                row(4, Difficulty::Hard),
            ]
        );
    }
}

#[cfg(test)]
mod group_range_tests {
    use super::{bpm_range_text, level_range_text};

    #[test]
    fn identical_levels_show_one_number() {
        assert_eq!(level_range_text(11, 11), "11");
        assert_eq!(level_range_text(0, 0), "0");
        assert_eq!(level_range_text(8, 12), "8~12");
    }

    #[test]
    fn identical_bpms_show_one_number() {
        assert_eq!(bpm_range_text(138.0, 138.0), "138.0");
        assert_eq!(bpm_range_text(120.0, 160.0), "120.0~160.0");
    }
}

#[cfg(test)]
mod djmax_bga_player_tests {
    use super::{gpu_quad, BgaTrack, DjmaxBgaPlayer, DjmaxSong, LEAD_IN_MS};
    use crate::djmax_bga::{BlendMode, Transform};
    use std::path::PathBuf;
    use std::sync::Arc;

    fn png_bytes() -> Vec<u8> {
        let mut img = image::RgbaImage::new(8, 8);
        for p in img.pixels_mut() {
            *p = image::Rgba([200, 60, 40, 255]);
        }
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn unpacked_bga_tree_produces_gpu_records() {
        // Layout made by unpacking `ai.pak`: `ai/song/ai/BGA/...`. The old
        // one-level `Song/<Tag>/BGA` search missed this, so `open()` returned
        // None and the song played with no BGA at all.
        let base = std::env::temp_dir().join(format!("o2mania_bga_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let bga = base.join("ai").join("song").join("ai").join("BGA");
        std::fs::create_dir_all(&bga).unwrap();
        let fix = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/real");
        for f in ["AI_ORG.vcq", "BG_8_1.vce", "Light.vce"] {
            std::fs::copy(fix.join(f), bga.join(f)).unwrap();
        }
        for n in [
            "img-10-0001.png", "img-10-0002.png", "img-10-0003.png", "img-10-0004.png",
            "img-8-0001.png",
        ] {
            std::fs::write(bga.join(n), png_bytes()).unwrap();
        }
        let chart = base.join("ai_7k.pt");
        std::fs::write(&chart, b"").unwrap();

        let dj = DjmaxSong {
            tag: "ai".into(), key: 7, difficulty: "hd".into(),
            snd_dirs: Vec::new(), eyecatch: None, mini_eyecatch: None,
            pak: None, eyecatch_pak: None, mini_eyecatch_pak: None,
        };
        let mut player = DjmaxBgaPlayer::open(&chart, &dj, Vec::new(), None)
            .expect("VCQ + clips resolve from the unpacked tree");
        // Frame 104 is the first clip event (bg_8_1.vce + light.vce).
        let frame = player.frame_at(104).expect("GPU BGA draw records");
        assert!(!frame.quads.is_empty(), "clip must produce draw records");
        assert!(!frame.sprites.is_empty(), "sprite must be resolved and published");
        assert_eq!(frame.sprites[0].w, 8);
        assert_eq!(frame.sprites[0].rgba.len(), 8 * 8 * 4);
        // Every record keeps four rotated vertices and four expanded UVs.
        for q in &frame.quads {
            assert_eq!(q.v.len(), 4);
            assert_eq!(q.uv.len(), 4);
            assert!(q.color[3] >= 0.0 && q.color[3] <= 1.0);
        }
        // Identical records reuse the exact same Arc: no re-decode, no
        // re-upload, and no CPU canvas composition on the render thread.
        assert!(Arc::ptr_eq(&frame, &player.frame_at(104).unwrap()));
        let mut track = BgaTrack::from_djmax(player);
        assert_eq!(track.layer(0).map(|(i, _)| i), Some(0));
        track.advance(LEAD_IN_MS);
        assert_eq!(track.layer(0).map(|(i, _)| i), Some(0));
        assert!(track.gpu_mode());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn gpu_quad_preserves_rotation_uv_and_blend_order() {
        // `0x45f15b` writes vertices in esi -> slot order 0,1,3,2:
        // x = origin.x + cos*qx - sin*qy, y = origin.y + sin*qx + c*qy.
        // `0x45f33e` expands (u0,v0,du,dv) into four UV slots.
        let mut t = Transform::default_at(0);
        t.origin = [400.0, 300.0];
        t.quad = [-400.0, -300.0, 400.0, -300.0, 400.0, 300.0, -400.0, 300.0];
        let q = gpu_quad(&t, Some(0));
        assert_eq!(q.v[0], [0.0, 0.0]);
        assert_eq!(q.v[1], [800.0, 0.0]);
        assert_eq!(q.v[3], [800.0, 600.0]);
        assert_eq!(q.v[2], [0.0, 600.0]);
        assert_eq!(q.uv, [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]]);
        assert_eq!(q.blend.src, BlendMode::ALPHA.src);
        assert_eq!(q.blend.dest, BlendMode::ALPHA.dest);
        // dv = -1 flips v; the four corners swap top/bottom.
        t.uv = [0.0, 1.0, 1.0, -1.0];
        assert_eq!(gpu_quad(&t, Some(0)).uv[0], [0.0, 1.0]);
        // Rotation is the per-frame animation: a 90-degree quad swaps axes.
        t.uv = [0.0, 0.0, 1.0, 1.0];
        t.quad = [-300.0, -200.0, 300.0, -200.0, 300.0, 200.0, -300.0, 200.0];
        t.rotation = 90.0;
        let turned = gpu_quad(&t, Some(0));
        assert!((turned.v[0][0] - 200.0).abs() < 0.01);
        assert!((turned.v[0][1] - 0.0).abs() < 0.01);
        // `0x45f23f` forces the imageless record's alpha byte to 0xff.
        let plain = gpu_quad(&t, None);
        assert_eq!(plain.alpha, 1.0);
        assert_eq!(plain.sprite, None);
        // (9,8) DESTCOLOR/INVDESTALPHA and (5,2) SRCALPHA/ONE are carried
        // unchanged; the GPU blender now evaluates them natively.
        t.blend = BlendMode { src: 9, dest: 8 };
        assert_eq!(gpu_quad(&t, Some(0)).blend.dest, 8);
        t.blend = BlendMode { src: 5, dest: 2 };
        assert_eq!(gpu_quad(&t, Some(0)).blend.src, 5);
    }

    #[test]
    fn default_covers_match_their_slots_and_stay_pointer_stable() {
        // The full fallback is exactly the 800x600 canvas used by DJMAX
        // Eyecatch crops; the small/medium one is its 80x80 centre crop.
        // Both must keep one Arc for the whole session: gfx::ensure_bga and
        // ensure_thumb only skip the resize + upload on ptr_eq, so a fresh
        // Arc per frame / per coverless song would defeat the cache.
        let big = super::default_cover();
        assert_eq!((big.w, big.h), (800, 600));
        assert_eq!(big.rgba.len(), 800 * 600 * 4);
        assert!(std::sync::Arc::ptr_eq(&big, &super::default_cover()));

        let thumb = super::default_cover_thumb();
        assert_eq!((thumb.w, thumb.h), (80, 80));
        assert_eq!(thumb.rgba.len(), 80 * 80 * 4);
        assert!(std::sync::Arc::ptr_eq(&thumb, &super::default_cover_thumb()));
        assert!(!std::sync::Arc::ptr_eq(&big, &thumb));

        // Large slot -> full artwork; small/medium -> thumbnail.
        assert!(std::sync::Arc::ptr_eq(
            &super::default_cover_for(false), &big
        ));
        assert!(std::sync::Arc::ptr_eq(
            &super::default_cover_for(true), &thumb
        ));
        assert_eq!(super::CoverSize::Large.use_thumbnail(), false);
        assert_eq!(super::CoverSize::Small.use_thumbnail(), true);
        assert_eq!(super::CoverSize::Medium.use_thumbnail(), true);
    }


}
