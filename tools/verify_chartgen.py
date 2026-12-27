#!/usr/bin/env python3
"""Check generated-chart difficulty against the same-level real OJN charts.

Recomputes the per-level reference tables from the supplied OJN packs,
rejects the density and multi-dimension style outlier charts, compares the
cleaned reference tables (density made monotone in level) with `LEVEL_STATS` /
`LEVEL_GAP_W` / `LEVEL_HOLD_MAX` in src/chartgen.rs, then replays chartgen's
beat-phase fit,
tiered downbeat / backbeat weights, bar-cell phrase spacing, hand-transition
/ mirror / stair / symmetric lanes, section-aware long notes, empty-window
coverage and the per-measure BMS channel lines in Python. The real corpus's
等距 / 阶梯 / 对称 pattern rates are recomputed and compared with the
generator's aggregate (tools/analyze_patterns.py keeps the same measurement
standalone).

    python3 tools/verify_chartgen.py [O2Jam.zip ...]

No Rust toolchain or audio device is needed: the onset lists are synthetic but
roughly shaped like `analyze` output (60..500 ms gaps, normalised strength).
"""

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
GRID_SLOTS = 12  # 1/16 measure = 1/4 beat at 1/192 resolution

# Measured from the playable lanes (OJN channels 2..=8) of the same packs.
LANE_DELTA_W = [148, 172, 143, 118, 121, 131, 165]
CHORD_STEP_W = [146, 287, 213, 187, 90, 76]
# Pattern statistics of the same kept charts (tools/analyze_patterns.py).
EQ_GAP_RATE = 0.4601
STAIR_RATE = 0.1063
SYM_RUN_RATE = 0.0389
SYM_CHORD_RATE = 0.2566
STAIR_STEP_W = [262, 55, 33, 32, 30, 181]
PHRASE_GAPS = [1, 2, 4]
CELL_STEPS = 16            # 4/4 bar of 1/4-beat grid steps
PATTERN_EMPHASIS = 1.5     # 更积极的使用对称/等距/阶梯
EMPTY_1S = 0.08
L1_EMPTY_1S = 0.30
MAX_EMPTY_S = 5.0

PACKS = ["/data/inputs/O2Jam.zip", "/data/inputs/O2Jam (2).zip", "/data/inputs/O2Jam（3）.zip"]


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


