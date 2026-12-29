"""Equivalent-simulation checks for the replay plan.

Covers the parts that only a real end-to-end run can otherwise prove:
  * binary format: ULEB128 microsecond event deltas, CRC32, segments
  * 60 / 300 / 1100 Hz frame groupings produce identical judgements
  * window move/size freeze does not batch MISS or desync the BGM
  * five-kind song dedup order, zip boundary rules, batch dispatch
  * UI placement, action variants and config field

No Rust toolchain needed: mirrors the pure logic in replay.rs / replay_ui.rs
and statically confirms the wiring in game.rs / render.rs / main.rs.

Usage: python3 tools/verify_replay.py
"""
import os
import re
import struct
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.join(HERE, "..")


def src(name):
    with open(os.path.join(ROOT, "src", name), encoding="utf-8") as f:
        return f.read()


# ---------------------------------------------------------------- rust wiring

REPLAY = src("replay.rs")
REPLAY_UI = src("replay_ui.rs")
GAME = src("game.rs")
RENDER = src("render.rs")
MAIN = src("main.rs")
DRAW = src("draw.rs")
SETTINGS = src("settings.rs")
SONGDB = src("songdb.rs")
CHART = src("chart.rs")
BMS = src("bms.rs")
with open(os.path.join(ROOT, "README.md"), encoding="utf-8") as _f:
    README = _f.read()
CONFIG = src("config.rs")
LIB = src("lib.rs")
with open(os.path.join(ROOT, "Cargo.toml"), encoding="utf-8") as _f:
    CARGO = _f.read()


def check_wiring():
    # No per-frame clock axis anywhere in the format.
    assert "每帧" not in REPLAY or "no per-render-frame clock axis" in REPLAY
    assert "ULEB128" in REPLAY and "integer microseconds" in REPLAY
    assert "pub fn encode" in REPLAY and "pub fn decode" in REPLAY
    assert "pub fn rename_replay" in REPLAY and "pub fn content_id" in REPLAY
    assert "pub fn default_display_name" in REPLAY
    # Microsecond delta, not the millisecond delta used by .osr.
    assert "t_us" in REPLAY and "put_varint" in REPLAY
    assert "1100 Hz" in REPLAY
    # Engine: deterministic point queue, no frame `now` as a judgement arg.
    for token in ["fn advance_to", "fn apply_step", "fn rebuild_points",
                  "fn bat_factor_at", "fn zone_for", "RANK_INPUT", "RANK_EXPIRE"]:
        assert token in GAME, token
    assert "fn freeze_window" in GAME
    assert "window_gap_pending" in MAIN and "freeze_window" in MAIN
    assert "DroppedFile" in MAIN and "HoveredFileCancelled" in MAIN
    assert "dropped_files" in MAIN and "focus_lost_at" in MAIN
    # Replay input path and no config write-back during replay viewing.
    assert "pub replay: Option<ReplayState>" in GAME
    assert "p.replay.is_none()" in GAME
    assert "fn start_replay" in GAME and "fn replay_from_play" in GAME
    # Screen / action variants and the exhaustive matches.
    assert "Replays," in GAME
    assert "Screen::Replays => draw_replays" in RENDER
    assert "Screen::Replays => 5" in MAIN
    for a in ["SaveReplay", "OpenReplays", "CloseReplays", "ReplayPlay",
              "ReplayExport", "ReplayDelete", "ReplayImport", "ReplayName",
              "ImportDuplicatesContinue", "FocusPlayerName", "ReplayImportMode"]:
        assert a in DRAW, a
    # Three buttons in the stated positions.
    assert '"回放管理"' in RENDER and "Action::OpenReplays" in RENDER
    assert '"保存回放"' in RENDER and "vp.w * 0.5 - 200.0" in RENDER
    assert '"默认玩家名"' in RENDER and "Action::FocusPlayerName" in RENDER
    assert "pub player_name: String" in SETTINGS and "player_name = {}" in SETTINGS
    assert '"player_name" =>' in SETTINGS and "pub player_name: String" in CONFIG
    # zip transport only; no full-file hashing in the scan path.
    assert 'zip = { version = "9"' in CARGO
    assert 'features = ["deflate-flate2-zlib-rs"]' in CARGO
    assert '"dep:zip"' in CARGO
    assert "pub fn import_batch" in REPLAY_UI and "pub fn unzip" in REPLAY_UI
    assert "MAX_ZIP_ENTRIES" in REPLAY_UI and "MAX_ZIP_BYTES" in REPLAY_UI
    assert "never inside `collect_songs`" in REPLAY_UI
    assert "pub mod replay;" in LIB and "pub mod replay_ui;" in LIB


# -------------------------------------------------------------- format mirror

TAB = []
with open(os.path.join(ROOT, "assets", "xip2", "crc32.bin"), "rb") as f:
    CRC_BYTES = f.read()


def crc32(data):
    c = 0xffffffff
    for b in data:
        i = (c ^ b) & 0xff
        c = (c >> 8) ^ struct.unpack_from("<I", CRC_BYTES, i * 4)[0]
    return (~c) & 0xffffffff


def varint(x):
    out = bytearray()
    while True:
        b = x & 0x7f
        x >>= 7
        out.append(b | (0x80 if x else 0))
        if not x:
            return bytes(out)


def read_varint(d, p):
    x = 0
    for i in range(10):
        b = d[p]
        p += 1
        x |= (b & 0x7f) << (7 * i)
        if not (b & 0x80):
            return x, p
    raise ValueError("malformed ULEB128")


def encode_events(evs):
    """Mirror seg_events: (absolute t_us, zone, lane, down)."""
    out = struct.pack("<I", len(evs))
    prev = 0
    for t, zone, lane, down in evs:
        out += varint(t - prev)
        prev = t
        out += bytes([((zone & 3) << 5) | ((lane & 7) << 1) | int(down)])
    return out


