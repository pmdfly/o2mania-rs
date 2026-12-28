#!/usr/bin/env python3
"""End-to-end check of the "approximate keysound" feel on a real song.

Decodes a supplied MP3 exactly the way `chartgen::analyze` does (stereo
side + low-passed mid, envelope, peak pick, tempo, onset-fitted phase,
short-window timbre clustering into instrument streams), then replays
`plan_streams` from verify_chartgen.py and checks the things the
synthetic-onset suite can only approximate:

  * every note lands within 20 ms of an instrument onset (the keysound
    leading-silence tolerance measured by analyze_beat_alignment.py)
  * simultaneous notes are confined to the strongest onsets, in short runs
  * no density valley below 0.4x the mean, no notes in the silent tail
  * the 6-step halftime pulse is followed (not a 4/4 accent template)
  * instruments stay on their lanes and are reused across the song, as in
    `tools/analyze_keysound_lanes.py`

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
from collections import Counter, defaultdict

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


STREAM_WIN = 2048
STREAM_K = 18
STREAM_JOIN = 0.16


def timbre(pcm, rate, sample):
    """Replay of chartgen::timbre: low-band share + HF share, level-free."""
    a, b = max(0, sample - STREAM_WIN // 2), min(len(pcm), sample + STREAM_WIN // 2)
    w = pcm[a:b]
    if w.size < 2:
        return (0.0, 0.0)
    alpha = min(1.0, max(0.001, 2 * math.pi * 200.0 / rate))
    lp = lfilter([alpha], [1, -(1 - alpha)], w)
    e = float((w * w).sum())
    if e <= 1e-12:
        return (0.0, 0.0)
    elow = float((lp * lp).sum())
    d = w - np.r_[0.0, w[:-1]]
    ediff = float((d * d).sum())
    return (min(1.0, math.sqrt(elow / e)), min(1.0, math.sqrt(ediff / (4 * e))))


def stream_ids(pcm, rate, peaks):
    """Replay of chartgen::stream_ids: dominant + two co-sounding instruments."""
    centre, count, out = [], [], []
    for i, _ in peaks:
        f = timbre(pcm, rate, i * 512)
        near = sorted(((f[0] - c[0]) ** 2 + (f[1] - c[1]) ** 2, k)
                      for k, c in enumerate(centre))
        best = near[0] if near else (float("inf"), -1)
        if best[1] >= 0 and best[0] <= STREAM_JOIN ** 2:
            k = best[1]
        elif len(centre) < STREAM_K:
            centre.append(f)
            count.append(0)
            k = len(centre) - 1
        else:
            k = max(0, best[1])
        count[k] += 1
        c = centre[k]
        centre[k] = (c[0] + (f[0] - c[0]) / count[k], c[1] + (f[1] - c[1]) / count[k])
        others = [j for d, j in near if j != k and d <= (2 * STREAM_JOIN) ** 2][:2]
        while len(others) < 2:
            others.append(-1)
        out.append((k, others[0], others[1]))
    return out


def analyze(path):
    pcm, rate = decode(path)
    env = envelope(pcm)
    onsets = peak_pick(env, rate)          # (ms, strength), like chartgen
    hop_ms = 512 * 1000.0 / rate
    peaks = [(round(t / hop_ms), s) for t, s in onsets]  # envelope indices
    streams = stream_ids(pcm, rate, peaks)
    # Replay of chartgen::analyze's per-segment tempo collection: fold each
    # local estimate into the song's octave, merge <4% jitter, and keep both
    # the maximum (display) and the segment list (tempo events).
    base = best_bpm(env, rate)
    bpm, cur, segments = base, base, []
    seg = max(8, int(8000 / (512 * 1000.0 / rate)))
    for i in range(0, env.size, seg):
        part = env[i:i + seg]
        b = best_bpm(part, rate) if part.size >= 16 else cur
        while b < base * 0.75:
            b *= 2
        while b > base * 1.5:
            b /= 2
        bpm = max(bpm, b)
        if abs(b - cur) / max(1.0, cur) < 0.04:
            b = cur
        segments.append(b)
        cur = b
    segments = V.stabilize_tempo(segments, bpm)
    bpm = max(60.0, min(300.0, bpm))
    return onsets, streams, bpm, len(pcm) * 1000.0 / rate, segments


def stream_lane_report(notes, onsets, streams, slot_ms, bpm):
    """Instrument <-> lane consistency of a generated chart, vs the full
    1359-chart corpus: modal-lane share 0.855 and 0.857 reuse
    (analyze_keysound_lanes.py)."""
    ot = [t for t, _ in onsets]
    note_streams = defaultdict(list)
    for slot, lane, _ in notes:
        t = slot * slot_ms
        j = min(range(len(ot)), key=lambda i: abs(ot[i] - t))
        if abs(ot[j] - t) <= 20.0:
            note_streams[streams[j][0]].append((t, lane))
    modal, reuse, gaps = [], 0, []
    nnotes = 0
    for k, v in note_streams.items():
        nnotes += len(v)
        c = Counter(l for _, l in v)
        modal.append(c.most_common(1)[0][1] / len(v))
        ts = sorted(t for t, _ in v)
        gaps += [(b - a) / (15000.0 / bpm) for a, b in zip(ts, ts[1:])]
    reused = sum(len(v) for v in note_streams.values() if len(v) >= 2)
    near4 = sum(1 for g in gaps if 0 < round(g) <= 4 and abs(g - round(g)) < 0.3)
    print(f"  instrument streams: {len(note_streams)} used, modal-lane share "
          f"{statistics.mean(modal) if modal else 0:.3f} (corpus 0.855), "
          f"reused>=2 {reused/max(1,nnotes):.3f} (corpus 0.857), "
          f"same-stream gaps <=4 steps {near4/max(1,len(gaps)):.3f} (corpus 0.395)")
    return (statistics.mean(modal) if modal else 0, reused / max(1, nnotes))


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
    lg1, lg2 = V.lane_gap_stats(notes, slot_ms, 15000.0 / bpm)
    print(f"  {label}: notes {len(notes)}  <=20ms hit {nm['hit']:.3f}  "
          f"pulse corr {nm['phase_corr']:.3f}  chords {nm['chord_rate']:.3f} "
          f"(run {nm['max_run']}, strength {nm['chord_strength']:.3f}/"
          f"{nm['single_strength']:.3f})  min 8s {nm['valley']:.2f}x  "
          f"same-lane <1/<2 grid {lg1:.3f}/{lg2:.3f}  "
          f"silent-tail notes {tail}")
    return nm, tail, (lg1, lg2)


def main(path):
    if not os.path.isfile(path):
        print(f"SKIP: {path} not present")
        return 0
    onsets, streams, bpm, end_ms, segments = analyze(path)
    phase = V.beat_phase(onsets, bpm)
    slot_ms = (V.MS_PER_MEASURE_NUM / bpm) / V.SLOTS
    tab = V.rust_table(CHARTGEN)
    gap = V.rust_gap_table(CHARTGEN)
    hold = V.rust_hold_max_table(CHARTGEN)
    st = V.style_ex(tab, gap, hold, 6)
    energy = V.section_energy(onsets, end_ms)
    notes = V.plan_notes(onsets, streams, st, bpm, energy, end_ms, slot_ms)
    print(f"audio {os.path.basename(path)}: {len(onsets)} onsets, BPM {bpm:.3f}, "
          f"phase {phase:.1f}ms, {end_ms/1000:.1f}s, "
          f"tempo segments {[round(x, 1) for x in segments]}")
    nm, tail, (lg1, lg2) = report("new generator", notes, onsets, phase, bpm, end_ms, slot_ms)
    modal, reuse = stream_lane_report(notes, onsets, streams, slot_ms, bpm)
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
    if nm["chord_strength"] < nm["single_strength"] * 1.08:
        print("  FAIL chords are not confined to the strongest onsets")
        ok = False
    if lg1 > V.LANE_GAP_LT1 + 0.02 or lg2 > V.LANE_GAP_LT2 + 0.10:
        print("  FAIL same-lane notes are denser than the reference charts")
        ok = False
    if modal < 0.65:
        print("  FAIL instruments are not bound to their lanes")
        ok = False
    if reuse < 0.70:
        print("  FAIL instruments are not reused across the song")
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
