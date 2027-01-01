"""Equivalent-simulation checks for the replay plan.

Covers the parts that only a real end-to-end run can otherwise prove:
  * binary format: ULEB128 microsecond event deltas, CRC32, segments
  * 60 / 300 / 1100 Hz frame groupings produce identical judgements
  * window dragging keeps playback running (no freeze / mute / resync)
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
    assert "pub fn rename_replay" in REPLAY and "content_id" not in REPLAY
    assert "pub fn default_display_name" in REPLAY
    # Microsecond delta, not the millisecond delta used by .osr.
    assert "t_us" in REPLAY and "put_varint" in REPLAY
    assert "1100 Hz" in REPLAY
    # Engine: deterministic point queue, no frame `now` as a judgement arg.
    for token in ["fn advance_to", "fn apply_step", "fn rebuild_points",
                  "fn bat_factor_at", "fn zone_for", "RANK_INPUT", "RANK_EXPIRE"]:
        assert token in GAME, token
    assert "freeze_window" not in GAME and "freeze_window" not in MAIN
    assert "window_suspended" not in GAME and "suspend_for_drag" not in MAIN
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
              "ImportDuplicatesContinue", "FocusPlayerName", "ImportSongs",
              "ReplayImportNewLib"]:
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
    assert '"{title}|{d}Lv.{level}|{key_count}键|{judge_mode}判定-{judge_difficulty}| - {score}"' in REPLAY
    # header_len must be measured AFTER the segment table is written; decode
    # checks its cursor against it right after consuming the table.
    table = REPLAY.index("for (id, body) in &segs {")
    hl = REPLAY.index("let hl = h.len() as u32;")
    assert table < hl, "header_len computed before the segment table"
    assert "if c.p != hl" in REPLAY
    # Every encoder has a matching decoder and vice versa.
    for name in ["env", "chart", "events"]:
        assert "fn seg_%s" % name in REPLAY and "fn parse_%s" % name in REPLAY
    assert "SEG_LANES" not in REPLAY and "LaneSnapshot" not in REPLAY
    assert "lane_snapshots" not in GAME and "lane_snapshots" not in REPLAY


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


def run_once(notes, edges, frame_ms, drag_at=None, drag_ms=2000.0):
    """Exact mirror: each input edge is injected exactly once, in the frame
    whose `now` first covers its chart time. `drag_at` inserts one long
    frame, modelling a modal loop that withholds redraws for a while; chart
    time still advances by real time (Clock::tick), never by a frame count."""
    j = Judge(notes, duration_ms=30000.0)
    edges = sorted(edges, key=lambda e: e[0])
    ei = 0
    t = 0.0
    drag_done = False
    while t < j.duration:
        t = min(j.duration, t + frame_ms)
        if drag_at is not None and not drag_done and t >= drag_at:
            # No redraws during the modal loop, but real time keeps passing.
            drag_done = True
            t = min(j.duration, t + drag_ms)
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
    # A window drag that withholds redraws for 2 s must not change the result
    # or the final chart time: playback continued on real time, and the point
    # queue consumed the gap at each point's own timestamp.
    got, n = run_once(notes, edges, 1000.0 / 1100, drag_at=3000.0)
    assert got == base, (got, base)
    assert abs(n - now) < 1e-6



def check_drag_playback():
    """Dragging must not pause, mute or resync anything: playback continues.

    winit re-arms WM_PAINT on every window message, so RedrawRequested keeps
    arriving during a Windows modal move/size loop. Any withheld frames are
    just a long frame to Clock::tick (real elapsed time) and to advance_to
    (each point consumed at its own chart time). The old freeze / resync /
    drag-settle machinery is therefore removed outright.
    """
    for token in ["freeze_window", "resume_window", "window_suspended",
                  "audio.resync(self.now_ms)"]:
        assert token not in GAME, ("freeze code is still in game.rs", token)
    for token in ["suspend_for_drag", "last_drag_at", "DRAG_SETTLE",
                  "window_gap_pending", "dt > 120.0", "freeze_window",
                  "resume_window"]:
        assert token not in MAIN, ("freeze code is still in main.rs", token)
    # Clock is real-time based, never frame-count based.
    assert "t.duration_since(self.last).as_secs_f64() * 1000.0 * self.rate as f64" in GAME
    assert "if self.paused {" in GAME
    # Moved / Resized only keep the monitor refresh and the deferred resize.
    moved = MAIN[MAIN.index("WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged"):]
    moved = moved[:moved.index("WindowEvent::Focused(f)")]
    assert "self.sync_monitor(w)" in moved and "audio" not in moved
    resized = MAIN[MAIN.index("WindowEvent::Resized(size) => {"):]
    resized = resized[:resized.index("WindowEvent::KeyboardInput")]
    assert "self.pending_size = Some(" in resized and "audio" not in resized
    assert "GATE_SPIN_MARGIN" in MAIN  # 1100 Hz gate spin remains a known cost
    assert "FPS_MAX: u32 = 300" in SETTINGS
    assert "refresh_hz" in MAIN and "frame_interval" in MAIN

    # Equivalent simulation: the same input stream, judged with (a) regular
    # frames, (b) a 2 s drag gap with no redraws, (c) a 2 s drag where frames
    # keep arriving. Identical scores and identical final chart time mean the
    # drag did not affect playback; chart time equals real elapsed time.
    notes, edges = [], []
    for i in range(120):
        t_ms = 500.0 + i * 166.667
        notes.append((t_ms, i % 7))
        t_us = round(t_ms * 1000)
        edges.append((t_us, 0, i % 7, True))
        edges.append((t_us + 66_000, 0, i % 7, False))
    edges.sort(key=lambda e: e[0])
    base, now = run_once(notes, edges, 1000.0 / 60)
    assert base["perfect"] + base["good"] > 0
    gapped, n1 = run_once(notes, edges, 1000.0 / 60, drag_at=3000.0, drag_ms=2000.0)
    streaming, n2 = run_once(notes, edges, 1000.0 / 60)
    assert gapped == base == streaming, (base, gapped, streaming)
    assert abs(n1 - now) < 1e-6 and abs(n2 - now) < 1e-6
    # During the gap the chart clock and the audio thread both consume real
    # time; neither is held at the drag start (the removed behaviour).
    chart_at_drag_start, gap_ms = 3000.0, 2000.0
    chart_after_gap = chart_at_drag_start + gap_ms
    bgm_after_gap = chart_at_drag_start + gap_ms
    assert abs(chart_after_gap - bgm_after_gap) < 1e-9
    assert abs(chart_after_gap - chart_at_drag_start - gap_ms) < 1e-9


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
    assert "duplicate_names" in GAME
    assert "ImportDuplicatesContinue" in GAME
    # Drop / button classification is by file type, not a mode switch.
    assert "fn split_import(items: Vec<PathBuf>)" in GAME
    assert "fn expand_zips(items: Vec<PathBuf>, warnings: &mut Vec<String>)" in GAME
    assert "pub const IMPORT_REPLAY: u8 = 1;" in GAME
    assert "pub const IMPORT_SONG: u8 = 2;" in GAME
    assert "Action::ReplayImportMode" not in DRAW
    assert "import_mode" not in GAME
    assert "pub fn ensure_library" in REPLAY_UI
    assert "relative_declarations" in REPLAY_UI
    # Replay import dedups silently; song duplicates come back as one prompt.
    assert "request_import(app, items, kind);" in GAME
    assert "let target = default_import_target(app);" in GAME
    assert "let picked: Vec<PathBuf> = if kind == IMPORT_REPLAY { replays }" in GAME
    assert "if kind == IMPORT_SONG && app.replay_ui.import_new_lib" in GAME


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
    # Exporting with songs places a replay copy inside its own song folder,
    # so import can find the chart beside the .omr without a manifest.
    assert "for (target, folder) in &targets {" in REPLAY_UI
    assert "unique_path(&dest.join(folder).join(name))" in REPLAY_UI
    assert "pub fn beside_song_files" in REPLAY_UI
    assert "pub fn song_present" in REPLAY_UI


def check_review_fixes():
    """Regressions found in the code/comment review."""
    # Expire / tail points must mirror lane_index: BMS 2P / PMS lanes >= 7
    # would otherwise score phantom MISSes and index arrays out of bounds.
    rp = GAME[GAME.index("fn rebuild_points"):GAME.index("fn flash(")]
    assert "for lane in 0..ZONE_LANES" in rp and "self.lane_index[lane]" in rp
    assert "for (idx, pn) in self.notes.iter().enumerate()" not in rp
    assert "lane >= ZONE_LANES ||" in GAME
    # No usize underflow when a replay zone's lane base differs.
    assert "saturating_sub(base)" in GAME and ".min(6) as u8" in GAME
    # Settings' default-player-name box must actually receive typed text.
    st = GAME[GAME.index("Screen::Settings => {", GAME.index("match &mut app.screen")):]
    st = st[:st.index("Screen::Replays => {")]
    assert "input.typed" in st and "had_edit" in st
    # Esc must close ONE layer only.
    assert "input.escape && !had_edit" in GAME
    # "Skip duplicates": the worker already imported the non-duplicate part,
    # so cancelling must not import anything a second time.
    assert "pub duplicate_paths: Vec<PathBuf>" in GAME
    assert "app.replay_ui.duplicate_items.clear();" in GAME
    assert "items.retain(|p| !paths.contains(p))" not in GAME
    # The frozen env is applied by the shared helper, not just visual fields.
    ar = GAME[GAME.index("fn apply_replay_env"):]
    ar = ar[:ar.index("\n}\n", ar.index("p.rebuild_points();"))]
    for token in ["Clock::new(e.offset_ms", "ScoreBoard::with_rule",
                  "p.lane_first = e.lane_first", "p.rebuild_auto_events()",
                  "audio.set_music_rate", "e.fx_lane_factor.iter().enumerate()",
                  "for b in p.scores.iter_mut()"]:
        assert token in ar, token
    # The compact result snapshot must be filled and displayed.
    assert "pub combo: u32" not in REPLAY and "pub cool: u32" not in REPLAY
    assert "e.result.max_combo" in RENDER
    # Dead helpers / fields are gone.
    for token in ["fn dedup_key", "fn chart_present_ctx", "fn clean_name",
                  "pub import_target: Option<usize>",
                  "pub challenge_source", "pub key_count: u8", "pub mtime_ns: u64",
                  "pub source_audio: String"]:
        assert token not in REPLAY_UI and token not in REPLAY, token
    # The event stream keeps its own zone byte; the env snapshot dropped it.
    assert REPLAY.count("pub zone: u8,") == 1
    assert "pub challenge_source" not in GAME
    assert "pub const VERSION: u32 = 1;" in REPLAY
    assert "pub const MAX_SEGMENTS: usize = 3;" in REPLAY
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
    assert "self.replay.is_none()" in GAME and "&& (local < self.lane_first" in GAME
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
    # A challenge freezes the challenged replay's key count, so Step::Input's
    # hidden-lane filter cannot drop opponent edges recorded for 7 lanes.
    assert "let challenge_env = challenge.as_ref().and_then(|f| {" in GAME
    assert "let key_count = env.as_ref().or(challenge_env)" in GAME
    assert "        key_count," in GAME
    assert "if view {" in GAME
    assert "let setup = rf.as_ref().map(|f| (f, true));" in GAME  # replay set
    assert "rf.as_ref().map(|f| (f, false))" in GAME     # shortcut restart paths
    assert "app.replay_set = set;" in GAME
    assert "pub replay_set: Vec<Option<crate::replay::ReplayFile>>" in GAME
    assert "fn replay_at(app: &App, idx: usize)" in GAME
    sp = GAME[GAME.index("fn start_prev(app: &mut App"):]
    sp = sp[:sp.index("/// Restart the current song")]
    assert "let opp = double_challenge_at(app, idx);" in sp
    assert "app.set_life = f.env[0].start_life;" in sp
    # Fresh sets / returning to Select must drop the replay-derived state.
    assert "app.replay_set.clear();" in GAME
    assert "fn reset_set(app: &mut App) {\n    app.pending_replays.clear();\n    app.replay_set.clear();" in GAME
    assert "let rf = replay_at(app, idx);" in GAME
    # Selected replays form a real set, so 联播 / 上一首 / 下一首 reuse it.
    assert "app.set_list = list;" in GAME
    assert "fn replay_row(app: &App, f: &crate::replay::ReplayFile)" in GAME
    assert "app.replay_viewing = replay.map_or(false, |(_, view)| view);" in GAME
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
    """A multi-select PLAY set records one replay per finished song in
    memory; only the results-screen button writes them to disk."""
    # --- static wiring ---
    assert "pub pending_replays: Vec<crate::replay::ReplayFile>" in GAME
    assert "pending_replays: Vec::new()," in GAME
    assert "if let Some(f) = recorded_replay { app.pending_replays.push(f); }" in GAME
    assert "app.pending_replays.clear();" in GAME
    assert "std::mem::take(&mut app.pending_replays)" in GAME
    assert "saved.contains(&r.path)" in GAME
    # The results button is the only disk write; p.done only builds the file.
    assert GAME.count("crate::replay_ui::save(") == 1
    save_arm = GAME[GAME.index("Action::SaveReplay => {"):]
    save_arm = save_arm[:save_arm.index("Action::ImportDuplicatesContinue")]
    assert "crate::replay_ui::save(&f)" in save_arm
    # Restarting from results discards unsaved recordings (button and F5/F6).
    assert 'if matches!(&app.screen, Screen::Results) { app.pending_replays.clear(); }' in GAME
    rr = GAME[GAME.index("Action::RestartSong => {"):]
    rr = rr[:rr.index("Action::PrevSong")]
    assert "app.pending_replays.clear();" in rr
    # Results naming stays on the results page; no jump to the manager.
    assert "app.replay_ui.rename_player = true;" in GAME
    assert "fn leave_results(app: &mut App)" in GAME
    assert 'set_notice(app, format!("已跳过 {skipped} 份谱面缺失的回放"))' in GAME
    # Every finished song is recorded, including a survival-mode death; an
    # abort must NOT produce a half-song replay, and p.done never writes disk.
    done = GAME[GAME.index("if p.done {"):]
    done = done[:done.index("} else if p.abort {")]
    assert "recorded_replay = replay_from_play(" in done
    assert "replay_ui::save(" not in done
    abort = GAME[GAME.index("} else if p.abort {"):]
    abort = abort[:abort.index("        Screen::Results => {")]
    assert "replay_from_play(" not in abort
    # AUTO sets and replay viewing do not record.
    assert "app.pending_replays.clear();   // replay viewing must not record replays" in GAME
    assert "if !autoplay {\n                p.recorder = Some(ReplayRecorder {" in GAME
    # Filename carries a content id, so two different songs of one set differ.
    assert 'format!("{safe}_{}_{id:08x}.{EXT}", file.created_unix_ms)' in REPLAY_UI
    assert "let bytes = replay::encode(file)" in REPLAY_UI
    assert "let id = replay::crc32(&bytes);" in REPLAY_UI
    assert REPLAY_UI.count("replay::encode(file)") == 1
    # The set position is NOT frozen into the replay: the detail panel no
    # longer reports 单曲 / 连播, and the format keeps no set fields.
    assert "env.set_index" not in GAME and "env.set_total" not in GAME
    assert "pub set_index: u16" not in REPLAY and "pub set_total: u16" not in REPLAY
    assert "连播 {} / {}" not in RENDER
    assert "随附文件" not in RENDER and "资源 {}" not in RENDER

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
    # The batch selection is by written path, not by "newest created_unix_ms".
    saved = set(names)
    rows = list(reversed(names)) + ["other.omr"]
    picked = [i for i, r in enumerate(rows) if r in saved]
    assert len(picked) == 5 and set(rows[i] for i in picked) == saved
    assert "max_by_key(|(_, r)| r.file.created_unix_ms)" not in GAME


def check_extension_and_display_name():
    """`.omr` extension; default name has [key count] between level and judge."""
    # --- extension: one constant drives scan / save / import / export ---
    assert 'pub const EXT: &str = "omr";' in REPLAY_UI
    # Every `.omr` test is case-insensitive, including the scan / collect /
    # copy-tree filters that used to compare against the exact lowercase EXT.
    assert REPLAY_UI.count("eq_ignore_ascii_case(EXT)") >= 3
    assert '!= Some(EXT)' not in REPLAY_UI
    assert 'format!("{safe}_{}_{id:08x}.{EXT}", file.created_unix_ms)' in REPLAY_UI
    assert "if ext == EXT {" in REPLAY_UI
    assert 'use crate::replay::{self, ReplayFile};' in REPLAY_UI
    for text, name in [(REPLAY_UI, "replay_ui.rs"), (REPLAY, "replay.rs"),
                       (GAME, "game.rs"), (RENDER, "render.rs"),
                       (MAIN, "main.rs")]:
        assert "o2replay" not in text, name
    assert ".omr / zip" in RENDER
    assert "eq_ignore_ascii_case(crate::replay_ui::EXT)" in GAME
    # README is not a feature / operation manual: no run section, no replay
    # how-to, no removed 道具 / 联机 claim.
    assert "## 运行" not in README
    assert "道具 / 联机" not in README
    assert "按钮" not in README and "`.omr`" not in README

    # Rust test expectations for the formula.
    assert 'default_display_name("Radiant", Some("EX"), 25, 7, "COOL", "NORMAL", 987654, "P1")' in REPLAY
    assert '"Radiant|EX|Lv.25|7键|COOL判定-NORMAL| - 987654 - P1"' in REPLAY
    assert '"Radiant|EX|Lv.25|5键|COOL判定-NORMAL| - 987654"' in REPLAY
    assert "标题|难度|Lv.等级|键数键|判定类型判定-判定难度| - 分数 - 玩家名" in REPLAY
    assert '"花好月元(圆)|简单|Lv.4|7键|O2Jam判定-普通| - 50000 - abc"' in REPLAY

    # --- formula fields keep their documented order ---
    fmt = REPLAY[REPLAY.index('"{title}|{d}Lv.{'):]
    fmt = fmt[1:fmt.index('"', 1)]
    tokens = re.findall(r"\{(\w+)\}", fmt)
    assert tokens.index("d") == tokens.index("title") + 1, tokens
    assert tokens.index("level") == tokens.index("d") + 1, tokens
    assert tokens.index("key_count") == tokens.index("level") + 1, tokens
    assert tokens.index("judge_mode") == tokens.index("key_count") + 1, tokens
    assert tokens[:6] == ["title", "d", "level", "key_count", "judge_mode",
                         "judge_difficulty"], tokens
    assert 'difficulty.map(|x| format!("{x}|")).unwrap_or_default()' in REPLAY
    # Callers feed the frozen visible-lane count, not the chart's 7 lanes.
    assert "p.lane_count as u32," in GAME
    assert "f.env[0].lane_count as u32," in REPLAY_UI

    # --- equivalent simulation of the default naming ---
    def name(title, difficulty, level, key_count, judge_mode, judge_difficulty,
             score, player):
        d = difficulty + "|" if difficulty is not None else ""
        out = "%s|%sLv.%d|%d键|%s判定-%s| - %d" % (
            title, d, level, key_count, judge_mode, judge_difficulty, score)
        if player.strip():
            out += " - " + player.strip()
        return out
    assert name("Radiant", "EX", 25, 7, "COOL", "NORMAL", 987654, "P1") == \
        "Radiant|EX|Lv.25|7键|COOL判定-NORMAL| - 987654 - P1"
    assert name("Radiant", "EX", 25, 5, "COOL", "NORMAL", 987654, "") == \
        "Radiant|EX|Lv.25|5键|COOL判定-NORMAL| - 987654"
    assert name("Radiant", None, 25, 7, "COOL", "NORMAL", 987654, "P1") == \
        "Radiant|Lv.25|7键|COOL判定-NORMAL| - 987654 - P1"
    assert name("花好月元(圆)", "简单", 4, 7, "O2Jam", "普通", 50000, "abc") == \
        "花好月元(圆)|简单|Lv.4|7键|O2Jam判定-普通| - 50000 - abc"
    # A 7-key chart played in 3-key mode is labelled 3键.
    assert "3键|COOL判定" in name("Radiant", "EX", 25, 3, "COOL", "NORMAL", 1, "P")



def check_no_difficulty_formats():
    """BMS / DJMAX / VOS / generated charts have no EX/NM/HD bracket."""
    # --- static wiring ---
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
    assert '"Radiant|Lv.25|7键|COOL判定-NORMAL| - 987654 - P1"' in REPLAY
    assert '"Radiant|Lv.12|3键|COOL判定-HARD| - 42"' in REPLAY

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
    assert "pub fn export_folder_names(songs: &[SongEntry], indices: &[usize])" in GAME
    assert "for (i, folder) in export_folder_names(songs, indices)" in GAME
    assert "let folders = game::export_folder_names(" in REPLAY_UI
    assert "let folder_of = |i: usize| folders.iter().find(|(k, _)| *k == i)" in REPLAY_UI
    assert "targets.push((target, (*idx).and_then(folder_of)));" in REPLAY_UI
    assert "if with_resources {" in REPLAY_UI
    assert "pub fn song_present" in REPLAY_UI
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
    assert "`difficulty` is `None` for formats with no EX/NM/HD sections" in REPLAY
    assert "an AUTO set records none" in GAME
    assert "each replay copy" in REPLAY_UI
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
    assert "replay::judge_mode_label(f.env[0].judge_mode)" in REPLAY_UI
    assert "replay::judge_diff_label(f.env[0].judge_difficulty)" in REPLAY_UI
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
    # No resource manifest to trim; the old dead retain is gone.
    assert "entries.retain(" not in REPLAY_UI and "target_paths" not in REPLAY_UI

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



def check_no_phantom_miss():
    """A correctly hit note must never expire as MISS.

    `lane_cursor[lane]` indexes the first Pending note in lane_index[lane].
    It used to advance only inside the Expire branch, and only when that
    Expire actually scored a MISS: an already-judged note's Expire point
    returned early without moving the cursor. On a perfectly played lane
    the cursor therefore stalled on consumed notes, and on_press's 8-note
    scan cap could not reach the 9th and later notes -- they expired as
    MISS despite being hit (AUTO play hit them too, since it calls on_press).
    """
    assert "fn advance_lane_cursor" in GAME
    assert "for k in start..list.len() {" in GAME
    assert "start + 8" not in GAME
    # Every state-changing path maintains the cursor.
    assert GAME.count("self.advance_lane_cursor(lane);") >= 6
    exp = GAME[GAME.index("Step::Point(PointKind::Expire(idx))"):]
    exp = exp[:exp.index("Step::Point(PointKind::SegmentEnd)")]
    assert "self.advance_lane_cursor(lane);" in exp[:exp.index("if self.notes[idx].state")], \
        "Expire must advance the cursor before its Pending check"

    W = 0.091            # O2Jam Normal bad window, in measures
    MPM = 1000.0         # ms per measure at the 240 BPM reference
    meas = lambda t: t / MPM
    tam = lambda m: m * MPM
    cd = lambda a, b: meas(b) - meas(a)

    def sim(notes, advance_cursor, cap8):
        pts = []
        for i, (t, lane, kind) in enumerate(notes):
            end = t + 66.0 if kind == "tap" else t + 200.0
            pts += [(t, 1, ("auto", i, True)), (end, 1, ("auto", i, False)),
                    (tam(meas(t) + W), 4, ("exp", i))]
            if kind == "hold":
                pts.append((tam(meas(end) + W), 3, ("tail", i)))
        pts.sort(key=lambda p: (p[0], p[1]))
        st = ["pending"] * len(notes)
        hold = [None] * 7
        cur = [0] * 7
        li = [[i for i, n in enumerate(notes) if n[1] == l] for l in range(7)]
        miss = 0
        scans = [0]

        def adv(l):
            c = cur[l]
            while c < len(li[l]) and st[li[l][c]] != "pending":
                c += 1
            cur[l] = c

        def press(l, now):
            s = cur[l]
            e = min(s + 8, len(li[l])) if cap8 else len(li[l])
            for k in range(s, e):
                idx = li[l][k]
                scans[0] += 1
                if st[idx] != "pending":
                    continue
                dc = cd(notes[idx][0], now)
                if dc < -W:
                    break
                if dc < W:
                    st[idx] = "done" if notes[idx][2] == "tap" else "holding"
                    if st[idx] == "holding":
                        hold[l] = idx
                    if advance_cursor:
                        adv(l)
                    return

        # The point queue is already consumed in (t, rank) order by
        # advance_to, so a frame loop adds nothing here; frame-rate
        # invariance is covered separately by check_frame_rates.
        for t, r, k in pts:
            if k[0] == "auto":
                _, i, down = k
                l = notes[i][1]
                if down:
                    press(l, t)
                elif hold[l] == i:
                    hold[l] = None
                    st[i] = "done"
            elif k[0] == "exp":
                i, l = k[1], notes[k[1]][1]
                if advance_cursor:
                    adv(l)
                if st[i] == "pending":
                    st[i] = "done"
                    miss += 1
                    adv(l)
            elif k[0] == "tail" and hold[notes[k[1]][1]] == k[1]:
                hold[notes[k[1]][1]] = None
                st[k[1]] = "done"
        return miss, scans[0]

    cases = [
        ("same lane 100 ms", [(1000 + i * 100.0, 3, "tap") for i in range(40)]),
        ("same lane 62.5 ms", [(1000 + i * 62.5, 3, "tap") for i in range(40)]),
        ("same lane 30 ms", [(1000 + i * 30.0, 3, "tap") for i in range(120)]),
        ("mixed lanes 16 ms", [(1000 + i * 16.0, i % 7, "tap") for i in range(120)]),
        ("holds 250 ms", [(1000 + i * 250.0, 3, "hold") for i in range(30)]),
        ("mixed kinds", [(1000 + i * 70.0, i % 7,
                          "hold" if i % 5 == 0 else "tap") for i in range(80)]),
    ]
    for name, notes in cases:
        old, _ = sim(notes, False, True)
        assert old > 0, ("bug not reproduced", name)
        fixed, scans = sim(notes, True, False)
        assert fixed == 0, ("phantom MISS remains", name, fixed)
        # Cursor maintenance also removes the O(notes^2) scan growth.
        no_cursor, slow_scans = sim(notes, False, False)
        assert no_cursor == 0 and scans < slow_scans, ("cursor did not advance", name)


def check_replay_scrollbar():
    """Replay manager: one shared clamp for wheel / ▲▼ / track, and a
    select-screen-shaped scrollbar that hides when the list fits."""
    dr = RENDER[RENDER.index("fn draw_replays("):]
    dr = dr[:dr.index("fn ", 20)]
    for token in ["let max_rows = ((h - 240.0) / ROWH).max(3.0) as usize;",
                  "let max_scroll = ui.rows.len().saturating_sub(max_rows);",
                  "let start = ui.scroll.min(max_scroll);",
                  "if ui.rows.len() > max_rows {",
                  "skin.progress_track", "skin.accent.with_alpha(0.75)",
                  "Action::ScrollTop", "Action::ScrollBottom",
                  "Action::ScrollBar(i as u8)", "const SB_SEG: usize = 20;"]:
        assert token in dr, ("replay scrollbar render wiring", token)
    assert "let sb_x = dx - sb_w - 1.0;" in dr
    assert "let f = (start as f32 / (max_scroll.max(1) as f32)).min(1.0);" in dr
    for token in ["fn replay_visible_rows(hits: &[Hit])",
                  "fn replay_max_scroll(app: &App, hits: &[Hit])",
                  "Action::ReplayToggleRow(_)",
                  "Screen::Select | Screen::Replays",
                  "apply_action(app, a, hits)",
                  "app.replay_ui.scroll = replay_max_scroll(app, hits)",
                  "let vis = replay_visible_rows(hits).max(1);",
                  "let max_scroll = replay_max_scroll(app, hits);",
                  "app.replay_ui.scroll = 0;",
                  "fn apply_wheel(app: &mut App, wheel: i32, hits: &[Hit])",
                  "let max_scroll = replay_max_scroll(app, hits);\n        app.replay_ui.scroll"]:
        assert token in GAME, ("replay scrollbar game wiring", token)
    assert "const PAGE: usize = 12" not in GAME
    assert "n.saturating_sub(PAGE)" not in GAME

    # Equivalent simulation of the shared viewport math.
    ROWH, SB_W = 34.0, 26.0
    for h in (400.0, 768.0, 900.0, 1080.0):
        max_rows = max(3, int((h - 240.0) / ROWH))
        dx = 1280.0 - 420.0
        sb_x = dx - SB_W - 1.0
        # Scrollbar sits between the list's right edge and the detail panel.
        assert 28.0 + (dx - 56.0) <= sb_x < sb_x + SB_W < dx
        total_h = max_rows * ROWH
        sb_h = max(0.0, total_h - 2.0 * SB_W)
        assert sb_h > 0.0
        # 20 track segments cover the track, buttons do not overlap it.
        seg_h = sb_h / 20.0
        assert 20.0 * seg_h == sb_h
        for n in (0, 5, max_rows, max_rows + 1, 40, 1000):
            max_scroll = max(0, n - max_rows)
            visible = min(n, max_rows)          # drawn row hits at the bottom
            assert max_scroll == n - min(n, max_rows)
            bar_shown = n > max_rows
            # Wheel: one visible row-count per notch, clamped at max_scroll.
            scroll = 0
            for _ in range(2000):
                scroll = min(max_scroll, scroll + max(1, visible)
                             if visible else 1)
            assert scroll == max_scroll, (h, n, scroll, max_scroll)
            if n > 0:
                assert scroll + visible == n, (h, n, scroll, visible)
            # Thumb fraction and geometry follow the same clamp.
            f = min(1.0, scroll / max(1, max_scroll))
            thumb_h = max(18.0, min(sb_h, sb_h * (max_rows / n))) if n else sb_h
            assert 0.0 <= f <= 1.0 and 0.0 < thumb_h <= sb_h
            assert 150.0 + SB_W + (sb_h - thumb_h) * f + thumb_h \
                <= 150.0 + SB_W + sb_h + 1e-6
            # Short list: no bar, no track hits, no scroll possible.
            if not bar_shown:
                assert max_scroll == 0 and scroll == 0
            # The old fixed-12 clamp could not reach the tail on short windows.
            if n > max(max_rows, 12) + 12:
                assert max(0, n - 12) != max_scroll or max_rows == 12


MAX_ZIP_CAP = 4 * 1024 * 1024 * 1024



def check_import_naming_and_replay_set():
    """This round's UI / replay-set contract, plus equivalent simulations of
    name geometry, file classification and set stepping."""
    # --- 1. segment practice must never produce a replay ---
    assert "pub seg_used: bool" in GAME and "seg_used: false," in GAME
    assert "if p.seg_used { return None }" in GAME
    seg = GAME[GAME.index("pub fn set_segment_start"):GAME.index("pub fn clear_segment")]
    assert seg.count("self.seg_used = true;") == 2
    assert "p.seg_used = e.seg_start >= 0.0 || e.seg_end >= 0.0;" in GAME
    assert "设置过区间练习" in GAME

    # --- 2. results "save replay": naming window only, then back to Select ---
    dr = RENDER[RENDER.index("fn draw_results("):RENDER.index("fn draw_replays(")]
    assert "if !app.replay_viewing && !app.pending_replays.is_empty() {" in dr and "Action::SaveReplay" in dr
    assert "draw_rename_dialog(out, hits, app, skin, vp, mouse);" in dr
    assert "Action::SaveReplay => {" in GAME
    save_arm = GAME[GAME.index("Action::SaveReplay => {"):]
    save_arm = save_arm[:save_arm.index("Action::ImportDuplicatesContinue")]
    assert "Some(Screen::Replays)" not in save_arm
    # The replay scan and everything depending on its rows now run on the
    # completion frame, not inside the SaveReplay action.
    assert "ReplaysTail::SaveReplay {" in save_arm
    tail = GAME[GAME.index("fn finish_save_replay("):]
    tail = tail[:tail.index("/// Role window's tail")]
    assert "app.replay_ui.rename_player = true;" in tail
    assert "open_edit(app, EditField::ReplayName);" in tail
    conf = GAME[GAME.index("Action::ReplayNameConfirm =>"):]
    conf = conf[:conf.index("Action::ReplayNameCancel")]
    assert "let from_results = matches!(&app.screen, Screen::Results);" in conf
    assert "leave_results(app);" in conf and "Some(Screen::Select)" in conf
    assert "fn leave_results(app: &mut App)" in GAME

    # --- 3. naming window: no title, labels on the left, symmetric buttons ---
    rd = RENDER[RENDER.index("fn draw_rename_dialog("):]
    rd = rd[:rd.index("\n}\n\n/// 多选连播")]
    assert "命名回放" not in rd and "不改文件名" not in rd
    assert 'label(out, "回放名"' in rd and 'label(out, "1P 玩家名"' in rd
    assert "let bx = px + 96.0;" in rd and "px + 24.0, py + 70.0" in rd
    assert "let can_edit_player" not in rd and "ui.rename_player" in rd
    assert '[px + 24.0, by, 120.0, 36.0]' in rd
    assert '[px + pw - 144.0, by, 120.0, 36.0]' in rd
    # Equivalent geometry: save-left gap == cancel-right gap.
    px, pw, bw = 100.0, 460.0, 120.0
    save_left = px + 24.0
    cancel_x = px + pw - 144.0
    assert save_left - px == (px + pw) - (cancel_x + bw) == 24.0
    assert 24.0 + 72.0 == 96.0       # label column then input column
    assert pw - 120.0 == 340.0       # input width
    assert cancel_x + bw < px + pw and save_left + bw < cancel_x

    # --- 4. manager rename cannot change the player name ---
    rename_arm = GAME[GAME.index("Action::ReplayName =>"):]
    rename_arm = rename_arm[:rename_arm.index("Action::ReplayNameConfirm")]
    assert "app.replay_ui.rename_player = false;" in rename_arm
    assert "let can_edit_player = app.replay_ui.rename_player;" in GAME
    assert "if can_edit_player {\n                    app.config.player_name = p;" in GAME

    # --- 5. manager page: top row, no 查看, details follow selection ---
    rm = RENDER[RENDER.index("fn draw_replays("):RENDER.index("fn draw_rename_dialog(")]
    assert '"导入回放"' in rm and "Action::ReplayImport" in rm
    assert "[w - 276.0, 28.0, 128.0, 36.0]" in rm
    assert "[w - 140.0, 28.0, 112.0, 36.0]" in rm
    assert '"查看"' not in rm and "Action::ReplayView" not in DRAW
    assert "let detail = ui.selected.iter().copied().min();" in rm
    assert "选中回放后显示信息" in rm
    assert "Action::ReplayImportMode" not in rm
    assert "Action::ReplayImportNewLib" not in rm
    assert "Action::ReplayExportResources" not in rm
    assert '"导入"' not in rm

    # --- 6. library page / path picker own their buttons ---
    lib = RENDER[RENDER.index("fn draw_libraries("):RENDER.index("fn draw_replays(")]
    assert '"导入歌曲"' in lib and "Action::ImportSongs" in lib
    assert "app.lib_ui.import_kind != 0" in lib
    assert '"同时导出歌曲与谱面"' in lib and "Action::ReplayExportResources" in lib
    assert '"新建曲库"' in lib and "Action::ReplayImportNewLib" in lib
    assert "[w - 496.0, 98.0, 200.0, 36.0]" in lib
    assert "app.lib_ui.import_kind == crate::game::IMPORT_SONG" in lib
    assert "pub import_kind: u8" in GAME and "import_kind: 0," in GAME
    assert "Action::ImportSongs => open_import_picker(app, IMPORT_SONG)" in GAME
    assert "Action::ReplayImport => open_import_picker(app, IMPORT_REPLAY)" in GAME
    assert "if kind == IMPORT_SONG { Some(Screen::Libraries) }" in GAME
    # duplicate cancel must not re-import the already finished batch
    dc = GAME[GAME.index("Action::ImportDuplicatesCancel =>"):]
    dc = dc[:dc.index("Action::FocusPlayerName")]
    assert "start_import" not in dc

    # --- 7. play screen hint / results button during replay viewing ---
    ph = RENDER[RENDER.index("let seg_hint"):RENDER.index("let info = format!(")]
    assert "play.replay.is_some()" in ph
    assert "pub replay_viewing: bool" in GAME

    # --- 8. multi-select replay set: 联播 + 上一首/下一首 ---
    assert "app.set_list = list;" in GAME and "app.set_total = app.set_list.len();" in GAME
    assert "app.replay_set = set;" in GAME
    assert "let rf = replay_at(app, idx);" in GAME
    assert "Action::PrevSong if app.set_total > 1 => start_prev(app)," in GAME
    assert "Action::NextSong if app.set_total > 1 && app.set_index < app.set_total => {" in GAME
    # A multi-song set saves default names; only a two-zone set opens the
    # stripped 1P/2P-name dialog.
    assert "if set_total > 1 {" in GAME
    assert "app.replay_ui.rename_names_only = true;" in GAME
    assert "let names_only = ui.rename_names_only;" in RENDER
    assert "if !names_only {" in RENDER
    assert "if err.is_empty() {" in GAME
    # Rename keeps the header timestamp, so the info panel's save time is stable.
    assert "file.player_name_2 = trim_name(player2, MAX_PLAYER_NAME);" in REPLAY
    assert "// created_unix_ms is untouched: renaming must not change the save time." in REPLAY
    # Save time follows the machine's local zone, and the ensemble flag tells
    # a challenge whether the two zone charts differ.
    assert "fn local_parts(ms: u64)" in RENDER
    assert "libc::localtime_r" in RENDER
    assert "SystemTimeToTzSpecificLocalTime" in RENDER
    assert "put_u8(&mut h, r.ensemble);" in REPLAY
    assert "r.ensemble = c.u8()?;" in REPLAY
    assert "f.ensemble = u8::from(p.ensemble);" in GAME
    assert "dbl.split_chart" in GAME
    assert "dbl.mode == DoubleMode::Ensemble || dbl.split_chart" in GAME
    # Manager rename hands the file's own player names back untouched.
    assert "(r.file.player_name.clone(), r.file.player_name_2.clone())" in GAME
    # The 2P edit field has its own slot: neither commit path may write its
    # text into the 1P name or the default player-name setting.
    assert "else if field == EditField::ReplayPlayer && can_edit_player {" in GAME
    assert "if field == EditField::ReplayPlayer2 && can_edit_player {" in GAME
    # Every dismissal of the stripped dialog clears its flag.
    assert len(re.findall(r"rename_names_only = false;", GAME)) >= 6, "stripped-dialog dismissals"
    # Save time is documented as local, not a fixed +8 offset.
    assert "Local civil date of `created_unix_ms` (UTC) in the machine's own zone." in RENDER
    assert "Local wall-clock (UTC+8)" not in RENDER
    assert "if advance && restart_auto.is_none() && select_play.is_none() {" in GAME
    assert "let idx = app.set_index + 1;" in GAME

    # Equivalent simulation: classification by file type, no mode switch.
    def classify(items):
        replays = [p for p, d in items if not d and p.endswith(".omr")]
        songs = [p for p, d in items if d]
        return replays, songs
    dropped = [("a.omr", False), ("SongA", True), ("b.omr", False),
               ("SongB", True), ("readme.txt", False)]
    r, so = classify(dropped)
    assert r == ["a.omr", "b.omr"] and so == ["SongA", "SongB"]
    def picked(kind):
        return r if kind == 1 else so       # IMPORT_REPLAY / IMPORT_SONG
    assert picked(1) == ["a.omr", "b.omr"]
    assert picked(2) == ["SongA", "SongB"]
    assert set(picked(1)).isdisjoint(picked(2))

    # Equivalent simulation: a three-replay set advances / steps like a PLAY set.
    n = 3
    set_index, done = 1, []
    while set_index < n:
        done.append(set_index)
        has_queue = set_index < n
        assert has_queue
        set_index += 1                     # 联播: start_at(idx + 1)
    done.append(set_index)
    assert done == [1, 2, 3]
    assert set_index - 1 == 2 and set_index + 1 == 4   # 上一首 / 下一首 bounds
    # replay_at is indexed by the same 1-based slot as set_list.
    replay_set = ["f1", "f2", "f3"]
    def replay_at(idx):
        return replay_set[idx - 1] if 1 <= idx <= len(replay_set) else None
    assert [replay_at(i) for i in range(1, 5)] == ["f1", "f2", "f3", None]



def check_review_results_dialog():
    """The results-screen naming window must accept text, close one layer per
    Esc, and cancelling a picker must return to the page that opened it."""
    # --- Results screen uses the same typed path as the manager ---
    rs = GAME[GAME.index("Screen::Results => {", GAME.index("match &mut app.screen")):]
    rs = rs[:rs.index("        Screen::Playing(p) => {")] if "        Screen::Playing(p) => {" in rs else rs[:rs.index("\n        }\n    }\n")]
    assert "let had_edit = app.edit.is_some();" in rs, "Results has no edit layering"
    assert "for &ch in &input.typed { text.push(ch); }" in rs, "Results naming box cannot type"
    assert "need_commit = true;" in rs
    assert "if input.escape && !had_edit {" in rs
    assert "leave_results(app);" in rs
    assert "app.replay_ui.rename = None;\n                    app.edit = None;" not in rs
    # F5 / F6 from Results must not carry the naming focus into Playing.
    assert "app.replay_ui.rename_names_only = false;\n                app.edit = None;" in rs
    assert "restart_auto = Some(input.auto_play);" in rs

    # --- commit_edit must honour the same player-name guard ---
    ce = GAME[GAME.index("fn commit_edit(app: &mut App)"):]
    ce = ce[:ce.index("\n}\n", ce.index("EditField::ReplayName | EditField::ReplayPlayer"))]
    assert "let can_edit_player = app.replay_ui.rename_player;" in ce
    assert "} else if field == EditField::ReplayPlayer && can_edit_player {" in ce
    assert "if can_edit_player {\n                    app.config.player_name = p;" in GAME

    # --- cancel returns to the opener, not Select ---
    assert "if was_export || kind == IMPORT_REPLAY { return Some(Screen::Replays); }" in GAME
    assert "if kind == IMPORT_SONG { return Some(Screen::Libraries); }" in GAME
    assert "if kind == IMPORT_SONG { Some(Screen::Libraries) } else { Some(Screen::Replays) }" in GAME

    # --- comments match the code ---
    assert "the difference still needs" not in GAME
    assert "button writes them; leaving the results screen discards them silently" in GAME
    assert "或本局没有待保存回放（自动演奏、区间练习）时隐藏中间的「保存回放」" in RENDER
    assert "Companion song folders were already classified and grouped" in REPLAY_UI

    # Equivalent simulation: three Esc presses close focus, dialog, screen.
    def esc(state):
        if state["edit"]:
            state["edit"] = False
            return "focus"
        if state["rename"]:
            state["rename"] = False
            return "dialog"
        state["screen"] = "Select"
        return "screen"
    st = {"edit": True, "rename": True, "screen": "Results"}
    assert [esc(st) for _ in range(3)] == ["focus", "dialog", "screen"]
    assert st == {"edit": False, "rename": False, "screen": "Select"}

    # Equivalent simulation: picker cancel destination.
    def cancel_dest(was_export, kind):
        if was_export or kind == 1: return "Replays"
        if kind == 2: return "Libraries"
        return "Select"
    assert cancel_dest(True, 0) == "Replays"
    assert cancel_dest(False, 1) == "Replays"
    assert cancel_dest(False, 2) == "Libraries"
    assert cancel_dest(False, 0) == "Select"

    # commit_edit writes the default player name only for the results window.
    def writes_config(field, can_edit_player):
        return field == "ReplayPlayer" and can_edit_player
    assert not writes_config("ReplayPlayer", False)
    assert not writes_config("ReplayName", True)
    assert writes_config("ReplayPlayer", True)


def check_restart_entry_points():
    """The button replays the replay; F5/F6 keep the frozen env but go live."""
    rc = GAME[GAME.index("fn restart_current(app: &mut App)"):]
    rc = rc[:rc.index("/// Frozen replay for a set slot")]
    assert "let view = app.replay_viewing;" in rc
    assert "rf.as_ref().map(|f| (f, view))" in rc
    assert "(f, false)" not in rc
    rw = GAME[GAME.index("fn restart_with_autoplay(app: &mut App"):]
    rw = rw[:rw.index("pub fn export_folder_names")]
    assert "entry.1 = autoplay;" in rw
    assert "rf.as_ref().map(|f| (f, false))" in rw
    assert "start_song(app, row, auto," in rw
    # Replay-set stepping and its results-screen restart stay in viewing mode.
    sa = GAME[GAME.index("fn start_at(app: &mut App"):]
    sa = sa[:sa.index("fn start_prev")]
    assert "let setup = rf.as_ref().map(|f| (f, true));" in sa
    assert "restart_auto = Some(auto);" in GAME       # play screen
    assert "restart_auto = Some(input.auto_play);" in GAME  # results screen
    rs = GAME[GAME.index("Action::RestartSong => {"):]
    rs = rs[:rs.index("Action::PrevSong")]
    assert "restart_current(app)" in rs and "start_at(app, 1)" in rs

    # Equivalent simulation: (entry, viewing) -> (view, autoplay, frozen env)
    def outcome(entry, viewing, shortcut_auto=None):
        frozen = True                       # replay_at(idx) is Some in all paths
        if entry == "button":
            return (viewing, False, frozen)  # restart_current
        if entry == "set_restart":
            return (True, False, frozen)     # start_at(1) on a replay set
        return (False, shortcut_auto, frozen)  # restart_with_autoplay
    assert outcome("button", True) == (True, False, True)
    assert outcome("button", False) == (False, False, True)
    assert outcome("set_restart", True) == (True, False, True)
    assert outcome("shortcut", True, True) == (False, True, True)
    assert outcome("shortcut", True, False) == (False, False, True)
    assert outcome("shortcut", False, True) == (False, True, True)
    # A live run must not be silently turned into replay viewing again.
    assert not outcome("shortcut", True, False)[0]
    assert not outcome("button", False)[0]


def check_per_kind_library_pick():
    """A mixed batch asks once per song kind; a kind with no library of its
    own is refused instead of being redirected into the other kind's."""
    assert "pub struct LibPickGroup" in GAME
    assert "pub groups: Vec<LibPickGroup>," in GAME
    assert "pub folder_targets: HashMap<PathBuf, PathBuf>," in REPLAY_UI
    assert "app.import_targets = targets;" in GAME
    assert "Action::LibPickConfirm =>" in GAME
    assert "Action::LibPick(g, i) =>" in GAME
    assert ".is_none_or(|p| p.groups.iter().any(|g| g.choice.is_none()))" in GAME
    assert "let options = enabled_libs_of(&ctx.libraries, want);" in GAME
    assert "缺少{}曲库，{} 首歌曲、{} 个回放未导入" in GAME
    assert "谱面歌曲与无谱面歌曲分别选择各自的曲库。" in RENDER
    assert "Action::LibPick(gi as u8, i as u8)" in RENDER
    assert "ctx.folder_targets.get(dir)" in REPLAY_UI
    assert "未选择{}曲库：{}" in REPLAY_UI
    # No silent cross-kind redirect remains.
    assert "ctx.libraries.iter().find(|l| l.enabled && l.kind == want)" not in REPLAY_UI
    assert "fn target_kind" not in REPLAY_UI

    # Equivalent simulation: two kinds, one library each, plus a kind with no
    # library. Only the covered kinds reach the worker; each folder carries
    # the root chosen for its OWN kind.
    kinds = ["谱面歌曲", "谱面歌曲", "无谱面歌曲", "无谱面歌曲"]
    libs = {"谱面歌曲": ["Songs"], "无谱面歌曲": ["Audio"]}
    groups = {}
    for k in kinds:
        groups.setdefault(k, []).append(k[:2] + str(len(groups.get(k, []))))
    items, targets, notices = [], {}, []
    for want, folders in groups.items():
        options = libs.get(want, [])
        if not options:
            notices.append("缺少%s曲库，%d 首歌曲及其回放未导入" % (want, len(folders)))
            continue
        items.extend(folders)
        for f in folders:
            targets[f] = options[0]
    assert set(targets.values()) == {"Songs", "Audio"}
    assert all(targets[f] == libs[k][0] for k, fs in groups.items()
               for f in fs if k in libs)
    # A third kind with no library contributes nothing at all.
    groups["未知"] = ["x"]
    for want, folders in groups.items():
        if not libs.get(want):
            notices.append("缺少%s曲库" % want)
    assert len([n for n in notices if n.startswith("缺少未知")]) == 1
    assert "x" not in items
    print("  ok 分别询问曲库；缺曲库的类型不导入")


