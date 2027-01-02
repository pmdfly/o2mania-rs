//! Scene builder. Produces `Draw` commands AND the mouse hit regions from the
//! same layout, so the two can never drift apart. It knows nothing about
//! windowing or the GPU API; `gfx.rs` consumes the draws, `game.rs` the hits.

use crate::chart::{NoteKind, LANE_COUNT, LEAD_IN_MS};
use crate::color::Color;
use crate::draw::{Action, CoverState, Draw, Frame, Hit, Scene, Viewport, TXT_LARGE, TXT_SMALL};
use crate::game::{
    jump_items, App, ContextMenu, CoverSize, DisplayRow, DoubleMode, EditField, ListCache,
    NoteState, Play, Screen, SortKey,
};
use crate::judge::{JudgeMode, JudgeRule, Judgement, ScoreBoard, MISS};
use crate::keys::{
    KeyBindings, LANES, SH_AUTO_PLAY, SH_ESCAPE, SH_FASTER, SH_FAVORITE, SH_NEXT_SONG, SH_PAUSE,
    SH_PLAY_START, SH_PREV_SONG, SH_RATE_DOWN, SH_RATE_NORMAL, SH_RATE_UP, SH_SLOWER, SLOT_2P,
};
use crate::library::BrowseItem;
use crate::ojn::{Difficulty, OjnHeader};
use crate::settings::FieldPosition;
use crate::songdb::{SongEntry, SongFormat, FORMAT_COUNT, FORMAT_IMPLEMENTED, FORMAT_NAMES};
use crate::skin::Skin;

type Hits = Vec<Hit>;
type Mouse = (f32, f32);

/// The two library kinds use the same colours everywhere: the enabled bar in
/// the library manager and the matching "add folder" button in the picker.
const LIB_CHART_COLOR: Color = Color::new(0.20, 0.45, 0.92, 1.0);
const LIB_SONG_COLOR: Color = Color::new(0.18, 0.72, 0.38, 1.0);

fn rect(out: &mut Frame, x: f32, y: f32, w: f32, h: f32, color: Color) {
    out.push(Draw::Rect { x, y, w, h, color });
}

/// 把逻辑坐标对齐到物理像素网格：无 MSAA 的硬光栅化下，只有整数物理像素
/// 边界才稳定覆盖固定的行数/列数（125% / 175% 缩放时尤甚）。
fn px_snap(v: f32, scale: f32) -> f32 {
    (v * scale.max(1.0)).round() / scale.max(1.0)
}

/// 「1 逻辑像素」细线/描边对应的整数物理像素宽度（逻辑值）。
/// 只由系统缩放 `vp.scale` 决定，不随窗口尺寸变化：置灰按钮内描边、
/// 堆叠封面卡边、血条/连击条/护盾条的 1px 描边与刻度全部走这里。
fn hair(scale: f32) -> f32 {
    scale.max(1.0).round() / scale.max(1.0)
}

/// 四条边都对齐物理像素网格的实心矩形，用于描边、条带和刻度。
fn rect_px(out: &mut Frame, x: f32, y: f32, w: f32, h: f32, color: Color, scale: f32) {
    let a = px_snap(x, scale);
    let b = px_snap(x + w, scale);
    let c = px_snap(y, scale);
    let d = px_snap(y + h, scale);
    rect(out, a, c, b - a, d - c, color);
}

fn line(out: &mut Frame, x1: f32, y1: f32, x2: f32, y2: f32, thickness: f32, color: Color) {
    out.push(Draw::Line { x1, y1, x2, y2, thickness, color });
}

fn label(out: &mut Frame, text: &str, x: f32, y: f32, size: f32, color: Color) {
    out.push(Draw::Text { text: text.to_string(), x, y, size, color });
}

fn center(out: &mut Frame, text: &str, y: f32, size: f32, color: Color) {
    out.push(Draw::Center { text: text.to_string(), y, size, color });
}

/// 把文字放进矩形：水平居中，并在 gfx 侧按字形墨迹垂直居中。
fn center_in(out: &mut Frame, text: &str, r: [f32; 4], size: f32, color: Color) {
    box_text(out, text, r, size, color, true);
}

fn box_text(out: &mut Frame, text: &str, r: [f32; 4], size: f32, color: Color, centered: bool) {
    out.push(Draw::BoxText {
        text: text.to_string(),
        x: r[0],
        y: r[1],
        w: r[2],
        h: r[3],
        size,
        color,
        centered,
        right: false,
    });
}

/// 2P 数值列：与 1P 的 right_text 共用同一盒高与垂直居中，仅左右对齐镜像，
/// 这样两列与中间标签行的基线逐行一致。
fn left_text(out: &mut Frame, text: &str, r: [f32; 4], size: f32, color: Color) {
    out.push(Draw::BoxText {
        text: text.to_string(),
        x: r[0],
        y: r[1],
        w: r[2],
        h: r[3],
        size,
        color,
        centered: false,
        right: false,
    });
}

/// 分数明细区的数值列：与同一行的标签共用盒高，水平右对齐、垂直墨迹居中。
fn right_text(out: &mut Frame, text: &str, r: [f32; 4], size: f32, color: Color) {
    out.push(Draw::BoxText {
        text: text.to_string(),
        x: r[0],
        y: r[1],
        w: r[2],
        h: r[3],
        size,
        color,
        centered: false,
        right: true,
    });
}

fn hovered(r: [f32; 4], mouse: Mouse) -> bool {
    mouse.0 >= r[0] && mouse.0 <= r[0] + r[2] && mouse.1 >= r[1] && mouse.1 <= r[1] + r[3]
}

/// A clickable button. The hit region is pushed here, at the exact rectangle
/// that was drawn. All captions are horizontally centered in that rectangle.
fn button(
    out: &mut Frame,
    hits: &mut Hits,
    text: &str,
    r: [f32; 4],
    action: Action,
    skin: &Skin,
    mouse: Mouse,
) {
    button_sized(out, hits, text, r, TXT_SMALL, action, skin, mouse);
}

/// Same as `button` with an explicit caption size (large play buttons).
fn button_sized(
    out: &mut Frame,
    hits: &mut Hits,
    text: &str,
    r: [f32; 4],
    size: f32,
    action: Action,
    skin: &Skin,
    mouse: Mouse,
) {
    let over = hovered(r, mouse);
    rect(out, r[0], r[1], r[2], r[3], if over { skin.hover } else { skin.field });
    center_in(out, text, r, size, if over { skin.text } else { skin.dim });
    hits.push(Hit { rect: r, action });
}

/// Greyed-out control: same shape as `button`, dimmer foreground and no hit
/// region, so clicking it cannot change the setting behind it. The 1px inset
/// border (in integer physical pixels) uses the normal button's fill colour so
/// disabled slots stay readable against the page background.
fn disabled_button(out: &mut Frame, text: &str, r: [f32; 4], size: f32, skin: &Skin, scale: f32) {
    // 置灰按钮用 1px 内描边，颜色与正常按钮填充色一致。走与刻度 / 条带
    // 相同的物理像素网格：普通 rect 在 125% / 175% 下四边会覆盖 1/2 行不等。
    let h = hair(scale);
    rect_px(out, r[0], r[1], r[2], r[3], skin.field, scale);
    rect_px(out, r[0] + h, r[1] + h, (r[2] - 2.0 * h).max(0.0), (r[3] - 2.0 * h).max(0.0), skin.bg, scale);
    center_in(out, text, r, size, skin.dim.with_alpha(0.45));
}

/// Main-action button with its own colour (blue = play, green = auto play).
/// Hover keeps the hue and just brightens it, so the two actions stay
/// distinguishable even under the pointer.
fn button_colored(
    out: &mut Frame,
    hits: &mut Hits,
    text: &str,
    r: [f32; 4],
    size: f32,
    action: Action,
    bg: Color,
    mouse: Mouse,
    sub: Option<&str>,
) {
    let over = hovered(r, mouse);
    let lift = if over { 0.12 } else { 0.0 };
    rect(
        out, r[0], r[1], r[2], r[3],
        Color::new(
            (bg.r + lift).min(1.0),
            (bg.g + lift).min(1.0),
            (bg.b + lift).min(1.0),
            bg.a,
        ),
    );
    // 快捷键以小字放在主标题下一行：主标题保持大字号，不会把主按钮
    // （默认 140px 宽，随窗口宽度放大）撑破。上边距 = 两行文字间距 = 下边距，三段间隔相等；盒高取各自
    // 墨迹高，box_text 在盒内按墨迹垂直居中，因此盒外留白正好等于 gap。
    if let Some(s) = sub {
        let main_ink = size * 0.92;
        let sub_ink = TXT_SMALL;
        let gap = ((r[3] - main_ink - sub_ink) / 3.0).max(0.0);
        center_in(out, text, [r[0], r[1] + gap, r[2], main_ink], size, Color::WHITE);
        center_in(out, s, [r[0], r[1] + gap + main_ink + gap, r[2], sub_ink], TXT_SMALL, Color::WHITE);
    } else {
        center_in(out, text, r, size, Color::WHITE);
    }
    hits.push(Hit { rect: r, action });
}

/// 复选筛选用按钮：`on` 时整块背景变色，不再靠 "[√]" 文字区分。
fn toggle_button(
    out: &mut Frame,
    hits: &mut Hits,
    text: &str,
    r: [f32; 4],
    size: f32,
    on: bool,
    action: Action,
    skin: &Skin,
    mouse: Mouse,
) {
    let over = hovered(r, mouse);
    let bg = if on { skin.accent } else if over { skin.hover } else { skin.field };
    let fg = if on { skin.bg } else if over { skin.text } else { skin.dim };
    rect(out, r[0], r[1], r[2], r[3], bg);
    center_in(out, text, r, size, fg);
    hits.push(Hit { rect: r, action });
}

/// 文本输入框。`focused` 时高亮并画光标；点击后由 `game.rs` 打开对应
/// `EditField`，普通字符经 `KeyEvent::text` 进入，输入法提交经
/// `Ime::Commit` 进入。
fn edit_box(
    out: &mut Frame,
    hits: &mut Hits,
    r: [f32; 4],
    text: &str,
    placeholder: &str,
    focused: bool,
    action: Action,
    skin: &Skin,
    highlight: Option<(Color, Color)>,
) {
    // `highlight` carries the fill / text colours of an *enabled* toggle
    // button: a filter whose value is non-default reads as "on" even though
    // it is an input box. Focus still shows the caret on top of that fill.
    let bg = match (highlight, focused) {
        (Some((b, _)), _) => b,
        (None, true) => skin.select_hi,
        (None, false) => skin.field,
    };
    let fg = highlight.map(|(_, f)| f).unwrap_or_else(|| {
        if text.is_empty() { skin.dim } else { skin.text }
    });
    rect(out, r[0], r[1], r[2], r[3], bg);
    let shown = if text.is_empty() {
        placeholder.to_string()
    } else {
        text.to_string()
    };
    box_text(out, &format!("{}{}", shown, if focused { "_" } else { "" }), r, TXT_SMALL, fg, false);
    hits.push(Hit { rect: r, action });
}

/// 音量滑块：命中矩形就是整条 18px 高的轨道（在 SET_H 行内垂直居中），
/// game.rs 在拖动期间只按指针 x 取 1% 粒度的音量，忽略 y。
/// 0=主音量 / 1=按键音 / 2=背景音。
fn volume_slider(
    out: &mut Frame,
    hits: &mut Hits,
    r: [f32; 4],
    frac: f32,
    kind: u8,
    skin: &Skin,
) {
    let f = frac.clamp(0.0, 1.0);
    rect(out, r[0], r[1], r[2], r[3], skin.progress_track);
    rect(out, r[0], r[1], r[2] * f, r[3], skin.accent);
    let knob = r[0] + r[2] * f;
    rect(out, knob - 5.0, r[1] - 4.0, 10.0, r[3] + 8.0, skin.text);
    hits.push(Hit { rect: r, action: Action::VolumeSlider(kind) });
}

/// A modal panel must swallow clicks that land on its background; otherwise
/// they fall through to the list buttons drawn underneath.
fn backdrop(hits: &mut Hits, vp: Viewport) {
    hits.push(Hit { rect: [0.0, 0.0, vp.w, vp.h], action: Action::Noop });
}

struct Layout {
    x0: f32,
    lane_w: f32,
    field_w: f32,
    judge_y: f32,
    top: f32,
}

fn layout(skin: &Skin, vp: Viewport, pos: FieldPosition, lanes: usize) -> Layout {
    // 轨道宽度按窗口宽度的比例取原尺寸的 60%，再收窄 15%（0.60 -> 0.51），
    // 7 轨基准轨宽取整；field_w 由取整后的轨宽派生，保证背景 / 分隔线 /
    // 右侧竖条与逐轨元素严格对齐。窗口越宽轨道越宽，上限保证三种弹奏区
    // 位置下两侧竖条、间距与 150px 明细区都放得下：居中时右侧要留出
    // 12 + bar_w + 16 + 150（默认约 190px），取 vp.w-428 即两侧各按
    // 214px 计，留 24px 余量。
    let raw_w = vp.w * skin.lane_w_ratio * 0.51 * LANE_COUNT as f32;
    let max_w = (vp.w - 428.0).max(240.0);
    let scaled_w = raw_w.min(max_w).max(120.0);
    let base_lane = (scaled_w / LANE_COUNT as f32).round().max(1.0);
    // 演奏区整体宽度恒定（7 轨时的宽度）；少于 7 轨时把宽度均摊给
    // 保留下来的中间轨道，x0 与两侧竖条 / 明细区的位置都不动。
    let field_w = base_lane * LANE_COUNT as f32;
    let lane_w = field_w / lanes.max(1) as f32;
    // 两侧竖条（血条/护盾/连击条）各 bar_w + 12px 间距，位置偏移要给它们留位。
    let side = sw(BAR_W, vp) + 12.0;
    let x0 = match pos {
        FieldPosition::Left => 24.0 + side,
        FieldPosition::Center => (vp.w - field_w) * 0.5,
        FieldPosition::Right => vp.w - 24.0 - side - field_w,
    };
    Layout {
        x0,
        lane_w,
        field_w,
        judge_y: vp.h - skin.judge_y_offset,
        // 轨道顶端只避让左上歌曲名：TXT_LARGE(24px) @ 基线 30，汉字墨迹底约 32，留 8px。
        // 最小窗口宽度 1280 下，两侧竖条/护盾/分数明细区与底部行均在
        // 轨道水平范围之外，不约束顶端高度。
        top: 40.0,
    }
}

/// 以弹奏区中心为基准居中文字（y 为基线）；居中位置仍走 `center()` 保持原样。
fn center_field(out: &mut Frame, text: &str, y: f32, size: f32, color: Color, cx: f32, w: f32) {
    // BoxText 按墨迹垂直居中，盒高取字号时基线约落在 y。
    box_text(out, text, [cx - w * 0.5, y - size * 0.8, w, size], size, color, true);
}

fn fmt_duration(sec: u32) -> String {
    format!("{:02}:{:02}", sec / 60, sec % 60)
}

