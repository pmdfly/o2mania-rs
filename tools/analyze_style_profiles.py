#!/usr/bin/env python3
"""Style-aware reference cleaning and per-style difficulty profiles.

The old two-stage cleaner (same-level median band + global trend, then
multi-dimension style voting) drops ~26% of the corpus and does it
unevenly: genre 8 (classical) loses 50%, no-hold charts lose 53%. Most of
those "outliers" are song style, not mislabelled charts, so cleaning the
corpus to one median shape makes generated charts homogeneous.

This tool keeps the same playable-lane features but:

* excludes the two confirmed custom charts (o2ma493 / o2ma1050) as a data
  correctness step, not as outlier rejection;
* removes a density chart only when BOTH the same-level robust MAD band and
  the global trend residual agree, and never from a level with <5 charts;
* judges style against the median of the chart's own (genre, BPM band)
  group, de-correlates the nine raw dimensions into seven factors, and
  requires core arrangement dimensions plus a density residual to concur;
* emits per-style offsets (level-adjusted, so a genre's level mix cannot be
  mistaken for style) that a generator can blend with the global level
  table instead of forcing every song into one shape.

    python3 tools/analyze_style_profiles.py [packs ...] [--out result.json]

No Rust toolchain or audio device is needed.
"""

import argparse
import collections
import glob
import json
import math
import os
import statistics
import struct
import sys
import zipfile

import analyze_levels as A
import verify_chartgen as V

# Confirmed custom charts from the official/custom classification. Removing
# these is data hygiene and is reported separately from outlier rejection.
CUSTOM_FILES = {("O2Jam (21).zip", "o2ma493.ojn"), ("O2Jam (28).zip", "o2ma1050.ojn")}

GENRES = ["抒情", "摇滚", "舞曲", "电子", "嘻哈", "灵魂/R&B", "爵士",
          "放克", "古典", "民族", "其他"]
RAW_DIMS = ["gap_med", "g1", "g2", "p2", "p3", "hold_rate", "hold_ms",
            "empty_1s", "max_empty_s"]
# De-correlated factors: core arrangement dimensions + two style axes.
CORE = ("g1", "g2", "p2", "p3")
PROFILE_DIMS = ["g1", "g2", "g4", "p2", "p3", "hold_share", "hold_ms", "empty_1s"]

DENSITY_MAD_K = 2.5
DENSITY_MED_LO, DENSITY_MED_HI = 0.55, 1.8
TREND_MAD_K = 2.5
STYLE_R_HI, STYLE_R_LO = 3.5, 0.28
STYLE_MIN_BAD, STYLE_MIN_CORE = 3, 2
STYLE_CORR_MAD_K = 1.5
MIN_LEVEL_SAMPLES = 5
MIN_GROUP_SAMPLES = 8


def bpm_band(bpm):
    return "<120" if bpm < 120 else ("120-160" if bpm < 160 else ">=160")


def mad(values):
    if len(values) < 2:
        return 0.0
    m = statistics.median(values)
    return 1.4826 * statistics.median([abs(x - m) for x in values])


def identity(x):
    return (x["pack"], x["file"], x["diff"])


def load_corpus(paths):
    """Feature rows plus song-style context for every playable chart."""
    rows, ctx = [], {}
    for z in paths:
        with zipfile.ZipFile(z) as f:
            for name in f.namelist():
                if not name.lower().endswith(".ojn"):
                    continue
                b = f.read(name)
                h = V.header(b)
                if not h or len(b) < 300:
                    continue
                genre = struct.unpack_from("<i", b, 12)[0]
                bpm = h[0]
                pack = os.path.basename(z)
                for i in range(3):
                    lv = h[1][i]
                    if lv <= 0:
                        continue
                    notes, dur, grid, beat = A.chart_events(b, h, i)
                    ft = A.features(notes, dur, grid)
                    if not ft:
                        continue
                    key = (pack, name, i)
                    rows.append(dict(key=key, pack=pack, file=name, diff=i,
                                     level=lv, **ft))
                    ctx[key] = dict(genre=genre if 0 <= genre < len(GENRES) else 10,
                                    bpm=bpm, band=bpm_band(bpm))
    return rows, ctx


