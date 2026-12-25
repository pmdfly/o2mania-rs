#!/usr/bin/env python3
"""Check generated-chart difficulty against the same-level real OJN charts.

Recomputes the per-level reference table from the supplied OJN packs, compares
it with `LEVEL_STATS` in src/chartgen.rs, then replays chartgen's
plan_times / plan_notes / BMS writer in Python and checks each level's real
note density, chord ratios, hold share, segment coverage and lane overlaps.

    python3 tools/verify_chartgen.py [O2Jam.zip ...]

No Rust toolchain or audio device is needed: the onset lists are synthetic but
roughly shaped like `analyze` output (60..500 ms gaps, normalised strength).
"""

import math
import os
import random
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
    """Per chart: (level, notes/s, p2, p3, hold share, median hold ms)."""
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
                        if ch < 2:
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
                    out.append((lv, notes / dur,
                                sum(1 for v in buck.values() if v >= 2) / nb,
                                sum(1 for v in buck.values() if v >= 3) / nb,
                                tp[2] / notes,
                                statistics.median(lens) if lens else 350.0))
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
    """0.7 * level median + 0.3 * per-chart linear fit, clamped like Rust."""
    coef = [fit(pts, c) for c in range(5)]
    by = defaultdict(list)
    for lv, v in pts:
        by[lv].append(v)
    rows = []
    for lv in sorted(by):
        vs = by[lv]
        m = [statistics.median([v[c] for v in vs]) for c in range(5)]
        v = [0.7 * m[c] + 0.3 * (coef[c][0] + coef[c][1] * lv) for c in range(5)]
        v[0] = max(4.0, min(13.2, v[0]))
        v[1] = max(0.20, min(0.70, v[1]))
        v[2] = max(0.02, min(0.30, v[2]))
        v[3] = max(0.005, min(0.12, v[3]))
        v[4] = max(150.0, min(900.0, v[4]))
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


# ---------- chartgen replay ----------

def hash32(k, s):
    h = ((k * 2654435761) & M64) ^ (int(s * 1000.0) & M64)
    h ^= h >> 16
    return h & 0xffff


def stats_for(rows, difficulty):
    lv = max(1, min(99, difficulty))
    if lv <= rows[0][0]:
        return rows[0][1]
    if lv >= rows[-1][0]:
        return rows[-1][1]
    for i in range(1, len(rows)):
        if lv <= rows[i][0]:
            a, b = rows[i - 1], rows[i]
            f = (lv - a[0]) / (b[0] - a[0])
            return [a[1][c] + (b[1][c] - a[1][c]) * f for c in range(5)]
    return rows[-1][1]


def plan_times(onsets, st, bpm, end_ms, scale):
    avg = 1.0 + st[1] + st[2]
    budget = max(8, int(st[0] * end_ms / 1000.0 / avg * scale))
    segs = max(1, math.ceil(end_ms / SEG_MS))
    out = []
    for seg in range(segs):
        a0 = seg * SEG_MS
        a1 = min((seg + 1) * SEG_MS, end_ms)
        if a1 <= a0:
            continue
        want = max(1, round(budget * (a1 - a0) / end_ms))
        cand = [(t, s) for t, s in onsets if a0 <= t < a1 and s >= 0.08]
        cand.sort(key=lambda x: -x[1])
        cand = cand[:want]
        if len(cand) < want:
            beat = 60000.0 / max(1.0, bpm) / 2.0
            step = max((a1 - a0) / want, min(beat, 100.0))
            t = a0 + step * 0.5
            while len(cand) < want and t < a1:
                cand.append((t, 0.25))
                t += step
        cand.sort(key=lambda x: x[0])
        out.extend(cand)
    return out


def plan_notes_once(onsets, st, bpm, end_ms, slot_ms, scale):
    times = plan_times(onsets, st, bpm, end_ms, scale)
    hold_slots = max(2, round(st[4] / max(0.1, slot_ms)))
    avg = 1.0 + st[1] + st[2]
    hold_every = max(1, round(max(0.05, 1.0 - st[1]) / (max(0.0001, st[3]) * avg)))
    busy = [-1] * 7
    out = []
    last = -1
    singles = 0
    for k, (t, s) in enumerate(times):
        slot = max(0, round(t / slot_ms))
        if slot == last:
            continue
        last = slot
        h = hash32(k, s) % 1000
        count = 3 if h < st[2] * 1000 else 2 if h < st[1] * 1000 else 1
        base = (k * 3 + k // 7) % 7
        single = count == 1
        hold_time = single and singles % hold_every == hold_every // 3
        if single:
            singles += 1
        for j in range(count):
            lane = (base + j * 3) % 7
            if busy[lane] >= slot:
                continue
            hold = hold_time and j == 0
            he = None
            if hold:
                e = min(slot + hold_slots, (slot // SLOTS + 1) * SLOTS - 1)
                if e > slot + 1:
                    busy[lane] = e
                    he = e
            out.append((slot, lane, he))
    return out


def plan_notes(onsets, st, bpm, end_ms, slot_ms):
    target = max(8.0, st[0] * end_ms / 1000.0)
    scale = 1.0
    result = []
    for _ in range(4):
        notes = plan_notes_once(onsets, st, bpm, end_ms, slot_ms, scale)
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
    rnd = random.Random(seed)
    out = []
    t = 0.0
    while t < end_ms:
        t += rnd.uniform(60, 500)
        out.append((t, rnd.uniform(0.1, 1.0)))
    return out


def main(paths):
    packs = [p for p in paths if os.path.isfile(p)] or [p for p in PACKS if os.path.isfile(p)]
    pts = [(lv, v) for lv, *v in reference(packs)]
    ref_rows, by = expected_table(pts)
    rust = rust_table(os.path.join(os.path.dirname(__file__), "..", "src", "chartgen.rs"))
    print("reference charts:", len(pts), "levels:", len(by))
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

    print("\nlevel  target  actual  dev   p2(t/a)      p3(t/a)     hold(t/a)   cover  ln  overlaps")
    levels = [1, 3, 5, 8, 10, 13, 15, 18, 21, 26]
    worst_dev = 0.0
    for lv in levels:
        st = stats_for(ref_rows, lv)
        bpm = 148.026
        end_ms = 210000.0
        slot_ms = (MS_PER_MEASURE_NUM / bpm) / SLOTS
        onsets = synthetic_onsets(lv * 17 + 3, end_ms)
        notes = plan_notes(onsets, st, bpm, end_ms, slot_ms)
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
            for t, l, h2 in notes:
                if l == lane and slot < t <= he:
                    overlaps += 1
        dev = abs(dens - st[0]) / st[0]
        worst_dev = max(worst_dev, dev)
        print(f"{lv:5d}  {st[0]:6.2f}  {dens:6.2f} {dev:5.3f}  {st[1]:.3f}/{p2:.3f}  {st[2]:.3f}/{p3:.3f}  {st[3]:.3f}/{hold:.3f}  {cover:.2f}  {ln_lines:3d}({planned_ln:3d})  {overlaps}")
        if dev > 0.10:
            print("  FAIL density deviates >10% from same-level reference")
            ok = False
        if overlaps:
            print("  FAIL overlapping notes / LN collision")
            ok = False
        if ln_lines != planned_ln:
            print("  FAIL LN channels dropped by writer")
            ok = False
        if cover < 0.98:
            print("  FAIL 8s segment coverage")
            ok = False
    print("\nworst density deviation: %.3f" % worst_dev)
    print("ALL CHECKS PASS" if ok else "FAILED")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