/// OJN 显示三个难度段的等级；BMS 一个文件就是一张谱面，只有一个等级。
/// 按等级排序时一行已经是一个难度段，只显示该段自己的等级。
fn level_text(s: &SongEntry, d: Difficulty, single_difficulty: bool) -> String {
    if s.format.is_single_chart() || (single_difficulty && s.has(d)) {
        return format!("等级 {:02}", s.level(d));
    }
    Difficulty::ALL
        .iter()
        .map(|&x| {
            if s.has(x) {
                format!("{} {:02}", x.short(), s.level(x))
            } else {
                format!("{} —", x.short())
            }
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

/// 歌曲行的一行文字：超出可用宽度时裁掉，鼠标移入该行则横向滚动。
fn row_line(
    out: &mut Frame,
    text: &str,
    x: f32,
    y: f32,
    w: f32,
    size: f32,
    color: Color,
    scroll: bool,
) {
    out.push(Draw::TextClip {
        text: text.to_string(),
        x,
        y,
        w,
        size,
        color,
        scroll,
    });
}

fn sort_arrow(app: &App, key: SortKey) -> &'static str {
    if app.sort != key {
        return "";
    }
    if app.sort_desc { " ↓" } else { " ↑" }
}

fn is_favorite(app: &App, song: usize) -> bool {
    app.songs
        .get(song)
        .map(|s| app.favorites.contains(&s.path))
        .unwrap_or(false)
}

fn edit_text(app: &App, field: EditField) -> Option<&str> {
    match &app.edit {
        Some((f, t)) if *f == field => Some(t.as_str()),
        _ => None,
    }
}

/// 按钮文字里的「（快捷键）」后缀，键名从当前绑定实时读取，与按键设置
/// 面板、播放页底部提示用同一套 display 口径。
fn shortcut_label(kb: &KeyBindings, sh: usize) -> String {
    format!("（{}）", KeyBindings::display(kb.name_at((LANES + sh) as u8)))
}

/// 筛选行统一字号，与 `edit_box` 的占位符「搜索歌曲」一致（TXT_SMALL）。
const FILTER_FS: f32 = TXT_SMALL;

/// 筛选行按钮间隔的基准值；实际值由 `select_layout` 按窗口宽度等分算出。
const FILTER_GAP: f32 = 3.0;
/// 下侧按钮区控件尺寸；筛选行算统一间隔时要用到它们的总宽。
const BB_W: f32 = 68.0;
const BB_H: f32 = 28.0;
const ROW_GAP: f32 = 6.0;
/// 下侧「下落速度」标签宽度；宽窗口下由它吸收多出来的宽度。
/// 右侧三个主按钮的高度不在这里，由 `SelectSizes::main_h` 从缩放后的
/// bb_h / row_gap 派生。
const SPEED_LABEL_W: f32 = 4.0 * TXT_SMALL;
/// 速度按钮要放得下最长的自定义键名（`Num 9` / `R shift` 约 36px）。
const SPEED_BTN_W: f32 = 42.0;
const SPEED_BOX_W: f32 = 60.0;
/// 轨道数 3 / 5 / 7 的单选按钮：比 BB_W 窄，补回速度按钮加宽占的量。
const KEY_BTN_W: f32 = 56.0;
const BULK_BTN_W: f32 = 50.0;
const SEARCH_BTN_W: f32 = 60.0;
const MIN_SEARCH_W: f32 = 40.0;
const MAX_SEARCH_W: f32 = 180.0;
/// 搜索框与「搜索」按钮、以及筛选行上下两条分隔线的统一留白，三处相等。
/// 不参与筛选行 19 处按钮间的统一 `gap`（默认窗口下 5.5px）；`select_layout`
/// 把它计入 fixed 宽度，改变它只会反向微调 search_w，整行末端仍落在 count_x。
const FILTER_PAD: f32 = 8.0;

/// 默认窗口逻辑尺寸，也是窗口下限（main.rs 的 with_inner_size /
/// with_min_inner_size 直接引用这两个常量）。所有随窗口放大的控件尺寸以此
/// 为 1.0，取整后在默认尺寸下与原有整数常量完全一致。文字字号不参与缩放：
/// 除弹奏区的连击数 / 判定文字外，其余文字保持 TXT_SMALL / TXT_LARGE。
pub const BASE_W: f32 = 1280.0;
pub const BASE_H: f32 = 768.0;

/// 宽度随窗口宽度线性放大并取整（默认宽 1280 时恒等）。
fn sw(v: f32, vp: Viewport) -> f32 {
    (v * vp.w / BASE_W).round().max(1.0)
}

/// 高度随窗口高度线性放大并取整（默认高 768 时恒等）。
fn sh(v: f32, vp: Viewport) -> f32 {
    (v * vp.h / BASE_H).round().max(1.0)
}

/// 选曲界面按钮 / 输入框的尺寸集合。`select_layout` 与 `draw_select` 共用，
/// 保证「算间隔用的宽度」和「实际画的宽度」永不漂移。
struct SelectSizes {
    top_bw: f32, top_bh: f32,
    fh: f32, hh: f32,
    bb_w: f32, bb_h: f32, row_gap: f32,
    main_w: f32, main_h: f32,
    speed_label_w: f32, speed_btn_w: f32, speed_box_w: f32,
    key_btn_w: f32, bulk_btn_w: f32,
    search_btn_w: f32, min_search_w: f32, max_search_w: f32,
    level_label_w: f32, level_box_w: f32, tilde_w: f32,
    cover_btn_w: f32, head_btn_w: f32,
    fw: f32, genre_sum: f32, level_area: f32,
}

impl SelectSizes {
    fn new(vp: Viewport) -> Self {
        let genre_sum: f32 = OjnHeader::GENRES.iter().map(|n| sw(filter_w(n), vp)).sum();
        let fw = sw(format_btn_w(), vp);
        let level_label_w = sw(34.0, vp);
        let level_box_w = sw(40.0, vp);
        let tilde_w = sw(16.0, vp);
        let level_area = level_label_w + level_box_w + tilde_w + level_box_w;
        let bb_h = sh(BB_H, vp);
        let row_gap = sh(ROW_GAP, vp);
        Self {
            top_bw: sw(108.0, vp), top_bh: sh(36.0, vp),
            fh: sh(28.0, vp), hh: sh(30.0, vp),
            bb_w: sw(BB_W, vp), bb_h, row_gap,
            main_w: sw(140.0, vp), main_h: 2.0 * bb_h + row_gap,
            speed_label_w: sw(SPEED_LABEL_W, vp),
            speed_btn_w: sw(SPEED_BTN_W, vp), speed_box_w: sw(SPEED_BOX_W, vp),
            key_btn_w: sw(KEY_BTN_W, vp), bulk_btn_w: sw(BULK_BTN_W, vp),
            search_btn_w: sw(SEARCH_BTN_W, vp),
            min_search_w: sw(MIN_SEARCH_W, vp), max_search_w: sw(MAX_SEARCH_W, vp),
            level_label_w, level_box_w, tilde_w,
            cover_btn_w: sw(128.0, vp), head_btn_w: sw(112.0, vp),
            fw, genre_sum, level_area,
        }
    }
}

/// 播放页两侧竖条（血条 / 连击条 / 护盾指示）在默认窗口下的宽度，为原
/// 尺寸的 60%；实际值由 `sw(BAR_W, vp)` 随窗口宽度放大，三者共用同一个值。
const BAR_W: f32 = 12.0;

/// 按 TXT_SMALL 估筛选按钮宽：CJK 全角≈字号，ASCII≈半个字号，左右各留 5px。
/// 流派与格式复选共用一份，避免两处估宽系数漂移。
fn filter_w(name: &str) -> f32 {
    name.chars()
        .map(|c| if c.is_ascii() { TXT_SMALL * 0.5 } else { TXT_SMALL })
        .sum::<f32>()
        + 10.0
}

/// 歌曲类型筛选按钮统一取最长名字的宽度，不再按各自字样长短伸缩。
fn format_btn_w() -> f32 {
    FORMAT_NAMES.iter().map(|n| filter_w(n)).fold(0.0, f32::max)
}

/// 选曲界面所有按钮共用的间隔与搜索框宽度。筛选行 19 处相邻按钮/控件
/// 间隔、下侧按钮区两行的每个按钮间隔都取同一个值（不论是否同组），唯独
/// 搜索框→搜索按钮取 FILTER_PAD（与筛选行上下分隔线的留白相同）。间隔同时
/// 受下侧按钮区左右对齐约束：取其能让 13 个控件恰好铺满 left_w 的值，剩余
/// 宽度再补给搜索框。
fn select_layout(w: f32, left_w: f32, sz: &SelectSizes) -> (f32, f32) {
    let fixed = sz.genre_sum + sz.level_area + FORMAT_COUNT as f32 * sz.fw
        + 2.0 * sz.search_btn_w + FILTER_PAD;
    let count_x = w - 142.0;
    // One gap per adjacency on the filter row; FORMAT_COUNT format checkboxes
    // add one more adjacency than the original four.
    let gaps = 18.0 + (FORMAT_COUNT - 4) as f32;
    let avail = (count_x - 58.0 - fixed - gaps * FILTER_GAP - sz.min_search_w).max(0.0);
    let half_w = (sz.min_search_w + avail * 0.5).clamp(sz.min_search_w, sz.max_search_w);
    let filter_gap = FILTER_GAP + (avail - (half_w - sz.min_search_w)) / gaps;
    // 下行 13 个控件、12 个间隔，两端与上行严格对齐。
    let lower_sum = sz.speed_label_w + 2.0 * sz.speed_btn_w + sz.speed_box_w
        + 3.0 * sz.bulk_btn_w + 3.0 * sz.key_btn_w + 3.0 * sz.bb_w;
    let lower_gap = ((left_w - lower_sum) / 12.0).max(2.0);
    let gap = filter_gap.min(lower_gap);
    let search_w = (count_x - 58.0 - fixed - gaps * gap)
        .clamp(sz.min_search_w, sz.max_search_w);
    (gap, search_w)
}

/// 双打角色选择窗口：左右两区各选 玩家 / 自动播放 / 回放，回放需逐首配对，
/// 合奏只在所有歌曲都含 2P 轨道且两区都是玩家时可选。
fn draw_double_prompt(out: &mut Frame, hits: &mut Hits, app: &App,
                      skin: &Skin, vp: Viewport, mouse: Mouse) {
    let Some(pr) = &app.double_prompt else { return };
    backdrop(hits, vp);
    let w = 560.0;
    // Reserve the dropdown height whenever a Replay side exists, not only
    // while a dropdown is open: otherwise opening one would change `h`, which
    // changes `y` and makes the WHOLE modal jump under the user's cursor.
    let h = 380.0 + (pr.songs.len().min(5) as f32) * 30.0
        + if pr.roles.contains(&crate::game::ZoneRole::Replay) { 160.0 } else { 0.0 };
    let x = (vp.w - w) * 0.5;
    let y = (vp.h - h) * 0.5;
    rect(out, 0.0, 0.0, vp.w, vp.h, Color::new(0.0, 0.0, 0.0, 0.72));
    rect(out, x, y, w, h, skin.key_cap);
    label(out, "双打角色选择", x + 24.0, y + 36.0, TXT_LARGE, skin.accent);
    // 左右两区各一组三选一；自动播放 / 回放合计至多占一侧。
    for z in 0..2usize {
        label(out, if z == 0 { "左区 (1P)" } else { "右区 (2P)" },
              x + 24.0 + z as f32 * 270.0, y + 70.0, TXT_SMALL, skin.dim);
        for (r, name) in [(0u8, "玩家"), (1u8, "自动播放"), (2u8, "回放")].iter() {
            let role = match *r { 1 => crate::game::ZoneRole::Auto,
                                 2 => crate::game::ZoneRole::Replay,
                                 _ => crate::game::ZoneRole::Player };
            let bx = x + 24.0 + z as f32 * 270.0 + *r as f32 * 84.0;
            let disabled = (*r == 2 && !crate::game::replays_available(pr))
                || (pr.ensemble && *r != 0);
            if disabled {
                disabled_button(out, *name, [bx, y + 82.0, 80.0, 30.0],
                                TXT_SMALL, skin, vp.scale);
            } else {
                toggle_button(out, hits, *name, [bx, y + 82.0, 80.0, 30.0],
                              TXT_SMALL, pr.roles[z] == role,
                              Action::DoubleRole(z as u8, *r), skin, mouse);
            }
        }
    }
    // 合奏：所有歌曲都含 2P 轨道、两区都是玩家。
    let ens_ok = pr.songs.iter().all(|r| app.songs.get(r.song)
        .map(crate::game::song_has_2p).unwrap_or(false))
        && pr.roles == [crate::game::ZoneRole::Player; 2];
    if ens_ok {
        toggle_button(out, hits, "合奏", [x + 24.0, y + 124.0, 120.0, 30.0],
                      TXT_SMALL, pr.ensemble, Action::DoubleEnsemble, skin, mouse);
    } else {
        disabled_button(out, "合奏", [x + 24.0, y + 124.0, 120.0, 30.0],
                        TXT_SMALL, skin, vp.scale);
        label(out, "需所选歌曲均含 2P 轨道且两区都是玩家",
              x + 156.0, y + 144.0, TXT_SMALL, skin.dim);
    }
    // 回放侧：逐首配对（每行 = 冻结歌曲 + 该首的回放轮选）。
    if pr.roles.contains(&crate::game::ZoneRole::Replay) {
        label(out, "为每首歌选择对应的回放", x + 24.0, y + 176.0, TXT_SMALL, skin.dim);
        let page = pr.pick_page as usize;
        let pages = pr.songs.len().div_ceil(5).max(1);
        // Every song must be pairable, not just the first five: page through
        // the frozen list while `picks` / `candidates` stay indexed globally.
        for (vi, song) in pr.songs.iter().enumerate().skip(page * 5).take(5) {
            let i = page * 5 + vi;
            let ry = y + 188.0 + vi as f32 * 30.0;
            let title = app.songs.get(song.song)
                .map(|s| s.title.chars().take(22).collect::<String>())
                .unwrap_or_default();
            label(out, &title, x + 24.0, ry + 18.0, TXT_SMALL, skin.text);
            let name = pr.picks.get(i).and_then(|p| *p)
                .and_then(|k| pr.rows.get(k))
                .map(|r| r.display_name.chars().take(22).collect::<String>())
                .unwrap_or_else(|| "无可用回放".to_string());
            button(out, hits, &format!("{}  ▾", name), [x + 250.0, ry, 270.0, 26.0],
                   Action::DoublePick(i as u8), skin, mouse);
        }
        let fy = y + 188.0 + 5.0 * 30.0;
        if pages > 1 {
            label(out, &format!("{} / {}", page + 1, pages),
                  x + 24.0, fy + 20.0, TXT_SMALL, skin.dim);
            button(out, hits, "◀", [x + 96.0, fy, 44.0, 26.0],
                   Action::DoublePickPage(0), skin, mouse);
            button(out, hits, "▶", [x + 148.0, fy, 44.0, 26.0],
                   Action::DoublePickPage(1), skin, mouse);
        }
    }
    // 挑战双区玩家对战 / 合奏回放时，选挑战哪一侧。
    let two_zone_opponent = pr.roles.contains(&crate::game::ZoneRole::Replay)
        && pr.picks.iter().flatten().any(|&k| pr.rows.get(k)
            .map(|r| r.file.zone_count == 2).unwrap_or(false));
    if two_zone_opponent {
        // Below the five pairing rows and the pager, so the three control
        // groups never share a hit rectangle (the dropdown is after them all).
        let sy = y + 188.0 + 5.0 * 30.0 + 34.0;
        label(out, "挑战", x + 24.0, sy + 20.0, TXT_SMALL, skin.dim);
        for (z, t) in [(0u8, "1P"), (1u8, "2P")].iter() {
            toggle_button(out, hits, *t,
                          [x + 84.0 + *z as f32 * 84.0, sy, 80.0, 30.0], TXT_SMALL,
                          pr.challenge_side == *z,
                          Action::DoubleChallengeSide(*z), skin, mouse);
        }
    }
    // The dropdown is drawn AFTER every row (and after the side selector):
    // hit_at walks hits in reverse, so an earlier hit would otherwise let the
    // next rows' buttons steal clicks on the dropdown's overlapping rectangle.
    let page = pr.pick_page as usize;
    if let Some(i) = pr.pick_open.map(|v| v as usize)
        .filter(|&i| i >= page * 5 && i < page * 5 + 5) {
        let ry = y + 188.0 + (i - page * 5) as f32 * 30.0;
        let list_y = ry + 28.0;
        let cands: Vec<usize> = pr.candidates.get(i)
            .map(|c| c.iter().take(6).copied().collect()).unwrap_or_default();
        rect(out, x + 250.0, list_y, 270.0, cands.len() as f32 * 26.0 + 4.0, skin.key_cap);
        for (k, &row) in cands.iter().enumerate() {
            let text = pr.rows.get(row)
                .map(|r| r.display_name.chars().take(24).collect::<String>())
                .unwrap_or_default();
            let on = pr.picks.get(i).copied().flatten() == Some(row);
            let r = [x + 252.0, list_y + 2.0 + k as f32 * 26.0, 266.0, 25.0];
            if on {
                toggle_button(out, hits, &text, r, TXT_SMALL, true,
                              Action::DoublePickSelect(i as u8, k as u8), skin, mouse);
            } else {
                button(out, hits, &text, r,
                       Action::DoublePickSelect(i as u8, k as u8), skin, mouse);
            }
        }
    }
    // 键盘识别提示。
    let players = pr.roles.iter().filter(|r| **r == crate::game::ZoneRole::Player).count() as u8;
    let by = y + h - 62.0;
    if players > 1 && pr.device_step <= players {
        label(out, &format!("请按下第 {} 把键盘的任意键（区分设备）", pr.device_step),
              x + 24.0, by - 24.0, TXT_SMALL, skin.accent);
    } else if players > 1 {
        label(out, &format!("已识别 {} 把键盘", players),
              x + 24.0, by - 24.0, TXT_SMALL, skin.dim);
    } else {
        label(out, "单玩家无需识别键盘", x + 24.0, by - 24.0, TXT_SMALL, skin.dim);
    }
    if players > 1 {
        button(out, hits, "重新识别", [x + 24.0, by, 100.0, 34.0],
               Action::DoubleRescanDevices, skin, mouse);
    }
    let can_start = crate::game::double_mode(pr.roles, pr.ensemble).is_some()
        && pr.device_step > players
        && (!pr.roles.contains(&crate::game::ZoneRole::Replay)
            || (pr.picks.len() == pr.songs.len() && pr.picks.iter().all(|p| p.is_some())));
    if can_start {
        button(out, hits, "开始", [x + w - 224.0, by, 100.0, 34.0],
               Action::DoubleStart, skin, mouse);
    } else {
        disabled_button(out, "开始", [x + w - 224.0, by, 100.0, 34.0],
                        TXT_SMALL, skin, vp.scale);
    }
    button(out, hits, "取消", [x + w - 116.0, by, 92.0, 34.0],
           Action::DoubleCancel, skin, mouse);
}

/// Modal level prompt before generating charts. The text box accepts
/// comma-separated integers; confirming generates one chart per level. Also
/// used by the exporter, whose pending copy resumes after generation, so the
/// title names the batch instead of a single song in that case. The three
/// style toggles pick the chord/run profile, not the level.
fn draw_chart_prompt(out: &mut Frame, hits: &mut Hits, app: &App, skin: &Skin, vp: Viewport, mouse: Mouse) {
    let Some(pr) = &app.chart_prompt else { return };
    backdrop(hits, vp);
    let w = 420.0;
    let h = 290.0;
    let x = (vp.w - w) * 0.5;
    let y = (vp.h - h) * 0.5;
    rect(out, 0.0, 0.0, vp.w, vp.h, Color::new(0.0, 0.0, 0.0, 0.72));
    rect(out, x, y, w, h, skin.key_cap);
    let label_text = match &pr.export_after {
        Some(req) if req.indices.len() > 1 =>
            format!("导出前生成谱面（{} 首待导出）", req.indices.len()),
        _ => {
            let title = app.songs.get(pr.row.song).map(|s| s.title.as_str()).unwrap_or("");
            format!("生成谱面「{}」", title.chars().take(20).collect::<String>())
        }
    };
    label(out, &label_text, x + 20.0, y + 36.0, TXT_SMALL, skin.text);
    label(out, "输入要生成的等级，多个等级以逗号分隔", x + 20.0, y + 62.0, TXT_SMALL, skin.dim);
    let text = app.edit.as_ref()
        .filter(|(f, _)| *f == EditField::ChartDiff)
        .map(|(_, t)| t.as_str()).unwrap_or("");
    let box_r = [x + 20.0, y + 76.0, w - 40.0, 34.0];
    rect(out, box_r[0], box_r[1], box_r[2], box_r[3], skin.field);
    label(out, text, box_r[0] + 8.0, box_r[1] + 23.0, TXT_SMALL, skin.text);
    hits.push(Hit { rect: box_r, action: Action::Noop });
    // Difficulty-slot style is chosen here, independently of the levels in
    // the box above: it changes chord / run habits, not density.
    label(out, "和弦与连打风格", x + 20.0, y + 122.0, TXT_SMALL, skin.dim);
    let sw = (w - 40.0 - 2.0 * 8.0) / 3.0;
    for (k, name) in ["简单", "普通", "困难"].iter().enumerate() {
        toggle_button(out, hits, name,
                      [x + 20.0 + k as f32 * (sw + 8.0), y + 134.0, sw, 32.0],
                      TXT_SMALL, pr.diff_style == k as u8,
                      Action::ChartGenStyle(k as u8), skin, mouse);
    }
    toggle_button(out, hits, "包含 2P 谱面",
                  [x + 20.0, y + 178.0, w - 40.0, 32.0],
                  TXT_SMALL, pr.with_2p, Action::ChartGenToggle2P, skin, mouse);
    button(out, hits, "生成谱面",
           [x + 20.0, y + h - 56.0, 180.0, 38.0], Action::ChartGenConfirm, skin, mouse);
    button(out, hits, "取消",
           [x + 220.0, y + h - 56.0, 180.0, 38.0], Action::ChartGenCancel, skin, mouse);
}

/// Modal progress panel for the worker-driven chart-generation job. The
/// backdrop swallows clicks; the bar is completed steps / total (one analyse
/// and one per level, for every song) and the text names the current phase,
/// both from `progress`.
fn draw_chart_progress(out: &mut Frame, hits: &mut Hits, app: &App, skin: &Skin, vp: Viewport) {
    let Some(job) = &app.chart_job else { return };
    backdrop(hits, vp);
    let w = 420.0;
    let h = 150.0;
    let x = (vp.w - w) * 0.5;
    let y = (vp.h - h) * 0.5;
    rect(out, 0.0, 0.0, vp.w, vp.h, Color::new(0.0, 0.0, 0.0, 0.72));
    rect(out, x, y, w, h, skin.key_cap);
    center(out, "正在生成谱面", y + 40.0, TXT_LARGE, skin.text);
    label(out, &crate::game::chart_progress_text(job), x + 20.0, y + 78.0, TXT_SMALL, skin.dim);
    let (done, total) = job.progress();
    let frac = (done as f32 / total.max(1) as f32).clamp(0.0, 1.0);
    rect(out, x + 20.0, y + 100.0, w - 40.0, 14.0, skin.field);
    rect(out, x + 20.0, y + 100.0, (w - 40.0) * frac, 14.0, skin.accent);
}

/// Modal panel for queued background work (library scan, replay scan,
/// export, import preparation, song start). `done`/`total` come from the
/// worker: only the jobs that report a real total (import preparation, replay
/// scan) get a determinate bar. A zero total means the size is NOT known, so
/// the panel shows a moving Busy Indicator instead of a fake progress bar.
fn draw_bg_progress(out: &mut Frame, hits: &mut Hits, app: &App, skin: &Skin, vp: Viewport) {
    let Some(job) = app.bg_jobs.first() else { return };
    backdrop(hits, vp);
    let w = 420.0;
    let h = 150.0;
    let x = (vp.w - w) * 0.5;
    let y = (vp.h - h) * 0.5;
    rect(out, 0.0, 0.0, vp.w, vp.h, Color::new(0.0, 0.0, 0.0, 0.72));
    rect(out, x, y, w, h, skin.key_cap);
    center(out, job.title, y + 40.0, TXT_LARGE, skin.text);
    let done = job.done.load(std::sync::atomic::Ordering::Relaxed);
    let total = job.total.load(std::sync::atomic::Ordering::Relaxed);
    let text = if total > 0 { format!("{done} / {total}") } else { "处理中…".to_string() };
    label(out, &text, x + 20.0, y + 78.0, TXT_SMALL, skin.dim);
    let track_w = w - 40.0;
    rect(out, x + 20.0, y + 100.0, track_w, 14.0, skin.field);
    if total > 0 {
        // Determinate: the worker knows its step count and advances `done`
        // once per step (classification entries / replay files).
        let frac = (done as f32 / total as f32).clamp(0.0, 1.0);
        rect(out, x + 20.0, y + 100.0, track_w * frac, 14.0, skin.accent);
    } else {
        // Indeterminate: a fixed-width accent block sweeps the track back and
        // forth. No progress is implied, so a stalled or slow worker cannot
        // make a bar sit at a misleading percentage. The modal already owes
        // a frame every gate while `bg_jobs` is non-empty, so this animates.
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let phase = (t / 1.4) % 1.0;
        let tri = if phase < 0.5 { phase * 2.0 } else { 2.0 - phase * 2.0 };
        let bw = track_w * 0.28;
        let bx = x + 20.0 + (track_w - bw) * tri as f32;
        rect(out, bx, y + 100.0, bw, 14.0, skin.accent);
    }
}

fn draw_select(
    out: &mut Frame,
    hits: &mut Hits,
    cover_songs: &mut Vec<usize>,
    app: &App,
    skin: &Skin,
    vp: Viewport,
    mouse: Mouse,
    cache: &ListCache,
) -> (usize, usize) {
    out.push(Draw::Clear(skin.bg));
    let w = vp.w;
    let h = vp.h;
    // 按钮 / 输入框宽度随窗口宽、高度随窗口高线性放大；默认 1280x768 下
    // 取整后与原有尺寸完全一致。字号始终不变（gfx 只有一套字形位图）。
    let sz = SelectSizes::new(vp);
    // 右侧三个主按钮占 w-28 往左 3×main_w+2×8；左侧两行工具区到 auto_x-12。
    let left_w = (w - 28.0 - 3.0 * sz.main_w - 2.0 * 8.0 - 12.0 - 24.0).max(0.0);

    // ---------- 第一行：标题 / 曲库 / 设置 ----------
    label(out, "o2mania-rs", 24.0, 48.0, TXT_LARGE, skin.accent);
    label(out, "O2Mania Rust重制", 24.0, 68.0, TXT_SMALL, skin.dim);
    let top_bw = sz.top_bw;
    let lib_x = w - 28.0 - 3.0 * (top_bw + 8.0);
    // 帧率与两个顶栏按钮同 y、同高、同字号、同 8px 间距，像第三格一样
    // 排在「曲库管理」左侧；只在设置里打开帧率显示时出现。
    if app.config.show_fps {
        box_text(out, &format!("帧率 {:.0}", app.fps), [lib_x - 8.0 - top_bw, 28.0, top_bw, sz.top_bh], TXT_SMALL, skin.accent, true);
    }
    button(
        out, hits, "曲库管理",
        [lib_x, 28.0, top_bw, sz.top_bh],
        Action::OpenLibraries, skin, mouse,
    );
    button(
        out, hits, "回放管理",
        [lib_x + (top_bw + 8.0), 28.0, top_bw, sz.top_bh],
        Action::OpenReplays, skin, mouse,
    );
    button(
        out, hits, "设置",
        [w - 28.0 - (top_bw + 8.0), 28.0, top_bw, sz.top_bh],
        Action::OpenSettings, skin, mouse,
    );
    let divider1 = 28.0 + sz.top_bh + 12.0;
    line(out, 24.0, divider1, w - 24.0, divider1, 1.0, skin.divider);

    // ---------- 第二行：流派复选 / 等级 / 歌曲类型 / 搜索 / 数量 ----------
    // 上分隔线 → 筛选行顶 = FILTER_PAD，与搜索框→搜索按钮、筛选行底→下分隔线相同。
    let fy = divider1 + FILTER_PAD;
    // 筛选行按钮高度收窄，减少文字上下的空白。
    let fh = sz.fh;
    let f = &app.filter;
    let (gap, search_w) = select_layout(w, left_w, &sz);
    let fw = sz.fw;
    // 流派按钮按 filter_w(TXT_SMALL) 估宽，与输入框同 y 同高；整行字号统一
    // 为 FILTER_FS，所有按钮之间的间隔一律取 gap。
    label(out, "流派", 24.0, fy + fh * 0.5 + 6.0, FILTER_FS, skin.dim);
    let mut fx = 58.0;
    for (i, name) in OjnHeader::GENRES.iter().enumerate() {
        let bw = sw(filter_w(name), vp);
        toggle_button(
            out, hits, name,
            [fx, fy, bw, fh],
            FILTER_FS, f.genres.get(i).copied().unwrap_or(false),
            Action::ToggleGenre(i as u8), skin, mouse,
        );
        fx += bw + gap;
    }
    // 筛选行的等级区间（下限~上限），无条件显示；表头「等级」排序按钮
    // 右侧的「难度」复选才只在按等级排序时出现。
    label(out, "等级", fx, fy + fh * 0.5 + 6.0, FILTER_FS, skin.dim);
    fx += sz.level_label_w;
    // 生效配色与 toggle_button 的 on 态一致，上下限两个输入框共用一份。
    let level_hi = Some((skin.accent, skin.bg));
    let min_ph = f.level_min.to_string();
    edit_box(
        out, hits, [fx, fy, sz.level_box_w, fh],
        edit_text(app, EditField::LevelMin).unwrap_or(""),
        &min_ph,
        edit_text(app, EditField::LevelMin).is_some(),
        Action::FocusLevelMin, skin,
        // 下限值生效（>0）时用与等级上限框相同的生效配色。
        if f.level_min > 0 { level_hi } else { None },
    );
    fx += sz.level_box_w;
    label(out, "~", fx + 4.0, fy + fh * 0.5 + 6.0, FILTER_FS, skin.dim);
    fx += sz.tilde_w;
    let max_ph = if f.level_max >= 99 {
        "不限".to_string()
    } else {
        f.level_max.to_string()
    };
    edit_box(
        out, hits, [fx, fy, sz.level_box_w, fh],
        edit_text(app, EditField::LevelMax).unwrap_or(""),
        &max_ph,
        edit_text(app, EditField::LevelMax).is_some(),
        Action::FocusLevelMax, skin,
        // 「等级筛选生效」=区间已偏离默认 0..99；用生效按钮的填充色和文字色。
        if f.level_min > 0 || f.level_max < 99 { level_hi } else { None },
    );
    fx += sz.level_box_w + gap;
    // 谱面格式复选统一宽度 fw；FORMAT_IMPLEMENTED 之后的格式画成置灰且
    // 不注册命中矩形，点击不会改变筛选状态。
    for (i, name) in FORMAT_NAMES.iter().enumerate() {
        let r = [fx, fy, fw, fh];
        if i < FORMAT_IMPLEMENTED {
            toggle_button(
                out, hits, name, r, FILTER_FS, f.formats[i],
                Action::ToggleFormat(i as u8), skin, mouse,
            );
        } else {
            disabled_button(out, name, r, FILTER_FS, skin, vp.scale);
        }
        fx += fw + gap;
    }
    // 曲库的启用 / 停用统一在曲库管理里处理，选曲筛选不再重复提供曲库下拉。
    // 搜索框→「搜索」按钮取 FILTER_PAD，其余按钮间隔仍是统一 gap。
    let search_x = fx;
    let search_focused = edit_text(app, EditField::Search).is_some();
    let search_text = edit_text(app, EditField::Search).unwrap_or(&f.search);
    // 获得焦点时隐藏「搜索歌曲」占位符，只留光标；失焦后才恢复。
    let placeholder = if search_focused { "" } else { "搜索歌曲" };
    edit_box(
        out, hits, [search_x, fy, search_w, fh],
        search_text, placeholder,
        search_focused,
        Action::FocusSearch, skin, None,
    );
    let count_x = w - 142.0;
    let search_btn_x = search_x + search_w + FILTER_PAD;
    // 搜索生效时用激活按钮的填充色 / 文字色（与筛选开关同一套 on 状态）。
    let search_active = !f.search.trim().is_empty();
    toggle_button(
        out, hits, "搜索",
        [search_btn_x, fy, sz.search_btn_w, fh],
        FILTER_FS, search_active, Action::Search, skin, mouse,
    );
    let reset_x = search_btn_x + sz.search_btn_w + gap;
    button_sized(
        out, hits, "重置",
        [reset_x, fy, sz.search_btn_w, fh],
        FILTER_FS, Action::ClearFilters, skin, mouse,
    );

    // 代表行与 cache.display 等长，光标 / 滚动条 / 跳转栏都按它下标。
    let vis = &cache.repr;
    let pinned_len = cache.pinned_len;
    // 按等级排序时列表把每个难度段各算一首，总数也用同样的口径。
    let total = if app.sort == SortKey::Level {
        app.songs
            .iter()
            .map(|s| Difficulty::ALL.iter().filter(|&&d| s.has(d)).count())
            .sum::<usize>()
    } else {
        app.songs.len()
    };
    // 聚合行按组内谱面数计入，保持「共 N 首」的谱面口径与右侧总数一致。
    let shown: usize = cache
        .display
        .iter()
        .skip(pinned_len)
        .map(|d| match d {
            DisplayRow::Group(g) => g.songs.len(),
            DisplayRow::Song(_) => 1,
        })
        .sum();
    label(
        out,
        &format!("共 {} / {} 首", shown, total),
        count_x.max(reset_x + sz.search_btn_w + gap), fy + fh * 0.5 + 6.0, FILTER_FS, skin.accent,
    );
    line(out, 24.0, fy + fh + FILTER_PAD, w - 24.0, fy + fh + FILTER_PAD, 1.0, skin.divider);

    // ---------- 表头行：排序 + 封面尺寸 ----------
    let hy = fy + fh + 14.0;
    let hh = sz.hh;
    let heads = ["歌曲名", "文件名", "文件夹", "等级", "BPM", "时长", "收藏"];
    let cover_x = w - 28.0 - sz.cover_btn_w;
    // Header background ends before the cover-size button, so the two never
    // overlap (the button paints its own field/hover background).
    rect(out, 20.0, hy, cover_x - 8.0 - 20.0, hh, skin.field);
    let mut hx = 28.0;
    for (i, name) in heads.iter().enumerate() {
        // 难度复选在「等级」按钮右侧、「BPM」按钮之前（i==4 循环开头），
        // 只在按等级排序时出现。文件夹排序插在文件名与等级之间，所以
        // 等级现在是第 4 个表头。
        if i == 4 && app.sort == SortKey::Level {
            let (doff, dstep, dbw, dh) = (sw(36.0, vp), sw(48.0, vp), sw(44.0, vp), sh(24.0, vp));
            label(out, "难度", hx, hy + hh * 0.5 + 5.0, TXT_SMALL, skin.dim);
            for (j, d) in Difficulty::ALL.iter().enumerate() {
                toggle_button(out, hits, d.short(), [hx + doff + j as f32 * dstep, hy + (hh - dh) * 0.5, dbw, dh], TXT_SMALL, f.difficulties[j], Action::ToggleDifficulty(j as u8), skin, mouse);
            }
            hx += doff + 3.0 * dstep + 8.0;
        }
        let bw = sz.head_btn_w.min((cover_x - hx).max(sw(48.0, vp)));
        let hr = [hx, hy, bw, hh];
        center_in(out, &format!("{}{}", name, sort_arrow(app, SortKey::from_index(i as u8))), hr, TXT_SMALL, if app.sort == SortKey::from_index(i as u8) { skin.accent } else { skin.text });
        hits.push(Hit { rect: hr, action: Action::SortBy(i as u8) });
        hx += bw;
    }
    button(
        out, hits,
        &format!("封面：{}", app.cover_size.label()),
        [cover_x, hy, sz.cover_btn_w, hh],
        Action::CycleCoverSize, skin, mouse,
    );
    line(out, 24.0, hy + hh + 4.0, w - 24.0, hy + hh + 4.0, 1.0, skin.divider);

    // ---------- 歌曲列表 ----------
    let list_top = hy + hh + 10.0;
    // 分隔线在按钮区上方 8px；按钮下边距窗口下边也为 8px，上下留白对称。
    let bottom_top = h - sz.main_h - 8.0;
    let (cw, ch) = app.cover_size.size();
    // 堆叠聚合行：每张封面缩到槽位的 92.5%（大档即 148x111），与槽位同比例。
    let card_w = cw * 148.0 / 160.0;
    let card_h = ch * 111.0 / 120.0;
    let row_h = app.cover_size.row_h();
    let lines = app.cover_size.lines();
    let max_rows = ((bottom_top - list_top - 4.0) / row_h).max(2.0) as usize;
    let start = app
        .select
        .scroll
        .min(vis.len().saturating_sub(max_rows));
    let groups = &cache.groups;
    // 快速跳转栏与滚动条都画在歌曲列表区内：列表矩形是 [20, w-20]。
    // 锚点边长与滚动 ▲▼ 按钮尺寸固定，不随窗口放大；栏高 / 轨道高仍由
    // bottom_top 决定，随窗口高度变化。锚点文字仍是 TXT_SMALL。
    let jx = 20.0;
    let jd = 24.0;
    let jw = jd + 2.0; // 左右各 1px 边距
    let sb_w = jw;
    let sb_x = w - 20.0 - sb_w;

    if app.songs.is_empty() {
        label(out, "没有找到歌曲", 28.0, list_top + 30.0, TXT_LARGE, skin.text);
        label(out, "点右上角「曲库管理」添加歌曲文件夹。", 28.0, list_top + 62.0, TXT_SMALL, skin.accent);
        label(out, &format!("默认目录：{}", app.config.songs_dir.display()), 28.0, list_top + 92.0, TXT_SMALL, skin.dim);
    } else if vis.is_empty() {
        label(out, "没有曲目符合当前筛选条件。", 28.0, list_top + 30.0, TXT_LARGE, skin.text);
        label(out, "点「重置」清空筛选，或调整等级 / 流派 / 搜索词。", 28.0, list_top + 60.0, TXT_SMALL, skin.dim);
    } else {
        for (pos, item) in cache.display.iter().enumerate().skip(start).take(max_rows) {
            let group = match item {
                DisplayRow::Group(g) => Some(g),
                DisplayRow::Song(_) => None,
            };
            let row = item.row().unwrap_or_else(|| group.unwrap().first);
            let song = &app.songs[row.song];
            if let Some(g) = group {
                cover_songs.extend(g.covers.iter().copied());
            } else {
                cover_songs.push(row.song);
            }
            let d = row.difficulty;
            let checked = group.is_none() && app.selected.contains(&row);
            let focused = pos == app.select.cursor;
            // 单选态的 cursor 只是内部滚动/播放位置，不代表已选中。若把它
            // 也当选中外观，开程序时 cursor=0 会让最顶端那首凭空高亮成
            // 「已选中」；只有真正勾选的行才有选中外观。多选态保留光标指示。
            let active = checked || (app.multi_select && focused);
            // 筛选不包含的已选歌曲置顶在列表顶端，用警示色小条标出。
            let extra = pos < pinned_len;
            let y = list_top + (pos - start) as f32 * row_h;
            let r = [jx + jw, y, sb_x - (jx + jw), row_h];
            if active {
                rect(out, r[0], r[1], r[2], r[3], skin.select_hi);
            } else if hovered(r, mouse) {
                rect(out, r[0], r[1], r[2], r[3], skin.hover);
            }
            if active {
                rect(out, r[0], r[1], 3.0, r[3], skin.accent);
            } else if extra {
                rect(out, r[0], r[1], 3.0, r[3], skin.warn);
            }

            // 展开组的成员行整体右移，让左侧空出折叠按钮的位置；聚合行
            // 本身不缩进。文字区右端不动，tw 会随缩进自动收窄。
            let expanded = cache
                .expanded_range
                .map_or(false, |(s, n, _)| pos >= s && pos < s + n);
            let cx = jx + jw + 8.0 + if expanded { 26.0 } else { 0.0 };
            // 封面 + 收藏红心（左上角）。聚合行把前几张封面错开叠成一摞。
            let cy = y + 4.0;
            if let Some(g) = group {
                // 三张封面把剩余宽 / 高均分成 (4, 3) 的对角错开，整体落在
                // 160x120 槽位内；边框取 1 个整数物理像素，与置灰按钮同口径，
                // 避免非整数缩放下粗细不一。
                let n = g.covers.len().max(1) as f32;
                let step_x = (cw - card_w) / n;
                let step_y = (ch - card_h) / n;
                let border = hair(vp.scale);
                // 封面矩形本身也对齐物理网格，边框露出的四边才恒为 1 个整数
                // 物理像素（否则未对齐的封面边界会把某一边吃掉半像素）。
                let q = |v: f32| px_snap(v, vp.scale);
                let (cw_p, ch_p) = (q(card_w), q(card_h));
                // 从最底层（偏移最大）画到最上层，每层加一圈暗边框当卡边。
                for (k, &si) in g.covers.iter().enumerate().rev() {
                    let x = q(cx + k as f32 * step_x);
                    let y = q(cy + k as f32 * step_y);
                    rect_px(out, x - border, y - border,
                            cw_p + 2.0 * border, ch_p + 2.0 * border,
                            skin.divider, vp.scale);
                    match app.covers.get(si) {
                        Some(CoverState::Ready(_)) => {
                            out.push(Draw::Cover { song: si, x, y, w: cw_p, h: ch_p });
                        }
                        _ => rect(out, x, y, cw_p, ch_p, skin.key_cap),
                    }
                }
                // 右上角标出张数，堆叠看不清时仍能分辨是聚合行。大封面的
                // 槽位有 160x120，数字改用 TXT_LARGE 并配更宽的居中盒；中/小
                // 档槽位窄，保持 TXT_SMALL 与原来的 20x18 盒不变。
                let (badge, badge_fs) = if app.cover_size == CoverSize::Large {
                    ([cx + cw - 52.0, cy + 4.0, 48.0, 30.0], TXT_LARGE)
                } else {
                    ([cx + cw - 22.0, cy + 4.0, 20.0, 18.0], TXT_SMALL)
                };
                center_in(out, &g.songs.len().to_string(), badge, badge_fs, skin.text);
            } else {
                match app.covers.get(row.song) {
                    Some(CoverState::Ready(_)) => {
                        out.push(Draw::Cover { song: row.song, x: cx, y: cy, w: cw, h: ch });
                    }
                    Some(CoverState::Missing) => {
                        rect(out, cx, cy, cw, ch, skin.key_cap);
                        if ch >= 80.0 {
                            label(out, "无封面", cx + 8.0, cy + ch * 0.5, TXT_SMALL, skin.dim);
                        }
                    }
                    _ => rect(out, cx, cy, cw, ch, skin.field),
                }
            }
            if group.is_none() && is_favorite(app, row.song) {
                // 深色偏移 1px 的投影代替实心背景块，封面亮部也不糊成一团。
                label(out, "♥", cx + 4.0, cy + 18.0, TXT_SMALL, Color::new(0.0, 0.0, 0.0, 0.75));
                label(out, "♥", cx + 3.0, cy + 17.0, TXT_SMALL, Color::new(1.0, 0.28, 0.38, 1.0));
            }

            // 按等级排序时每行已是一个难度段，去掉行内难度按钮；BMS 一个
            // 文件只有一张谱面，也不显示。其余排序靠按钮切换 OJN 谱面难度，
            // 文字区给它们让出位置。
            let show_diff_buttons = app.sort != SortKey::Level
                && group.is_none()
                && song.format == SongFormat::Ojn;
            let dbw = 52.0;
            let dbx = sb_x - 8.0 - 3.0 * (dbw + 4.0);
            let tx = cx + cw + 12.0;
            let text_right = if show_diff_buttons { dbx - 8.0 } else { sb_x - 8.0 };
            let tw = (text_right - tx).max(40.0);
            let color = if active { skin.text } else { skin.dim };
            let mark = if group.is_some() {
                "+"
            } else if app.multi_select {
                if checked { "[√]" } else { "[ ]" }
            } else {
                if checked { ">" } else { " " }
            };
            // 按等级排序时一行就是一个难度段，OJN 歌名右侧标出是哪一段。
            let title = if app.sort == SortKey::Level && song.format == SongFormat::Ojn {
                format!("{} [{}]", song.title, d.label())
            } else {
                song.title.clone()
            };
            let title = if extra {
                format!("(已选·筛选外) {}", title)
            } else {
                title
            };
            let file = song.display_filename().into_owned();
            let dur = fmt_duration(song.duration_s(d));
            let lv = level_text(song, d, app.sort == SortKey::Level);
            // No-chart songs have no detected BPM until a chart is generated;
            // show a dash rather than a misleading "BPM 0.0".
            let bpm = if song.bpm > 0.0 {
                format!("BPM {:.1}", song.bpm)
            } else {
                "—".to_string()
            };
            let fields: Vec<String> = if let Some(g) = group {
                vec![
                    format!("{} {}", mark, g.name),
                    g.artist.clone(),
                    g.genre.clone(),
                    "—".to_string(),
                    format!("等级 {}", g.level),
                    format!("BPM {}", g.bpm),
                    format!("{} 张谱面", g.songs.len()),
                ]
            } else {
                vec![
                    format!("{} {}", mark, title),
                    song.artist.clone(),
                    song.genre_display.clone(),
                    dur,
                    lv,
                    bpm,
                    file,
                ]
            };
            let sub = if checked { skin.text } else { skin.dim };
            let scroll = hovered(r, mouse);
            match lines {
                1 => row_line(out, &fields.join(" | "), tx, y + ch * 0.5 + 5.0, tw, TXT_SMALL, color, scroll),
                2 => {
                    row_line(out, &fields[..4].join(" | "), tx, y + 32.0, tw, TXT_SMALL, color, scroll);
                    row_line(out, &fields[4..].join(" | "), tx, y + 62.0, tw, TXT_SMALL, sub, scroll);
                }
                _ => {
                    // 160x120 slot: three evenly spaced lines inside row_h=128.
                    row_line(out, &fields[0], tx, y + 34.0, tw, TXT_LARGE, color, scroll);
                    row_line(out, &fields[1..4].join(" | "), tx, y + 72.0, tw, TXT_SMALL, sub, scroll);
                    row_line(out, &fields[4..].join(" | "), tx, y + 110.0, tw, TXT_SMALL, skin.dim, scroll);
                }
            }

            // 整行点击：聚合行展开，单曲行照常勾选 / 聚焦。
            if let Some(g) = group {
                hits.push(Hit { rect: r, action: Action::ToggleGroup(g.id) });
                // 堆叠封面也点成展开，不打开某张单独的大图。
                let n = g.covers.len().max(1) as f32;
                hits.push(Hit {
                    rect: [cx, cy,
                           card_w + g.covers.len().saturating_sub(1) as f32 * (cw - card_w) / n,
                           card_h],
                    action: Action::ToggleGroup(g.id),
                });
            } else {
                hits.push(Hit {
                    rect: r,
                    action: Action::ToggleRow(row.song, d.index() as u8),
                });
                // 封面单独可点：排在整行命中之后，点小图看大图而不是勾选。
                hits.push(Hit {
                    rect: [cx, cy, cw, ch],
                    action: Action::ViewCover(row.song),
                });
            }
            // 当前展开层的每一行（成员行或第二层组行）都带同一层的收起
            // 按钮：放在封面左侧、整行垂直居中。歌曲层展开时这里只有歌曲
            // 级按钮，不再画文件夹级的收起按钮。展开增量 26 + 基础缩进 8
            // = 34 = gap*2 + bh，故行左边缘到按钮、按钮到封面各留 7px。
            if expanded {
                if let Some((_, _, gid)) = cache.expanded_range {
                    const BH: f32 = 20.0;
                    const GAP: f32 = 7.0;
                    let fr = [cx - GAP - BH, y + (row_h - BH) * 0.5, BH, BH];
                    rect(out, fr[0], fr[1], fr[2], fr[3], skin.field);
                    // 画一条真正几何居中的横杠，而不是让 "-" 字形受字体
                    // 左右 bearing 影响而偏一点。
                    let dash_w = 10.0;
                    let dash_h = 2.0;
                    rect(
                        out,
                        fr[0] + (BH - dash_w) * 0.5,
                        fr[1] + (BH - dash_h) * 0.5,
                        dash_w,
                        dash_h,
                        skin.text,
                    );
                    hits.push(Hit { rect: fr, action: Action::ToggleGroup(gid) });
                }
            }
            if show_diff_buttons {
                let dby = y + (row_h - 24.0) * 0.5;
                for (i, &di) in Difficulty::ALL.iter().enumerate() {
                    let br = [dbx + i as f32 * (dbw + 4.0), dby, dbw, 24.0];
                    let selected = app
                        .song_difficulty
                        .get(row.song)
                        .copied()
                        .unwrap_or(di)
                        == di;
                    toggle_button(out, hits, di.short(), br, TXT_SMALL, selected, Action::SetSongDifficulty(row.song, i as u8), skin, mouse);
                }
            }
        }
    }

    // ---------- 列表内右侧滚动条：只滚动列表，不改动选择 ----------
    // 滚动条与快速跳转栏共用同一段纵向范围：上距上方分隔线、下距下方
    // 分隔线都是 BAR_PAD，两条与分隔线的间距完全相同。
    const BAR_PAD: f32 = 8.0;
    let bar_top = hy + hh + 4.0 + BAR_PAD;
    let total_h = (bottom_top - 8.0 - BAR_PAD - bar_top).max(0.0);
    let total_y = bar_top;
    let btn_h = sb_w;
    let sb_h = (total_h - 2.0 * btn_h).max(0.0);
    let sb_y = total_y + btn_h;
    // 列表短到无需滚动时整组隐藏。
    if vis.len() > max_rows {
        // 两个按钮占用总高度预算，文字水平居中，与轨道同一 x。
        button(out, hits, "▲", [sb_x, total_y, sb_w, btn_h], Action::ScrollTop, skin, mouse);
        button(
            out, hits, "▼",
            [sb_x, sb_y + sb_h, sb_w, btn_h],
            Action::ScrollBottom, skin, mouse,
        );
        rect(out, sb_x, sb_y, sb_w, sb_h, skin.progress_track);
        let thumb_h = (sb_h * (max_rows as f32 / vis.len() as f32)).max(18.0).min(sb_h);
        let denom = vis.len().saturating_sub(max_rows).max(1);
        let f = (start as f32 / denom as f32).min(1.0);
        rect(out, sb_x, sb_y + (sb_h - thumb_h) * f, sb_w, thumb_h, skin.accent.with_alpha(0.75));
        // 轨道等分 20 段给出命中矩形；game::update 仅在指针落在这条轨道
        // 内时按 y 的比例换算滚动位置（按住拖动才放 8px 容差），所以点击
        // 和拖动都有效，但轨道上方的 ▲ 按钮、下方的 ▼ 按钮各自只响应
        // 自己这个方块。
        const SB_SEG: usize = 20;
        let seg_h = sb_h / SB_SEG as f32;
        for i in 0..SB_SEG {
            hits.push(Hit {
                rect: [sb_x, sb_y + i as f32 * seg_h, sb_w, seg_h + 0.5],
                action: Action::ScrollBar(i as u8),
            });
        }
    }

    // ---------- 列表内左侧快速跳转 ----------
    // 背景与右侧滚动条共用 bar_top / total_h，上下与分隔线等距；条目是
    // 正方形，水平居中于背景、左右各留 1px，垂直间距 2px。
    // 两层栏时锚点（level 1）比锚点分组（level 0）小一号，两者文字仍是
    // TXT_SMALL，不随尺寸缩小。单层栏所有条目保持原尺寸。
    // 一屏放不下时，鼠标移入锚点后滚轮滚动锚点栏（不滚动歌曲列表）。
    let bg_y = bar_top;
    let jump_max_h = total_h;
    // 名称排序是两层栏（6 个分类 + 展开分类下的锚点），其它排序单层。
    // 无条目时连栏背景一起隐藏（时长排序、空曲库、筛选无结果等）。
    let items = jump_items(app, groups);
    if !items.is_empty() {
        rect(out, jx, bg_y, jw, jump_max_h, skin.field);
    }
    const JGAP: f32 = 2.0;     // 垂直间距 2px
    let jump_two_level = app.sort.two_level();
    let anchor_d = if jump_two_level { jd * 0.75 } else { jd };
    let item_d = |it: &crate::game::JumpItem| {
        if jump_two_level && it.level == 1 { anchor_d } else { jd }
    };
    // 容量按最小条目高度估算，jump_scroll 的钳制因此不会越过绘制窗口；
    // 实际条数由 game::jump_capacity 从本帧 hits 反推，绘制与滚动同源。
    let n_show = ((jump_max_h + JGAP) / (anchor_d + JGAP)).floor() as usize;
    let max_j = items.len().saturating_sub(n_show.min(items.len()));
    // 可视窗口完全由 jump_scroll 决定：列表滚动后的自动展开 / 高亮定位在
    // game::sync_jump 里做，绘制端不再强拉窗口，否则用户滚轮会被立刻拽回。
    let jstart = app.select.jump_scroll.min(max_j);
    let mut jy = bg_y;
    for it in items.iter().skip(jstart).take(n_show) {
        let d = item_d(it);
        if jy + d > bg_y + jump_max_h + JGAP { break }
        let jr = [jx + (jw - d) * 0.5, jy, d, d];
        let over = hovered(jr, mouse);
        let bg = if it.active {
            skin.accent
        } else if it.expanded {
            skin.select_hi
        } else if over {
            skin.hover
        } else {
            skin.progress_track
        };
        let fg = if it.active {
            skin.bg
        } else if it.expanded || over {
            skin.text
        } else {
            skin.dim
        };
        rect(out, jr[0], jr[1], jr[2], jr[3], bg);
        center_in(out, &it.label, jr, TXT_SMALL, fg);
        hits.push(Hit { rect: jr, action: it.action });
        jy += d + JGAP;
    }

    // ---------- 列表下方：两行工具区 + 右侧主按钮 ----------
    line(out, 24.0, bottom_top - 8.0, w - 24.0, bottom_top - 8.0, 1.0, skin.divider);
    let by = bottom_top;
    const BB_FS: f32 = TXT_SMALL;
    let row2_y = by + sz.bb_h + sz.row_gap;
    let main_h = sz.main_h;
    // 右侧三个主按钮同宽同高：上边与上行上边、下边与下行下边对齐。
    let main_w = sz.main_w;
    let main_gap = 8.0;
    let right_x = w - 28.0;
    let double_x = right_x - main_w;
    let play_x = double_x - main_gap - main_w;
    let auto_x = play_x - main_gap - main_w;

    // ---------- 上行：单选/多选、全选、取消选择、已选信息、顺序/随机 ----------
    let info_w = (left_w - 4.0 * sz.bb_w - 4.0 * gap).max(20.0);
    let mut ux = 24.0;
    button_sized(
        out, hits,
        if app.multi_select { "多选" } else { "单选" },
        [ux, by, sz.bb_w, sz.bb_h], BB_FS, Action::ToggleMultiSelect, skin, mouse,
    );
    ux += sz.bb_w + gap;
    if app.multi_select {
        button_sized(out, hits, "全选", [ux, by, sz.bb_w, sz.bb_h], BB_FS, Action::ToggleSelectAll, skin, mouse);
    } else {
        disabled_button(out, "全选", [ux, by, sz.bb_w, sz.bb_h], BB_FS, skin, vp.scale);
    }
    ux += sz.bb_w + gap;
    button_sized(out, hits, "取消选择", [ux, by, sz.bb_w, sz.bb_h], BB_FS, Action::ClearSelection, skin, mouse);
    ux += sz.bb_w + gap;
    let info_x = ux;
    ux += info_w + gap;
    if app.multi_select {
        button_sized(
            out, hits,
            if app.random_order { "随机" } else { "顺序" },
            [ux, by, sz.bb_w, sz.bb_h], BB_FS, Action::ToggleOrder, skin, mouse,
        );
    } else {
        disabled_button(out, "顺序", [ux, by, sz.bb_w, sz.bb_h], BB_FS, skin, vp.scale);
    }
    // 警告临时占用「已选歌曲信息」这一格：3 秒后或触发选择 / 取消选择时恢复。
    let warn = crate::game::notice_text(app);
    let info = if let Some(msg) = warn {
        msg.to_string()
    } else if app.multi_select {
        let rows: Vec<_> = vis.iter().copied().filter(|r| app.selected.contains(r)).collect();
        let secs: u32 = rows
            .iter()
            .map(|r| app.songs[r.song].duration_s(r.difficulty))
            .sum();
        format!("已选 {} 首 · 总时长 {}", rows.len(), fmt_duration(secs))
    } else if let Some(&r) = vis.iter().find(|r| app.selected.contains(r)) {
        // 单选态只显示真正选中的那首；未选择时留空，不再默认报出顶端行。
        let s = &app.songs[r.song];
        // BMS 没有 EX/NM/HD 三段，单选信息里不再标「简单 / 普通 / 困难」。
        let head = if s.format.is_single_chart() {
            s.title.clone()
        } else {
            format!("{} | {}", s.title, r.difficulty.label())
        };
        format!(
            "{} | 等级 {} | {}",
            head, s.level(r.difficulty),
            fmt_duration(s.duration_s(r.difficulty)),
        )
    } else {
        String::new()
    };
    out.push(Draw::TextClip {
        text: info,
        x: info_x,
        y: by + sz.bb_h * 0.5 + 6.0,
        w: info_w,
        size: TXT_SMALL,
        color: if warn.is_some() { skin.warn } else { skin.accent },
        scroll: warn.is_none() && app.multi_select,
    });

    // ---------- 下行：下落速度、批量难度、键数、随机谱面、下落方式、生存 ----------
    // 不再分组：13 个控件彼此一律间隔 gap，两端与上行严格对齐。宽窗口下
    // 由「下落速度」标签（非按钮）吸收剩余宽度，按钮间间隔仍保持统一。
    let mut lx = 24.0;
    let adv = |x: &mut f32, w: f32| { let at = *x; *x += w + gap; at };
    let lower_sum = sz.speed_label_w + 2.0 * sz.speed_btn_w + sz.speed_box_w
        + 3.0 * sz.bulk_btn_w + 3.0 * sz.key_btn_w + 3.0 * sz.bb_w;
    let speed_label_w = sz.speed_label_w + (left_w - lower_sum - 12.0 * gap).max(0.0);

    // 下落速度显示改为输入框：失焦或回车时由 commit_edit 验证，不合法提示、合法才应用。
    label(out, "下落速度", lx, row2_y + sz.bb_h * 0.5 + 6.0, TXT_SMALL, skin.dim);
    lx += speed_label_w + gap;
    let b1 = adv(&mut lx, sz.speed_btn_w);
    let down_key = KeyBindings::display(app.config.keybinds.name_at((LANES + SH_SLOWER) as u8));
    button(out, hits, &down_key, [b1, row2_y, sz.speed_btn_w, sz.bb_h], Action::SpeedDown, skin, mouse);
    let speed_focused = edit_text(app, EditField::Speed).is_some();
    let speed_display = match edit_text(app, EditField::Speed) {
        Some(t) => t.to_string(),
        None => format!("{:.2}", app.config.scroll_speed),
    };
    let bx = adv(&mut lx, sz.speed_box_w);
    edit_box(out, hits, [bx, row2_y, sz.speed_box_w, sz.bb_h], &speed_display, "", speed_focused, Action::FocusSpeed, skin, None);
    let b2 = adv(&mut lx, sz.speed_btn_w);
    let up_key = KeyBindings::display(app.config.keybinds.name_at((LANES + SH_FASTER) as u8));
    button(out, hits, &up_key, [b2, row2_y, sz.speed_btn_w, sz.bb_h], Action::SpeedUp, skin, mouse);

    // 批量难度：非多选或按等级排序时整组置灰，保持位置稳定。
    let bulk = app.multi_select && app.sort != SortKey::Level;
    let names = ["全简单", "全普通", "全困难"];
    for (i, name) in names.iter().enumerate() {
        let at = adv(&mut lx, sz.bulk_btn_w);
        let r = [at, row2_y, sz.bulk_btn_w, sz.bb_h];
        if bulk {
            button_sized(out, hits, name, r, BB_FS, Action::BulkDifficulty(i as u8), skin, mouse);
        } else {
            disabled_button(out, name, r, BB_FS, skin, vp.scale);
        }
    }
    // 轨道数 3 / 5 / 7 互斥单选；少于 7 键时其余轨道由原版等价的 AUTO 演奏。
    for &n in [3u8, 5, 7].iter() {
        let at = adv(&mut lx, sz.key_btn_w);
        toggle_button(out, hits, &format!("{}键", n), [at, row2_y, sz.key_btn_w, sz.bb_h], BB_FS, app.key_count == n, Action::KeyCountSet(n), skin, mouse);
    }
    // 随机谱面：BMS 每次重摇分支，OJN 用混乱戒指式轨道置换。
    let r1 = adv(&mut lx, sz.bb_w);
    toggle_button(out, hits, "随机谱面", [r1, row2_y, sz.bb_w, sz.bb_h], BB_FS, app.random_chart, Action::ToggleRandomChart, skin, mouse);
    // 正常下落 / 4D Notes / Speed Bat 三态切换。
    let r2 = adv(&mut lx, sz.bb_w);
    button_sized(
        out, hits, crate::game::note_fx_label(app.note_fx),
        [r2, row2_y, sz.bb_w, sz.bb_h], BB_FS, Action::CycleNoteFx, skin, mouse,
    );
    let r3 = adv(&mut lx, sz.bb_w);
    toggle_button(out, hits, "生存模式", [r3, row2_y, sz.bb_w, sz.bb_h], BB_FS, app.survival, Action::ToggleSurvival, skin, mouse);

    let kb = &app.config.keybinds;
    let auto_sub = shortcut_label(kb, SH_AUTO_PLAY);
    let play_sub = shortcut_label(kb, SH_PLAY_START);
    button_colored(out, hits, "自动播放", [auto_x, by, main_w, main_h], TXT_LARGE, Action::AutoSelected, Color::new(0.18, 0.72, 0.38, 1.0), mouse, Some(&auto_sub));
    button_colored(out, hits, "播放", [play_x, by, main_w, main_h], TXT_LARGE, Action::PlaySelected, Color::new(0.20, 0.45, 0.92, 1.0), mouse, Some(&play_sub));
    // 双打：红色主按钮，打开左右两区角色选择窗口。
    button_colored(out, hits, "双打", [double_x, by, main_w, main_h], TXT_LARGE,
                   Action::OpenDouble, Color::new(0.86, 0.20, 0.20, 1.0), mouse, None);

    if app.audio.is_silent() {
        label(out, "[静音：没有音频设备]", w - 200.0, 68.0, TXT_SMALL, skin.dim);
    }

    // ---------- 歌曲右键菜单 ----------
    if let Some(m) = app.context {
        draw_context(out, hits, app, m, skin, vp, mouse);
    }

    // ---------- 封面大图（最上层模态） ----------
    if let Some((song, img)) = &app.cover_big {
        // 全屏背板吞掉下方所有点击并顺手关闭。
        hits.push(Hit { rect: [0.0, 0.0, w, h], action: Action::CloseCover });
        rect(out, 0.0, 0.0, w, h, Color::new(0.0, 0.0, 0.0, 0.86));
        let top = 64.0;
        let max_w = (w - 96.0).max(1.0);
        let max_h = (h - top - 64.0).max(1.0);
        // 按原始封面比例 letterbox；Draw::CoverBig 直接按 UV 铺满这个矩形。
        // 显示上限固定 800x600（曲库大封面的原始尺寸），窗口再大也不插值
        // 放大；atlas 上传最长边 ≤1024（800x600 等比后为 1024x768），在这里
        // 只会被下采样，画质无损。
        const BIG_MAX_W: f32 = 800.0;
        const BIG_MAX_H: f32 = 600.0;
        let k = (max_w / img.w as f32)
            .min(max_h / img.h as f32)
            .min(BIG_MAX_W / img.w as f32)
            .min(BIG_MAX_H / img.h as f32);
        let dw = img.w as f32 * k;
        let dh = img.h as f32 * k;
        let x = (w - dw) * 0.5;
        let y = top + (max_h - dh) * 0.5;
        rect(out, x - 2.0, y - 2.0, dw + 4.0, dh + 4.0, skin.divider);
        out.push(Draw::CoverBig { x, y, w: dw, h: dh });
        let title = app.songs.get(*song).map(|s| s.title.as_str()).unwrap_or("");
        center(out, title, 42.0, TXT_LARGE, skin.text);
        center(out, "点击任意处或按 Esc 关闭", h - 26.0, TXT_SMALL, skin.dim);
    }

    // ---------- 生成等级输入（最上层模态，含导出前的等级输入） ----------
    if app.chart_prompt.is_some() {
        draw_chart_prompt(out, hits, app, skin, vp, mouse);
    }
    if app.double_prompt.is_some() {
        draw_double_prompt(out, hits, app, skin, vp, mouse);
    }
    // ---------- 生成谱面进度（最上层模态） ----------
    if app.chart_job.is_some() {
        draw_chart_progress(out, hits, app, skin, vp);
    }

    (start, max_rows)
}

fn draw_context(
    out: &mut Frame,
    hits: &mut Hits,
    app: &App,
    m: ContextMenu,
    skin: &Skin,
    vp: Viewport,
    mouse: Mouse,
) {
    // 全屏背板吞掉菜单外的点击并顺手关掉菜单（不能用 Noop，否则关不掉）。
    hits.push(Hit { rect: [0.0, 0.0, vp.w, vp.h], action: Action::CloseContext });
    let bw = 180.0;
    let bulk = app.multi_select;
    // 无谱面歌曲（含已生成谱面的行）多一项「生成谱面」；多选态不显示，
    // 避免与批量操作挤在一起。
    let regen = !bulk && !m.confirm_delete && !m.confirm_bulk_delete
        && app.songs.get(m.song).is_some_and(|s| {
            s.format.is_song() || crate::chartgen::is_generated_chart(s)
        });
    let bh = if m.confirm_delete || m.confirm_bulk_delete {
        132.0
    } else if bulk {
        276.0
    } else if regen {
        196.0
    } else {
        160.0
    };
    let x = m.x.min(vp.w - bw - 12.0);
    let y = m.y.min(vp.h - bh - 12.0);
    rect(out, x, y, bw, bh, skin.key_cap);
    let title = app
        .songs
        .get(m.song)
        .map(|s| s.title.as_str())
        .unwrap_or("");
    label(out, &format!("{:.14}", title), x + 10.0, y + 24.0, TXT_SMALL, skin.dim);
    if m.confirm_delete {
        label(out, "确认删除 .ojn 和 .ojm？", x + 10.0, y + 52.0, TXT_SMALL, skin.error);
        label(out, "此操作不可恢复", x + 10.0, y + 72.0, TXT_SMALL, skin.dim);
        button(out, hits, "确认删除", [x + 10.0, y + 84.0, 76.0, 34.0], Action::ContextDeleteConfirm, skin, mouse);
        button(out, hits, "取消", [x + 94.0, y + 84.0, 76.0, 34.0], Action::CloseContext, skin, mouse);
    } else if m.confirm_bulk_delete {
        label(out, &format!("确认删除已选 {} 首？", app.selected.len()), x + 10.0, y + 52.0, TXT_SMALL, skin.error);
        label(out, "此操作不可恢复", x + 10.0, y + 72.0, TXT_SMALL, skin.dim);
        button(out, hits, "确认删除", [x + 10.0, y + 84.0, 76.0, 34.0], Action::ContextDeleteSelectedConfirm, skin, mouse);
        button(out, hits, "取消", [x + 94.0, y + 84.0, 76.0, 34.0], Action::CloseContext, skin, mouse);
    } else {
        let fav = is_favorite(app, m.song);
        button(
            out, hits,
            if fav { "取消收藏" } else { "收藏" },
            [x + 10.0, y + 34.0, bw - 20.0, 30.0],
            Action::ContextFavorite, skin, mouse,
        );
        button(out, hits, "删除", [x + 10.0, y + 68.0, bw - 20.0, 26.0], Action::ContextDelete, skin, mouse);
        button(
            out, hits, "打开文件所在位置",
            [x + 10.0, y + 98.0, bw - 20.0, 26.0],
            Action::ContextOpenLocation, skin, mouse,
        );
        button(
            out, hits, "导出歌曲",
            [x + 10.0, y + 128.0, bw - 20.0, 26.0],
            Action::ContextExport, skin, mouse,
        );
        if regen {
            button(
                out, hits, "生成谱面",
                [x + 10.0, y + 158.0, bw - 20.0, 26.0],
                Action::ContextGenerateCharts, skin, mouse,
            );
        }
        if bulk {
            // 多选态额外给出已选数量与三个批量操作，与单选的收藏/删除分开。
            // 上方「导出歌曲」占 y+128..154；label 的 y 是文字基线，小字号
            // 墨迹上沿按一个字号(12px)往上算，所以整块从 y+168 起排，留出空白。
            label(out, &format!("已选 {} 首", app.selected.len()), x + 10.0, y + 168.0, TXT_SMALL, skin.dim);
            // 混合或全未收藏时是「收藏已选」（补齐未收藏的）；全部已收藏
            // 时改成「取消收藏已选」，判定与动作同源，不会各判各的。
            let fav_caption = if app.selected_all_favorited() {
                "取消收藏已选"
            } else {
                "收藏已选"
            };
            button(
                out, hits, fav_caption,
                [x + 10.0, y + 176.0, bw - 20.0, 26.0],
                Action::ContextFavoriteSelected, skin, mouse,
            );
            button(
                out, hits, "导出已选",
                [x + 10.0, y + 206.0, bw - 20.0, 26.0],
                Action::ContextExportSelected, skin, mouse,
            );
            button(
                out, hits, "删除已选",
                [x + 10.0, y + 236.0, bw - 20.0, 26.0],
                Action::ContextDeleteSelected, skin, mouse,
            );
        }
    }
}

fn draw_libraries(
    out: &mut Frame,
    hits: &mut Hits,
    app: &App,
    skin: &Skin,
    vp: Viewport,
    mouse: Mouse,
) {
    out.push(Draw::Clear(skin.bg));
    let w = vp.w;
    let h = vp.h;
    let ui = &app.lib_ui;

    label(out, "曲库管理", 28.0, 52.0, TXT_LARGE, skin.accent);
    label(out, "每个曲库是一个文件夹，递归扫描其中的 O2JAM / BMS / DJMAX / VOS 谱面与 .pak 资源包。", 30.0, 78.0, TXT_SMALL, skin.dim);
    line(out, 28.0, 90.0, w - 28.0, 90.0, 1.0, skin.divider);
    // 添加文件夹界面把操作按钮放在这一行，不再画「< 返回」。
    if ui.browse.is_none() {
        button(out, hits, "返回", [w - 140.0, 98.0, 112.0, 36.0], Action::ClosePanel, skin, mouse);
    }

    if let Some((_, text)) = &ui.rename {
        backdrop(hits, vp);
        let px = 40.0;
        let pw = w - 80.0;
        rect(out, px - 12.0, 128.0, pw + 24.0, 190.0, skin.key_cap);
        label(out, "给曲库起个名字：", px, 168.0, TXT_LARGE, skin.text);
        rect(out, px, 182.0, pw, 42.0, skin.select_hi);
        label(out, &format!("{}_", text), px + 12.0, 210.0, TXT_LARGE, skin.accent);
        label(out, "留空则使用文件夹名。", px, 252.0, TXT_SMALL, skin.dim);
        button(out, hits, "确定", [px, 268.0, 120.0, 38.0], Action::RenameConfirm, skin, mouse);
        button(out, hits, "取消", [px + 132.0, 268.0, 120.0, 38.0], Action::RenameCancel, skin, mouse);
    } else if let Some(b) = &ui.browse {
        // 路径显示区可点击直接输入：支持粘贴、绝对路径与相对当前目录的路径。
        // Three action buttons start at w-496; keep the path box clear of
        // them so the edit-box background never overlaps a button hit area.
        let path_rect = [30.0, 100.0, (w - 534.0).max(200.0), 32.0];
        if let Some(text) = &b.path_edit {
            edit_box(
                out, hits, path_rect, text, "输入路径（支持相对路径），回车跳转",
                true, Action::FocusBrowsePath, skin, None,
            );
        } else {
            // 这一行就是可点击的输入命中区，直接把用途写在标签上；
            // 后缀仍显示当前目录 / 磁盘，便于确认输入的相对路径基准。
            let shown = if b.drives_view {
                "点击此处直接输入  -  选择磁盘".to_string()
            } else {
                format!("点击此处直接输入  -  {}", b.dir.display())
            };
            label(out, &shown, 30.0, 122.0, TXT_SMALL, skin.accent);
            hits.push(Hit { rect: path_rect, action: Action::FocusBrowsePath });
        }
        // 文件夹列表第一行已经是「（返回上级）」，操作按钮放在原返回按钮那一行。
        if app.lib_ui.replay_export || app.lib_ui.import_kind != 0 {
            let text = if app.lib_ui.replay_export {
                "导出到此文件夹"
            } else if app.lib_ui.import_kind == crate::game::IMPORT_SONG {
                "从此文件夹导入歌曲"
            } else {
                "从此文件夹导入回放"
            };
            button(out, hits, text, [w - 288.0, 98.0, 160.0, 36.0], Action::ReplayImportConfirm, skin, mouse);
            button(out, hits, "取消", [w - 120.0, 98.0, 100.0, 36.0], Action::ExportCancel, skin, mouse);
            // These switches belong to the path-picker page, not the manager.
            if app.lib_ui.replay_export {
                toggle_button(out, hits, "同时导出歌曲与谱面", [w - 496.0, 98.0, 200.0, 36.0],
                              TXT_SMALL, app.replay_ui.export_with_resources,
                              Action::ReplayExportResources, skin, mouse);
            } else if app.lib_ui.import_kind == crate::game::IMPORT_SONG {
                toggle_button(out, hits, "新建曲库", [w - 496.0, 98.0, 200.0, 36.0],
                              TXT_SMALL, app.replay_ui.import_new_lib,
                              Action::ReplayImportNewLib, skin, mouse);
            }
        } else if app.lib_ui.export.is_some() {
            button(out, hits, "导出到此文件夹", [w - 288.0, 98.0, 160.0, 36.0], Action::ExportConfirm, skin, mouse);
            button(out, hits, "取消", [w - 120.0, 98.0, 100.0, 36.0], Action::ExportCancel, skin, mouse);
        } else {
            button_colored(out, hits, "添加此文件夹", [w - 496.0, 98.0, 160.0, 36.0],
                           TXT_SMALL, Action::BrowseAdd, LIB_CHART_COLOR, mouse, None);
            button_colored(out, hits, "添加为无谱面歌曲库", [w - 328.0, 98.0, 200.0, 36.0],
                           TXT_SMALL, Action::BrowseAddSongLib, LIB_SONG_COLOR, mouse, None);
            button(out, hits, "取消", [w - 120.0, 98.0, 100.0, 36.0], Action::ClosePanel, skin, mouse);
        }
        // 首行到「添加此文件夹」按钮的间隔，与按钮到上方分隔线的 8px 一致；
        // 行数相应增加，列表底部仍留在原处。
        let max_rows = ((h - 220.0) / 28.0).max(3.0) as usize;
        let start = b
            .cursor
            .saturating_sub(max_rows / 2)
            .min(b.items.len().saturating_sub(max_rows));
        let mut y = 162.0;
        for (k, item) in b.items.iter().enumerate().skip(start).take(max_rows) {
            let row = [20.0, y - 20.0, w - 40.0, 26.0];
            if k == b.cursor {
                rect(out, row[0], row[1], row[2], row[3], skin.select_hi);
            } else if hovered(row, mouse) {
                rect(out, row[0], row[1], row[2], row[3], skin.hover);
            }
            let text = match item {
                BrowseItem::Parent => "..   （返回上级）".to_string(),
                BrowseItem::Dir(p) => format!(
                    "[+]  {}",
                    p.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| p.to_string_lossy().into_owned())
                ),
            };
            label(out, &text, 26.0, y, TXT_SMALL, if k == b.cursor { skin.text } else { skin.dim });
            hits.push(Hit { rect: row, action: Action::BrowseSelect(k) });
            y += 28.0;
        }
        label(
            out,
            if app.lib_ui.export.is_some() { "选择导出路径，点「导出到此文件夹」。" }
            else { "点击文件夹进入，滚轮翻页，右键返回。" },
            28.0, h - 46.0, TXT_SMALL, skin.dim,
        );
    } else {
        // 与「返回」共用分隔线下的同一行；曲库列表随之上移，保持按钮到
        // 首行的间距不变，底部提示的留白也不变。
        button(out, hits, "+ 添加文件夹", [30.0, 98.0, 150.0, 36.0], Action::AddLibrary, skin, mouse);
        button(out, hits, "导入歌曲", [188.0, 98.0, 150.0, 36.0], Action::ImportSongs, skin, mouse);
        let max_rows = ((h - 254.0) / 54.0).max(2.0) as usize;
        let start = ui
            .cursor
            .saturating_sub(max_rows / 2)
            .min(app.libraries.len().saturating_sub(max_rows));
        let mut y = 170.0;
        if app.libraries.is_empty() {
            label(out, "还没有曲库，点「+ 添加文件夹」。", 30.0, y, TXT_SMALL, skin.text);
        }
        for (k, l) in app.libraries.iter().enumerate().skip(start).take(max_rows) {
            let row = [20.0, y - 22.0, w - 40.0, 50.0];
            // 启用是唯一需要表达的状态：与选曲页已选中歌曲同款的 select_hi
            // 背景 + 3px 左边线（两种库色与「添加文件夹」页的两个按钮一致）。
            // 每行都自带重命名 / 启用 / 移除
            // 按钮，没有任何操作需要先选中，所以光标行不加描边、前缀或文字
            // 色差；ui.cursor 只用于滚动定位与键盘上下移动。
            if l.enabled {
                rect(out, row[0], row[1], row[2], row[3], skin.select_hi);
            } else if hovered(row, mouse) {
                rect(out, row[0], row[1], row[2], row[3], skin.hover);
            }
            if l.enabled {
                let c = if l.kind == crate::library::LibraryKind::Song {
                    LIB_SONG_COLOR
                } else {
                    LIB_CHART_COLOR
                };
                rect(out, row[0], row[1], 3.0, row[3], c);
            }
            let count = app.songs.iter().filter(|s| s.path.starts_with(&l.path)).count();
            label(out, &format!(
                    "  {}    [{}]    {} 首",
                    l.display_name(),
                    if l.enabled { "启用" } else { "停用" },
                    count
                ), 26.0, y, TXT_SMALL, skin.dim);
            label(out, &format!("    {}", l.path.display()), 26.0, y + 23.0, TXT_SMALL, skin.dim);
            hits.push(Hit { rect: [20.0, row[1], w - 400.0, 50.0], action: Action::SelectLibrary(k) });
            let bw = 108.0;
            let bx = w - 28.0 - 3.0 * (bw + 8.0);
            button(out, hits, "重命名", [bx, row[1] + 8.0, bw, 34.0], Action::RenameLibrary(k), skin, mouse);
            button(
                out, hits,
                if l.enabled { "停用" } else { "启用" },
                [bx + bw + 8.0, row[1] + 8.0, bw, 34.0],
                Action::ToggleLibrary(k), skin, mouse,
            );
            button(
                out, hits, "移除",
                [bx + 2.0 * (bw + 8.0), row[1] + 8.0, bw, 34.0],
                Action::DeleteLibrary(k), skin, mouse,
            );
            y += 54.0;
        }
        label(out, "点击曲库选中，滚轮翻页，右键返回。", 28.0, h - 46.0, TXT_SMALL, skin.dim);
    }
    if let Some(err) = &ui.error {
        center(out, err, h - 78.0, TXT_SMALL, skin.error);
    }
}

/// 设置页统一的控件背景高度：按钮、开关、输入框、滑块轨道都用它。
const SET_H: f32 = 34.0;
/// 除「判定方式 → 判定介绍」紧贴外，其余各行的顶端间距（统一且比原来宽）。
const SET_GAP: f32 = 58.0;

fn draw_settings(
    out: &mut Frame,
    hits: &mut Hits,
    app: &App,
    skin: &Skin,
    vp: Viewport,
    mouse: Mouse,
) {
    out.push(Draw::Clear(skin.bg));
    let w = vp.w;
    let h = vp.h;
    label(out, "设置", 28.0, 52.0, TXT_LARGE, skin.accent);
    label(out, "拖动滑块或点击选项，改动立即保存。", 30.0, 78.0, TXT_SMALL, skin.dim);
    line(out, 28.0, 90.0, w - 28.0, 90.0, 1.0, skin.divider);
    button(out, hits, "返回", [w - 140.0, 98.0, 112.0, SET_H], Action::ClosePanel, skin, mouse);
    button(
        out, hits, "重置为默认",
        [w - 140.0 - 12.0 - 160.0, 98.0, 160.0, SET_H],
        Action::ResetSettings, skin, mouse,
    );
    button(
        out, hits, "按键设置",
        [w - 140.0 - 12.0 - 160.0 - 12.0 - 120.0, 98.0, 120.0, SET_H],
        Action::OpenKeybinds, skin, mouse,
    );

    let x = 40.0;
    // 音量行的整体右端与下方判定方式/难度、帧率/垂直同步各行对齐：
    // 最宽的一行止于 x+520+2*84+76 = x+764。
    let row_w = 764.0;
    // 统一行距；标签基线固定为行顶 +23，与 SET_H 高的控件墨迹居中对齐。
    let y0 = 136.0;
    let ry = |i: f32| y0 + i * SET_GAP;
    let baseline = |y: f32| y + 23.0;

    // 三条音量：缩短轨道，数值放在轨道右侧，拖动按 1% 粒度设置。
    volume_row(out, hits, "主音量", app.config.master_volume, 0, ry(0.0), x, row_w, skin);
    volume_row(out, hits, "按键音音量", app.config.key_volume, 1, ry(1.0), x, row_w, skin);
    volume_row(out, hits, "背景音音量", app.config.bg_volume, 2, ry(2.0), x, row_w, skin);

    // 两条独立偏移，整数毫秒，各接受 -500 .. 500。判定偏移改音频 / 判定时钟，
    // 显示偏移只平移音符绘制时刻；两者不共用一行说明，所以不新增行高。
    let y_offset = ry(3.0);
    let offset_text = format!("{:+.0}", app.config.offset_ms);
    let off_shown = edit_text(app, EditField::Offset).unwrap_or(offset_text.as_str());
    let off_focused = matches!(&app.edit, Some((EditField::Offset, _)));
    label(out, "判定偏移", x, baseline(y_offset), TXT_SMALL, skin.text);
    edit_box(
        out, hits, [x + 110.0, y_offset, 110.0, SET_H], off_shown, "-500 ~ 500",
        off_focused, Action::FocusOffset, skin, None,
    );
    let disp_text = format!("{:+.0}", app.config.display_offset_ms);
    let disp_shown = edit_text(app, EditField::DisplayOffset).unwrap_or(disp_text.as_str());
    let disp_focused = matches!(&app.edit, Some((EditField::DisplayOffset, _)));
    label(out, "显示偏移", x + 236.0, baseline(y_offset), TXT_SMALL, skin.text);
    edit_box(
        out, hits, [x + 306.0, y_offset, 110.0, SET_H], disp_shown, "-500 ~ 500",
        disp_focused, Action::FocusDisplayOffset, skin, None,
    );
    // 默认玩家名：保存回放时写回 settings.ini 作下次默认值。
    let name_shown = edit_text(app, EditField::PlayerName).unwrap_or(&app.config.player_name);
    let name_focus = matches!(&app.edit, Some((EditField::PlayerName, _)));
    label(out, "默认玩家名", x + 440.0, baseline(y_offset), TXT_SMALL, skin.text);
    edit_box(
        out, hits, [x + 620.0, y_offset, 200.0, SET_H], name_shown, "留空则不显示",
        name_focus, Action::FocusPlayerName, skin, None,
    );

    // 判定方式 / 判定难度：同一行，各自互斥单选。
    let y_judge = ry(4.0);
    let rule = JudgeRule::new(app.config.judge_mode, app.config.judge_difficulty);
    label(out, "判定方式", x, baseline(y_judge), TXT_SMALL, skin.text);
    for (i, m) in JudgeMode::ALL.iter().enumerate() {
        toggle_button(out, hits, &format!("{} 判定", m.label()), [x + 120.0 + i as f32 * 116.0, y_judge, 108.0, SET_H], TXT_SMALL, app.config.judge_mode == *m, Action::JudgeModeSet(i as u8), skin, mouse);
    }
    label(out, "判定难度", x + 420.0, baseline(y_judge), TXT_SMALL, skin.text);
    let jd_names = ["简单", "普通", "困难"];
    for (i, name) in jd_names.iter().enumerate() {
        toggle_button(out, hits, name, [x + 520.0 + i as f32 * 84.0, y_judge, 76.0, SET_H], TXT_SMALL, app.config.judge_difficulty.index() == i, Action::JudgeDifficultySet(i as u8), skin, mouse);
    }

    // 按上一行的选择介绍当前判定规则：窗口、血量、扣/回血、连击条口径。
    // 文案保持完整，按可用宽度自动换行，不为了塞进一行而删减。
    let jd = jd_names[app.config.judge_difficulty.index()];
    let miss_d = rule.life_delta(MISS);
    let good_d = rule.life_delta(rule.max_grade());
    let life = format!(
        "血量上限 {}，失误 {}，最高档 +{}",
        rule.life_max(), miss_d, good_d
    );
    let method = match app.config.judge_mode {
        JudgeMode::O2Jam =>
            "得分：COOL 2×(100+5×Lv)、GOOD 100+5×Lv、BAD 4、MISS -10；连击条 COOL +2 / GOOD +1，每 50 点升一级 Lv，BAD/MISS 清零",
        JudgeMode::Mania => "连击条：每 75 点 combo 提一档倍率（上限 20 档）",
    };
    let desc = match app.config.judge_mode {
        JudgeMode::O2Jam => {
            let ow = rule.o2jam_windows();
            format!(
                "当前：O2Jam 判定 · {}　精准 {:.4} / 良好 {:.4} / 不良 {:.4} 小节，另计失误。{}；{}。",
                jd, ow.cool, ow.good, ow.bad, life, method
            )
        }
        JudgeMode::Mania => format!(
            "当前：Mania 判定 · {}　总窗口 {:.3} 小节内分十档量化，档位越高得分越高，另计失误。{}；{}。",
            jd, rule.mania_window(), life, method
        ),
    };
    // 唯一的例外：介绍紧贴判定方式下方，其余行都走 SET_GAP。
    let y_desc = y_judge + 50.0;
    label_wrap(out, &desc, x, y_desc, w - x - 28.0, TXT_SMALL, 19.0, skin.dim, 3);

    // 帧率 / 垂直同步：同一行。垂直同步开启时帧率上限跟随显示器刷新率，
    // 「-30 / 数值 / +30」整组置灰且不再产生命中区。
    // 「-30  [数值]  +30」：+30 按钮与帧率值互换，数值落到中间槽位。
    let y_fps = y_desc + SET_GAP;
    label(out, "帧率上限", x, baseline(y_fps), TXT_SMALL, skin.text);
    let fps_down = [x + 100.0, y_fps, 64.0, SET_H];
    let fps_up = [x + 252.0, y_fps, 64.0, SET_H];
    let fps_value_x = x + 172.0;
    let vsync = app.config.vsync;
    if vsync {
        disabled_button(out, "-30", fps_down, TXT_SMALL, skin, vp.scale);
        disabled_button(out, "+30", fps_up, TXT_SMALL, skin, vp.scale);
        // 与显示器刷新率对齐：显示实测刷新率而不是被忽略的 fps_limit。
        let hz = if app.refresh_hz > 0 {
            format!("{} fps", app.refresh_hz)
        } else {
            "跟随".to_string()
        };
        label(out, &hz, fps_value_x, baseline(y_fps), TXT_SMALL, skin.dim);
        label(out, "跟随显示器刷新率", x + 330.0, baseline(y_fps), TXT_SMALL, skin.dim);
    } else {
        button(out, hits, "-30", fps_down, Action::FpsDown, skin, mouse);
        button(out, hits, "+30", fps_up, Action::FpsUp, skin, mouse);
        label(out, &format!("{} fps", app.config.fps_limit), fps_value_x, baseline(y_fps), TXT_SMALL, skin.accent);
    }
    label(out, "垂直同步", x + 560.0, baseline(y_fps), TXT_SMALL, skin.text);
    toggle_button(out, hits, if app.config.vsync { "开" } else { "关" }, [x + 660.0, y_fps, 96.0, SET_H], TXT_SMALL, app.config.vsync, Action::VsyncToggle, skin, mouse);

    // 帧率显示开关：标签与按钮都左移到上方各行同一列（警告信息固定显示，
    // 不再有开关），字号同为 TXT_SMALL。
    let y_show = y_fps + SET_GAP;
    label(out, "帧率显示", x, baseline(y_show), TXT_SMALL, skin.text);
    toggle_button(out, hits, if app.config.show_fps { "显示" } else { "隐藏" }, [x + 120.0, y_show, 96.0, SET_H], TXT_SMALL, app.config.show_fps, Action::ToggleShowFps, skin, mouse);
    // 调试日志分级占该行中间空档，左右都不新增行高；仅当前会话有效，重启即关。
    label(out, "调试日志", x + 240.0, baseline(y_show), TXT_SMALL, skin.text);
    let dl = ["关", "基础", "详细"][(app.config.debug_level as usize).min(2)];
    toggle_button(out, hits, dl, [x + 330.0, y_show, 96.0, SET_H],
        TXT_SMALL, app.config.debug_level != 0, Action::ToggleDebugLog, skin, mouse);
    // 自动校准占同一行中间空档：武装下一局采集命中偏差，不新增行高。
    toggle_button(out, hits, "自动校准", [x + 440.0, y_show, 108.0, SET_H],
        TXT_SMALL, app.config.autosync_arm, Action::AutosyncOffset, skin, mouse);
    // BGA 开关占同一行右半，列坐标与上方「垂直同步」一致，不新增行高。
    label(out, "播放 BGA", x + 560.0, baseline(y_show), TXT_SMALL, skin.text);
    toggle_button(out, hits, if app.config.play_bga { "开" } else { "关" }, [x + 660.0, y_show, 96.0, SET_H], TXT_SMALL, app.config.play_bga, Action::TogglePlayBga, skin, mouse);
    // 弹奏区位置独占下一行：标签左端与上方各行对齐，字号同为 TXT_SMALL。
    let y_field = y_show + SET_GAP;
    label(out, "弹奏区位置", x, baseline(y_field), TXT_SMALL, skin.text);
    for (i, p) in [
        FieldPosition::Left, FieldPosition::Center, FieldPosition::Right,
    ]
    .iter()
    .enumerate()
    {
        toggle_button(out, hits, p.label(), [x + 120.0 + i as f32 * 66.0, y_field, 62.0, SET_H], TXT_SMALL, app.config.field_position == *p, Action::FieldPositionSet(i as u8), skin, mouse);
    }
    // MIDI 输出（VOS 谱面）独占「弹奏区位置」下一行，标签与上方各行同列；
    // 余响 / 合唱接在其右侧，合唱按钮落在垂直同步、播放 BGA 的同一列。
    // 原版设置对话框里端口选择与「余响(Reverb)」在同一页，改动在下次
    // 重新播放时生效，这里两处小字说明也保持同一基线。
    let y_midi = y_field + SET_GAP;
    let mut ports: Vec<&str> = vec!["系统默认"];
    ports.extend(app.midi_devices.iter().map(|d| d.name.as_str()));
    let current = if app.config.midi_port.is_empty() {
        0
    } else {
        ports.iter().position(|&p| p == app.config.midi_port).unwrap_or(0)
    };
    label(out, "MIDI 输出", x, baseline(y_midi), TXT_SMALL, skin.text);
    button(out, hits, "<", [x + 120.0, y_midi, 40.0, SET_H], Action::MidiPrev, skin, mouse);
    button(out, hits, ">", [x + 166.0, y_midi, 40.0, SET_H], Action::MidiNext, skin, mouse);
    // 端口名可能很长，裁到余响标签之前，避免压到右侧的效果开关。
    out.push(Draw::TextClip {
        text: ports[current].to_string(),
        x: x + 216.0,
        y: baseline(y_midi),
        w: 216.0,
        size: TXT_SMALL,
        color: skin.accent,
        scroll: false,
    });
    // The original builds this line from DMUS_PORTCAPS.dwFlags (XG / GS /
    // DLS2 / user-mode synth); WinMM reports technology + polyphony instead.
    let caps = if current == 0 {
        "跟随系统默认端口".to_string()
    } else {
        app.midi_devices[current - 1].caps.clone()
    };
    label(out, &caps, x + 216.0, baseline(y_midi) + 20.0, TXT_SMALL, skin.dim);
    label(out, "余响", x + 440.0, baseline(y_midi), TXT_SMALL, skin.text);
    toggle_button(out, hits, if app.config.midi_reverb { "开" } else { "关" }, [x + 500.0, y_midi, 88.0, SET_H], TXT_SMALL, app.config.midi_reverb, Action::ToggleMidiReverb, skin, mouse);
    label(out, "合唱", x + 596.0, baseline(y_midi), TXT_SMALL, skin.text);
    toggle_button(out, hits, if app.config.midi_chorus { "开" } else { "关" }, [x + 660.0, y_midi, 96.0, SET_H], TXT_SMALL, app.config.midi_chorus, Action::ToggleMidiChorus, skin, mouse);
        label(out, &format!("配置保存在 {}", crate::settings::path().display()), x, h - 46.0, TXT_SMALL, skin.dim);
    if app.config.debug_level != 0 {
        label(out, &format!("{}性能数据写入 {}（仅数值，不含歌曲名或路径）",
            if app.config.debug_level == 1 { "基础" } else { "详细" },
            crate::settings::log_path().display()), x, h - 62.0, TXT_SMALL, skin.dim);
    }
    if let Some(err) = crate::game::notice_text(app) {
        center(out, err, h - 78.0, TXT_SMALL, skin.error);
    }

    // 「重置为默认」的二次确认：背板吞掉背景点击，面板内有「同时恢复默认键位」
    // 开关与确认 / 取消两个按钮。文本统一左缘、控件按面板中轴对齐，
    // 分隔线把说明与操作分开。
    if app.confirm_reset {
        backdrop(hits, vp);
        const PAD: f32 = 30.0;
        let pw = 460.0;
        let ph = 236.0;
        let px = (w - pw) * 0.5;
        let py = ((h - ph) * 0.5).max(20.0);
        let lx = px + PAD;
        let iw = pw - 2.0 * PAD;
        let cx = px + pw * 0.5;
        rect(out, px, py, pw, ph, skin.key_cap);
        label(out, "重置为默认值", lx, py + 46.0, TXT_LARGE, skin.accent);
        label(out, "将设置页选项恢复为默认值，并立即保存。", lx, py + 78.0, TXT_SMALL, skin.dim);
        label(out, "下落速度、封面尺寸与曲库列表不受影响。", lx, py + 102.0, TXT_SMALL, skin.dim);
        line(out, lx, py + 120.0, lx + iw, py + 120.0, 1.0, skin.divider);
        let toggle_w = 256.0;
        toggle_button(out, hits, "同时恢复默认键位", [cx - toggle_w * 0.5, py + 136.0, toggle_w, SET_H], TXT_SMALL, app.reset_keybinds, Action::ToggleResetKeybinds, skin, mouse);
        let btn_w = 120.0;
        let gap = 16.0;
        let bx = cx - btn_w - gap * 0.5;
        button(out, hits, "确认重置", [bx, py + 184.0, btn_w, SET_H], Action::ResetSettingsConfirm, skin, mouse);
        button(out, hits, "取消", [bx + btn_w + gap, py + 184.0, btn_w, SET_H], Action::ResetSettingsCancel, skin, mouse);
    }

    if app.keybind_open {
        draw_keybinds(out, hits, app, skin, vp, mouse);
    }
}

/// Binding panel: lanes in one horizontal row on top, shortcuts in two
/// columns below. Clicking a slot arms capture; the next physical
/// key is consumed by `game::update` (with IME disabled), so even keys an IME
/// would normally swallow can be bound. Clicking any slot or blank area
/// cancels the capture rather than arming another slot.
fn draw_keybinds(
    out: &mut Frame,
    hits: &mut Hits,
    app: &App,
    skin: &Skin,
    vp: Viewport,
    mouse: Mouse,
) {
    // 录制态下空白处的背板命中改为取消录制；面板按钮在其后入栈，
    // hit_at 逆序取最上层。录制中的槽位发 KeybindCaptureCancel，其它槽位
    // 发 KeybindSlot，两者在 game::update 的录制态里都按取消处理。
    if app.keybind_capture.is_some() {
        hits.push(Hit { rect: [0.0, 0.0, vp.w, vp.h], action: Action::KeybindCaptureCancel });
    } else {
        backdrop(hits, vp);
    }
    let pw = 780.0;
    let ph = 724.0;
    let px = (vp.w - pw) * 0.5;
    let py = ((vp.h - ph) * 0.5).max(20.0);
    rect(out, px, py, pw, ph, skin.key_cap);
    label(out, "按键设置", px + 30.0, py + 42.0, TXT_LARGE, skin.accent);
    label(out, "点选一项后按下新键；若该键已绑定其它功能，两者自动交换。", px + 30.0, py + 72.0, TXT_SMALL, skin.dim);
    line(out, px + 30.0, py + 88.0, px + pw - 30.0, py + 88.0, 1.0, skin.divider);
    // 轨道按键在上、快捷键在下；轨道按键横向排开，标签在上、输入框在下。
    // 两个分区标题与各行文字同用小字号。
    let lane_bw = 84.0;
    let lane_gap = (pw - 60.0 - LANES as f32 * lane_bw) / (LANES as f32 - 1.0);
    // Two independent lane tables: 1P (slots 0..7) and 2P (SLOT_2P..).
    // They may bind the same key; keyboards are told apart by device id.
    for (row, (title, base)) in [("1P 轨道按键", 0usize), ("2P 轨道按键", SLOT_2P)]
        .iter().enumerate()
    {
        // 行距按「标题墨迹顶 → 上一行输入框底」留白：字号墨迹向上伸约
        // 一个字号，80px 行距会让 2P 标题压进 1P 的输入槽。
        let dy = row as f32 * 100.0;
        label(out, title, px + 30.0, py + 116.0 + dy, TXT_SMALL, skin.dim);
        let lane_label_y = py + 132.0 + dy;
        let lane_box_y = py + 156.0 + dy;
        for i in 0..LANES {
            let slot = (base + i) as u8;
            let x = px + 30.0 + i as f32 * (lane_bw + lane_gap);
            center_in(out, &KeyBindings::slot_label(slot), [x, lane_label_y, lane_bw, 20.0], TXT_SMALL, skin.text);
            let capturing = app.keybind_capture == Some(slot);
            let name = if capturing {
                "请按键…".to_string()
            } else {
                KeyBindings::display(app.config.keybinds.name_at(slot))
            };
            let action = if capturing { Action::KeybindCaptureCancel } else { Action::KeybindSlot(slot) };
            button(out, hits, &name, [x, lane_box_y, lane_bw, 32.0], action, skin, mouse);
        }
    }
    // 2P 轨道行结束于 py+288，标题与两行之间留出同样的呼吸空间。
    label(out, "快捷键", px + 30.0, py + 332.0, TXT_SMALL, skin.dim);
    // 16 个快捷键分两列，每列 8 行。2P 槽位不进入这一区。
    let rows = (SLOT_2P - LANES + 1) / 2;
    let shortcut_y0 = py + 350.0;
    for i in LANES..SLOT_2P {
        let k = i - LANES;
        let x = px + 30.0 + (k / rows) as f32 * 380.0;
        let y = shortcut_y0 + (k % rows) as f32 * 40.0;
        keybind_row(out, hits, app, skin, mouse, i as u8, x, y);
    }

    let by = py + ph - 56.0;
    if app.keybind_capture.is_some() {
        label(out, "请按下要绑定的键，点击槽位或空白处取消", px + 220.0, by + 23.0, TXT_SMALL, skin.accent);
    } else {
        label(out, "改动立即保存。", px + 220.0, by + 23.0, TXT_SMALL, skin.dim);
    }
    button(out, hits, "恢复默认键位", [px + 30.0, by, 160.0, SET_H], Action::KeybindReset, skin, mouse);
    button(out, hits, "关闭", [px + pw - 150.0, by, 120.0, SET_H], Action::CloseKeybinds, skin, mouse);
}

fn keybind_row(
    out: &mut Frame,
    hits: &mut Hits,
    app: &App,
    skin: &Skin,
    mouse: Mouse,
    slot: u8,
    x: f32,
    y: f32,
) {
    let capturing = app.keybind_capture == Some(slot);
    let name = if capturing {
        "请按键…".to_string()
    } else {
        KeyBindings::display(app.config.keybinds.name_at(slot))
    };
    label(out, &KeyBindings::slot_label(slot), x, y + 21.0, TXT_SMALL, skin.text);
    let action = if capturing {
        Action::KeybindCaptureCancel
    } else {
        Action::KeybindSlot(slot)
    };
    button(out, hits, &name, [x + 130.0, y, 150.0, 32.0], action, skin, mouse);
}

fn volume_row(
    out: &mut Frame,
    hits: &mut Hits,
    title: &str,
    value: f32,
    kind: u8,
    y: f32,
    x: f32,
    // 整行宽度（从 x 起算），右端与下方各行对齐。
    row_w: f32,
    skin: &Skin,
) {
    // 与拖动条同高同 y，按实际字形墨迹垂直居中；水平左对齐时
    // BoxText 自带 8px 内边距，盒左移 8px 才能让墨迹左端与下方各行的
    // Draw::Text 标签（x 就是墨迹左端）精确对齐。
    // 轨道高 18，在 SET_H 行内垂直居中；标签与数值与轨道同 y 同高，
    // 按字形墨迹居中对齐。按钮/输入框仍是 SET_H 高，不受影响。
    let vol_h = 18.0;
    let vol_y = y + (SET_H - vol_h) * 0.5;
    box_text(out, title, [x - 8.0, vol_y, 158.0, vol_h], TXT_SMALL, skin.text, false);
    let bar_x = x + 160.0;
    let value_w = 68.0;
    let value_x = x + row_w - value_w;
    let bar_w = value_x - 16.0 - bar_x;
    volume_slider(out, hits, [bar_x, vol_y, bar_w, vol_h], value, kind, skin);
    center_in(out, &format!("{:.0}%", value * 100.0), [value_x, vol_y, value_w, vol_h], TXT_SMALL, skin.accent);
}

/// 按估算字形宽度自动换行的多行标签；返回实际画了几行。
fn label_wrap(
    out: &mut Frame,
    text: &str,
    x: f32,
    y: f32,
    max_w: f32,
    size: f32,
    line_h: f32,
    color: Color,
    max_lines: usize,
) -> usize {
    let cw = |c: char| if (c as u32) > 0x2e80 { size } else { size * 0.52 };
    let mut line = String::new();
    let mut width = 0.0f32;
    let mut ly = y;
    let mut n = 0usize;
    for ch in text.chars() {
        let w = cw(ch);
        if width + w > max_w && !line.is_empty() {
            label(out, &line, x, ly, size, color);
            n += 1;
            if n >= max_lines {
                return n;
            }
            ly += line_h;
            line.clear();
            width = 0.0;
        }
        line.push(ch);
        width += w;
    }
    if !line.is_empty() && n < max_lines {
        label(out, &line, x, ly, size, color);
        n += 1;
    }
    n
}

/// 竖向直角条的一条横带（无圆角）：按 inset 内缩后铺满整条宽度。
/// `color_at` 收到的是「距整条底端的比例」，用来做从下往上的渐变。
fn bar_strips(
    out: &mut Frame,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    inset: f32,
    y0: f32,
    y1: f32,
    color_at: impl Fn(f32) -> Color,
    scale: f32,
) {
    // 描边宽度与条带步长都取整数物理像素，避免不同条带覆盖 1/2 行不等。
    let inset = if inset > 0.0 { hair(scale) } else { 0.0 };
    let x = px_snap(x, scale);
    let w = (px_snap(x + w, scale) - x).max(0.0);
    let iw = w - 2.0 * inset;
    if iw <= 0.0 || h <= 0.0 {
        return;
    }
    let step = (2.0 * scale.max(1.0)).round().max(1.0) / scale.max(1.0);
    let lo = px_snap(y0.max(y + inset), scale);
    let hi = px_snap(y1.min(y + h - inset), scale);
    let mut sy = lo;
    while sy < hi {
        let cy = sy + step * 0.5;
        let sh = step.min(hi - sy);
        let f = (1.0 - (cy - y) / h).clamp(0.0, 1.0);
        rect_px(out, x + inset, sy, iw, sh, color_at(f), scale);
        sy += step;
    }
}

fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    Color::new(
        a.r + (b.r - a.r) * t,
        a.g + (b.g - a.g) * t,
        a.b + (b.b - a.b) * t,
        a.a + (b.a - a.a) * t,
    )
}

