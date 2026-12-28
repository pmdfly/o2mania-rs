#!/usr/bin/env python3
"""Measure how the real OJN reference charts lock to their song's *instrument
onsets* -- the keysound mechanic, not the metrical beat.

Runs on the single style-aware kept corpus (31 packs / 1359 charts). Each
chart gets its song's audio from the whole-song Ogg carried by its OJM
(M30 codec 0, 99 songs) or, when there is none, from a remix of the OJM's
W-bank keysounds replayed on the OJN event timeline
(tools/remix_keysounds.py). It replays `chartgen::analyze`'s envelope /
peak-pick / autocorrelation / phase fit, then compares the *playable* note
times of the reference charts against that grid and onset list. It also
opens the other OJM samples (M30 codec 5 == W-bank keysounds) to measure the
mechanic a generated chart has to imitate:

  * leading silence of the keysound behind a note (note time == sound onset)
  * whether simultaneous notes share a keysound or fire different ones
  * how often chords run consecutively
  * onset hit rate within a fraction of a grid step, versus a flat baseline
  * onset strength on note-bearing vs empty grid points
  * correlation between 8-second onset energy and note count

A generated chart has no keysounds: the only way to approximate that
feel is to put one note on each audible instrument onset. These numbers set
the tolerance and chord rules used by src/chartgen.rs, re-checked by
verify_chartgen.py.

    python3 tools/analyze_beat_alignment.py [O2Jam.zip ...]

Needs ffmpeg on PATH; no Rust toolchain or audio device.
"""

import math
import os
import statistics
import struct
import subprocess
import sys
import zipfile
from collections import Counter, defaultdict

import numpy as np
import verify_chartgen as V

ENV_HOP = 512
MS_PER_MEASURE_NUM = 240000.0
SEG_MS = 8000.0
def default_packs():
    import analyze_style_profiles as S
    return S.default_packs()


PACKS = default_packs()


def xor4(d, key):
    for i in range(len(d)):
        d[i] ^= key[i & 3]


def ojm_ogg(raw):
    """The one whole-song Ogg in an M30 package (codec 0, largest payload)."""
    if raw[:4] != b"M30\x00" or len(raw) < 28:
        return None
    _, flag, count, soff, _, _ = struct.unpack_from("<6i", raw, 4)
    pos = soff if 28 <= soff < len(raw) else 28
    best = None
    for _ in range(count):
        if pos + 52 > len(raw):
            break
        size, codec, _, _, ref, _, _ = struct.unpack_from("<ihhihhi", raw, pos + 32)
        pos += 52
        if pos + size > len(raw):
            break
        d = bytearray(raw[pos:pos + size])
        pos += size
        if flag == 16:
            xor4(d, b"nami")
        elif flag == 32:
            xor4(d, b"0412")
        if codec == 0 and d[:4] == b"OggS" and (best is None or size > len(best)):
            best = bytes(d)
    return best if best is not None and len(best) > 500_000 else None


