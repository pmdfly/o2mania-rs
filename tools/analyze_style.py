#!/usr/bin/env python3
"""Measure the playable-note style of the supplied real OJN packs.

Only OJN channels 2..=8 are counted -- what chart::build turns into Notes.
Channels >= 9 are auto-played samples, and OJM audio containers, .sr files
and every non-O2JAM example pack are excluded. No Rust toolchain or audio
device is needed. The generator's difficulty numbers live in LEVEL_STATS (its 对称 / 等距 /
阶梯 pattern constants are measured by analyze_patterns.py); this script
reports the surrounding style for comparison with verify_chartgen.py:

  * 8-second segment coverage
  * chord ratios (notes sharing a 15 ms bucket)
  * long-note share and length (note_type 2/3 pairs)
  * per-lane usage

The by-level density printed at the end counts all non-zero note events
(including LN tails), so it is not the same as the played-note density used
for difficulty calibration in verify_chartgen.py. This reports the complete
189-chart corpus; verify_chartgen.py removes the 10 outliers before fitting
LEVEL_STATS and the hand-transition weights.

    python3 tools/analyze_style.py /data/inputs/O2Jam.zip /data/inputs/'O2Jam (2).zip' ...
"""

import os
import statistics
import struct
import sys
import zipfile
from collections import Counter, defaultdict

MS_PER_MEASURE_NUM = 240000.0
SEG_MS = 8000.0


def read_header(b):
    if len(b) < 300 or b[4:8] != b"ojn\0":
        return None
    bpm = struct.unpack_from("<f", b, 16)[0]
    levels = list(struct.unpack_from("<3H", b, 20))
    durations = list(struct.unpack_from("<3I", b, 272))
    offsets = list(struct.unpack_from("<4I", b, 284))
    return bpm, levels, durations, offsets


def packages(b, start, end):
    off = start
    while off + 8 <= end:
        measure, channel, count = struct.unpack_from("<IHH", b, off)
        off += 8
        if off + count * 4 > end:
            break
        ev = []
        for j in range(count):
            if channel < 2:
                ev.append(struct.unpack_from("<f", b, off + j * 4)[0])
            else:
                ev.append(struct.unpack_from("<HBB", b, off + j * 4))
        yield measure, channel, ev
        off += count * 4


def main(paths):
    zips = [p for p in paths if os.path.isfile(p)]
    if not zips:
        zips = [
            "/data/inputs/O2Jam.zip",
            "/data/inputs/O2Jam (2).zip",
            "/data/inputs/O2Jam（3）.zip",
        ]
    zips = [p for p in zips if os.path.isfile(p)]
    chord = Counter()
    types = Counter()
    lanes = [0] * 7
    hold_lens = []
    coverages = []
    by_level = defaultdict(list)
    charts = 0
    for z in zips:
        with zipfile.ZipFile(z) as f:
            for name in f.namelist():
                if not name.lower().endswith(".ojn"):
                    continue
                h = read_header(f.read(name))
                if not h:
                    continue
                b = f.read(name)
                bpm, levels, durations, offsets = h
                for i in range(3):
                    if levels[i] <= 0:
                        continue
                    measure_ms = MS_PER_MEASURE_NUM / max(bpm, 1.0)
                    buckets = defaultdict(int)
                    opens = {}
                    seg = Counter()
                    for measure, channel, ev in packages(b, offsets[i], offsets[i + 1]):
                        if not 2 <= channel <= 8:
                            continue
                        for j, v in enumerate(ev):
                            val, _, nt = v
                            if val == 0:
                                continue
                            types[nt] += 1
                            t = measure * measure_ms + j * measure_ms / max(len(ev), 1)
                            buckets[int(t // 15)] += 1
                            seg[int(t // SEG_MS)] += 1
                            lane = channel - 2
                            if 0 <= lane < 7:
                                lanes[lane] += 1
                            if nt == 2:
                                opens.setdefault(lane, t)
                            elif nt == 3 and lane in opens:
                                hold_lens.append(t - opens.pop(lane))
                    for k, v in buckets.items():
                        chord[v] += 1
                    dur = durations[i] or (max(seg, default=0) + 1) * SEG_MS / 1000.0
                    n_seg = max(1, int(dur * 1000.0 // SEG_MS))
                    coverages.append(min(1.0, len(seg) / n_seg))
                    if dur > 0:
                        by_level[levels[i]].append(sum(buckets.values()) / dur)
                    charts += 1
    total = sum(chord.values())
    notes = types[0] + types[2]
    print("charts:", charts, "levels:", len(by_level))
    print("8s segment coverage median:", round(statistics.median(coverages), 3))
    print("buckets with >=2 / >=3 notes:",
          round(sum(v for k, v in chord.items() if k >= 2) / total, 3),
          round(sum(v for k, v in chord.items() if k >= 3) / total, 3))
    print("long-note share:", round(types[2] / max(notes, 1), 4),
          "median length ms:", round(statistics.median(hold_lens), 1) if hold_lens else 0)
    print("lane histogram:", lanes)
    print("level charts median notes/s")
    for lv in sorted(by_level):
        v = sorted(by_level[lv])
        print(f"{lv:5d} {len(v):6d} {v[len(v) // 2]:8.2f}")


if __name__ == "__main__":
    main(sys.argv[1:])
