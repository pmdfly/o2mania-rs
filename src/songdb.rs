//! Song library scan. OJN files contribute the 300-byte header only, so a large
//! O2Jam `Music/` folder costs almost nothing; BMS/BME/BML files are small text
//! charts read in full at scan time; `.bmson` is a JSON chart whose sound
//! stems are sliced at play time.

use crate::bms::BmsFile;
use crate::bmson::BmsonFile;
use crate::djmax::{eyecatch_path, find_pak_resources, parse_stem, pick_eyecatch, scan_paks, snd_dirs, DjmaxDb, DjmaxSong, PakRef, PtFile};
use crate::pak::{PakArchive, PakEntry};
use crate::ojn::{Difficulty, OjnFile, OjnHeader, GENRE_COUNT};
use crate::vos::VosFile;
use std::borrow::Cow;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

/// BMS 的 `#GENRE` 是自由文本，流派复选却按 `OjnHeader::GENRES` 精确匹配。
/// 这张表与 `GENRES` 同序（定长由 `GENRE_COUNT` 在编译期钉死），给出每类
/// 中文名对应的常见英文写法，供入库时归一化，不做运行时别名查询。
const BMS_GENRE_ALIASES: [&[&str]; GENRE_COUNT] = [
    &["ballad"],                                            // 抒情
    &["rock"],                                              // 摇滚
    &["dance"],                                             // 舞曲
    &[                                                      // 电子
        "electronic", "electro", "techno", "trance", "house", "edm",
        "hardcore", "dnb", "drum and bass", "drum&bass", "dubstep",
        "breakbeat", "ambient", "synthwave", "gabber",
    ],
    &["hiphop", "hip-hop", "hip hop", "rap"],               // 嘻哈
    &["soul", "r&b", "rnb", "rhythm and blues"],            // 灵魂/R&B
    &["jazz"],                                              // 爵士
    &["funk"],                                              // 放克
    &["classical", "classic", "orchestral", "symphonic", "baroque"], // 古典
    &["ethnic", "folk", "world", "traditional"],            // 民族
    &[],                                                    // 其他：仅兜底
];

/// 把 BMS 流派文本归一到 `GENRES` 的 11 类：先与中文名精确相等（去首尾空白），
/// 否则小写后按 `GENRES` 顺序查英文别名子串、取第一个命中，其余归「其他」。
/// 返回值恒为 `GENRES` 内的字符串，与 OJN 的 `genre_name()` 同形，这样
/// `song_matches` 的精确匹配与列表显示都不必为 BMS 分叉。
pub fn bms_genre(raw: &str) -> &'static str {
    let text = raw.trim();
    if let Some(i) = OjnHeader::GENRES.iter().position(|&g| g == text) {
        return OjnHeader::GENRES[i];
    }
    let lower = text.to_lowercase();
    for (i, aliases) in BMS_GENRE_ALIASES.iter().enumerate() {
        if aliases.iter().any(|a| lower.contains(a)) {
            return OjnHeader::GENRES[i];
        }
    }
    OjnHeader::GENRES[GENRE_COUNT - 1] // 其他
}


/// Which parser produced this entry. `Play::new` dispatches on it.
/// `.bme` / `.bml` are folded into `Bms` (same parser); `.bmson` has its own
/// JSON parser but shares the "BMS" format checkbox and the single-chart UI.
/// DJMAX Online uses `PTFF` charts with keysounds unpacked from XIP2 paks.
/// VOS is a MIDI-derived chart whose keysounds are synthesised at load time.
/// `Song` is an audio file in a no-chart library, folded with the charts
/// generated from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SongFormat {
    Ojn,
    Bms,
    Bmson,
    Djmax,
    Vos,
    /// An audio file in a "no-chart song library". It is a virtual song: its
    /// playable .bms chart is generated on demand into assets/chart.
    Song,
}

/// Song-select format checkboxes, in display order.
pub const FORMAT_COUNT: usize = 5;
pub const FORMAT_NAMES: [&str; FORMAT_COUNT] = ["O2JAM", "BMS", "DJMAX", "VOS", "歌曲"];
/// Index of the first format whose parser is not implemented.
pub const FORMAT_IMPLEMENTED: usize = 5;

impl SongFormat {
    /// Index into `FORMAT_NAMES` / `SelectFilter::formats`.
    pub fn index(self) -> usize {
        match self {
            SongFormat::Ojn => 0,
            SongFormat::Bms | SongFormat::Bmson => 1,
            SongFormat::Djmax => 2,
            SongFormat::Vos => 3,
            SongFormat::Song => 4,
        }
    }

    /// One file is one chart: no EX/NM/HD difficulty sections to switch.
    pub fn is_single_chart(self) -> bool {
        self != SongFormat::Ojn
    }

    /// True for the virtual audio-only entries of no-chart song libraries.
    pub fn is_song(self) -> bool {
        self == SongFormat::Song
    }
}

