#!/usr/bin/env python3
"""Difficulty-slot style analysis for the chart generator.

The three OJN difficulty slots (0=简单 / 1=普通 / 2=困难) carry their own
chord-and-run habits *on top of* the level axis. This script re-measures those
habits from the style-aware kept corpus and emits the DIFF_STYLE literal used
by src/chartgen.rs, plus a "no split needed" table for the constants that are
level- or corpus-global.

Everything is a read-only replay of the existing analysers:

  * style_aware_corpus (known custom charts excluded, style outliers removed)
  * analyze_levels.features, level_table, smoothed_gap_weights
  * analyze_patterns.pattern_stats / steps / shape_weights / gaps / normalized
  * verify_chartgen.expected_table / style_hold_max

Method for "does this depend on the difficulty slot": for every level that has
all three slots, take the median of the slot's charts at that level, divide by
the median of all charts at that level, then take the median over levels. The
same-song triples (songs with all three slots kept) give a paired cross-check.

    python3 tools/analyze_difficulty_styles.py [--rust]

--rust prints the Rust literal instead of the human-readable report.

No Rust toolchain, audio device or write access is needed.
"""
import os
import statistics
import sys
import zipfile
from collections import Counter, defaultdict

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import analyze_levels as A
import analyze_patterns as P
import analyze_style_profiles as S
import verify_chartgen as V

NAMES = ["简单", "普通", "困难"]
PROFILE_DIMS = S.PROFILE_DIMS
RUST_STEP_W = [427, 75, 48, 58, 60, 333]


def corpus():
    packs = [p for p in V.PACKS if os.path.isfile(p)]
    c = S.style_aware_corpus(packs)
    return packs, c["kept"], c["kept_rows"], c["ctx"]


def level_adjusted(rows, dims):
    """median over levels of (slot median / level median), one ratio per dim."""
    bylv = defaultdict(lambda: defaultdict(list))
    for r in rows:
        bylv[r["level"]][r["diff"]].append(r)
    acc = {d: {i: [] for i in range(3)} for d in dims}
    levels = 0
    for lv, g in bylv.items():
        if not all(g[i] for i in range(3)):
            continue
        levels += 1
        for d in dims:
            base = statistics.median([x[d] for i in range(3) for x in g[i]])
            if abs(base) < 1e-6:
                continue
            for i in range(3):
                acc[d][i].append(statistics.median([x[d] for x in g[i]]) / base)
    return {d: [statistics.median(acc[d][i]) for i in range(3)] for d in dims}, {
        d: len(acc[d][0]) for d in dims
    }, levels


def pattern_by_diff(packs, keep, rows):
    agg = {i: dict(n=0, ps=Counter(), steps=Counter(), delta=Counter(),
                   chord=Counter(), gaps=Counter()) for i in range(3)}
    per_song = defaultdict(dict)
    level_of = {r["key"]: r["level"] for r in rows}
    for z in packs:
        with zipfile.ZipFile(z) as f:
            for name in f.namelist():
                if not name.lower().endswith(".ojn"):
                    continue
                b = f.read(name)
                h = V.header(b)
                if not h:
                    continue
                pack = os.path.basename(z)
                for i in range(3):
                    key = (pack, name, i)
                    if key not in keep:
                        continue
                    notes, grid = P.chart_notes(b, h, i)
                    ps = V.pattern_stats(notes, grid)
                    st = P.steps(notes, grid)
                    d, cw = P.shape_weights(notes)
                    gh = P.gaps(notes, grid)
                    a = agg[i]
                    a["n"] += 1
                    for k, v in ps.items():
                        a["ps"][k] += v
                    a["steps"].update(st)
                    a["delta"].update(d)
                    a["chord"].update(cw)
                    a["gaps"].update(gh)
                    per_song[(pack, name)][i] = dict(
                        stair=ps["stair"] / max(1, ps["runs"]),
                        symrun=ps["symrun"] / max(1, ps["runs"]),
                        symchord=ps["symchord"] / max(1, ps["chords"]),
                        p2=next(r["p2"] for r in rows if r["key"] == key),
                        level=level_of[key],
                    )
    out = {}
    for i in range(3):
        a = agg[i]
        p = a["ps"]
        out[i] = dict(
            n=a["n"],
            eq=p["eq"] / max(1, p["gaps"]),
            stair=p["stair"] / max(1, p["runs"]),
            symrun=p["symrun"] / max(1, p["runs"]),
            symchord=p["symchord"] / max(1, p["chords"]),
            step_w=P.normalized(a["steps"], range(1, 7)),
            lane_delta_w=P.normalized(a["delta"], range(7)),
            chord_step_w=P.normalized(a["chord"], range(1, 7)),
            gap_hist=[a["gaps"][k] for k in (1.0, 2.0, 4.0)],
        )
    triples = [v for v in per_song.values() if len(v) == 3]
    paired = {}
    for k in ("stair", "symrun", "symchord", "p2"):
        paired[k] = [
            statistics.median([v[i][k] / max(1e-6, v[0][k]) for v in triples])
            for i in range(3)
        ]
    return out, len(triples), paired


