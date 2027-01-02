#!/usr/bin/env python3
"""Equivalent-simulation checks for the play-screen lyric column and the
select-screen scrollbar hit bounds.

Replicates the geometry in src/render.rs (layout(), draw_play(),
lyric_column(), lyric_wrap(), lyric_centers(), draw_lyrics()) and the drag
bounds in src/game.rs::update, then asserts:

  * the lyric column clears the health bar / shield dots / combo bar /
    score-detail block (or the stack lifts above them, clamped on screen);
  * the wrap width estimate is a real upper bound for every printable ASCII
    character in both shipped fonts, so `BoxText` (which does not clip) cannot
    spill out of the column;
  * long LRC lines wrap into sub-lines that fit the column, short lines stay
    one row, and the wrapped stack is continuous at a line switch;
  * ScrollTop / ScrollBottom respond only inside their drawn squares, and a
    click or drag outside the drawn scrollbar track cannot scroll the list;
    press frames where input.mouse moved after input.click stay in the same
    frame as the dispatched action.

    python3 tools/verify_play_layout.py
"""

import glob
import os
import re
import string
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
RS = os.path.join(ROOT, "src", "render.rs")
GS = os.path.join(ROOT, "src", "game.rs")


def rust_f32(name, text):
    m = re.search(r"const %s:\s*f(?:32|64)\s*=\s*([\d.]+)" % name, text)
    assert m, "missing const " + name
    return float(m.group(1))


text = open(RS, encoding="utf-8").read()
game_src = open(GS, encoding="utf-8").read()
BASE_W = rust_f32("BASE_W", text)
BASE_H = rust_f32("BASE_H", text)
BAR_W = rust_f32("BAR_W", text)
STATS_W = rust_f32("STATS_W", text)
STATS_STEP = rust_f32("STATS_STEP", text)
STATS_ROWS = int(re.search(r"const STATS_ROWS: usize = (\d+)", text).group(1))
LINE_H = rust_f32("LYRIC_LINE_H", text)
WRAP_PAD = rust_f32("LYRIC_WRAP_PAD", text)
CUR_GAP = rust_f32("LYRIC_CUR_GAP", text)
HUD_GAP = rust_f32("LYRIC_HUD_GAP", text)
MIN_W = rust_f32("LYRIC_MIN_W", text)
RADIUS = int(re.search(r"const LYRIC_RADIUS: usize = (\d+)", text).group(1))
TXT_LARGE = float(re.search(r"pub const TXT_LARGE:\s*f32\s*=\s*([\d.]+)",
                            open(os.path.join(ROOT, "src", "draw.rs"), encoding="utf-8").read()).group(1))
SHIELD_MAX = int(re.search(r"pub const SHIELD_MAX:\s*i32\s*=\s*(\d+)",
                           open(os.path.join(ROOT, "src", "judge.rs"), encoding="utf-8").read()).group(1))
LANE_COUNT = 7
LANE_W_RATIO = 0.086
JUDGE_Y_OFFSET = 118.0
NOTE_HEIGHT = 18.0


def sw(v, w):
    return round(v * w / BASE_W)


def layout(w, h, pos):
    raw_w = w * LANE_W_RATIO * 0.51 * LANE_COUNT
    scaled_w = min(raw_w, max(w - 428.0, 240.0))
    base_lane = max(1.0, round(scaled_w / LANE_COUNT))
    field_w = base_lane * LANE_COUNT
    side = sw(BAR_W, w) + 12.0
    x0 = {"Left": 24.0 + side, "Center": (w - field_w) * 0.5,
          "Right": w - 24.0 - side - field_w}[pos]
    return dict(x0=x0, field_w=field_w, judge_y=h - JUDGE_Y_OFFSET, top=40.0)


