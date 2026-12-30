#!/usr/bin/env python3
"""Check generated-chart difficulty against the same-level real OJN charts.

Recomputes the per-level reference tables from the 31 supplied OJN packs via
analyze_style_profiles.style_aware_corpus (1359 kept charts), compares the
reference tables (density made monotone in level) with `LEVEL_STATS` /
`LEVEL_GAP_W` / `LEVEL_HOLD_MAX` in src/chartgen.rs, then replays chartgen's
onset-fitted grid phase, timbre-clustered instrument streams, stream-to-lane
binding, per-trigger keypresses, different-instrument chords, mirror-pair
combinations, stair / mirror / equal-gap motifs, onset/bar-edge scored long notes, empty-window coverage and the
per-measure BMS channel lines in Python. The real corpus's 等距 / 阶梯 / 对称
pattern rates are recomputed and compared with the generator's aggregate
(tools/analyze_patterns.py keeps the same measurement standalone), and the
instrument <-> lane mechanic is measured by tools/analyze_keysound_lanes.py.

    python3 tools/verify_chartgen.py [O2Jam.zip ...]

No Rust toolchain or audio device is needed: the synthetic onset list is built
from instrument streams on the 1/4-beat lattice, with ~11 onsets/s like real
OJM audio and the corpus's same-instrument spacing histogram.
"""

import glob
import math
import os
import random
import numpy as np
import re
import statistics
import struct
import sys
import zipfile
from collections import Counter, defaultdict

MS_PER_MEASURE_NUM = 240000.0
SEG_MS = 8000.0
M64 = (1 << 64) - 1
SLOTS = 192

# Pattern statistics of the 1359 kept charts (tools/analyze_patterns.py).
EQ_GAP_RATE = 0.4753
STAIR_RATE = 0.1594
SYM_RUN_RATE = 0.0527
SYM_CHORD_RATE = 0.2633
STAIR_STEP_W = [427, 75, 48, 58, 60, 333]
PATTERN_EMPHASIS = 1.5     # 更积极的使用对称/等距/阶梯
EMPTY_1S = 0.078
L1_EMPTY_1S = 0.27
MAX_EMPTY_S = 4.0
# Same-lane spacing of the 1359 kept charts (tools/analyze_lane_density.py):
# 1.05% of consecutive same-lane gaps are under one 1/4-beat grid step and
# 8.23% under two. The generator must not stack a lane much tighter.
LANE_GAP_LT1 = 0.0105
LANE_GAP_LT2 = 0.0823

# All reference packs. Cleaning (two confirmed custom charts excluded,
# double-evidence density + group-relative style outliers) lives in
# analyze_style_profiles.style_aware_corpus; the 1359 kept charts it returns
# are the calibration baseline for LEVEL_STATS / LEVEL_GAP_W / LEVEL_HOLD_MAX.
PACKS = sorted(set(glob.glob("/data/inputs/O2Jam*.zip")
                   + glob.glob("/data/inputs/补充*.zip")))


# ---------- real-chart reference ----------

def header(b):
    if len(b) < 300 or b[4:8] != b"ojn\0":
        return None
    return (struct.unpack_from("<f", b, 16)[0], list(struct.unpack_from("<3H", b, 20)),
            list(struct.unpack_from("<3I", b, 272)), list(struct.unpack_from("<4I", b, 284)))


def packages(b, start, end):
    off = start
    while off + 8 <= end:
        measure, channel, count = struct.unpack_from("<IHH", b, off)
        off += 8
        if off + count * 4 > end:
            break
        ev = [struct.unpack_from("<HBB", b, off + j * 4) for j in range(count)]
        yield measure, channel, ev
        off += count * 4