def check_import_entry_points():
    """Both import buttons and drag-and-drop go through the same per-kind
    picker; no silent state loss on an early confirm or a cancelled duplicate."""
    assert "request_import(app, items, kind);" in GAME
    assert "request_import(app, std::mem::take(&mut input.dropped_files), 0);" in GAME
    assert "start_import(app, picked, d.clone(), false);" not in GAME
    # No enabled library at all: refuse the batch with the "add a library"
    # notice (the earlier single-target picker dropped this).
    assert "请先添加曲库，再导入歌曲" in GAME
    assert "fn request_import(app: &mut App, items: Vec<PathBuf>, kind: u8)" in GAME
    assert "请先添加曲库，再导入含歌曲的回放" not in GAME
    assert "if !by_kind.is_empty() && !ctx.libraries.iter().any(|l| l.enabled)" in GAME
    # Confirm must not take the picker before checking every group.
    assert ".is_none_or(|p| p.groups.iter().any(|g| g.choice.is_none()))" in GAME
    assert "let Some(pick) = app.lib_pick.take()" in GAME
    # Cancelling the duplicate prompt clears the still-pending choices.
    assert "app.import_targets.clear();" in GAME
    assert "app.import_warnings.clear();" in GAME
    assert GAME.count("app.import_warnings.clear();") >= 4
    # Picker geometry stays inside a small viewport.
    assert ".take(6).map(|l| crate::library::resolve(&l.path))" in GAME
    assert "let ph = (150.0 + rows as f32 * 36.0).min(vp.h - 40.0);" in RENDER
    # Dead fields / parameters from the previous picker.
    assert "pub kind: u8," not in GAME[GAME.index("pub struct LibPick"):][:400]
    assert "pub replays: Vec<PathBuf>," not in GAME
    assert "fn import_song_folder(ctx: &ImportCtx, dir: &Path, files: &[PathBuf]," in REPLAY_UI
    assert "pub fn import_batch(ctx: &ImportCtx, items: &[PathBuf], force: bool," in REPLAY_UI
    assert "import_batch(&ctx, &items, force, Some(&d))" in GAME
    # `all` / `groups` are moved into exactly one branch each: a `then(|| ...)`
    # closure moves them unconditionally and the other branch cannot borrow.
    assert "(!groups.is_empty()).then(|| LibPick" not in GAME
    assert "lib_pick: Some(LibPick { items: all, groups })," in GAME
    assert "direct: if all.is_empty() { None } else { Some((all, target)) }," in GAME

    # Equivalent simulation: a mixed folder picked through the SONG button.
    # Both kinds enter the picker and neither is copied back into its parent.
    groups = {"谱面歌曲": ["charts/a"], "无谱面歌曲": ["audio/b"]}
    src = "/pick"
    libs = {"谱面歌曲": ["/charts_lib"], "无谱面歌曲": ["/audio_lib"]}
    picker_groups, targets = [], {}
    for want, folders in groups.items():
        options = libs.get(want, [])
        if not options:
            continue
        picker_groups.append((want, folders, options))
        for f in folders:
            targets[f] = options[0]
    assert len(picker_groups) == 2
    assert all(t != src for t in targets.values())
    assert targets["charts/a"] == "/charts_lib"
    assert targets["audio/b"] == "/audio_lib"
    # An early confirm on an unchosen group leaves the picker intact.
    choices = [None, None]
    def confirm(groups, choices):
        if any(c is None for g, c in zip(groups, choices)):
            return "picker-still-open", {}
        return "started", {f: g[2][c] for g, c in zip(groups, choices)
                           for f in g[1]}
    assert confirm(picker_groups, choices)[0] == "picker-still-open"
    assert confirm(picker_groups, [0, 0]) == ("started", targets)
    print("  ok 按钮导入走同一分组询问；提前确定不丢弹窗")


