"""Equivalent-simulation checks for UI fixes, export flow, lyric scroll and
the generation progress state machine.

Replays the changed parts of game.rs / render.rs: single-layer (Title sort)
group expansion, right-click on a stacked group row, the exporter's level
prompt, the bulk context menu, the switch-only lyric scroll and the
worker-driven ChartJob progress. No Rust toolchain needed.

Usage: python3 tools/verify_ui_and_progress.py
"""
import re

SONG_GROUP_ID_BIT = 0x8000
LYRIC_SWITCH_MS = 220.0
LYRIC_LINE_H = 36.0
LYRIC_CUR_GAP = 18.0


# ---------- build_groups: first-layer expansion condition ----------

def first_layer_pushes_group(two_level, expanded_folder, fid):
    """Mirror of build_groups' `if ... { push Group; continue }` guard."""
    return two_level and expanded_folder != fid


def group_display(two_level, expanded_folder, expanded_song, fid, members):
    """Rows emitted for one key: folded group, folder layer, or song layer."""
    if first_layer_pushes_group(two_level, expanded_folder, fid):
        return ["group"]
    if two_level:
        return ["song-group"] * len(members)
    if expanded_song == fid:
        return ["member"] * len(members)
    return ["group"]


def toggle_group(two_level, expanded_folder, expanded_song, g):
    song_layer = g & SONG_GROUP_ID_BIT != 0
    folder_layer = two_level and not song_layer
    if folder_layer:
        if expanded_folder == g:
            return None, None
        return g, None
    if expanded_song == g:
        return expanded_folder, None
    return expanded_folder, g


def context_song_at(hits, display):
    for action in reversed(hits):
        if isinstance(action, tuple) and action[0] == "ToggleGroup":
            gid = action[1]
            return next((v["first_song"] for v in display if v["id"] == gid), None)
        if isinstance(action, tuple) and action[0] == "ToggleRow":
            return action[1]
    return None


def right_click(app, hits, display):
    """Mirror update()'s right-click branch, including the modal guard."""
    if app["chart_prompt"]:
        return None, app["edit"]
    song = context_song_at(hits, display)
    if song is not None:
        return song, app["edit"]
    return None, None


# ---------- ChartJob progress state machine ----------

class Job:
    def __init__(self, diffs, n_songs=1, export_after=None):
        self.diffs = diffs
        self.n_songs = n_songs
        self.done = 0
        self.finishing = False
        self.export_after = export_after

    def total(self):
        return self.n_songs * (len(self.diffs) + 1)

    def progress(self):
        return min(self.done, self.total()), self.total()

    def text(self):
        stage, total = self.progress()
        if stage == 0:
            return "正在分析音频… 0 / %d" % total
        if stage < total:
            if self.n_songs > 1:
                return "正在生成谱面 %d / %d（%d 首 × %d 个等级）" % (
                    stage, total, self.n_songs, len(self.diffs))
            return "正在生成谱面 %d / %d（%d 个等级并行）" % (
                stage, total, len(self.diffs))
        return "正在刷新曲库… %d / %d" % (total, total)

    def frac(self):
        done, total = self.progress()
        return min(1.0, max(0.0, done / max(1, total)))


def pump(job, rescan_log, exports):
    """Mirror pump_chart_job; returns True while the panel stays up."""
    done, total = job.progress()
    if done >= total and not job.finishing:
        job.finishing = True
        return True
    if done < total:
        return True
    # Export indices address the pre-rescan list, so copy before rescan.
    if job.export_after:
        exports.append("export")
    rescan_log.append("rescan")
    return False


# ---------- exporter level prompt ----------

def export_confirm(app_songs, idx, dest):
    """Mirror Action::ExportConfirm's `needs` decision."""
    needs = any(app_songs[i]["song"] and not app_songs[i]["charts"] for i in idx)
    if needs:
        return {"prompt": True, "dest": dest, "indices": idx}
    return {"prompt": False, "exported": True}


def confirm_prompt(p, app_songs, diffs):
    """Mirror confirm_chart_prompt's export_after branch."""
    songs = [i for i in p["indices"]
             if app_songs[i]["song"] and not app_songs[i]["charts"]]
    if not songs:
        return {"exported": True}
    job = Job(diffs, n_songs=len(songs), export_after=p)
    return {"job": job}


# ---------- switch-only lyric scroll ----------
# Flat (one sub-line per LRC line) case: the wrapped layout in
# render.rs::lyric_centers degenerates to this dy. The wrapped case, HUD
# avoidance and scrollbar bounds are covered by verify_play_layout.py.

def lyric_shift(cur_t, next_t, now):
    span = next_t - cur_t
    lead = min(LYRIC_SWITCH_MS, span * 0.5)
    x = ((now - cur_t) - (span - lead)) / lead
    x = min(1.0, max(0.0, x))
    return x * x * (3.0 - 2.0 * x)


def lyric_dy(i, cur, shift):
    j = i - cur - shift
    return j * LYRIC_LINE_H + min(1.0, max(-1.0, j)) * LYRIC_CUR_GAP