def custom_keys(rows):
    return {r["key"] for r in rows if (r["pack"], r["file"]) in CUSTOM_FILES}


def density_outliers_grouped(rows, diff):
    """Double-evidence density rejection, computed within one difficulty."""
    d = [r for r in rows if r["diff"] == diff]
    if not d:
        return set(), (0.0, 0.0, 0.0)
    a, b = V.fit([(r["level"], [r["density"]]) for r in d], 0)
    resid = [r["density"] - (a + b * r["level"]) for r in d]
    rs = max(mad(resid), 1e-6)
    by = collections.defaultdict(list)
    for r in d:
        by[r["level"]].append(r)
    med = {lv: statistics.median([r["density"] for r in v]) for lv, v in by.items()}
    sd = {lv: mad([r["density"] for r in v]) for lv, v in by.items()}
    drops = set()
    for r in d:
        lv, den = r["level"], r["density"]
        if len(by[lv]) < MIN_LEVEL_SAMPLES:
            continue
        m, s = med[lv], sd[lv]
        outside = ((s > 1e-6 and abs(den - m) > DENSITY_MAD_K * s)
                   or (m > 1e-6 and (den / m < DENSITY_MED_LO or den / m > DENSITY_MED_HI)))
        if outside and abs(den - (a + b * lv)) > TREND_MAD_K * rs:
            drops.add(r["key"])
    return drops, (a, b, rs)


def style_group_medians(rows, ctx, diff):
    """Group medians on (genre, BPM band) -> genre -> same-level fallback."""
    d = [r for r in rows if r["diff"] == diff]
    grp, genre, bylv = (collections.defaultdict(list) for _ in range(3))
    for r in d:
        c = ctx[r["key"]]
        grp[(c["genre"], c["band"])].append(r)
        genre[c["genre"]].append(r)
        bylv[r["level"]].append(r)
    def med(sub):
        return {k: statistics.median([r[k] for r in sub]) for k in RAW_DIMS}
    gm = {k: med(v) for k, v in grp.items()}
    g2 = {k: med(v) for k, v in genre.items()}
    lm = {k: med(v) for k, v in bylv.items()}
    sizes = {"group": {k: len(v) for k, v in grp.items()},
             "genre": {k: len(v) for k, v in genre.items()}}
    return gm, g2, lm, sizes


def reject_style_outliers_grouped(rows, ctx, diff, trend, already):
    """Group-relative, de-correlated style rejection; style axes alone never
    reject a chart."""
    gm, g2, lm, sizes = style_group_medians(rows, ctx, diff)
    a, b, rs = trend
    drops, reasons = set(), []
    for r in rows:
        if r["diff"] != diff or r["key"] in already:
            continue
        c = ctx[r["key"]]
        gk = (c["genre"], c["band"])
        if sizes["group"][gk] >= MIN_GROUP_SAMPLES:
            med, gname = gm[gk], "%s/%s" % (GENRES[c["genre"]], c["band"])
        elif sizes["genre"][c["genre"]] >= MIN_GROUP_SAMPLES:
            med, gname = g2[c["genre"]], GENRES[c["genre"]]
        else:
            med, gname = lm[r["level"]], "lv%d" % r["level"]
        def ratio(k):
            return (r[k] + 1e-3) / (med[k] + 1e-3) if med[k] >= 1e-6 else None
        bad = []
        for k in ("gap_med",) + CORE:
            q = ratio(k)
            if q and (q > STYLE_R_HI or q < STYLE_R_LO):
                bad.append(k)
        # hold_rate / hold_ms and empty_1s / max_empty_s are paired axes:
        # they count once each so a single stylistic choice cannot cast
        # two or three "independent" votes.
        for k1, k2, tag in (("hold_rate", "hold_ms", "长键"),
                            ("empty_1s", "max_empty_s", "空白")):
            q1, q2 = ratio(k1), ratio(k2)
            if q1 and q2:
                q = q1 if abs(math.log(q1)) > abs(math.log(q2)) else q2
                if q > STYLE_R_HI or q < STYLE_R_LO:
                    bad.append(tag)
        core = sum(1 for k in bad if k in CORE)
        corr = abs(r["density"] - (a + b * r["level"])) > STYLE_CORR_MAD_K * rs
        if len(bad) >= STYLE_MIN_BAD and core >= STYLE_MIN_CORE and corr:
            drops.add(r["key"])
            reasons.append(dict(file=r["file"], diff=diff, level=r["level"],
                                group=gname, dims=bad))
    return drops, reasons