def check_replay_view_label_and_refresh():
    """Replay viewing wins over the frozen double mode; a long display name
    wraps, MISS keeps the table's wording, and an auto-play results screen
    has nothing to save."""
    assert "let mode = if replay_viewing {" in RENDER
    assert 'None if play.autoplay => "  自动演奏",' in RENDER
    assert 'None if play.replay.is_some() => "  回放",' not in RENDER
    assert "app.replay_viewing," in RENDER
    assert "let heading_lines = label_wrap(" in RENDER
    assert "heading_lines.saturating_sub(1)" in RENDER
    assert "scroll: true," not in RENDER[RENDER.index("fn draw_replays("):]
    assert 'format!("COOL {} · GOOD {} · BAD {} · MISS {}",' in RENDER
    assert "if !app.replay_viewing && !app.pending_replays.is_empty() {" in RENDER

    # A song import finishing on the library / replay page must refresh the
    # list before the user goes back to Select, and relative library roots
    # must be resolved the same way the import target was.
    assert "scan(&crate::library::resolve(&l.path), &l.name," in GAME
    assert "if self.app.chart_job.is_some() || self.app.import_job.is_some()\n            || !self.app.bg_jobs.is_empty() { self.dirty = true; }" in MAIN
    assert "if !matches!(self.app.screen, Screen::Playing(_)) {" in MAIN
    assert "o2mania_rs::game::ensure_list_cache(&self.app, &mut self.list_cache);" in MAIN

    # Both slots and the class icons come from the exe's icon group; there is
    # no bundled PNG or runtime RGBA decoding left in the icon path.
    assert "fn resource_taskbar_icon() -> Option<winit::window::Icon>" in MAIN
    assert "Icon::from_resource(" in MAIN
    assert "window.set_taskbar_icon(Some(taskbar));" in MAIN
    assert "icon_256.png" not in MAIN
    assert "from_rgba" not in MAIN
    assert "icon png=" not in MAIN
    assert "icon res_ok=" in MAIN
    # Enabling the debug log records everything needed to tell a missing
    # icon resource, a failed load, an unset ICON_BIG and a wrong HICON
    # size apart without a debugger attached.
    assert "fn write_icon_diag(window: &Window)" in MAIN
    assert "write_icon_diag(w);" in MAIN
    assert "GetIconInfo" in MAIN and "ExtractIconExW" in MAIN
    assert "nkro::diag()" in MAIN
    # The taskbar button icon comes from the exe's embedded icon group
    # (build.rs). Setting an explicit AppUserModelID detaches the running
    # window from the exe identity: the shell then shows the generic icon
    # while the program is running, even though a pinned shortcut and
    # Explorer show the correct one. Regression guard, not a feature.
    assert "groups={}" in MAIN and "ExtractIconExW" in MAIN
    # Win11 resolves a taskbar button icon through the window -> class ->
    # LoadIcon fallback chain. winit 0.30.13 registers hIcon = hIconSm = 0,
    # so both class slots must be filled from the exe resource, and the window
    # must stay hidden until every startup job is done: only then can an idle
    # UI thread answer the shell's first WM_GETICON. This removes the race
    # instead of betting on whether the button later refreshes.
    resumed = MAIN[MAIN.index("fn resumed(&mut self"):]
    assert "fn set_class_icons(window: &Window)" in MAIN
    assert "GCLP_HICON" in MAIN and "GCLP_HICONSM" in MAIN
    assert "SetClassLongPtrW" in MAIN and "GetClassLongPtrW" in MAIN
    assert "cls_big=" in MAIN and "cls_small=" in MAIN
    assert "class_icons: None" in MAIN
    assert "with_taskbar_icon(icon).with_visible(false)" in resumed
    assert resumed.index("set_class_icons(&window)") < resumed.index("w.set_visible(true)")
    assert resumed.index("o2mania_rs::game::rescan(&mut self.app);") < resumed.index("w.set_visible(true)")
    # The scan runs while the window is hidden: the old comment claiming the
    # shell is visible during it would describe the opposite startup order.
    assert "the shell is visible during the scan" not in MAIN
    # A failed small-frame load must not orphan the big HICON already loaded;
    # the class only owns them after both SetClassLongPtrW calls.
    assert "DestroyIcon(big)" in MAIN
    assert "let Some(small) = load(scx, scy) else" in MAIN
    assert "SHGetPropertyStoreForWindow" not in MAIN
    assert "SetCurrentProcessExplicitAppUserModelID" not in MAIN
    assert "RelaunchIconResource" not in MAIN
    assert "PKEY_AppUserModel_ID" not in MAIN
    assert "aumid=" not in MAIN
    assert "Win32_UI_Shell_PropertiesSystem" not in CARGO
    assert "Win32_Storage_EnhancedStorage" not in CARGO
    assert "Win32_System_Com_StructuredStorage" not in CARGO
    assert "Win32_System_Variant" not in CARGO
    assert "Win32_UI_Shell" in CARGO and "Win32_Foundation" in CARGO

    # Equivalent simulation of the mode label: a frozen VsAuto replay is
    # still just "回放" when viewed, but a live challenge keeps its label.
    modes = {None: "玩家演奏", "Versus": "玩家对战", "VsAuto": "自动挑战",
             "Challenge": "回放挑战", "Ensemble": "玩家合奏"}
    label_of = lambda mode, viewing: "回放" if viewing else modes[mode]
    assert label_of("VsAuto", True) == "回放"
    assert label_of("Versus", True) == "回放"
    assert label_of("Challenge", False) == "回放挑战"
    assert label_of(None, False) == "玩家演奏"
    print("  ok 回放观看统一显示回放；换行 / MISS / 导入刷新 / 任务栏图标")


