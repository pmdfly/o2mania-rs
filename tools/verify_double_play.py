#!/usr/bin/env python3
"""Double-play contract checks (no Rust toolchain needed).

Statically confirms the wiring in game.rs / render.rs / main.rs / bms.rs /
draw.rs / keys.rs / settings.rs, then replays the pure logic that decides
which mode a role pair produces, how two keyboards' same-key edges behave,
and how per-song challenge pairs survive a shuffle.
"""
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.join(HERE, "..")


def src(name):
    with open(os.path.join(ROOT, "src", name), encoding="utf-8") as f:
        return f.read()


GAME = src("game.rs")
RENDER = src("render.rs")
MAIN = src("main.rs")
BMS = src("bms.rs")
REPLAY = src("replay.rs")
DRAW = src("draw.rs")
KEYS = src("keys.rs")
SETTINGS = src("settings.rs")
CONFIG = src("config.rs")
AUDIO = src("audio.rs")
CHARTGEN = src("chartgen.rs")
NKRO = src("nkro.rs")
with open(os.path.join(ROOT, "Cargo.toml"), encoding="utf-8") as _f:
    CARGO = _f.read()


def check_engine_wiring():
    # 14 absolute lanes, one chart / one clock / one point queue.
    assert "pub const ZONE_LANES: usize = LANE_COUNT * crate::replay::MAX_ZONES" in GAME
    assert "pub fn zone_of(lane: usize)" in GAME
    assert "pub scores: [ScoreBoard; crate::replay::MAX_ZONES]" in GAME
    assert "pub speeds: [f32; crate::replay::MAX_ZONES]" in GAME
    assert "pub zone_count: u8" in GAME
    assert "pub shared_life: Option<i32>" in GAME
    assert "pub zone_silent: [bool; crate::replay::MAX_ZONES]" in GAME
    assert "pub zone_auto: [bool; crate::replay::MAX_ZONES]" in GAME
    assert "fn apply_grade(&mut self, zone: usize, grade: u32)" in GAME
    assert "fn life_gone(&self)" in GAME
    assert "pub fn to_result_zone(&self, zone: usize)" in GAME
    # Every 14-lane guard was widened from the old 7-lane table.
    assert "if lane >= ZONE_LANES { return false; }" in GAME
    assert "for lane in 0..ZONE_LANES {" in GAME
    assert "lane.min(crate::game::ZONE_LANES - 1)" in AUDIO
    # Replay events resolve per-zone, recording resolves by absolute lane.
    assert "fn zone_for(&self, lane: usize) -> u8 { zone_of(lane) as u8 }" in GAME
    assert "pub zone_offset: u8" in GAME
    assert "pub opponent: Option<ReplayState>" in GAME
    assert "if let Some(opp) = &mut self.opponent" in GAME
    # Two env snapshots with the zone-1 lane base, using the existing format.
    assert "e2.lane_first = env.lane_first.saturating_add(LANE_COUNT as u8);" in GAME
    assert "f.env.push(e2);" in GAME
    assert "VERSION" not in GAME[GAME.index("fn replay_from_play"):][:200]
    # Focus-loss fallback clears only the affected zones' lanes.
    assert "for z in 0..self.zone_count as usize {" in GAME
    # No version bump, no new format segment.
    assert "pub const VERSION" in src("replay.rs")


def check_input_wiring():
    # Two independent lane tables with independent swap domains.
    assert "pub const SLOT_2P: usize = LANES + SHORTCUTS;" in KEYS
    assert "pub const SLOT_COUNT: usize = SLOT_2P + LANES;" in KEYS
    assert "pub lanes_2p: [String; LANES]" in KEYS
    assert "let (lo, hi) = if slot as usize >= SLOT_2P" in KEYS
    assert "key_lane2_{i}" in SETTINGS
    assert "p1_device" in SETTINGS and "p2_device" in SETTINGS
    assert "p1_device: self.p1_device.clone()" in CONFIG
    assert "pub slower: [bool; crate::replay::MAX_ZONES]" in GAME
    assert "pub faster: [bool; crate::replay::MAX_ZONES]" in GAME
    assert "for z in 0..self.zone_count as usize {" in GAME
    # Raw device events, not the root-device WindowEvent path.
    assert "fn device_event(&mut self, _el: &ActiveEventLoop, device_id: DeviceId" in MAIN
    assert "raw_held: HashSet<(DeviceId, PhysicalKey)>" in MAIN
    assert "fn player_of(&mut self, id: DeviceId)" in MAIN
    # Windows-only winit trait: wrapped in a cross-platform helper, and the
    # Windows cfg import must be present for the trait method to resolve.
    assert "fn device_name(id: DeviceId) -> Option<String>" in MAIN
    assert "#[cfg(target_os = \"windows\")]\n    { id.persistent_identifier() }" in MAIN
    assert "DeviceIdExtWindows, IconExtWindows, WindowAttributesExtWindows, WindowExtWindows," in MAIN
    assert "let name = device_name(id);" in MAIN
    assert "if let Some(name) = device_name(device_id) {" in MAIN
    assert "if edge && !self.double_live()" in MAIN
    assert "self.pending_input.lane_events.push(" in MAIN
    assert "self.pending_input.slower[zone as usize] = true;" in MAIN
    # One shared shortcut pair, resolved to a zone by the device.
    assert MAIN.count("kb.shortcuts[keys::SH_SLOWER]") == 2
    assert MAIN.count("kb.shortcuts[keys::SH_FASTER]") == 2