/// 生命条：从下往上高饱和红→黄→绿渐变，直角、整数物理像素描边、每 5% 一道刻度。
fn life_bar(
    out: &mut Frame,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    ratio: f32,
    stroke: Color,
    track: Color,
    scale: f32,
) {
    bar_strips(out, x, y, w, h, 0.0, y, y + h, |_| stroke, scale);
    bar_strips(out, x, y, w, h, 1.0, y, y + h, |_| track, scale);
    let red = Color::new(1.0, 0.12, 0.16, 1.0);
    let yellow = Color::new(1.0, 0.78, 0.04, 1.0);
    let green = Color::new(0.14, 0.95, 0.28, 1.0);
    let fy = y + h * (1.0 - ratio.clamp(0.0, 1.0));
    bar_strips(out, x, y, w, h, 1.0, fy, y + h, |f| {
        if f < 0.5 {
            lerp_color(red, yellow, f * 2.0)
        } else {
            lerp_color(yellow, green, (f - 0.5) * 2.0)
        }
    }, scale);
    // 刻度间隔 5%，去掉 0% / 100%；25/50/75% 用 0.7*w，其余 0.3*w。
    // y 与高度都对齐物理像素网格，任意缩放比下 19 条刻度覆盖同样的行数。
    for i in 1..20 {
        let tw = if i % 5 == 0 { w * 0.7 } else { w * 0.3 };
        let ty = y + h * (1.0 - i as f32 / 20.0);
        rect_px(out, x + (w - tw) * 0.5, ty, tw, hair(scale), stroke, scale);
    }
}

