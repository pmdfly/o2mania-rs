#!/usr/bin/env python3
"""Verify that generated long notes follow the measured corpus music.

Corpus facts come from tools/analyze_hold_music.py over the 1359 kept charts
(57278 holds / 853144 taps): 288 charts with the original whole-song Ogg and
1068 with a W-bank keysound remix. Non-phase ratios use the combined corpus;
16-step phase ratios use the original-Ogg subset, because the remix's onsets
*are* the chart's trigger times and the 99-song dual-source calibration shows
it biases phase (odd 0.467 -> 0.265, phase15 0.139 -> 0.084) while strength /
RMS / onset-density ratios agree within 0.061. Its headline ratios are kept
here as expectations, and the check:

  * parses the hold-scoring constants back out of src/chartgen.rs;
  * replays plan_notes at several levels and checks every hold starts on a
    real instrument onset (<=20 ms), that hold starts prefer the first/last
    1/4-beat step of a bar, that concurrent holds respect the level ceiling,
    and that low levels now produce long notes (the old lv1..13 zero ceiling
    made add_holds return immediately);
  * checks the level table's hold share / length against the corpus's own
    low-level measurements.

    python3 tools/verify_hold_music.py
"""

import bisect
import os
import re
import statistics
import sys

import verify_chartgen as V

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
RS = os.path.join(ROOT, "src", "chartgen.rs")

# tools/analyze_hold_music.py COMBINED output: medians over 1359 kept charts
# (57278 holds, 853144 taps; original Ogg where available, remix elsewhere).
CORPUS = dict(
    hold_start_onset=0.231, tap_start_onset=0.195,
    hold_inside_rms=0.335, tap_inside_rms=0.316,
    hold_inside_onsets=9.600, tap_inside_onsets=9.333,
    hold_position=0.561, tap_position=0.516,
    hold_len_ms=423.0, keysound_ms=320.0,
    keysound_decay=0.750,
    low_charts_with_holds=0.709,
)

# 16-step phase uses the 288 original-Ogg charts only: the remix fires
# samples on the chart's own timeline, so measuring note-time phase against
# it is circular. HOLD_BAR_EDGE_RATE is anchored here (0.189 + 0.139).
PHASE_CORPUS = dict(
    hold_phase0=0.189, tap_phase0=0.087,
    hold_phase15=0.139, tap_phase15=0.078,
    hold_odd=0.467, tap_odd=0.463,
)

# Same 99 songs measured both ways: how much the remix path biases a ratio.
CALIB = dict(
    onset_strength=(1.110, 1.049), inside_rms=(1.110, 1.164),
    inside_onsets=(0.986, 1.019), position=(1.022, 1.022),
    hold_phase0=(0.189, 0.246), hold_phase15=(0.139, 0.084),
    hold_odd=(0.467, 0.265),
)


def rust_constants(text):
    out = {}
    for name in ("HOLD_ONSET_W", "HOLD_SUSTAIN_W"):
        m = re.search(r"const %s:\s*\[f64; 2\]\s*=\s*\[([\d.,\s]+)\]" % name, text)
        assert m, "missing %s" % name
        out[name] = [float(x) for x in m.group(1).split(",")]
    m = re.search(r"const HOLD_BAR_EDGE_RATE:\s*f64\s*=\s*([\d.]+)", text)
    assert m
    out["HOLD_BAR_EDGE_RATE"] = float(m.group(1))
    return out


def onset_hit(notes_onsets, t, tol=20.0):
    ts = notes_onsets
    j = bisect.bisect_left(ts, t)
    c = [ts[k] for k in (j - 1, j) if 0 <= k < len(ts)]
    return bool(c and min(abs(x - t) for x in c) <= tol)


