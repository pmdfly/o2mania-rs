#!/usr/bin/env python3
"""Measure how the real OJN reference charts scale with their level.

Dimensions (all on the playable lanes 2..=8 of the kept O2JAM charts):
notes/s, inter-note gaps (in 1/4-beat grid steps: 1 / 2 / 4 / other),
simultaneous notes (2 / 3 / 4+), long notes (rate, share, length, maximum
concurrent holds, overlapping seconds), and empty 1-second windows / longest
silent run. Charts clearly above or below the same-level median in several
dimensions are rejected before the per-level table is fitted; the density
column of that table is made monotone in level by verify_chartgen.expected_table.

The Rust constants in src/chartgen.rs (LEVEL_STATS / LEVEL_GAP_W /
LEVEL_HOLD_MAX plus EMPTY_1S / MAX_EMPTY_S) are produced here and
re-checked by verify_chartgen.py.

    python3 tools/analyze_levels.py [O2Jam.zip ...]

No Rust toolchain or audio device is needed.
"""

import math
import os
import statistics
import sys
import zipfile
from collections import Counter, defaultdict

import verify_chartgen as V

MS_PER_MEASURE_NUM = 240000.0
SEG_MS = 8000.0


def chart_events(b, h, i):
    bpm, levels, durs, offs = h
    mm = MS_PER_MEASURE_NUM / max(bpm, 1.0)
    beat = 60000.0 / max(bpm, 1.0)
    notes = []  # (t_ms, lane, note_type)
    for m, ch, ev in V.packages(b, offs[i], offs[i + 1]):
        if not 2 <= ch <= 8:
            continue
        for j, v in enumerate(ev):
            value, _, nt = v
            if value == 0:
                continue
            t = m * mm + j * mm / max(len(ev), 1)
            notes.append((t, ch - 2, nt))
    notes.sort()
    dur = durs[i] or (max((t for t, _, _ in notes), default=0) + 1000.0) / 1000.0
    return notes, dur, beat / 4.0, beat