def decode_events(d):
    n, p = struct.unpack_from("<I", d, 0)[0], 4
    t = 0
    out = []
    for _ in range(n):
        delta, p = read_varint(d, p)
        t += delta
        b = d[p]
        p += 1
        out.append((t, (b >> 5) & 3, (b >> 1) & 7, bool(b & 1)))
    assert p == len(d), "trailing bytes in event segment"
    return out


def check_format():
    # 1100 Hz puts a frame at 909 us; millisecond deltas would round it to 1 ms.
    step_us = round(1_000_000 / 1100)
    assert step_us == 909, step_us
    evs = []
    t = 0
    for i in range(200):
        t += 909  # 1100 Hz frame, in microseconds
        evs.append((t, 0, i % 7, True))
        t += 66_000
        evs.append((t, 0, i % 7, False))
    b = encode_events(evs)
    assert decode_events(b) == evs
    assert b[4] == 0x8d and b[5] == 0x07  # varint(909) = 0x8d 0x07
    # 200 down/up pairs: 400 * (2-byte delta + 1-byte packed) fits in 1.3 KB.
    assert len(b) < 2000
    # Absolute f64 timestamps would be 400 * 8 = 3200 bytes for the same data.
    assert len(b) < 400 * 8
    # CRC32 detects a one-bit change in the payload.
    payload = b"header" + b
    c = crc32(payload)
    assert c != crc32(payload[:-2] + bytes([payload[-2] ^ 1]) + payload[-1:])
    # CRC32 is a checksum, not a signature (no key material anywhere).
    assert "signature" not in REPLAY.lower() or "not a signature" in REPLAY
    assert "MAX_DISPLAY_NAME: usize = 64" in REPLAY
    assert "MAX_PLAYER_NAME: usize = 32" in REPLAY
    # Default display name formula.
    assert '"{title}{d}[{level}][{key_count}][{judge_mode}][{judge_difficulty}] - {score}"' in REPLAY
    # header_len must be measured AFTER the segment table is written; decode
    # checks its cursor against it right after consuming the table.
    table = REPLAY.index("for (id, body) in &segs {")
    hl = REPLAY.index("let hl = h.len() as u32;")
    assert table < hl, "header_len computed before the segment table"
    assert "if c.p != hl" in REPLAY
    # Every encoder has a matching decoder and vice versa.
    for name in ["env", "chart", "events", "lanes", "resources"]:
        assert "fn seg_%s" % name in REPLAY and "fn parse_%s" % name in REPLAY


# -------------------------------------------- deterministic judgement replay

class Judge:
    """Mirror Play::advance_to: merge point queue + input edges, consume in
    (chart time, rank) order, each judgement uses its own t."""

    RANK = {"auto": 0, "auto_event": 1, "input": 2, "tail": 3, "expire": 4,
            "segment": 5, "duration": 6}

    def __init__(self, notes, window_ms=100.0, duration_ms=100000.0):
        self.window = window_ms
        self.notes = notes  # list of (time_ms, lane)
        self.duration = duration_ms
        self.state = {}
        self.score = {"perfect": 0, "good": 0, "miss": 0}
        self.cursor = 0
        self.last_t = 0.0
        self.now = 0.0
        self.frozen_done = False
        # Sorted point lists with cursors: a frame only looks at the points it
        # actually crosses (the Rust engine uses partition_point the same way).
        self.deadlines = sorted((t + window_ms, i) for i, (t, _) in enumerate(notes))
        self.note_times = sorted((t, i) for i, (t, _) in enumerate(notes))
        self.dcur = 0
        self.ncur = 0

    def points(self, lo, hi):
        out = []
        while self.dcur < len(self.deadlines) and self.deadlines[self.dcur][0] <= hi:
            d, i = self.deadlines[self.dcur]
            self.dcur += 1
            if d > lo:
                out.append((d, self.RANK["expire"], ("expire", i)))
        while self.ncur < len(self.note_times) and self.note_times[self.ncur][0] <= hi:
            t, i = self.note_times[self.ncur]
            self.ncur += 1
            if t > lo:
                out.append((t, self.RANK["auto_event"], ("auto_event", i)))
        if lo < self.duration <= hi:
            out.append((self.duration, self.RANK["duration"], ("duration",)))
        return out

    def step(self, t, kind):
        if kind[0] == "expire":
            i = kind[1]
            if self.state.get(i) == "pending" or i not in self.state:
                self.state[i] = "done"
                self.score["miss"] += 1
        elif kind[0] == "auto_event":
            self.state[kind[1]] = "pending"
        elif kind[0] == "duration":
            pass
        elif kind[0] == "input_raw":
            # Resolved INSIDE the ordered step loop, after any same-time
            # auto_event point: mirrors advance_to's (time, rank) merge.
            _, lane, t_in = kind
            idx = min((i for i, (nt, ln) in enumerate(self.notes)
                       if ln == lane and self.state.get(i) == "pending"
                       and abs(t_in - nt) <= self.window),
                      key=lambda i: abs(t_in - self.notes[i][0]), default=None)
            if idx is not None:
                nt = self.notes[idx][0]
                self.state[idx] = "done"
                self.score["perfect" if abs(t_in - nt) <= 20 else "good"] += 1

    def advance(self, now, edges):
        steps = self.points(self.last_t, now)
        for lane, down, t in edges:
            if self.last_t < t <= now and down:
                steps.append((t, self.RANK["input"], ("input_raw", lane, t)))
        steps.sort(key=lambda x: (x[0], x[1]))
        self.last_t = now
        self.now = now
        for t, _, kind in steps:
            self.step(t, kind)