def level_report(lv, rows, gap, hold):
    st = V.style_ex(rows, gap, hold, lv)
    bpm, end_ms = 148.026, 210000.0
    slot_ms = (V.MS_PER_MEASURE_NUM / bpm) / V.SLOTS
    onsets, streams = V.synthetic_onsets(lv * 17 + 3, end_ms)
    energy = V.section_energy(onsets, end_ms)
    notes = V.plan_notes(onsets, streams, st, bpm, energy, end_ms, slot_ms,
                        V.NEUTRAL_STYLE)
    ts = sorted(t for t, _ in onsets)
    holds = [n for n in notes if n[2] is not None]
    taps = [n for n in notes if n[2] is None]
    grid_slots = max(1, V.SLOTS // 16)
    ph = lambda s: (s % V.SLOTS) // grid_slots
    hph = [ph(n[0]) for n in holds]
    tph = [ph(n[0]) for n in taps]
    hit = sum(1 for n in holds if onset_hit(ts, n[0] * slot_ms)) / max(1, len(holds))
    edge_h = sum(1 for p in hph if p in (0, 15)) / max(1, len(hph))
    edge_t = sum(1 for p in tph if p in (0, 15)) / max(1, len(tph))
    odd_h = sum(1 for p in hph if p % 2) / max(1, len(hph))
    odd_t = sum(1 for p in tph if p % 2) / max(1, len(tph))
    maxc = max((sum(1 for s, _, e in holds if s <= p < e)
                for p in [s for s, _, _ in holds]), default=0)
    return dict(st=st, n=len(notes), holds=len(holds), share=len(holds) / max(1, len(notes)),
                hit=hit, edge_h=edge_h, edge_t=edge_t, odd_h=odd_h, odd_t=odd_t,
                maxc=maxc, cap=st["hold_max"])


def main():
    text = open(RS, encoding="utf-8").read()
    c = rust_constants(text)
    ok = True
    print("Rust hold scoring:", c)
    checks = [
        ("HOLD_ONSET_W == Python", c["HOLD_ONSET_W"] == V.HOLD_ONSET_W == [0.8, 0.4]),
        ("HOLD_SUSTAIN_W == Python", c["HOLD_SUSTAIN_W"] == V.HOLD_SUSTAIN_W == [0.35, 0.65]),
        ("HOLD_BAR_EDGE_RATE == Python", abs(c["HOLD_BAR_EDGE_RATE"] - V.HOLD_BAR_EDGE_RATE) < 1e-9),
    ]
    for name, good in checks:
        print("  %-34s %s" % (name, "OK" if good else "FAIL"))
        ok &= good

    print("\ncorpus music under a hold (tools/analyze_hold_music.py):")
    r = lambda a, b: a / b
    ratios = [
        ("hold onset strength / tap", r(CORPUS["hold_start_onset"], CORPUS["tap_start_onset"]), 1.05, 1.20),
        ("hold inside RMS / tap window", r(CORPUS["hold_inside_rms"], CORPUS["tap_inside_rms"]), 1.05, 1.20),
        ("hold inside onsets/s / tap", r(CORPUS["hold_inside_onsets"], CORPUS["tap_inside_onsets"]), 0.90, 1.10),
        ("hold position / tap", r(CORPUS["hold_position"], CORPUS["tap_position"]), 0.95, 1.10),
        ("hold phase 0 / tap", r(PHASE_CORPUS["hold_phase0"], PHASE_CORPUS["tap_phase0"]), 1.5, 3.0),
        ("hold phase 15 / tap", r(PHASE_CORPUS["hold_phase15"], PHASE_CORPUS["tap_phase15"]), 1.4, 2.5),
        ("hold odd phase / tap", r(PHASE_CORPUS["hold_odd"], PHASE_CORPUS["tap_odd"]), 0.95, 1.05),
    ]
    for name, ratio, lo, hi in ratios:
        good = lo <= ratio <= hi
        print("  %-34s %.3f  expected [%.2f, %.2f]  %s"
              % (name, ratio, lo, hi, "OK" if good else "FAIL"))
        ok &= good
    # Non-phase ratios may only be pooled when both audio sources agree;
    # otherwise the combined numbers would hide a remix regression.
    for k in ("onset_strength", "inside_rms", "inside_onsets", "position"):
        good = abs(CALIB[k][0] - CALIB[k][1]) <= 0.062  # measured max 0.061
        print("  %-34s %.3f (<=0.062)  %s"
              % ("dual-source bias " + k, abs(CALIB[k][0] - CALIB[k][1]),
                 "OK" if good else "FAIL"))
        ok &= good
    edge = PHASE_CORPUS["hold_phase0"] + PHASE_CORPUS["hold_phase15"]
    good = abs(c["HOLD_BAR_EDGE_RATE"] - edge) < 1e-9
    print("  %-34s %.3f vs %.3f  %s" %
          ("bar-edge rate from unbiased Ogg", c["HOLD_BAR_EDGE_RATE"], edge,
           "OK" if good else "FAIL"))
    ok &= good
    print("  hold len median %.0f ms, keysound effective %.0f ms, tail/head RMS %.3f"
          % (CORPUS["hold_len_ms"], CORPUS["keysound_ms"], CORPUS["keysound_decay"]))

    rows = V.rust_table(RS)
    gap = V.rust_gap_table(RS)
    hold = V.rust_hold_max_table(RS)
    print("\nlevel replay:")
    print("  lv  notes  holds  share(target)  onset_hit  bar_edge h/t  odd h/t  conc/cap")
    reports = {}
    for lv in (1, 3, 5, 8, 10, 13, 15, 18, 21, 26):
        r = level_report(lv, rows, gap, hold)
        reports[lv] = r
        print("  %2d %6d %6d  %.3f (%.3f)   %.3f      %.3f/%.3f   %.3f/%.3f  %d/%d"
              % (lv, r["n"], r["holds"], r["share"], r["st"]["hold"], r["hit"],
                 r["edge_h"], r["edge_t"], r["odd_h"], r["odd_t"], r["maxc"], r["cap"]))
        if r["holds"] == 0:
            print("    FAIL no long notes at lv%d" % lv)
            ok = False
        if abs(r["share"] - r["st"]["hold"]) > 0.01:
            print("    FAIL hold share off target")
            ok = False
        if r["hit"] < 0.90:
            print("    FAIL hold starts off instrument onsets")
            ok = False
        if r["maxc"] > r["cap"]:
            print("    FAIL concurrent holds exceed the level ceiling")
            ok = False
        if r["edge_h"] <= r["edge_t"]:
            print("    FAIL no bar-edge preference for hold starts")
            ok = False
        # Unbiased original-Ogg subset: 0.189 + 0.139 = 0.328 of holds start
        # on phase 0/15. Any multiplier above ~1.05 saturates the top-scoring
        # selection, which is why the quota (not a weight) carries this rate.
        if not 0.18 <= r["edge_h"] <= 0.50:
            print("    FAIL bar-edge share %.3f outside the corpus band" % r["edge_h"])
            ok = False

    low = [reports[lv] for lv in (1, 3, 5, 8, 10, 13)]
    avg_hit = statistics.mean(r["hit"] for r in reports.values())
    print("\naggregate: mean onset hit %.3f, low-level hold shares %s"
          % (avg_hit, [round(r["share"], 3) for r in low]))
    print("corpus low levels: %.1f%% of charts have >=1 hold; generated low levels: %d/%d"
          % (CORPUS["low_charts_with_holds"] * 100,
             sum(1 for r in low if r["holds"]), len(low)))
    ok &= avg_hit >= 0.95
    ok &= all(r["holds"] > 0 for r in low)
    print("\n%s" % ("PASS" if ok else "FAILED"))
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
