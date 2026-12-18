//! Song library scan. OJN files contribute the 300-byte header only, so a large
//! O2Jam `Music/` folder costs almost nothing; BMS/BME/BML files are small text
//! charts read in full at scan time; `.bmson` is a JSON chart whose sound
//! stems are sliced at play time.

use crate::bms::BmsFile;
use crate::bmson::BmsonFile;
use crate::ojn::{Difficulty, OjnFile, OjnHeader, GENRE_COUNT};
use std::borrow::Cow;
use std::path::{Path, PathBuf};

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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SongFormat {
    Ojn,
    Bms,
    Bmson,
}

/// Song-select format checkboxes, in display order. DJMAX / VOS have no
/// parser yet, so their boxes are shown disabled.
pub const FORMAT_COUNT: usize = 4;
pub const FORMAT_NAMES: [&str; FORMAT_COUNT] = ["O2JAM", "BMS", "DJMAX", "VOS"];
/// Index of the first format whose parser is not implemented.
pub const FORMAT_IMPLEMENTED: usize = 2;

impl SongFormat {
    /// Index into `FORMAT_NAMES` / `SelectFilter::formats`.
    pub fn index(self) -> usize {
        match self {
            SongFormat::Ojn => 0,
            SongFormat::Bms | SongFormat::Bmson => 1,
        }
    }

    /// One file is one chart: no EX/NM/HD difficulty sections to switch.
    pub fn is_single_chart(self) -> bool {
        self != SongFormat::Ojn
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

pub fn pinyin_sort_key(s: &str) -> Vec<u32> {
    s.chars().map(pinyin_sort_char).collect()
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
    })
}

fn from_bms_file(path: &Path, library: &str) -> Option<SongEntry> {
    let bms = BmsFile::load_fixed(path).ok()?;
    if bms.events.is_empty() {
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
    })
}

fn from_bmson_file(path: &Path, library: &str) -> Option<SongEntry> {
    let file = BmsonFile::load_fixed(path).ok()?;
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
            continue;
        }
        let song = p
            .extension()
            .and_then(|e| e.to_str())
            .and_then(|e| {
                if e.eq_ignore_ascii_case("ojn") {
                    from_file(&p, library)
                } else if e.eq_ignore_ascii_case("bms")
                    || e.eq_ignore_ascii_case("bme")
                    || e.eq_ignore_ascii_case("bml")
                {
                    from_bms_file(&p, library)
                } else if e.eq_ignore_ascii_case("bmson") {
                    from_bmson_file(&p, library)
                } else {
                    None
                }
            });
        if let Some(song) = song {
            out.push(song);
        }
    }
}

pub fn scan(dir: &Path, library: &str) -> Vec<SongEntry> {
    let mut songs = Vec::new();
    walk(dir, 0, library, &mut songs);
    songs
}