/// 护盾指示（仅 O2Jam 规则）：血条上方竖排的 `bar_w` 边长正方形，与血条
/// 同宽同 x，互相间隔 10px，最下面一个与血条顶端间隔 20px。描边 / 背景
/// 沿用血条两色，从下往上给当前护盾数量的方块填判定线色（带 2s 闪烁）。
fn shield_dots(
    out: &mut Frame,
    x: f32,
    bar_y: f32,
    d: f32,
    count: usize,
    max: usize,
    stroke: Color,
    track: Color,
    fill: Color,
    scale: f32,
) {
    const GAP: f32 = 10.0;
    const ABOVE: f32 = 20.0;
    for i in 0..max {
        let bottom = bar_y - ABOVE - i as f32 * (d + GAP);
        let y = bottom - d;
        bar_strips(out, x, y, d, d, 0.0, y, y + d, |_| stroke, scale);
        bar_strips(out, x, y, d, d, 1.0, y, y + d, |_| track, scale);
        if i < count {
            bar_strips(out, x, y, d, d, 1.0, y, y + d, |_| fill, scale);
        }
    }
}

/// 连击加成条：与生命条同为直角竖条，填充用连击色，不叠刻度。
fn combo_bar(
    out: &mut Frame,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    ratio: f32,
    stroke: Color,
    track: Color,
    fill: Color,
    scale: f32,
) {
    bar_strips(out, x, y, w, h, 0.0, y, y + h, |_| stroke, scale);
    bar_strips(out, x, y, w, h, 1.0, y, y + h, |_| track, scale);
    let fy = y + h * (1.0 - ratio.clamp(0.0, 1.0));
    bar_strips(out, x, y, w, h, 1.0, fy, y + h, |_| fill, scale);
}

