#!/usr/bin/env python3
"""Measure the *instrument (keysound ref) <-> lane* mechanic in real OJN.

O2JAM does not place notes on "any onset". Each note carries a sample ref
into the OJM W-bank; the same instrument sound is reused at every place that
instrument plays, and a given sound tends to live on one lane. This tool
measures that relationship on the single style-aware kept corpus
(analyze_style_profiles.py, 31 packs / 1359 charts) so the generator can
reproduce the feel with audio-derived instrument streams:

  * H(lane | ref) and the modal-lane share of every ref
  * how many distinct instruments a lane uses, and the top-ref coverage
  * ref reuse counts, and the share of notes belonging to reused refs
  * inter-trigger spacing of one ref (instrument rhythm, in 1/4-beat steps)
  * chord composition and lane<->instrument consistency at chord times
  * W-bank keysound timbre (duration / spectral centroid / RMS) per lane

    python3 tools/analyze_keysound_lanes.py [pack.zip ...]

Needs soundfile (libsndfile) for the timbre section; the note-table section is
pure Python. No Rust toolchain or GPU.
"""

import collections
import math
import os
import statistics
import struct
import sys
import zipfile

import numpy as np

import analyze_style_profiles as S
import remix_keysounds as R
import verify_chartgen as V

MS_PER_MEASURE_NUM = V.MS_PER_MEASURE_NUM


def note_events(b, i):
    """(time_ms, lane, ref, note_type) for playable lanes of difficulty i."""
    h = V.header(b)
    if not h:
        return [], 0.0
    bpm = max(h[0], 1.0)
    mm = MS_PER_MEASURE_NUM / bpm
    out = []
    for m, ch, ev in V.packages(b, h[3][i], h[3][i + 1]):
        if not 2 <= ch <= 8:
            continue
        lane = ch - 2
        for j, v in enumerate(ev):
            value, _, nt = v
            if value and nt in (0, 2, 3):
                out.append((m * mm + j * mm / max(len(ev), 1), lane, value, nt))
    return out, bpm


def entropy(counter):
    n = sum(counter.values())
    return -sum((c / n) * math.log2(c / n) for c in counter.values() if c)


def timbre(x):
    """(duration_ms, centroid_hz, rms) of a decoded mono keysound."""
    if x is None or len(x) < 256:
        return None
    w = x[:min(len(x), R.RATE)]
    if not np.abs(w).max():
        return None
    sp = np.abs(np.fft.rfft(w * np.hanning(len(w))))
    fr = np.fft.rfftfreq(len(w), 1 / R.RATE)
    cen = float((sp * fr).sum() / max(1e-9, sp.sum()))
    return (len(x) / R.RATE * 1000, cen, float(np.sqrt((w ** 2).mean())))