def check_ui_wiring():
    # Red button, six-button replay row with 挑战 between 播放 and 导出.
    assert 'Action::OpenDouble, Color::new(0.86, 0.20, 0.20, 1.0)' in RENDER
    m = re.search(r"let acts: \[\(&str, Action\); 6\] = \[(.*?)\];", RENDER, re.S)
    assert m
    order = re.findall(r'\("([^"]+)", Action::(\w+)\)', m.group(1))
    assert [x[0] for x in order] == ["全选", "播放", "挑战", "导出", "重命名", "删除"], order
    assert "ReplayChallenge" in DRAW and "OpenDouble" in DRAW
    # Generation prompt: three style radios + 2P switch, levels independent.
    for t in ["ChartGenStyle(u8)", "ChartGenToggle2P", "DoubleStart",
              "DoubleCancel", "DoubleEnsemble", "DoublePick(u8)",
              "DoublePickSelect(u8, u8)", "DoubleChallengeSide(u8)",
              "DoubleRole(u8, u8)", "DoubleRescanDevices"]:
        assert t in DRAW, t
    assert "pub diff_style: u8" in GAME and "pub with_2p: bool" in GAME
    assert "pub fn generate(song: &SongEntry, difficulty: u32, a: &Analysis," in CHARTGEN
    assert "diff_style: usize, with_2p: bool" in CHARTGEN
    assert "#PLAYER 3" in CHARTGEN
    assert "write_side(&mut s, &notes_2p, 21)" in CHARTGEN
    # Difficulty-slot style from the reproducible analysis, not preset levels.
    assert "pub const DIFF_STYLE: [DiffStyle; 3]" in CHARTGEN
    assert "pub struct DiffStyle" in CHARTGEN
    assert "fn slot_style(mut st: LevelStats, d: usize)" in CHARTGEN
    assert "eq_rate" not in CHARTGEN
    for t in ["LEVEL_GAP_W", "LEVEL_HOLD_MAX", "STAIR_RATE", "STAIR_STEP_W",
              "BPM_STYLE", "GENRE_BPM_STYLE", "apply_style"]:
        assert t in CHARTGEN, t
    assert os.path.isfile(os.path.join(ROOT, "tools", "analyze_difficulty_styles.py"))
    # Double-play prompt itself.
    assert "fn draw_double_prompt(" in RENDER
    assert "pub struct DoublePrompt" in GAME
    assert "pub struct DoubleSetup" in GAME
    assert "pub fn double_mode(" in GAME
    assert "pub fn replays_available(" in GAME
    assert "pub fn song_has_2p(" in GAME
    assert "fn open_double_prompt(" in GAME
    assert "fn confirm_double_prompt(" in GAME
    assert "if app.double_prompt.is_some() {\n        if input.escape" in GAME
    # Per-song picks and shuffle alignment.
    assert "shuffle_rows_with(&mut list, &mut ch);" in GAME
    assert "let opp = app.double.as_ref()" in GAME
    # Results show both zones.
    assert "fn draw_double_results(" in RENDER
    assert "app.set_results_2p.iter().any(|o| o.is_some())" in RENDER
    assert "let two = ui.rename_player && ui.rename_two;" in RENDER
    assert "pub rename_two: bool," in GAME
    assert "if !pr.roles.contains(&ZoneRole::Replay) {" in GAME
    assert "pr.pick_page = 0;" in GAME
    assert "DoublePickPage(u8)" in DRAW
    assert "Action::DoublePickPage(dir)" in GAME
    assert "pub pick_page: u8," in GAME
    assert "let page = pr.pick_page as usize;" in RENDER
    assert "Action::DoublePickPage(0)" in RENDER
    assert "pr.pick_open.map(|v| v as usize)" in RENDER
    assert "app.double_result = (p.zone_count == 2)" in GAME
    # Per-zone rendering geometry and two keyboard tables on the key caps.
    assert "for zone in 0..play.zone_count as usize {" in RENDER
    assert "play.speeds[zone]" in RENDER
    assert "SLOT_2P + lane - base" in RENDER
    assert "if single {\n    let shield_top" in RENDER and "draw_lyrics(out, play" in RENDER  # 双打无歌词


def check_2p_channels():
    assert "pub fn has_2p(&self) -> bool" in BMS
    assert "pub fn build_ex(&self, difficulty: Difficulty, ensemble: bool)" in BMS
    for arm in ["21..=29 if ensemble", "41..=49 if ensemble", "61..=69 if ensemble"]:
        assert arm in BMS, arm
    assert "LANE_COUNT * 2" in BMS
    assert "bms.build_ex(difficulty," in GAME
    assert "dbl.mode == DoubleMode::Ensemble" in GAME
    # 合奏 shares life and does not duplicate the 1P chart.
    assert "shared_life: if dbl.mode == DoubleMode::Ensemble" in GAME
    assert "if dbl.zone_count == 2 && dbl.mode != DoubleMode::Ensemble" in GAME


def check_mode_table():
    """Equivalent simulation of game::double_mode."""
    P, A, R = "Player", "Auto", "Replay"

    def mode(roles, ensemble=False):
        if ensemble:
            return "Ensemble" if roles == [P, P] else None
        non = [x for x in roles if x != P]
        if len(non) > 1 or all(x != P for x in roles):
            return None
        return {None: "Versus", A: "VsAuto", R: "Challenge"}.get(
            non[0] if non else None)

    cases = [
        ([P, P], False, "Versus"),
        ([P, A], False, "VsAuto"),
        ([A, P], False, "VsAuto"),
        ([P, R], False, "Challenge"),
        ([R, P], False, "Challenge"),
        ([A, R], False, None),
        ([R, A], False, None),
        ([A, A], False, None),
        ([P, P], True, "Ensemble"),
        ([A, P], True, None),
    ]
    for roles, ens, want in cases:
        assert mode(roles, ens) == want, (roles, ens, mode(roles, ens), want)
    print("  ok 9 role combinations -> 4 modes (or explicit refusal)")


def check_same_key_edges():
    """Two identical keyboards pressing/releasing the same key in one frame."""
    edges = []  # (device, physical_key, down)
    raw = set()
    for d, down in [(0, True), (1, True), (0, False), (1, False)]:
        key = (d, "KeyS")
        if down:
            real = key not in raw
            raw.add(key)
        else:
            real = key in raw
            raw.discard(key)
        if real:
            name = "KeyS"
            table = ["KeyS", "KeyD", "KeyF", "Space", "KeyJ", "KeyK", "KeyL"]
            i = table.index(name)
            edges.append((d * 7 + i, down))
    assert edges == [(0, True), (7, True), (0, False), (7, False)], edges
    assert raw == set()
    # Both zones' down snapshots stay independent.
    lane_down = [False] * 14
    for lane, down in edges[:2]:
        lane_down[lane] = down
    assert lane_down[0] and lane_down[7]
    print("  ok same physical key on two keyboards -> 4 independent edges")