/// GB2312 一级汉字按拼音排序：这张边界表以 GBK 区位码 `(高位-0xA0)*100 +
/// (低位-0xA0)` 给出每个声母的起点，最后一项是 Z 段终点（5590 起为二级
/// 汉字，不按拼音排）。与 pypinyin 逐个核对吻合率 99.5%（差的是多音字）。
pub const PINYIN_BOUNDS: [i32; 24] = [
    1601, 1637, 1833, 2078, 2274, 2302, 2433, 2594, 2787, 3106, 3212, 3472,
    3635, 3722, 3730, 3858, 4027, 4086, 4390, 4558, 4684, 4925, 5249, 5590,
];
pub const PINYIN_INITIALS: &[u8; 23] = b"ABCDEFGHJKLMNOPQRSTWXYZ";

/// 首字脚本分类，顺序与选曲页第一层锚点 `# 0 中 英 日 韩` 完全一致：
/// 0 标点/其它、1 数字、2 汉字、3 英文、4 假名、5 谚文。
/// 排序键与 jump_key 共用它，列表分组和锚点分类就不会各判各的。
pub fn title_rank(c: char) -> u8 {
    let u = c as u32;
    if matches!(u, 0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9D) {
        return 4;
    }
    if matches!(
        u,
        0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F
            | 0xAC00..=0xD7A3 | 0xD7B0..=0xD7FF | 0xFFA0..=0xFFDC
    ) {
        return 5;
    }
    if matches!(u, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF
        | 0x20000..=0x2FA1F) {
        return 2;
    }
    if c.is_ascii_alphabetic() {
        return 3;
    }
    if c.is_ascii_digit() {
        return 1;
    }
    0
}

/// 每个字符的排序键：高位是 `title_rank`，低位是该脚本内的次序。于是
/// 逐字符比较自然得到 符号→数字→中文→英文→日文→韩文 的分段，中文段内
/// 仍按 GB2312 区位码（拼音）排。GB2312 一级之外的汉字排在拼音段之后，
/// 其余脚本用小写码点，所有低位都 < 2^24。
pub fn pinyin_sort_char(c: char) -> u32 {
    let rank = title_rank(c) as u32;
    let low = if rank == 2 {
        let mut src = [0u8; 4];
        let s = c.encode_utf8(&mut src);
        let mut dst = [0u8; 32];
        let (_, _, written, unmappable) =
            encoding_rs::GBK.new_encoder().encode_from_utf8(s, &mut dst, true);
        let code = if !unmappable && written == 2 {
            (dst[0] as i32 - 0xA0) * 100 + (dst[1] as i32 - 0xA0)
        } else {
            -1
        };
        if (PINYIN_BOUNDS[0]..PINYIN_BOUNDS[23]).contains(&code) {
            code as u32
        } else {
            0x1_0000 + c as u32
        }
    } else {
        c.to_ascii_lowercase() as u32
    };
    (rank << 24) | (low & 0x00FF_FFFF)
}

/// 歌曲名排序时忽略开头的 `[...]` 标签（碟名 / 版本 / 难度标记），连同其后
/// 的空白一起跳过；可连续剥离多个前缀。只有以 `[` 开头且找得到 `]` 才算
/// 标签，未闭合的方括号按普通字符处理。返回原串切片，不分配。
pub fn title_sort_text(title: &str) -> &str {
    let mut s = title;
    while s.starts_with('[') {
        let Some(i) = s.find(']') else { break };
        s = s[i + 1..].trim_start();
    }
    s
}

/// 歌曲名排序键：先剥离开头的方括号标签，再逐字符映射。`title_sort` 与
/// 快速跳转的首字分类都必须经这里，否则锚点会与列表顺序错位。
pub fn pinyin_sort_key(s: &str) -> Vec<u32> {
    title_sort_text(s).chars().map(pinyin_sort_char).collect()
}

#[derive(Debug, Clone)]
pub struct SongEntry {
    pub path: PathBuf,
    /// Empty for BMS: its keysounds are the `#WAVxx` files next to the chart,
    /// not a single paired OJM container.
    pub ojm_path: PathBuf,
    pub format: SongFormat,
    /// Name of the library this song came from (shown in the song list).
    pub library: String,
    pub title: String,
    /// 预计算的歌曲名拼音排序键；Title 排序直接比较两个切片，不再每帧重算。
    pub title_sort: Box<[u32]>,
    /// 预计算的主文件名（不含扩展名），供 File 排序、文件名搜索与跳转使用；
    /// 列表显示走 `display_filename()`，所有格式都带扩展名。
    pub file_stem: String,
    /// 文件名的字符序列；natural_cmp 直接在它上面跑，不再每次比较 collect。
    pub file_sort: Box<[char]>,
    pub artist: String,
    pub noter: String,
    /// 流派复选的筛选用值：OJN 是表内中文名，BMS 经 `bms_genre` 归一到同一张表。
    pub genre: String,
    /// 歌曲信息里显示的流派文本，按谱面文件原样记录；BMS 的 `#GENRE` 是自由
    /// 文本，不能让筛选归一化改写它。OJN 与 `genre` 相同。
    pub genre_display: String,
    /// 该谱面引用的音频资源清单（规范化文件名排序去重后拼接）。
    /// BMS 的 keysounds 与 bmson 的 stem 就是背景音乐本身；引用同一批音频
    /// 文件的谱面视为「使用相同背景音乐」。OJN 不参与聚合，留空。
    pub bgm_key: String,
    pub bpm: f32,
    pub levels: [u16; 3],
    pub durations_s: [u32; 3],
    pub sections: [bool; 3],
    pub encrypted: bool,
    /// DJMAX Online only: tag, key count, difficulty and resource directories.
    /// `None` for OJN / BMS / BMSON / VOS.
    pub djmax: Option<DjmaxSong>,
}