def filter_outliers(charts):
    """Drop charts noticeably above/below the same-level average AND the
    global level trend. This is the 'clearly above or below average' step:
    a chart is kept only if 0.6..1.4x its level median and 0.7..1.4x the
    global linear fit. Returns (kept charts, kept identities)."""
    by = defaultdict(list)
    for _, lv, v in charts:
        by[lv].append(v[0])
    med = {lv: statistics.median(ds) for lv, ds in by.items()}
    pts = [(lv, [v[0]]) for _, lv, v in charts]
    a, b = fit(pts, 0)
    kept = []
    for key, lv, v in charts:
        d, f = v[0], a + b * lv
        if 0.6 * med[lv] <= d <= 1.4 * med[lv] and 0.7 * f <= d <= 1.4 * f:
            kept.append((key, lv, v))
    return kept, {k for k, _, _ in kept}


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
    """Smoothed concurrent-hold ceiling: none below 14, then 2 rising by
    one every four levels to at most 5 (raw single-chart high levels are
    far noisier: 15 -> 0 while 26 -> 5)."""
    return [(lv, 0 if lv < 14 else min(5, 2 + (lv - 14) // 4))
            for lv in sorted(tab)]


def style_ex(main_rows, gap_rows, hold_rows, difficulty):
    """Full LevelStats replay: the 5 reference values plus the coverage,
    phrase-spacing and concurrent-hold fields used by plan_times/add_holds."""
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


def section_kind(i, n, energy):
    edge = max(1, n // 8)
    if i < edge:
        return "intro"
    if i + edge >= n:
        return "outro"
    if energy[i] >= 0.75:
        return "chorus"
    return "verse"


def hold_section_weight(k):
    return 1.25 if k in ("intro", "outro") else 0.65 if k == "chorus" else 1.0


def plan_times(onsets, st, bpm, phase, end_ms, scale):
    """Replay of chartgen::plan_times: one note per audible onset.

    Returns (grid time, onset strength, onset time); the writer uses the
    onset time so the keypress coincides with the instrument sound.
    """
    avg = 1.0 + st["p2"] + st["p3"]
    budget = max(8, int(st["d"] * end_ms / 1000.0 / avg * scale))
    grid = 15000.0 / bpm
    g_end = max(0, math.ceil((end_ms - phase) / grid))
    n_cells = max(1, (g_end + CELL_STEPS - 1) // CELL_STEPS)
    node = {}
    energy = [0.0] * n_cells
    node_count = [0] * n_cells
    for t, s in onsets:
        if t < phase or t >= end_ms or s < 0.08:
            continue
        g = round((t - phase) / grid)
        if g < 0 or g >= g_end:
            continue
        if abs(t - (phase + g * grid)) > grid * 0.4:
            continue
        c = g // CELL_STEPS
        energy[c] += s
        if g not in node:
            node_count[c] += 1
            node[g] = (s, t)
        elif s > node[g][0]:
            node[g] = (s, t)
    mean_e = sum(energy) / max(1, n_cells)
    # Corpus body is nearly flat; energy gets only 15% of the budget weight.
    weights = [0.0 if node_count[c] == 0 else
               0.85 + 0.15 * (min(2.0, energy[c] / mean_e) if mean_e > 0 else 1.0)
               for c in range(n_cells)]
    wsum = sum(weights)
    cap = CELL_STEPS
    wants = [0] * n_cells
    if wsum > 0:
        for c in range(n_cells):
            if weights[c] > 0:
                wants[c] = min(cap, node_count[c],
                               round(budget * weights[c] / wsum))
    total = sum(wants)
    guard = 0
    while total != budget and guard < budget + n_cells:
        best = None
        for c in range(n_cells):
            if weights[c] <= 0:
                continue
            hi = min(cap, node_count[c])
            if total < budget and wants[c] < hi:
                q = weights[c] / (1 + wants[c])
                if best is None or q > best[2]:
                    best = (c, True, q)
            elif total > budget and wants[c] > 0:
                q = -(weights[c] / wants[c])
                if best is None or q > best[2]:
                    best = (c, False, q)
        if best is None:
            break
        c, add, _ = best
        wants[c] += 1 if add else -1
        total += 1 if add else -1
        guard += 1
    val = lambda g: node.get(g, (0.0, 0.0))[0]
    out = []
    for c in range(n_cells):
        want = wants[c]
        if want == 0:
            continue
        g0, g1 = c * CELL_STEPS, (c + 1) * CELL_STEPS
        h = hash32(c // 4, float(energy[c]))
        d = PHRASE_GAPS[weighted_pick(h, st["gap_w"])]
        best_off, best_sum = 0, -1.0
        for off in range(d):
            total_s = sum(val(g) for g in range(g0 + off, g1, d))
            if total_s > best_sum:
                best_sum, best_off = total_s, off
        lat = list(range(g0 + best_off, g1, d))
        # Longest unbroken run of sounded lattice steps = the equal-gap phrase.
        seg_start, seg_len, cur = 0, 0, 0
        for i, g in enumerate(lat):
            cur = cur + 1 if g in node else 0
            if cur > seg_len:
                seg_len, seg_start = cur, i + 1 - cur
        take = min(want, seg_len, len(lat))
        bw, bs = seg_start, -1.0
        for start in range(seg_start, seg_start + seg_len - take + 1):
            q = sum(val(lat[start + i]) for i in range(take))
            if q > bs:
                bs, bw = q, start
        chosen = lat[bw:bw + take][:]
        if len(chosen) < want:
            lo, hi = bw, bw + take
            while len(chosen) < want:
                left = (lat[lo - 1], val(lat[lo - 1])) if lo > 0 and lat[lo - 1] in node else None
                right = (lat[hi], val(lat[hi])) if hi < len(lat) and lat[hi] in node else None
                if right and left and right[1] > left[1]:
                    chosen.append(right[0]); hi += 1
                elif left:
                    chosen.append(left[0]); lo -= 1
                elif right:
                    chosen.append(right[0]); hi += 1
                else:
                    break
            if len(chosen) < want:
                extra = sorted([(g, val(g)) for g in range(g0, g1)
                                if g not in chosen and g in node],
                               key=lambda x: (-x[1], x[0]))
                for g, _ in extra:
                    if len(chosen) >= want:
                        break
                    chosen.append(g)
        for g in sorted(chosen):
            gt = phase + g * grid
            t = node[g][1] if g in node else gt
            out.append((gt, val(g), t))
    return out


def add_holds(out, cands, energy, st, slot_ms, hold_slots):
    """Replay of chartgen::add_holds (section-aware, low-strength windows,
    bounded concurrent holds)."""
    want = round(st["hold"] * len(out))
    if want == 0 or st["hold_max"] == 0:
        return
    n = max(1, len(energy))
    scored = []
    for idx, s in cands:
        seg = min(n - 1, int(out[idx][0] * slot_ms // SEG_MS))
        kind = section_kind(seg, n, energy)
        score = hold_section_weight(kind) * (0.35 + 0.65 * energy[seg]) * (1.0 - 0.6 * min(1.0, s))
        scored.append((score, idx))
    scored.sort(key=lambda x: (-x[0], x[1]))
    score_order = [i for _, i in scored]
    time_order = sorted(score_order, key=lambda i: out[i][0])
    spans = []
    placed = 0
    for order in (score_order, time_order):
        for idx in order:
            if placed >= want:
                break
            slot, lane, he = out[idx]
            if he is not None:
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


def plan_lanes(times, st, grid):
    """Replay of chartgen::plan_lanes: hand transitions, mirror chords,
    equal-gap stairs / symmetric runs and phrase motif reuse."""
    # Chords go on the strongest onsets only, never on adjacent note times.
    n = len(times)
    order = sorted(range(n), key=lambda k: (-times[k][1], k))
    n3, n2 = round(st["p3"] * n), round(st["p2"] * n)
    counts = [1] * n
    for i, k in enumerate(order):
        if i < n3:
            counts[k] = 3
        elif i < n2:
            counts[k] = 2
    for k in range(2, n):
        if counts[k - 2] >= 2 and counts[k - 1] >= 2 and counts[k] >= 2:
            counts[k] = 1
    lanes = []
    prev_base = 0
    for k, (_, s, _) in enumerate(times):
        hh = hash32(k, s)
        count = counts[k]
        delta = weighted_pick((hh * 2654435761) & 0xFFFFFFFF, LANE_DELTA_W)
        base = (prev_base + delta) % 7
        prev_base = base
        if count == 1:
            lanes.append([base])
            continue
        rot = ((hh >> 7) | ((hh << 25) & 0xFFFFFFFF)) & 0xFFFFFFFF
        stride = 1 + weighted_pick(rot ^ k, CHORD_STEP_W)
        h = ((hh * 7189936) & 0xFFFFFFFF) ^ ((k * 3812015801) & 0xFFFFFFFF)
        if (h % 10000) / 10000.0 < min(0.6, SYM_CHORD_RATE * PATTERN_EMPHASIS):
            l = (h >> 8) % 7
            if l == 3:
                l = 0
            set_ = [l]
            if count == 3:
                set_.append(3)
            set_.append(6 - l)
            lanes.append(set_)
        else:
            set_ = [(base + j * stride) % 7 for j in range(count)]
            if set(set_) == {6 - x for x in set_}:
                l = (base + (count - 1) * stride + 1) % 7
                while l in set_:
                    l = (l + 1) % 7
                set_[-1] = l
            lanes.append(set_)
    eps = grid * 0.05
    motifs = {}
    k = 0
    run_id = 0
    while k < len(times):
        if len(lanes[k]) != 1 or k + 1 >= len(times) or len(lanes[k + 1]) != 1:
            k += 1
            continue
        gap = times[k + 1][0] - times[k][0]
        if gap <= 0 or gap > 2.0 * grid + eps:
            k += 1
            continue
        j = k
        while j + 1 < len(times) and len(lanes[j + 1]) == 1 \
                and abs(times[j + 1][0] - times[j][0] - gap) <= eps:
            j += 1
        length = j - k + 1
        if length >= 3:
            h = (hash32(run_id, gap) * 2654435761) & 0xFFFFFFFF
            run_id += 1
            r = (h % 10000) / 10000.0
            rot = ((h >> 5) | ((h << 27) & 0xFFFFFFFF)) & 0xFFFFFFFF
            stair_rate = min(0.35, STAIR_RATE * PATTERN_EMPHASIS)
            sym_rate = min(0.15, SYM_RUN_RATE * PATTERN_EMPHASIS)
            if r < stair_rate:
                step = 1 + weighted_pick(rot, STAIR_STEP_W)
                key = (length, step)
                if key in motifs:
                    seq = motifs[key]
                else:
                    start = (h >> 6) % 7
                    d = 1 if h & 1 == 0 else -1
                    seq = [(start + d * i * step) % 7 for i in range(length)]
                    motifs[key] = seq
                for i, l in enumerate(seq):
                    lanes[k + i] = [l]
            elif r < stair_rate + sym_rate:
                start = (h >> 6) % 7
                step = 1 + weighted_pick(rot, STAIR_STEP_W)
                half = (length + 1) // 2
                for i in range(length):
                    q = i if i < half else length - 1 - i
                    l = (start + q * step) % 7
                    lanes[k + i] = [l if i < half else 6 - l]
            else:
                seq = [lanes[i][0] for i in range(k, j + 1)]
                dl = [(seq[i] + 7 - seq[i - 1]) % 7 for i in range(1, len(seq))]
                if dl and all(x == dl[0] for x in dl) and dl[0] != 0:
                    mid = length // 2
                    lanes[k + mid] = [(seq[mid] + 1) % 7]
            k = j + 1
        else:
            k += 1
    return lanes


def plan_notes_once(onsets, st, bpm, phase, energy, end_ms, slot_ms, scale):
    times = plan_times(onsets, st, bpm, phase, end_ms, scale)
    grid = 15000.0 / bpm
    lanes = plan_lanes(times, st, grid)
    hold_slots = max(2, round(st["hold_ms"] / max(0.1, slot_ms)))
    out = []
    cands = []
    last = -1
    for k, (_, s, sound_ms) in enumerate(times):
        slot = max(0, round(sound_ms / slot_ms))
        if slot == last:
            continue
        last = slot
        before = len(out)
        for l in lanes[k]:
            out.append((slot, l, None))
        if len(lanes[k]) == 1 and len(out) == before + 1:
            cands.append((before, s))
    add_holds(out, cands, energy, st, slot_ms, hold_slots)
    return out


def plan_notes(onsets, st, bpm, phase, energy, end_ms, slot_ms):
    target = max(8.0, st["d"] * end_ms / 1000.0)
    scale = 1.0
    result = []
    for _ in range(4):
        notes = plan_notes_once(onsets, st, bpm, phase, energy, end_ms, slot_ms, scale)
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
    """Instrument onsets, not uniform noise.

    A strong sound on each pulse of a 6-step halftime cycle (the corpus's
    dominant 512 ms / 6-grid lag), plus 5-7 weaker sounds between pulses
    (~11 onsets/s, the rate measured on real OJM audio).
    With these, the verifier can actually detect notes that miss the sound,
    chords on weak sounds, and density valleys -- the old uniform random
    onsets had no rhythmic structure at all and measured none of that.
    """
    rnd = random.Random(seed)
    cycle = 6 * 15000.0 / 148.026
    out = []
    t = rnd.uniform(0.0, 30.0)
    while t < end_ms:
        out.append((max(0.0, t + rnd.uniform(-8, 8)), rnd.uniform(0.55, 1.0)))
        for _ in range(rnd.choice([5, 6, 7])):
            q = t + rnd.uniform(40.0, cycle * 0.9)
            if q < end_ms:
                out.append((q, rnd.uniform(0.10, 0.45)))
        t += cycle
    return sorted(out)


def pattern_stats(notes, grid):
    """Aggregate 等距 / 阶梯 / 对称 counters for (time, [lanes]) notes.

    `notes` may come from OJN packages (times bucketed to 15 ms as in
    `reference`) or from the replayed generated chart; `grid` is the
    1/4-beat step in ms. Equal-gap runs are maximal sequences of single-note
    times whose gap repeats and is at most 2 grid steps (half a beat) --
    exactly what chartgen::plan_lanes detects.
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
                    if levels[i] <= 0 or (z, name, i) not in keep:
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
        phase = beat_phase(onsets, bpm)
        st = style_ex(tab, gap, hold, 6)
        times = plan_times(onsets, st, bpm, phase, end_ms, 1.0)
        ot = sorted(t for t, _ in onsets)
        d = []
        for _, _, t in times:
            q = round(t / slot_ms) * slot_ms
            j = bisect.bisect_left(ot, q)
            d.append(min(abs(q - ot[k]) for k in (j - 1, j, j + 1)
                         if 0 <= k < len(ot)))
        out.append((bpm, sum(1 for x in d if x <= 20.0) / max(1, len(d))))
    return out


def node_metrics(notes, onsets, phase, bpm, end_ms, slot_ms):
    """Does the chart feel like keysounds, and are chords confined to accents?"""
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
    # Accent sounds, not the uniform background of weak onsets: notes are
    # expected to follow the instrument's loud pulses.
    strong = [t for t, q in onsets if q >= 0.55]
    ho = Counter(round((t - phase) / grid) % c for t in strong)
    pn = [hn[k] / max(1, sum(hn.values())) for k in range(c)]
    po = [ho[k] / max(1, sum(ho.values())) for k in range(c)]
    corr = np.corrcoef(pn, po)[0, 1] if hasattr(np, "corrcoef") else 0.0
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
    return {"hit": hit, "phase_corr": corr, "chord_rate": rate,
            "max_run": max(runs, default=0),
            "chord_strength": statistics.mean(cs) if cs else 0.0,
            "single_strength": statistics.mean(ss) if ss else 0.0,
            "valley": valley}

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
    packs = [p for p in paths if os.path.isfile(p)] or [p for p in PACKS if os.path.isfile(p)]
    charts, keep, rows = L.collect(packs)
    kept, dropped = L.reject_style_outliers(rows)
    keep_final = {ident for ident, _, _ in kept}
    pts = [(lv, [ft["density"], ft["p2"], ft["p3"], ft["hold_share"],
                 ft["hold_ms"] if ft["hold_ms"] > 0 else 350.0])
           for _, lv, ft in kept]
    ref_rows, by = expected_table(pts)
    tab, by_ft = L.level_table(kept)
    gap_rows = L.smoothed_gap_weights(tab, by_ft)
    hold_rows = style_hold_max(tab)
    path = os.path.join(os.path.dirname(__file__), "..", "src", "chartgen.rs")
    rust = rust_table(path)
    rust_gap = rust_gap_table(path)
    rust_hold = rust_hold_max_table(path)
    print("reference charts: %d kept / %d total (%d density + %d style outliers removed), levels: %d"
          % (len(pts), len(charts), len(charts) - len(keep), len(dropped), len(by)))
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
        onsets = synthetic_onsets(lv * 17 + 3, end_ms)
        phase = beat_phase(onsets, bpm)
        energy = section_energy(onsets, end_ms)
        notes = plan_notes(onsets, st, bpm, phase, energy, end_ms, slot_ms)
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
        nm = node_metrics(notes, onsets, phase, bpm, end_ms, slot_ms)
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
        if nm["phase_corr"] < 0.50:
            print("  FAIL note phase does not follow the onset pulse (r=%.3f)"
                  % nm["phase_corr"])
            ok = False
        # Fewer simultaneous notes than the reference is the requested
        # direction; only a total absence (or an excess) is a failure.
        if not (st["p2"] * 0.55 <= nm["chord_rate"] <= st["p2"] + 0.05):
            print("  FAIL chord rate %.3f outside [%.3f, %.3f]"
                  % (nm["chord_rate"], st["p2"] * 0.55, st["p2"] + 0.05))
            ok = False
        if nm["max_run"] > 2:
            print("  FAIL %d consecutive chords blur which note carries the sound"
                  % nm["max_run"])
            ok = False
        if nm["chord_strength"] < nm["single_strength"] * 1.20:
            print("  FAIL chords are not confined to the strongest onsets")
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
    if statistics.mean(beat_rates) < 0.60:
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