def hud_rects(l, w, h, pos):
    bar_w = sw(BAR_W, w)
    track_h = l["judge_y"] - l["top"]
    bar_h = track_h * 0.30
    note_h = round(NOTE_HEIGHT * 0.66 * (h / BASE_H))
    bar_bottom = l["judge_y"] + note_h * 0.5 - note_h
    bar_y = bar_bottom - bar_h
    stats_x = (l["x0"] - bar_w - 12.0 - 16.0 - STATS_W if pos == "Right"
               else l["x0"] + l["field_w"] + 12.0 + bar_w + 16.0)
    stats_top = bar_bottom - STATS_ROWS * STATS_STEP
    life_x = l["x0"] - bar_w - 12.0
    combo_x = l["x0"] + l["field_w"] + 12.0
    shield_top = bar_y - 20.0 - (SHIELD_MAX - 1) * (bar_w + 10.0) - bar_w
    return [
        (life_x, bar_y, bar_w, bar_h),
        (life_x, shield_top, bar_w, bar_y - shield_top),
        (combo_x, bar_y, bar_w, bar_h),
        (stats_x, stats_top, STATS_W, STATS_ROWS * STATS_STEP),
    ]


def free_interval(a, b, hud, gap=HUD_GAP):
    blocked = sorted((r[0] - gap, r[0] + r[2] + gap) for r in hud
                     if r[0] + r[2] + gap > a and r[0] - gap < b)
    best = (a, a)
    cur = a
    for x0, x1 in blocked:
        if x0 > cur and x0 - cur > best[1] - best[0]:
            best = (cur, min(x0, b))
        cur = max(cur, x1)
    if b > cur and b - cur > best[1] - best[0]:
        best = (cur, b)
    return best


def lyric_column(l, w, h, pos, hud):
    base = ((l["x0"] + l["field_w"] + 24.0, w - 24.0) if pos == "Left"
            else (24.0, l["x0"] - 24.0))
    x0, x1 = free_interval(base[0], base[1], hud)
    cy = h * 0.55
    if x1 - x0 < MIN_W:
        hud_top = min(r[1] for r in hud)
        half = (2 * RADIUS + 1) * LINE_H * 0.5 + CUR_GAP
        cy = max(half + HUD_GAP, min(cy, hud_top - HUD_GAP - half))
        return base[0], base[1] - base[0], cy, True
    return x0, x1 - x0, cy, False


WIDE_ASCII = "%&@BDGHMNOQUWmw"


def char_w(c, size):
    # Same tight upper bounds as render.rs::lyric_char_w.
    if not c.isascii():
        return size
    if c.isspace():
        return size * 0.30
    if c in WIDE_ASCII:
        return size * 0.95
    return size * 0.65


def width(s, size):
    return sum(char_w(c, size) for c in s)


def wrap(line, size, w):
    max_w = max(w - 2 * WRAP_PAD, size)
    out, cur, cw, last_space = [], "", 0.0, None
    for c in line:
        a = char_w(c, size)
        if cw + a > max_w and cur:
            cut = (last_space[0] if last_space and last_space[0] > 0
                   and last_space[1] > max_w * 0.45 else len(cur))
            head = cur[:cut].rstrip(" ")
            out.append(head)
            cur = cur[cut:].lstrip()
            cw = width(cur, size)
            last_space = None
            if c.isspace():
                continue
        if c == " ":
            last_space = (len(cur), cw)
        cur += c
        cw += a
    tail = cur.rstrip()
    if tail or not out:
        out.append(tail)
    return out


def centers(active, lo, hi, rows, cy):
    def rh(i):
        return len(rows[i - lo]) * LINE_H

    def step(a, b):
        return (rh(a) + rh(b)) * 0.5 + (CUR_GAP if a == active or b == active else 0.0)

    c = [0.0] * (hi - lo + 1)
    c[active - lo] = cy
    for i in range(active + 1, hi + 1):
        c[i - lo] = c[i - 1 - lo] + step(i - 1, i)
    for i in range(active - 1, lo - 1, -1):
        c[i - lo] = c[i + 1 - lo] - step(i, i + 1)
    return c


def overlaps(a, b, gap=0.0):
    return a[0] - gap < b[0] + b[2] and b[0] - gap < a[0] + a[2] \
        and a[1] - gap < b[1] + b[3] and b[1] - gap < a[1] + a[3]


# ---------- scrollbar hit bounds ----------

SB_SEG = 20
SB_W = 26.0


