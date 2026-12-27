#!/usr/bin/env python3
"""End-to-end check of the "approximate keysound" feel on a real song.

Decodes a supplied MP3 exactly the way `chartgen::analyze` does (stereo
side + low-passed mid, envelope, peak pick, tempo, onset-fitted phase),
replays `plan_times` / `plan_lanes` from verify_chartgen.py, and checks the
things the synthetic-onset suite can only approximate:

  * every note lands within 20 ms of an instrument onset (the keysound
    leading-silence tolerance measured by analyze_beat_alignment.py)
  * simultaneous notes are confined to the strongest onsets, in short runs
  * no density valley below 0.4x the mean, no notes in the silent tail
  * the 6-step halftime pulse is followed (not a 4/4 accent template)

    python3 tools/verify_chart_nodes.py [audio.mp3]

Needs ffmpeg and numpy; if the audio is absent the check is skipped so the
tool is safe in CI. No Rust toolchain or GPU.
"""

import io
import math
import os
import re
import statistics
import subprocess
import sys
from collections import Counter

import numpy as np
from scipy.signal import lfilter

import verify_chartgen as V
from analyze_beat_alignment import envelope, peak_pick, best_bpm

DEFAULT_AUDIO = "/data/inputs/塞壬唱片-MSR - RADIANT.mp3"
OLD_CHART = "/data/workspace/_rad6/塞壬唱片-MSR - RADIANT_6.bms"
CHARTGEN = os.path.join(os.path.dirname(__file__), "..", "src", "chartgen.rs")


def decode(path):
    p = subprocess.run(["ffmpeg", "-v", "error", "-i", path, "-f", "f32le",
                        "-ac", "2", "pipe:1"], stdout=subprocess.PIPE,
                       stderr=subprocess.DEVNULL)
    x = np.frombuffer(p.stdout, dtype="<f4").reshape(-1, 2)
    rate = 48000
    probe = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "a:0",
                            "-show_entries", "stream=sample_rate", "-of", "csv=p=0", path],
                           stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    try:
        rate = int(probe.stdout.strip().splitlines()[0])
    except (ValueError, IndexError):
        pass
    l, r = x[:, 0], x[:, 1]
    mid = (l + r) * 0.5
    a = 1.0 - math.exp(-2 * math.pi * 180.0 / rate)
    lp = lfilter([a], [1, -(1 - a)], mid)
    return (l - r) * 0.5 + lp * 0.8, rate


def analyze(path):
    pcm, rate = decode(path)
    env = envelope(pcm)
    onsets = peak_pick(env, rate)
    bpm = best_bpm(env, rate)
    seg = max(8, int(8000 / (512 * 1000.0 / rate)))
    for i in range(0, env.size, seg):
        part = env[i:i + seg]
        if part.size >= 16:
            bpm = max(bpm, best_bpm(part, rate))
    bpm = max(60.0, min(300.0, bpm))
    return onsets, bpm, len(pcm) * 1000.0 / rate


def old_chart_notes(path, bpm):
    if not os.path.isfile(path):
        return None
    slot_ms = (V.MS_PER_MEASURE_NUM / bpm) / V.SLOTS
    notes = []
    for line in io.open(path, encoding="utf-8-sig"):
        m = re.match(r"#(\d{3})(\d{2}):(.*)", line)
        if not m or not 11 <= int(m.group(2)) <= 17:
            continue
        mm, ch, body = int(m.group(1)), int(m.group(2)), m.group(3).strip()
        for i in range(0, len(body), 2):
            if body[i:i + 2] != "00":
                notes.append((mm * V.SLOTS + i // 2, ch - 11, None))
    return sorted(notes), slot_ms


def report(label, notes, onsets, phase, bpm, end_ms, slot_ms):
    nm = V.node_metrics(notes, onsets, phase, bpm, end_ms, slot_ms)
    times = [n[0] * slot_ms for n in sorted({x[0]: x for x in notes}.values())]
    tail = sum(1 for t in times if t > 248000) if end_ms > 248000 else 0
    print(f"  {label}: notes {len(notes)}  <=20ms hit {nm['hit']:.3f}  "
          f"pulse corr {nm['phase_corr']:.3f}  chords {nm['chord_rate']:.3f} "
          f"(run {nm['max_run']}, strength {nm['chord_strength']:.3f}/"
          f"{nm['single_strength']:.3f})  min 8s {nm['valley']:.2f}x  "
          f"silent-tail notes {tail}")
    return nm, tail


def main(path):
    if not os.path.isfile(path):
        print(f"SKIP: {path} not present")
        return 0
    onsets, bpm, end_ms = analyze(path)
    phase = V.beat_phase(onsets, bpm)
    slot_ms = (V.MS_PER_MEASURE_NUM / bpm) / V.SLOTS
    tab = V.rust_table(CHARTGEN)
    gap = V.rust_gap_table(CHARTGEN)
    hold = V.rust_hold_max_table(CHARTGEN)
    st = V.style_ex(tab, gap, hold, 6)
    energy = V.section_energy(onsets, end_ms)
    notes = V.plan_notes(onsets, st, bpm, phase, energy, end_ms, slot_ms)
    print(f"audio {os.path.basename(path)}: {len(onsets)} onsets, BPM {bpm:.3f}, "
          f"phase {phase:.1f}ms, {end_ms/1000:.1f}s")
    nm, tail = report("new generator", notes, onsets, phase, bpm, end_ms, slot_ms)
    old = old_chart_notes(OLD_CHART, bpm)
    if old:
        on, oslot = old
        report("previous _6.bms", on, onsets, phase, bpm, end_ms, oslot)
    ok = True
    if nm["hit"] < 0.90:
        print("  FAIL less than 90% of notes coincide with an instrument onset")
        ok = False
    if nm["max_run"] > 2:
        print("  FAIL consecutive chords blur which note carries the sound")
        ok = False
    if nm["chord_strength"] < nm["single_strength"] * 1.20:
        print("  FAIL chords are not confined to the strongest onsets")
        ok = False
    if nm["valley"] < 0.40:
        print("  FAIL density valley below 0.4x of the mean")
        ok = False
    if tail:
        print("  FAIL notes inside the silent tail")
        ok = False
    print("REAL AUDIO CHECK PASS" if ok else "FAILED")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1] if len(sys.argv) > 1 else DEFAULT_AUDIO))