def analyse(paths):
    packs = [p for p in paths if os.path.isfile(p)] or S.default_packs()
    corpus = S.style_aware_corpus(packs)
    kept = corpus["kept"]            # {(pack basename, ojn name, difficulty)}
    ref_lanes = collections.defaultdict(collections.Counter)
    lane_refs = collections.defaultdict(collections.Counter)
    ref_times = collections.defaultdict(list)
    chord_sets = []
    ref_charts = collections.defaultdict(set)
    chart_bpm = {}
    lane_tim = collections.defaultdict(list)
    nnotes = 0
    ncharts = 0
    samples_seen = 0

    for z in packs:
        pack = os.path.basename(z)
        dec = {}
        with zipfile.ZipFile(z) as f:
            names = {n.lower(): n for n in f.namelist()}
            wanted = {k[1] for k in kept if k[0] == pack}
            ojm = {}
            for low in wanted:
                key = low[:-4] + ".ojm"
                if key in names:
                    ojm[low] = R.m30_samples(f.read(names[key]))
                    samples_seen += len(ojm[low])
            for low in sorted(wanted):
                if low not in names:
                    continue
                b = f.read(names[low])
                for i in range(3):
                    if (pack, low, i) not in kept:
                        continue
                    ev, bpm = note_events(b, i)
                    if not ev:
                        continue
                    ncharts += 1
                    tag = (low, i)
                    chart_bpm[tag] = bpm
                    by_time = collections.defaultdict(list)
                    for t, lane, ref, nt in ev:
                        if nt not in (0, 2):
                            continue
                        nnotes += 1
                        ref_lanes[(tag, ref)][lane] += 1
                        lane_refs[(tag, lane)][ref] += 1
                        ref_times[(tag, ref)].append(t)
                        ref_charts[ref].add(tag)
                        by_time[round(t, 2)].append((lane, ref))
                    for t, group in by_time.items():
                        if len(group) >= 2:
                            chord_sets.append((tag, t, group))
                    # timbre of this chart's top refs on each lane
                    smp = ojm.get(low, {})
                    for lane in range(7):
                        c = lane_refs.get((tag, lane))
                        if not c:
                            continue
                        for ref, cnt in c.most_common(6):
                            k = (low, ref)  # refs are per-OJM, not per-pack
                            if k not in dec:
                                d = smp.get(ref)
                                dec[k] = (R.decode_sample(d[1])
                                          if d is not None and d[0] == 5 else None)
                            q = timbre(dec[k])
                            if q:
                                lane_tim[lane].append((ref, cnt) + q)

    print(f"kept charts {ncharts}   playable notes {nnotes}   "
          f"distinct (chart,ref) {len(ref_lanes)}   OJM samples seen {samples_seen}")

    # ---- A. ref -> lane concentration ----
    modal, cond = [], []
    lane_totals = collections.Counter()
    for (tag, ref), c in ref_lanes.items():
        n = sum(c.values())
        modal.append(c.most_common(1)[0][1] / n)
        cond.append((n, entropy(c)))
        lane_totals.update(c)
    h_lane = entropy(lane_totals)
    h_cond = sum(n * e for n, e in cond) / sum(n for n, _ in cond)
    print("\n== instrument -> lane ==")
    print(f"  modal-lane share: mean {statistics.mean(modal):.3f}  "
          f">=0.9 {sum(1 for x in modal if x >= 0.9)/len(modal):.3f}  "
          f"==1.0 {sum(1 for x in modal if x == 1.0)/len(modal):.3f}")
    print(f"  H(lane) {h_lane:.3f} bits   H(lane|ref) {h_cond:.3f} bits   "
          f"mutual information {h_lane-h_cond:.3f} bits")
    print(f"  notes carried by a single-lane ref: "
          f"{sum(n for (n, e), m in zip(cond, modal) if m == 1.0)/nnotes:.3f}")

    # ---- B. lane -> instrument concentration ----
    print("\n== lane -> instrument ==")
    per_lane = collections.defaultdict(list)
    for (tag, lane), c in lane_refs.items():
        n = sum(c.values())
        if n:
            per_lane[lane].append((n, c.most_common(1)[0][1] / n, len(c)))
    for lane in range(7):
        v = per_lane[lane]
        print(f"  lane {lane}: charts {len(v)}  distinct refs/chart median "
              f"{statistics.median(x[2] for x in v):.1f}  "
              f"top-ref share mean {statistics.mean(x[1] for x in v):.3f}  "
              f"mean notes/lane {statistics.mean(x[0] for x in v):.0f}")
    distinct = [x[2] for v in per_lane.values() for x in v]
    top = [x[1] for v in per_lane.values() for x in v]
    print(f"  overall: distinct refs per (chart,lane) median {statistics.median(distinct):.0f}  "
          f"top-ref share {statistics.mean(top):.3f}")

    # ---- C. ref reuse ----
    counts = [len(t) for t in ref_times.values()]
    print("\n== instrument reuse ==")
    print(f"  (chart,ref) triggers: median {statistics.median(counts):.0f}  "
          f"mean {statistics.mean(counts):.1f}  p90 {np.percentile(counts, 90):.0f}  "
          f"max {max(counts)}")
    for k in (2, 5, 10, 20, 50):
        share = sum(c for c in counts if c >= k) / nnotes
        print(f"  notes whose instrument is reused >= {k:2d}x: {share:.3f}")
    used_in = [len(s) for s in ref_charts.values()]
    print(f"  distinct refs {len(ref_charts)}; used in >=2 charts "
          f"{sum(1 for x in used_in if x >= 2)}")

    # ---- D. one instrument's rhythm, in 1/4-beat steps ----
    steps = collections.Counter()
    for (tag, ref), times in ref_times.items():
        if len(times) < 4:
            continue
        grid = 15000.0 / chart_bpm[tag]
        ts = sorted(times)
        for a, b in zip(ts, ts[1:]):
            g = (b - a) / grid
            near = round(g)
            if near > 0 and abs(g - near) < 0.3:
                steps[near] += 1
    print("\n== same-instrument spacing (1/4-beat steps) ==")
    tot = sum(steps.values())
    print(f"  classified {tot} gaps; " +
          "  ".join(f"{k}:{steps[k]/tot:.3f}" for k in sorted(steps)[:10]))
    print(f"  gaps <= 4 steps: {sum(c for k, c in steps.items() if k <= 4)/max(1,tot):.3f}")

    # ---- E. chords ----
    print("\n== chords ==")
    diff = sum(1 for _, _, g in chord_sets if len({r for _, r in g}) > 1)
    print(f"  chord times {len(chord_sets)}  different refs {diff/max(1,len(chord_sets)):.3f}")
    repeat = []
    by_chart = collections.defaultdict(list)
    for tag, t, g in chord_sets:
        by_chart[tag].append(frozenset((l, r) for l, r in g))
    for tag, sets in by_chart.items():
        c = collections.Counter(sets)
        repeat.append(sum(v - 1 for v in c.values()) / max(1, len(sets)))
    print(f"  repeated identical (lane,ref) chord shapes per chart "
          f"{statistics.mean(repeat):.3f}")

    # ---- F. timbre per lane ----
    print("\n== W-bank timbre by lane ==")
    for lane in range(7):
        v = lane_tim[lane]
        if not v:
            continue
        print(f"  lane {lane}: samples {len(v)}  centroid median "
              f"{statistics.median(x[3] for x in v):7.0f} Hz  "
              f"duration median {statistics.median(x[2] for x in v):6.1f} ms  "
              f"rms median {statistics.median(x[4] for x in v):.3f}")
    within_c = [statistics.pstdev([x[3] for x in v]) for v in lane_tim.values() if len(v) > 2]
    allc = [x[3] for v in lane_tim.values() for x in v]
    if allc:
        print(f"  centroid std within lane median {statistics.median(within_c):.0f} Hz  "
              f"across all {statistics.pstdev(allc):.0f} Hz")

    return dict(ref_lanes=ref_lanes, lane_refs=lane_refs, ref_times=ref_times,
                chord_sets=chord_sets, chart_bpm=chart_bpm, nnotes=nnotes,
                steps=steps, modal=modal, h_cond=h_cond, h_lane=h_lane)


if __name__ == "__main__":
    analyse(sys.argv[1:])
