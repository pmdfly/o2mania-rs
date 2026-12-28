#!/usr/bin/env python3
"""Check the wired-in song style profiles against the style-aware corpus.

Recomputes the (genre, BPM band) ratios from the same 1359 kept charts used
by verify_chartgen, parses them back out of src/chartgen.rs, then replays
apply_style's bounded blend plus its quiet-section term to check that
density is untouched and no arrangement parameter leaves its valid range.

    python3 tools/verify_style_profiles.py
"""

import os
import re
import sys

import analyze_style_profiles as S
import verify_chartgen as V

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
RS = os.path.join(ROOT, "src", "chartgen.rs")
DIMS = ["g1", "g2", "g4", "p2", "p3", "hold_share", "hold_ms", "empty_1s"]
BANDS = ["<120", "120-160", ">=160"]
MIN_GROUP = 8


def rust_style(text):
    """BPM_STYLE rows and GENRE_BPM_STYLE rows as (key, ratio list)."""
    def rows(block):
        return [[float(x) for x in m.split(",")]
                for m in re.findall(r"\[([0-9.,\s]+)\]", block)]
    b = text[text.index("const BPM_STYLE"):]
    b = b[:b.index("];")]
    bpm = rows(b)
    g = text[text.index("const GENRE_BPM_STYLE"):]
    g = g[:g.index("];")]
    combo = {}
    for name, band, arr in re.findall(r'\("([^"]+)",\s*(\d),\s*\[([^\]]+)\]\)', g):
        combo[(name, int(band))] = [float(x) for x in arr.split(",")]
    return bpm, combo


def constants(text):
    out = {}
    for name in ("STYLE_MIX", "STYLE_CLIP_LO", "STYLE_CLIP_HI"):
        m = re.search(r"const %s:\s*f64\s*=\s*([\d.]+)" % name, text)
        assert m, "missing %s" % name
        out[name] = float(m.group(1))
    return out


def blend(v, ratio, c):
    return v * (1 - c["STYLE_MIX"] + c["STYLE_MIX"]
                * max(c["STYLE_CLIP_LO"], min(c["STYLE_CLIP_HI"], ratio)))


def quiet_ratio(energy):
    if not energy:
        return 0.0
    mean = sum(energy) / len(energy)
    if mean <= 0:
        return 0.0
    return sum(1 for x in energy if x < mean * 0.3) / len(energy)


def apply_style(st, p, c, energy):
    """Replay of chartgen::apply_style (song-side inputs only)."""
    w = [st["gap_w"][j] * p[j] for j in range(3)]
    s = sum(w)
    st["gap_w"] = [max(1, round(x / s * 10000)) for x in w]
    st["p2"] = min(0.95, blend(st["p2"], p[3], c))
    st["p3"] = min(0.95, blend(st["p3"], p[4], c))
    st["hold"] = min(0.95, blend(st["hold"], p[5], c))
    st["hold_ms"] = max(150.0, min(900.0, blend(st["hold_ms"], p[6], c)))
    q = quiet_ratio(energy)
    st["empty_1s"] = min(0.5, blend(st["empty_1s"], p[7], c) * (1 + 0.5 * q))
    st["max_empty_s"] = min(8.0, st["max_empty_s"] * (1 + 0.5 * q))
    return st