/// Scrolling LRC window: the current line sits at the centre, the ±3
/// neighbouring lines above/below fade out, and the whole column slides
/// smoothly towards the next line. Only the visible window produces
/// `BoxText` commands (the alpha is in the quad colour, so no extra draw
/// calls, textures or passes are needed).
const LYRIC_RADIUS: usize = 3;
/// Height of one *wrapped* sub-line; a short LRC line is exactly one row, so
/// the old 36 px row distance is unchanged.
const LYRIC_LINE_H: f32 = 36.0;
const LYRIC_WRAP_PAD: f32 = 8.0;
/// Extra spacing between the current line and its two neighbours.
const LYRIC_CUR_GAP: f32 = 18.0;
const LYRIC_HUD_GAP: f32 = 12.0;
const LYRIC_MIN_W: f32 = 120.0;
/// Duration of the ease-in-out scroll just before the next lyric line.
const LYRIC_SWITCH_MS: f64 = 220.0;

/// Upper bound on a glyph's advance, used only to decide where to wrap.
/// Measured against the shipped fonts: CJK / Kana / Hangul are exactly one
/// em, space <= 0.26, and all but 15 printable ASCII chars are <= 0.646 em.
/// Those 15 wide ones (`% & @ B D G H M N O Q U W m w`) reach 0.946 em.
/// So 0.65 / 0.95 em are tight upper bounds; plus LYRIC_WRAP_PAD on each
/// side, `BoxText` (which does not clip) stays inside the lyric column. An
/// "ASCII is half an em" estimate under-measures a run of wide capitals by
/// 1.6x and lets those lines spill out. `verify_play_layout.py` re-checks
/// every printable ASCII char against the real fonts, so a font swap cannot
/// silently break this bound.
fn lyric_char_w(ch: char, size: f32) -> f32 {
    if !ch.is_ascii() {
        size
    } else if ch.is_ascii_whitespace() {
        size * 0.30
    } else if matches!(ch, '%' | '&' | '@' | 'B' | 'D' | 'G' | 'H' | 'M' | 'N'
                       | 'O' | 'Q' | 'U' | 'W' | 'm' | 'w') {
        size * 0.95
    } else {
        size * 0.65
    }
}

fn lyric_width(s: &str, size: f32) -> f32 {
    s.chars().map(|c| lyric_char_w(c, size)).sum()
}

/// Greedy wrap at the last whitespace; CJK / long ASCII words break between
/// characters so a single long line can never run off the column.
fn lyric_wrap(text: &str, size: f32, w: f32) -> Vec<String> {
    let max = (w - 2.0 * LYRIC_WRAP_PAD).max(size);
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    let mut lw = 0.0f32;
    let mut last_space: Option<(usize, f32)> = None;
    for ch in text.chars() {
        let a = lyric_char_w(ch, size);
        if lw + a > max && !line.is_empty() {
            // Prefer a recent space; otherwise break at the current char.
            let cut = match last_space {
                Some((p, before)) if p > 0 && before > max * 0.45 => p,
                _ => line.len(),
            };
            let mut head: String = line[..cut].to_string();
            while head.ends_with(' ') { head.pop(); }
            out.push(head);
            line = line[cut..].trim_start().to_string();
            lw = lyric_width(&line, size);
            last_space = None;
            // A wrapped line must not start with the space that caused the break.
            if ch.is_whitespace() { continue }
        }
        if ch == ' ' { last_space = Some((line.len(), lw)); }
        line.push(ch);
        lw += a;
    }
    let tail = line.trim_end().to_string();
    if !tail.is_empty() || out.is_empty() { out.push(tail); }
    out
}

/// Longest horizontal interval of `[a, b]` that clears every HUD rectangle.
/// HUD strips are excluded by x alone so the column stays fixed while the
/// lyric stack scrolls across their vertical band.
fn lyric_free_interval(a: f32, b: f32, hud: &[[f32; 4]], gap: f32) -> (f32, f32) {
    let mut blocked: Vec<(f32, f32)> = hud
        .iter()
        .map(|r| (r[0] - gap, r[0] + r[2] + gap))
        .filter(|&(x0, x1)| x1 > a && x0 < b)
        .collect();
    blocked.sort_by(|u, v| u.0.partial_cmp(&v.0).unwrap());
    let mut best = (a, a);
    let mut cur = a;
    for (x0, x1) in blocked {
        if x0 > cur && x0 - cur > best.1 - best.0 { best = (cur, x0.min(b)); }
        cur = cur.max(x1);
    }
    if b > cur && b - cur > best.1 - best.0 { best = (cur, b); }
    best
}

/// Row centres with `active` as the current row: adjacent rows are separated
/// by half their heights plus the extra breathing gap only next to `active`.
/// With one sub-line per row this is exactly the old
/// `j * LYRIC_LINE_H + clamp(j,-1,1) * LYRIC_CUR_GAP` layout.
fn lyric_centers(active: usize, lo: usize, hi: usize, rows: &[Vec<String>], cy: f64) -> Vec<f64> {
    let row_h = |i: usize| rows[i - lo].len() as f64 * LYRIC_LINE_H as f64;
    let step = |a: usize, b: usize| {
        (row_h(a) + row_h(b)) * 0.5
            + (if a == active || b == active { LYRIC_CUR_GAP as f64 } else { 0.0 })
    };
    let mut c = vec![0.0f64; hi - lo + 1];
    c[active - lo] = cy;
    for i in active + 1..=hi { c[i - lo] = c[i - 1 - lo] + step(i - 1, i); }
    for i in (lo..active).rev() { c[i - lo] = c[i + 1 - lo] - step(i, i + 1); }
    c
}

/// Lyrics live on the side opposite the play field, in the widest free strip
/// left by the health bar, shield dots, combo bar and score-detail block. If
/// no strip is wide enough, use the whole side and lift the stack above the
/// HUD as far as the viewport height allows (clamped to stay on screen).
fn lyric_column(l: &Layout, pos: FieldPosition, vp: Viewport, hud: &[[f32; 4]]) -> (f32, f32, f32) {
    let base = match pos {
        FieldPosition::Left => (l.x0 + l.field_w + 24.0, vp.w - 24.0),
        _ => (24.0, l.x0 - 24.0),
    };
    let (x0, x1) = lyric_free_interval(base.0, base.1, hud, LYRIC_HUD_GAP);
    let mut cy = vp.h * 0.55;
    if x1 - x0 < LYRIC_MIN_W {
        let hud_top = hud.iter().map(|r| r[1]).fold(f32::INFINITY, f32::min);
        let half = (2 * LYRIC_RADIUS + 1) as f32 * LYRIC_LINE_H * 0.5 + LYRIC_CUR_GAP;
        cy = cy.min(hud_top - LYRIC_HUD_GAP - half).max(half + LYRIC_HUD_GAP);
        return (base.0, base.1 - base.0, cy);
    }
    (x0, x1 - x0, cy)
}