/// Group key shared by a virtual song-library entry and every chart generated
/// from it: the normalised source-audio path. `assign_group_keys` computes the
/// same key from a generated chart's `#WAV01` declaration, so the charts still
/// fold together when the virtual entry itself is hidden from the list.
pub fn song_group_key(audio: &Path) -> String {
    format!("song:{}", audio.to_string_lossy().to_ascii_lowercase().replace('\\', "/"))
}

impl SongEntry {
    pub fn level(&self, d: Difficulty) -> u16 {
        self.levels[d.index()]
    }

    pub fn has(&self, d: Difficulty) -> bool {
        self.sections[d.index()]
    }

    /// 排序 / 跳转锚点 / 文件名搜索用的主文件名，不含扩展名。
    /// 显示口径与它分开，内部结构不要被显示口径牵动。
    pub fn file_stem(&self) -> &str {
        &self.file_stem
    }

    /// 歌曲信息里显示的「文件名」：所有格式统一显示完整文件名（含扩展名），
    /// 同目录混用 `.bms` / `.bme` / `.bml` / `.bmson` 时也能逐张区分。
    /// File 排序、文件名搜索与跳转锚点仍用 `file_stem()`，不含扩展名。
    pub fn display_filename(&self) -> Cow<'_, str> {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default()
    }

    /// 该难度的曲长（秒），用于列表显示。
    pub fn duration_s(&self, d: Difficulty) -> u32 {
        self.durations_s[d.index()]
    }

    /// 按歌曲名排序时判定「同一首歌」的依据；`None` 表示不参与聚合。
    ///
    /// BMS / bmson 返回规范化的 keysound 清单，供分组时做**重叠度比较**，
    /// 不要求两张谱面引用的音频文件完全相同。DJMAX 返回 `djmax:<tag>`：
    /// 同一首歌的 5K / 7K、EZ~SC 谱面共享 `di.dat` 的 tag，但各自的 OGG
    /// 引用表可以不同（真实曲包里 HD 是 249 个音源、MX 是 207 个），按清单
    /// 会把它们拆成几组。OJN 一个文件已是一首歌，不参与，以免扁平的
    /// Music 目录被整包并成一组。无谱面歌曲返回 `song:` + 规范化源音频
    /// 路径，生成谱面由 `assign_group_keys` 用同一个键折叠回该歌曲。
    pub fn group_key(&self) -> Option<String> {
        match self.format {
            // One file is one self-contained song for OJN and VOS; grouping
            // either would flatten the library into one entry.
            SongFormat::Ojn | SongFormat::Vos => None,
            // The virtual song and every chart generated from it must fold
            // into one group; `assign_group_keys` uses the same key helper.
            SongFormat::Song => Some(song_group_key(&self.path)),
            SongFormat::Bms | SongFormat::Bmson => {
                (!self.bgm_key.is_empty()).then(|| self.bgm_key.clone())
            }
            SongFormat::Djmax => self
                .djmax
                .as_ref()
                .map(|d| format!("djmax:{}", d.tag.to_ascii_lowercase())),
        }
    }
}

/// 把谱面引用的音频文件名规范化成可比较的「背景音乐」标识：
/// 统一斜杠、只取文件名、小写、排序去重用 `|` 拼起来。
/// 目录里 `sub\x.ogg` 与 `sub/x.ogg` 是同一个音源，不该被判成两首歌。
pub fn audio_key(names: impl IntoIterator<Item = String>) -> String {
    let mut v: Vec<String> = names
        .into_iter()
        .map(|n| {
            n.replace('\\', "/")
                .rsplit('/')
                .next()
                .unwrap_or("")
                .trim()
                .to_lowercase()
        })
        .filter(|s| !s.is_empty())
        .collect();
    v.sort_unstable();
    v.dedup();
    v.join("|")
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
    let ojn = OjnFile::load_header(path).ok()?;
    let h = &ojn.header;
    let mut sections = [false; 3];
    for d in Difficulty::ALL {
        sections[d.index()] = h.has_section(d) || h.note_counts[d.index()] > 0;
    }
    let title = if h.title.is_empty() {
        path.file_stem()?.to_string_lossy().into_owned()
    } else {
        h.title.clone()
    };
    let file_stem = path
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let title_sort = pinyin_sort_key(&title).into_boxed_slice();
    let file_sort = file_stem.chars().collect::<Vec<char>>().into_boxed_slice();
    Some(SongEntry {
        path: path.to_path_buf(),
        ojm_path: resolve_ojm(path, &h.ojm_file),
        format: SongFormat::Ojn,
        library: library.to_string(),
        title_sort,
        file_stem,
        file_sort,
        title,
        artist: h.artist.clone(),
        noter: h.noter.clone(),
        genre: h.genre_name().to_string(),
        genre_display: h.genre_name().to_string(),
        bpm: h.bpm,
        levels: h.levels,
        durations_s: h.durations_s,
        sections,
        encrypted: ojn.encrypted,
        bgm_key: String::new(),
        djmax: None,
    })
}