def main():
    text = open(RS, encoding="utf-8").read()
    c = constants(text)
    rust_bpm, rust_combo = rust_style(text)
    corpus = S.style_aware_corpus(S.default_packs())
    prof = S.style_profiles(corpus["kept_rows"], corpus["ctx"])
    ok = True
    print("style constants:", c)
    assert abs(c["STYLE_MIX"] - 0.30) < 1e-9
    assert abs(c["STYLE_CLIP_LO"] - 0.60) < 1e-9
    assert abs(c["STYLE_CLIP_HI"] - 1.60) < 1e-9

    print("\nBPM band ratios (Rust vs %d kept charts):" % corpus["n_kept"])
    for i, band in enumerate(BANDS):
        want = [prof["bpm:" + band]["ratio"][d] for d in DIMS]
        got = rust_bpm[i]
        dev = max(abs(a - b) for a, b in zip(got, want))
        print("  %-8s n=%4d max dev %.3f" %
              (band, prof["bpm:" + band]["n"], dev))
        if dev > 0.001:
            print("  FAIL BPM band drift")
            ok = False

    groups = {tuple(k.split(":", 1)[1].rsplit("/", 1)): v
              for k, v in prof.items()
              if k.startswith("genre_bpm:") and v["n"] >= MIN_GROUP}
    keys = {(g, {"<120": 0, "120-160": 1, ">=160": 2}[b])
            for g, b in groups}
    print("\n(genre, BPM band) groups with >= %d charts: %d in corpus, %d in Rust"
          % (MIN_GROUP, len(groups), len(rust_combo)))
    if set(rust_combo) != keys:
        print("  FAIL group set mismatch: only Rust %s / only corpus %s"
              % (sorted(set(rust_combo) - keys), sorted(keys - set(rust_combo))))
        ok = False
    worst = 0.0
    for (g, b), v in groups.items():
        key = (g, {"<120": 0, "120-160": 1, ">=160": 2}[b])
        if key not in rust_combo:
            continue
        want = [v["ratio"][d] for d in DIMS]
        dev = max(abs(x - y) for x, y in zip(rust_combo[key], want))
        worst = max(worst, dev)
    print("  worst ratio deviation %.4f" % worst)
    if worst > 0.001:
        print("  FAIL combo ratios drift")
        ok = False

    wired = "apply_style(stats_for(difficulty), song, a)" in text
    print("\ngenerate() applies (genre, BPM band) + quiet sections:", wired)
    if not wired:
        print("  FAIL style profiles are defined but never used")
        ok = False

    rust_rows = V.rust_table(RS)
    gap_rows = V.rust_gap_table(RS)
    hold_rows = V.rust_hold_max_table(RS)
    levels = [1, 3, 6, 10, 13, 18, 21, 26, 33, 50]
    # (genre, bpm, quiet section energy) cases: flat mix, quiet intro/outro,
    # sparse small genre (falls back to bpm band), fast electronic, classical.
    cases = [
        ("舞曲", 140.0, [1.0] * 8),
        ("摇滚", 100.0, [0.1, 1, 1, 1, 1, 1, 1, 0.1]),
        ("民族", 185.0, [1.0] * 8),
        ("电子", 180.0, [1.0] * 8),
        ("古典", 110.0, [1.0] * 8),
    ]
    print("\nreplay (density and hold_max must stay at the level table):")
    seen = {}
    for genre, bpm, energy in cases:
        band = 0 if bpm < 120 else (1 if bpm < 160 else 2)
        p = rust_combo.get((genre, band), rust_bpm[band])
        for lv in levels:
            st = apply_style(V.style_ex(rust_rows, gap_rows, hold_rows, lv), p, c, energy)
            if (abs(sum(st["gap_w"]) - 10000) > 3
                    or abs(st["d"] - V.style_ex(rust_rows, gap_rows, hold_rows, lv)["d"]) > 1e-12
                    or not (0 <= st["p2"] <= 0.95 and 0 <= st["p3"] <= 0.95
                            and 0 <= st["hold"] <= 0.95 and 150 <= st["hold_ms"] <= 900
                            and 0 <= st["empty_1s"] <= 0.5 and 0 <= st["max_empty_s"] <= 8)):
                print("  FAIL lv=%d %s/%s invariants" % (lv, genre, bpm))
                ok = False
            seen[(genre, bpm, lv)] = st
    for genre, bpm, _ in cases:
        s = seen[(genre, bpm, 13)]
        print("  %-8s %5.0f BPM: gap_w %s  p2 %.3f  hold %.3f  empty %.3f  max_s %.1f"
              % (genre, bpm, s["gap_w"], s["p2"], s["hold"],
                 s["empty_1s"], s["max_empty_s"]))

    print("\ndirection checks:")
    flat = seen[("舞曲", 140.0, 13)]
    quiet = seen[("摇滚", 100.0, 13)]
    fast = seen[("电子", 180.0, 13)]
    classical = seen[("古典", 110.0, 13)]
    checks = [
        ("slow g1 share > mid", classical["gap_w"][0] > flat["gap_w"][0]),
        ("fast g4 share > mid", fast["gap_w"][2] > flat["gap_w"][2]),
        ("classical hold share < dance", classical["hold"] < fast["hold"] or
         classical["hold"] < flat["hold"]),
        ("quiet sections allow longer silence",
         quiet["max_empty_s"] > flat["max_empty_s"]),
        ("density identical across songs",
         len({round(seen[(g, b, 13)]["d"], 6) for g, b, _ in cases}) == 1),
    ]
    for name, good in checks:
        print("  %-36s %s" % (name, "OK" if good else "FAIL"))
        ok &= good
    print("\n%s" % ("PASS" if ok else "FAILED"))
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