def features(notes, dur, grid):
    """One chart's rich feature vector, or None when unusable."""
    starts = [(t, l) for t, l, nt in notes if nt in (0, 2)]
    if not starts or dur <= 0:
        return None
    buck = defaultdict(list)
    for t, l in starts:
        buck[int(t // 15)].append(l)
    times = sorted(buck)
    gaps = [(b - a) * 15.0 for a, b in zip(times, times[1:])]
    gh = Counter(round(g / grid) if round(g / grid) in (1, 2, 3, 4) else 5 for g in gaps)
    ch = Counter(len(v) for v in buck.values())
    nb = max(1, len(buck))
    gt = max(1, sum(gh.values()))
    # Holds: pair type 2 with the next type 3 on the same lane.
    opens = {}
    holds = []
    for t, l, nt in notes:
        if nt == 2:
            opens[l] = t
        elif nt == 3 and l in opens:
            holds.append((opens.pop(l), t, l))
    evs = []
    for a, b, _ in holds:
        evs.append((a, 1))
        evs.append((b, -1))
    evs.sort()
    cur = 0
    maxov = 0
    ovtime = 0.0
    prev = None
    for t, d in evs:
        if prev is not None and cur >= 2:
            ovtime += t - prev
        cur += d
        maxov = max(maxov, cur)
        prev = t
    # 1-second windows and the longest silent run.
    w = Counter(int(t * 15 // 1000) for t in times)
    n = max(1, int(dur * 1000 // 1000))
    empty = sum(1 for k in range(n) if w[k] == 0)
    run = 0
    mx = 0
    for k in range(n):
        if w[k] == 0:
            run += 1
            mx = max(mx, run)
        else:
            run = 0
    return dict(
        density=len(starts) / dur,
        gap_med=statistics.median(gaps) if gaps else 0.0,
        gap_grid_med=statistics.median(gaps) / grid if gaps else 0.0,
        g1=gh[1] / gt, g2=gh[2] / gt, g4=gh[4] / gt, g5=(gh[3] + gh[5]) / gt,
        p2=sum(1 for v in buck.values() if len(v) >= 2) / nb,
        p3=sum(1 for v in buck.values() if len(v) >= 3) / nb,
        p4=sum(1 for v in buck.values() if len(v) >= 4) / nb,
        maxch=max(len(v) for v in buck.values()),
        hold_rate=len(holds) / dur,
        hold_share=len(holds) / len(starts),
        hold_ms=statistics.median([b - a for a, b, _ in holds]) if holds else 0.0,
        hold_max_overlap=maxov,
        hold_overlap_s=ovtime / 1000.0,
        empty_1s=empty / n,
        max_empty_s=mx,
        n=len(starts),
        dur=dur,
    )


def collect(paths):
    charts = V.reference(paths)
    kept, keep = V.filter_outliers(charts)
    rows = []
    for z in paths:
        with zipfile.ZipFile(z) as f:
            for name in f.namelist():
                if not name.lower().endswith(".ojn"):
                    continue
                b = f.read(name)
                h = V.header(b)
                if not h:
                    continue
                for i in range(3):
                    lv = h[1][i]
                    if lv <= 0 or (z, name, i) not in keep:
                        continue
                    notes, dur, grid, beat = chart_events(b, h, i)
                    ft = features(notes, dur, grid)
                    if ft:
                        rows.append(((z, name, i), lv, ft))
    return charts, keep, rows


def reject_style_outliers(rows):
    """Second-stage rejection: charts far from their level's median in
    several *style* dimensions at once (density outliers were already
    removed by filter_outliers). Robust log-ratios avoid punishing the many
    zero-hold low-level charts."""
    by = defaultdict(list)
    for _, lv, ft in rows:
        by[lv].append(ft)
    dims = ["gap_med", "g1", "g2", "p2", "p3", "hold_rate", "hold_ms",
            "empty_1s", "max_empty_s"]
    med = {lv: {k: statistics.median([x[k] for x in v]) for k in dims}
           for lv, v in by.items()}
    kept = []
    dropped = []
    for ident, lv, ft in rows:
        bad = []
        for k in dims:
            m = med[lv][k]
            if m < 1e-6:
                continue
            r = (ft[k] + 1e-3) / (m + 1e-3)
            if r > 3.0 or r < 0.28:
                bad.append(k)
        if len(bad) >= 3:
            dropped.append((ident, lv, bad))
        else:
            kept.append((ident, lv, ft))
    return kept, dropped


def level_table(rows):
    by = defaultdict(list)
    for _, lv, ft in rows:
        by[lv].append(ft)
    keys = ["density", "gap_med", "gap_grid_med", "g1", "g2", "g4", "p2", "p3",
            "hold_rate", "hold_share", "hold_ms", "hold_max_overlap",
            "hold_overlap_s", "empty_1s", "max_empty_s"]
    return {lv: {k: statistics.median([x[k] for x in v]) for k in keys}
            for lv, v in by.items()}, by


def smoothed_gap_weights(tab, by):
    """Level-wise phrase-spacing weights, smoothed by the corpus trend.

    Raw per-level gap medians are noisy at levels with 1-2 charts (e.g. level
    20 has 63% 2-step gaps while level 21 has 25%). Fit g1 / g2 / g4 against
    the level, clamp to the observed range, normalise to 10000; g1 grows and
    g4 shrinks with level (corr +0.65 / -0.69), g2 is essentially flat (+0.12).
    """
    levels = sorted(tab)
    n = sum(len(by[l]) for l in levels)
    w = [len(by[l]) for l in levels]

    def fit(key, slope):
        ys = [tab[l][key] for l in levels]
        mx = sum(a * b for a, b in zip(levels, w)) / n
        my = sum(a * b for a, b in zip(ys, w)) / n
        num = sum(wi * (x - mx) * (y - my) for wi, x, y in zip(w, levels, ys))
        den = sum(wi * (x - mx) ** 2 for wi, x in zip(w, levels))
        b = (num / den) * slope if den else 0.0
        return lambda lv: max(0.01, my + b * (lv - mx))
    f1, f2, f4 = fit("g1", 1.0), fit("g2", 0.3), fit("g4", 1.0)
    out = []
    for lv in levels:
        v = [max(0.01, f(lv)) for f in (f1, f2, f4)]
        s = sum(v)
        out.append((lv, [round(10000 * x / s) for x in v]))
    return out


def rust_tables(rows):
    """The same fit as verify_chartgen.expected_table plus the new tables."""
    pts = [(lv, [ft["density"], ft["p2"], ft["p3"], ft["hold_share"],
                 ft["hold_ms"] if ft["hold_ms"] > 0 else 350.0])
           for _, lv, ft in rows]
    main, _ = V.expected_table(pts)
    tab, by = level_table(rows)
    levels = sorted(tab)
    # Gap weights: raw 1/2/4-step gap shares, interpolated like LEVEL_STATS.
    gap = smoothed_gap_weights(tab, by)
    empty = []
    for lv in levels:
        t = tab[lv]
        empty.append((lv, round(t["empty_1s"], 3), int(round(t["max_empty_s"]))))
    # Raw per-level hold maxima are noisy at single-chart levels; the Rust
    # table uses the same smoothed ceiling the verifier checks against.
    hold_max = V.style_hold_max(tab)
    return main, gap, empty, hold_max, tab, by


def main(paths):
    packs = [p for p in paths if os.path.isfile(p)] or [p for p in V.PACKS if os.path.isfile(p)]
    charts, keep, rows = collect(packs)
    kept, dropped = reject_style_outliers(rows)
    print("reference: %d charts, %d density-outliers removed, %d style-outliers removed, %d kept"
          % (len(charts), len(charts) - len(keep), len(dropped), len(kept)))
    print("style outliers (identity, level, offending dimensions):")
    for ident, lv, bad in dropped[:40]:
        print("  ", os.path.basename(ident[1]), ident[2], lv, ",".join(bad))
    tab, by = level_table(kept)
    keys = ["density", "gap_med", "gap_grid_med", "g1", "g2", "g4", "p2", "p3",
            "hold_rate", "hold_share", "hold_ms", "hold_max_overlap",
            "hold_overlap_s", "empty_1s", "max_empty_s"]
    print("\nlevel   n " + " ".join("%9s" % k for k in keys))
    for lv in sorted(tab):
        print("%5d %3d " % (lv, len(by[lv]))
              + " ".join("%9.3f" % tab[lv][k] for k in keys))
    print("\ncorrelation with level:")
    lvs = sorted(tab)
    for k in keys:
        xs = lvs
        ys = [tab[l][k] for l in lvs]
        mx, my = statistics.mean(xs), statistics.mean(ys)
        den = math.sqrt(sum((a - mx) ** 2 for a in xs) * sum((b - my) ** 2 for b in ys))
        print("  %-18s %+.3f" % (k, sum((a - mx) * (b - my) for a, b in zip(xs, ys)) / den if den else 0))
    main_tab, gap, empty, hold_max, _, _ = rust_tables(kept)
    print("\nLEVEL_STATS (level, notes/s, p2, p3, hold share, hold ms):")
    for lv, v in main_tab:
        print("    (%d, %.4f, %.4f, %.4f, %.4f, %.1f)," %
              (lv, v[0], v[1], v[2], v[3], v[4]))
    print("\nLEVEL_GAP_W (level, [w1, w2, w4]):")
    for lv, w in gap:
        print("    (%d, [%d, %d, %d])," % (lv, w[0], w[1], w[2]))
    print("\nLEVEL_EMPTY (level, empty 1s rate, max silent seconds):")
    for lv, e, m in empty:
        print("    (%d, %.3f, %d)," % (lv, e, m))
    print("\nLEVEL_HOLD_MAX (level, max concurrent holds):")
    for lv, m in hold_max:
        print("    (%d, %d)," % (lv, m))


if __name__ == "__main__":
    main(sys.argv[1:])
