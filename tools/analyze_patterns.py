#!/usr/bin/env python3
"""Measure 对称 / 等距 / 阶梯 patterns in the supplied real OJN packs.

Only the playable lanes (OJN channels 2..=8) of the kept charts are counted:
OJM audio containers, .sr files and every non-O2JAM example pack are
excluded, and the same 10 outlier charts as verify_chartgen.py are removed.
The constants in src/chartgen.rs (STAIR_RATE / SYM_RUN_RATE /
SYM_CHORD_RATE / STAIR_STEP_W / PHRASE_GAP_W / PHRASE_GAPS) and the
targets in verify_chartgen.py (EQ_GAP_RATE, ...) come from this script.

    python3 tools/analyze_patterns.py [O2Jam.zip ...]

No Rust toolchain or audio device is needed.
"""

import os
import sys
import zipfile
from collections import Counter, defaultdict

import verify_chartgen as V

MS_PER_MEASURE_NUM = 240000.0


def chart_notes(b, h, i):
    bpm, levels, durs, offs = h
    mm = MS_PER_MEASURE_NUM / max(bpm, 1.0)
    out = []
    for m, ch, ev in V.packages(b, offs[i], offs[i + 1]):
        if not 2 <= ch <= 8:
            continue
        for j, v in enumerate(ev):
            value, _, nt = v
            if value == 0 or nt not in (0, 2):
                continue
            t = m * mm + j * mm / max(len(ev), 1)
            out.append((t, [ch - 2]))
    return out, mm / 16.0


def gaps(notes, grid):
    """Histogram of the most common consecutive single-note gaps, in grid
    steps. Drives PHRASE_GAP_W / PHRASE_GAPS in src/chartgen.rs."""
    buck = defaultdict(int)
    for t, _ in notes:
        buck[int(t // 15)] += 1
    singles = sorted(t for t, _ in notes if buck[int(t // 15)] == 1)
    return Counter(round((b - a) / grid, 1)
                   for a, b in zip(singles, singles[1:]))


def steps(notes, grid):
    """Constant-delta histogram of equal-gap single-note runs (deltas 1..6)."""
    buck = defaultdict(list)
    for t, ls in notes:
        buck[int(t // 15)] += ls
    singles = [(t, ls[0]) for t, ls in sorted(notes) if len(buck[int(t // 15)]) == 1]
    sg = [b[0] - a[0] for a, b in zip(singles, singles[1:])]
    eps = grid * 0.05
    out = Counter()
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
            seq = [singles[q][1] for q in range(k, j + 1)]
            dl = [(seq[q] + 7 - seq[q - 1]) % 7 for q in range(1, length)]
            if dl and all(x == dl[0] for x in dl) and dl[0] != 0:
                out[dl[0]] += 1
            k = j + 1
        else:
            k += 1
    return out


def main(paths):
    packs = [p for p in paths if os.path.isfile(p)] or [p for p in V.PACKS if os.path.isfile(p)]
    charts = V.reference(packs)
    kept, keep = V.filter_outliers(charts)
    total = Counter()
    stair = Counter()
    gaphist = Counter()
    for z in packs:
        with zipfile.ZipFile(z) as f:
            for name in f.namelist():
                if not name.lower().endswith(".ojn"):
                    continue
                b = f.read(name)
                h = V.header(b)
                if not h:
                    continue
                for i in range(3):
                    if h[1][i] <= 0 or (z, name, i) not in keep:
                        continue
                    notes, grid = chart_notes(b, h, i)
                    total.update(V.pattern_stats(notes, grid))
                    stair.update(steps(notes, grid))
                    gaphist.update(gaps(notes, grid))
    print("kept charts: %d / %d" % (len(kept), len(charts)))
    print("equal-gap pairs %.4f (%d / %d)"
          % (total["eq"] / max(1, total["gaps"]), total["eq"], total["gaps"]))
    print("stair runs %.4f (%d / %d equal-gap runs)"
          % (total["stair"] / max(1, total["runs"]), total["stair"], total["runs"]))
    print("symmetric runs %.4f (%d / %d)"
          % (total["symrun"] / max(1, total["runs"]), total["symrun"], total["runs"]))
    print("symmetric chords %.4f (%d / %d)"
          % (total["symchord"] / max(1, total["chords"]), total["symchord"], total["chords"]))
    print("stair step weights (delta 1..6):", [stair[d] for d in range(1, 7)])
    print("phrase gap weights (1/2/4 grid steps):",
          [gaphist[d] for d in (1.0, 2.0, 4.0)])


if __name__ == "__main__":
    main(sys.argv[1:])