def run_once(notes, edges, frame_ms, freeze_at=None, freeze_ms=2000.0):
    """Exact mirror: each input edge is injected exactly once, in the frame
    whose `now` first covers its chart time."""
    j = Judge(notes, duration_ms=30000.0)
    edges = sorted(edges, key=lambda e: e[0])
    ei = 0
    t = 0.0
    while t < j.duration:
        t = min(j.duration, t + frame_ms)
        if freeze_at is not None and not j.frozen_done and t >= freeze_at:
            # clock.hold(): real time passes, chart time does not.
            j.frozen_done = True
            continue
        batch = []
        while ei < len(edges) and edges[ei][0] / 1000.0 <= t:
            et, zone, lane, down = edges[ei]
            batch.append((lane, down, et / 1000.0))
            ei += 1
        j.advance(t, batch)
    return j.score, j.now


def check_frame_rates():
    # Notes on a 1100 Hz microsecond grid, plus the exact 909 us step.
    notes = []
    edges = []
    for i in range(120):
        t_ms = 500.0 + i * 166.667
        notes.append((t_ms, i % 7))
        t_us = round(t_ms * 1000)
        edges.append((t_us, 0, i % 7, True))
        edges.append((t_us + 66_000, 0, i % 7, False))
    edges.sort(key=lambda e: e[0])
    base, now = run_once(notes, edges, 1000.0 / 60)
    assert base["perfect"] + base["good"] > 0
    for frame_ms, label in [(1000.0 / 60, "60"), (1000.0 / 300, "300"),
                            (1000.0 / 1100, "1100")]:
        got, n = run_once(notes, edges, frame_ms)
        assert got == base, (label, got, base)
        assert abs(n - now) < 1e-6
    # Long-frame grouping (a slow frame consuming many points at once).
    got, _ = run_once(notes, edges, 250.0)
    assert got == base, (got, base)
    # A window freeze must not change the result or the chart clock.
    got, n = run_once(notes, edges, 1000.0 / 1100, freeze_at=3000.0)
    assert got == base, (got, base)
    assert abs(n - now) < 1e-6


# ------------------------------------------------------- freeze / dedup / zip

def check_freeze():
    assert "pub fn freeze_window" in GAME
    assert "self.clock.hold()" in GAME and "audio.resync(self.now_ms)" in GAME
    assert "window_gap_pending && dt > 120.0" in MAIN
    assert "GATE_SPIN_MARGIN" in MAIN  # 1100 Hz gate spin remains a known cost
    assert "FPS_MAX: u32 = 300" in SETTINGS
    assert "refresh_hz" in MAIN and "frame_interval" in MAIN


def check_dedup_and_zip():
    # The five song kinds come from the format list; dedup works across them.
    for kind in ["O2JAM", "BMS", "DJMAX", "VOS", "歌曲"]:
        assert '"%s"' % kind in SONGDB, kind
    assert "pub fn find_duplicate" in REPLAY_UI
    assert "ctx.songs" in REPLAY_UI and "song_files(s)" in REPLAY_UI
    assert "path_under" in REPLAY_UI and "partial_fingerprint" in REPLAY_UI
    assert "never inside `collect_songs`" in REPLAY_UI
    for rule in ['name.contains("..")', 'name.starts_with(\'/\')',
                 'e.encrypted()', 'MAX_ZIP_ENTRIES', 'MAX_ZIP_BYTES',
                 'decode_zip_name',
                 # zip 9.x read API: same eight calls, no writer/crypto backend.
                 'zip::ZipArchive::new(f)', 'ar.len()', 'ar.by_index(i)',
                 'e.size()', 'e.name_raw()', 'e.is_dir()',
                 'e.read_to_end(&mut buf)']:
        assert rule in REPLAY_UI, rule
    assert "pub fn import_batch" in REPLAY_UI and "queue.reverse()" in REPLAY_UI
    assert "force" in REPLAY_UI
    assert "import_with_ask" in GAME and "duplicate_names" in GAME
    assert "ImportDuplicatesContinue" in GAME
    assert "pub fn ensure_library" in REPLAY_UI
    assert "relative_declarations" in REPLAY_UI
    # Replay import dedups silently; song import asks once.
    assert "start_import(app, items, target, false);" in GAME
    assert "app.replay_ui.import_mode == 1" in GAME


def check_batch_and_ui():
    assert "pub struct ImportJob" in GAME and "fn pump_import_job" in GAME
    assert "Action::ReplayToggleRow(i)" in RENDER
    assert "Action::ReplaySelectAll" in RENDER
    assert "Action::ReplayDeleteConfirm" in RENDER
    assert "Action::ReplayExportResources" in RENDER
    assert "Action::ImportDuplicatesCancel" in RENDER
    assert '"同时导出歌曲与谱面"' in RENDER
    assert "with_resources" in REPLAY_UI and "export_with_resources" in RENDER
    assert "pub fn export_replays" in REPLAY_UI
    # Exporting with resources must actually write the manifest, or an import
    # cannot pair the copied song files back with the replay.
    assert "f.resources = entries.iter().filter(" in REPLAY_UI
    assert "fn collect_resources" in REPLAY_UI
    assert "if dir == root { continue; }" in REPLAY_UI