def linear_fit(rows):
    xs = [r["level"] for r in rows]
    ys = [r["density"] for r in rows]
    mx, my = statistics.mean(xs), statistics.mean(ys)
    bb = (sum((x - mx) * (y - my) for x, y in zip(xs, ys))
          / sum((x - mx) ** 2 for x in xs))
    rr = (sum((x - mx) * (y - my) for x, y in zip(xs, ys))
          / math.sqrt(sum((x - mx) ** 2 for x in xs) * sum((y - my) ** 2 for y in ys)))
    return my - bb * mx, bb, rr * rr


def style_profiles(rows, ctx):
    """Level-adjusted style offsets: median(group at level L) / median(all at L),
    weighted by group size, so a genre's level mix is not read as style."""
    bylv = collections.defaultdict(list)
    for r in rows:
        bylv[r["level"]].append(r)
    base = {lv: {k: statistics.median([r[k] for r in v]) for k in PROFILE_DIMS}
            for lv, v in bylv.items()}
    out = {}
    def build(label, keyfn):
        acc = collections.defaultdict(lambda: collections.defaultdict(list))
        n = collections.Counter()
        for r in rows:
            g = keyfn(r, ctx[r["key"]])
            for k in PROFILE_DIMS:
                m = base[r["level"]][k]
                if m >= 1e-6:
                    acc[g][k].append((r[k] + 1e-3) / (m + 1e-3))
            n[g] += 1
        for g in sorted(acc):
            out[label + ":" + str(g)] = dict(
                n=n[g],
                ratio={k: round(statistics.median(v), 3) for k, v in acc[g].items() if v})
    def q(r, c): return GENRES[c["genre"]] + "/" + c["band"]
    def qgenre(r, c): return GENRES[c["genre"]]
    def qband(r, c): return c["band"]
    def qhold(r, c): return ("无长键" if r["hold_rate"] < 0.01 else
                             "长键多" if r["hold_rate"] > 0.25 else "中")
    for label, fn in (("bpm", qband), ("genre", qgenre), ("genre_bpm", q),
                      ("hold_style", qhold)):
        build(label, fn)
    return out


def coverage(rows, kept, ctx):
    def rate(fn):
        total, keep = collections.Counter(), collections.Counter()
        for r in rows:
            g = fn(r, ctx[r["key"]])
            total[g] += 1
            if r["key"] in kept:
                keep[g] += 1
        return {str(g): dict(n=n, drop_pct=round(100 * (1 - keep[g] / n), 1))
                for g, n in total.items()}
    return dict(genre=rate(lambda r, c: GENRES[c["genre"]]),
                bpm=rate(lambda r, c: c["band"]),
                hold_style=rate(lambda r, c: ("无长键" if r["hold_rate"] < 0.01 else
                                              "长键多" if r["hold_rate"] > 0.25 else "中")),
                classical=rate(lambda r, c: "古典" if c["genre"] == 8 else "其它"))


def default_packs():
    """The 31 reference packs; every tool uses this one list."""
    return sorted(set(glob.glob("/data/inputs/O2Jam*.zip")
                      + glob.glob("/data/inputs/补充*.zip")))