fn from_bms_file(path: &Path, library: &str, scan: bool) -> Option<SongEntry> {
    let bms = if scan { BmsFile::load_scan(path) } else { BmsFile::load_fixed(path) }.ok()?;
    if !bms.has_notes() {
        return None;
    }
    let file_stem = path
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let title = if bms.title.is_empty() {
        file_stem.clone()
    } else {
        bms.title.clone()
    };
    let title_sort = pinyin_sort_key(&title).into_boxed_slice();
    let file_sort = file_stem.chars().collect::<Vec<char>>().into_boxed_slice();
    let duration_s = bms.estimate_duration_s();
    Some(SongEntry {
        path: path.to_path_buf(),
        ojm_path: PathBuf::new(),
        format: SongFormat::Bms,
        library: library.to_string(),
        title_sort,
        file_stem,
        file_sort,
        title,
        artist: bms.artist.clone(),
        noter: String::new(),
        genre: bms_genre(&bms.genre).to_string(),
        genre_display: bms.genre.clone(),
        bpm: bms.bpm,
        // A BMS file is one chart: only the first difficulty slot exists.
        // `#DEGREE` is O2Mania's own degree column; use it when PLAYLEVEL is 0.
        levels: [if bms.level != 0 { bms.level } else { bms.degree.unwrap_or(0) }, 0, 0],
        durations_s: [duration_s, 0, 0],
        sections: [true, false, false],
        encrypted: false,
        bgm_key: audio_key(bms.wavs.values().cloned()),
        djmax: None,
    })
}

fn from_bmson_file(path: &Path, library: &str, scan: bool) -> Option<SongEntry> {
    let file = if scan { BmsonFile::load_scan(path) } else { BmsonFile::load_fixed(path) }.ok()?;
    if file.sound_channels.is_empty() {
        return None;
    }
    let file_stem = path
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let title = if file.title.is_empty() {
        file_stem.clone()
    } else {
        file.title.clone()
    };
    Some(SongEntry {
        path: path.to_path_buf(),
        ojm_path: PathBuf::new(),
        format: SongFormat::Bmson,
        library: library.to_string(),
        title_sort: pinyin_sort_key(&title).into_boxed_slice(),
        file_sort: file_stem.chars().collect::<Vec<char>>().into_boxed_slice(),
        file_stem,
        title,
        artist: file.artist.clone(),
        noter: String::new(),
        genre: bms_genre(&file.genre).to_string(),
        genre_display: file.genre.clone(),
        bpm: file.init_bpm,
        levels: [file.level, 0, 0],
        durations_s: [file.estimate_duration_s(), 0, 0],
        sections: [true, false, false],
        encrypted: false,
        bgm_key: audio_key(file.sound_channels.iter().map(|c| c.name.clone())),
        djmax: None,
    })
}


/// DJMAX Online: one `.pt` is one chart (one key count, one difficulty).
/// Title / composer / genre / level come from the song table, not from the
/// chart: the original keeps them in a server-side database whose client copy
/// is `Song/DiscStock.csv` (trimmed and shipped as `assets/di.csv` here).
/// Without it the tag is shown as the title and level is 0.
fn from_pt_file(
    path: &Path,
    library: &str,
    db: &DjmaxDb,
    paks: &[(PathBuf, PakArchive)],
    scan: bool,
) -> Option<SongEntry> {
    let pt = if scan { PtFile::load_scan(path) } else { PtFile::load(path) }.ok()?;
    let file_stem = path
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let stem = parse_stem(&file_stem);
    // Real packs (e.g. `ai.pak` + `ai_7k.pt`) keep the chart outside the
    // archive and the keysounds / Eyecatch inside it. A chart that no pak
    // can supply resources for is a stray extraction: the client shipped
    // charts and keysounds together, so it would play silently. Hide it.
    let (pak, eyecatch_pak, mini_eyecatch_pak) =
        find_pak_resources(paks, &stem.tag, &stem.difficulty);
    let pak = pak?;
    make_pt_entry(path, file_stem, &pt, library, db, dir, Some(pak), eyecatch_pak, mini_eyecatch_pak)
}