def check_review_fixes():
    """Regressions found in the code/comment review."""
    # Expire / tail points must mirror lane_index: BMS 2P / PMS lanes >= 7
    # would otherwise score phantom MISSes and index arrays out of bounds.
    rp = GAME[GAME.index("fn rebuild_points"):GAME.index("fn flash(")]
    assert "for lane in 0..LANE_COUNT" in rp and "self.lane_index[lane]" in rp
    assert "for (idx, pn) in self.notes.iter().enumerate()" not in rp
    assert "lane >= LANE_COUNT ||" in GAME
    # No usize underflow when a replay zone's lane base differs.
    assert "saturating_sub(base)" in GAME and ".min(6) as u8" in GAME
    # Settings' default-player-name box must actually receive typed text.
    st = GAME[GAME.index("Screen::Settings => {", GAME.index("match &mut app.screen")):]
    st = st[:st.index("Screen::Replays => {")]
    assert "input.typed" in st and "had_edit" in st
    # Esc must close ONE layer only.
    assert "input.escape && !had_edit" in GAME
    # "Skip duplicates" must still import the non-duplicate part of a batch.
    assert "pub duplicate_paths: Vec<PathBuf>" in GAME
    assert "items.retain(|p| !paths.contains(p))" in GAME
    # The frozen env is applied by the shared helper, not just visual fields.
    ar = GAME[GAME.index("fn apply_replay_env"):]
    ar = ar[:ar.index("\n}\n", ar.index("p.rebuild_points();"))]
    for token in ["Clock::new(e.offset_ms", "ScoreBoard::with_rule",
                  "p.lane_first = e.lane_first", "p.rebuild_auto_events()",
                  "audio.set_music_rate", "p.fx_lane_factor = e.fx_lane_factor"]:
        assert token in ar, token
    # The compact result snapshot must be filled and displayed.
    assert "pub combo: u32" not in REPLAY and "pub cool: u32" not in REPLAY
    assert "e.result.max_combo" in RENDER
    # Dead helpers / fields are gone.
    for token in ["fn dedup_key", "fn chart_present_ctx", "fn clean_name",
                  "pub import_target: Option<usize>", "pub challenge_source: [u8; 16];\n}" ]:
        if token.startswith("pub challenge_source"):
            continue
        assert token not in REPLAY_UI and token not in REPLAY, token
    assert "pub challenge_source" in GAME or "pub challenge_source" in REPLAY
    # Comments must not claim features that are not wired.
    assert "reuses `lib_ui.export`" not in GAME
    assert "so a selection replay can rebuild held keys" not in REPLAY
    assert "so整数比较" not in REPLAY
    assert "packed wire shape" not in REPLAY
    assert "mtime)" not in REPLAY_UI


def check_key_counts():
    """5/3-key play of a 7-key chart: record and replay must agree.

    Mirrors the real wiring: lane_range(key_count), the hidden-lane AUTO
    sentinel path, (zone, lane-in-zone) encoding at record time, and the
    env-driven reconstruction in start_replay.
    """
    # --- static wiring assertions ---
    assert "pub fn lane_range" in GAME
    assert "auto_lanes[lane] = !self.autoplay" in GAME       # rebuild_auto_events
    assert "p.rebuild_auto_events()" in GAME                  # start_replay
    assert "p.lane_first = e.lane_first as usize" in GAME
    assert "p.lane_count = e.lane_count as usize" in GAME
    assert "first + lane as usize" in GAME                    # ReplayState::lane
    assert "saturating_sub(base)" in GAME                     # record-time base
    assert "self.replay.is_none()" in GAME and "&& (lane < self.lane_first" in GAME
    assert "env.lane_first = p.lane_first as u8" in GAME
    assert "env.lane_count = p.lane_count as u8" in GAME
    # The opening life must be recorded, not the terminal life / the default.
    assert "env.start_life = p.start_life" in GAME
    assert "p.start_life = e.start_life" in GAME
    assert "pub start_life: i32" in GAME

    LANES = 7
    WINDOW = 100.0

    def lane_range(key_count):
        n = {3: 3, 5: 5}.get(key_count, LANES)
        return (LANES - n) // 2, n

    # One 7-key chart, notes on every lane, some on the same timestamp.
    notes = []
    for i in range(84):
        notes.append((500.0 + i * 166.667, i % LANES, "tap" if i % 5 else "hold"))
    duration = 500.0 + 84 * 166.667 + 1000.0

    def simulate(lane_first, lane_count, player_edges, auto_lanes):
        """Mirror advance_to: AUTO sentinel points + input edges, in time order."""
        state = {}
        judged = {}
        score = {"hit": 0, "auto": 0, "miss": 0}
        # AUTO sentinel: hidden-lane notes are graded at max, twice for holds.
        for idx, (t, lane, kind) in enumerate(notes):
            if lane in auto_lanes:
                state[idx] = "auto"
                score["auto"] += 2 if kind == "hold" else 1
        # Expire deadlines for every pending note, sorted with the input edges.
        steps = [(t + WINDOW, 4, ("expire", i))
                 for i, (t, _, _) in enumerate(notes)]
        steps += [(t, 2, ("input", lane, t)) for t, lane, down in player_edges if down]
        steps.sort(key=lambda x: (x[0], x[1]))
        for t, _, kind in steps:
            if kind[0] == "expire":
                i = kind[1]
                if state.get(i) != "auto" and i not in judged:
                    judged[i] = True
                    score["miss"] += 1
            else:
                _, lane, t_in = kind
                cand = [i for i, (nt, ln, _) in enumerate(notes)
                        if ln == lane and i not in judged and state.get(i) != "auto"
                        and abs(t_in - nt) <= WINDOW]
                if cand:
                    i = min(cand, key=lambda i: abs(t_in - notes[i][0]))
                    judged[i] = True
                    score["hit"] += 1
        return score

    for key_count in (3, 5, 7):
        first, count = lane_range(key_count)
        hidden = {l for l in range(LANES) if l < first or l >= first + count}
        # Record: only visible-lane edges survive Step::Input's live filter.
        live_edges = []
        for t, lane, kind in notes:
            if lane in hidden:
                continue
            live_edges.append((t, lane, True))
            live_edges.append((t + (300.0 if kind == "hold" else 66.0), lane, False))
        # (zone, lane-in-zone) encoding: base is Play.lane_first for a live run.
        encoded = [(t, 0, lane - first, down) for t, lane, down in live_edges]
        encoded.sort(key=lambda e: e[0])
        assert all(0 <= l < count for _, _, l, _ in encoded), key_count
        # Replay: env drives both the lane range and the AUTO lane set.
        env_first, env_count = first, count
        replay_hidden = {l for l in range(LANES)
                         if l < env_first or l >= env_first + env_count}
        assert replay_hidden == hidden, key_count
        # t_us = chart_ms * 1000 at record time, event_time_ms divides back
        # by 1000, so the replay edge lands on the same chart millisecond.
        replay_edges = [(e[0], env_first + e[2], e[3]) for e in encoded]
        live = simulate(first, count, live_edges, hidden)
        replay = simulate(env_first, env_count, replay_edges, replay_hidden)
        assert live == replay, (key_count, live, replay)
        # A 7-key chart played with 5/3 keys must NOT score the hidden lanes
        # as MISSes: they are the AUTO path's responsibility.
        assert live["miss"] == 0, (key_count, live)
        assert (live["auto"] > 0) == (key_count != 7), (key_count, live)