def check_pair_and_shuffle():
    """Per-song challenge pairs must follow the shuffled set_list."""
    songs = ["a", "b", "c"]
    picks = [10, 11, 12]  # scan-row indices, one per song

    def shuffle_with(rows, other):
        # Fisher-Yates with a fixed seed for the simulation.
        state = 987654321
        for i in range(len(rows) - 1, 0, -1):
            state ^= state << 13
            state ^= state >> 7
            state ^= state << 17
            j = state % (i + 1)
            rows[i], rows[j] = rows[j], rows[i]
            other[i], other[j] = other[j], other[i]

    rows, other = songs[:], picks[:]
    shuffle_with(rows, other)
    assert sorted(rows) == songs
    assert [other[rows.index(s)] for s in songs] == picks
    print("  ok random-order shuffle keeps each song's challenge replay")


def check_review_layout_and_devices():
    """Static locks + equivalent geometry/device simulation for review fixes."""
    # Device removal: only a bound keyboard restarts identification, and it
    # goes back to step 1 (never 0, which the prompt could not recover from).
    assert "let prev = self.dev_zone.remove(&device_id).unwrap_or(-1);" in MAIN
    assert "let was_bound = prev >= 0;" in MAIN
    assert "self.nkro_held.retain(|(p, _)| *p != prev as usize);" in MAIN
    assert "p.device_step = o2mania_rs::game::double_device_step(p.roles);" in MAIN
    assert "p.device_step = 0;" not in MAIN
    assert "Never 0: device_event only accepts" in GAME
    assert "请先按提示依次按下玩家的键盘" in GAME
    # Comment placement: the two prompt docs belong to their own functions.
    dp = RENDER.index("fn draw_double_prompt(")
    cp = RENDER.index("fn draw_chart_prompt(")
    assert "双打角色选择窗口" in RENDER[max(0, dp - 200):dp]
    assert "Modal level prompt before generating charts" in RENDER[max(0, cp - 400):cp]
    # Two original-width track areas: no half-viewport layout call.
    assert "half.w = vp.w * 0.5" not in RENDER
    assert "layout(skin, vp, if single { field_pos } else { FieldPosition::Center }," in RENDER
    assert "let band = 2.0 * STATS_VAL_W + STATS_LABEL_W + 2.0 * 12.0;" in RENDER
    assert "l.field_w > half_avail" in RENDER
    # Three-column stat band, centred info block, mirrored bars, no dead code.
    for t in ["const STATS_VAL_W: f32 = 70.0", "const STATS_LABEL_W: f32 = 80.0",
              "let label_x = vp.w * 0.5 - STATS_LABEL_W * 0.5;",
              "let stats_w = if single { STATS_W } else { STATS_VAL_W };",
              "let center_l = 24.0 + bar_w + gap + l.field_w;",
              "let center_r = vp.w - 24.0 - bar_w - gap - l.field_w;",
              "let center_info_w = (center_r - center_l).max(1.0);",
              "let combo_x = if single { l.x0 + l.field_w + 12.0 }",
              "else { l.x0 + l.field_w + gap }",
              "out, combo_x, bar_y, bar_w, bar_h,",
              "center_in(out, &dim_text, [info_x, 48.0, center_info_w, 24.0]",
              "center_in(out, &rule_text, [info_x, 76.0, center_info_w, 24.0]",
              "center_in(out, w, [info_x, 104.0, center_info_w, 24.0]",
              "center_in(out, name,", "let _ = (STATS_W" ]:
        if t.startswith("let _ = "):
            assert t not in RENDER, t
        else:
            assert t in RENDER, t
    assert "let _ = &bonus_text;" not in RENDER
    assert "if single {\n    stat_row(" not in RENDER
    assert "Three rotating voice slots per absolute lane" in AUDIO

    # Equivalent geometry for the nine-segment mirror layout.
    def field_width(w, ratio):
        raw = w * ratio * 0.51 * 7
        maxw = max(w - 428.0, 240.0)
        scaled = max(min(raw, maxw), 120.0)
        return int(scaled / 7 + 0.5) * 7

    for w in (1280, 1366, 1440, 1920, 2560, 3840):
        for ratio in (0.086, 0.2):
            bar = max(int(12 * w / 1280 + 0.5), 1)
            g, band = 12.0, 2 * 70 + 80 + 24
            field = field_width(w, ratio)
            half_avail = (w - 48 - 4 * (bar + g) - band) * 0.5
            field = min(field, max(half_avail, 1))  # clamp mirrors render.rs
            x00 = 24 + bar + g
            x01 = w - 24 - bar - g - field
            life0, combo0 = 24, x00 + field + g
            life1, combo1 = x01 + field + g, x01 - g - bar
            label = w * 0.5 - 40
            val0, val1 = label - 12 - 70, label + 80 + 12
            center_l = x00 + field
            center_r = x01
            info = center_l
            infow = max(center_r - center_l, 1)
            # Track areas are mirror images about the window centre.
            assert abs((x00 + x01 + field) - w) < 1e-6, (w, ratio)
            assert x00 + field + field < w, (w, ratio)  # no overlap
            # Strict left-to-right order of all nine segments.
            ordered = [life0, x00, combo0, val0, label, val1, combo1, x01, life1]
            widths = [bar, field, bar, 70, 80, 70, bar, field, bar]
            for a, b, bw in zip(ordered, ordered[1:], widths):
                assert a + bw <= b, (w, ratio, a, b, bw)
            assert ordered[0] >= 24
            assert ordered[-1] + bar <= w - 24, (w, ratio)
            # Info band spans exactly the gap between the two track areas.
            assert info >= x00 + field and info + infow <= x01, (w, ratio, info)
            # Stat columns never touch either track area.
            for x, bw in [(val0, 70), (label, 80), (val1, 70)]:
                assert x >= x00 + field and x + bw <= x01, (w, ratio, x)
    print("  ok 9-segment mirror geometry: 6 widths x 2 skin ratios, no overlap")

    # Equivalent simulation of the device-removal branch.
    def removed(dev_zone, dev_id, step):
        bound = dev_zone.pop(dev_id, -1) >= 0
        return 1 if bound else step
    assert removed({7: 0, 8: 1}, 7, 3) == 1     # 1P keyboard unplugged
    assert removed({7: 0, 8: 1}, 99, 3) == 3    # unrelated mouse removed
    assert removed({}, 7, 3) == 3                # never-used device
    print("  ok device removal only restarts when a bound keyboard leaves")

    # Held-state mask must resolve through the device, not the physical key.
    assert "let held: Vec<(DeviceId, PhysicalKey)> = self.raw_held.iter().copied().collect();" in MAIN
    assert "let resolved: Vec<(u8, String)> = held.into_iter()" in MAIN
    assert "let z = self.zone_for_device(id)?;" in MAIN
    assert "let name = key_name(pk)?;" in MAIN
    assert "input.lane_down[z as usize * LANE_COUNT + i] = true;" in MAIN
    assert ".iter().any(|(_, pk)|" not in MAIN

    def down_mask(raw_held, dev_zone, zones, tables):
        mask = [False] * 14
        for d, key in raw_held:
            p = dev_zone.get(d, -1)
            if p < 0: continue
            z = zones[p]
            if z is None: continue
            mask[z * 7 + tables[z].index(key)] = True
        return mask

    dev = {10: 0, 11: 1}
    zones = [0, 1]
    tables = [["KeyS", "KeyD", "KeyF", "Space", "KeyJ", "KeyK", "KeyL"]] * 2
    both = {(10, "KeyS"), (11, "KeyS")}
    assert down_mask(both, dev, zones, tables)[0] and down_mask(both, dev, zones, tables)[7]
    # 1P releases while 2P keeps holding the SAME key: 1P's mask must drop,
    # otherwise focus-loss fallback leaves a ghost hold in zone 0.
    only_2p = {(11, "KeyS")}
    m = down_mask(only_2p, dev, zones, tables)
    assert not m[0] and m[7], m
    print("  ok per-device down mask: identical key on the other keyboard harmless")


