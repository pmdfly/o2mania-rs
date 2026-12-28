#!/usr/bin/env python3
"""Measure what the music does *under* a long note in the reference charts.

Audio for each kept chart comes from one of two sources:

  * the whole-song Ogg carried by its OJM (M30 codec 0, 99 songs), or
  * a remix of that OJM's W-bank keysounds replayed on the OJN event
    timeline (tools/remix_keysounds.py), for the ~354 songs with no whole-song
    Ogg. Both are put on the OJN event time axis so note times compare
    directly with onset times.

For every playable long note (OJN note_type 2 paired with the next type 3 on
the same lane), compare:

  * onset strength / distance at the hold's start, versus a plain tap;
  * RMS sustain and onset density inside the hold, versus an equal-length
    window starting at a plain tap;
  * RMS decay across the hold, and whether a fresh onset arrives at its end;
  * normalised song position and 16-step phase, versus taps;
  * the hold's own keysound (W-bank ref): effective duration and RMS decay.

`--calibrate` runs both audio sources on the 99 songs that have an original
Ogg and prints the two sets of ratios side by side, i.e. how much the remix
path biases the measurement.

    python3 tools/analyze_hold_music.py [--calibrate] [pack.zip ...]

Needs ffmpeg and soundfile; no Rust toolchain or audio device.
"""

import bisect
import glob
import math
import os
import statistics
import struct
import subprocess
import sys
import zipfile
from collections import Counter, defaultdict

import numpy as np

import analyze_beat_alignment as B
import analyze_style_profiles as S
import remix_keysounds as R
import verify_chartgen as V

MS_PER_MEASURE_NUM = 240000.0


def default_packs():
    return S.default_packs()


def load_songs(paths):
    """Yield (ojn name, ojn bytes, original whole-song ogg or None, ojm bytes).

    A generator on purpose: the 31 packs hold ~2 GB of OJM payloads, so only
    one song may be resident at a time.
    """
    for z in paths:
        with zipfile.ZipFile(z) as f:
            names = {n.lower(): n for n in f.namelist()}
            for low, orig in names.items():
                if not low.endswith(".ojn"):
                    continue
                ojm = f.read(names[low[:-4] + ".ojm"]) if low[:-4] + ".ojm" in names else None
                yield (low, f.read(orig),
                       B.ojm_ogg(ojm) if ojm is not None else None, ojm)


def chart_lanes(b, h, i):
    """(t_ms, lane, note_type, ref) on playable lanes, time-ordered."""
    bpm, levels, durs, offs = h
    mm = MS_PER_MEASURE_NUM / max(bpm, 1.0)
    notes = []
    for m, ch, ev in V.packages(b, offs[i], offs[i + 1]):
        if not 2 <= ch <= 8:
            continue
        for j, v in enumerate(ev):
            value, _, nt = v
            if value:
                t = m * mm + j * mm / max(len(ev), 1)
                notes.append((t, ch - 2, nt, value))
    notes.sort()
    return notes, bpm, (durs[i] or (notes[-1][0] + 1000.0) / 1000.0 if notes else 0.0)


def holds(notes):
    """Pair each type-2 start with the next type-3 on the same lane."""
    opens = {}
    out = []
    for t, lane, nt, ref in notes:
        if nt == 2:
            opens[lane] = (t, ref)
        elif nt == 3 and lane in opens:
            s, r = opens.pop(lane)
            if t > s:
                out.append((s, t, lane, r))
    return out


def rms_window(pcm, rate, start_ms, end_ms):
    a = max(0, int(start_ms * rate / 1000.0))
    b = min(len(pcm), int(end_ms * rate / 1000.0))
    if b <= a + 16:
        return None
    return float(np.sqrt(np.mean(pcm[a:b].astype(np.float64) ** 2)))


def rms_decay(pcm, rate, start_ms, end_ms):
    d = (end_ms - start_ms) / 4.0
    h = rms_window(pcm, rate, start_ms, start_ms + d)
    t = rms_window(pcm, rate, end_ms - d, end_ms)
    if h is None or t is None or h <= 1e-9:
        return None
    return t / h


def onset_near(onsets, t, tol_ms):
    ts = [x[0] for x in onsets]
    j = bisect.bisect_left(ts, t)
    c = [onsets[k] for k in (j - 1, j) if 0 <= k < len(onsets)]
    if not c:
        return 0.0, math.inf
    best = min(c, key=lambda x: abs(x[0] - t))
    if abs(best[0] - t) > tol_ms:
        return 0.0, abs(best[0] - t)
    return best[1], abs(best[0] - t)