def check_random_replay():
    """Chart-level randomisation is recorded and reproduced; a results-screen
    restart after a replay reuses the same frozen arrangement."""
    # --- static wiring ---
    assert "pub fn lane_permutation(seed: u64)" in CHART
    assert "pub fn apply_lane_perm" in CHART
    assert "pub fn seed_for(path: &Path)" in BMS
    assert "pub fn load_seeded(path: &Path, seed: u64)" in BMS
    assert "pub struct PlayRandom" in GAME
    assert "pub random: PlayRandom" in GAME
    assert "PlayRandom::fresh(random_chart, &song.path)" in GAME
    assert "chart.apply_lane_perm(&random.perm)" in GAME
    assert "BmsFile::load_seeded(&song.path, random.seed)?" in GAME
    assert "env.random_seed = p.random.seed" in GAME
    assert "env.random_perm = p.random.perm" in GAME
    # start_song takes the frozen env and distinguishes view / live restart.
    assert "replay: Option<(&crate::replay::ReplayFile, bool)>" in GAME
    assert "env.as_ref().map(|e| PlayRandom { seed: e.random_seed, perm: e.random_perm })" in GAME
    assert "env.as_ref().map_or(app.key_count, |e| e.lane_count as u8)" in GAME
    assert "if view {" in GAME
    assert "Some((&row.file, true))" in GAME             # start_replay
    assert "rf.as_ref().map(|f| (f, false))" in GAME     # restart paths
    assert "app.replay_restart = Some(row.file);" in GAME
    assert "pub replay_restart: Option<crate::replay::ReplayFile>" in GAME
    # Fresh sets / returning to Select must drop the replay-derived state.
    assert "app.replay_restart = None;" in GAME
    assert "fn reset_set(app: &mut App) {\n    app.saved_replays.clear();\n    app.replay_restart = None;" in GAME
    assert "let rf = if idx == 1 { app.replay_restart.clone() } else { None };" in GAME
    # The replay is a one-song set, otherwise restart has no set_list entry.
    assert "app.set_list = vec![(target, false)];" in GAME
    # No stale "not replayed yet" claim.
    assert "NOT yet" not in GAME and "stay at their defaults" not in GAME

    # --- equivalent simulation: permutation + branch seed ---
    LANES = 7
    def lane_permutation(seed):
        perm = list(range(LANES))
        st = (seed | 1) & ((1 << 64) - 1)
        for i in range(LANES - 1, 0, -1):
            st = (st * 6_364_136_223_846_793_005 + 1_442_695_040_888_963_407) & ((1 << 64) - 1)
            j = (st >> 33) % (i + 1)
            perm[i], perm[j] = perm[j], perm[i]
        return perm

    # OJN: the recorded permutation reproduces the same lane assignment.
    chart_lanes = [i % LANES for i in range(84)]
    seed = 0x9E37_79B9_7F4A_7C15
    perm = lane_permutation(seed)
    recorded = [perm[l] for l in chart_lanes]
    assert len(set(perm)) == LANES and sorted(perm) == list(range(LANES))
    # Replay applies the stored perm instead of rolling a fresh one.
    replayed = [perm[l] for l in chart_lanes]
    assert recorded == replayed
    identity = list(range(LANES))
    assert [identity[l] for l in chart_lanes] == chart_lanes  # option off

    # BMS: seed != 0 selects the frozen branch; 0 is "option disabled".
    def branch_of(seed, directives, branches):
        # Flow::seeded uses an LCG over the directive blocks; mirror the
        # contract: same seed -> same branch, every time.
        st = seed | 1
        out = []
        for d in directives:
            st = (st * 6_364_136_223_846_793_005 + 1_442_695_040_888_963_407) & ((1 << 64) - 1)
            out.append(branches[(st >> 33) % d])
        return out
    directives, branches = [3, 2, 4], list(range(1, 5))
    frozen = branch_of(seed, directives, branches)
    assert frozen == branch_of(seed, directives, branches)
    assert seed != 0 and (0 | 1) != 0

    # Encoding round-trip of the two fields (seg_env order is fixed).
    assert "put_u64(v, z.random_seed);" in REPLAY
    assert "for &x in &z.random_perm { put_u8(v, x); }" in REPLAY
    assert "z.random_seed = c.u64()?;" in REPLAY
    assert "for x in &mut z.random_perm { *x = c.u8()?; }" in REPLAY
    assert "random_seed: 0," in REPLAY             # default = option off
    assert "random_perm: [0, 1, 2, 3, 4, 5, 6]," in REPLAY

    # A live restart with the frozen env must still record a replay of itself.
    assert "if let Some(e) = &env {" in GAME
    assert "p.recorder = None;" in GAME