/// Build one SongEntry from a parsed PTFF chart, whether the bytes came from
/// a plain `.pt` file or from an entry inside a XIP2 pak.
fn make_pt_entry(
    path: &Path,
    file_stem: String,
    pt: &PtFile,
    library: &str,
    db: &DjmaxDb,
    dir: &Path,
    pak: Option<PakRef>,
    eyecatch_pak: Option<String>,
    mini_eyecatch_pak: Option<String>,
) -> Option<SongEntry> {
    if !pt.has_notes() {
        return None;
    }
    let stem = parse_stem(&file_stem);
    let meta = db.get(&stem.tag);
    let title = meta
        .map(|m| m.title_display())
        .unwrap_or_else(|| stem.tag.replace('_', " "));

    let resources = snd_dirs(dir, &stem.tag);
    let dj = DjmaxSong {
        tag: stem.tag.clone(),
        key: stem.key,
        difficulty: stem.difficulty.clone(),
        snd_dirs: resources,
        eyecatch: eyecatch_path(dir, &stem.tag, false),
        mini_eyecatch: eyecatch_path(dir, &stem.tag, true),
        pak,
        eyecatch_pak,
        mini_eyecatch_pak,
    };
    let duration_s = meta.map_or_else(
        || (pt.time_at(pt.tick_end()) / 1000.0).ceil() as u32,
        |m| m.play_time_s,
    );
    let level = meta.map_or(0, |m| m.level(stem.key, &stem.difficulty));
    let genre_display = meta.map_or_else(String::new, |m| m.genre.clone());
    Some(SongEntry {
        path: path.to_path_buf(),
        ojm_path: PathBuf::new(),
        format: SongFormat::Djmax,
        library: library.to_string(),
        title_sort: pinyin_sort_key(&title).into_boxed_slice(),
        file_sort: file_stem.chars().collect::<Vec<char>>().into_boxed_slice(),
        file_stem,
        title,
        artist: meta.map_or_else(String::new, |m| m.composer.clone()),
        noter: String::new(),
        genre: bms_genre(&genre_display).to_string(),
        genre_display,
        bgm_key: pt.bgm_key(),
        bpm: match meta.map(|m| m.bpm) {
            Some(b) if b > 0.0 => b,
            _ => pt.initial_bpm(),
        },
        levels: [level, 0, 0],
        durations_s: [duration_s, 0, 0],
        sections: [true, false, false],
        encrypted: false,
        djmax: Some(dj),
    })
}

/// A `.pt` chart stored inside a XIP2 pak. Its virtual path mirrors the pak's
/// internal name so sorting / filename search / favourites keep working, while
/// `DjmaxSong::pak` carries the real archive path for playback.
fn from_pak_pt(
    pak_path: &Path,
    pak: &PakArchive,
    entry: &PakEntry,
    library: &str,
    db: &DjmaxDb,
    paks: &[(PathBuf, PakArchive)],
    scan: bool,
) -> Option<SongEntry> {
    let bytes = pak.read(entry).ok()?;
    let pt = if scan { PtFile::from_bytes_scan(&bytes) } else { PtFile::from_bytes(&bytes) }.ok()?;
    let internal = entry.name.replace('\\', "/");
    let file_name = internal.rsplit('/').next().unwrap_or(&internal);
    let file_stem = file_name.strip_suffix(".pt")
        .or_else(|| file_name.strip_suffix(".PT"))
        .unwrap_or(file_name)
        .to_string();
    let virtual_path = pak_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(&internal);
    let dir = virtual_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = parse_stem(&file_stem);
    // A chart can live in one pak while its keysounds / artwork sit in a
    // numbered sibling (`<tag>_0001.pak`). Collect those too, excluding the
    // archive the chart itself came from.
    let (siblings, eye_multi, mini_multi) =
        find_pak_resources(paks, &stem.tag, &stem.difficulty);
    let mut extra: Vec<PathBuf> = siblings
        .map(|r| std::iter::once(r.path).chain(r.extra).collect::<Vec<_>>())
        .unwrap_or_default();
    extra.retain(|p| p.as_path() != pak_path);
    let mut seen = std::collections::HashSet::new();
    extra.retain(|p| seen.insert(p.to_path_buf()));
    let eyecatch = eye_multi.or_else(|| pick_eyecatch(pak, &stem.tag, &stem.difficulty, false));
    let mini_eyecatch =
        mini_multi.or_else(|| pick_eyecatch(pak, &stem.tag, &stem.difficulty, true));
    make_pt_entry(
        &virtual_path,
        file_stem,
        &pt,
        library,
        db,
        dir,
        Some(PakRef {
            path: pak_path.to_path_buf(),
            chart: Some(entry.name.clone()),
            extra,
        }),
        eyecatch,
        mini_eyecatch,
    )
}

