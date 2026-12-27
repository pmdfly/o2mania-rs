#!/usr/bin/env python3
"""Measure the *instrument (keysound ref) <-> lane* mechanic in real OJN.

O2JAM does not place notes on "any onset". Each note carries a sample ref
into the OJM W-bank; the same instrument sound is reused at every place that
instrument plays, and a given sound tends to live on one lane. This tool
measures that relationship on the kept OJN charts so the generator can
reproduce the feel with audio-derived instrument streams:

  * H(lane | ref) and the modal-lane share of every ref
  * how many distinct instruments a lane uses, and the top-ref coverage
  * ref reuse counts, and the share of notes belonging to reused refs
  * inter-trigger spacing of one ref (instrument rhythm, in 1/4-beat steps)
  * chord composition and lane<->instrument consistency at chord times
  * W-bank keysound timbre (duration / spectral centroid / RMS) per lane

    python3 tools/analyze_keysound_lanes.py [O2Jam.zip ...]

Needs ffmpeg on PATH for the timbre section; the note-table section is pure
Python. No Rust toolchain or GPU.
"""

import collections
import math
import statistics
import struct
import subprocess
import sys
import zipfile

import numpy as np

import verify_chartgen as V

PACKS = ["/data/inputs/O2Jam.zip", "/data/inputs/O2Jam (2).zip",
         "/data/inputs/O2Jam（3）.zip"]
MS_PER_MEASURE_NUM = V.MS_PER_MEASURE_NUM


def xor4(d, key):
    a = bytearray(d)
    for i in range(len(a)):
        a[i] ^= key[i & 3]
    return bytes(a)


def m30(raw):
    if raw[:4] != b"M30\x00" or len(raw) < 28:
        return {}
    _, flag, cnt, soff, _, _ = struct.unpack_from("<6i", raw, 4)
    pos = soff if 28 <= soff < len(raw) else 28
    out = {}
    for _ in range(cnt):
        if pos + 52 > len(raw):
            break
        size, codec, _, _, ref, _, _ = struct.unpack_from("<ihhihhi", raw, pos + 32)
        pos += 52
        if pos + size > len(raw):
            break
        d = raw[pos:pos + size]
        pos += size
        if flag == 16:
            d = xor4(d, b"nami")
        elif flag == 32:
            d = xor4(d, b"0412")
        if d[:4] == b"OggS":
            out[(1000 + ref) if codec == 0 else ref] = d
    return out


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


def analyse(paths):
    cache = {}
    for z in paths:
        with zipfile.ZipFile(z) as f:
            for n in f.namelist():
                cache[n] = f.read(n)
    kept, _ = V.filter_outliers(V.reference(paths))
    ref_lanes = collections.defaultdict(collections.Counter)   # (chart, ref) -> lanes
    lane_refs = collections.defaultdict(collections.Counter)   # (chart, lane) -> refs
    ref_times = collections.defaultdict(list)                 # (chart, ref) -> times
    chord_sets = []                                          # list of (lane, ref) sets
    ref_charts = collections.defaultdict(set)                # ref -> charts using it
    chart_bpm = {}
    nnotes = 0
    ncharts = 0

    for (z, name, i), lv, _ in kept:
        b = cache[name]
        ev, bpm = note_events(b, i)
        if not ev:
            continue
        ncharts += 1
        chart_bpm[(name, i)] = bpm
        tag = (name, i)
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

    print(f"kept charts {ncharts}   playable notes {nnotes}   distinct (chart,ref) {len(ref_lanes)}")

    # ---- A. ref -> lane concentration ----
    modal, cond, sizes = [], [], []
    for (tag, ref), c in ref_lanes.items():
        n = sum(c.values())
        modal.append(c.most_common(1)[0][1] / n)
        cond.append((n, entropy(c)))
        sizes.append(n)
    h_lane = entropy(collections.Counter(
        {l: sum(c[l] for (t, r), c in ref_lanes.items() if t[0] in cache)
         for l in range(7)}))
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
    reuse = sorted((len(t), r, tag) for (tag, r), t in ref_times.items())
    counts = [x[0] for x in reuse]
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
        bpm = chart_bpm[tag]
        grid = 15000.0 / bpm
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
    within = sum(c for k, c in steps.items() if k <= 4)
    print(f"  gaps <= 4 steps: {within/max(1,tot):.3f}")

    # ---- E. chords ----
    print("\n== chords ==")
    diff = sum(1 for _, _, g in chord_sets if len({r for _, r in g}) > 1)
    print(f"  chord times {len(chord_sets)}  different refs {diff/max(1,len(chord_sets)):.3f}")
    # Do the same ref+lane pairs repeat across chord times of a chart?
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
    print("\n== W-bank timbre by lane (ffmpeg decode) ==")
    ojm = {}
    for n, b in cache.items():
        if n.lower().endswith(".ojm"):
            ojm.update(m30(b))
    dec = {}
    def decode(ref):
        if ref in dec:
            return dec[ref]
        raw = ojm.get(ref)
        if raw is None:
            dec[ref] = None
            return None
        p = subprocess.run(["ffmpeg", "-v", "error", "-i", "pipe:0", "-f", "f32le",
                            "-ac", "1", "-ar", "22050", "pipe:1"], input=raw,
                           stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        x = np.frombuffer(p.stdout, dtype="<f4")
        dec[ref] = x if x.size else None
        return dec[ref]
    lane_tim = collections.defaultdict(list)
    for (tag, lane), c in lane_refs.items():
        for ref, cnt in c.most_common(6):
            x = decode(ref)
            if x is None or len(x) < 256 or not np.abs(x).max():
                continue
            w = x[:min(len(x), 22050)]
            sp = np.abs(np.fft.rfft(w * np.hanning(len(w))))
            fr = np.fft.rfftfreq(len(w), 1 / 22050)
            cen = float((sp * fr).sum() / max(1e-9, sp.sum()))
            lane_tim[lane].append((ref, cnt, len(x) / 22050 * 1000, cen,
                                   float(np.sqrt((w**2).mean()))))
    for lane in range(7):
        v = lane_tim[lane]
        if not v:
            continue
        print(f"  lane {lane}: samples {len(v)}  centroid median "
              f"{statistics.median(x[3] for x in v):7.0f} Hz  "
              f"duration median {statistics.median(x[2] for x in v):6.1f} ms  "
              f"rms median {statistics.median(x[4] for x in v):.3f}")
    # centroid spread within a lane vs across lanes
    within_c = [statistics.pstdev([x[3] for x in v]) for v in lane_tim.values() if len(v) > 2]
    allc = [x[3] for v in lane_tim.values() for x in v]
    print(f"  centroid std within lane median {statistics.median(within_c):.0f} Hz  "
          f"across all {statistics.pstdev(allc):.0f} Hz")

    return dict(ref_lanes=ref_lanes, lane_refs=lane_refs, ref_times=ref_times,
                chord_sets=chord_sets, chart_bpm=chart_bpm, nnotes=nnotes,
                steps=steps, modal=modal, h_cond=h_cond, h_lane=h_lane)


if __name__ == "__main__":
    analyse(sys.argv[1:] or PACKS)