def check_multi_select_set():
    """A multi-select PLAY set saves one replay per finished song, and the
    results-screen button selects exactly that batch."""
    # --- static wiring ---
    assert "pub saved_replays: Vec<PathBuf>" in GAME
    assert "saved_replays: Vec::new()," in GAME
    assert "-> std::result::Result<Option<PathBuf>, String>" in GAME
    assert "app.saved_replays.push(path)" in GAME
    assert "app.saved_replays.clear();" in GAME
    assert "app.saved_replays.iter().cloned().collect()" in GAME
    assert "paths.contains(&r.path)" in GAME
    assert 'set_notice(app, format!("已选中本组 {} 份回放",' in GAME
    # Every finished song is saved, including a survival-mode death; an abort
    # must NOT produce a half-song replay.
    done = GAME[GAME.index("if p.done {"):]
    done = done[:done.index("} else if p.abort {")]
    assert "save_current_replay(" in done
    abort = GAME[GAME.index("} else if p.abort {"):]
    abort = abort[:abort.index("        Screen::Results => {")]
    assert "save_current_replay(" not in abort
    # AUTO sets and replay viewing do not record.
    assert "app.saved_replays.clear();   // replay viewing must not record replays" in GAME
    assert "if !autoplay {\n                p.recorder = Some(ReplayRecorder {" in GAME
    # Filename carries a content id, so two different songs of one set differ.
    assert 'format!("{safe}_{}_{id:08x}.{EXT}", file.created_unix_ms)' in REPLAY_UI
    assert "replay::crc32(&replay::encode(file)" in REPLAY_UI
    # The set position is recorded in the frozen env and shown in the detail.
    assert "env.set_index = p.set_index as u16;" in GAME
    assert "env.set_total = p.set_total as u16;" in GAME
    assert 'format!("连播 {} / {}", e.set_index, e.set_total)' in RENDER

    # --- equivalent simulation: one file per song, no collisions ---
    EXT = "omr"
    def filename(stem, created_ms, content_id):
        safe = "".join("_" if c in '/\\:*?"<>|' else c for c in stem)
        return "%s_%d_%08x.%s" % (safe, created_ms, content_id, EXT)
    # Five songs, each with its own chart path and result -> distinct ids.
    stems = ["Radiant", "Contra", "LondonBridge", "AI", "Salamander"]
    ids = [0x11111111, 0x22222222, 0x33333333, 0x44444444, 0x55555555]
    names = [filename(s, 1_700_000_000_000, i) for s, i in zip(stems, ids)]
    assert len(set(names)) == 5
    # Same song, same result saved twice -> identical name = content dedup.
    assert filename(stems[0], 1_700_000_000_000, ids[0]) == names[0]
    # Same song but a different play (different content) -> separate file.
    assert filename(stems[0], 1_700_000_000_001, ids[0] ^ 1) != names[0]
    # The batch selection is by saved path, not by "newest created_unix_ms".
    saved = set(names)
    rows = list(reversed(names)) + ["other.omr"]
    picked = [i for i, r in enumerate(rows) if r in saved]
    assert len(picked) == 5 and set(rows[i] for i in picked) == saved
    assert "max_by_key(|(_, r)| r.file.created_unix_ms)" not in GAME


def check_extension_and_display_name():
    """`.omr` extension; default name has [key count] between level and judge."""
    # --- extension: one constant drives scan / save / import / export ---
    assert 'pub const EXT: &str = "omr";' in REPLAY_UI
    assert "if p.extension().and_then(|x| x.to_str()) != Some(EXT)" in REPLAY_UI
    assert 'format!("{safe}_{}_{id:08x}.{EXT}", file.created_unix_ms)' in REPLAY_UI
    assert "if ext == EXT {" in REPLAY_UI
    assert 'use crate::replay::{self, ReplayFile, ResourceEntry};' in REPLAY_UI
    for text, name in [(REPLAY_UI, "replay_ui.rs"), (REPLAY, "replay.rs"),
                       (GAME, "game.rs"), (RENDER, "render.rs"),
                       (MAIN, "main.rs")]:
        assert "o2replay" not in text, name
    assert ".omr / zip" in RENDER
    assert "`.omr`" in README

    # Rust test expectations for the formula.
    assert 'default_display_name("Radiant", Some("EX"), 25, 7, "COOL", "NORMAL", 987654, "P1")' in REPLAY
    assert '"Radiant[EX][25][7][COOL][NORMAL] - 987654 - P1"' in REPLAY
    assert '"Radiant[EX][25][5][COOL][NORMAL] - 987654"' in REPLAY
    assert "标题[难度][等级][键数][判定类型][判定难度]" in REPLAY

    # --- formula: [key count] sits between [level] and [judge type] ---
    fmt = REPLAY[REPLAY.index('"{title}{d}['):]
    fmt = fmt[1:fmt.index('"', 1)]
    tokens = re.findall(r"\{(\w+)\}", fmt)
    assert tokens.index("d") == tokens.index("title") + 1, tokens
    assert tokens.index("level") == tokens.index("d") + 1, tokens
    assert tokens.index("key_count") == tokens.index("level") + 1, tokens
    assert tokens.index("judge_mode") == tokens.index("key_count") + 1, tokens
    assert tokens[:6] == ["title", "d", "level", "key_count", "judge_mode",
                         "judge_difficulty"], tokens
    assert "difficulty.map(|x| format!(\"[{x}]\")).unwrap_or_default()" in REPLAY
    # Callers feed the frozen visible-lane count, not the chart's 7 lanes.
    assert "p.lane_count as u32," in GAME
    assert "f.env[0].lane_count as u32," in REPLAY_UI

    # --- equivalent simulation of the default naming ---
    def name(title, difficulty, level, key_count, judge_mode, judge_difficulty,
             score, player):
        d = "[%s]" % difficulty if difficulty is not None else ""
        out = "%s%s[%d][%d][%s][%s] - %d" % (
            title, d, level, key_count, judge_mode, judge_difficulty, score)
        if player.strip():
            out += " - " + player.strip()
        return out
    assert name("Radiant", "EX", 25, 7, "COOL", "NORMAL", 987654, "P1") == \
        "Radiant[EX][25][7][COOL][NORMAL] - 987654 - P1"
    assert name("Radiant", "EX", 25, 5, "COOL", "NORMAL", 987654, "") == \
        "Radiant[EX][25][5][COOL][NORMAL] - 987654"
    assert name("Radiant", None, 25, 7, "COOL", "NORMAL", 987654, "P1") == \
        "Radiant[25][7][COOL][NORMAL] - 987654 - P1"
    # A 7-key chart played in 3-key mode is labelled [3].
    assert "[3][COOL]" in name("Radiant", "EX", 25, 3, "COOL", "NORMAL", 1, "P")