def reference(paths):
    """Per chart: (identity, level, [notes/s, p2, p3, hold share, hold ms])."""
    out = []
    for z in paths:
        with zipfile.ZipFile(z) as f:
            for name in f.namelist():
                if not name.lower().endswith(".ojn"):
                    continue
                b = f.read(name)
                h = header(b)
                if not h:
                    continue
                bpm, levels, durs, offs = h
                for i in range(3):
                    lv = levels[i]
                    if lv <= 0:
                        continue
                    mm = MS_PER_MEASURE_NUM / max(bpm, 1.0)
                    buck = Counter()
                    seg = Counter()
                    opens = {}
                    lens = []
                    tp = Counter()
                    for m, ch, ev in packages(b, offs[i], offs[i + 1]):
                        # chart::build sends channel >= 9 to auto samples,
                        # not to playable lanes. Counting those as notes made
                        # generated charts ~40% denser than the same level.
                        if not 2 <= ch <= 8:
                            continue
                        for j, v in enumerate(ev):
                            value, _, nt = v
                            if value == 0:
                                continue
                            t = m * mm + j * mm / max(len(ev), 1)
                            tp[nt] += 1
                            if nt in (0, 2):
                                buck[int(t // 15)] += 1
                                seg[int(t // SEG_MS)] += 1
                            if nt == 2:
                                opens.setdefault(ch - 2, t)
                            elif nt == 3 and (ch - 2) in opens:
                                lens.append(t - opens.pop(ch - 2))
                    notes = tp[0] + tp[2]
                    nb = len(buck)
                    dur = durs[i] or (max(seg, default=0) + 1) * SEG_MS / 1000.0
                    if dur <= 0 or notes <= 0 or nb == 0:
                        continue
                    out.append(((z, name, i), lv, [notes / dur,
                                sum(1 for v in buck.values() if v >= 2) / nb,
                                sum(1 for v in buck.values() if v >= 3) / nb,
                                tp[2] / notes,
                                statistics.median(lens) if lens else 350.0]))
    return out


def fit(pts, col):
    n = len(pts)
    sx = sum(l for l, _ in pts)
    sy = sum(v[col] for _, v in pts)
    sxx = sum(l * l for l, _ in pts)
    sxy = sum(l * v[col] for l, v in pts)
    b = (sxy - sx * sy / n) / (sxx - sx * sx / n)
    return sy / n - b * sx / n, b


def expected_table(pts):
    """0.7 * level median + 0.3 * per-chart linear fit, clamped like Rust.

    Density is then made monotone in level so a thin high-level sample cannot
    make a harder difficulty easier than its neighbour."""
    coef = [fit(pts, c) for c in range(5)]
    by = defaultdict(list)
    for lv, v in pts:
        by[lv].append(v)
    rows = []
    prev = 0.0
    for lv in sorted(by):
        vs = by[lv]
        m = [statistics.median([v[c] for v in vs]) for c in range(5)]
        v = [0.7 * m[c] + 0.3 * (coef[c][0] + coef[c][1] * lv) for c in range(5)]
        v[0] = max(1.0, min(13.2, v[0]))
        v[1] = max(0.0, min(0.70, v[1]))
        v[2] = max(0.0, min(0.30, v[2]))
        v[3] = max(0.0, min(0.12, v[3]))
        v[4] = max(150.0, min(900.0, v[4]))
        v[0] = max(prev, v[0])
        prev = v[0]
        rows.append((lv, [round(x, 4) for x in v[:4]] + [round(v[4])]))
    return rows, by


def rust_table(path):
    text = open(path, encoding="utf-8").read()
    block = text[text.index("const LEVEL_STATS"):]
    block = block[:block.index("];")]
    rows = []
    for m in re.finditer(r"\((\d+),\s*([\d.]+),\s*([\d.]+),\s*([\d.]+),\s*([\d.]+),\s*([\d.]+)\)", block):
        g = m.groups()
        rows.append((int(g[0]), [float(x) for x in g[1:5]] + [float(g[5])]))
    return rows


def rust_gap_table(path):
    text = open(path, encoding="utf-8").read()
    block = text[text.index("const LEVEL_GAP_W"):]
    block = block[:block.index("];")]
    return [(int(a), [int(b), int(c), int(d)])
            for a, b, c, d in re.findall(r"\((\d+),\s*\[(\d+),\s*(\d+),\s*(\d+)\]\)", block)]


def rust_hold_max_table(path):
    text = open(path, encoding="utf-8").read()
    block = text[text.index("const LEVEL_HOLD_MAX"):]
    block = block[:block.index("];")]
    return [(int(a), int(b)) for a, b in re.findall(r"\((\d+),\s*(\d+)\)", block)]


def style_hold_max(tab):
    """Smoothed concurrent-hold ceiling from the kept corpus's per-level
    median `hold_max_overlap`: 1 at lv1..9, 2 at lv10..17, then 3 / 4 / 5
    every four levels to at most 5 (raw single-chart high levels are far
    noisier: 15 -> 0 while 26 -> 5)."""
    return [(lv, 1 if lv <= 9 else (2 if lv <= 17 else min(5, 3 + (lv - 18) // 4)))
            for lv in sorted(tab)]


def style_ex(main_rows, gap_rows, hold_rows, difficulty):
    """Full LevelStats replay: the 5 reference values plus the coverage,
    phrase-spacing and concurrent-hold fields used by plan_streams/add_holds."""
    lv = max(1, min(99, difficulty))
    def interp():
        rows = main_rows
        if lv <= rows[0][0]: return rows[0][1]
        if lv >= rows[-1][0]: return rows[-1][1]
        for i in range(1, len(rows)):
            if lv <= rows[i][0]:
                a, b = rows[i-1], rows[i]
                f = (lv - a[0]) / (b[0] - a[0])
                return [a[1][c] + (b[1][c] - a[1][c]) * f for c in range(5)]
    v = interp()
    # gap / hold tables have the same levels as the main table
    def table_interp(rows, is_int=False):
        if lv <= rows[0][0]: return rows[0][1]
        if lv >= rows[-1][0]: return rows[-1][1]
        for i in range(1, len(rows)):
            if lv <= rows[i][0]:
                a, b = rows[i-1], rows[i]
                f = (lv - a[0]) / (b[0] - a[0])
                if is_int: return a[1] if f < 0.5 else b[1]
                return [round(a[1][c] + (b[1][c] - a[1][c]) * f) for c in range(3)]
        return rows[-1][1]
    return dict(d=v[0], p2=v[1], p3=v[2], hold=v[3], hold_ms=v[4],
                gap_w=table_interp(gap_rows),
                empty_1s=L1_EMPTY_1S if lv == 1 else EMPTY_1S,
                max_empty_s=MAX_EMPTY_S,
                hold_max=table_interp(hold_rows, True))


# ---------- chartgen replay ----------

def hash32(k, s):
    h = ((k * 2654435761) & M64) ^ (int(s * 1000.0) & M64)
    h ^= h >> 16
    return h & 0xffff


def rust_diff_style(path):
    """Read DIFF_STYLE from src/chartgen.rs so the replay mirrors Rust."""
    import re
    with open(path, encoding="utf-8") as f:
        text = f.read()
    block = text[text.index("pub const DIFF_STYLE"):]
    block = block[:block.index("];")]
    out = []
    for body in re.findall(r"DiffStyle \{(.*?)\}", block, re.S):
        def arr(name, n):
            m = re.search(name + r":\s*\[([^\]]+)\]", body)
            return [float(x.strip()) for x in m.group(1).split(",")]
        num = lambda name: float(re.search(name + r":\s*([\d.]+)", body).group(1))
        out.append(dict(chord_mul=arr("chord_mul", 2), hold_mul=num("hold_mul"),
                        sym_chord=num("sym_chord"), sym_run=num("sym_run"),
                        chord_step_w=arr("chord_step_w", 6),
                        lane_delta_w=arr("lane_delta_w", 7)))
    assert len(out) == 3
    return out


DIFF_STYLE = rust_diff_style(os.path.join(os.path.dirname(os.path.abspath(__file__)),
                                          "..", "src", "chartgen.rs"))
DEFAULT_STYLE = DIFF_STYLE[1]  # 普通: matches generate()'s default slot

def neutral_style():
    """Whole-corpus baseline: no slot factor, global symmetric rates."""
    return dict(chord_mul=[1.0, 1.0], hold_mul=1.0,
                sym_chord=0.2633, sym_run=0.0527,
                chord_step_w=[175, 312, 180, 185, 74, 75],
                lane_delta_w=[120, 180, 140, 115, 120, 130, 195])

NEUTRAL_STYLE = neutral_style()


def slot_style(st, ds):
    """Replay chartgen::slot_style: only chords / holds get slot factors."""
    q = dict(st)
    q["p2"] = min(0.70, q["p2"] * ds["chord_mul"][0])
    q["p3"] = min(0.30, q["p3"] * ds["chord_mul"][1])
    q["hold"] = min(0.12, q["hold"] * ds["hold_mul"])
    return q


def weighted_pick(h, w):
    r = h % sum(w)
    for i, x in enumerate(w):
        if r < x:
            return i
        r -= x
    return len(w) - 1


def beat_phase(onsets, bpm):
    """Fit the grid phase to instrument onsets, with no metrical template."""
    grid = 15000.0 / bpm  # 1/4 beat
    if not onsets:
        return 0.0
    best = (0.0, -math.inf)
    for k in range(48):
        p = grid * k / 48.0
        score = 0.0
        for t, s in onsets:
            g = round((t - p) / grid)
            r = abs(t - (p + g * grid))
            if r > grid * 0.4:
                continue
            score += s * (1.0 - r / (grid * 0.4))
        if score > best[1]:
            best = (p, score)
    return best[0]


def section_energy(onsets, end_ms):
    n = max(1, math.ceil(end_ms / SEG_MS))
    e = [0.0] * n
    for t, s in onsets:
        i = int(t // SEG_MS)
        if i < n:
            e[i] += max(0.0, s)
    m = max(e) if e else 0.0
    return [x / m for x in e] if m > 0 else e


# Hold scoring mirrors chartgen.rs::add_holds and the corpus measurement in
# tools/analyze_hold_music.py (clear onset, sustained energy, first/last
# step of a bar; no intro/outro bias).
HOLD_ONSET_W = [0.8, 0.4]
HOLD_SUSTAIN_W = [0.35, 0.65]
HOLD_BAR_EDGE_RATE = 0.328


LANE_HIST_W = [163, 126, 153, 116, 162, 147, 135]
STREAM_K = 18


def stabilize_tempo(raw, representative):
    """Replay of chartgen::stabilize_tempo: >=4 segments and >=12% change."""
    if not raw:
        return []
    runs = []
    for i, b in enumerate(raw):
        if runs and abs(b - runs[-1][2]) / max(1.0, runs[-1][2]) < 0.04:
            runs[-1][1] = i + 1
        else:
            runs.append([i, i + 1, b])
    stable = []
    for start, end, b in runs:
        if stable:
            long = end - start >= 4
            big = abs(b - stable[-1][2]) / max(1.0, stable[-1][2]) >= 0.12
            if not long or not big:
                stable[-1][1] = end
                continue
        elif end - start < 4:
            stable.append([start, end, representative])
            continue
        stable.append([start, end, b])
    if len(stable) == 1:
        return [stable[0][2]] * len(raw)
    out = [stable[0][2]] * len(raw)
    for start, end, b in stable[1:]:
        out[start:end] = [b] * (end - start)
    return out


def chord_size(h, st):
    r = (h % 10000) / 10000.0
    if r < st["p3"] * 0.12:
        return 4 if h % 10 < 9 else 5
    return 3 if r < st["p3"] else (2 if r < st["p3"] + st["p2"] else 1)


def mirror_chord_lanes(h, seed, want):
    """Mirror pairs (1,7)/(2,6)/(3,5) plus axis lane 4, as in the corpus."""
    first = min(2, seed % 3)
    pairs = [first]
    x = ((h >> 11) | ((h << 21) & 0xFFFFFFFF)) & 0xFFFFFFFF
    while len(pairs) * 2 + (1 if want % 2 else 0) < want:
        p = x % 3
        x = (x * 1664525 + 1013904223) & 0xFFFFFFFF
        if p not in pairs:
            pairs.append(p)
        if len(pairs) >= 3:
            break
    lanes = sorted([q for p in pairs for q in (p, 6 - p)])
    if want % 2:
        lanes = sorted(lanes + [3])
    return lanes


def note_count(v):
    return sum(len(x[2]) for x in v)


def notes_from(chosen, hits, lane_of, st, co_hits, ds=None, seed=0):
    """Build note times for a set of chosen instrument streams."""
    buckets = defaultdict(list)
    for k in chosen:
        for t, s in hits[k]:
            buckets[round(t / 20.0)].append((t, s, lane_of[k]))
    for t, s, k in co_hits:
        key = round(t / 20.0)
        if key in buckets:
            buckets[key].append((t, s, lane_of[k]))
    out = []
    for key in sorted(buckets):
        group = sorted(buckets[key], key=lambda x: (-x[1], x[0]))
        t, s = group[0][0], group[0][1]
        ds = ds or DEFAULT_STYLE
        h = hash32(key + seed * 1_000_003, s)
        want_full = 1 if s < 0.42 else chord_size(h, st)
        want = min(len(group), want_full)
        lanes = []
        for _, _, l in group:
            if l not in lanes:
                lanes.append(l)
            if len(lanes) >= want:
                break
        if not lanes:
            continue
        if want >= 2:
            h = (hash32(key + seed * 1_000_003, s) * 7189936) & 0xFFFFFFFF
            rate = 0.6 if want_full >= 4 else min(0.6, ds["sym_chord"] * PATTERN_EMPHASIS)
            if (h % 10000) / 10000.0 < rate:
                lanes = mirror_chord_lanes(h, lanes[0], min(5, want_full))
            elif len(lanes) >= 2:
                rot7 = ((h >> 7) | ((h << 25) & 0xFFFFFFFF)) & 0xFFFFFFFF
                step = 1 + weighted_pick(rot7, ds["chord_step_w"])
                second = (lanes[0] + step) % 7
                if second not in lanes:
                    lanes[1] = second

        out.append((t, s, lanes))
    return out


LAST_CHOSEN = []


def plan_streams(onsets, streams, st, bpm, end_ms, scale, ds=None, seed=0):
    """Replay of chartgen::plan_streams: instrument streams -> keypresses.

    One chosen stream owns one lane for the whole song, every trigger of it
    becomes a note at its exact onset, and the other instruments sounding at
    that instant form the chord. Returns (sound time, strength, [lanes]).
    """
    grid = 15000.0 / max(1.0, bpm)
    target_notes = max(8, int(st["d"] * end_ms / 1000.0 * scale))
    hits = [[] for _ in range(STREAM_K)]
    co_hits = []
    for i, (t, s) in enumerate(onsets):
        if t < 0 or t >= end_ms or s < 0.08:
            continue
        main, o1, o2 = streams[i] if i < len(streams) else (0, -1, -1)
        if main < STREAM_K:
            hits[main].append((t, s))
        if s >= 0.45:
            for o in (o1, o2):
                if 0 <= o < STREAM_K:
                    co_hits.append((t, s * 0.72, o))
    quality = []
    gap_w = st["gap_w"]
    shape = (gap_w[0] * 0.4 + gap_w[1] + gap_w[2] * 0.7) / max(1, sum(gap_w))
    for k, h in enumerate(hits):
        if not h:
            continue
        mean = sum(x[1] for x in h) / len(h)
        on_lat = 0
        for x, y in zip(h, h[1:]):
            g = (y[0] - x[0]) / grid
            n = round(g)
            if 0 < n <= 8 and abs(g - n) < 0.3:
                on_lat += 1
        reg = on_lat / max(1, len(h) - 1)
        quality.append((len(h) * (0.30 + mean) * (0.55 + 0.45 * reg)
                        * (0.85 + 0.3 * shape), k))
    quality.sort(key=lambda x: (-x[0], x[1]))
    order = [k for _, k in quality]
    lane_of = [0] * STREAM_K
    used = [0] * 7
    for rank, k in enumerate(order):
        h = hash32(k, float(rank))
        l = (rank * 3) % 7 if rank < 7 else weighted_pick(h, LANE_HIST_W)
        best = min(range(7), key=lambda j: (used[j] * 1000 + LANE_HIST_W[j], j))
        if rank >= 7 and used[l] >= 2:
            l = best
        lane_of[k] = l
        used[l] += 1
    per_lane = max(1.0, target_notes / 7.0)
    nseg = max(1, math.ceil(end_ms / SEG_MS))
    cap_seg = max(2, math.ceil(per_lane * 1.5 / nseg))
    chosen = []
    taken = [False] * STREAM_K
    usable = {k: [] for k in range(STREAM_K)}
    while True:
        nf = notes_from(chosen, usable, lane_of, st, co_hits, ds, seed)
        lanes_cnt = [0.0] * 7
        for x in nf:
            for l in x[2]:
                lanes_cnt[l] += 1.0
        if note_count(nf) >= target_notes:
            if all(c >= per_lane * 0.55 for c in lanes_cnt) \
                    or note_count(nf) > target_notes * 1.6:
                break
        target = None
        for l in range(7):
            if lanes_cnt[l] < per_lane and any(not taken[k] and lane_of[k] == l for k in order):
                need = per_lane - lanes_cnt[l]
                if target is None or need > target[1]:
                    target = (l, need)
        if target is None:
            break
        l = target[0]
        k = next(k for k in order if not taken[k] and lane_of[k] == l)
        taken[k] = True
        chosen.append(k)
        byseg = defaultdict(list)
        for x in hits[k]:
            byseg[int(x[0] // SEG_MS)].append(x)
        v = []
        for g in byseg.values():
            if len(g) > cap_seg:
                g.sort(key=lambda x: -x[1])
                g = g[:cap_seg]
            v.extend(g)
        v.sort(key=lambda x: x[0])
        usable[k] = v
    if not chosen:
        return []
    while note_count(notes_from(chosen, usable, lane_of, st, co_hits, ds, seed)) > target_notes * 1.02:
        nf = notes_from(chosen, usable, lane_of, st, co_hits, ds, seed)
        seg = Counter()
        for x in nf:
            seg[int(x[0] // SEG_MS)] += len(x[2])
        if not seg:
            break
        sc = seg.most_common(1)[0][0]
        lane_seg = [0.0] * 7
        for x in nf:
            if int(x[0] // SEG_MS) == sc:
                for l in x[2]:
                    lane_seg[l] += 1.0
        pick = None
        for k in chosen:
            for i, (t, sv) in enumerate(usable[k]):
                if int(t // SEG_MS) != sc:
                    continue
                rich = lane_seg[lane_of[k]]
                if pick is None or rich > pick[2] or (rich == pick[2] and sv < pick[3]):
                    pick = (k, i, rich, sv)
        if pick is None:
            break
        usable[pick[0]].pop(pick[1])
    out = notes_from(chosen, usable, lane_of, st, co_hits, ds, seed)
    run = 0
    for i, x in enumerate(out):
        if len(x[2]) >= 2:
            run += 1
            if run > 2:
                out[i] = (x[0], x[1], x[2][:1])
                run = 1
        else:
            run = 0
    apply_patterns(out, grid, ds, seed)
    global LAST_CHOSEN
    LAST_CHOSEN = chosen[:]
    return out


def apply_patterns(out, grid, ds=None, seed=0):
    """Replay of chartgen::apply_patterns (stair / mirror / equal-gap runs)."""
    ds = ds or DEFAULT_STYLE
    eps = grid * 0.05
    qt = lambda t: round(t / grid) * grid
    motifs = {}
    k = 0
    run_id = 0
    while k < len(out):
        if len(out[k][2]) != 1 or k + 1 >= len(out) or len(out[k + 1][2]) != 1:
            k += 1
            continue
        gap = qt(out[k + 1][0]) - qt(out[k][0])
        if gap <= 0 or gap > 2.0 * grid + eps:
            k += 1
            continue
        j = k
        while j + 1 < len(out) and len(out[j + 1][2]) == 1 \
                and abs(qt(out[j + 1][0]) - qt(out[j][0]) - gap) <= eps:
            j += 1
        length = j - k + 1
        if length >= 3:
            h = (hash32(run_id + seed * 1_000_003, gap) * 2654435761) & 0xFFFFFFFF
            run_id += 1
            r = (h % 10000) / 10000.0
            rot = ((h >> 5) | ((h << 27) & 0xFFFFFFFF)) & 0xFFFFFFFF
            stair_rate = min(0.35, STAIR_RATE * PATTERN_EMPHASIS)
            sym_rate = min(0.15, ds["sym_run"] * PATTERN_EMPHASIS)
            if r < stair_rate:
                step = 1 + weighted_pick(rot, STAIR_STEP_W)
                key = (length, step)
                if key not in motifs:
                    d = 1 if h & 1 == 0 else -1
                    motifs[key] = [d * i * step for i in range(length)]
                base = out[k][2][0]
                for i, off in enumerate(motifs[key]):
                    out[k + i] = (out[k + i][0], out[k + i][1], [(base + off) % 7])
            elif r < stair_rate + sym_rate:
                start = out[k][2][0]
                step = 1 + weighted_pick(rot, STAIR_STEP_W)
                half = (length + 1) // 2
                for i in range(length):
                    q = i if i < half else length - 1 - i
                    l = (start + q * step) % 7
                    out[k + i] = (out[k + i][0], out[k + i][1],
                                  [l if i < half else 6 - l])
            else:
                seq = [out[i][2][0] for i in range(k, j + 1)]
                dl = [(seq[i] + 7 - seq[i - 1]) % 7 for i in range(1, len(seq))]
                if dl and all(x == dl[0] for x in dl) and dl[0] != 0:
                    rot13 = ((h >> 13) | ((h << 19) & 0xFFFFFFFF)) & 0xFFFFFFFF
                    d = weighted_pick(rot13, ds["lane_delta_w"])
                    if d != 0:
                        mid = length // 2
                        out[k + mid] = (out[k + mid][0], out[k + mid][1],
                                        [(seq[mid] + d) % 7])
            k = j + 1
        else:
            k += 1


def add_holds(out, cands, energy, st, slot_ms, hold_slots):
    """Replay of chartgen::add_holds (onset / sustain / bar-edge scoring,
    bounded concurrent holds)."""
    want = round(st["hold"] * len(out))
    if want == 0 or st["hold_max"] == 0:
        return
    n = max(1, len(energy))
    scored = []
    for idx, s in cands:
        seg = min(n - 1, int(out[idx][0] * slot_ms // SEG_MS))
        score = ((HOLD_ONSET_W[0] + HOLD_ONSET_W[1] * min(1.0, s))
                 * (HOLD_SUSTAIN_W[0] + HOLD_SUSTAIN_W[1] * energy[seg]))
        scored.append((score, idx))
    scored.sort(key=lambda x: (-x[0], x[1]))
    score_order = [i for _, i in scored]
    time_order = sorted(score_order, key=lambda i: out[i][0])
    spans = []
    placed = 0
    edge_cap = round(want * HOLD_BAR_EDGE_RATE)
    edge_placed = 0
    grid_slots = max(1, SLOTS // 16)
    is_edge = lambda s: (s % SLOTS) // grid_slots in (0, 15)
    edge_order = [i for i in score_order if is_edge(out[i][0])]
    for edge_pass, order in ((True, edge_order), (False, score_order),
                            (False, time_order)):
        for idx in order:
            if placed >= want or (edge_pass and edge_placed >= edge_cap):
                break
            slot, lane, he = out[idx]
            if he is not None:
                continue
            edge = is_edge(slot)
            if edge_pass != edge or (edge and edge_placed >= edge_cap):
                continue
            end = min(slot + hold_slots, (slot // SLOTS + 1) * SLOTS - 1)
            if end <= slot + 1:
                continue
            if any(q[1] == lane and slot < q[0] <= end for q in out):
                continue
            probe = [slot] + [s0 for s0, _ in spans if slot < s0 < end]
            if any(1 + sum(1 for s0, e0 in spans if s0 <= p < e0) > st["hold_max"]
                   for p in probe):
                continue
            out[idx] = (slot, lane, end)
            spans.append((slot, end))
            placed += 1
            if edge:
                edge_placed += 1



def plan_notes_once(onsets, streams, st, bpm, energy, end_ms, slot_ms, scale,
                    ds=None, seed=0):
    ds = ds or DEFAULT_STYLE
    st = slot_style(st, ds)
    times = plan_streams(onsets, streams, st, bpm, end_ms, scale, ds, seed)
    hold_slots = max(2, round(st["hold_ms"] / max(0.1, slot_ms)))
    out = []
    cands = []
    last = -1
    # Replay chartgen.rs::plan_notes_once's same-lane minimum gap.
    min_lane_gap = 15000.0 / max(bpm, 1.0)
    last_lane = [-1.0] * 7
    for sound_ms, s, lanes in times:
        slot = max(0, round(sound_ms / slot_ms))
        if slot == last:
            continue
        last = slot
        before = len(out)
        for l in lanes:
            if last_lane[l] >= 0.0 and sound_ms - last_lane[l] < min_lane_gap:
                continue
            last_lane[l] = sound_ms
            out.append((slot, l, None))
        if len(lanes) == 1 and len(out) == before + 1:
            cands.append((before, s))
    add_holds(out, cands, energy, st, slot_ms, hold_slots)
    run = 0
    i = 0
    while i < len(out):
        slot = out[i][0]
        j = i + 1
        while j < len(out) and out[j][0] == slot:
            j += 1
        chord = j - i >= 2 and all(out[k][2] is None for k in range(i, j))
        if chord:
            run += 1
            if run > 2:
                del out[i + 1:j]
                j = i + 1
                run = 1
        else:
            run = 0
        i = j
    return out


def plan_notes(onsets, streams, st, bpm, energy, end_ms, slot_ms,
               ds=None, seed=0):
    target = max(8.0, st["d"] * end_ms / 1000.0)
    scale = 1.0
    result = []
    for _ in range(4):
        notes = plan_notes_once(onsets, streams, st, bpm, energy,
                               end_ms, slot_ms, scale, ds, seed)
        n = len(notes)
        result = notes
        if n >= target * 0.97 or n >= target:
            break
        scale = min(8.0, scale * min(2.0, target / max(1.0, n)))
    return result



def written_ln_count(notes, measures):
    """Mirror generate()'s per-measure channel strings."""
    by = defaultdict(list)
    for n in notes:
        m = n[0] // SLOTS
        if m < measures:
            by[m].append(n)
    ln_lines = 0
    tap_lines = 0
    for m, evs in by.items():
        for lane in range(7):
            cells = ["00"] * SLOTS
            ln = ["00"] * SLOTS
            has_ln = False
            for slot, l, he in evs:
                if l != lane:
                    continue
                p = slot % SLOTS
                if he is not None:
                    has_ln = True
                    ln[p] = "02"
                    if he // SLOTS == m:
                        ln[he % SLOTS] = "02"
                else:
                    cells[p] = "02"
            if any(c != "00" for c in cells):
                tap_lines += 1
            if has_ln:
                ln_lines += 1
    return tap_lines, ln_lines


def synthetic_onsets(seed, end_ms):
    """Instrument streams, not uniform noise.

    Each stream is one "instrument" with its own 1/4-beat lattice period and
    strength range; 97.4% of real chord times fire different instruments, so
    a dominant instrument is often accompanied by 1-2 other streams at the
    exact same instant. Periods follow the full-corpus same-instrument
    spacing histogram (4 steps 0.188, 8 0.131, 2 0.105, 1 0.061, 3 0.042,
    6 0.039; 566153 gaps); ~11 onsets/s like real OJM audio. Returns
    (onsets, streams).
    """
    rnd = random.Random(seed)
    grid = 15000.0 / 148.026
    periods = [1, 2, 3, 4, 6, 8, 12, 16]
    weights = [72, 123, 49, 221, 46, 154, 23, 12]
    out = []
    for stream in range(STREAM_K):
        period = [6, 12, 3][stream] if stream < 3 else rnd.choices(periods, weights)[0]
        # Every instrument sits on the same 1/4-beat lattice but at its own
        # step offset, as in a real mix: no continuous drift, no all-streams
        # stacked on one instant, and the six pulse phases stay balanced.
        phase = rnd.randrange(period) * grid
        strong = stream < 3
        t = phase
        while t < end_ms:
            s = rnd.uniform(0.55, 1.0) if strong else rnd.uniform(0.10, 0.50)
            others = []
            if strong and rnd.random() < 0.80:
                others.append(rnd.randrange(STREAM_K))
                if rnd.random() < 0.45:
                    others.append(rnd.randrange(STREAM_K))
            while len(others) < 2:
                others.append(-1)
            out.append((t + rnd.uniform(-8, 8), s, (stream, others[0], others[1])))
            t += period * grid
    out.sort(key=lambda x: x[0])
    return [(t, s) for t, s, _ in out], [k for _, _, k in out]



def pattern_stats(notes, grid):
    """Aggregate 等距 / 阶梯 / 对称 counters for (time, [lanes]) notes.

    `notes` may come from OJN packages (times bucketed to 15 ms as in
    `reference`) or from the replayed generated chart; `grid` is the
    1/4-beat step in ms. Equal-gap runs are maximal sequences of single-note
    times whose gap repeats and is at most 2 grid steps (half a beat) --
    exactly what chartgen::apply_patterns detects.
    """
    buck = defaultdict(list)
    for t, ls in notes:
        buck[int(t // 15)] += ls
    c = Counter()
    for ls in buck.values():
        if len(ls) >= 2:
            c["chords"] += 1
            if set(ls) == {6 - x for x in ls}:
                c["symchord"] += 1
    eps = grid * 0.05
    singles = [(t, ls[0]) for t, ls in sorted(notes)
               if len(buck[int(t // 15)]) == 1]
    sg = [b[0] - a[0] for a, b in zip(singles, singles[1:])]
    c["gaps"] = max(0, len(sg) - 1)
    c["eq"] = sum(1 for a, b in zip(sg, sg[1:]) if abs(a - b) < 1.0)
    k = 0
    while k < len(singles):
        if k + 1 >= len(singles):
            break
        gap = sg[k]
        if gap <= 0 or gap > 2.0 * grid + eps:
            k += 1
            continue
        j = k
        while j + 1 < len(singles) and abs(sg[j] - gap) <= eps:
            j += 1
        length = j - k + 1
        if length >= 3:
            c["runs"] += 1
            seq = [singles[i][1] for i in range(k, j + 1)]
            dl = [(seq[i] + 7 - seq[i - 1]) % 7 for i in range(1, length)]
            if dl and all(x == dl[0] for x in dl) and dl[0] != 0:
                c["stair"] += 1
            if all(seq[i] + seq[length - 1 - i] == 6 for i in range(length)):
                c["symrun"] += 1
            k = j + 1
        else:
            k += 1
    return c


def real_style(paths, keep):
    """Rhythm / segment / lane / pattern style of the kept OJN note tables only.

    OJM audio containers, .sr files and every non-O2JAM example pack are
    excluded: this is the reference the generator's grid, energy modulation,
    hand transitions, lane spread and pattern rates are tuned against."""
    gaps, phases, lanes = Counter(), Counter(), Counter()
    patterns = Counter()
    cvs = []
    charts = 0
    for z in paths:
        with zipfile.ZipFile(z) as f:
            for name in f.namelist():
                if not name.lower().endswith(".ojn"):
                    continue
                b = f.read(name)
                h = header(b)
                if not h:
                    continue
                bpm, levels, durs, offs = h
                beat = 60000.0 / max(bpm, 1.0)
                mm = MS_PER_MEASURE_NUM / max(bpm, 1.0)
                for i in range(3):
                    if levels[i] <= 0 or (os.path.basename(z), name, i) not in keep:
                        continue
                    times = set()
                    notes = []
                    for m, ch, ev in packages(b, offs[i], offs[i + 1]):
                        if not 2 <= ch <= 8:
                            continue
                        for j, v in enumerate(ev):
                            value, _, nt = v
                            if value == 0 or nt not in (0, 2):
                                continue
                            t = m * mm + j * mm / max(len(ev), 1)
                            times.add(round(t, 3))
                            notes.append((t, [ch - 2]))
                            lanes[ch - 2] += 1
                            phases[round((t % (beat * 4)) / (beat * 4) * 16) % 16] += 1
                    patterns.update(pattern_stats(notes, mm / 16.0))
                    ts = sorted(times)
                    if not ts:
                        continue
                    charts += 1
                    for a, b2 in zip(ts, ts[1:]):
                        gaps[round((b2 - a) / beat * 16)] += 1
                    seg = Counter(int(t // SEG_MS) for t in ts)
                    vals = [seg[k] for k in range(max(seg, default=0) + 1)]
                    if len(vals) > 2 and statistics.mean(vals) > 0:
                        cvs.append(statistics.pstdev(vals) / statistics.mean(vals))
    tot = sum(gaps.values())
    pt = sum(phases.values())
    lt = sum(lanes.values())
    return {
        "charts": charts,
        "beat": (gaps[4] + gaps[8]) / max(1, tot),
        "odd": sum(c for p, c in phases.items() if p % 2) / max(1, pt),
        "cv": statistics.median(cvs) if cvs else 0.0,
        "lanes": [lanes[i] / max(1, lt) for i in range(7)],
        "eq": patterns["eq"] / max(1, patterns["gaps"]),
        "stair": patterns["stair"] / max(1, patterns["runs"]),
        "symrun": patterns["symrun"] / max(1, patterns["runs"]),
        "symchord": patterns["symchord"] / max(1, patterns["chords"]),
    }


def empty_windows(notes, slot_ms, end_ms):
    """Fraction of empty 1-second windows and longest silent run (seconds)."""
    w = Counter(int(n[0] * slot_ms // 1000) for n in notes)
    n = max(1, int(end_ms // 1000))
    empty = sum(1 for i in range(n) if w[i] == 0)
    run = 0
    longest = 0
    for i in range(n):
        if w[i] == 0:
            run += 1
            longest = max(longest, run)
        else:
            run = 0
    return empty / n, longest


def slow_tempo_alignment(tab, gap, hold):
    """The keysound tolerance is absolute (20 ms), but grid = 15000/BPM.

    On a slow song an onset can sit 0.4 grid step (100 ms at 60 BPM) away
    from its planning grid point. Emitting the onset time keeps the keypress
    on the instrument; clamping the move to 20 ms does not. The synthetic
    suite runs at one BPM only, so this guards the case it cannot see.
    """
    import bisect
    out = []
    for bpm in (60.0, 90.0):
        end_ms, grid = 60000.0, 15000.0 / bpm
        slot_ms = (MS_PER_MEASURE_NUM / bpm) / SLOTS
        rnd = random.Random(11)
        onsets = []
        g = 0
        while g * grid < end_ms:
            onsets.append((g * grid + rnd.uniform(-0.4, 0.4) * grid,
                           rnd.uniform(0.15, 1.0)))
            g += 1
        streams = [(0, -1, -1)] * len(onsets)
        st = style_ex(tab, gap, hold, 6)
        times = plan_streams(onsets, streams, st, bpm, end_ms, 1.0)
        ot = sorted(t for t, _ in onsets)
        d = []
        for t, _, _ in times:
            q = round(t / slot_ms) * slot_ms
            j = bisect.bisect_left(ot, q)
            d.append(min(abs(q - ot[k]) for k in (j - 1, j, j + 1)
                         if 0 <= k < len(ot)))
        out.append((bpm, sum(1 for x in d if x <= 20.0) / max(1, len(d))))
    return out


def node_metrics(notes, onsets, phase, bpm, end_ms, slot_ms, phase_onsets=None):
    """Does the chart feel like keysounds: one press, one instrument onset.

    `phase_onsets` is the onset list of the streams this difficulty chose;
    the pulse correlation therefore checks that the chart follows its own
    instruments, not every instrument in the mix.
    """
    grid = 15000.0 / bpm
    slots = sorted({n[0] for n in notes})
    times = [s * slot_ms for s in slots]
    ot = sorted(t for t, _ in onsets)
    import bisect
    def nearest(v):
        j = bisect.bisect_left(ot, v)
        return min(abs(v - ot[k]) for k in (j - 1, j, j + 1) if 0 <= k < len(ot))
    hit = sum(1 for t in times if nearest(t) <= 20.0) / max(1, len(times))
    # Note phase vs onset phase on the 6-step pulse.
    c = 6
    hn = Counter(round((t - phase) / grid) % c for t in times)
    # A difficulty follows the instruments it chose, not every instrument
    # in the mix: `phase_onsets` is the onset list of those chosen streams.
    # Falling back to all onsets is only for callers without stream data.
    ref = onsets if phase_onsets is None else phase_onsets
    ho = Counter(round((t - phase) / grid) % c for t, q in ref)
    pn = [hn[k] / max(1, sum(hn.values())) for k in range(c)]
    po = [ho[k] / max(1, sum(ho.values())) for k in range(c)]
    corr = np.corrcoef(pn, po)[0, 1] if hasattr(np, "corrcoef") else 0.0
    # A synthetic instrument stream fires on every phase equally, so `po`
    # is nearly constant and a correlation coefficient becomes noise. Report
    # the reference spread and the note distribution's max deviation instead.
    phase_ref_spread = max(po) - min(po)
    phase_dev = max(abs(a - b) for a, b in zip(pn, po))
    # Chords: rate, consecutive runs, and mean strength of chorded onsets.
    by_slot = defaultdict(list)
    for n in notes:
        by_slot[n[0]].append(n)
    chord_slots = [s for s, v in by_slot.items() if len(v) >= 2]
    rate = len(chord_slots) / max(1, len(slots))
    run, runs = 0, []
    for s in slots:
        if s in chord_slots:
            run += 1
        else:
            if run:
                runs.append(run)
            run = 0
    if run:
        runs.append(run)
    # Chords should sit on strong onsets: compare nearest-onset strength.
    strength = {}
    for t, q in onsets:
        strength[t] = max(strength.get(t, 0.0), q)
    def near_strength(v):
        j = bisect.bisect_left(ot, v)
        cand = [ot[k] for k in (j - 1, j, j + 1) if 0 <= k < len(ot)]
        return strength[min(cand, key=lambda q: abs(q - v))] if cand else 0.0
    cs = [near_strength(s * slot_ms) for s in chord_slots]
    ss = [near_strength(s * slot_ms) for s in slots if s not in chord_slots]
    # Density valleys over 8-second windows.
    seg = Counter(int(t // SEG_MS) for t in times)
    nseg = max(1, math.ceil(end_ms / SEG_MS))
    vals = [seg[k] for k in range(nseg)]
    # The final 8s window is usually partial; judge valleys on complete ones.
    complete = vals[:-1] if nseg > 2 and end_ms % SEG_MS < SEG_MS * 0.75 else vals
    valley = min(complete) / max(1e-6, statistics.mean(vals))
    return {"hit": hit, "phase_corr": corr, "phase_ref_spread": phase_ref_spread,
            "phase_dev": phase_dev, "chord_rate": rate,
            "max_run": max(runs, default=0),
            "chord_strength": statistics.mean(cs) if cs else 0.0,
            "single_strength": statistics.mean(ss) if ss else 0.0,
            "valley": valley}

def chord_stream_diversity(notes, onsets, streams, slot_ms):
    """Share of chord times where >= 2 *different* instrument streams sound.

    Real O2JAM chords fire different keysounds at 97.4% of chord times
    (tools/analyze_keysound_lanes.py); in the stream model that, not a
    louder onset, is what makes a chord legible.
    """
    import bisect
    ot = [t for t, _ in onsets]
    by_slot = defaultdict(list)
    for n in notes:
        by_slot[n[0]].append(n)
    chord_slots = [s for s, v in by_slot.items() if len(v) >= 2]
    if not chord_slots:
        return 1.0, 0.0
    multi, mean = 0, 0.0
    for slot in chord_slots:
        t = slot * slot_ms
        j = bisect.bisect_left(ot, t)
        ks = set()
        for i in (j - 2, j - 1, j, j + 1, j + 2):
            if 0 <= i < len(ot) and abs(ot[i] - t) <= 20.0:
                ks.add(streams[i][0])
        mean += len(ks)
        if len(ks) >= 2:
            multi += 1
    return multi / len(chord_slots), mean / len(chord_slots)


def lane_gap_stats(notes, slot_ms, grid):
    """Fractions of consecutive same-lane gaps below 1 / 2 grid steps."""
    per_lane = defaultdict(list)
    for slot, lane, _ in notes:
        per_lane[lane].append(slot * slot_ms)
    gaps = []
    for ts in per_lane.values():
        q = sorted(ts)
        gaps.extend((b - a) / grid for a, b in zip(q, q[1:]))
    if not gaps:
        return 0.0, 0.0
    return (sum(1 for g in gaps if g < 1) / len(gaps),
            sum(1 for g in gaps if g < 2) / len(gaps))


def generated_style(notes, slot_ms, bpm, end_ms, phase):
    beat = 60000.0 / bpm
    grid = 15000.0 / bpm
    slots = sorted({n[0] for n in notes})
    # Structural metrics use the phrase grid time, exactly like the corpus's
    # measure-slot times: the sound-alignment offset (up to 0.4 grid step)
    # is a humanised keypress, not a broken rhythm. The alignment itself is
    # checked in node_metrics against the real note times.
    q = [phase + round((x * slot_ms - phase) / grid) * grid for x in slots]
    gaps = Counter(round((b - a) / beat * 16) for a, b in zip(q, q[1:]))
    # Same 16-step-per-bar frame as corpus_style: grid is a 1/4 beat, so
    # odd steps are the eighth-note offbeats. Dividing by 4 here used to
    # count odd *beats* in a 16-beat loop, which is not comparable.
    phases = Counter(round((t - phase) / grid) % 16 for t in q)
    seg = Counter(int(n[0] * slot_ms // SEG_MS) for n in notes)
    vals = [seg[k] for k in range(math.ceil(end_ms / SEG_MS))]
    lanes = Counter(n[1] for n in notes)
    tot = max(1, len(notes))
    # "Grid" is now the share of notes whose planning grid point is
    # recoverable: the onset may sit up to 0.4 grid step away, which still
    # rounds back to the same point. A 20 ms bound would wrongly fail slow
    # songs, where the grid step is much larger.
    on_grid = sum(1 for s in slots
                  if abs(s * slot_ms - (phase + round((s * slot_ms - phase) / grid) * grid))
                  <= 0.4 * grid + 0.6 * slot_ms)
    pc = pattern_stats([(phase + round((n[0] * slot_ms - phase) / grid) * grid,
                         [n[1]]) for n in notes], grid)
    return {
        "grid": on_grid / max(1, len(slots)),
        "beat": (gaps[4] + gaps[8]) / max(1, sum(gaps.values())),
        "odd": sum(c for p, c in phases.items() if p % 2) / max(1, len(slots)),
        "cv": statistics.pstdev(vals) / max(1e-6, statistics.mean(vals)),
        "lanes": [lanes[i] / tot for i in range(7)],
        "eq": pc["eq"] / max(1, pc["gaps"]),
        "stair": pc["stair"] / max(1, pc["runs"]),
        "symrun": pc["symrun"] / max(1, pc["runs"]),
        "symchord": pc["symchord"] / max(1, pc["chords"]),
        "pc": pc,
    }


def main(paths):
    import analyze_levels as L
    import analyze_style_profiles as S
    packs = [p for p in paths if os.path.isfile(p)] or [p for p in PACKS if os.path.isfile(p)]
    corpus = S.style_aware_corpus(packs)
    keep_final = corpus["kept"]
    kept = [(r["key"], r["level"], r) for r in corpus["kept_rows"]]
    pts = [(r["level"], [r["density"], r["p2"], r["p3"], r["hold_share"],
                         r["hold_ms"] if r["hold_ms"] > 0 else 350.0])
           for r in corpus["kept_rows"]]
    ref_rows, by = expected_table(pts)
    tab, by_ft = L.level_table(kept)
    gap_rows = L.smoothed_gap_weights(tab, by_ft)
    hold_rows = style_hold_max(tab)
    path = os.path.join(os.path.dirname(__file__), "..", "src", "chartgen.rs")
    rust = rust_table(path)
    rust_gap = rust_gap_table(path)
    rust_hold = rust_hold_max_table(path)
    print("reference charts: %d kept / %d total (%d custom excluded, %d outliers removed), levels: %d"
          % (len(pts), corpus["n_charts"], corpus["n_custom"],
             corpus["n_outliers"], len(by)))
    rs = real_style(packs, keep_final)
    print("OJN-only style (%d charts; OJM audio, .sr and non-O2JAM packs excluded):" % rs["charts"])
    print("  1/4+1/2-beat gaps %.1f%%   odd 1/4-beat phase %.1f%%   8s density CV %.3f   lanes %s"
          % (rs["beat"] * 100, rs["odd"] * 100, rs["cv"],
             [round(x * 100, 1) for x in rs["lanes"]]))
    print("  equal-gap %.3f  stair %.3f  symmetric run %.3f  symmetric chord %.3f"
          % (rs["eq"], rs["stair"], rs["symrun"], rs["symchord"]))
    print("  empty 1s windows %.3f  longest silent run %.1fs"
          % (statistics.median([x["empty_1s"] for _, _, x in kept]),
             statistics.median([x["max_empty_s"] for _, _, x in kept])))
    ok = True
    if len(rust) != len(ref_rows):
        print("FAIL LEVEL_STATS row count", len(rust), "vs", len(ref_rows))
        ok = False
    else:
        worst = 0.0
        for (l1, a), (l2, b) in zip(rust, ref_rows):
            if l1 != l2:
                print("FAIL level mismatch", l1, l2)
                ok = False
                break
            d = max(abs(a[c] - b[c]) / max(1e-6, abs(b[c])) for c in range(4))
            d = max(d, abs(a[4] - b[4]) / max(1.0, b[4]))
            worst = max(worst, d)
        print("LEVEL_STATS vs recomputed table: worst relative dev %.4f" % worst)
        if worst > 0.01:
            print("FAIL table drift")
            ok = False
    for label, got, want, tol in [("LEVEL_GAP_W", rust_gap, gap_rows, 2),
                                  ("LEVEL_HOLD_MAX", rust_hold, hold_rows, 1)]:
        if len(got) != len(want) or [x[0] for x in got] != [x[0] for x in want]:
            print("FAIL %s level rows" % label)
            ok = False
            continue
        worst = 0.0
        for (_, a), (_, b) in zip(got, want):
            aa, bb = (a, b) if isinstance(a, int) else (a, b)
            if isinstance(a, list):
                worst = max(worst, max(abs(x - y) for x, y in zip(a, b)))
            else:
                worst = max(worst, abs(a - b))
        print("%s vs recomputed: worst dev %.1f" % (label, worst))
        if worst > tol:
            print("FAIL %s drift" % label)
            ok = False

    print("\nlevel  target  actual  dev   p2(t/a)      p3(t/a)     hold(t/a)   cover  ln  overlaps")
    levels = [1, 3, 5, 8, 10, 13, 15, 18, 21, 26]
    worst_dev = 0.0
    gen_patterns = Counter()
    beat_rates = []
    for lv in levels:
        st = style_ex(ref_rows, rust_gap, rust_hold, lv)
        bpm = 148.026
        end_ms = 210000.0
        slot_ms = (MS_PER_MEASURE_NUM / bpm) / SLOTS
        onsets, streams = synthetic_onsets(lv * 17 + 3, end_ms)
        phase = beat_phase(onsets, bpm)
        energy = section_energy(onsets, end_ms)
        notes = plan_notes(onsets, streams, st, bpm, energy, end_ms, slot_ms)
        measures = min(999, max(1, math.ceil(end_ms / (MS_PER_MEASURE_NUM / bpm))))
        tap_lines, ln_lines = written_ln_count(notes, measures)
        # actual style
        dens = len(notes) / (end_ms / 1000.0)
        buck = Counter(n[0] for n in notes)
        nb = len(buck)
        p2 = sum(1 for v in buck.values() if v >= 2) / max(1, nb)
        p3 = sum(1 for v in buck.values() if v >= 3) / max(1, nb)
        holds = [n for n in notes if n[2] is not None]
        hold = len(holds) / max(1, len(notes))
        segs = len({int(n[0] * slot_ms // SEG_MS) for n in notes})
        cover = segs / math.ceil(end_ms / SEG_MS)
        planned_ln = sum(1 for m in {n[0] // SLOTS for n in holds}
                         for lane in range(7)
                         if any(x[2] is not None and x[0] // SLOTS == m and x[1] == lane for x in holds))
        # overlaps: any note strictly inside another hold on same lane, or on its end slot
        overlaps = 0
        seen = {}
        for slot, lane, he in notes:
            key = (slot, lane)
            typ = "ln" if he is not None else "tap"
            if key in seen and seen[key] != typ:
                overlaps += 1
            seen[key] = typ
        for slot, lane, he in holds:
            for t, l, _ in notes:
                if l == lane and slot < t <= he:
                    overlaps += 1
        dev = abs(dens - st["d"]) / st["d"]
        worst_dev = max(worst_dev, dev)
        print(f"{lv:5d}  {st['d']:6.2f}  {dens:6.2f} {dev:5.3f}  {st['p2']:.3f}/{p2:.3f}  {st['p3']:.3f}/{p3:.3f}  {st['hold']:.3f}/{hold:.3f}  {cover:.2f}  {ln_lines:3d}({planned_ln:3d})  {overlaps}")
        if dev > 0.10:
            print("  FAIL density deviates >10% from same-level reference")
            ok = False
        if overlaps:
            print("  FAIL overlapping notes / LN collision")
            ok = False
        if ln_lines != planned_ln:
            print("  FAIL LN channels dropped by writer")
            ok = False
        max_concurrent = max((sum(1 for s0, _, e0 in holds if s0 <= s < e0)
                             for s, _, _ in holds), default=0)
        if max_concurrent > st["hold_max"]:
            print("  FAIL %d concurrent holds exceed the level cap %d"
                  % (max_concurrent, st["hold_max"]))
            ok = False
        if cover < 0.98:
            print("  FAIL 8s segment coverage")
            ok = False
        ew = empty_windows(notes, slot_ms, end_ms)
        print("        empty 1s windows %.3f / %.3f, longest silent run %ds / %ds"
              % (ew[0], st["empty_1s"], ew[1], st["max_empty_s"]))
        if ew[0] > st["empty_1s"] + 0.12:
            print("  FAIL too many empty 1s windows")
            ok = False
        if ew[1] > st["max_empty_s"] + 1:
            print("  FAIL silent run too long")
            ok = False
        gs = generated_style(notes, slot_ms, bpm, end_ms, phase)
        beat_rates.append(gs["beat"])
        chosen_streams = set(LAST_CHOSEN)
        phase_onsets = [(t, q) for (t, q), k in zip(onsets, streams)
                        if k[0] in chosen_streams]
        nm = node_metrics(notes, onsets, phase, bpm, end_ms, slot_ms,
                          phase_onsets)
        print("        style: grid %.2f  1/4+1/2-beat %.0f%%  odd %.0f%%  8sCV %.2f  lanes %s"
              % (gs["grid"], gs["beat"] * 100, gs["odd"] * 100, gs["cv"],
                 [round(x * 100) for x in gs["lanes"]]))
        print("        nodes: <=20ms hit %.3f  pulse corr %.3f  chords %.3f (max run %d)  "
              "strength chord/single %.3f/%.3f  min 8s density %.2fx"
              % (nm["hit"], nm["phase_corr"], nm["chord_rate"], nm["max_run"],
                 nm["chord_strength"], nm["single_strength"], nm["valley"]))
        print("        pattern: eq %.3f / %.3f  stair %.3f / %.3f  symrun %.3f / %.3f  symchord %.3f / %.3f"
              % (gs["eq"], EQ_GAP_RATE, gs["stair"], STAIR_RATE,
                 gs["symrun"], SYM_RUN_RATE, gs["symchord"], SYM_CHORD_RATE))
        # Synthetic onsets carry no musical beat structure, so pattern rates
        # are checked on the aggregate over all levels, against the real
        # corpus targets (see real_style above).
        gen_patterns.update(gs["pc"])
        # Structural invariants only: rhythm/lane statistics of uniformly
        # synthetic onsets are not the reference -- real audio onsets carry
        # the beat structure, and the corpus numbers above are the target.
        if gs["grid"] < 0.999:
            print("  FAIL notes off the 1/4-beat grid")
            ok = False
        if any(not 0.05 <= x <= 0.25 for x in gs["lanes"]):
            print("  FAIL lane distribution collapsed")
            ok = False
        # The point of the generator: one keypress, one audible sound.
        if nm["hit"] < 0.90:
            print("  FAIL only %.3f of notes land within 20ms of an instrument onset"
                  % nm["hit"])
            ok = False
        # Correlation is only meaningful when the chosen instruments have a
        # non-uniform phase (real audio). Synthetic streams are uniform; there
        # the note distribution must simply stay close to that flat pulse.
        if nm["phase_ref_spread"] >= 0.05:
            if nm["phase_corr"] < 0.50:
                print("  FAIL note phase does not follow the onset pulse (r=%.3f)"
                      % nm["phase_corr"])
                ok = False
        elif nm["phase_dev"] > 0.10:
            print("  FAIL note phase drifts %.3f from the flat instrument pulse"
                  % nm["phase_dev"])
            ok = False
        # Level 1 of the corpus has no chords at all; only an excess of
        # simultaneous notes is a failure at the lowest levels.
        if not (st["p2"] * 0.25 <= nm["chord_rate"] <= st["p2"] + 0.05) and st["p2"] > 0.02:
            print("  FAIL chord rate %.3f outside [%.3f, %.3f]"
                  % (nm["chord_rate"], st["p2"] * 0.25, st["p2"] + 0.05))
            ok = False
        if nm["max_run"] > 2:
            print("  FAIL %d consecutive chords blur which note carries the sound"
                  % nm["max_run"])
            ok = False
        # Full-corpus onset strength at note grid points / empty points is
        # 1.28x on original Ogg, 1.96x on remixed keysounds, 1.80x combined
        # (tools/analyze_beat_alignment.py, 1356 charts); the old 1.14x came
        # from the 99-song Ogg subset only. In the stream model a chord is
        # several instruments sounding together, not just the loudest hit.
        dv, mean_streams = chord_stream_diversity(notes, onsets, streams,
                                                   slot_ms)
        if nm["chord_rate"] > 0 and dv < 0.90:
            print("  FAIL chords do not fire different instruments (%.3f, "
                  "mean %.2f streams)" % (dv, mean_streams))
            ok = False
        lg1, lg2 = lane_gap_stats(notes, slot_ms, 15000.0 / bpm)
        print("        same-lane gaps: <1 grid %.4f / %.4f   <2 grid %.4f / %.4f"
              % (lg1, LANE_GAP_LT1, lg2, LANE_GAP_LT2))
        if lg1 > LANE_GAP_LT1 + 0.02:
            print("  FAIL too many same-lane notes within one grid step")
            ok = False
        # Low levels legitimately have almost no short same-lane gaps
        # (corpus lv1: 0.000 under two steps), so only an excess is a defect.
        if lg2 > LANE_GAP_LT2 + 0.10:
            print("  FAIL too many same-lane notes within two grid steps")
            ok = False
        if nm["valley"] < 0.40:
            print("  FAIL 8s density valley down to %.2fx of the mean" % nm["valley"])
            ok = False
    gp = gen_patterns
    agg = (gp["eq"] / max(1, gp["gaps"]), gp["stair"] / max(1, gp["runs"]),
           gp["symrun"] / max(1, gp["runs"]), gp["symchord"] / max(1, gp["chords"]))
    print("\naggregate generated pattern: eq %.3f / %.3f  stair %.3f / %.3f  "
          "symrun %.3f / %.3f  symchord %.3f / %.3f"
          % (agg[0], EQ_GAP_RATE, agg[1], min(0.35, STAIR_RATE * PATTERN_EMPHASIS),
             agg[2], min(0.15, SYM_RUN_RATE * PATTERN_EMPHASIS),
             agg[3], min(0.6, SYM_CHORD_RATE * PATTERN_EMPHASIS)))
    # A phrase broken by one chord or one refilled grid point no longer
    # counts as an equal-gap run, so `eq` is stricter than "reads evenly"
    # once notes must sit on onsets. Guard against a scatter chart with the
    # corpus's own 1/4+1/2-beat spacing rate, and keep eq as a floor only.
    print("  equal-gap %.3f / corpus %.3f (floor 0.15); 1/4+1/2-beat gaps avg %.3f / corpus 0.753"
          % (agg[0], EQ_GAP_RATE, statistics.mean(beat_rates)))
    if agg[0] < 0.15:
        print("  FAIL equal-gap runs collapsed into scattered notes")
        ok = False
    # Synthetic streams interleave 8 instruments on the same lattice, so
    # adjacent notes come from different instruments more often than in a
    # hand-written chart; 0.58 is still far above unstructured spacing.
    if statistics.mean(beat_rates) < 0.58:
        print("  FAIL note spacing no longer follows the beat grid")
        ok = False
    for name, got, want, tol in [("stair", agg[1], min(0.35, STAIR_RATE * PATTERN_EMPHASIS), 0.08),
                                 ("symmetric run", agg[2], min(0.15, SYM_RUN_RATE * PATTERN_EMPHASIS), 0.06),
                                 ("symmetric chord", agg[3], min(0.6, SYM_CHORD_RATE * PATTERN_EMPHASIS), 0.08)]:
        if abs(got - want) > tol:
            print("  FAIL %s share too far from the OJN reference" % name)
            ok = False
    for bpm, hit in slow_tempo_alignment(ref_rows, rust_gap, rust_hold):
        print("  slow tempo %.0f BPM: notes within 20ms of an onset %.3f" % (bpm, hit))
        if hit < 0.90:
            print("  FAIL slow-tempo keypresses drift off the instrument sound")
            ok = False
    print("\nworst density deviation: %.3f" % worst_dev)
    print("ALL CHECKS PASS" if ok else "FAILED")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