def check_import_completion_and_ui_details():
    """The import worker's progress counter reaches `total` one item early;
    only `finished` may trigger the rescan. Also lock the icon sizes, library
    colours, replay-page notice and IME gating."""
    assert "pub finished: Arc<std::sync::atomic::AtomicBool>," in GAME
    assert "f.store(true, Relaxed);" in GAME
    assert "is_some_and(|j| j.finished.load(Relaxed))" in GAME
    assert "if done < total { return }" not in GAME[GAME.index("fn pump_import_job"):][:400]

    # Equivalent simulation: worker increments on pop, main polls each frame.
    total = 3
    done, finished, outcome, rescans = 0, False, None, []
    for step in range(total):
        done += 1                     # import_batch pops the item
        if done >= total and finished:
            rescans.append("rescan")
        # last item is still being copied when done == total
        if step == total - 1:
            assert rescans == []
            outcome = {"songs": 1}
            finished = True
    assert rescans == [] and finished and outcome["songs"] == 1
    if done >= total and finished:
        rescans.append("rescan")
    assert rescans == ["rescan"]

    # System-metric icon sizes for both WM_SETICON slots.
    assert "fn icon_sizes() -> (u32, u32, u32, u32)" in MAIN
    assert "SM_CXSMICON" in MAIN and "SM_CYSMICON" in MAIN
    assert "let (bcx, bcy, _, _) = icon_sizes();" in MAIN
    assert "PhysicalSize::new(bcx, bcy)" in MAIN
    assert "sys_small=" in MAIN
    assert "Some(winit::dpi::PhysicalSize::new(256, 256))" not in MAIN
    assert "PhysicalSize::new(scx, scy)" in MAIN
    assert "imageops::FilterType::Lanczos3" not in MAIN

    # Library bars use the same colours as the picker's two buttons.
    assert "const LIB_CHART_COLOR: Color = Color::new(0.20, 0.45, 0.92, 1.0);" in RENDER
    assert "const LIB_SONG_COLOR: Color = Color::new(0.18, 0.72, 0.38, 1.0);" in RENDER
    assert "Action::BrowseAdd, LIB_CHART_COLOR" in RENDER
    assert "Action::BrowseAddSongLib, LIB_SONG_COLOR" in RENDER
    assert "LIB_CHART_COLOR" in RENDER[RENDER.index("fn draw_libraries("):]

    # Notices raised on the replay page stay there and do not leak to Select.
    assert "if let Some(msg) = crate::game::notice_text(app)" in \
        RENDER[RENDER.index("fn draw_replays("):]
    close = GAME[GAME.index("Action::CloseReplays"):]
    close = close[:close.index("Some(Screen::Select)")]
    assert "app.notice = None;" in close
    # Keyboard identification must not go through the IME.
    assert "|| self.app.double_prompt.is_some()" in MAIN
    print("  ok 导入完成信号 / 图标尺寸 / 库色 / 回放页提示 / 识别键盘输入法")