/// VOS: one file carries its own metadata, 17 channels of notes and the SMF
/// tempo map. Unlike DJMAX there is no external resource directory to match,
/// so every `.vos` in a library is directly playable.
fn from_vos_file(path: &Path, library: &str, scan: bool) -> Option<SongEntry> {
    let vos = if scan { VosFile::load_scan(path) } else { VosFile::load(path) }.ok()?;
    let file_stem = path
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let title = if vos.title.is_empty() {
        file_stem.clone()
    } else {
        vos.title.clone()
    };
    let duration_s = (vos.duration_ms() / 1000.0).ceil() as u32;
    Some(SongEntry {
        path: path.to_path_buf(),
        ojm_path: PathBuf::new(),
        format: SongFormat::Vos,
        library: library.to_string(),
        title_sort: pinyin_sort_key(&title).into_boxed_slice(),
        file_sort: file_stem.chars().collect::<Vec<char>>().into_boxed_slice(),
        file_stem,
        title,
        artist: vos.artist.clone(),
        noter: vos.noter.clone(),
        genre: bms_genre(&vos.genre).to_string(),
        genre_display: vos.genre.clone(),
        bgm_key: String::new(),
        bpm: vos.bpm(),
        levels: [vos.level, 0, 0],
        durations_s: [duration_s, 0, 0],
        sections: [true, false, false],
        encrypted: false,
        djmax: None,
    })
}

/// One directory entry -> its song. Split out of `walk` so the top level can
/// hand each entry (subdirectory or file) to an independent worker.
/// `scan=true` uses the note-less scan entries; `false` is the full parse,
/// used only by the scan-equivalence tests to prove both produce the same
/// `SongEntry`.
fn song_from_path(
    p: &Path,
    library: &str,
    db: &DjmaxDb,
    paks: &[(PathBuf, PakArchive)],
    song_lib: bool,
    scan: bool,
) -> Option<SongEntry> {
    let e = p.extension().and_then(|x| x.to_str())?;
    if e.eq_ignore_ascii_case("ojn") {
        from_file(p, library)
    } else if e.eq_ignore_ascii_case("bms")
        || e.eq_ignore_ascii_case("bme")
        || e.eq_ignore_ascii_case("bml")
    {
        from_bms_file(p, library, scan)
    } else if e.eq_ignore_ascii_case("bmson") {
        from_bmson_file(p, library, scan)
    } else if e.eq_ignore_ascii_case("pt") {
        from_pt_file(p, library, db, paks, scan)
    } else if e.eq_ignore_ascii_case("vos") || e.eq_ignore_ascii_case("vow") {
        // `.vow` is VOS Creator's own output (VOS022 / VOS006);
        // the game reads both extensions from Album/.
        from_vos_file(p, library, scan)
    } else if song_lib {
        // The headless core has no rodio decoder and never scans song libs.
        #[cfg(feature = "game")]
        {
            if crate::tags::is_song_audio(p) {
                return crate::tags::song_entry(p, library);
            }
        }
        None
    } else {
        None
    }
}

struct WalkJob {
    /// Discovery order, so the result is independent of worker completion.
    seq: usize,
    path: PathBuf,
    depth: usize,
}

/// Every directory entry is an independent job on a shared queue, so nested
/// subdirectories are discovered *while* other workers are busy instead of
/// being recursed into serially by the worker that found them. `active` +
/// `Condvar` keep a worker alive while another one may still push children:
/// with only one top-level folder the initial queue would otherwise look
/// empty to the other workers and the whole tree would stay single-threaded.
/// Results carry their discovery sequence; `collect_songs` sorts by title.
fn walk_parallel(
    dir: &Path,
    library: &str,
    db: &DjmaxDb,
    paks: &[(PathBuf, PakArchive)],
    song_lib: bool,
    out: &mut Vec<SongEntry>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let items: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    if items.is_empty() { return }
    // Song libraries recurse 32 levels deep (deep music folders are real);
    // chart libraries keep the old bound of 4.
    let depth_cap = if song_lib { 32 } else { 4 };
    let workers = std::thread::available_parallelism()
        .map(|n| n.get()).unwrap_or(1);
    let shared = Mutex::new((VecDeque::from(
        items.into_iter().enumerate().map(|(seq, path)| WalkJob { seq, path, depth: 1 })
            .collect::<Vec<_>>()), 0usize));
    let cv = Condvar::new();
    let next_seq = AtomicUsize::new(shared.lock().unwrap().0.len());
    let found: Mutex<Vec<(usize, Vec<SongEntry>)>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let shared = &shared;
            let cv = &cv;
            let next_seq = &next_seq;
            let found = &found;
            scope.spawn(move || loop {
                let job = {
                    let mut g = shared.lock().unwrap();
                    loop {
                        if let Some(j) = g.0.pop_front() {
                            g.1 += 1;
                            break Some(j);
                        }
                        if g.1 == 0 { break None }
                        // Another worker may yet push children; sleep until
                        // it notifies instead of quitting on an empty queue.
                        g = cv.wait(g).unwrap();
                    }
                };
                let Some(job) = job else { return };
                let mut local = Vec::new();
                if job.depth <= depth_cap && job.path.is_dir() {
                    if let Ok(rd) = std::fs::read_dir(&job.path) {
                        let children: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
                        let mut g = shared.lock().unwrap();
                        for path in children {
                            g.0.push_back(WalkJob {
                                seq: next_seq.fetch_add(1, Ordering::Relaxed),
                                path,
                                depth: job.depth + 1,
                            });
                        }
                        drop(g);
                        cv.notify_all();
                    }
                } else if job.depth <= depth_cap {
                    if let Some(song) = song_from_path(&job.path, library, db, paks, song_lib, true) {
                        local.push(song);
                    }
                }
                if !local.is_empty() {
                    found.lock().unwrap().push((job.seq, local));
                }
                {
                    let mut g = shared.lock().unwrap();
                    g.1 -= 1;
                }
                cv.notify_all();
            });
        }
    });
    let mut found = found.into_inner().unwrap_or_default();
    found.sort_by_key(|x| x.0);
    for (_, part) in found { out.extend(part); }
}