def onset_count(onsets, a, b):
    ts = [x[0] for x in onsets]
    return bisect.bisect_left(ts, b) - bisect.bisect_left(ts, a)


def m30_wav(raw):
    """W-bank keysound Ogg refs -> bytes."""
    smp = R.m30_samples(raw) if raw is not None and raw[:4] == b"M30\x00" else {}
    return {k: d for k, (c, d) in smp.items() if c == 5 and d[:4] == b"OggS"}


def keysound_shape(ogg):
    p = subprocess.run(["ffmpeg", "-v", "error", "-i", "pipe:0", "-f", "f32le",
                        "-ac", "1", "pipe:1"], input=ogg, stdout=subprocess.PIPE,
                       stderr=subprocess.DEVNULL)
    x = np.frombuffer(p.stdout, dtype="<f4")
    if x.size < 4800:
        return None
    rate = 44100.0
    i = ogg.find(b"\x01vorbis")
    if i >= 0 and i + 16 <= len(ogg):
        rate = struct.unpack_from("<I", ogg, i + 12)[0] or rate
    n = int(0.010 * rate)
    frames = x[:(len(x) // n) * n].reshape(-1, n)
    r = np.sqrt((frames.astype(np.float64) ** 2).mean(axis=1))
    if r.max() <= 1e-9:
        return None
    live = np.flatnonzero(r > r.max() * 0.10)
    if live.size == 0:
        return None
    dur = (live[-1] + 1) * 10.0
    q = int(len(r) * 0.25)
    dec = float(r[-q:].mean() / max(1e-9, r[:q].mean())) if q else None
    return dur, dec


def summarise(name, seq, quiet=False):
    v = [x for x in seq if x is not None and math.isfinite(x)]
    if not v:
        if not quiet:
            print("  %-34s n=0" % name)
        return None
    if not quiet:
        print("  %-34s n=%6d  mean %.3f  median %.3f  p10 %.3f  p90 %.3f"
              % (name, len(v), statistics.mean(v), statistics.median(v),
                 np.percentile(v, 10), np.percentile(v, 90)))
    return statistics.median(v)


def accumulate(H, T, pcm, rate, onsets, notes, bpm, dur, phase, wb, ks, cap=400):
    hs = holds(notes)
    taps = [(t, lane, ref) for t, lane, nt, ref in notes if nt == 0]
    grid = 15000.0 / bpm
    ts = [x[0] for x in onsets]
    ss = [x[1] for x in onsets]

    def near(t, tol=40.0):
        j = bisect.bisect_left(ts, t)
        c = [k for k in (j - 1, j) if 0 <= k < len(ts)]
        if not c:
            return 0.0, math.inf
        k = min(c, key=lambda q: abs(ts[q] - t))
        if abs(ts[k] - t) > tol:
            return 0.0, abs(ts[k] - t)
        return ss[k], abs(ts[k] - t)

    def count(a, b):
        return bisect.bisect_left(ts, b) - bisect.bisect_left(ts, a)

    for s, e, lane, ref in hs:
        strength, dist = near(s)
        H["start_onset_strength"].append(strength)
        H["start_onset_dist_ms"].append(dist)
        H["inside_rms"].append(rms_window(pcm, rate, s, e))
        H["inside_decay"].append(rms_decay(pcm, rate, s, e))
        H["inside_onsets_per_s"].append(count(s, e) / max(1e-9, (e - s) / 1000.0))
        H["end_onset_strength"].append(near(e)[0])
        H["position"].append(s / max(1.0, dur * 1000.0))
        H["phase"].append(round((s - phase) / grid) % 16)
        H["len_ms"].append(e - s)
        if ref in wb and len(ks) < cap:
            q = keysound_shape(wb[ref])
            if q:
                ks.append(q)
    for t, lane, ref in taps:
        strength, dist = near(t)
        T["start_onset_strength"].append(strength)
        T["start_onset_dist_ms"].append(dist)
        T["position"].append(t / max(1.0, dur * 1000.0))
        T["phase"].append(round((t - phase) / grid) % 16)
    if hs and taps:
        L = statistics.median([e - s for s, e, _, _ in hs])
        for t, _, _ in taps[::max(1, len(taps) // 200)]:
            T["inside_rms"].append(rms_window(pcm, rate, t, t + L))
            T["inside_decay"].append(rms_decay(pcm, rate, t, t + L))
            T["inside_onsets_per_s"].append(count(t, t + L) / max(1e-9, L / 1000.0))
    return len(hs), len(taps)


def ratios(H, T, quiet=False):
    out = {}
    for k in ("start_onset_strength", "start_onset_dist_ms", "position",
              "inside_rms", "inside_decay", "inside_onsets_per_s"):
        a, b = summarise("hold " + k, H[k], quiet), summarise("tap  " + k, T[k], quiet)
        out[k] = (a, b, a / max(1e-9, b) if a and b else None)
        if not quiet and a and b:
            print("    ratio hold/tap %.3f" % out[k][2])
    for who, D in (("hold", H), ("tap", T)):
        c = Counter(int(x) for x in D["phase"] if isinstance(x, (int, float)))
        n = sum(c.values()) or 1
        out[who + "_phase0"] = c[0] / n
        out[who + "_phase15"] = c[15] / n
        out[who + "_odd"] = sum(c[k] for k in range(16) if k % 2) / n
        if not quiet:
            print("  %s 16-step phase: %s  odd %.3f" %
                  (who, [round(c[k] / n, 3) for k in range(16)], out[who + "_odd"]))
    return out


def main(paths, calibrate=False):
    packs = [p for p in paths if os.path.isfile(p)] or default_packs()
    corpus = S.style_aware_corpus(packs)
    allowed = {(k[1], k[2]) for k in corpus["kept"]}
    rx = R.Remixer()
    n_ojn = sum(1 for z in packs for n in zipfile.ZipFile(z).namelist()
                if n.lower().endswith(".ojn"))
    print("OJN songs: %d   kept charts: %d" % (n_ojn, corpus["n_kept"]))

    G = {"original": (defaultdict(list), defaultdict(list)),
         "remix": (defaultdict(list), defaultdict(list)),
         "calib_original": (defaultdict(list), defaultdict(list)),
         "calib_remix": (defaultdict(list), defaultdict(list))}
    ks_shape = []
    by_level = defaultdict(lambda: [0, 0, []])
    used = Counter()
    no_audio = 0
    for name, ojn, ogg, ojm in load_songs(packs):
        rx.reset_song()
        h = V.header(ojn)
        if not h:
            continue
        orig_pcm, orig_rate = (B.decode_ogg(ogg) if ogg is not None else (None, 0))
        if orig_pcm is not None and len(orig_pcm) < 44100:
            orig_pcm = None
        wb = m30_wav(ojm)
        for i in range(3):
            if (name, i) not in allowed:
                continue
            notes, bpm, dur = chart_lanes(ojn, h, i)
            if len(notes) < 30 or dur <= 0:
                continue
            hs = holds(notes)
            by_level[h[1][i]][0] += len(notes)
            by_level[h[1][i]][1] += len(hs)
            by_level[h[1][i]][2].extend(e - s for s, e, _, _ in hs)
            sources = []
            if orig_pcm is not None:
                sources.append(("original", orig_pcm, orig_rate))
                if calibrate:
                    sources.append(("calib_original", orig_pcm, orig_rate))
            if ojm is not None and (orig_pcm is None or calibrate):
                ev = R.ojn_events(ojn, i)
                if ev:
                    pcm = rx.pcm(ev, ojm, dur * 1000.0, key=name)
                    if np.abs(pcm).max() > 1e-6:
                        if ogg is None:
                            sources.append(("remix", pcm, R.RATE))
                        else:
                            sources.append(("calib_remix", pcm, R.RATE))
            if not sources:
                no_audio += 1
                continue
            for tag, pcm, rate in sources:
                env = B.envelope(pcm)
                onsets = B.peak_pick(env, rate)
                if not onsets:
                    continue
                phase = V.beat_phase(onsets, bpm)
                H, T = G[tag]
                nh, nt = accumulate(H, T, pcm, rate, onsets, notes, bpm, dur,
                                    phase, wb, ks_shape)
                used[tag] += 1
    print("usable chart/difficulty pairs by source:", dict(used),
          " no audio:", no_audio)
    print("remix stats:", rx.stats)
    # The corpus takes ~15 minutes to accumulate; keep the raw per-hold
    # values so report tweaks never require another decode pass.
    import json
    with open("/data/workspace/hold_full_data.json", "w") as fp:
        json.dump(dict(sources={t: [dict(H), dict(T)] for t, (H, T) in G.items()},
                       by_level={str(k): v for k, v in by_level.items()},
                       ks_shape=ks_shape, used=dict(used), stats=rx.stats,
                       no_audio=no_audio), fp)

    for tag in ("original", "remix"):
        H, T = G[tag]
        print("\n== %s: hold start vs tap ==" % tag)
        r = ratios(H, T)
        print("  median hold len %.0f ms, end onset strength %.3f"
              % (summarise("len_ms", H["len_ms"], True) or 0,
                 summarise("end_onset_strength", H["end_onset_strength"], True) or 0))
        print("  phase0 %.3f/%.3f  phase15 %.3f/%.3f  odd %.3f/%.3f"
              % (r["hold_phase0"], r["tap_phase0"], r["hold_phase15"], r["tap_phase15"],
                 r["hold_odd"], r["tap_odd"]))
    if calibrate:
        print("\n== calibration: same 99 songs, original Ogg vs remix ==")
        ro = ratios(*G["calib_original"], quiet=True)
        rr = ratios(*G["calib_remix"], quiet=True)
        for k in ("start_onset_strength", "position", "inside_rms",
                  "inside_decay", "inside_onsets_per_s"):
            print("  %-26s original %.3f  remix %.3f" % (k, ro[k][2], rr[k][2]))
        for k in ("hold_phase0", "hold_phase15", "hold_odd"):
            print("  %-26s original %.3f  remix %.3f" % (k, ro[k], rr[k]))

    # Combined corpus: original Ogg where available, remix elsewhere.
    CH, CT = defaultdict(list), defaultdict(list)
    for tag in ("original", "remix"):
        for k, v in G[tag][0].items():
            CH[k].extend(v)
        for k, v in G[tag][1].items():
            CT[k].extend(v)
    print("\n== COMBINED corpus (original + remix) ==")
    print("  holds %d  taps %d" % (len(CH["len_ms"]), len(CT["position"])))
    rr = ratios(CH, CT)
    print("\n  headline ratios:")
    print("    onset strength %.3f  inside RMS %.3f  inside onsets/s %.3f  position %.3f"
          % (rr["start_onset_strength"][2], rr["inside_rms"][2],
             rr["inside_onsets_per_s"][2], rr["position"][2]))
    print("    phase0 hold/tap %.3f/%.3f (%.3fx)  phase15 %.3f/%.3f (%.3fx)  odd %.3f/%.3f"
          % (rr["hold_phase0"], rr["tap_phase0"], rr["hold_phase0"] / rr["tap_phase0"],
             rr["hold_phase15"], rr["tap_phase15"], rr["hold_phase15"] / rr["tap_phase15"],
             rr["hold_odd"], rr["tap_odd"]))
    print("    hold len median %.0f ms, end onset strength %.3f"
          % (summarise("len", CH["len_ms"], True) or 0,
             summarise("end", CH["end_onset_strength"], True) or 0))
    if ks_shape:
        print("\n== hold keysound (W-bank) itself ==")
        summarise("effective duration ms", [x[0] for x in ks_shape])
        summarise("tail/head RMS decay", [x[1] for x in ks_shape])

    print("\n== by level (full kept corpus, all audio sources) ==")
    print("  lv  notes  holds  share   median_len")
    for lv in sorted(by_level):
        n, nh, lens = by_level[lv]
        if nh:
            print("  %2d %6d %6d  %.4f  %8.0fms" %
                  (lv, n, nh, nh / max(1, n), statistics.median(lens)))

    print("\n== full kept corpus: low-level hold presence ==")
    low = [r for r in corpus["kept_rows"] if r["level"] <= 13]
    positive = [r for r in low if r["hold_rate"] > 0]
    print("  lv<=13 charts %d, with >=1 hold %d (%.3f), median hold_rate %.4f"
          % (len(low), len(positive), len(positive) / max(1, len(low)),
             statistics.median([r["hold_rate"] for r in low])))
    for lv in range(1, 15):
        sub = [r for r in corpus["kept_rows"] if r["level"] == lv]
        if not sub:
            continue
        hp = sum(1 for r in sub if r["hold_rate"] > 0) / len(sub)
        print("  lv%-2d n=%3d  charts with holds %.3f  median max concurrent %.0f  "
              "median hold_share %.4f  median hold_ms %.0f"
              % (lv, len(sub), hp,
                 statistics.median([r["hold_max_overlap"] for r in sub]),
                 statistics.median([r["hold_share"] for r in sub]),
                 statistics.median([r["hold_ms"] for r in sub])))
    return CH, CT, rr


if __name__ == "__main__":
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    main(args, calibrate="--calibrate" in sys.argv)