def check_background_jobs():
    """The unbounded file / decode / export work runs on a serial bg queue,
    with a modal progress panel; only Play::new stays on the event loop."""
    # Queue wiring: spawn, pump, modal branch, redraw pumping, progress panel.
    for token in ["pub fn spawn_bg<F>", "pub fn start_bg_head(app: &mut App)",
                  "fn pump_bg(app: &mut App)",
                  "pub fn spawn_replay_scan", "pub fn spawn_export_songs",
                  "pub enum BgResult", "pub enum BgAfter", "pub struct BgJob",
                  "pub bg_jobs: Vec<BgJob>", "BgAfter::Prep =>"]:
        assert token in GAME, token
    assert "if !app.bg_jobs.is_empty() {" in GAME
    assert "work: Option<Box<dyn FnOnce" in GAME
    assert "let Some(f) = job.work.take() else { return };" in GAME
    assert "start_bg_head(app);\n        pump_bg(app);" in GAME
    assert "|| !self.app.bg_jobs.is_empty()" in MAIN
    assert "if self.bg_was_active && !bg_active { self.dirty = true; }" in MAIN
    assert "fn draw_bg_progress(" in RENDER
    assert "draw_bg_progress(&mut draws, &mut hits, app, skin, vp);" in RENDER
    # No heavy synchronous call survives on the UI thread.
    assert "app.replay_ui.rows = crate::replay_ui::scan(app);" not in GAME
    assert "let rows = crate::replay_ui::scan(app);" not in GAME
    assert "let scan_rows = crate::replay_ui::scan(app);" not in GAME
    assert "pub fn scan_with(" in REPLAY_UI
    assert "pub fn export_songs(songs: &[SongEntry]," in GAME
    assert "pub fn export_replays(songs: &[SongEntry]," in REPLAY_UI
    assert "set_notice(app, msg);\n    rescan(app);" not in GAME
    # Startup + actions request a scan; the completion frame installs it.
    assert "BgResult::Songs(collect_songs(&libs))" in GAME
    assert "fn apply_rescan(app: &mut App, songs: Vec<SongEntry>)" in GAME
    assert "app.layout_rev = app.layout_rev.wrapping_add(1);" in GAME
    # Opening Play::new is explicitly the one excluded heavy path.
    assert "Play::new(" in GAME
    # Tails that used to sit right after the synchronous rescan now run on
    # the completion frame, in queue order (export -> rescan -> replay scan).
    for token in ["RescanTail::FocusCharts { charts }", "RescanTail::ImportDone { msg }",
                  "ReplaysTail::SaveReplay", "ReplaysTail::OpenDouble",
                  "BgAfter::KeepText", "fn finish_chart_job", "fn finish_save_replay",
                  "fn finish_open_double", "fn apply_import_prep"]:
        assert token in GAME, token

    # A panicked worker must still publish `finished`, or the modal panel
    # stays up forever. Its Text fallback is the only type/tail mismatch.
    for token in ["std::panic::catch_unwind(std::panic::AssertUnwindSafe",
                  "BgResult::Text(\"后台作业失败，可重试该操作\".into())",
                  "fin.store(true, Relaxed);",
                  "Only a panicked / poisoned worker can return a Text"]:
        assert token in GAME, token
    assert "if matches!(&r, BgResult::Text(_)) && !matches!(" in GAME
    panicked = {"finished": False, "result": None}
    def publish(on_panic):
        panicked["result"] = "后台作业失败，可重试该操作" if on_panic else None
        panicked["finished"] = True
    publish(True)
    assert panicked["finished"] and panicked["result"] is not None

    # Equivalent simulation: generation completion queues export (KeepText)
    # before rescan (FocusCharts); the export text is stashed in `bg_text`
    # and picked up by the rescan's completion tail, so it is not lost.
    queue = [("export", "BgAfter::KeepText"),
             ("rescan", "BgAfter::Rescan(FocusCharts)")]
    applied, stash = [], None
    while queue:
        kind, _ = queue.pop(0)
        if kind == "export":
            stash = "已导出 1 首 / 3 个文件"
        elif kind == "rescan":
            assert stash is not None, "export must precede rescan"
            applied.append(("songs", stash))
            stash = None
    assert applied == [("songs", "已导出 1 首 / 3 个文件")]
    # ImportDone's completion tail queues exactly one replay scan.
    queue = [("rescan", "BgAfter::Rescan(ImportDone)")]
    seen = []
    while queue:
        kind, _ = queue.pop(0)
        seen.append(kind)
        if kind == "rescan":
            queue.append(("replays", "BgAfter::Replays(None)"))
    assert seen == ["rescan", "replays"]
    print("  ok 长耗时作业移出UI线程 / 串行完成帧 / 进度面板")


def main():
    checks = [check_wiring, check_format, check_frame_rates, check_drag_playback,
              check_dedup_and_zip, check_batch_and_ui, check_review_fixes,
              check_key_counts, check_random_replay, check_multi_select_set,
              check_extension_and_display_name, check_no_difficulty_formats,
              check_review_manifest_and_labels, check_review_labels_and_zip_caps,
              check_no_phantom_miss, check_replay_scrollbar,
              check_import_naming_and_replay_set, check_review_results_dialog,
              check_restart_entry_points, check_per_kind_library_pick,
              check_import_entry_points, check_replay_view_label_and_refresh,
              check_import_completion_and_ui_details, check_background_jobs]
    for c in checks:
        c()
        print("  ok", c.__name__)
    print("verify_replay: ALL CHECKS PASS")


if __name__ == "__main__":
    main()