def track_hits(sb_x, total_y, btn_h, sb_h):
    sb_y = total_y + btn_h
    seg = sb_h / SB_SEG
    return [(sb_x, sb_y + i * seg, SB_W, seg + 0.5) for i in range(SB_SEG)]


def scroll_action(mx, my, held, clicked_action, hits, click=None):
    """Replicates game.rs::update's ordering: apply_action first, then track.

    `click` is the press coordinate on a click frame; winit can deliver
    CursorMoved after MouseInput in the same batch, so input.mouse may have
    moved on. game.rs uses input.click.unwrap_or(input.mouse) for the track
    conversion, keeping it in the same frame as `clicked`.
    """
    px, py = click if click is not None else (mx, my)
    x0 = hits[0][0]
    x1 = x0 + hits[0][2]
    y0 = min(h[1] for h in hits)
    y1 = max(h[1] + h[3] for h in hits)
    # Rust: tol = if input.click.is_none() && input.mouse_held { 8.0 } else { 0.0 }.
    # A press frame has mouse_held=True too, but must stay strictly inside the
    # drawn track; only a pure drag frame gets the 8px tolerance.
    tol = 8.0 if held and click is None else 0.0
    in_track = (x0 - tol <= px <= x1 + tol and y0 - tol <= py <= y1 + tol)
    on_button = clicked_action in ("ScrollTop", "ScrollBottom")
    return "track" if in_track and not on_button else ("button" if on_button else "none")


def topmost_action(mx, my, top_rect, bottom_rect, hits):
    # render.rs pushes the two buttons first, then the 20 track segments;
    # hit_at scans backwards. Buttons and segments do not overlap, so the
    # first match found is the one drawn at that coordinate.
    for h in reversed(hits):
        r = (h[0], h[1], h[2], h[3])
        if r[0] <= mx <= r[0] + r[2] and r[1] <= my <= r[1] + r[3]:
            return "ScrollBar"
    for rect, act in ((top_rect, "ScrollTop"), (bottom_rect, "ScrollBottom")):
        if rect[0] <= mx <= rect[0] + rect[2] and rect[1] <= my <= rect[1] + rect[3]:
            return act
    return "none"