/// Run `f` over independent jobs with a shared queue instead of static
/// chunks: a worker claims one job at a time, so a few slow entries cannot
/// leave the other cores idle. Results come back in input order.
pub fn parallel_jobs<T: Send, R: Send, F: Fn(&T) -> R + Sync>(jobs: Vec<T>, f: F) -> Vec<R> {
    let n = jobs.len();
    if n == 0 { return Vec::new() }
    let workers = std::thread::available_parallelism()
        .map(|x| x.get()).unwrap_or(1).min(n);
    let queue = Mutex::new(VecDeque::from(
        jobs.into_iter().enumerate().collect::<Vec<(usize, T)>>()));
    let slots: Vec<Mutex<Option<R>>> = (0..n).map(|_| Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let queue = &queue;
            let slots = &slots;
            let f = &f;
            scope.spawn(move || loop {
                let Some((i, job)) = queue.lock().unwrap().pop_front() else { return };
                let r = f(&job);
                *slots[i].lock().unwrap() = Some(r);
            });
        }
    });
    slots.into_iter()
        .map(|m| m.into_inner().unwrap_or_default().expect("job result"))
        .collect()
}

/// One-off profiling result. `pak_prep_ms` is the whole "read every pak into
/// memory + parse its index + load/merge the DJMAX song tables" setup; `total_ms`
/// is the complete scan including the directory walk and every `.pt` parse.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScanTiming {
    pub pak_prep_ms: f64,
    pub total_ms: f64,
}

pub fn scan(dir: &Path, library: &str, song_lib: bool) -> Vec<SongEntry> {
    scan_impl(dir, library, song_lib, false).0
}

/// One-off measurement entry point. Production `scan` passes `timed=false`,
/// so no clock read happens on the normal path.
pub fn scan_timed(dir: &Path, library: &str, song_lib: bool) -> (Vec<SongEntry>, ScanTiming) {
    let (songs, t) = scan_impl(dir, library, song_lib, true);
    (songs, t.unwrap_or_default())
}

fn scan_impl(dir: &Path, library: &str, song_lib: bool, timed: bool)
    -> (Vec<SongEntry>, Option<ScanTiming>)
{
    let t0 = timed.then(std::time::Instant::now);
    let mut songs = Vec::new();
    // A song library has no paks or DJMAX tables; skip that setup entirely.
    let paks = if song_lib { Vec::new() } else { scan_paks(dir) };
    let db = if song_lib { DjmaxDb::default() } else { DjmaxDb::load_near_with(dir, &paks) };
    let pak_prep_ms = t0.map(|t| t.elapsed().as_secs_f64() * 1000.0);
    walk_parallel(dir, library, &db, &paks, song_lib, &mut songs);
    // XIP2 paks are read in place, exactly like the original client: every
    // `.pt` inside becomes a playable song without unpacking anything. Each
    // entry is independent, so parse them on bounded workers; the directory
    // walk above and the collect_songs library loop are parallel too.
    let pt_jobs: Vec<(&std::path::PathBuf, &crate::pak::PakArchive, &crate::pak::PakEntry)> =
        paks.iter()
            .flat_map(|(path, pak)| pak.entries.iter()
                .filter(|e| e.name.to_ascii_lowercase().ends_with(".pt"))
                .map(move |e| (path, pak, e)))
            .collect();
    let found = parallel_jobs(pt_jobs, |&(path, pak, e)| {
        from_pak_pt(path.as_path(), pak, e, library, &db, &paks, true)
    });
    songs.extend(found.into_iter().flatten());
    let timing = t0.map(|t| ScanTiming {
        pak_prep_ms: pak_prep_ms.unwrap_or(0.0),
        total_ms: t.elapsed().as_secs_f64() * 1000.0,
    });
    (songs, timing)
}


/// One-off measurement of how much of a rescan is the pak preparation step.
/// Run with `cargo test --no-default-features scan_paks_share_report -- --nocapture`.
/// It is a measurement, not an assertion: fixture paks are small, so the share
/// here is a lower bound on a real DJMAX library.
#[cfg(test)]
mod scan_paks_share_report {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn measure_pak_prep_share() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        for rel in ["real", "discstock_pak", "multipak", ""] {
            let dir = if rel.is_empty() { base.clone() } else { base.join(rel) };
            if !dir.is_dir() { continue; }
            let (songs, t) = scan_timed(&dir, "timing", false);
            let share = if t.total_ms > 0.0 { t.pak_prep_ms / t.total_ms * 100.0 } else { 0.0 };
            eprintln!(
                "SCAN_TIMING dir={} pak_prep_ms={:.3} total_ms={:.3} share={:.1}% songs={}",
                rel, t.pak_prep_ms, t.total_ms, share, songs.len());
        }
    }
}