def style_aware_corpus(paths):
    """The single calibration corpus. Returns (kept rows, kept keys, ctx,
    rows, drops, fit). Keys are (pack basename, OJN name, difficulty index),
    so tools can match them against their own zip iteration."""
    rows, ctx = load_corpus(paths)
    custom = custom_keys(rows)
    usable = [r for r in rows if r["key"] not in custom]
    all_drops, reasons = set(), []
    trends = {}
    for d, name in enumerate(("简单", "普通", "困难")):
        dd, trend = density_outliers_grouped(usable, d)
        trends[name] = trend
        sd, why = reject_style_outliers_grouped(usable, ctx, d, trend, dd)
        all_drops |= dd | sd
        reasons += [dict(**w, stage="风格") for w in why]
        reasons += [dict(file=next(r["file"] for r in rows if r["key"] == k),
                         diff=d, level=next(r["level"] for r in rows if r["key"] == k),
                         group="", dims=[], stage="密度") for k in dd]
    kept = {r["key"] for r in usable if r["key"] not in all_drops}
    kept_rows = [r for r in usable if r["key"] in kept]
    fit_all = {}
    for d, name in enumerate(("简单", "普通", "困难")):
        sub = [r for r in kept_rows if r["diff"] == d]
        a, b, r2 = linear_fit(sub)
        fit_all[name] = dict(n=len(sub), a=round(a, 4), b=round(b, 4), r2=round(r2, 4))
    return dict(paths=paths, rows=rows, ctx=ctx, usable=usable,
                kept=kept, kept_rows=kept_rows, drops=all_drops,
                reasons=reasons, trends=trends, fit=fit_all,
                n_custom=len(custom), n_charts=len(rows),
                n_outliers=len(all_drops), n_kept=len(kept),
                outlier_pct=round(100 * len(all_drops) / len(usable), 2))


def main(argv):
    ap = argparse.ArgumentParser()
    ap.add_argument("packs", nargs="*")
    ap.add_argument("--out", default="")
    args = ap.parse_args(argv)
    paths = [p for p in args.packs if os.path.isfile(p)] or default_packs()
    c = style_aware_corpus(paths)
    rows, ctx = c["rows"], c["ctx"]
    kept, kept_rows = c["kept"], c["kept_rows"]
    fit_all = c["fit"]
    print("packs %d, charts %d, custom excluded %d, outliers %d (%.1f%%), kept %d"
          % (len(paths), len(rows), c["n_custom"], c["n_outliers"],
             100 * c["n_outliers"] / len(c["usable"]), len(kept)))
    for name in ("简单", "普通", "困难"):
        f = fit_all[name]
        print("  %s: n=%d  density=%.3f + %.4f*lv  R2=%.3f"
              % (name, f["n"], f["a"], f["b"], f["r2"]))
    cov = coverage(c["usable"], kept, ctx)
    for label in ("genre", "bpm", "classical", "hold_style"):
        print("  %-11s %s" % (label, " ".join("%s:%.1f%%" % (g, v["drop_pct"])
                                              for g, v in sorted(cov[label].items()))))
    prof = style_profiles(kept_rows, ctx)
    pts = [(r["level"], [r["density"], r["p2"], r["p3"], r["hold_share"],
                         r["hold_ms"] if r["hold_ms"] > 0 else 350.0])
           for r in kept_rows]
    main_tab, _ = V.expected_table(pts)
    tab, byft = A.level_table([(r["key"], r["level"], r) for r in kept_rows])
    gap = A.smoothed_gap_weights(tab, byft)
    hold = V.style_hold_max(tab)
    result = dict(paths=paths, n_charts=c["n_charts"], n_custom=c["n_custom"],
                  n_outliers=c["n_outliers"], outlier_pct=c["outlier_pct"],
                  n_kept=c["n_kept"], fit=fit_all, coverage=cov,
                  reasons=c["reasons"], profiles=prof,
                  level_stats=[(lv, v) for lv, v in main_tab],
                  level_gap_w=gap, level_hold_max=hold)
    if args.out:
        json.dump(result, open(args.out, "w", encoding="utf-8"),
                  ensure_ascii=False, indent=1)
        print("wrote", args.out)
    return result


if __name__ == "__main__":
    main(sys.argv[1:])