def decode_ogg(data):
    """Mono f32 PCM at the file's own rate, like `audio::decode`."""
    p = subprocess.run(
        ["ffmpeg", "-v", "error", "-i", "pipe:0", "-f", "f32le", "-ac", "1", "pipe:1"],
        input=data, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    if p.returncode != 0:
        return None, 0
    pcm = np.frombuffer(p.stdout, dtype="<f4")
    rate = 44100
    # Vorbis identification header: rate at bytes 12..16 after "\x01vorbis".
    i = data.find(b"\x01vorbis")
    if i >= 0 and i + 16 <= len(data):
        rate = struct.unpack_from("<I", data, i + 12)[0] or rate
    return pcm, rate


def envelope(pcm, hop=ENV_HOP):
    n = len(pcm) // hop
    x = pcm[:n * hop].reshape(n, hop)
    rms = np.sqrt((x * x).mean(axis=1))
    hp = np.diff(rms, prepend=0.0)
    return np.maximum(hp, 0.0)


def peak_pick(env, rate):
    if env.size < 3:
        return []
    mx = float(env.max())
    if mx <= 1e-9:
        return []
    hop_ms = ENV_HOP * 1000.0 / max(rate, 1)
    gap = max(1, int(55.0 / max(hop_ms, 0.1)))
    win = 32
    # Cumulative sum for the local adaptive mean (window +/- win).
    cs = np.concatenate(([0.0], np.cumsum(env, dtype=np.float64)))
    out = []
    for i in range(1, env.size - 1):
        v = float(env[i])
        if v < env[i - 1] or v < env[i + 1]:
            continue
        a, b = max(0, i - win), min(env.size, i + win)
        mean = (cs[b] - cs[a]) / max(1, b - a)
        if v <= mean * 1.35 or v < mx * 0.06:
            continue
        if out and i - out[-1][0] < gap:
            if out[-1][1] >= v:
                continue
            out.pop()
        out.append((i, v / mx))
    return [(i * hop_ms, s) for i, s in out]


def best_bpm(env, rate):
    hop_ms = ENV_HOP * 1000.0 / max(rate, 1)
    if hop_ms <= 0 or env.size < 8:
        return 0.0
    lo = max(2, int(60000.0 / 200.0 / hop_ms))
    hi = min(int(env.size / 2), int(60000.0 / 60.0 / hop_ms))
    if hi <= lo:
        return 0.0
    x = env - env.mean()
    # FFT autocorrelation: same argmax as the Rust dot-product loop.
    n = 1 << (2 * env.size - 1).bit_length()
    f = np.fft.rfft(x, n)
    ac = np.fft.irfft(f * np.conj(f), n)[:env.size]
    lag = int(np.argmax(ac[lo:hi + 1])) + lo
    if lag <= 0:
        return 0.0
    bpm = 60000.0 / (lag * hop_ms)
    while bpm < 80:
        bpm *= 2
    while bpm > 180:
        bpm /= 2
    return bpm


def fit_phase(times, bpm, weights, tol=0.4):
    """Phase of the 1/4-beat grid that best explains a set of note times."""
    grid = 15000.0 / bpm
    best = (0.0, -math.inf)
    for k in range(48):
        p = grid * k / 48.0
        score = 0.0
        for t in times:
            g = round((t - p) / grid)
            r = abs(t - (p + g * grid))
            if r <= tol * grid:
                score += weights[g % 16] * (1 - r / (tol * grid))
        if score > best[1]:
            best = (p, score)
    return best[0]


def chart_notes(b, i):
    h = V.header(b)
    if not h:
        return []
    bpm, levels, durs, offs = h
    bpm = max(bpm, 1.0)
    mm = MS_PER_MEASURE_NUM / bpm
    times = set()
    for m, ch, ev in V.packages(b, offs[i], offs[i + 1]):
        if not 2 <= ch <= 8:
            continue
        for j, v in enumerate(ev):
            value, _, nt = v
            if value and nt in (0, 2):
                times.add(round(m * mm + j * mm / max(len(ev), 1), 3))
    return sorted(times), bpm, (durs[i] or 0)


def _songs(paths):
    """Stream (ojn name, ojn bytes, original ogg or None, ojm bytes) per pack."""
    for z in paths:
        with zipfile.ZipFile(z) as f:
            names = {n.lower(): n for n in f.namelist()}
            for low, orig in names.items():
                if not low.endswith(".ojn"):
                    continue
                ojm = f.read(names[low[:-4] + ".ojm"]) if low[:-4] + ".ojm" in names else None
                yield (low, f.read(orig), ojm_ogg(ojm) if ojm is not None else None, ojm)


def _accumulate(M, pcm, rate, ojn, i, cbpm, source):
    env = envelope(pcm)
    onsets = peak_pick(env, rate)
    if not onsets:
        return
    times, _, _ = chart_notes(ojn, i)
    if len(times) < 30:
        return
    abpm = best_bpm(env, rate)
    grid = 15000.0 / max(cbpm, 1.0)
    audio_phase = V.beat_phase(onsets, max(cbpm, 1.0))
    gs = defaultdict(float)
    for t, s in onsets:
        g = round((t - audio_phase) / grid)
        if abs(t - (audio_phase + g * grid)) <= 0.4 * grid:
            gs[g] = max(gs[g], s)
    near_t = sorted(t for t, _ in onsets)
    m = M[source]
    for t in times:
        m["phase_hist"][round(t / grid) % 16] += 1
        g = round((t - audio_phase) / grid)
        j = _bisect(near_t, t)
        r = min(abs(t - near_t[k]) for k in (j - 1, j, j + 1) if 0 <= k < len(near_t)) \
            if near_t else math.inf
        if r <= 0.2 * grid:
            m["hits"]["0.2"] += 1
        if r <= 0.4 * grid:
            m["hits"]["0.4"] += 1
        m["hits"]["total"] += 1
        m["note_strength"].append(gs.get(g, 0.0))
    occupied = {round((t - audio_phase) / grid) for t in times}
    for g in range(int((times[0] - audio_phase) / grid), int((times[-1] - audio_phase) / grid) + 1):
        if g not in occupied:
            m["empty_strength"].append(gs.get(g, 0.0))
    cphase = fit_phase(times, cbpm, [1.0] * 16)
    d = abs(cphase - audio_phase) % grid
    m["phase_errs"].append(min(d, grid - d) / grid)
    if abpm > 0:
        m["bpm_errs"].append(abpm / cbpm)
    e, n = Counter(), Counter()
    for t, s in onsets:
        e[int(t // SEG_MS)] += s
    for t in times:
        n[int(t // SEG_MS)] += 1
    for k in set(e) | set(n):
        m["seg_pairs"].append((e[k], n[k]))
    m["used"] += 1


def _report(name, m):
    tot = sum(m["phase_hist"].values())
    print(f"\n== {name}: usable chart/difficulty pairs {m['used']} ==")
    if not tot:
        return
    print("16-step phase weight (notes per step / uniform expectation):")
    for k in range(16):
        print(f"  {k:2d} {m['phase_hist'][k]:7d}  x{m['phase_hist'][k] / (tot / 16):.3f}")
    print(f"  odd steps share: {sum(m['phase_hist'][k] for k in range(16) if k % 2) / tot:.3f}")
    print("onset alignment (fraction of note times):")
    for k in ("0.2", "0.4"):
        print(f"  within {k} grid step: {m['hits'][k] / max(1, m['hits']['total']):.3f}")
    ns = statistics.mean(m["note_strength"]) if m["note_strength"] else 0.0
    es = statistics.mean(m["empty_strength"]) if m["empty_strength"] else 0.0
    print(f"  onset strength at note grid points {ns:.3f}, empty {es:.3f}, "
          f"ratio {ns / max(es, 1e-6):.3f}")
    print(f"  chart-fitted vs audio-fitted phase: median "
          f"{statistics.median(m['phase_errs']):.3f} grid steps")
    print(f"  audio BPM / chart BPM median {statistics.median(m['bpm_errs']):.3f}, "
          f"within 2%: {sum(1 for x in m['bpm_errs'] if 0.98 <= x <= 1.02) / max(1, len(m['bpm_errs'])):.3f}")
    if len(m["seg_pairs"]) > 2:
        a = np.array([x for x, _ in m["seg_pairs"]])
        b = np.array([y for _, y in m["seg_pairs"]])
        print(f"  8s onset energy vs note count: r = {np.corrcoef(a, b)[0, 1]:.3f}")


def main(paths):
    import analyze_style_profiles as S
    import remix_keysounds as R
    packs = [p for p in paths if os.path.isfile(p)] or S.default_packs()
    corpus = S.style_aware_corpus(packs)
    allowed = {(k[1], k[2]) for k in corpus["kept"]}
    def fresh():
        return dict(phase_hist=Counter(), hits=Counter(), note_strength=[],
                    empty_strength=[], phase_errs=[], bpm_errs=[], seg_pairs=[], used=0)
    M = {"original": fresh(), "remix": fresh()}
    rx = R.Remixer()
    for name, ojn, ogg, ojm in _songs(packs):
        rx.reset_song()
        h = V.header(ojn)
        if not h:
            continue
        orig_pcm, orig_rate = (decode_ogg(ogg) if ogg is not None else (None, 0))
        if orig_pcm is not None and len(orig_pcm) < 44100:
            orig_pcm = None
        for i in range(3):
            if (name, i) not in allowed:
                continue
            cbpm = max(h[0], 1.0)
            if orig_pcm is not None:
                _accumulate(M, orig_pcm, orig_rate, ojn, i, cbpm, "original")
            elif ojm is not None:
                ev = R.ojn_events(ojn, i)
                if ev:
                    dur = (h[2][i] or 180) * 1000.0
                    pcm = rx.pcm(ev, ojm, dur, key=name)
                    if np.abs(pcm).max() > 1e-6:
                        _accumulate(M, pcm, R.RATE, ojn, i, cbpm, "remix")
    print("whole-song Ogg charts: %d   remixed charts: %d   remix stats %s"
          % (M["original"]["used"], M["remix"]["used"], rx.stats))
    for k in ("original", "remix"):
        _report(k, M[k])
    comb = fresh()
    for k in ("original", "remix"):
        for f in ("phase_hist", "hits"):
            comb[f].update(M[k][f])
        for f in ("note_strength", "empty_strength", "phase_errs", "bpm_errs", "seg_pairs"):
            comb[f].extend(M[k][f])
        comb["used"] += M[k]["used"]
    _report("COMBINED (whole 1359-chart corpus)", comb)
    return comb["phase_hist"], sum(comb["phase_hist"].values())


def _bisect(a, x):
    import bisect
    return bisect.bisect_left(a, x)



def keysound_analysis(paths):
    """Note -> keysound over the whole style-aware corpus (streamed by pack)."""
    import analyze_style_profiles as S
    import remix_keysounds as R
    packs = [p for p in paths if os.path.isfile(p)] or S.default_packs()
    corpus = S.style_aware_corpus(packs)
    allowed = {(k[1], k[2]) for k in corpus["kept"]}

    def leading_silence(ogg):
        x = R.decode_sample(ogg)
        if x is None or x.size == 0:
            return None
        pk = float(np.abs(x).max())
        if pk <= 0:
            return None
        return int(np.argmax(np.abs(x) > pk * 0.05)) / R.RATE * 1000.0

    lead, chord, diff_ref, same_ref, runs = [], 0, 0, 0, []
    pairs = 0
    for z in packs:
        with zipfile.ZipFile(z) as f:
            names = {n.lower(): n for n in f.namelist()}
            ojm_cache = {}
            for low in names:
                if not low.endswith(".ojn") or low[:-4] + ".ojm" not in names:
                    continue
                ojm = f.read(names[low[:-4] + ".ojm"])
                sm = {r: d for r, (c, d) in R.m30_samples(ojm).items()
                      if c == 5 and d[:4] == b"OggS"}
                b = f.read(names[low])
                h = V.header(b)
                if not h:
                    continue
                pairs += 1
                bpm, levels, durs, offs = h
                mm = MS_PER_MEASURE_NUM / max(bpm, 1.0)
                for i in range(3):
                    if (low, i) not in allowed:
                        continue
                    ev = defaultdict(list)
                    for m, ch, pkg in V.packages(b, offs[i], offs[i + 1]):
                        if not 2 <= ch <= 8:
                            continue
                        for j, v in enumerate(pkg):
                            if v[0] and v[2] in (0, 2):
                                t = round(m * mm + j * mm / max(len(pkg), 1), 2)
                                ev[t].append((ch - 2, v[0]))
                    run = 0
                    for t in sorted(ev):
                        a = ev[t]
                        if len(a) >= 2:
                            chord += 1
                            run += 1
                            if len({r for _, r in a}) > 1:
                                diff_ref += 1
                            else:
                                same_ref += 1
                        else:
                            if run:
                                runs.append(run)
                            run = 0
                    if run:
                        runs.append(run)
                    for r in list({r for a in ev.values() for _, r in a})[:12]:
                        if r in sm:
                            q = leading_silence(sm[r])
                            if q is not None:
                                lead.append(q)
    print("\n== note -> keysound (the mechanic to approximate) ==")
    print(f"  OJN/OJM pairs {pairs}   kept charts {len(allowed)}   "
          f"chord times {chord}   different keysounds {diff_ref} "
          f"({diff_ref/max(1,chord):.3f}), same {same_ref}")
    rc = Counter(runs)
    print(f"  chord run lengths: 1={rc[1]}  2={rc[2]}  3={rc[3]}  >=4={sum(c for k,c in rc.items() if k>=4)}")
    if lead:
        print(f"  keysound leading silence: median {statistics.median(lead):.2f}ms  "
              f"p90 {np.percentile(lead,90):.2f}ms  <=20ms {sum(1 for x in lead if x<=20)/len(lead):.3f}")
        print("  => a note time IS the instrument's sound onset; tolerance ~20ms")
    return lead

if __name__ == "__main__":
    args = sys.argv[1:] or PACKS
    keysound_analysis(args)
    main(args)