/// The song-list scan must produce exactly the same `SongEntry` as a full
/// parse, even though scan-only retains no note objects. Every format with a
/// fixture is checked against its own full parse.
#[cfg(test)]
mod scan_only_equivalence {
    use super::*;
    use crate::djmax::scan_paks;
    use std::path::PathBuf;

    fn fixture(rel: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(rel)
    }

    fn same(path: &Path, db: &DjmaxDb, paks: &[(PathBuf, PakArchive)], song_lib: bool) {
        let full = song_from_path(path, "eq", db, paks, song_lib, false);
        let scan = song_from_path(path, "eq", db, paks, song_lib, true);
        assert_eq!(format!("{full:?}"), format!("{scan:?}"), "{}", path.display());
    }

    #[test]
    fn vos_and_ojn_are_identical() {
        let db = DjmaxDb::default();
        let paks = Vec::new();
        for rel in [
            "example.vos",
            "example_rank.vos",
            "example_tempo.vos",
            "example_vos006.vos",
            "example_vos022.vos",
            "real_vos/Contra.vos",
            "real_vos/salamander(沙罗曼蛇)super ver.vos",
        ] {
            let path = fixture(rel);
            if path.is_file() {
                same(&path, &db, &paks, false);
            }
        }
        let ojn = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("assets/songs/london_bridge/london_bridge.ojn");
        if ojn.is_file() {
            same(&ojn, &db, &paks, false);
        }
    }

    #[test]
    fn pt_on_disk_is_identical() {
        let dir = fixture("real");
        let paks = scan_paks(&dir);
        let db = DjmaxDb::load_near_with(&dir, &paks);
        for name in ["ai_5k.pt", "ai_5kMX.pt", "ai_7k.pt", "ai_7kMX.pt"] {
            let path = dir.join(name);
            if path.is_file() {
                same(&path, &db, &paks, false);
            }
        }
    }

    #[test]
    fn pt_inside_pak_is_identical() {
        let dir = fixture("discstock_pak");
        let paks = scan_paks(&dir);
        let db = DjmaxDb::load_near_with(&dir, &paks);
        for (path, pak) in &paks {
            for e in pak.entries.iter().filter(|e| e.name.to_ascii_lowercase().ends_with(".pt")) {
                let full = from_pak_pt(path, pak, e, "eq", &db, &paks, false);
                let scan = from_pak_pt(path, pak, e, "eq", &db, &paks, true);
                assert_eq!(format!("{full:?}"), format!("{scan:?}"), "{} / {}", path.display(), e.name);
            }
        }
    }

    /// BMS / bmson fixtures live in memory in the other test files; write the
    /// same minimal shapes to a temp file so both parse paths see real bytes.
    #[test]
    fn bms_and_bmson_are_identical() {
        let db = DjmaxDb::default();
        let paks = Vec::new();
        let dir = std::env::temp_dir().join("o2mania_scan_eq");
        let _ = std::fs::create_dir_all(&dir);
        let bms = dir.join("eq.bms");
        let bmson = dir.join("eq.bmson");
        std::fs::write(&bms,
            "#TITLE Scan Eq\n#ARTIST A\n#GENRE Test\n#BPM 140\n#PLAYLEVEL 3\n#WAV01 a.ogg\n#BPM01 180\n#00111:01\n#00203:80\n#00308:0101\n").unwrap();
        std::fs::write(&bmson, r#"{"version":"1.0.0","info":{"title":"Scan Eq","artist":"A","genre":"Test","level":3,"init_bpm":140.0,"resolution":240},"sound_channels":[{"name":"a.ogg","notes":[{"x":0,"y":0,"c":false},{"x":1,"y":960,"l":240,"c":false}]}],"bpm_events":[{"y":480,"bpm":180.0}],"lines":[{"y":0},{"y":960}]}"#).unwrap();
        same(&bms, &db, &paks, false);
        same(&bmson, &db, &paks, false);
        // `#BPMxx` declared AFTER the channel-08 message that references it:
        // scan_changes stores the raw object value and resolves bpm_defs only
        // when the duration is requested, exactly like the full parse.
        let late = dir.join("eq_late_bpm.bms");
        std::fs::write(&late,
            "#TITLE Late Bpm\n#BPM 140\n#PLAYLEVEL 3\n#WAV01 a.ogg\n#00111:01\n#00308:0101\n#BPM01 180\n").unwrap();
        same(&late, &db, &paks, false);
        let _ = std::fs::remove_file(&bms);
        let _ = std::fs::remove_file(&bmson);
        let _ = std::fs::remove_file(&late);
    }
}