/// LRC fallback: shown once every declared video BGA has failed to open (or
/// none was declared) -- not merely when the file is missing. Centered /
/// right-positioned play fields get lyrics on the left, a left-positioned
/// field gets them on the right; the column avoids the four HUD strips and
/// long lines wrap. The stack stays still and eases up by one row only in the
/// short window before the next line's timestamp.
fn draw_lyrics(out: &mut Frame, play: &Play, l: &Layout, pos: FieldPosition,
               skin: &Skin, vp: Viewport, hud: &[[f32; 4]]) {
    if play.lyrics.is_empty() { return }
    // Video BGA has priority; lyrics only appear once its readers have
    // actually failed, not merely when a declared file is missing from disk.
    if !play.bga_track.as_ref().map_or(true, |t| t.video_playback_failed()) { return }
    // LRC timestamps are relative to the audio start; the chart clock starts
    // at LEAD_IN_MS and the whole-song BGM is triggered there, so subtract it
    // or every line appears 1.5 s early.
    let now = play.now_ms - LEAD_IN_MS;
    let Some(cur) = play.lyrics.iter().rposition(|&(t, _)| t <= now) else { return };
    // Scroll only while switching lines: hold the current line still, then
    // ease the whole stack up by one row in the last LYRIC_SWITCH_MS before
    // the next timestamp. At the switch `cur` advances and `shift` resets,
    // so the position is continuous from the previous frame's end.
    let shift = match play.lyrics.get(cur + 1) {
        Some(&(next, _)) => {
            let span = next - play.lyrics[cur].0;
            let lead = LYRIC_SWITCH_MS.min(span * 0.5);
            let x = ((now - play.lyrics[cur].0) - (span - lead)) / lead;
            let x = x.clamp(0.0, 1.0);
            x * x * (3.0 - 2.0 * x)
        }
        _ => 0.0,
    };
    let (x, w, cy) = lyric_column(l, pos, vp, hud);
    // Fade by row distance, not by pixels: the enlarged gap must not make
    // the outer lines fade faster than before.
    let fade_dist = LYRIC_RADIUS as f32 + 0.6;
    let lo = cur.saturating_sub(LYRIC_RADIUS);
    let hi = (cur + LYRIC_RADIUS).min(play.lyrics.len() - 1);
    // Wrap at the largest lyric size so a row never changes its sub-line
    // count when it becomes the current row; smaller rows simply draw short.
    let rows: Vec<Vec<String>> = (lo..=hi)
        .map(|i| lyric_wrap(&play.lyrics[i].1, TXT_LARGE, w))
        .collect();
    // Interpolate between "cur is the current row" and "cur+1 is the current
    // row" layouts. At shift=1 this is exactly the next frame's layout, so
    // wrapped rows of different heights stay continuous across the switch.
    let u = lyric_centers(cur, lo, hi, &rows, cy as f64);
    let v = if cur + 1 <= hi {
        lyric_centers(cur + 1, lo, hi, &rows, cy as f64)
    } else {
        u.clone()
    };
    for i in lo..=hi {
        let k = i - lo;
        let center = u[k] + shift * (v[k] - u[k]);
        let j = i as f64 - cur as f64 - shift;
        let fade = (1.0f32 - ((j.abs() as f32 / fade_dist).powf(1.5))).clamp(0.0, 1.0);
        if fade <= 0.01 { continue }
        let size = if i == cur { TXT_LARGE } else { TXT_LARGE * 0.82 };
        let alpha = fade * if i == cur { 1.0 } else { 0.85 };
        let h = rows[k].len() as f64 * LYRIC_LINE_H as f64;
        for (n, sub) in rows[k].iter().enumerate() {
            let y = center - h * 0.5 + n as f64 * LYRIC_LINE_H as f64;
            box_text(out, sub, [x, y as f32, w, LYRIC_LINE_H],
                     size, skin.text.with_alpha(alpha), true);
        }
    }
}

fn draw_play(
    out: &mut Frame,
    hits: &mut Hits,
    play: &Play,
    fps: f64,
    remaining_s: u32,
    show_fps: bool,
    play_bga: bool,
    field_pos: FieldPosition,
    favorited: bool,
    replay_viewing: bool,
    kb: &KeyBindings,
    skin: &Skin,
    vp: Viewport,
    mouse: Mouse,
) {
    out.push(Draw::Clear(skin.bg));
    // 得分明细区几何的单一来源：双打拆成 1P 数值列 / 中央标签列 / 2P
    // 数值列，单区仍是「标签左对齐 + 数值右对齐」共用一个 150px 盒。
    const STATS_W: f32 = 150.0;
    const STATS_VAL_W: f32 = 70.0;
    const STATS_LABEL_W: f32 = 80.0;
    const STATS_STEP: f32 = 21.0;
    // 4 行固定信息 + 4 行档位（O2Jam 三档一失误；Mania 按结算表并成三组一失误）。
    const STATS_ROWS: usize = 8;
    const STATS_FS: f32 = TXT_SMALL;
    // skin.ini 的 show_bga 是皮肤级总开关，设置页开关是用户级开关。
    if play_bga && skin.show_bga {
        // An empty BMS track (no #BMPxx / video events) falls back to the
        // cover in `play.bga`, exactly like an OJN chart without BGA layers.
        let track = play.bga_track.as_ref().filter(|t| !t.is_empty());
        if let Some(track) = track {
            // BASE / POOR / LAYER / LAYER2 in that order; each image layer
            // samples its own atlas quadrant. A video can occupy any of them:
            // those quads are composed into the GPU target, not the atlas.
            let djmax_bga = play.song.format == crate::songdb::SongFormat::Djmax;
            let gpu_mode = track.gpu_mode();
            if gpu_mode {
                // DJMAX records and video planes are assembled into the GPU
                // BGA target before the main pass; one full-screen quad here
                // replaces the old CPU-composed 512x512 tile / video layer.
                // Both are drawn straight onto the original's opaque 800x600
                // canvas. Only the static cover used as a backdrop
                // (Draw::Bga) is dimmed by skin.bga_alpha; dimming this layer
                // made video BGA look dark.
                out.push(Draw::BgaGpu { alpha: 1.0 });
            }
            let layers = track.layers();
            // The composed target carries the pre-clip cover backdrop and
            // every video currently in display. Skip the BASE atlas layer
            // only when the
            // GPU target is sampled at all and a video (or the DJMAX player)
            // actually owns that layer; Angolmois lets a channel event replace
            // a base video with an image, and that image must then be drawn
            // here instead of being swallowed. Without `gpu_mode` a chart
            // declaring a video on a non-Windows build would skip BASE with
            // no composed target to take its place.
            let base_video = track.video_layers()[0].is_some();
            let first = if gpu_mode && (djmax_bga || base_video) { 1 } else { 0 };
            for layer in first..4 {
                if let Some((image, opacity)) = layers[layer] {
                    out.push(Draw::BgaFrame {
                        image,
                        layer,
                        // The original draws its BGA records straight onto
                        // the 800x600 canvas; the 30% skin backdrop alpha is
                        // only for cover art / BMS layers. Layer opacity for
                        // DJMAX is always 1.0 (from_djmax).
                        alpha: if djmax_bga { opacity } else { skin.bga_alpha * opacity },
                        // DJMAX composes the 800x600 D3D canvas into the
                        // whole quadrant; BMS layers keep the aspect crop
                        // used for square #BMPxx frames.
                        stretch: djmax_bga,
                    });
                }
            }
        } else if play.bga.is_some() {
            out.push(Draw::Bga { alpha: skin.bga_alpha });
        }
    } else {
        // 关闭 BGA 播放（或皮肤级总开关关闭）时显示歌曲封面。
        // `Play::cover` 恒有值，缺失封面回退到内嵌默认图；main.rs 据此
        // 把同一个 Arc 交给 gfx，ensure_bga 只在换曲时上传一次。
        out.push(Draw::Bga { alpha: skin.bga_alpha });
    }
    // Double play draws the same scene twice, once per zone. Every zone has
    // its own geometry (layout / fall speed / score), but the SONG, clock,
    // auto track and judgement state change queue stay shared in Play.
    for zone in 0..play.zone_count as usize {
    let base = zone * LANE_COUNT;
    let single = play.zone_count == 1;
    let lane_first = base + play.lane_first;
    let lane_end = lane_first + play.lane_count;
    let bar_w = sw(BAR_W, vp);
    // 9-段镜像布局: both zones keep the SINGLE-play field width (layout is
    // called with the full viewport), so the two original-width track areas
    // plus bars, combo bars and the three-column stat band fit side by side.
    // Only x0 moves: 1P sits against the left margin, 2P is its mirror.
    let mut l = layout(skin, vp, if single { field_pos } else { FieldPosition::Center },
                       play.lane_count);
    let gap = 12.0;
    if !single {
        // 极端自定义皮肤把 lane_w_ratio 拉到上限时，两套原宽轨道区会互相
        // 压住；按「两套轨道 + 四条竖条 + 三列明细」的剩余空间钳一次。
        // 默认与常规配置下 half_avail 远大于 field_w，不触发。
        let band = 2.0 * STATS_VAL_W + STATS_LABEL_W + 2.0 * 12.0;
        let half_avail = (vp.w - 48.0 - 4.0 * (bar_w + gap) - band) * 0.5;
        if l.field_w > half_avail {
            l.field_w = half_avail.max(1.0);
            l.lane_w = l.field_w / play.lane_count.max(1) as f32;
        }
        l.x0 = if zone == 0 {
            24.0 + bar_w + gap
        } else {
            vp.w - 24.0 - bar_w - gap - l.field_w
        };
    }
    // Both zones lay out their visible lanes left-to-right in the SAME order.
    // A mirrored layout dropped the boundary between lanes 6 and 7, since the
    // divider loop walks lane_first..lane_end and draws each lane's left edge.
    let col = |lane: usize| -> f32 {
        l.x0 + (lane - lane_first) as f32 * l.lane_w
    };
    let tone = |lane: usize| skin.lane_color(lane % LANE_COUNT);
    let score = &play.scores[zone];
    // `now` stays on the judgement / chart clock: press_ms, release_ms,
    // hit_fx, last_judge_ms, the lead-in countdown and the progress bar are
    // all stamped on it. Display lag shifts ONLY the geometry clock below.
    let now = play.now_ms;
    let draw_now = play.draw_now_ms();
    // 社区实测：BPM × speed × T(秒) ≈ 275，T 是音符从出现到判定线的耗时。
    // 原版按谱面坐标绘制：可见窗口恒为 (275/240)/speed 小节，即固定像素/
    // 小节；speed 只改这个比例，不改 now_ms，音乐与判定恒按真实时间。
    // 跨变速点时用 Chart::chart_delta 逐段积分，而不是拿判定线所在那一
    // 段的 BPM 算出单一 px_per_ms 套给整屏（那样全屏音符会一起跳）。
    // BMS SC 滚动倍率 × SP 间距倍率：visual_delta 按两类事件分段积分，
    // 判定仍用 chart_delta。
    const SCROLL_CONSTANT: f64 = 275.0;
    let speed_f64 = play.speeds[zone].max(0.01) as f64;
    let window_measures = SCROLL_CONSTANT / 240.0 / speed_f64;
    // 音符高度、判定线高度为原尺寸的 66%，再随窗口高度线性放大（取整）；
    // 判定线仍以 judge_line 为中心，判定点 y_at(draw_now) 也落在 judge_line，
    // 所以放大后判定点依旧在判定线正中。
    let note_h = (skin.note_height * 0.66 * (vp.h / BASE_H)).round().max(1.0);
    // 判定线中心 == 判定点：判定线矩形以 judge_line 为中心绘制，y_at(draw_now)
    // 也落在 judge_line。两者共用一个基准，改 judge_y_offset / note_height
    // 时不会分叉；l.judge_y 只作为判定线下方键帽、血条等的布局基准。
    let judge_line = l.judge_y - note_h;
    let px_per_measure = (judge_line as f64 - l.top as f64) / window_measures;
    let pos_now = play.chart.chart_pos(draw_now);
    let visual_pos = |t: f64| play.chart.visual_delta(draw_now, t);
    let y_at = |t: f64| -> f32 {
        (judge_line as f64 - visual_pos(t) * px_per_measure) as f32
    };
    // 4D Notes：每轨固定一个 0.5..1.5 的下落倍率；Speed Bat：全轨共用一个
    // 每帧在 1.0..0.1 摆动的倍率。判定窗 / 判定线不动，只改音符像素位置。
    let note_m = |lane: usize| -> f64 {
        match play.note_fx {
            1 => play.fx_lane_factor[lane] as f64,
            2 => play.bat_factor as f64,
            _ => 1.0,
        }
    };
    let y_note = |lane: usize, t: f64| -> f32 {
        (judge_line as f64 - visual_pos(t) * px_per_measure * note_m(lane)) as f32
    };
    // visual_delta 对 t1 单调，二分反解像素窗口对应的时间边界。
    let time_for_visual = |v: f64| -> f64 {
        let mut lo = draw_now - play.chart.duration_ms - 10_000.0;
        let mut hi = play.chart.duration_ms + 10_000.0;
        for _ in 0..48 {
            let mid = (lo + hi) * 0.5;
            if visual_pos(mid) < v { lo = mid } else { hi = mid }
        }
        (lo + hi) * 0.5
    };
    let track_h = l.judge_y - l.top;
    // 血条 / 连击条几何：分数明细区与它们的底端对齐，所以先算出来。
    let bar_h = track_h * 0.30;
    // 血条 / 连击条宽度与护盾方块边长共用同一个缩放后的值，三者恒相等。
    let bar_bottom = l.judge_y + note_h * 0.5 - note_h;
    let bar_y = bar_bottom - bar_h;
    // 分数明细区（得分/准确率/最大连击/加成档位/各档位数量）：居左、居中
    // 时放在连击条右侧；居右时放在血条左侧。区域高度固定，底端与血条 /
    // 连击条底端对齐，所以只是整体上下平移。行距为上一版的 50%。
    // bar_w 是竖条宽，12px 是它与轨道的间距。
    let label_x = vp.w * 0.5 - STATS_LABEL_W * 0.5;
    // 9-段镜像：1P 血条在轨道左、连击条在右；2P 反过来。
    let life_x = if single { l.x0 - bar_w - 12.0 }
                 else if zone == 0 { 24.0 }
                 else { l.x0 + l.field_w + gap };
    let combo_x = if single { l.x0 + l.field_w + 12.0 }
                  else if zone == 0 { l.x0 + l.field_w + gap }
                  else { l.x0 - gap - bar_w };
    let stats_x = if !single {
        if zone == 0 { label_x - 12.0 - STATS_VAL_W }
        else { label_x + STATS_LABEL_W + 12.0 }
    } else if field_pos == FieldPosition::Right {
        l.x0 - bar_w - 12.0 - 16.0 - STATS_W
    } else {
        l.x0 + l.field_w + 12.0 + bar_w + 16.0
    };
    let stats_w = if single { STATS_W } else { STATS_VAL_W };
    let stats_top = bar_bottom - STATS_ROWS as f32 * STATS_STEP;
    // 上方信息区在双打时移到中央带、得分明细上方；宽度由两套轨道区之间
    // 的实际空隙派生，极端自定义皮肤钳制后也不会压到轨道。
    let center_l = 24.0 + bar_w + gap + l.field_w;
    let center_r = vp.w - 24.0 - bar_w - gap - l.field_w;
    let info_x = center_l;
    let center_info_w = (center_r - center_l).max(1.0);
    // 顶部四个按钮与歌曲名同高（TXT_LARGE 墨迹盒），上边缘对齐、间距收紧。
    // 帧率盒共用 btn_y / btn_h，与按钮保持同高、墨迹垂直居中。
    let btn_y = 8.0;
    let btn_h = TXT_LARGE;
    let fps_x = vp.w - 600.0; // 右上按钮组左侧
    let fps_w = 90.0;

    rect(out, l.x0, l.top, l.field_w, l.judge_y - l.top, skin.field);
    // 双打与双打回放：在轨道区内上方标出这一区是谁。
    if !single {
        center_in(out, play.zone_labels[zone],
                  [l.x0, l.top + 6.0, l.field_w, 26.0], TXT_SMALL, skin.accent);
    }

    // 轨道背景与分隔线。按下不再铺整轨高亮：那会与 25% 高的按下光柱
    // 叠成两层，其中一层始终与轨道同高。
    for lane in lane_first..lane_end {
        let x = col(lane);
        if lane > lane_first {
            line(out, x, l.top, x, l.judge_y, 1.0, skin.divider);
        }
    }

    // 节拍线按谱面坐标推进（每 0.25 小节一拍，整小节为强拍），再用
    // time_at_measure 换算到时刻、用 visual_delta 落到像素。这样既与音符
    // 同源，也不会在极高 BPM 下因毫秒步长过小被 guard 截断。
    let pos_end = pos_now + window_measures * 20.0 + 4.0;
    let mut p = (pos_now * 4.0).ceil() / 4.0;
    while p <= pos_end {
        let y = y_at(play.chart.time_at_measure(p));
        if y < l.top {
            break;
        }
        if y <= judge_line {
            let strong = (p - p.round()).abs() < 1e-6;
            let c = if strong { skin.grid_strong } else { skin.grid_weak };
            line(out, l.x0, y, l.x0 + l.field_w, y, 1.0, c);
        }
        p += 0.25;
    }

    // 音符：play.notes 按 time_ms 有序（来自 chart.notes），先由像素窗口
    // 反解出时间区间再二分裁剪，屏幕外的音符不做任何坐标计算。下界回看
    // max_hold_ms，以纳入"头已过判定线、尾还在窗口内"的活跃长键。
    // 反函数是浮点除法，恰好落在窗口边界的音符可能因舍入被排除；放宽一个
    // 音符高对应的坐标量，多出的候选仍会被下面的可见性判断剔除。
    let slack = note_h as f64 / px_per_measure;
    // 特效倍率 <1 的音符下落更慢，时间窗口要按最小倍率放宽，否则会被裁掉。
    let min_m = match play.note_fx {
        1 => play.fx_lane_factor.iter().copied().fold(1.0f32, f32::min) as f64,
        2 => 0.1,
        _ => 1.0,
    };
    let pos_lo = (-40.0 / px_per_measure - slack) / min_m;
    let pos_hi = (window_measures + 60.0 / px_per_measure + slack) / min_m;
    let lo_t = time_for_visual(pos_lo) - play.chart.max_hold_ms;
    let hi_t = time_for_visual(pos_hi);
    let lo = play.notes.partition_point(|pn| pn.note.time_ms < lo_t);
    let hi = play.notes.partition_point(|pn| pn.note.time_ms <= hi_t);
    for pn in &play.notes[lo..hi] {
        if pn.state == NoteState::Done {
            continue;
        }
        // 隐藏轨道（3/5 键时由原版 AUTO 演奏）不绘制音符或任何反馈。
        if pn.note.lane < lane_first || pn.note.lane >= lane_end {
            continue;
        }
        // 长键开头漏击后不再消除，只把颜色变淡继续下落。
        let base_a = if pn.state == NoteState::Missed { 0.22 } else { 1.0 };
        let head_y = y_note(pn.note.lane, pn.note.time_ms);
        let tail_y = y_note(pn.note.lane, pn.note.end_ms());
        if head_y < l.top - 60.0 || tail_y > judge_line + 40.0 {
            continue;
        }
        let x = col(pn.note.lane) + 3.0;
        let w = l.lane_w - 6.0;
        let c = tone(pn.note.lane).with_alpha(base_a);
        match pn.note.kind {
            NoteKind::Hold { .. } => {
                let top = head_y.min(tail_y).max(l.top);
                let bottom = head_y.max(tail_y).min(judge_line);
                if bottom > top {
                    rect(out, x + w * 0.22, top, w * 0.56, bottom - top, c.with_alpha(0.7 * base_a));
                }
                if head_y >= l.top && head_y <= judge_line + 20.0 {
                    rect(out, x, head_y - note_h * 0.5, w, note_h, c);
                }
                if tail_y >= l.top && tail_y <= judge_line + 20.0 {
                    rect(out, x, tail_y - note_h * 0.4, w, note_h * 0.8, c);
                }
            }
            NoteKind::Tap => {
                if head_y >= l.top && head_y <= judge_line + 20.0 {
                    rect(out, x, head_y - note_h * 0.5, w, note_h, c);
                }
            }
        }
    }

    // 判定线与键帽。判定线以 judge_line 为中心，即 y_at(draw_now) 的落点；
    // 判定时刻仍由 chart_delta 的时间基准决定，只有几何时钟带显示偏移。
    // 闪烁周期 1s、强度更大、更透。
    let blink = 0.25 + 0.70 * (0.5 + 0.5 * (now as f64 / 1000.0 * std::f64::consts::TAU).sin());
    rect(
        out, l.x0 - 6.0, judge_line - note_h * 0.5,
        l.field_w + 12.0, note_h,
        skin.accent.with_alpha(blink as f32),
    );
    // 键帽高度 = 原 26px 的 66% 取整，再随窗口高度线性放大（取整）。文字
    // 改走 center_in：gfx 侧按真实字形 advance 之和居中，垂直也按墨迹
    // 居中，跟着键帽高度一起变化；字号本身不变。
    let cap_h = sh(17.0, vp);
    for lane in lane_first..lane_end {
        let x = col(lane);
        let cap = tone(lane);
        let r = [x + 2.0, l.judge_y + 8.0, l.lane_w - 4.0, cap_h];
        rect(out, r[0], r[1], r[2], r[3], if play.down[lane] { skin.accent } else { cap });
        // 与按键设置面板同源：改键后键帽立刻显示新键名。
        let slot = if zone == 0 { lane - base } else { SLOT_2P + lane - base };
        center_in(out, &KeyBindings::display(kb.name_at(slot as u8)), r, TXT_SMALL, skin.bg);
    }

    // 按下反馈：与触发反馈分开。按住时从 0 渐入，松开后从当时的亮度渐出，
    // 不循环播放、不叠横向亮线。光柱高度恒为轨道区的 25%，下端与判定线
    // 对齐，往上线性渐隐到全透明；横带精确拼接，不留重叠造成的亮线。
    let press_h = track_h * 0.25;
    const PRESS_BANDS: usize = 24;
    const FADE_IN_MS: f64 = 120.0;
    const FADE_OUT_MS: f64 = 180.0;
    for lane in lane_first..lane_end {
        let released = play.release_ms[lane] >= play.press_ms[lane];
        let a = if !released {
            ((now - play.press_ms[lane]) / FADE_IN_MS).clamp(0.0, 1.0)
        } else {
            let peak = ((play.release_ms[lane] - play.press_ms[lane]) / FADE_IN_MS)
                .clamp(0.0, 1.0);
            peak * (1.0 - (now - play.release_ms[lane]) / FADE_OUT_MS).clamp(0.0, 1.0)
        };
        if a <= 0.0 {
            continue;
        }
        let a = a as f32;
        let x = col(lane);
        let bh = press_h / PRESS_BANDS as f32;
        for b in 0..PRESS_BANDS {
            // b=0 是光柱顶端（全透明），b=last 是判定线一侧（最亮）。
            let up = (b as f32 + 0.5) / PRESS_BANDS as f32;
            rect(
                out, x + 2.0, judge_line - press_h + b as f32 * bh,
                l.lane_w - 4.0, bh,
                skin.accent.with_alpha(0.30 * a * up),
            );
        }
    }

    // 命中反馈：按判定档位着色，从判定线向上下扩散，320ms 内淡出。
    // 漏击也走同一条路径，显示为失误色；多键同时命中时各自独立显示。
    // 长音符按住期间循环播放短音符的触发效果；尾判定 / 松开后会写入
    // 新的 hit_fx，由新时间戳正常淡出。
    for lane in lane_first..lane_end {
        let (t, grade) = play.hit_fx[lane];
        let holding = play.holding[lane].is_some();
        let raw = now - t;
        if !holding && (raw < 0.0 || raw >= 320.0) {
            continue;
        }
        let age = if holding { raw.rem_euclid(320.0) } else { raw };
        let fade = 1.0 - (age as f32) / 320.0;
        let grow = age as f32 / 320.0;
        let c = skin.judge_color(play.rule.display_judgement(grade));
        let x = col(lane);
        let h = 4.0 + 46.0 * grow;
        rect(out, x + 2.0, judge_line - h * 0.5, l.lane_w - 4.0, h,
             c.with_alpha(0.55 * fade));
        rect(out, x + 2.0, judge_line - 2.0, l.lane_w - 4.0, 4.0,
             c.with_alpha(0.95 * fade));
        line(out, x + 2.0, judge_line - h * 0.5,
             x + l.lane_w - 2.0, judge_line - h * 0.5,
             2.0, c.with_alpha(0.80 * fade));
    }

    // 歌曲名 / 规则 / 帧率 / 警告是全屏共享 HUD，只在第一区绘制一次。
    if zone == 0 {
    // HUD：歌曲名与准备 / 暂停提示用 TXT_LARGE，其余行 TXT_SMALL；字号
    // 不随窗口变化（弹奏区连击数 / 判定文字除外，它们只缩放位图）。
    label(out, &play.chart.title, 24.0, 30.0, TXT_LARGE, skin.text);
    // 居左时轨道从 x=56 起，左上文字会压在轨道顶部；把难度行、判定
    // 规则、警告三行按原顺序移到右上按钮行下方，右端与退出按钮右端
    // （vp.w-24）对齐。right_text 自带 8px 内边距，所以盒右端取 vp.w-16。
    // 其余位置保持左上原布局。
    let right_hud = single && field_pos == FieldPosition::Left;
    let rh_w = 460.0;
    let rh_x = vp.w - 16.0 - rh_w;
    // BMS 一张谱面一个等级，不套 OJN 的 EX/NM/HD 名称。
    let dim_text = if play.song.format.is_single_chart() {
        format!("等级 {}  BPM {:.1}", play.chart.level, play.chart.base_bpm)
    } else {
        format!(
            "{}  等级 {}  BPM {:.1}",
            play.chart.difficulty.label(), play.chart.level, play.chart.base_bpm
        )
    };
    // 回放观看优先于冻结的双打模式：从管理页播放一份双区回放时，冻结的
    // 角色仍可能是玩家对战 / 自动挑战，显示的却必须是「回放」。挑战局
    // 有真人演奏区，仍按双打模式名显示。
    let mode = if replay_viewing {
        "  回放"
    } else {
        match play.double_mode {
            Some(DoubleMode::Versus) => "  玩家对战",
            Some(DoubleMode::VsAuto) => "  自动挑战",
            Some(DoubleMode::Challenge) => "  回放挑战",
            Some(DoubleMode::Ensemble) => "  玩家合奏",
            None if play.autoplay => "  自动演奏",
            None => "  玩家演奏",
        }
    };
    let dim_text = format!("{}{}", dim_text, mode);
    if !single {
        center_in(out, &dim_text, [info_x, 48.0, center_info_w, 24.0], TXT_SMALL, skin.dim);
    } else if right_hud {
        right_text(out, &dim_text, [rh_x, btn_y + btn_h + 10.0, rh_w, 28.0], TXT_SMALL, skin.dim);
    } else {
        label(out, &dim_text, 24.0, 56.0, TXT_SMALL, skin.dim);
    }
    // 判定规则：居中/居右时跟在难度行下一行，左端同为 24；居左时
    // 与难度行/警告一起右移，排在三行中间。
    let rule_text = format!(
        "{} 判定 / {}  {}",
        play.rule.mode.label(),
        play.rule.difficulty.label(),
        crate::game::note_fx_label(play.note_fx)
    );
    if !single {
        center_in(out, &rule_text, [info_x, 76.0, center_info_w, 24.0], TXT_SMALL, skin.dim);
    } else if right_hud {
        right_text(out, &rule_text, [rh_x, btn_y + btn_h + 40.0, rh_w, 28.0], TXT_SMALL, skin.dim);
    } else {
        label(out, &rule_text, 24.0, 80.0, TXT_SMALL, skin.dim);
    }
    // 帧率在重新开始按钮左侧，与按钮同高同盒，墨迹垂直居中。
    if show_fps {
        box_text(out, &format!("帧率 {:.0}", fps), [fps_x, btn_y, fps_w, btn_h], TXT_SMALL, skin.accent, false);
    }
    // 警告跟在判定规则下一行，左端同为 24；居左时排到右上三行最下。
    // 警告固定显示：OJM 不可用、BMS 按键音未找到 / 解码失败，或 VOS 的
    // MIDI 端口打开失败；细节走诊断输出。
    if let Some(w) = &play.warning {
        if !single {
            center_in(out, w, [info_x, 104.0, center_info_w, 24.0], TXT_SMALL, skin.warn);
        } else if right_hud {
            right_text(out, w, [rh_x, btn_y + btn_h + 70.0, rh_w, 28.0], TXT_SMALL, skin.warn);
        } else {
            label(out, w, 24.0, 104.0, TXT_SMALL, skin.warn);
        }
    }

    }
    // 分数明细区：单区是「标签左对齐 + 数值右对齐」共用一个盒；双打拆成
    // 三列，中央标签列只由 1P 那一趟绘制，两个数值列各画各区的成绩。
    let (bonus_ratio, bonus_text) = score.combo_bonus();
    let stat_row = |out: &mut Frame, i: usize, name: &str, value: &str, color: Color| {
        let r = [stats_x, stats_top + i as f32 * STATS_STEP, stats_w, STATS_STEP];
        if single {
            box_text(out, name, r, STATS_FS, color, false);
        } else if zone == 0 {
            center_in(out, name,
                      [label_x, r[1], STATS_LABEL_W, STATS_STEP], STATS_FS, color);
        }
        right_text(out, value, r, STATS_FS, color);
    };
    stat_row(out, 0, "得分", &score.score.to_string(), skin.text);
    stat_row(out, 1, "准确率", &format!("{:.2}%", score.accuracy() * 100.0), skin.text);
    stat_row(out, 2, "最大连击", &score.max_combo.to_string(), skin.text);
    stat_row(out, 3, "加成档位", &bonus_text, skin.combo);
    // 各档位判定数量：Mania 参考多选结算表按 MAX100% / MAX90~50 /
    // MAX40%~10% 三组区间合并，O2Jam 逐档列出；失误行复用 grade_label。
    let mut n = 4;
    if play.rule.mode == JudgeMode::Mania {
        let groups: [(String, u32, u32); 3] = [
            ("MAX100%".to_string(), score.counts[10], 10),
            ("MAX90~50".to_string(), score.counts[5..=9].iter().sum::<u32>(), 7),
            ("MAX40%~10%".to_string(), score.counts[1..=4].iter().sum::<u32>(), 3),
        ];
        for (name, count, g) in groups {
            stat_row(
                out, n, &name, &count.to_string(),
                skin.judge_color(play.rule.display_judgement(g)),
            );
            n += 1;
        }
    } else {
        for g in (1..=play.rule.max_grade()).rev() {
            stat_row(
                out, n, &play.rule.grade_label(g),
                &score.counts[g as usize].to_string(),
                skin.judge_color(play.rule.display_judgement(g)),
            );
            n += 1;
        }
    }
    stat_row(out, n, &play.rule.grade_label(MISS), &score.misses.to_string(), skin.miss);

    // 生命条（原版评分对象 +0x8 / +0xc）与 combo 加成条：直角竖条，
    // 宽 bar_w、高轨道区 30%，下端与判定线底端对齐（bar_bottom 即
    // judge_line + note_h/2），无标签。combo 加成用各自判定方式的原版计数：O2Jam 的 +0x38 每 50
    // 点升级，Mania 的 high_combo/75 喂给 1+0.05c²。
    // 未填充区与轨道背景同色，描边/刻度与轨道分隔线同色。
    let bar_stroke = skin.divider.with_alpha(1.0);
    let bar_track = skin.field.with_alpha(1.0);
    life_bar(
        out, life_x, bar_y, bar_w, bar_h,
        score.life_ratio(), bar_stroke, bar_track, vp.scale,
    );
    // 护盾填充取判定线颜色，沿用判定线的闪烁曲线，周期 2s。
    // 幅度相对上一版 0.175 加倍回 0.35，基准亮度保持 0.60。
    let shield_blink = 0.60
        + 0.35 * (0.5 + 0.5 * (now as f64 / 2000.0 * std::f64::consts::TAU).sin());
    let shield_fill = skin.accent.with_alpha(shield_blink as f32);
    // Mania 规则没有护盾（+0x3c 是 O2Jam 的 COOL 连击产物），不画指示器。
    if play.rule.mode == JudgeMode::O2Jam {
        shield_dots(
            out, life_x, bar_y, bar_w,
            (score.shield.max(0) as usize).min(ScoreBoard::SHIELD_MAX as usize),
            ScoreBoard::SHIELD_MAX as usize,
            bar_stroke, bar_track, shield_fill, vp.scale,
        );
    }
    // 连击条不再随触发音符变色：填充恒定取明细区「加成档位」的文字色。
    let combo_fill = skin.combo;
    combo_bar(
        out, combo_x, bar_y, bar_w, bar_h,
        bonus_ratio, bar_stroke, bar_track, combo_fill, vp.scale,
    );

    // 判定档位与连击数上移到「底端向上 30% 轨道高度」附近，并带动效。
    // 它们属于弹奏区，跟随轨道水平位置居中。
    let field_cx = l.x0 + l.field_w * 0.5;
    let field_center = |out: &mut Frame, text: &str, y: f32, size: f32, color: Color| {
        if field_pos == FieldPosition::Center && single {
            center(out, text, y, size, color);
        } else {
            center_field(out, text, y, size, color, field_cx, l.field_w);
        }
    };
    let fx_y = l.judge_y - 0.30 * track_h;
    // 仅对同一套字形位图做缩放（gfx 的 size 就是 TXT_LARGE 的倍率），不
    // 产生新的字号 / 缓存键；窗口越宽，弹奏区连击数与判定文字越大。
    let field_scale = vp.w / BASE_W;
    if let Some(g) = play.last_judge[zone] {
        let age = now - play.last_judge_ms[zone];
        if age >= 0.0 && age < 420.0 {
            let t = (age / 420.0) as f32;
            let pop = 1.0 - (t * 3.0).min(1.0);
            let j = play.rule.display_judgement(g);
            // 动画改为对同一套大字号位图做缩放，不产生新字号 / 新缓存键。
            field_center(
                out, &play.rule.grade_label(g), fx_y,
                TXT_LARGE * (1.0 + 0.22 * pop) * field_scale,
                skin.judge_color(j).with_alpha(1.0 - t * t),
            );
        }
    }
    if score.combo >= 3 {
        let bump = (1.0 - ((now - play.last_judge_ms[zone]) / 260.0) as f32).clamp(0.0, 1.0);
        let pulse = 0.5 + 0.5 * (now as f64 / 620.0 * std::f64::consts::TAU).sin() as f32;
        field_center(
            out, &format!("{} COMBO", score.combo), fx_y - 104.0,
            TXT_LARGE * (1.0 + 0.2 * bump + 0.067 * pulse) * field_scale, skin.combo,
        );
    }

    if now < crate::chart::LEAD_IN_MS {
        let n = ((crate::chart::LEAD_IN_MS - now) / 500.0).ceil() as i32;
        field_center(out, &format!("准备 {}", n.max(1)), l.judge_y - 210.0, TXT_LARGE, skin.accent);
    }
    if play.paused {
        field_center(out, "已暂停 · F7 继续", l.judge_y - 280.0, TXT_LARGE, skin.warn);
    }
    // 进度条 / 底部信息 / 顶部按钮也是全屏共享，只画一次；否则按钮
    // 命中区会重复入栈，两个区的轨道也会各盖一层 HUD。
    if zone == 0 {
    let prog = (now / play.chart.duration_ms).clamp(0.0, 1.0);
    rect(out, 24.0, vp.h - 20.0, vp.w - 48.0, 5.0, skin.progress_track);
    // 分段练习选区：在进度条上叠一段高亮，一眼能看出练的是哪一段。
    if let Some((a, b)) = play.segment() {
        let d = play.chart.duration_ms.max(1.0);
        let x0 = 24.0 + (vp.w - 48.0) * (a / d).clamp(0.0, 1.0) as f32;
        let x1 = 24.0 + (vp.w - 48.0) * (b / d).clamp(0.0, 1.0) as f32;
        rect(out, x0, vp.h - 22.0, (x1 - x0).max(2.0), 9.0, skin.combo.with_alpha(0.75));
    }
    rect(out, 24.0, vp.h - 20.0, (vp.w - 48.0) * (prog as f32), 5.0, skin.accent);
    // 进度条上方右侧：已播放 / 当前曲总时长，多选时再接剩余未播曲总时长。
    let played = fmt_duration((now.max(0.0) / 1000.0).floor() as u32);
    let total = fmt_duration((play.chart.duration_ms / 1000.0).ceil() as u32);
    let clock = if play.set_total > 1 {
        format!("{} / {} / {}", played, total, fmt_duration(remaining_s))
    } else {
        format!("{} / {}", played, total)
    };
    let cw = clock.chars().count() as f32 * 10.5;
    // 底部信息行整体上移 6px：离键帽更近、离进度条稍远。进度条自身不动。
    let info_y = vp.h - 36.0;
    label(out, &clock, vp.w - 24.0 - cw, info_y, TXT_SMALL, skin.text);
    // 提示里的按键一律取自当前键位绑定，键名前后各留一个空格；区间练习
    // 的 1 / 2 / 3 是固定物理键，同样按这个写法显示。
    let key = |sh: usize| {
        format!(" {} ", KeyBindings::display(kb.name_at((LANES + sh) as u8)))
    };
    // 区间练习只提示下一步该按哪个键：1 起点 -> 2 终点 -> 3 取消；
    // 播放回放时不显示这项提示。
    let seg_hint = if play.replay.is_some() {
        String::new()
    } else {
        let text = if play.segment().is_some() {
            "区间练习：按 3 取消选区"
        } else if play.seg_start.is_some() {
            "区间练习：按 2 设置终点"
        } else {
            "区间练习：按 1 设置起点"
        };
        format!(" {text}")
    };
    let info = format!(
        "音符下落速度：{:.2}（按{}减速，按{}加速） 音乐播放速度：{:.1}（按{}减速，按{}加速，按{}恢复）{}",
        play.speeds[zone],
        key(SH_SLOWER),
        key(SH_FASTER),
        crate::game::music_rate(play.music_gear),
        key(SH_RATE_DOWN),
        key(SH_RATE_UP),
        key(SH_RATE_NORMAL),
        seg_hint
    );
    // 与右侧播放时间用同一种文字色。
    label(out, &info, 24.0, info_y, TXT_SMALL, skin.text);
    // 上一首 / 下一首与底部信息同一行，排在文字右侧。
    let info_w: f32 = info
        .chars()
        .map(|c| if (c as u32) > 0x2e80 { TXT_SMALL } else { TXT_SMALL * 0.555 })
        .sum();
    let mut bx = 24.0 + info_w + 12.0;
    if play.set_total > 1 && play.set_index > 1 {
        let t = format!("上一首{}", shortcut_label(kb, SH_PREV_SONG));
        button_sized(out, hits, &t, [bx, info_y - 20.0, 84.0, 30.0], TXT_SMALL, Action::PrevSong, skin, mouse);
        bx += 90.0;
    }
    if play.set_total > 1 && play.set_index < play.set_total {
        let t = format!("下一首{}", shortcut_label(kb, SH_NEXT_SONG));
        button_sized(out, hits, &t, [bx, info_y - 20.0, 84.0, 30.0], TXT_SMALL, Action::NextSong, skin, mouse);
    }

    // 重新开始左侧依次是「加入收藏」「暂停」，最右仍是退出。四个按钮
    // 右端固定 vp.w-24，间距收紧到 4px。
    const TOP_BTN_W: f32 = 110.0;
    const TOP_BTN_GAP: f32 = 4.0;
    let top_x = |i: f32| vp.w - 24.0 - 4.0 * TOP_BTN_W - 3.0 * TOP_BTN_GAP + i * (TOP_BTN_W + TOP_BTN_GAP);
    let pause_text = format!("{}{}", if play.paused { "继续" } else { "暂停" }, shortcut_label(kb, SH_PAUSE));
    let fav_text = format!("{}{}", if favorited { "取消收藏" } else { "加入收藏" }, shortcut_label(kb, SH_FAVORITE));
    button_sized(out, hits, &pause_text, [top_x(0.0), btn_y, TOP_BTN_W, btn_h], TXT_SMALL, Action::TogglePause, skin, mouse);
    button_sized(out, hits, &fav_text, [top_x(1.0), btn_y, TOP_BTN_W, btn_h], TXT_SMALL, Action::TogglePlayFavorite, skin, mouse);
    button_sized(out, hits, "重新开始", [top_x(2.0), btn_y, TOP_BTN_W, btn_h], TXT_SMALL, Action::RestartSong, skin, mouse);
    button_sized(out, hits, "退出", [top_x(3.0), btn_y, TOP_BTN_W, btn_h], TXT_SMALL, Action::BackToSelect, skin, mouse);
    }
    // 视频 BGA 不存在时的歌词回退，按弹奏区位置放在对侧，并避开血条、
    // 护盾指示、连击条和得分明细区。护盾方块竖排在血条上方，最上一个的
    // 顶端就是护盾区上界；明细区底端与两条竖条对齐。
    if single {
    let shield_top = bar_y - 20.0
        - (ScoreBoard::SHIELD_MAX as usize - 1) as f32 * (bar_w + 10.0)
        - bar_w;
    let hud = [
        [life_x, bar_y, bar_w, bar_h],
        [life_x, shield_top, bar_w, bar_y - shield_top],
        [combo_x, bar_y, bar_w, bar_h],
        [stats_x, stats_top, stats_w, STATS_ROWS as f32 * STATS_STEP],
    ];
    draw_lyrics(out, play, &l, field_pos, skin, vp, &hud);
    }
    } // zone

}

