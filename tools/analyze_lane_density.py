"""Same-lane spacing in the kept O2JAM reference charts.

`chartgen.rs::plan_notes_once` caps how close two notes on one lane may be.
This tool measures that cap against the corpus: every note start
(note_type 0/2) is grouped by lane and consecutive times are expressed in
1/4-beat grid steps (15000/bpm ms). Run from the project root or tools/.

Usage: python3 tools/analyze_lane_density.py [pack.zip ...]
"""
import collections
import os
import sys
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import analyze_levels as L          # noqa: E402
import verify_chartgen as V         # noqa: E402


def lane_gaps(b, h, i):
    notes, _, grid, _ = L.chart_events(b, h, i)
    per_lane = collections.defaultdict(list)
    for t, lane, nt in notes:
        if nt in (0, 2):
            per_lane[lane].append(t)
    return [(b - a) / grid
            for ts in per_lane.values() for a, b in zip(ts, ts[1:])]


def main(paths):
    packs = [p for p in paths if os.path.isfile(p)] or [p for p in V.PACKS if os.path.isfile(p)]
    _, _, rows = L.collect(packs)
    kept, _ = L.reject_style_outliers(rows)
    ids = {ident for ident, _, _ in kept}
    by_level = collections.defaultdict(list)
    all_gaps = []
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
                    if (z, name, i) not in ids:
                        continue
                    gaps = lane_gaps(b, h, i)
                    if gaps:
                        by_level[h[1][i]].extend(gaps)
                        all_gaps.extend(gaps)
    g = sorted(all_gaps)
    n = len(g)
    print("kept charts: %d   same-lane gaps: %d" % (len(ids), n))
    print("percentiles (grid steps): " + "  ".join(
        "p%d %.2f" % (p, g[int(n * p / 100)]) for p in (1, 5, 10, 25, 50)))
    for th in (0.5, 1.0, 2.0, 4.0):
        print("  frac < %.1f grid: %.4f" % (th, sum(1 for x in g if x < th) / n))
    print("\nby level: charts / frac<1 / frac<2 / p10")
    for lv in sorted(by_level):
        q = sorted(by_level[lv])
        m = len(q)
        print("  %2d  %5d  %.4f  %.4f  %.2f" % (
            lv, m, sum(1 for x in q if x < 1) / m,
            sum(1 for x in q if x < 2) / m, q[int(m * 0.10)]))
    return g


if __name__ == "__main__":
    main(sys.argv[1:])