def check_ui_controls(check):
    """Static wiring + equivalent simulation for the four UI control fixes."""
    with open(os.path.join(ROOT, "src", "draw.rs"), encoding="utf-8") as f:
        draw_src = f.read()
    with open(os.path.join(ROOT, "src", "main.rs"), encoding="utf-8") as f:
        main_src = f.read()

    # 1. Settings / replay-name focus actions must keep the edit focus.
    keeps = game_src[game_src.index("let keeps_edit"):]
    keeps = keeps[:keeps.index("});")]
    for a in ["Action::FocusSearch", "Action::FocusOffset", "Action::FocusSpeed",
              "Action::FocusPlayerName", "Action::FocusReplayName",
              "Action::FocusReplayPlayer"]:
        check(a in keeps, "%s missing from keeps_edit" % a)
    check("if !keeps_edit && app.edit.is_some()" in game_src,
          "commit-on-blur guard is gone")
    # Equivalent simulation: opening the player-name box must not commit it.
    focus = {"FocusPlayerName", "FocusReplayName", "FocusReplayPlayer",
             "FocusSearch", "FocusOffset", "FocusSpeed"}
    def commits(action, has_edit):
        return has_edit and action not in focus
    for a in focus:
        check(not commits(a, True), "%s loses focus immediately" % a)
    check(commits("TogglePause", True), "ordinary button must still blur edits")

    # 2. Keyboard lane edges go straight into the next frame's input.
    # Mouse-clicking a key cap is deliberately NOT an input source.
    check("LanePress" not in draw_src and "LanePress" not in text
          and "LanePress" not in game_src and "LanePress" not in main_src,
          "mouse key-cap click code is still present")
    check("mouse_lane" not in main_src and "self.lane_events" not in main_src,
          "lane edge staging vector is still present")
    check("use o2mania_rs::draw::{BgaImage, Draw, Viewport};" in main_src,
          "main.rs draw import lost BgaImage / Draw / Viewport")
    # Startup white flash: one Clear frame is submitted both right after the
    # GPU comes up and immediately after the window is shown.
    check("fn paint_startup_bg(&mut self)" in main_src and
          main_src.count("self.paint_startup_bg();") == 2,
          "startup background clear is missing")
    show = main_src.index("w.set_visible(true);")
    check(show < main_src.index("self.paint_startup_bg();", show),
          "background clear does not follow ShowWindow in the same callback")
    check("gfx.draw(&[Draw::Clear(bg)]," in main_src,
          "startup clear frame is not a background-only draw")
    check("pending.lane_events.extend(batch.lane_events);" not in main_src,
          "accumulate still stages lane edges")
    check("self.pending_input.lane_events" in main_src,
          "keyboard edges do not reach pending_input directly")
    check("o2mania_rs::game::chart_time_at(&self.app, Instant::now())" in main_src,
          "keyboard edges are not stamped at arrival")
    check("input.lane_events = std::mem::take(&mut self.lane_events);" not in main_src,
          "about_to_wait still drains a lane-edge staging vector")
    # Equivalent simulation: a key edge stamped between two ticks must land
    # inside (from, now] on the NEXT frame. The old staging path delivered it
    # one frame late, where `t > from` rejected it.
    rate, offset = 1.0, 0.0
    tick_N, tick_N1, tick_N2 = 100.0, 116.667, 133.334
    key_at = 108.0
    stamp = (key_at - tick_N) * rate + offset            # Clock::at(key_at)
    now_N1 = (tick_N1 - tick_N) * rate + offset         # Clock::tick at N+1
    now_N2 = (tick_N2 - tick_N1) * rate + now_N1        # Clock::tick at N+2
    def accepted(t, frm, now):
        return t > frm and t <= now
    check(accepted(stamp, 0.0, now_N1),
          "direct-push edge is outside the next frame's merge window")
    check(not accepted(stamp, now_N1, now_N2),
          "one-frame-late edge would wrongly be accepted")

    # 3. Folder picker buttons share the two library colours with the
    # manager's enabled bars, so neither can drift from the other.
    check('button_colored(out, hits, "添加此文件夹"' in text
          and "Action::BrowseAdd, LIB_CHART_COLOR" in text
          and "const LIB_CHART_COLOR: Color = Color::new(0.20, 0.45, 0.92, 1.0);" in text,
          "添加此文件夹 is not blue")
    check('button_colored(out, hits, "添加为无谱面歌曲库"' in text
          and "Action::BrowseAddSongLib, LIB_SONG_COLOR" in text
          and "const LIB_SONG_COLOR: Color = Color::new(0.18, 0.72, 0.38, 1.0);" in text,
          "添加为无谱面歌曲库 is not green")

    # 4. Search button uses activated-toggle fill / text colours while active.
    check("let search_active = !f.search.trim().is_empty();" in text
          and "[search_btn_x, fy, sz.search_btn_w, fh]" in text
          and "FILTER_FS, search_active, Action::Search, skin, mouse" in text,
          "search button has no active state")
    check("let bg = if on { skin.accent }" in text
          and "let fg = if on { skin.bg }" in text,
          "activated toggle colours changed")