fn draw_results(
    out: &mut Frame,
    hits: &mut Hits,
    app: &App,
    skin: &Skin,
    vp: Viewport,
    mouse: Mouse,
) {
    out.push(Draw::Clear(skin.bg));
    if app.set_total > 1 {
        draw_set_results(out, app, skin, vp);
    } else if let (Some(r), Some(r2)) = (
        app.set_results.iter().flatten().last(), &app.double_result,
    ) {
        // 单曲双打：中间标签、左右各一区数值，与播放页得分明细区同形。
        draw_double_results(out, r, r2, skin, vp);
    } else if let Some(r) = app.set_results.iter().flatten().last() {
        draw_single_results(out, r, skin);
    }
    // 右上角：与选曲页顶栏同一规格（右端 28px、y=28、36 高、TXT_SMALL）。
    if app.config.show_fps {
        box_text(out, &format!("帧率 {:.0}", app.fps), [vp.w - 28.0 - 108.0, 28.0, 108.0, 36.0], TXT_SMALL, skin.accent, true);
    }
    // 三格居中：重新开始 / 保存回放 / 返回，各 120 宽、间隔 20；回放观看
    // 或本局没有待保存回放（自动演奏、区间练习）时隐藏中间的「保存回放」，
    // 另两格位置不变。
    let bx = vp.w * 0.5 - 200.0;
    button(out, hits, "重新开始", [bx, vp.h - 88.0, 120.0, 40.0], Action::RestartSong, skin, mouse);
    if !app.replay_viewing && !app.pending_replays.is_empty() {
        button(out, hits, "保存回放", [bx + 140.0, vp.h - 88.0, 120.0, 40.0],
               Action::SaveReplay, skin, mouse);
    }
    let back_text = format!("返回{}", shortcut_label(&app.config.keybinds, SH_ESCAPE));
    button(out, hits, &back_text, [bx + 280.0, vp.h - 88.0, 120.0, 40.0], Action::BackToSelect, skin, mouse);
    // The results-screen "save replay" button opens only this window.
    draw_rename_dialog(out, hits, app, skin, vp, mouse);
}

/// Local civil date of `created_unix_ms` (UTC) in the machine's own zone.
/// The offset and DST come from the OS; the value lives in the replay header,
/// so renaming rewrites the file without changing this string.
#[cfg(windows)]
fn local_parts(ms: u64) -> Option<(i32, i32, i32, i32, i32, i32)> {
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
    let (y, m, d, hh, mm, ss) = utc_parts(ms);
    let st = SYSTEMTIME {
        wYear: y as u16, wMonth: m as u16, wDayOfWeek: 0, wDay: d as u16,
        wHour: hh as u16, wMinute: mm as u16, wSecond: ss as u16,
        wMilliseconds: (ms % 1000) as u16,
    };
    let mut local = SYSTEMTIME::default();
    // NULL timezone = the machine's current zone; the OS applies DST for the
    // timestamp being converted, which GetTimeZoneInformation alone cannot.
    if unsafe { SystemTimeToTzSpecificLocalTime(None, &st, &mut local) }.is_ok() {
        Some((local.wYear as i32, local.wMonth as i32, local.wDay as i32,
              local.wHour as i32, local.wMinute as i32, local.wSecond as i32))
    } else { None }
}