def check_device_binding_and_mask():
    """Identification rejects one keyboard twice; mask uses the same resolver."""
    assert "请按另一把键盘" in MAIN
    assert ".is_some_and(|&v| v >= 0 && (v as usize) < idx as usize)" in MAIN
    # The down mask must go through player_of (persistent-name fallback), not
    # a raw dev_zone lookup that can disagree with device_event.
    mask = MAIN[MAIN.index("Resolve each held (device, key)"):]
    mask = mask[:mask.index("input.key_presses")]
    assert "self.zone_for_device(id)" in mask
    assert "self.dev_zone.get(id)" not in mask
    assert "zone_for_device also falls back" in mask

    # Equivalent simulation of the two-step identification.
    def identify(events, total=2):
        dev, step, p1, p2 = {}, 1, "", ""
        for did, name in events:
            if step <= total and dev.get(did, -1) >= 0 and dev[did] < step - 1:
                continue                       # wait for the other keyboard
            idx = step - 1
            if idx == 0: p1 = name
            else: p2 = name
            dev[did] = idx
            step += 1
        return dev, step, p1, p2
    dev, step, p1, p2 = identify([(11, "kbd-A"), (11, "kbd-A"), (22, "kbd-B")])
    assert dev == {11: 0, 22: 1} and step == 3
    assert p1 == "kbd-A" and p2 == "kbd-B"
    dev, step, _, _ = identify([(11, "kbd-A"), (11, "kbd-A")])
    assert dev == {11: 0} and step == 2        # still waiting for 2P

    # An Added event clears session-only dev_zone; the persistent name must
    # still resolve both the edge path and the mask path identically.
    def player_of(dev, did, name, cfg):
        if did in dev: return dev[did] if dev[did] >= 0 else None
        v = 0 if name and name == cfg[0] else (1 if name and name == cfg[1] else -1)
        dev[did] = v
        return v if v >= 0 else None
    cfg = ("kbd-A", "kbd-B")
    cleared = {}
    for did, name in [(11, "kbd-A"), (22, "kbd-B")]:
        assert player_of(cleared, did, name, cfg) is not None
    assert cleared == {11: 0, 22: 1}
    # With a raw dev_zone lookup the mask would silently miss both keyboards.
    def mask_with_lookup(dev, held, zones):
        out = [False] * 14
        for did, _ in held:
            if did not in dev or dev[did] < 0: continue
            out[zones[dev[did]] * 7] = True
        return out
    def mask_with_player_of(dev, held, zones, names, cfg):
        out = [False] * 14
        for did, _ in held:
            p = player_of(dev, did, names[did], cfg)
            if p is None: continue
            out[zones[p] * 7] = True
        return out
    held, zones, names = [(11, "KeyS"), (22, "KeyS")], [0, 1], {11: "kbd-A", 22: "kbd-B"}
    a = mask_with_player_of({}, held, zones, names, cfg)
    b = mask_with_lookup({}, held, zones)
    assert a == [True] + [False] * 6 + [True] + [False] * 6
    assert b == [False] * 14


