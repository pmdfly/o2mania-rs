#!/usr/bin/env python3
"""Reproduce the retired difficulty curve from the real OJN packs.

HISTORICAL ONLY. The three O2Jam*.zip bundles contain 63 OJN files with three
difficulty sections each; this script reads only their 300-byte headers (no
Rust toolchain / audio device needed), reports `note_counts / duration` per
level, and compares it with the old linear fit. With no arguments it uses the
supplied pack paths, like verify_chartgen.py / analyze_style.py; paths can also
be given explicitly:

    python3 tools/calibrate_onset.py [O2Jam.zip ...]

The header's `note_counts` field is much smaller than the notes actually
played by `chart::build` in these packs (e.g. 377 vs 545 for one level-6
chart), so the curve printed below is what the *old* `chartgen::density_for`
used and made low-level generated charts ~3x too easy. The generator now
uses the per-level played-note table in `LEVEL_STATS`, recomputed and checked
by `verify_chartgen.py`; the onset envelope (`chartgen::analyze` plus
`peak_pick`) is computed in Rust and only decides which peaks win inside a
segment, not the target density. This script is kept to show where the old
curve came from.
"""

import os
import struct
import sys
import zipfile
from collections import defaultdict

MS_PER_MEASURE_NUM = 240000.0
DIFF_NAMES = ("EX", "NX", "HD")

PACKS = ["/data/inputs/O2Jam.zip", "/data/inputs/O2Jam (2).zip", "/data/inputs/O2Jam（3）.zip"]


def read_ojn(b):
    # OJN header (see src/ojn.rs): song_id:i32 @0, magic "ojn\0" @4,
    # encode_version:f32 @8, genre:i32 @12, bpm:f32 @16, levels[3]:u16 @20,
    # event_counts @28, note_counts @40, measure_counts @52, durations_s @272.
    if len(b) < 300 or b[4:8] != b"ojn\0":
        return None
    bpm = struct.unpack_from("<f", b, 16)[0]
    levels = list(struct.unpack_from("<3H", b, 20))
    events = list(struct.unpack_from("<3I", b, 28))
    notes = list(struct.unpack_from("<3I", b, 40))
    measures = list(struct.unpack_from("<3I", b, 52))
    durations = list(struct.unpack_from("<3I", b, 272))
    return bpm, levels, notes, events, measures, durations


def old_curve(level):
    """The retired chartgen::density_for (header note_counts fit), for contrast."""
    return min(15.0, 1.017 + 0.4824 * max(1, min(99, level)))


def main(paths):
    by_level = defaultdict(list)
    charts = 0
    zips = [p for p in paths if os.path.isfile(p)] or [p for p in PACKS if os.path.isfile(p)]
    for z in zips:
        with zipfile.ZipFile(z) as f:
            for name in f.namelist():
                if not name.lower().endswith(".ojn"):
                    continue
                head = read_ojn(f.read(name))
                if not head:
                    continue
                bpm, levels, notes, events, measures, durations = head
                for i in range(3):
                    lv, n = levels[i], notes[i]
                    if lv <= 0 or n <= 0:
                        continue
                    # Prefer the header's duration; fall back to measure count
                    # x 240000/BPM. Both are calibration proxies, not exact
                    # note times, so the median per level is what matters.
                    seconds = durations[i]
                    if seconds <= 0:
                        m = max(1, measures[i] or events[i] / 32.0)
                        seconds = m * MS_PER_MEASURE_NUM / max(bpm, 1.0) / 1000.0
                    if seconds > 0:
                        by_level[lv].append(min(60.0, n / seconds))
                        charts += 1
    print("OJN charts read:", charts, "distinct levels:", len(by_level))
    print("level  charts  header notes/s     old curve (unused)")
    for lv in sorted(by_level):
        v = sorted(by_level[lv])
        med = v[len(v) // 2]
        print(f"{lv:5d}  {len(v):6d}  {med:16.2f}   {old_curve(lv):16.2f}")
    if by_level:
        lo = min(by_level)
        hi = max(by_level)
        print(f"\nlevel range {lo}..{hi}, median notes/s "
              f"{sorted(by_level[lo])[len(by_level[lo]) // 2]:.2f} .. "
              f"{sorted(by_level[hi])[len(by_level[hi]) // 2]:.2f}")
        print("old curve", f"{old_curve(lo):.2f} .. {old_curve(hi):.2f}")
        pts = []
        for lv in sorted(by_level):
            v = sorted(by_level[lv])
            pts.append((lv, v[len(v) // 2], len(v)))
        w = sum(c for _, _, c in pts)
        sx = sum(l * c for l, _, c in pts)
        sy = sum(y * c for _, y, c in pts)
        sxx = sum(l * l * c for l, _, c in pts)
        sxy = sum(l * y * c for l, y, c in pts)
        b = (sxy - sx * sy / w) / (sxx - sx * sx / w)
        a = (sy - b * sx) / w
        print(f"weighted fit: density = {a:.4f} + {b:.4f} * level "
              f"(retired curve used 1.0170 + 0.4824 * level, capped at 15)")


if __name__ == "__main__":
    main(sys.argv[1:] or [])