#[cfg(unix)]
fn local_parts(ms: u64) -> Option<(i32, i32, i32, i32, i32, i32)> {
    let t = (ms / 1000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() { return None }
    Some((tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday,
          tm.tm_hour, tm.tm_min, tm.tm_sec))
}

#[cfg(not(any(windows, unix)))]
fn local_parts(ms: u64) -> Option<(i32, i32, i32, i32, i32, i32)> {
    Some(utc_parts(ms))
}

/// UTC civil date, also used as the fallback when no local zone is available.
fn utc_parts(ms: u64) -> (i32, i32, i32, i32, i32, i32) {
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days, proleptic Gregorian.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + i64::from(m <= 2);
    (y as i32, m as i32, d as i32,
     (sod / 3600) as i32, ((sod / 60) % 60) as i32, (sod % 60) as i32)
}

fn saved_at(ms: u64) -> String {
    if ms == 0 { return "未知".into() }
    let (y, m, d, hh, mm, ss) = local_parts(ms).unwrap_or_else(|| utc_parts(ms));
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", y, m, d, hh, mm, ss)
}

/// 回放管理：列表（可多选）、详情、批量导入进度与各类二次确认。
fn draw_replays(
    out: &mut Frame,
    hits: &mut Hits,
    cover_songs: &mut Vec<usize>,
    app: &App,
    skin: &Skin,
    vp: Viewport,
    mouse: Mouse,
) {
    out.push(Draw::Clear(skin.bg));
    let w = vp.w;
    let h = vp.h;
    let ui = &app.replay_ui;
    label(out, "回放管理", 28.0, 52.0, TXT_LARGE, skin.accent);
    label(out, "记录输入事件、回放时重算判定；可多选、导出、导入、重命名与删除。", 30.0, 78.0, TXT_SMALL, skin.dim);
    line(out, 28.0, 90.0, w - 28.0, 90.0, 1.0, skin.divider);
    // 右上与标题同行：导入回放 / 返回；帧率显示紧随其左。
    button(out, hits, "导入回放", [w - 276.0, 28.0, 128.0, 36.0],
           Action::ReplayImport, skin, mouse);
    button(out, hits, "返回", [w - 140.0, 28.0, 112.0, 36.0], Action::CloseReplays, skin, mouse);
    if app.config.show_fps {
        box_text(out, &format!("帧率 {:.0}", app.fps), [w - 392.0, 28.0, 108.0, 36.0],
                 TXT_SMALL, skin.accent, true);
    }

    // List / detail split: rows on the left, frozen environment on the right.
    let dx = w - 420.0;
    let rw = (dx - 56.0).max(240.0);
    let y0 = 150.0;
    const ROWH: f32 = 34.0;
    let max_rows = ((h - 240.0) / ROWH).max(3.0) as usize;
    // 起始行的上界是「总行数 - 一屏容量」，不是总行数本身：按 rows.len()
    // 夹紧会多滚出整整一屏空白，而固定 12 的上界在矮窗口里够不到末尾。
    let max_scroll = ui.rows.len().saturating_sub(max_rows);
    let start = ui.scroll.min(max_scroll);
    if ui.rows.is_empty() {
        label(out, "暂无回放。完成一局、点「导入回放」或拖入 .omr / zip 文件即可导入。",
              28.0, y0 + 24.0, TXT_SMALL, skin.dim);
    }
    for k in 0..max_rows {
        let i = start + k;
        let Some(r) = ui.rows.get(i) else { break };
        let y = y0 + k as f32 * ROWH;
        let on = ui.selected.contains(&i);
        rect(out, 28.0, y, rw, ROWH - 2.0, if on { skin.select_hi } else { skin.field });
        let mark = if on { "[x] " } else { "[ ] " };
        let flag = if r.missing { " [谱面缺失]" } else { "" };
        label(out, &format!("{mark}{}{flag}", r.display_name), 36.0, y + 22.0, TXT_SMALL,
              if on { skin.accent } else { skin.text });
        label(out, &format!("{} · {} 分 · {}", r.player_name, r.file.env[0].result.score,
                           if r.file.zone_count == 2 { "双区" } else { "单区" }),
              rw - 170.0, y + 22.0, TXT_SMALL, skin.dim);
        hits.push(Hit { rect: [28.0, y, rw, ROWH - 2.0], action: Action::ReplayToggleRow(i) });
    }
    // 详情：环境快照与资源条目数，来自回放的各段，不改播放状态。
    rect(out, dx, y0, w - dx - 28.0, h - y0 - 130.0, skin.field);
    // 列表右侧滚动条：与选曲页同一套形状（▲▼ + 轨道 + 缩略块 + 20 段
    // 命中），紧贴详情面板左边界，一屏放得下时整组隐藏，连命中也不注册。
    if ui.rows.len() > max_rows {
        let sb_w = 26.0;
        let sb_x = dx - sb_w - 1.0;
        let btn_h = sb_w;
        let sb_h = (max_rows as f32 * ROWH - 2.0 * btn_h).max(0.0);
        let sb_y = y0 + btn_h;
        button(out, hits, "▲", [sb_x, y0, sb_w, btn_h], Action::ScrollTop, skin, mouse);
        button(out, hits, "▼", [sb_x, sb_y + sb_h, sb_w, btn_h],
               Action::ScrollBottom, skin, mouse);
        rect(out, sb_x, sb_y, sb_w, sb_h, skin.progress_track);
        let thumb_h = (sb_h * (max_rows as f32 / ui.rows.len() as f32))
            .max(18.0).min(sb_h);
        let f = (start as f32 / (max_scroll.max(1) as f32)).min(1.0);
        rect(out, sb_x, sb_y + (sb_h - thumb_h) * f, sb_w, thumb_h,
             skin.accent.with_alpha(0.75));
        // 轨道等分 20 段给出命中矩形；game::update 按同帧指针在轨道内的
        // 比例换算起始行，点击帧严格落在轨道内、纯拖动帧才放宽 8px。
        const SB_SEG: usize = 20;
        let seg_h = sb_h / SB_SEG as f32;
        for i in 0..SB_SEG {
            hits.push(Hit {
                rect: [sb_x, sb_y + i as f32 * seg_h, sb_w, seg_h + 0.5],
                action: Action::ScrollBar(i as u8),
            });
        }
    }
    // 选中即显示信息，不需要「查看」按钮。
    let detail = ui.selected.iter().copied().min();
    if let Some(i) = detail {
        if let Some(r) = ui.rows.get(i) {
            let e = &r.file.env[0];
            // Heading: no label, large, wrapped over up to three lines when
            // too long for the panel; the detail block starts below the last
            // line so a long name never overlaps it.
            let panel_w = w - dx - 28.0;
            let heading_lines = label_wrap(
                out, &r.display_name, dx + 12.0, y0 + 30.0, panel_w - 24.0,
                TXT_LARGE, TXT_LARGE + 6.0, skin.accent, 3);
            let speed = (0.2 * e.music_gear as f64).max(0.3);
            let lanes = format!("{} 键（第 {}–{} 轨）", e.lane_count,
                                e.lane_first + 1, e.lane_first + e.lane_count);
            // Grade counts follow the results table's grouping, so one glance
            // at the panel says the same thing as the end-of-song metrics.
            let grade_line = if e.judge_mode == 0 {
                format!("COOL {} · GOOD {} · BAD {} · MISS {}",
                        e.result.counts[3], e.result.counts[2],
                        e.result.counts[1], e.result.miss)
            } else {
                format!("MAX100% {} · MAX90~50 {} · MAX40%~10% {} · BREAK {}",
                        e.result.counts[10],
                        e.result.counts[5..=9].iter().sum::<u32>(),
                        e.result.counts[1..=4].iter().sum::<u32>(),
                        e.result.miss)
            };
            let mut ly = y0 + 62.0
                + heading_lines.saturating_sub(1) as f32 * (TXT_LARGE + 6.0);
            for line_text in [
                format!("玩家名：{}", r.player_name),
                if r.file.zone_count == 2 && r.file.pvp != 0 {
                    format!("双区回放 · 2P 玩家名：{}", r.file.player_name_2)
                } else if r.file.zone_count == 2 {
                    "双区回放".into()
                } else { "单区回放".into() },
                format!("保存时间：{}", saved_at(r.file.created_unix_ms)),
                format!("谱面：{}", r.file.chart.rel_path),
                if e.format == 0 {
                    let d = match e.difficulty { 0 => "简单", 1 => "普通", _ => "困难" };
                    format!("难度：{} / 等级 {}", d, e.level)
                } else {
                    // BMS / DJMAX / VOS / generated charts have no EX/NM/HD.
                    format!("等级 {}", e.level)
                },
                format!("判定：{} / {}",
                        crate::replay::judge_mode_label(e.judge_mode),
                        crate::replay::judge_diff_label(e.judge_difficulty)),
                format!("下落速度 {:.2} · 音乐速度 {:.1} 倍 · {}",
                        e.scroll_speed, speed, lanes),
                format!("得分 {} · 准确率 {:.2}% · 最大连击 {}",
                        e.result.score, e.result.accuracy_e4 as f64 / 100.0,
                        e.result.max_combo),
                grade_line,
                format!("输入记录 {} 条", r.file.events.len()),
            ] {
                label(out, &line_text, dx + 12.0, ly, TXT_SMALL, skin.text);
                ly += 24.0;
            }
            // Cover sits right under the last line, using the full cover
            // (the same image the Large cover-size setting uses), with no label.
            let rel = std::path::Path::new(&r.file.chart.rel_path);
            if let Some(si) = app.songs.iter().position(|s| s.path.ends_with(rel)) {
                if matches!(app.covers.get(si), Some(CoverState::Ready(_))) {
                    out.push(Draw::Cover { song: si, x: dx + 12.0, y: ly, w: 160.0, h: 120.0 });
                }
                cover_songs.push(si);
            }
        }
    } else {
        label(out, "选中回放后显示信息。", dx + 12.0, y0 + 28.0, TXT_SMALL, skin.dim);
    }

    // Bottom action row; every button is a real hit with its own rectangle.
    let by = h - 88.0;
    let bw = 96.0;
    let gap = 8.0;
    let bx = 28.0;
    let acts: [(&str, Action); 6] = [
        ("全选", Action::ReplaySelectAll),
        ("播放", Action::ReplayPlay),
        ("挑战", Action::ReplayChallenge),
        ("导出", Action::ReplayExport),
        ("重命名", Action::ReplayName),
        ("删除", Action::ReplayDelete),
    ];
    for (k, (t, a)) in acts.iter().enumerate() {
        button(out, hits, t, [bx + k as f32 * (bw + gap), by, bw, 36.0], *a, skin, mouse);
    }
    if !ui.duplicate_names.is_empty() {
        label(out, &format!("有 {} 首歌曲与曲库重复", ui.duplicate_names.len()),
              bx + 256.0, by - 22.0, TXT_SMALL, skin.accent);
    }
    // 回放管理页产生的提示（例如谱面缺失、导入结果）就留在本页，不再
    // 等到返回选曲页才由选曲页的信息格显示。
    if let Some(msg) = crate::game::notice_text(app) {
        center(out, msg, h - 116.0, TXT_SMALL, skin.error);
    }
    if app.drop_hint {
        center(out, "松开以批量导入回放 / 歌曲 / zip 压缩包", h - 148.0, TXT_LARGE, skin.accent);
    }

    // Batch import progress: same modal shape as the generation panel.
    if let Some(job) = &app.import_job {
        backdrop(hits, vp);
        let pw = 420.0;
        let px = (w - pw) * 0.5;
        let py = (h - 140.0) * 0.5;
        rect(out, px, py, pw, 140.0, skin.key_cap);
        let done = job.done.load(std::sync::atomic::Ordering::Relaxed);
        label(out, "正在导入…", px + 24.0, py + 42.0, TXT_LARGE, skin.accent);
        label(out, &format!("{done} / {}", job.total), px + 24.0, py + 82.0, TXT_SMALL, skin.text);
    }

    // Aggregated duplicate confirmation (song import only).
    if !ui.duplicate_names.is_empty() {
        backdrop(hits, vp);
        let pw = 460.0;
        let px = (w - pw) * 0.5;
        let py = (h - 200.0) * 0.5;
        rect(out, px, py, pw, 200.0, skin.key_cap);
        label(out, "发现重复歌曲", px + 24.0, py + 40.0, TXT_LARGE, skin.accent);
        label(out, &format!("{} 首歌曲已在曲库中，是否仍按 _2 规则继续导入？",
                            ui.duplicate_names.len()), px + 24.0, py + 74.0, TXT_SMALL, skin.text);
        button(out, hits, "继续导入", [px + 24.0, py + 130.0, 140.0, 38.0],
               Action::ImportDuplicatesContinue, skin, mouse);
        button(out, hits, "跳过重复", [px + 176.0, py + 130.0, 140.0, 38.0],
               Action::ImportDuplicatesCancel, skin, mouse);
    }

    if ui.confirm_delete {
        backdrop(hits, vp);
        let pw = 420.0;
        let px = (w - pw) * 0.5;
        let py = (h - 160.0) * 0.5;
        rect(out, px, py, pw, 160.0, skin.key_cap);
        label(out, "删除选中的回放？", px + 24.0, py + 44.0, TXT_LARGE, skin.accent);
        label(out, "只删除回放文件，不影响曲库与歌曲。", px + 24.0, py + 74.0, TXT_SMALL, skin.dim);
        button(out, hits, "确认删除", [px + 24.0, py + 104.0, 120.0, 36.0],
               Action::ReplayDeleteConfirm, skin, mouse);
        button(out, hits, "取消", [px + 156.0, py + 104.0, 120.0, 36.0],
               Action::ReplayDeleteCancel, skin, mouse);
    }

    draw_rename_dialog(out, hits, app, skin, vp, mouse);
}

/// Naming window shared by the results screen and the replay manager. Labels
/// sit to the left of the inputs; 保存 / 取消 are symmetric in the box: the
/// save button's left gap equals the cancel button's right gap.
fn draw_rename_dialog(
    out: &mut Frame,
    hits: &mut Hits,
    app: &App,
    skin: &Skin,
    vp: Viewport,
    mouse: Mouse,
) {
    let ui = &app.replay_ui;
    let Some((_, d, p)) = &ui.rename else { return };
    backdrop(hits, vp);
    let pw = 460.0;
    // Frozen at save time: two human zones may come from a double setup OR
    // from a two-zone replay restarted as a live run by the play shortcuts.
    let two = ui.rename_player && ui.rename_two;
    let names_only = ui.rename_names_only;
    let ph = if names_only { 200.0 } else if two { 272.0 } else { 220.0 };
    let px = (vp.w - pw) * 0.5;
    let py = (vp.h - ph) * 0.5;
    rect(out, px, py, pw, ph, skin.key_cap);
    let bx = px + 96.0;
    let bw = pw - 120.0;
    if !names_only {
        label(out, "回放名", px + 24.0, py + 70.0, TXT_SMALL, skin.text);
        edit_box(out, hits, [bx, py + 44.0, bw, 36.0],
                 edit_text(app, EditField::ReplayName).unwrap_or(d), "显示名",
                 matches!(app.edit, Some((EditField::ReplayName, _))),
                 Action::FocusReplayName, skin, None);
    }
    if ui.rename_player {
        let y1 = py + if names_only { 44.0 } else { 96.0 };
        label(out, "1P 玩家名", px + 24.0, y1 + 26.0, TXT_SMALL, skin.text);
        edit_box(out, hits, [bx, y1, bw, 36.0],
                 edit_text(app, EditField::ReplayPlayer).unwrap_or(p), "1P 玩家名",
                 matches!(app.edit, Some((EditField::ReplayPlayer, _))),
                 Action::FocusReplayPlayer, skin, None);
        if two {
            let y2 = py + if names_only { 96.0 } else { 148.0 };
            label(out, "2P 玩家名", px + 24.0, y2 + 26.0, TXT_SMALL, skin.text);
            edit_box(out, hits, [bx, y2, bw, 36.0],
                     edit_text(app, EditField::ReplayPlayer2)
                        .unwrap_or(&app.replay_ui.rename_player2), "2P 玩家名",
                     matches!(app.edit, Some((EditField::ReplayPlayer2, _))),
                     Action::FocusReplayPlayer2, skin, None);
        }
    }
    let by = py + ph - 60.0;
    button(out, hits, "保存", [px + 24.0, by, 120.0, 36.0],
           Action::ReplayNameConfirm, skin, mouse);
    button(out, hits, "取消", [px + pw - 144.0, by, 120.0, 36.0],
           Action::ReplayNameCancel, skin, mouse);
}

/// 多选连播：一张表列出本组每首歌的成绩，读 `set_results` 槽位，
/// 重试覆盖槽位后表里自然就是新成绩。双打局的每个指标拆成 1P / 2P
/// 两列，第二列读与 `set_results` 平行的 `set_results_2p`。滚轮翻页。
fn draw_set_results(out: &mut Frame, app: &App, skin: &Skin, vp: Viewport) {
    let total = app.set_total;
    center(out, &format!("共 {} 首 · 滚轮翻页", total), 124.0, TXT_SMALL, skin.dim);
    // 表头与每行共用同一组列坐标；数值列按可用宽度整体缩放，窄窗口也不越界。
    let name_w = (vp.w * 0.22).max(140.0);
    let c0 = 40.0;
    let c1 = 88.0;
    let level_x = c1 + name_w;
    let level_w = 68.0;
    let start = level_x + level_w;
    let mode = app
        .set_results
        .iter()
        .flatten()
        .next()
        .map(|r| r.judge_mode)
        .unwrap_or(app.config.judge_mode);
    let metric_heads: Vec<&str> = match mode {
        JudgeMode::O2Jam =>
            vec!["得分", "准确率", "最大连击", "COOL", "GOOD", "BAD", "MISS"],
        JudgeMode::Mania =>
            vec!["得分", "准确率", "最大连击", "MAX100%", "MAX90~50", "MAX40%~10%", "BREAK"],
    };
    // 双打把除「歌曲」「等级」外的每一项拆成 1P / 2P 两列。
    // `app.double` is cleared for replay viewing, but a multi-song replay SET
    // of two-zone replays still fills `set_results_2p`; use the data, not the
    // setup flag, or those 2P columns silently disappear from the table.
    let double = app.double.is_some()
        || app.set_results_2p.iter().any(|o| o.is_some());
    let per = if double { 2 } else { 1 };
    let metric_cols = metric_heads.len() * per;
    let (cols, col_w): (Vec<f32>, Vec<f32>) = if double {
        let mw = ((vp.w - 28.0 - start) / metric_cols as f32).max(1.0);
        ((0..metric_cols).map(|i| start + i as f32 * mw).collect(),
         vec![mw; metric_cols])
    } else {
        let widths = [120.0, 90.0, 100.0, 96.0, 96.0, 96.0, 76.0];
        let sum: f32 = widths.iter().sum();
        let scale = ((vp.w - 40.0 - start) / sum).min(1.0);
        let mut xs = Vec::with_capacity(widths.len());
        let mut x = start;
        for &w in &widths {
            xs.push(x);
            x += w * scale;
        }
        let ws = widths.iter().map(|w| w * scale).collect();
        (xs, ws)
    };
    let hy = 168.0;
    if double {
        // 两行表头：项目名跨其两列居中，下面一行标出 1P / 2P。
        rect(out, 28.0, hy - 44.0, vp.w - 56.0, 44.0, skin.field);
        label(out, "#", c0, hy - 20.0, TXT_SMALL, skin.dim);
        label(out, "歌曲", c1, hy - 20.0, TXT_SMALL, skin.dim);
        label(out, "等级", level_x, hy - 20.0, TXT_SMALL, skin.dim);
        for (k, h) in metric_heads.iter().enumerate() {
            let x = cols[k * 2];
            center_in(out, h, [x, hy - 44.0, 2.0 * col_w[k * 2], 22.0],
                      TXT_SMALL, skin.dim);
            center_in(out, "1P", [x, hy - 22.0, col_w[k * 2], 20.0],
                      TXT_SMALL, skin.accent);
            center_in(out, "2P", [cols[k * 2 + 1], hy - 22.0, col_w[k * 2 + 1], 20.0],
                      TXT_SMALL, skin.accent);
        }
    } else {
        rect(out, 28.0, hy - 26.0, vp.w - 56.0, 26.0, skin.field);
        label(out, "#", c0, hy - 8.0, TXT_SMALL, skin.dim);
        label(out, "歌曲", c1, hy - 8.0, TXT_SMALL, skin.dim);
        label(out, "等级", level_x, hy - 8.0, TXT_SMALL, skin.dim);
        for (j, h) in metric_heads.iter().enumerate() {
            label(out, h, cols[j], hy - 8.0, TXT_SMALL, skin.dim);
        }
    }

    let step = 26.0;
    let first_y = hy + 10.0;
    let max_rows = ((vp.h - 130.0 - first_y) / step).max(1.0) as usize;
    let start_row = app.results_scroll.min(total.saturating_sub(1));
    let metrics = |r: Option<&crate::game::ResultState>| -> Vec<String> {
        let mut v = vec![
            r.map(|r| r.score.to_string()).unwrap_or_default(),
            r.map(|r| format!("{:.2}%", r.accuracy * 100.0)).unwrap_or_default(),
            r.map(|r| r.max_combo.to_string()).unwrap_or_default(),
        ];
        match mode {
            JudgeMode::O2Jam => {
                for g in [3u32, 2, 1] {
                    v.push(r.map(|r| r.counts[g as usize].to_string()).unwrap_or_default());
                }
            }
            JudgeMode::Mania => {
                v.push(r.map(|r| r.counts[10].to_string()).unwrap_or_default());
                v.push(r.map(|r| r.counts[5..=9].iter().sum::<u32>().to_string())
                        .unwrap_or_default());
                v.push(r.map(|r| r.counts[1..=4].iter().sum::<u32>().to_string())
                        .unwrap_or_default());
            }
        }
        v.push(r.map(|r| r.misses.to_string()).unwrap_or_default());
        v
    };
    for i in start_row..(start_row + max_rows).min(total) {
        let y = first_y + (i - start_row) as f32 * step + 14.0;
        let (row, _) = app.set_list[i];
        let song = app.songs.get(row.song);
        let title = song.map(|s| s.title.as_str()).unwrap_or("");
        let res = app.set_results.get(i).and_then(|o| o.as_ref());
        let res2 = if double { app.set_results_2p.get(i).and_then(|o| o.as_ref()) }
                   else { None };
        let col = if res.is_some() { skin.text } else { skin.dim };
        label(out, &format!("{}", i + 1), c0, y, TXT_SMALL, col);
        row_line(out, &if song.is_some_and(|s| s.format.is_single_chart()) {
                title.to_string()
            } else {
                format!("{} [{}]", title, row.difficulty.label())
            }, c1, y, name_w - 8.0, TXT_SMALL, col, false);
        let level = song.map(|s| s.level(row.difficulty).to_string()).unwrap_or_default();
        label(out, &if level.is_empty() { "—".to_string() } else { level },
              level_x, y, TXT_SMALL, col);
        let a = metrics(res);
        let b = if double { metrics(res2) } else { Vec::new() };
        for j in 0..metric_cols {
            let v = if double {
                if j % 2 == 0 { &a[j / 2] } else { &b[j / 2] }
            } else { &a[j] };
            let txt = if v.is_empty() { "—" } else { v.as_str() };
            let r = [cols[j], y - 12.0, col_w[j], 18.0];
            if double || j == 0 {
                // 双打列窄，全部居中才整齐；单打沿用得分列居中。
                center_in(out, txt, r, TXT_SMALL, col);
            } else {
                label(out, txt, cols[j], y, TXT_SMALL, col);
            }
        }
    }
    center(out, &format!("{} - {} / {}", start_row + 1, (start_row + max_rows).min(total), total),
           vp.h - 118.0, TXT_SMALL, skin.dim);
}

/// 单曲双打结算：中间标签列，左右分别是 1P / 2P 的对应数值。
/// 行集合与播放页得分明细区一致（得分 / 准确率 / 最大连击 / 各档位 /
/// 失误），两列用同一颜色与行距，因此天然对齐。
fn draw_double_results(out: &mut Frame, r1: &crate::game::ResultState,
                       r2: &crate::game::ResultState, skin: &Skin, vp: Viewport) {
    center(out, &r1.title, 124.0, TXT_LARGE, skin.text);
    center(out, &if r1.format.is_single_chart() {
            format!("等级 {}", r1.level)
        } else {
            format!("谱面 {}   等级 {}", r1.difficulty.label(), r1.level)
        }, 152.0, TXT_SMALL, skin.dim);
    center(out, &format!("{} 判定   /   {}", r1.judge_mode.label(), r1.judge_difficulty.label()),
           178.0, TXT_SMALL, skin.dim);

    const LABEL_W: f32 = 120.0;
    const VAL_W: f32 = 160.0;
    const GAP: f32 = 16.0;
    const STEP: f32 = 30.0;
    let cx = vp.w * 0.5;
    let label_x = cx - LABEL_W * 0.5;
    let left_x = label_x - GAP - VAL_W;
    let right_x = label_x + LABEL_W + GAP;
    let y0 = 224.0;
    center_in(out, "1P", [left_x, y0, VAL_W, 22.0], TXT_SMALL, skin.accent);
    center_in(out, "2P", [right_x, y0, VAL_W, 22.0], TXT_SMALL, skin.accent);

    let metrics = |r: &crate::game::ResultState| -> Vec<String> {
        let mut v = vec![
            r.score.to_string(),
            format!("{:.2}%", r.accuracy * 100.0),
            r.max_combo.to_string(),
        ];
        match r.judge_mode {
            JudgeMode::O2Jam => {
                for g in [3u32, 2, 1] { v.push(r.counts[g as usize].to_string()); }
            }
            JudgeMode::Mania => {
                v.push(r.counts[10].to_string());
                v.push(r.counts[5..=9].iter().sum::<u32>().to_string());
                v.push(r.counts[1..=4].iter().sum::<u32>().to_string());
            }
        }
        v.push(r.misses.to_string());
        v
    };
    let rule = JudgeRule::new(r1.judge_mode, r1.judge_difficulty);
    let mut names: Vec<String> = vec!["得分".into(), "准确率".into(), "最大连击".into()];
    match r1.judge_mode {
        JudgeMode::O2Jam => {
            for g in [3u32, 2, 1] { names.push(rule.grade_label(g).to_string()); }
        }
        JudgeMode::Mania => {
            names.push("MAX100%".into());
            names.push("MAX90~50".into());
            names.push("MAX40%~10%".into());
        }
    }
    names.push(rule.grade_label(MISS).to_string());
    let a = metrics(r1);
    let b = metrics(r2);
    for (i, name) in names.iter().enumerate() {
        let y = y0 + 30.0 + i as f32 * STEP;
        let g = match r1.judge_mode {
            JudgeMode::O2Jam if i >= 3 && i < 6 => 6 - i as u32,
            JudgeMode::Mania if i == 3 => 10,
            JudgeMode::Mania if i == 4 => 7,
            JudgeMode::Mania if i == 5 => 3,
            _ => 0,
        };
        let color = if i == names.len() - 1 { skin.miss }
            else if i >= 3 { skin.judge_color(rule.display_judgement(g)) }
            else { skin.text };
        center_in(out, name, [label_x, y, LABEL_W, STEP], TXT_SMALL, skin.dim);
        right_text(out, &a[i], [left_x, y, VAL_W, STEP], TXT_SMALL, color);
        left_text(out, &b[i], [right_x, y, VAL_W, STEP], TXT_SMALL, color);
    }
}

fn draw_single_results(out: &mut Frame, r: &crate::game::ResultState, skin: &Skin) {
    center(out, &r.title, 124.0, TXT_LARGE, skin.text);
    center(out, &if r.format.is_single_chart() {
            format!("等级 {}", r.level)
        } else {
            format!("谱面 {}   等级 {}", r.difficulty.label(), r.level)
        }, 152.0, TXT_SMALL, skin.dim);
    center(out, &format!("{} 判定   /   {}", r.judge_mode.label(), r.judge_difficulty.label()), 178.0, TXT_SMALL, skin.dim);

    center(out, &format!("{:>9}", r.score), 224.0, TXT_LARGE, skin.text);
    center(out, &format!(
            "准确率 {:.2}%    最大连击 {}    / {} 个判定点",
            r.accuracy * 100.0, r.max_combo, r.total_points
        ), 262.0, TXT_SMALL, skin.accent);

    let rule = JudgeRule::new(r.judge_mode, r.judge_difficulty);
    let mut rows: Vec<(String, u32, Judgement)> = Vec::new();
    match r.judge_mode {
        JudgeMode::O2Jam => {
            for g in [3u32, 2, 1] {
                rows.push((rule.grade_label(g), r.counts[g as usize], rule.display_judgement(g)));
            }
        }
        JudgeMode::Mania => {
            for g in (1..=10u32).rev() {
                rows.push((rule.grade_label(g), r.counts[g as usize], rule.display_judgement(g)));
            }
        }
    }
    rows.push((rule.grade_label(MISS), r.misses, Judgement::Miss));
    let step = if rows.len() > 8 { 24.0 } else { 28.0 };
    let mut y = 320.0;
    // 标签按显示宽度（CJK 记 2 格）补到同一宽度，整行居中后数字自然对齐。
    let dispw = |s: &str| s.chars().map(|c| if (c as u32) > 0x2e80 { 2 } else { 1 }).sum::<usize>();
    for (text_label, n, j) in &rows {
        let pad = 12usize.saturating_sub(dispw(text_label));
        let line = format!("{}{} {:>5}", text_label, " ".repeat(pad), n);
        center(out, &line, y, TXT_SMALL, skin.judge_color(*j));
        y += step;
    }
}

/// Destination-library picker shared by song import and replay import with
/// companion songs. One independent choice per song KIND, so a mixed batch
/// asks twice and each kind only lists enabled libraries of its own kind.
fn draw_lib_pick(out: &mut Frame, hits: &mut Hits, app: &App,
                 skin: &Skin, vp: Viewport, mouse: Mouse) {
    let Some(pick) = app.lib_pick.as_ref() else { return };
    backdrop(hits, vp);
    let rows: usize = pick.groups.iter().map(|g| 1 + g.options.len()).sum();
    let pw = 480.0;
    // Two kinds with six libraries each still fit a 768-high window; clamp
    // anyway so a small viewport cannot push the buttons off screen.
    let ph = (150.0 + rows as f32 * 36.0).min(vp.h - 40.0);
    let px = (vp.w - pw) * 0.5;
    let py = (vp.h - ph) * 0.5;
    rect(out, px, py, pw, ph, skin.key_cap);
    label(out, "选择要保存到的曲库", px + 24.0, py + 40.0, TXT_LARGE, skin.accent);
    label(out, "谱面歌曲与无谱面歌曲分别选择各自的曲库。",
          px + 24.0, py + 70.0, TXT_SMALL, skin.dim);
    let mut y = py + 88.0;
    for (gi, g) in pick.groups.iter().enumerate() {
        let name = if g.want == crate::library::LibraryKind::Song {
            "无谱面歌曲"
        } else { "谱面歌曲" };
        label(out, &format!("{}（{} 首）", name, g.folders.len()),
              px + 24.0, y + 16.0, TXT_SMALL, skin.text);
        y += 30.0;
        for (i, root) in g.options.iter().enumerate() {
            let label_name = root.file_name().unwrap_or_default().to_string_lossy();
            let on = g.choice == Some(i);
            toggle_button(out, hits, &format!("{}{}", if on { "● " } else { "○ " }, label_name),
                          [px + 40.0, y, pw - 64.0, 32.0], TXT_SMALL, on,
                          Action::LibPick(gi as u8, i as u8), skin, mouse);
            y += 36.0;
        }
    }
    let ready = pick.groups.iter().all(|g| g.choice.is_some());
    if ready {
        button(out, hits, "确定", [px + pw - 144.0, py + ph - 48.0, 120.0, 36.0],
               Action::LibPickConfirm, skin, mouse);
    }
    button(out, hits, "取消", [px + 24.0, py + ph - 48.0, 120.0, 36.0],
           Action::LibPickCancel, skin, mouse);
}

pub fn build(app: &App, vp: Viewport, mouse: Mouse, cache: &ListCache) -> Scene {
    let mut draws = Frame::new();
    let mut hits = Vec::new();
    let mut cover_songs = Vec::new();
    let skin = &app.skin;
    let mut list_visible = (0, 0);
    match &app.screen {
        Screen::Select => {
            list_visible = draw_select(&mut draws, &mut hits, &mut cover_songs, app, skin, vp, mouse, cache);
        }
        Screen::Libraries => draw_libraries(&mut draws, &mut hits, app, skin, vp, mouse),
        Screen::Settings => draw_settings(&mut draws, &mut hits, app, skin, vp, mouse),
        Screen::Replays => draw_replays(&mut draws, &mut hits, &mut cover_songs, app, skin, vp, mouse),
        Screen::Playing(p) => {
            // 剩余未播曲目 = 当前连播列表里当前这首之后的所有歌的曲长之和。
            let remaining_s: u32 = app
                .set_list
                .iter()
                .skip(p.set_index)
                .map(|(r, _)| {
                    app.songs
                        .get(r.song)
                        .map(|s| s.duration_s(r.difficulty))
                        .unwrap_or(0)
                })
                .sum();
            draw_play(
                &mut draws, &mut hits, p, app.fps, remaining_s,
                app.config.show_fps,
                app.config.play_bga,
                app.config.field_position,
                app.favorites.contains(&p.song.path),
                app.replay_viewing,
                &app.config.keybinds, skin, vp, mouse,
            )
        }
        Screen::Results => draw_results(&mut draws, &mut hits, app, skin, vp, mouse),
    }
    draw_lib_pick(&mut draws, &mut hits, app, skin, vp, mouse);
    // Last so its backdrop covers every screen and modal underneath.
    draw_bg_progress(&mut draws, &mut hits, app, skin, vp);
    Scene { draws, hits, cover_songs, list_visible }
}