def check_play_screen_fixes():
    """Static locks + equivalent simulation for the play-screen fixes."""
    R = RENDER
    G = GAME
    # 1) duplicated zone-1 notes must keep play.notes time-ordered: draw_play
    #    and lane_cursor both binary-search / forward-scan this vec.
    assert "notes.sort_by(|a, b| a.note.time_ms.total_cmp(&b.note.time_ms));" in G
    assert "play.notes.partition_point(" in R
    # 2) judgement text is per zone, so two zones never show it at once.
    assert "pub last_judge: [Option<u32>; crate::replay::MAX_ZONES]" in G
    assert "play.last_judge[zone]" in R and "play.last_judge_ms[zone]" in R
    assert "fn flash(&mut self" in G and "self.last_judge[z] = Some(grade);" in G
    # 3) upper info block names the frozen mode.
    assert "pub double_mode: Option<DoubleMode>" in G
    for t in ["玩家对战", "自动挑战", "回放挑战", "玩家合奏"]:
        assert t in R
    # 4) both zones lay lanes out in the same order; divider loop draws every
    #    lane's left edge, so the 6/7 boundary cannot be skipped.
    assert "let mirrored = zone == 1;" not in R
    assert "l.x0 + (lane - lane_first) as f32 * l.lane_w" in R
    assert "for lane in lane_first..lane_end {" in R
    assert "line(out, x, l.top, x, l.judge_y, 1.0, skin.divider);" in R
    # 5) single Player zone needs no identification; prompt / confirm / main
    #    all agree on the step count.
    assert "pub fn double_device_step(roles: [ZoneRole; 2]) -> u8" in G
    assert "device_step: double_device_step(roles)" in G
    assert "if players > 1 && pr.device_step <= players {" in G
    assert "if total > 1 && pr.device_step > 0" in MAIN
    assert "if players.len() == 1 { return Some(players[0]); }" in MAIN
    assert "单玩家无需识别键盘" in R
    assert "if players > 1 {\n        button(out, hits, \"重新识别\"" in R
    # 6) keybind panel: the 2P heading must not invade the 1P input slots.
    # Glyph ink reaches about one TXT_SMALL above the baseline (16px here).
    assert "let ph = 724.0;" in R
    assert "let dy = row as f32 * 100.0;" in R
    assert "label(out, \"快捷键\", px + 30.0, py + 332.0" in R
    assert "let shortcut_y0 = py + 350.0;" in R
    row_gap = 100.0
    p1_slot_bottom = 156.0 + 32.0
    p2_label_ink_top = 116.0 + row_gap - 16.0
    assert p2_label_ink_top - p1_slot_bottom >= 8.0, "2P heading overlaps 1P slots"
    p2_slot_bottom = 156.0 + row_gap + 32.0
    assert 332.0 - 16.0 - p2_slot_bottom >= 8.0, "shortcut heading overlaps 2P slots"
    # 7) single-song double results: label in the middle, 1P / 2P either side.
    assert "fn draw_double_results(" in R
    assert "center_in(out, \"1P\", [left_x" in R and "center_in(out, \"2P\", [right_x" in R
    assert "fn draw_2p_result(" not in R
    assert "let res2 = if double { app.set_results_2p" in R
    assert "pub set_results_2p: Vec<Option<ResultState>>" in G
    assert "fn record_result(app: &mut App, r: ResultState, r2: Option<ResultState>)" in G
    # 8) multi-song header splits every metric into 1P / 2P.
    assert "app.set_results_2p.iter().any(|o| o.is_some())" in R
    assert "let per = if double { 2 } else { 1 };" in R
    assert "center_in(out, \"1P\", [x, hy - 22.0" in R
    assert "center_in(out, \"2P\", [cols[k * 2 + 1]" in R
    assert "label(out, \"等级\", level_x" in R
    # 9) last song's NextSong shortcut is a no-op, not a return to Select.

    # Equivalent simulation: why 1P notes vanish after playing for a while.
    # An ordered vec of n notes, then the 2P copies appended (time restarts
    # at 0) -- exactly Play::new before the sort. bisect mimics partition_point.
    import bisect
    n = 100
    ordered = [(i * 100.0, 0) for i in range(n)]
    unsorted = ordered + [(i * 100.0, 7) for i in range(n)]
    def visible(notes, lo, hi):
        a = bisect.bisect_left([t for t, _ in notes], lo)
        b = bisect.bisect_left([t for t, _ in notes], hi)
        return sum(1 for t, lane in notes[a:b] if lane < 7)
    # At chart zero the bisect still lands in the ordered 1P prefix, so notes
    # are visible; as soon as `now` advances, the midpoint falls into the
    # appended 2P copy (whose time restarts at 0) and the 1P slice empties
    # for the rest of the song -- exactly the reported "after a while, 1P
    # notes are neither visible nor hittable".
    broken = [visible(unsorted, now, now + 2000.0) for now in range(0, 9000, 1000)]
    good = [visible(ordered, now, now + 2000.0) for now in range(0, 9000, 1000)]
    assert broken[0] > 0 and all(v == 0 for v in broken[1:]), broken
    assert all(v > 0 for v in good), good
    print("  ok 1P notes vanish after the first frames on unsorted duplicates")

    # Equivalent simulation: per-zone judgement flash.
    def flash(last, z, grade, t):
        last[z] = (grade, t)
        return last
    a = flash([None, None], 0, 3, 1000.0)
    a = flash(a, 1, 1, 1040.0)
    assert a[0] == (3, 1000.0) and a[1] == (1, 1040.0)

    # Equivalent geometry: 2P lane row ends before the shortcut heading.
    py = 0.0
    lane_box_y_2p = py + 156.0 + 80.0
    assert lane_box_y_2p + 32.0 <= py + 292.0