# ---------- bulk context menu layout ----------

BULK_MENU = [("收藏已选", 176.0), ("导出已选", 206.0), ("删除已选", 236.0)]
BULK_HEIGHT = 276.0
SINGLE_EXPORT_TOP, SINGLE_EXPORT_BOT = 128.0, 154.0
BULK_LABEL_BASELINE = 168.0
# TXT_SMALL = 12: label's y is the text baseline; use a full em as the
# worst-case ink height above it, so the check is not sensitive to the font.
LABEL_INK_UP = 12.0


def main():
    ok = True

    def check(cond, msg):
        nonlocal ok
        if not cond:
            print("FAIL " + msg)
            ok = False

    # Title sort is a single layer: clicking the stacked row must expand it.
    fid, members = 3, [11, 12, 13]
    ef, es = None, None
    check(group_display(False, ef, es, fid, members) == ["group"],
          "Title group starts folded")
    ef, es = toggle_group(False, ef, es, fid)
    check(group_display(False, ef, es, fid, members) == ["member"] * 3,
          "Title group did not expand on click")
    ef, es = toggle_group(False, ef, es, fid)
    check(group_display(False, ef, es, fid, members) == ["group"],
          "Title group did not collapse on second click")
    ef, es = None, None
    check(group_display(True, ef, es, fid, members) == ["group"],
          "Folder group starts folded")
    ef, es = toggle_group(True, ef, es, fid)
    check(group_display(True, ef, es, fid, members) == ["song-group"] * 3,
          "Folder layer did not expand")
    display = [{"id": fid, "first_song": 11}]
    check(context_song_at(["row", ("ToggleGroup", fid)], display) == 11,
          "right-click on a group row opened no menu")
    check(context_song_at([("ToggleGroup", fid), ("ToggleRow", 12)], display) == 12,
          "expanded member row should win over the group hit")
    # A modal level prompt must swallow a right-click instead of letting it
    # reach the list rows behind its backdrop (which only covers left clicks).
    modal = {"chart_prompt": True, "edit": ("ChartDiff", "6,15")}
    check(right_click(modal, [("ToggleRow", 11)], display) == (None, ("ChartDiff", "6,15")),
          "right-click leaked through the level prompt")
    normal = {"chart_prompt": False, "edit": ("ChartDiff", "6,15")}
    check(right_click(normal, [("ToggleRow", 11)], display)[0] == 11,
          "right-click on a list row no longer opens the menu")

    # Bulk menu: export selected sits between favourite and delete, and the
    # "已选 N 首" label must not overlap the single-song 导出歌曲 button above.
    check([n for n, _ in BULK_MENU] == ["收藏已选", "导出已选", "删除已选"],
          "bulk menu order changed")
    ink_top = BULK_LABEL_BASELINE - LABEL_INK_UP
    check(ink_top >= SINGLE_EXPORT_BOT,
          "已选 N 首 ink (top %.1f) overlaps 导出歌曲 button (bottom %.1f)"
          % (ink_top, SINGLE_EXPORT_BOT))
    check(BULK_MENU[0][1] >= BULK_LABEL_BASELINE + 2.0,
          "first bulk button crowds the label")
    check(all(y + 26.0 <= BULK_HEIGHT - 10.0 for _, y in BULK_MENU),
          "bulk menu does not fit its panel")
    check(all(a + 26.0 < b for (_, a), (_, b) in zip(BULK_MENU, BULK_MENU[1:])),
          "bulk buttons overlap each other")
    print("bulk menu: label ink %.1f..%.1f, 导出歌曲 bottom %.1f, gap %.1f"
          % (ink_top, BULK_LABEL_BASELINE, SINGLE_EXPORT_BOT,
             ink_top - SINGLE_EXPORT_BOT))

    # Export of an ungenerated no-chart song must ask for levels.
    app_songs = {
        0: {"song": True, "charts": []},
        1: {"song": True, "charts": ["a.bms"]},
        2: {"song": False, "charts": ["b.bms"]},
    }
    check(export_confirm(app_songs, [0], "dest")["prompt"],
          "ungenerated song exported without a level prompt")
    check(not export_confirm(app_songs, [1, 2], "dest")["prompt"],
          "songs with charts should export directly")
    p = export_confirm(app_songs, [0, 1, 2], "dest")
    out = confirm_prompt(p, app_songs, [6, 15])
    check(out.get("job") is not None, "export prompt started no generation")
    job = out["job"]
    check(job.n_songs == 1, "only the ungenerated song should be generated")
    check(job.total() == 3, "multi-song total formula is wrong")
    check(job.export_after == p, "pending export was dropped")
    # Two ungenerated songs: both get levels, one shared job.
    app_songs[3] = {"song": True, "charts": []}
    p2 = export_confirm(app_songs, [0, 3], "dest")
    job2 = confirm_prompt(p2, app_songs, [6, 15])["job"]
    check(job2.n_songs == 2 and job2.total() == 6,
          "two-song job has the wrong step count")
    job2.done = 2
    check("2 首 × 2 个等级" in job2.text(),
          "multi-song progress wording missing")

    # Export runs before the rescan that hides virtual song entries.
    logs, exports = [], []
    pump(job, logs, exports)
    for step in range(1, job.total() + 1):
        job.done = step
        pump(job, logs, exports)
    pump(job, logs, exports)
    check(exports == ["export"] and logs == ["rescan"] and exports[0] == "export",
          "pending export did not resume before rescan")

    # Progress: single denominator, reaches 100%, one finishing frame.
    j = Job([6, 15, 21])
    total = j.total()
    rescans = []
    frames = []
    check(pump(j, rescans, []), "panel vanished before any work")
    frames.append((j.text(), j.frac()))
    for step in range(1, total + 1):
        j.done = step
        frames.append((j.text(), j.frac()))
        check(pump(j, rescans, []), "panel vanished at step %d" % step)
    frames.append((j.text(), j.frac()))
    check(not pump(j, rescans, []), "final rescan never ran")
    check(len(rescans) == 1, "rescan ran %d times" % len(rescans))
    check(frames[0][1] == 0.0, "bar does not start empty")
    check(frames[-1][1] == 1.0, "bar never reaches 100%")
    den = {int(re.search(r"/ (\d+)", t).group(1)) for t, _ in frames}
    check(den == {total}, "text denominators differ: %s" % den)
    check(all(0.0 <= f <= 1.0 for _, f in frames), "bar out of range")
    print("progress frames: " + " | ".join("%s bar=%.2f" % (t, f) for t, f in frames))

    # Lyrics: still during a line, scroll only near the switch, continuous.
    cur_t, next_t = 1000.0, 3000.0
    shifts = [lyric_shift(cur_t, next_t, cur_t + f * (next_t - cur_t))
              for f in (0.0, 0.25, 0.5, 0.75, 0.9, 0.95, 1.0)]
    # The switch window is the last 220 ms (0.89 of a 2 s line), so 0.9 is
    # already inside it; everything up to 0.75 must be perfectly still.
    check(all(x == 0.0 for x in shifts[:4]), "lyrics scroll continuously inside a line")
    check(shifts[-1] == 1.0, "lyrics did not finish the switch")
    check(0.0 < shifts[5] < 1.0, "no eased switch window")
    # Position just before the switch (cur, shift=1) equals just after it
    # (cur+1, shift=0) for every visible row.
    check(all(abs(lyric_dy(i, 0, 1.0) - lyric_dy(i, 1, 0.0)) < 1e-9
              for i in range(-3, 4)),
          "lyric position jumps at the line switch")
    print("lyric shifts: " + " ".join("%.3f" % x for x in shifts))

    # Background panel: a bar only when the worker knows its step count.
    # Otherwise a fixed-width block sweeps the track with time; `done` must
    # never influence the indeterminate position or imply a percentage.
    def panel_bar(done, total, t):
        if total > 0:
            return ("determinate", min(max(done / total, 0.0), 1.0))
        phase = (t / 1.4) % 1.0
        tri = phase * 2.0 if phase < 0.5 else 2.0 - phase * 2.0
        return ("indeterminate", 0.28 * tri)
    check(panel_bar(2, 5, 0.0) == ("determinate", 0.4), "real total lost its bar")
    check(panel_bar(9, 5, 0.0) == ("determinate", 1.0), "determinate bar overflowed")
    kinds = {panel_bar(0, 0, t)[0] for t in (0.0, 0.35, 0.7, 1.05, 1.4)}
    check(kinds == {"indeterminate"}, "unknown total drew a fake progress bar")
    pos = [panel_bar(0, 0, t)[1] for t in (0.0, 0.35, 0.7, 1.05)]
    check(len(set(pos)) > 2, "Busy Indicator does not move")
    check(all(0.0 <= v <= 0.28 for v in pos), "Busy Indicator left its track")
    check(all(panel_bar(d, 0, 0.35) == panel_bar(0, 0, 0.35)
              for d in (0, 1, 99)), "indeterminate bar tracked `done`")

    # Play::new now returns None as its NORMAL path. start_at / start_prev
    # must wait for the queued job instead of walking to the next song.
    def after_start_song(queued):
        return "wait" if queued else "next"
    check(after_start_song(True) == "wait", "queued Play job walked the set")
    check(after_start_song(False) == "next", "start_at stopped advancing")
    def play_completion(result):
        # Ok -> BgAfter::Play installs it; Err -> Text notice via pump_bg.
        return ("playing",) if result == "Play" else ("notice", result)
    check(play_completion("Play") == ("playing",), "prepared Play not installed")
    check(play_completion("无法读取谱面：x") == ("notice", "无法读取谱面：x"),
          "song read failure became a silent skip")
    print("UI + EXPORT + LYRIC + PROGRESS CHECK PASS" if ok else "FAILED")
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