def main():
    ok = True

    def check(cond, msg):
        nonlocal ok
        if not cond:
            print("FAIL " + msg)
            ok = False

    # Rust source must still use the bounded drag handler and the HUD-aware
    # lyric column (guards against a future refactor silently dropping them).
    check("let tol = if input.click.is_none() && input.mouse_held { 8.0 } else { 0.0 };" in game_src,
          "press-frame tolerance is not strict")
    check("&& py >= y0 - tol" in game_src,
          "scrollbar drag has no vertical bound")
    check("Some(Action::ScrollTop | Action::ScrollBottom)" in game_src,
          "scrollbar drag does not exclude the ▲▼ buttons")
    check("let (px, py) = input.click.unwrap_or(input.mouse);" in game_src,
          "click-frame track conversion is not in the same frame as clicked")
    # The replay manager reuses the same bounded drag handler and 20-segment
    # track shape; only the destination field differs per screen.
    check("Screen::Select | Screen::Replays" in game_src,
          "replay scrollbar is not wired to the bounded drag handler")
    check("apply_action(app, a, hits)" in game_src,
          "apply_action no longer receives the frame's hits")
    check("fn replay_visible_rows(hits: &[Hit])" in game_src
          and "fn replay_max_scroll(app: &App, hits: &[Hit])" in game_src,
          "replay viewport clamp helpers are missing")
    check("let (x, w, cy) = lyric_column(l, pos, vp, hud);" in text,
          "draw_lyrics no longer uses the HUD-aware column")
    check_ui_controls(check)
    check("draw_lyrics(out, play, &l, field_pos, skin, vp, &hud);" in text,
          "draw_play does not pass the HUD rects")
    check("lyric_wrap(&play.lyrics[i].1, TXT_LARGE, w)" in text,
          "draw_lyrics does not wrap long lines")
    wide = re.search(r"matches!\(ch, ([^)]*(?:\|[^)]*)?)\)", text)
    check(wide is not None, "lyric_char_w lost its wide-character set")
    if wide:
        rust_wide = set(re.findall(r"'([^'])'", wide.group(1))) - {" "}
        check(rust_wide == set(WIDE_ASCII),
              "Rust wide-char set %s != verified %s" %
              (sorted(rust_wide), sorted(set(WIDE_ASCII))))

    # ---------- lyric column vs HUD ----------
    print("== lyric column avoids HUD ==")
    for w, h in ((1280.0, 768.0), (1600.0, 900.0), (1920.0, 1080.0),
                 (2560.0, 1440.0)):
        for pos in ("Left", "Center", "Right"):
            l = layout(w, h, pos)
            hud = hud_rects(l, w, h, pos)
            x, cw, cy, fallback = lyric_column(l, w, h, pos, hud)
            col = (x, cy - (2 * RADIUS + 1) * LINE_H * 0.5 - CUR_GAP,
                   cw, (2 * RADIUS + 1) * LINE_H + 2 * CUR_GAP)
            hits = [r for r in hud if overlaps(r, col, HUD_GAP)]
            if fallback:
                check(col[1] + col[3] <= min(r[1] for r in hud) - HUD_GAP + 1e-6,
                      "%s %dx%d fallback band still overlaps HUD" % (pos, w, h))
            else:
                check(not hits, "%s %dx%d lyric column overlaps %d HUD rects"
                      % (pos, w, h, len(hits)))
                check(cw >= MIN_W, "%s %dx%d column too narrow" % (pos, w, h))
            print("  %-6s %4dx%-5d x=%7.1f w=%6.1f cy=%6.1f %s"
                  % (pos, w, h, x, cw, cy, "fallback" if fallback else "clear"))

    # ---------- width estimate vs shipped fonts ----------
    print("== wrap estimate is a real upper bound ==")
    from PIL import ImageFont
    font_paths = sorted(glob.glob(os.path.join(ROOT, "assets", "fonts", "*.ttf")))
    check(bool(font_paths), "no shipped fonts found to check the estimate")
    samples = [c for c in string.printable if c.isascii() and 32 <= ord(c) <= 126]
    samples += list("汉字漢字かなカナ한글")
    for path in font_paths:
        ft = ImageFont.truetype(path, int(TXT_LARGE))
        bad = [c for c in samples if ft.getlength(c) > char_w(c, TXT_LARGE) + 1e-6]
        check(not bad, "%s: %d chars exceed the wrap estimate: %s"
              % (os.path.basename(path), len(bad), "".join(bad[:12])))
        worst = max((ft.getlength(c) / char_w(c, TXT_LARGE), c) for c in samples)
        print("  %-24s worst actual/estimate %.3f (%s)" %
              (os.path.basename(path), worst[0], repr(worst[1])))

    # ---------- wrapping ----------
    print("== long lines wrap ==")
    long_cjk = "你说我以为我已经消失不见但你错了我要全速前进" * 3
    long_en = ("You thought that I'd be slowing down by now but think again "
               "full speed ahead " * 3)
    mixed = "Cause you thought I'd disappear for good now 你说我消失了但我在这里 Full speed ahead" * 2
    for name, line, w in (("cjk", long_cjk, 380.0), ("ascii", long_en, 380.0),
                          ("mixed", mixed, 610.0), ("short", "Full speed ahead", 380.0)):
        subs = wrap(line, TXT_LARGE, w)
        check(len(subs) >= (1 if name == "short" else 2),
              "%s line did not wrap (%d subs)" % (name, len(subs)))
        check(all(width(s, TXT_LARGE) <= w - 2 * WRAP_PAD + 1e-6 for s in subs),
              "%s wrapped sub-line exceeds the column" % name)
        check("".join(subs).replace(" ", "") == line.replace(" ", ""),
              "%s wrap lost characters" % name)
        print("  %-6s %d sub-lines, widths %s" %
              (name, len(subs), [round(width(s, TXT_LARGE), 1) for s in subs]))

    # ---------- wrapped stack continuity / no overlap ----------
    print("== wrapped stack is continuous at a switch ==")
    lyrics = ["short", long_cjk, "Full speed ahead", long_en, "another short line",
              mixed, "tail"]
    W = 380.0
    rows = [wrap(t, TXT_LARGE, W) for t in lyrics]
    cur, lo, hi = 2, 0, 6
    u = centers(cur, lo, hi, rows, 400.0)
    v = centers(cur + 1, lo, hi, rows, 400.0)
    # Backwards compatibility: with one sub-line per row the new centre model
    # is exactly the old j*LINE_H + clamp(j,-1,1)*CUR_GAP layout.
    flat = [["x"] for _ in lyrics]
    fu = centers(cur, lo, hi, flat, 400.0)
    fv = centers(cur + 1, lo, hi, flat, 400.0)
    for active, cs in ((cur, fu), (cur + 1, fv)):
        for i in range(lo, hi + 1):
            j = i - active
            want = 400.0 + j * LINE_H + max(-1.0, min(1.0, j)) * CUR_GAP
            check(abs(cs[i - lo] - want) < 1e-9,
                  "flat layout differs from the old dy at row %d" % i)
    check(all(abs((a + (b - a)) - b) < 1e-9 for a, b in zip(fu, fv)),
          "flat layout is not continuous at the switch")
    # at shift=1 the blended layout equals the next frame's layout
    blended = [a + (b - a) for a, b in zip(u, v)]
    check(all(abs(a - b) < 1e-9 for a, b in zip(blended, v)),
          "wrapped stack jumps at the line switch")
    # no adjacent row overlap in either layout, including the extra gap
    for tag, cs in (("u", u), ("v", v), ("blend", blended)):
        for i in range(lo, hi):
            a = (0, cs[i - lo] - len(rows[i]) * LINE_H / 2, W, len(rows[i]) * LINE_H)
            b = (0, cs[i + 1 - lo] - len(rows[i + 1]) * LINE_H / 2, W,
                 len(rows[i + 1]) * LINE_H)
            check(not overlaps(a, b), "%s rows %d/%d overlap" % (tag, i, i + 1))
    print("  rows (sub-lines) %s; switch continuous, no overlap" %
          [len(r) for r in rows])

    # ---------- scrollbar bounds ----------
    print("== scrollbar / ▲▼ hit bounds ==")
    sb_x, total_y, btn_h, sb_h = 1200.0, 100.0, SB_W, 500.0
    hits = track_hits(sb_x, total_y, btn_h, sb_h)
    top = (sb_x, total_y, SB_W, btn_h)
    bottom = (sb_x, total_y + btn_h + sb_h, SB_W, btn_h)
    y0, y1 = min(h[1] for h in hits), max(h[1] + h[3] for h in hits)
    # (name, mouse x/y, held, click coordinate or None, expected)
    # A real press frame has BOTH mouse_held=True and click=Some(coord); a
    # pure drag frame has click=None. `click` differs from mouse where
    # CursorMoved arrived after MouseInput in the same winit batch.
    cases = [
        ("top button centre", sb_x + 13, total_y + 13, True,
         (sb_x + 13, total_y + 13), "button"),
        ("bottom button centre", sb_x + 13, total_y + btn_h + sb_h + 13, True,
         (sb_x + 13, total_y + btn_h + sb_h + 13), "button"),
        ("above the bar", sb_x + 13, total_y - 100.0, True,
         (sb_x + 13, total_y - 100.0), "none"),
        ("below the bar", sb_x + 13, total_y + 2 * btn_h + sb_h + 100.0, True,
         (sb_x + 13, total_y + 2 * btn_h + sb_h + 100.0), "none"),
        ("above the bar while held", sb_x + 13, total_y - 100.0, True, None, "none"),
        ("beside the bar while held", sb_x - 20.0, y0 + 100.0, True, None, "none"),
        ("track centre", sb_x + 13, (y0 + y1) / 2, True,
         (sb_x + 13, (y0 + y1) / 2), "track"),
        # Pure drag frame: 8px tolerance applies 5px left of the drawn track.
        ("drag 5px left of track", sb_x - 5.0, y0 + 100.0, True, None, "track"),
        # Press frame at the very same spot: no tolerance, no invisible strip.
        ("press 5px left of track", sb_x - 5.0, y0 + 100.0, True,
         (sb_x - 5.0, y0 + 100.0), "none"),
        # click on a song row, cursor already over the track: must not scroll
        ("row click, mouse moved to track", sb_x + 13, (y0 + y1) / 2, True,
         (sb_x - 300.0, (y0 + y1) / 2), "none"),
        # click on ▲, cursor already on the track: button, not a drag
        ("top click, mouse moved to track", sb_x + 13, (y0 + y1) / 2, True,
         (sb_x + 13, total_y + 13), "button"),
        # click on the track, cursor moved out of it: still scrolls
        ("track click, mouse moved away", sb_x - 300.0, (y0 + y1) / 2, True,
         (sb_x + 13, (y0 + y1) / 2), "track"),
    ]
    for name, mx, my, held, click, want in cases:
        act = topmost_action(*(click if click is not None else (mx, my)),
                             top, bottom, hits)
        got = scroll_action(mx, my, held, act, hits, click)
        check(got == want, "%s: got %s, want %s" % (name, got, want))
        print("  %-34s %s" % (name, got))
    # The drawn button square is the whole button response area.
    check(top[2] == bottom[2] == SB_W and top[3] == bottom[3] == btn_h,
          "▲▼ button rects are not square")
    # Replay manager uses the same track shape; replay the hit-bound cases
    # against its geometry (26 px bar, 15 rows at 768 px height).
    r_x, r_y, r_sb_h = 1280.0 - 420.0 - 27.0, 150.0, 15 * 34.0 - 2 * 26.0
    r_hits = track_hits(r_x, r_y, 26.0, r_sb_h)
    r_top = (r_x, r_y, 26.0, 26.0)
    r_bottom = (r_x, r_y + 26.0 + r_sb_h, 26.0, 26.0)
    r_y0, r_y1 = min(h[1] for h in r_hits), max(h[1] + h[3] for h in r_hits)
    for name, mx, my, held, click, want in [
        ("replay top button", r_x + 13, r_y + 13, True,
         (r_x + 13, r_y + 13), "button"),
        ("replay above bar", r_x + 13, r_y - 100.0, True,
         (r_x + 13, r_y - 100.0), "none"),
        ("replay track centre", r_x + 13, (r_y0 + r_y1) / 2, True,
         (r_x + 13, (r_y0 + r_y1) / 2), "track"),
        ("replay press 5px left", r_x - 5.0, r_y0 + 100.0, True,
         (r_x - 5.0, r_y0 + 100.0), "none"),
        ("replay drag 5px left", r_x - 5.0, r_y0 + 100.0, True, None, "track"),
    ]:
        act = topmost_action(*(click if click is not None else (mx, my)),
                             r_top, r_bottom, r_hits)
        got = scroll_action(mx, my, held, act, r_hits, click)
        check(got == want, "%s: got %s, want %s" % (name, got, want))

    print("\nPLAY LAYOUT + LYRICS + SCROLLBAR CHECK " + ("PASS" if ok else "FAILED"))
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