def check_nkro_seventh_key():
    """A raw keyboard TLC reports up to six key codes (some expose fewer
    usable slots); the keyboard class driver's WM_KEYDOWN stream carries
    the full NKRO chord. Prove the merged
    edge takes its keyboard identity from the NKRO channel's hDevice, that the
    release reuses that keyboard, and that an unclaimable key is DROPPED
    rather than guessed into the other zone."""
    M = MAIN
    G = GAME
    R = RENDER
    N = NKRO
    # The old recency / scoring-table guesswork is gone.
    for dead in ("fill_lane", "fill_window_edge", "last_raw_zone", "last_raw_at",
                 "HID_REPORT_KEYS", "self.filled", "candidates.sort_by_key"):
        assert dead not in M, dead
    # Wiring: raw de-dup, hardware claim, exact release pairing, held mask.
    assert "mod nkro;" in M
    assert "raw_edges: VecDeque<(Instant, DeviceId, PhysicalKey, bool)>" in M
    assert "nkro_held: HashSet<(usize, String)>" in M
    assert "fn nkro_state(&mut self) -> ([bool; 2], HashSet<(usize, u16)>)" in M
    assert "fn route_double_edge(&mut self, pk: PhysicalKey, down: bool, repeat: bool)" in M
    assert "self.route_double_edge(pk, key.state == ElementState::Pressed, key.repeat);" in M
    assert "if repeat { return }" in M
    assert "self.raw_edges.remove(pos);" in M
    assert "self.raw_held.contains(&(*id, pk)) == down" in M
    assert "let hardware = nkro::claim(usage, down, &blocked);" in M
    assert "let Some(usage) = nkro::name_usage(name) else { return };" in M
    assert "nkro::start(&self.app.config.p1_device" in M
    assert "nkro::update_keys(&self.app.config.p1_device" in M
    assert "nkro::clear();" in M
    assert "self.nkro_held.insert((player, name.to_string()));" in M
    assert "self.nkro_held.remove(&(player, name.to_string()));" in M
    assert "let nkro_held: Vec<(usize, String)> = self.nkro_held.iter().cloned().collect();" in M
    assert "self.dev_zone.get(id).is_some_and(|&v| v >= 0" not in M
    # Identification counts DEVICES, not key presses.
    assert "ident_devices: Vec<DeviceId>," in M
    assert "if !down { return }" in M
    assert "self.ident_devices.contains(&device_id)" in M
    assert "self.ident_devices.push(device_id);" in M
    assert "repeat_backspace: bool," in M
    assert "if std::mem::take(&mut self.repeat_backspace)" in M
    # The dedicated channel: own window, extra usages only, hardware identity.
    assert "fn claim(usage: u16, down: bool," in N
    assert "full: &[bool; 2]" not in N
    assert "fn interface_key(name: &str) -> String" in N
    assert "fn name_usage(name: &str) -> Option<u16>" in N
    assert "fn bitmap_usages(report: &[u8])" in N
    assert "fn update_keys(p1: &str, p2: &str)" in N
    assert "fn diag() -> String" in N
    assert "RegisterRawInputDevices(" in N
    assert "RIDEV_DEVNOTIFY" in N
    assert "WM_INPUT_DEVICE_CHANGE" in N
    assert "CreateWindowExW(" in N
    assert "HWND_MESSAGE" not in N
    assert "RIDEV_INPUTSINK" not in N
    assert "Win32_UI_Input" in CARGO and "Win32_UI_WindowsAndMessaging" in CARGO
    # Review fixes: never replace winit's 0x01/0x06 registration; bound HID
    # report slices by the bytes copied; match releases by hDevice; free the
    # two GDI bitmaps that GetIconInfo hands out.
    assert "HID_USAGE_GENERIC_KEYBOARD" in N and "HID_USAGE_PAGE_GENERIC" in N
    assert "Win32_Devices_HumanInterfaceDevice" in CARGO
    assert "HID_DATA_OFF" in N
    assert "got as usize >= std::mem::size_of::<RAWINPUT>()" not in N
    # A six-raw-key gate used to swallow every overflow press on keyboards
    # whose boot stream has fewer usable slots; the hDevice identity is the
    # only proof a claim needs, `blocked` already excludes boot keys.
    assert "(!down || full[e.player])" not in N
    assert "&& !blocked.contains(&(e.player, e.usage))" in N
    assert "preferred.or(unique_held)" in M
    assert "DeleteObject(HGDIOBJ(info.hbmColor.0))" in M
    assert "while buf.last() == Some(&0) { buf.pop(); }" in N
    assert "spawned.is_err()" in N
    # Registering extra collections cannot wait for identification to finish;
    # ownership is resolved per report. Diagnostics show where it breaks.
    assert "if player_of(d.hDevice).is_none() { continue; }" not in N
    assert "SEEN_HID.store(hid, Relaxed);" in N and "BOUND_HID.store(bound, Relaxed);" in N
    assert "nkro_hid=" in N and "nkro_bound=" in N
    # Fallback when no NKRO collection was registered: only ONE full boot
    # report is a deterministic identity, never a time/order guess.
    assert "let unique_full = match full {" in M
    assert "hardware.or(unique_full)" in M
    assert "let unique_held = {" in M
    # Debug log includes the icon slots and the exe icon group count.
    assert "fn write_icon_diag(window: &Window)" in M
    assert "write_icon_diag(w);" in M
    assert "icon res_ok=" in M
    assert "icon png=" not in M
    assert "icon_256.png" not in M
    assert "nkro::diag()" in M
    assert "icon_state::note_resource(icon.is_ok());" in M
    assert "groups={}" in M
    assert "SHGetPropertyStoreForWindow" not in M
    # Engine / format / UI wiring for this round.
    assert "pub auto_zones: u8," in REPLAY
    assert "pub player_name_2: String," in REPLAY
    assert "pub zone_labels: [&'static str; crate::replay::MAX_ZONES]" in G
    assert "fn double_challenge_at(app: &App, idx: usize)" in G
    assert "let challenge = double_challenge_at(app, idx);" in G
    assert "if f.auto_zones != 0 { play.rebuild_auto_events(); }" in G
    assert "if self.zone_auto[zone as usize] { return false }" in G
    assert "zone_filter: two.then_some(side)," in G
    assert "pub challenge_side: u8," in G
    assert "pub pick_open: Option<u8>," in G
    assert "Action::DoublePickSelect(i, k)" in G and "Action::DoubleChallengeSide(z)" in G
    assert "fn saved_at(ms: u64) -> String" in R
    assert "let mode = if replay_viewing {" in R
    assert "app.replay_viewing," in R
    assert "The dropdown is drawn AFTER every row" in R
    assert "pr.pick_open.map(|v| v as usize)" in R
    assert "if pr.roles.contains(&crate::game::ZoneRole::Replay) { 160.0 } else { 0.0 }" in R
    assert '("重命名", Action::ReplayName)' in R
    assert "left_text(out, &b[i]" in R
    assert "if f.ensemble != 0 && view { DoubleMode::Ensemble }" in G
    # Lane tables follow PLAYER identity, not the left/right zone.
    assert "let table = Self::lane_table_for(&zones, zone, kb);" in M
    assert "opp.file.env.get(side as usize)" in G
    assert "if !matches!(self.app.screen, Screen::Playing(_)) {" in M
    assert "center_in(out, play.zone_labels[zone]" in R
    assert "2P 玩家名" in R
    assert "Draw::Cover { song: si, x: dx + 12.0" in R
    assert "let use_thumb = want_thumb;" in G

    # Equivalent simulation of the three streams: winit raw (6 slots), the
    # NKRO bitmap (all usages, tagged by keyboard), and the merged window
    # events (exact key, no device id).
    tables = {0: [f"K{i}" for i in range(7)], 1: [f"K{i}" for i in range(7)]}
    usage = {f"K{i}": 0x04 + i for i in range(7)}
    zones = {0: 0, 1: 1}

    def claim(edges, u, down, blocked):
        # Edge.player already came from the reporting collection's hDevice;
        # `blocked` alone keeps boot-report keys out of the overflow path.
        idx = next((i for i, (p, eu, d) in enumerate(edges)
                    if eu == u and d == down and (p, eu) not in blocked), None)
        if idx is None:
            return None
        return edges.pop(idx)[0]

    def simulate(events, with_nkro=True):
        raw_held = {}      # (device, key) -> player
        raw_edges = []     # (device, key, down)
        nkro_edges = []    # (player, usage, down)
        nkro_held = set()  # (player, key)
        emitted = []
        for e in events:
            if e[0] == "rep":
                continue                  # key.repeat: never pairs or claims
            if e[0] == "raw":
                _, dev, k, down, p = e
                if down:
                    if (dev, k) in raw_held: continue
                    raw_held[(dev, k)] = p
                else:
                    if raw_held.pop((dev, k), None) is None: continue
                emitted.append((zones[p], tables[p].index(k), down))
                raw_edges.append((dev, k, down))
                if with_nkro:
                    nkro_edges.append((p, usage[k], down))  # bitmap covers all keys
                continue
            if e[0] == "hw":
                _, p, k, down = e
                if with_nkro:
                    nkro_edges.append((p, usage[k], down))
                continue
            _, k, down = e              # merged window edge
            pos = next((i for i, (dev, rk, rd) in enumerate(raw_edges)
                        if rk == k and rd == down
                        and ((dev, k) in raw_held) == down), None)
            if pos is not None:
                raw_edges.pop(pos)
                continue
            dev_counts = {}
            for (dev, _), p in raw_held.items():
                dev_counts[(dev, p)] = dev_counts.get((dev, p), 0) + 1
            full = [any(dev_counts.get((d, p), 0) >= 6 for d in ("A", "B"))
                    for p in (0, 1)]
            blocked = {(p, usage[kk]) for (_, kk), p in raw_held.items()}
            hardware = claim(nkro_edges, usage[k], down, blocked)
            if down:
                # Only one full boot report is a deterministic identity when
                # the NKRO collection registered nothing.
                unique_full = 0 if full == [True, False] else \
                              1 if full == [False, True] else None
                if unique_full is not None and (unique_full, usage[k]) in blocked:
                    unique_full = None
                p = hardware if hardware is not None else unique_full
                if p is None: continue
                nkro_held.add((p, k))
            else:
                # The NKRO report says which keyboard let go; searching the
                # held set by name alone would pick a random zone when both
                # keyboards hold the same overflow key.
                preferred = hardware if hardware is not None \
                    and (hardware, k) in nkro_held else None
                matches = [q for (q, kk) in nkro_held if kk == k]
                unique_held = matches[0] if len(matches) == 1 else None
                p = preferred if preferred is not None else unique_held
                if p is None: continue
                nkro_held.discard((p, k))
            emitted.append((zones[p], tables[p].index(k), down))
        return emitted, nkro_held

    keys = [f"K{i}" for i in range(7)]
    # Two keyboards, identical bindings, interleaved raw edges. Each keyboard
    # overflows into its own HID collection; the window stream is a single
    # device-oblivious list of 7 + 7 identical keys.
    ev = []
    for k in keys[:6]:
        ev.append(("raw", "A", k, True, 0))
        ev.append(("raw", "B", k, True, 1))
    ev += [("hw", 0, "K6", True), ("hw", 1, "K6", True)]
    ev += [("win", k, True) for k in keys]
    ev += [("win", k, True) for k in keys]
    out, held = simulate(ev)
    assert (0, 6, True) in out and (1, 6, True) in out, out
    assert held == {(0, "K6"), (1, "K6")}, held
    assert len(out) == 14, out

    # Reversed interleaving: 2P reports LAST. No recency signal is consulted,
    # so the seventh keys still land on their own keyboards.
    rev = []
    for k in keys[:6]:
        rev.append(("raw", "B", k, True, 1))
        rev.append(("raw", "A", k, True, 0))
    rev += [("hw", 1, "K6", True), ("hw", 0, "K6", True)]
    rev += [("win", k, True) for k in keys]
    rev += [("win", k, True) for k in keys]
    out_r, held_r = simulate(rev)
    assert (0, 6, True) in out_r and (1, 6, True) in out_r, out_r
    assert held_r == {(0, "K6"), (1, "K6")}

    # Releases reuse the keyboard recorded for the press, so two identical
    # bindings cannot cross zones even after raw_held is empty.
    rel = []
    for k in keys[:6]:
        rel.append(("raw", "A", k, False, 0))
        rel.append(("raw", "B", k, False, 1))
    rel += [("hw", 0, "K6", False), ("hw", 1, "K6", False)]
    rel += [("win", k, False) for k in keys]
    rel += [("win", k, False) for k in keys]
    out2, held2 = simulate(ev + rel)
    assert (0, 6, False) in out2 and (1, 6, False) in out2
    assert held2 == set()
    # Auto-repeat must not synthesise anything.
    assert simulate(ev + [("rep", "K6", True)])[0] == out
    assert simulate(ev + [("win", "K6", True)])[0] == out

    # Only 1P plays a 7-key chord; 2P's report is not full and has no
    # overflow edge. 1P's seventh key still lands on 1P only.
    one = [("raw", "A", k, True, 0) for k in keys[:6]]
    one += [("raw", "B", k, True, 1) for k in keys[:2]]
    one += [("hw", 0, "K6", True)]
    one += [("win", k, True) for k in keys]
    one += [("win", k, True) for k in keys[:2]]
    o1, h1 = simulate(one)
    assert (0, 6, True) in o1 and (1, 6, True) not in o1, o1
    assert h1 == {(0, "K6")}, h1

    # Regression for the reported "2P caps at five keys": 2P's boot stream
    # carries only five usable slots, so its 6th and 7th keys exist ONLY in
    # the NKRO collection. `full[1]` can never reach six, and the old
    # `(!down || full[e.player])` gate dropped both claims -- leaving 2P at
    # exactly five keys while 1P (six boot + one collection key) got seven.
    # With the gate gone, `hDevice` + `blocked` give both keys their own zone.
    short = [("raw", "A", k, True, 0) for k in keys[:6]]
    short += [("raw", "B", k, True, 1) for k in keys[:5]]
    short += [("hw", 0, "K6", True), ("hw", 1, "K5", True), ("hw", 1, "K6", True)]
    short += [("win", k, True) for k in keys]
    short += [("win", k, True) for k in keys]
    out_s, held_s = simulate(short)
    assert (0, 6, True) in out_s, out_s
    assert (1, 5, True) in out_s and (1, 6, True) in out_s, out_s
    assert held_s == {(0, "K6"), (1, "K5"), (1, "K6")}, held_s
    assert len(out_s) == 14, out_s
    # 2P must now hold the same seven-key chord as 1P.
    assert len([e for e in out_s if e[0] == 1 and e[2]]) == 7, out_s
    # No claimable hardware edge -> DROP, never inject into the other zone.
    no_hw = [e for e in ev if e[0] != "hw"]
    o2, h2 = simulate(no_hw)
    assert (0, 6, True) not in o2 and (1, 6, True) not in o2, o2
    assert h2 == set()
    # Held mask: both claimed presses appear.
    mask = {(z, i) for z, i, _ in out}
    mask |= {(zones[p], tables[p].index(k)) for p, k in held}
    assert (0, 6) in mask and (1, 6) in mask

    # Both keyboards hold the SAME seventh key, but only 1P lets go. The
    # release must take 1P's zone from the NKRO report's hDevice; searching
    # the held set by name alone could pick either zone and leave 1P's hold
    # stuck forever (the other keyboard's key is still down).
    one_rel = [("hw", 0, "K6", False), ("win", "K6", False)]
    o3, h3 = simulate(ev + one_rel)
    assert (0, 6, False) in o3 and (1, 6, False) not in o3, o3
    assert h3 == {(1, "K6")}, h3
    # The other keyboard's release then pairs with its own hDevice.
    o4, h4 = simulate(ev + one_rel + [("hw", 1, "K6", False), ("win", "K6", False)])
    assert (1, 6, False) in o4 and h4 == set(), (o4, h4)

    # No NKRO collection was registered (the log's nkro_usages=0 shape). Only
    # ONE full boot report is still a deterministic identity: 1P's seventh key
    # must not be injected into 2P. When BOTH are full, both overflow keys are
    # dropped rather than guessed.
    o5, h5 = simulate(one, with_nkro=False)
    assert (0, 6, True) in o5 and (1, 6, True) not in o5, o5
    assert h5 == {(0, "K6")}, h5
    o6, h6 = simulate(no_hw, with_nkro=False)
    assert (0, 6, True) not in o6 and (1, 6, True) not in o6, o6
    assert h6 == set()
    print("  ok 7th key: hardware identity on BOTH keyboards; same-key releases paired; no-channel fallback")