def no_split_table(rows, packs, keep):
    """Evidence that the level/global constants do not need a diff axis."""
    dims = ["density", "hold_ms", "hold_max_overlap", "g1", "g2", "g4",
            "gap_grid_med"]
    ratios, counts, _ = level_adjusted(rows, dims)
    table = {d: ratios[d] for d in dims}
    # LEVEL_GAP_W: per-diff smoothed_gap_weights vs the Rust global table.
    import re
    rs_path = os.path.join(os.path.dirname(os.path.abspath(__file__)),
                           "..", "src", "chartgen.rs")
    with open(rs_path, encoding="utf-8") as f:
        text = f.read()
    block = text[text.index("const LEVEL_GAP_W"):]
    block = block[:block.index("];")]
    rust_gap = {int(a): [int(b), int(c), int(d)] for a, b, c, d in
                re.findall(r"\((\d+),\s*\[(\d+),\s*(\d+),\s*(\d+)\]\)", block)}
    gap_dev = []
    for i in range(3):
        tab, by = A.level_table([(r["key"], r["level"], r) for r in rows
                                if r["diff"] == i])
        g = {lv: w for lv, w in A.smoothed_gap_weights(tab, by)}
        common = sorted(set(g) & set(rust_gap))
        gap_dev.append(statistics.median([
            sum(abs(g[lv][j] - rust_gap[lv][j]) for j in range(3)) / 20000
            for lv in common
        ]))
    table["level_gap_w_L1"] = gap_dev
    # apply_style: level-adjusted 8-dim BPM-band ratios vs the whole corpus.
    def band_ratios(sub, ctx):
        by = defaultdict(list)
        for r in sub:
            by[r["level"]].append(r)
        base = {lv: {k: statistics.median([x[k] for x in v]) for k in PROFILE_DIMS}
                for lv, v in by.items()}
        acc = defaultdict(lambda: defaultdict(list))
        for r in sub:
            for k in PROFILE_DIMS:
                m = base[r["level"]][k]
                if m >= 1e-6:
                    acc[ctx[r["key"]]["band"]][k].append((r[k] + 1e-3) / (m + 1e-3))
        return {b: {k: statistics.median(v) for k, v in d.items()}
                for b, d in acc.items()}
    return table, counts


def rust_literal(styles, ratios, counts, paired, triples):
    def f(x):
        return "%.4f" % x
    lines = [
        "/// Difficulty-slot chord/run style, measured on the kept OJN corpus.",
        "/// Level-adjusted slot/level medians; generated by",
        "/// `tools/analyze_difficulty_styles.py --rust`.",
        "pub const DIFF_STYLE: [DiffStyle; 3] = [",
    ]
    for i, s in styles.items():
        lines.append("    DiffStyle { // %s" % NAMES[i])
        lines.append("        chord_mul: [%s, %s]," % (
            f(ratios["p2"][i]), f(ratios["p3"][i])))
        lines.append("        hold_mul: %s," % f(ratios["hold_share"][i]))
        lines.append("        sym_chord: %s," % f(s["symchord"]))
        lines.append("        sym_run: %s," % f(s["symrun"]))
        lines.append("        chord_step_w: %s," % s["chord_step_w"])
        lines.append("        lane_delta_w: %s," % s["lane_delta_w"])
        lines.append("    },")
    lines.append("];")
    return "\n".join(lines)


def main(argv):
    packs, keep, rows, ctx = corpus()
    ratios, counts, levels = level_adjusted(
        rows, ["p2", "p3", "p4", "hold_share", "density", "hold_ms"])
    styles, triples, paired = pattern_by_diff(packs, keep, rows)
    table, table_counts = no_split_table(rows, packs, keep)

    if "--rust" in argv:
        print(rust_literal(styles, ratios, counts, paired, triples))
        return

    print("packs=%d playable charts=%d kept=%d" % (len(packs), len(rows), len(keep)))
    print("\n=== DIFF_STYLE (level-adjusted, %d levels with all 3 slots) ===" % levels)
    for d in ("p2", "p3", "p4", "hold_share"):
        print("  %-12s %s   (n=%d)" % (
            d, " ".join("%.3f" % x for x in ratios[d]), counts[d]))
    for i in range(3):
        s = styles[i]
        print("  %s n=%d symchord=%.4f symrun=%.4f stair=%.4f eq=%.4f" % (
            NAMES[i], s["n"], s["symchord"], s["symrun"], s["stair"], s["eq"]))
        print("     chord_step_w=%s" % s["chord_step_w"])
        print("     lane_delta_w=%s" % s["lane_delta_w"])
        print("     step_w=%s  L1 vs Rust=%.3f" % (
            s["step_w"], sum(abs(x / sum(s["step_w"]) - y / sum(RUST_STEP_W))
                             for x, y in zip(s["step_w"], RUST_STEP_W))))
    print("\n=== same-song triples: %d ===" % triples)
    for k, v in paired.items():
        print("  %-10s %s" % (k, " ".join("%.3f" % x for x in v)))

    print("\n=== NO-SPLIT (level / corpus global) ===")
    for d in ("density", "hold_ms", "hold_max_overlap", "g1", "g2", "g4",
              "gap_grid_med"):
        print("  %-18s %s" % (d, " ".join("%.3f" % x for x in table[d])))
    print("  LEVEL_GAP_W L1    %s" % " ".join("%.3f" % x for x in table["level_gap_w_L1"]))
    print("  STAIR_STEP_W L1   %s" % " ".join(
        "%.3f" % sum(abs(x / sum(styles[i]["step_w"]) - y / sum(RUST_STEP_W))
                     for x, y in zip(styles[i]["step_w"], RUST_STEP_W))
        for i in range(3)))


if __name__ == "__main__":
    main(sys.argv[1:])