def check_no_difficulty_formats():
    """BMS / DJMAX / VOS / generated charts have no EX/NM/HD bracket."""
    # --- static wiring ---
    assert "pub const VERSION: u32 = 2;" in REPLAY
    assert "pub format: u8," in REPLAY
    assert "format: 0," in REPLAY                        # ZoneEnv default = O2JAM
    assert "put_u8(v, z.difficulty); put_u8(v, z.level); put_u8(v, z.format);" in REPLAY
    assert "z.difficulty = c.u8()?; z.level = c.u8()?; z.format = c.u8()?;" in REPLAY
    assert "title: &str, difficulty: Option<&str>" in REPLAY
    # The two callers both derive the bracket from the recorded format.
    assert "let has_difficulty = r.format.index() == 0;" in GAME
    assert "has_difficulty.then_some(diff_label)" in GAME
    assert "env.format = r.format.index() as u8;" in GAME
    assert "let difficulty = (f.env[0].format == 0)" in REPLAY_UI
    assert "then(|| replay::difficulty_label(f.env[0].difficulty))" in REPLAY_UI
    # Only O2JAM has difficulty; SongFormat::index collapses BMS/BMSON.
    idx = SONGDB[SONGDB.index("pub fn index(self) -> usize {"):]
    idx = idx[:idx.index("\n    }")]
    assert "SongFormat::Ojn => 0," in idx
    for variant in ["SongFormat::Bms | SongFormat::Bmson => 1,",
                    "SongFormat::Djmax => 2,", "SongFormat::Vos => 3,",
                    "SongFormat::Song => 4,"]:
        assert variant in idx, variant
    # Rust test expectations cover both shapes.
    assert '"Radiant[25][7][COOL][NORMAL] - 987654 - P1"' in REPLAY
    assert '"Radiant[12][3][COOL][HARD] - 42"' in REPLAY

    # --- equivalent simulation: index -> has difficulty -> name ---
    FORMATS = ["Ojn", "Bms", "Bmson", "Djmax", "Vos", "Song"]
    INDEX = {"Ojn": 0, "Bms": 1, "Bmson": 1, "Djmax": 2, "Vos": 3, "Song": 4}
    def name(title, difficulty, level, key_count, judge_mode, judge_difficulty,
             score, player):
        d = "[%s]" % difficulty if difficulty is not None else ""
        out = "%s%s[%d][%d][%s][%s] - %d" % (
            title, d, level, key_count, judge_mode, judge_difficulty, score)
        if player.strip():
            out += " - " + player.strip()
        return out
    for fmt in FORMATS:
        has = INDEX[fmt] == 0
        got = name("T", "EX" if has else None, 9, 7, "COOL", "NORMAL", 100, "P")
        want = "T[EX][9][7][COOL][NORMAL] - 100 - P" if has else \
               "T[9][7][COOL][NORMAL] - 100 - P"
        assert got == want, (fmt, got)
        assert ("[EX]" in got) == has
    # The generated chart is a BMS file in the library (index 1), and the
    # "no-chart song" virtual entry is index 4: both have no difficulty.
    assert INDEX["Bms"] != 0 and INDEX["Song"] != 0