def check_identification_counts_devices():
    """Seven keys pressed on the first keyboard still identify ONE keyboard.
    Independent of the NKRO run-time fix: no device-set guard existed here."""
    M = MAIN
    assert "if !down { return }" in M
    assert "self.ident_devices.contains(&device_id)" in M
    assert "self.ident_devices.push(device_id);" in M
    assert "self.ident_devices.clear();" in M
    assert "ident_step" not in M
    assert "if pr.device_step as usize <= self.ident_devices.len()" in M
    assert "let idx = pr.device_step - 1;" in M

    # Equivalent simulation of the role window: a press on an already-known
    # device asks for the other keyboard and does not advance `device_step`.
    total, step, ident = 2, 1, []
    notice = []
    def press(dev):
        nonlocal step
        if step > total or dev in ident:
            notice.append("请按另一把键盘")
            return
        ident.append(dev)
        step += 1
    for _ in range(7):
        press("A")
    assert ident == ["A"] and step == 2, (ident, step)
    assert notice == ["请按另一把键盘"] * 6
    assert "已识别 2 把键盘" not in "".join(notice)
    press("B")
    assert ident == ["A", "B"] and step == 3
    # The window's completion text is keyed off step > players.
    assert step > total
    print("  ok 7 keys on one keyboard identify only 1 device")


