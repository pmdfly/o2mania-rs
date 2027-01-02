//! The scene description. `render.rs` produces these commands; `gfx.rs` turns
//! them into instanced quads on the GPU. Keeping the two apart means the layout
//! logic does not depend on a windowing or GPU API.

use crate::color::Color;
use std::sync::Arc;

/// One decoded song cover, kept so `gfx.rs` can upload it into the atlas once
/// and reuse the UVs on later frames. A coverless chart gets the shared
/// bundled default stored as `Ready` (see `default_cover_for`), so its upload
/// is cached too; `Missing` remains an unused variant.
pub enum CoverState {
    Pending,
    Missing,
    Ready(Arc<BgaImage>),
}

pub enum Draw {
    Clear(Color),
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: Color,
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        thickness: f32,
        color: Color,
    },
    Text {
        text: String,
        x: f32,
        y: f32,
        size: f32,
        color: Color,
    },
    Center {
        text: String,
        y: f32,
        size: f32,
        color: Color,
    },
    /// Text laid out inside a box: `y`/`h` are the box top and height, so the
    /// renderer can center the glyph ink vertically. Button captions set
    /// `centered` and input fields leave it false (left aligned).
    BoxText {
        text: String,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        size: f32,
        color: Color,
        centered: bool,
        /// 数值列右对齐（同一盒内墨迹仍垂直居中）。
        right: bool,
    },
    /// Song-list line: clipped to `w`, horizontally scrolling when `scroll`
    /// is set (mouse over the row) and the text does not fit.
    TextClip {
        text: String,
        x: f32,
        y: f32,
        w: f32,
        size: f32,
        color: Color,
        scroll: bool,
    },
    /// Draw the current song's OJN cover full-screen, with the given opacity.
    Bga {
        alpha: f32,
    },
    /// Draw one BMS BGA layer full-screen (video goes through `BgaGpu`).
    /// `image` indexes the frame list supplied to `gfx::draw`; `layer` picks
    /// its fixed atlas quadrant. `stretch` maps the whole quadrant to the
    /// viewport instead of aspect-cropping it (DJMAX's 800x600 canvas).
    BgaFrame {
        image: usize,
        layer: usize,
        alpha: f32,
        stretch: bool,
    },
    /// Draw the GPU-composed BGA target full-screen: DJMAX records and video
    /// YUV conversion both render into it before the main pass. This replaces
    /// the CPU-composed 512x512 tile (and thus the 20-54 ms/frame scalar
    /// rasteriser) with native GPU sampling and D3D8-equivalent blending.
    BgaGpu {
        alpha: f32,
    },
    /// Draw song `song`'s cover into a `w x h` slot. The renderer letterboxes
    /// non-matching aspect ratios instead of stretching them.
    Cover {
        song: usize,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
    /// Full-size cover viewer: samples the <=1024px atlas upload supplied as
    /// `bga` (see gfx::draw) instead of a 160px list tile. `render.rs` has
    /// already letterboxed `x/y/w/h` to the image's aspect ratio.
    CoverBig {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
}

pub type Frame = Vec<Draw>;

/// A clickable rectangle produced by `render.rs` while it draws the scene.
/// Keeping the hit regions next to the drawing code means the two can never
/// drift apart (no second layout table to keep in sync).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// 列表行（song 索引 + 难度序号 0..2）：单击勾选 / 聚焦。
    ToggleRow(usize, u8),
    /// 点击行内封面：打开该歌曲的封面大图。
    ViewCover(usize),
    /// 关闭封面大图（模态背板 / Esc）。
    CloseCover,
    /// 聚合行：展开 / 收起组。低编号是文件夹层（或歌曲名排序的单层），
    /// 0x8000 以上是文件夹排序的第二层「同一首歌」组。
    ToggleGroup(u16),
    /// 双击某行直接播放该行对应的难度。
    PlayRow(usize, u8),
    /// 行内难度按钮：非等级排序下选择这首歌用哪个谱面难度。
    SetSongDifficulty(usize, u8),
    /// 表头排序：0 歌曲名 / 1 文件名 / 2 文件夹 / 3 等级 / 4 BPM / 5 时长 / 6 收藏。
    SortBy(u8),
    /// 表头行切换封面尺寸（写入 settings.ini）。
    CycleCoverSize,
    /// 筛选 / 搜索。
    ToggleDifficulty(u8),
    FocusLevelMin,
    FocusLevelMax,
    ToggleGenre(u8),
    /// 等级筛选右侧的谱面格式复选（0 O2JAM / 1 BMS / 2 DJMAX / 3 VOS /
    /// 4 歌曲，即无谱面歌曲库的虚拟条目）。
    ToggleFormat(u8),
    /// 搜索框右侧按钮：提交搜索词并把列表滚到已选歌曲。
    Search,
    FocusSearch,
    ClearFilters,
    /// 列表下方。
    SpeedDown,
    SpeedUp,
    /// 下侧按钮区的下落速度输入框：点击后打开 `EditField::Speed`。
    FocusSpeed,
    ToggleMultiSelect,
    ToggleSelectAll,
    /// 多选时清空已勾选的行（全选按钮不再兼作取消全选）。
    ClearSelection,
    /// 左侧快速跳转栏：u16 是 jump_groups 的组索引。
    QuickJump(u16),
    /// 名称排序的两层栏：展开 / 收起某个第一层分类（序号见 JUMP_SECTIONS）。
    JumpSection(u8),
    /// 右侧滚动条轨道的等分段（0..19）。指针须落在画出来的轨道内才按 y
    /// 换算位置；仅按住拖动状态放宽 8px，▲▼ 按钮不参与换算。
    ScrollBar(u8),
    /// 滚动条上方 / 下方按钮：直接跳到列表首 / 尾。
    ScrollTop,
    ScrollBottom,
    /// 多选且非等级排序：把已选歌曲的谱面难度批量切到 0/1/2。
    BulkDifficulty(u8),
    /// 多选时切换连播顺序：顺序 / 随机。随机只在开播那一刻洗牌。
    ToggleOrder,
    /// 生存模式：血量归零即终止播放进结算页。
    ToggleSurvival,
    /// 随机谱面：BMS 每次开播重摇分支，OJN 用混乱戒指式的轨道置换。
    ToggleRandomChart,
    /// 选曲页三态切换：正常下落 / 4D Notes / Speed Bat。
    CycleNoteFx,
    /// 手动轨道数互斥单选：3 / 5 / 7，少于 7 时其余轨道自动演奏。
    KeyCountSet(u8),
    PlaySelected,
    AutoSelected,
    /// 歌曲右键菜单。
    CloseContext,
    ContextFavorite,
    ContextDelete,
    ContextDeleteConfirm,
    /// 在系统文件管理器里定位该歌曲的谱面文件（单选右键菜单）。
    ContextOpenLocation,
    /// 多选时批量操作已选歌曲。
    ContextFavoriteSelected,
    ContextExportSelected,
    ContextDeleteSelected,
    ContextDeleteSelectedConfirm,
    /// 页面。
    OpenLibraries,
    OpenSettings,
    ClosePanel,
    SelectLibrary(usize),
    AddLibrary,
    RenameLibrary(usize),
    ToggleLibrary(usize),
    DeleteLibrary(usize),
    BrowseSelect(usize),
    BrowseUp,
    BrowseAdd,
    /// 与 BrowseAdd 并列：把当前目录登记为「无谱面歌曲库」。
    BrowseAddSongLib,
    /// 右键菜单「导出歌曲」：打开文件夹选择，确认后复制到独立子目录；
    /// 若所选里有未生成谱面的无谱面歌曲，先弹等级输入框。
    ContextExport,
    /// 无谱面歌曲（或其生成谱面）右键「生成谱面」：弹等级输入框，
    /// 按新难度覆盖同名谱面，未列到的难度谱面保留。
    ContextGenerateCharts,
    /// 导出模式下的文件夹选择确认 / 取消。
    ExportConfirm,
    ExportCancel,
    /// 等级输入框的确认：后台生成所选等级并刷新列表，不启动播放。也用于
    /// 右键「生成谱面」与导出前的等级输入，后者完成后会续接导出。
    ChartGenConfirm,
    ChartGenCancel,
    /// 点击路径显示区，进入可直接输入 / 粘贴路径的编辑框。
    FocusBrowsePath,
    RenameConfirm,
    RenameCancel,
    /// 判定偏移输入框（单位毫秒，整数 -500..500）。
    FocusOffset,
    FocusDisplayOffset,
    AutosyncOffset,
    /// 音量滑块拖动：u8 是 0=主音量 / 1=按键音 / 2=背景音。
    /// 命中矩形本身给出轨道范围，game.rs 按鼠标 x 精确算 0..100%。
    VolumeSlider(u8),
    /// 互斥单选：索引直接对应 JudgeMode / JudgeDifficulty。
    JudgeModeSet(u8),
    JudgeDifficultySet(u8),
    FpsDown,
    FpsUp,
    VsyncToggle,
    /// 播放界面帧率显示开关（警告信息固定显示）。
    ToggleShowFps,
    /// 播放界面 BGA / 视频背景播放开关。
    TogglePlayBga,
    /// 调试日志分级：循环 0 关 / 1 基础 / 2 详细，写入 exe 旁的 log.txt
    /// （仅数值，无隐私）；会话态，不进 settings.ini。
    ToggleDebugLog,
    /// 弹奏区位置互斥单选：0 居左 / 1 居中 / 2 居右。
    FieldPositionSet(u8),
    /// 设置页「MIDI 输出」：在系统 MIDI 端口列表里前 / 后循环切换。
    MidiPrev,
    MidiNext,
    /// 端口余响(Reverb) / 合唱(Chorus)开关，下一次打开端口时生效。
    ToggleMidiReverb,
    ToggleMidiChorus,
    /// 设置页「重置为默认」：先弹二次确认，确认后把设置页选项复位。
    ResetSettings,
    ResetSettingsConfirm,
    ResetSettingsCancel,
    /// 重置确认面板里的「同时恢复默认键位」开关。
    ToggleResetKeybinds,
    /// 设置页「按键设置」面板；点某一槽后等待按键，点击任意槽位或空白处退出录制。
    OpenKeybinds,
    CloseKeybinds,
    KeybindSlot(u8),
    KeybindCaptureCancel,
    KeybindReset,
    /// 播放页点「退出」：标记 abort，先交出本局成绩进结算页；结算页的
    /// 「返回」按钮才真正回到选曲列表。
    BackToSelect,
    /// Replay the current song; from a multi-song results screen, replay the
    /// whole set starting at the first song.
    RestartSong,
    /// Step to the previous / next song of a multi-song set.
    PrevSong,
    NextSong,
    /// 播放页「加入收藏」：切换当前歌曲的收藏状态（F8）。
    TogglePlayFavorite,
    /// 播放页暂停 / 继续（F7）。
    TogglePause,
    /// 结算页「保存回放」：只弹出命名窗口，保存后返回选曲页。
    SaveReplay,
    /// 选曲页「回放管理」以及管理页的返回。
    OpenReplays,
    CloseReplays,
    ReplayToggleRow(usize),
    ReplaySelectAll,
    /// 播放、导出、删除（含二次确认）；选中行直接显示详情。
    ReplayPlay,
    ReplayExport,
    ReplayExportResources,
    ReplayDelete,
    ReplayDeleteConfirm,
    ReplayDeleteCancel,
    /// 回放管理页「导入回放」与曲库管理页「导入歌曲」。
    ReplayImport,
    ImportSongs,
    ReplayImportNewLib,
    ReplayImportConfirm,
    ReplayName,
    ReplayNameConfirm,
    ReplayNameCancel,
    /// 目标曲库选择弹窗：(歌曲类型组序号, 该类型启用曲库序号) / 确定 / 取消。
    LibPick(u8, u8),
    LibPickConfirm,
    LibPickCancel,
    /// 歌曲导入重复项的一次性汇总确认。
    ImportDuplicatesContinue,
    ImportDuplicatesCancel,
    /// 生成谱面窗口：难度档单选（0=简单 / 1=普通 / 2=困难），与等级输入框正交。
    ChartGenStyle(u8),
    /// 生成谱面窗口：「包含 2P 谱面」开关。
    ChartGenToggle2P,
    /// 选曲页红色「双打」按钮：打开双打角色选择窗口。
    OpenDouble,
    /// 双打角色选择窗口：左右两区角色 (zone, role 0=玩家 1=自动 2=回放)。
    DoubleRole(u8, u8),
    /// 合奏模式开关。
    DoubleEnsemble,
    /// 每首歌的对手回放：打开 / 收起该行的下拉列表。
    DoublePick(u8),
    /// 下拉列表里选中 (song index, candidate row index)。
    DoublePickSelect(u8, u8),
    /// 挑战双区回放时选挑战 1P / 2P。
    DoubleChallengeSide(u8),
    /// 逐首配对列表翻页 (0=上一页 / 1=下一页)。
    DoublePickPage(u8),
    DoubleStart,
    DoubleCancel,
    /// 重新开始键盘识别。
    DoubleRescanDevices,
    /// 回放管理页「挑战」：把选中回放预填为双打挑战集。
    ReplayChallenge,
    /// 设置页「默认玩家名」输入框。
    FocusPlayerName,
    /// 回放命名弹窗的两个输入框：只聚焦，不重开弹窗。
    FocusReplayName,
    FocusReplayPlayer,
    /// 回放命名弹窗的 2P 玩家名输入框。
    FocusReplayPlayer2,
    /// Swallows a click on a modal backdrop so it cannot reach the UI below.
    Noop,
}