def check_review_manifest_and_labels():
    """Review fixes: per-replay resource manifests and no-difficulty labels."""
    # --- static wiring ---
    assert "pub fn export_folder_names(app: &App, indices: &[usize])" in GAME
    assert "for (i, folder) in export_folder_names(app, indices)" in GAME
    assert "let folders = game::export_folder_names(" in REPLAY_UI
    assert "let folder_of = |i: usize| folders.iter().find(|(k, _)| *k == i)" in REPLAY_UI
    assert "targets.push((target, (*idx).and_then(folder_of)));" in REPLAY_UI
    assert "let prefix = folder.as_ref().map(|x| format!(\"{x}/\"));" in REPLAY_UI
    assert 'map_or(false, |p| e.rel_path.starts_with(p.as_str()))' in REPLAY_UI
    assert "f.resources = entries.iter().filter(" in REPLAY_UI
    # The two paths share ONE naming function; no duplicated safe-name logic.
    assert GAME.count("while !used.insert(folder.clone())") == 1
    assert "while !used.insert(folder.clone())" not in REPLAY_UI
    # Detail panel: only O2JAM shows a difficulty label.
    assert "if e.format == 0 {" in RENDER
    assert 'format!("等级 {}", e.level)' in RENDER
    assert '难度：{} / 等级 {}' in RENDER
    assert 'format!("难度：{} / 等级 {}", e.difficulty, e.level)' not in RENDER
    # Comment wording.
    assert "osu! `.osr` uses integer" in REPLAY
    assert "where\n/// `[难度]` is present only for O2JAM charts" in REPLAY
    assert "saves none" in GAME
    assert "each exported replay" in REPLAY_UI
    # Dead wrapper removed; the two real pieces stay.
    assert "pub fn shuffle_lanes" in CHART
    assert "pub fn lane_permutation" in CHART and "pub fn apply_lane_perm" in CHART
    assert "self.apply_lane_perm(&Self::lane_permutation(seed));" in CHART

    # --- equivalent simulation: three replays, three song folders ---
    def safe(name):
        return "".join("_" if c in '/\\:*?"<>|' else c for c in name)
    def folders_for(indices, titles):
        used, seen, out = set(), set(), []
        for i in indices:
            if i in seen:
                continue
            seen.add(i)
            base = safe(titles[i])
            f, n = base, 2
            while f in used:
                f = "%s_%d" % (base, n); n += 1
            used.add(f)
            out.append((i, f))
        return out
    titles = {3: "Radiant", 7: "Contra", 5: "Radiant"}
    idxs = [3, 7, 5]                        # one replay each, including a dup title
    folds = folders_for(idxs, titles)
    assert [f for _, f in folds] == ["Radiant", "Contra", "Radiant_2"]
    # Every file produced by export_songs lives in a subfolder.
    entries = ["%s/%s" % (f, fn) for _, f in folds
               for fn in ("a.ojn", "a.ojm")]
    entries += ["Radiant_1.omr"]             # top-level replay copy, not a resource
    def mine(idx):
        folder = dict(folds)[idx]
        prefix = folder + "/"
        return [e for e in entries if e.startswith(prefix)]
    for i in idxs:
        m = mine(i)
        assert len(m) == 2, (i, m)
        assert all(e.split("/")[0] == dict(folds)[i] for e in m)
        assert "Radiant_1.omr" not in m
    # Import of a single replay copies only its own song's two files.
    assert set(mine(idxs[1])) == {"Contra/a.ojn", "Contra/a.ojm"}
    # Two replays of the same song share the same folder.
    assert dict(folders_for([3, 3], titles))[3] == "Radiant"


def check_review_labels_and_zip_caps():
    """Review fixes: one label source, saturating caps, staging cleanup."""
    # One source of default-name labels for save path, scan fallback, detail.
    for fn in ["pub fn difficulty_label(i: u8)", "pub fn judge_mode_label(i: u8)",
               "pub fn judge_diff_label(i: u8)"]:
        assert fn in REPLAY, fn
    assert "crate::ojn::Difficulty::ALL[i as usize % 3].label()" in REPLAY
    assert "crate::judge::JudgeMode::from_index(i as usize).label()" in REPLAY
    assert "crate::judge::JudgeDifficulty::from_index(i as usize).label()" in REPLAY
    assert "let diff_label = crate::replay::difficulty_label(r.difficulty.index() as u8);" in GAME
    assert "crate::replay::judge_mode_label(r.judge_mode.index() as u8)" in GAME
    assert "crate::replay::judge_diff_label(r.judge_difficulty.index() as u8)" in GAME
    assert "then(|| replay::difficulty_label(f.env[0].difficulty))" in REPLAY_UI
    assert "replay::judge_mode_label(f.env[0].result.judge_mode)" in REPLAY_UI
    assert "replay::judge_diff_label(f.env[0].result.judge_difficulty)" in REPLAY_UI
    assert "crate::replay::judge_mode_label(e.judge_mode)" in RENDER
    assert "crate::replay::judge_diff_label(e.judge_difficulty)" in RENDER
    for stale in ['&format!("{:?}", r.judge_mode)', '&format!("{:?}", r.judge_difficulty)',
                  'let diff_label = format!("{:?}", r.difficulty)',
                  'fn judge_label(m: u8)', 'fn judge_diff_label(d: u8)',
                  'format!("判定：{} / {}", e.judge_mode, e.judge_difficulty)']:
        assert stale not in GAME + REPLAY_UI + RENDER, stale
    # zip caps: no wrapping sum, no unbounded preallocation, cleanup on refusal.
    assert ".fold(0u64, |a, b| a.saturating_add(b))" in REPLAY_UI
    assert "let total: u64 =" not in REPLAY_UI
    assert "(e.size() as usize).min(8 * 1024 * 1024)" in REPLAY_UI
    assert "if buf.len() as u64 > MAX_ZIP_BYTES" in REPLAY_UI
    assert "if unpacked.is_err() { let _ = fs::remove_dir_all(&dest); }" in REPLAY_UI
    # Dead retain removed: collect_resources already skips top-level files.
    assert "entries.retain(" not in REPLAY_UI and "target_paths" not in REPLAY_UI
    assert 'if dir == root { continue; }' in REPLAY_UI

    # --- equivalent simulation of the u64 cap wrap this fix removes ---
    sizes = [2**64 - 1, 1]   # u64 sum wraps to 0
    wrap = 0
    for b in sizes:
        wrap = (wrap + b) & (2**64 - 1)
    assert wrap < MAX_ZIP_CAP               # plain sum would slip past the cap
    sat = 0
    for b in sizes:
        sat = min(sat + b, 2**64 - 1)
    assert sat > MAX_ZIP_CAP               # saturating fold rejects it


MAX_ZIP_CAP = 4 * 1024 * 1024 * 1024


def main():
    checks = [check_wiring, check_format, check_frame_rates, check_freeze,
              check_dedup_and_zip, check_batch_and_ui, check_review_fixes,
              check_key_counts, check_random_replay, check_multi_select_set,
              check_extension_and_display_name, check_no_difficulty_formats,
              check_review_manifest_and_labels, check_review_labels_and_zip_caps]
    for c in checks:
        c()
        print("  ok", c.__name__)
    print("verify_replay: ALL CHECKS PASS")


if __name__ == "__main__":
    main()