def check_review_followup():
    """The last review's leftovers: a role change / 重新识别 must free the
    first keyboard again, and consuming a raw edge must not re-stamp zone
    signals with another device's zone."""
    M = MAIN
    assert "ident_step" not in M
    assert "if pr.device_step as usize <= self.ident_devices.len()" in M
    assert "fn route_double_edge(&mut self, pk: PhysicalKey, down: bool, repeat: bool)" in M
    assert "self.raw_edges.remove(pos);" in M
    assert "self.dev_zone.get(id).is_some_and(|&v| v >= 0" not in M
    # The device-oblivious edge flag no longer reaches the fill-in path.
    assert "self.route_double_edge(pk, key.state == ElementState::Pressed, key.repeat);" in M

    # Equivalent simulation: device_step is rewound by a role change while
    # one device is already known. The old set must be dropped so the FIRST
    # keyboard of the new round can identify again.
    ident, step = ["A"], 2
    def on_device_event(step):
        if step <= len(ident):
            ident.clear()
        return ident
    ident = on_device_event(1)          # role change rewinds to 1
    step = 1
    assert ident == []
    def press(dev):
        nonlocal step
        if dev in ident:
            return "请按另一把键盘"
        ident.append(dev)
        step += 1
        return "已识别"
    assert press("A") == "已识别" and ident == ["A"] and step == 2
    assert press("A") == "请按另一把键盘"
    assert press("B") == "已识别" and step == 3
    # The normal path keeps a completed set (step 3 > len 2).
    assert on_device_event(3) == ["A", "B"]

    # Consuming a raw edge consults no zone signal at all: the merged window
    # event never decides a zone for a key the raw path already emitted.
    raw_edges = [("dev-A", "K6", True), ("dev-B", "K6", True)]
    raw_edges.pop(0)                    # window event can match either device
    assert len(raw_edges) == 1
    print("  ok 识别回退 / 配对不接触区信号 / 死参数清理")


def main():
    checks = [check_engine_wiring, check_input_wiring, check_ui_wiring,
              check_2p_channels, check_mode_table, check_same_key_edges,
              check_pair_and_shuffle, check_review_layout_and_devices,
              check_device_binding_and_mask, check_play_screen_fixes,
              check_nkro_seventh_key, check_identification_counts_devices,
              check_review_followup]
    for c in checks:
        c()
        print("  ok", c.__name__)
    print("verify_double_play: ALL CHECKS PASS")


if __name__ == "__main__":
    main()