#[derive(Debug, Clone, Copy)]
pub struct Hit {
    /// x, y, w, h in viewport pixels (same space as `Draw::Rect`).
    pub rect: [f32; 4],
    pub action: Action,
}

impl Hit {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let [rx, ry, w, h] = self.rect;
        x >= rx && x <= rx + w && y >= ry && y <= ry + h
    }
}

pub struct Scene {
    pub draws: Frame,
    pub hits: Vec<Hit>,
    /// Songs whose cover the select list is actually drawing this frame.
    /// Lets the caller decode only the on-screen rows instead of the whole
    /// filtered library.
    pub cover_songs: Vec<usize>,
    /// 选曲列表本帧可见行窗口 (start, max_rows)；其它屏幕为 (0, 0)。
    pub list_visible: (usize, usize),
}

/// Later hits are drawn on top, so search backwards.
pub fn hit_at(hits: &[Hit], x: f32, y: f32) -> Option<Action> {
    hits.iter().rev().find(|h| h.contains(x, y)).map(|h| h.action)
}


/// Decoded OJN cover, kept as raw RGBA so it can be uploaded into the wgpu
/// atlas. `Arc` lets the renderer detect a song change with a pointer compare.
pub struct BgaImage {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

/// Crop decoded RGBA to `(x1, y1, x2, y2)` in source pixels, clamped to the
/// image. Shared by BMS `#BGAxx` crops and DJMAX's full Eyecatch, whose list
/// cover is the top-left 800x600 region. `None` means the crop is empty, so
/// callers can fall back to the whole image.
pub fn crop_bga(img: &BgaImage, x1: u32, y1: u32, x2: u32, y2: u32) -> Option<Arc<BgaImage>> {
    let (x1, y1) = (x1.min(img.w), y1.min(img.h));
    let (x2, y2) = (x2.min(img.w), y2.min(img.h));
    if x2 <= x1 || y2 <= y1 {
        return None;
    }
    let (w, h) = (x2 - x1, y2 - y1);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        let src = (((y1 + y) * img.w + x1) * 4) as usize;
        let dst = (y * w * 4) as usize;
        rgba[dst..dst + (w * 4) as usize].copy_from_slice(&img.rgba[src..src + (w * 4) as usize]);
    }
    Some(Arc::new(BgaImage { w, h, rgba }))
}

/// 全项目只有两种字号。gfx 仅按 `TXT_LARGE` 光栅化一套字形位图，
/// `TXT_SMALL` 由同一位图缩放显示，字号不再决定缓存键。
pub const TXT_SMALL: f32 = 12.0;
pub const TXT_LARGE: f32 = 24.0;

/// Logical screen size handed to the scene builder so it never queries a
/// window API. `scale` is the system scale factor captured once at startup;
/// `gfx` uses it to rasterise glyphs at physical resolution while the quads,
/// hit regions and uniforms stay in this logical space.
#[derive(Debug, Clone, Copy)]
pub struct Viewport {
    pub w: f32,
    pub h: f32,
    pub scale: f32,
}
