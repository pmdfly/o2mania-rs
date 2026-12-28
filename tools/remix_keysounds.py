#!/usr/bin/env python3
"""Rebuild a whole-song PCM mix from O2JAM's W-bank keysound triggers.

Most OJM packages have no whole-song Ogg (M30 `codec 0`): the music lives as
short `codec 5` Ogg samples that the OJN event timeline fires, on both the
autoplay channels (>= 9) and the playable lanes (2..=8, on a successful hit).
This module replays `chart::Chart::build`'s timer (fraction / BPM events,
measure positions) to put every sample at its real time, decodes the Oggs with
libsndfile via `soundfile`, and superimposes them with the OJN vol/pan byte.

The 99 OJM packages that DO carry a whole-song Ogg also carry W-bank samples,
so remixing them gives a direct calibration against the original audio
(`calibrate` in analyze_hold_music.py) before the same path is trusted for the
303 packages without one.

    python3 tools/remix_keysounds.py [pack.zip ...]

Needs soundfile (libsndfile) and numpy; no Rust toolchain or audio device.
"""

import io
import math
import os
import struct
import subprocess
import sys
import zipfile
from collections import defaultdict

import numpy as np

try:
    import soundfile as sf
except ImportError:      # libsndfile absent: ffmpeg is always available
    sf = None

import verify_chartgen as V

RATE = 44100
LEAD_IN_MS = 1500.0
BEATS_PER_MSEC = 4.0 * 60.0 * 1000.0
M30_HEADER_SIZE = 28
M30_ENTRY_SIZE = 52


def xor4(data, key):
    a = bytearray(data)
    for i in range(len(a)):
        a[i] ^= key[i & 3]
    return bytes(a)


def m30_samples(raw):
    """{ref: (codec, ogg_or_wav_bytes)} for an M30 OJM."""
    if raw[:4] != b"M30\x00" or len(raw) < M30_HEADER_SIZE:
        return {}
    _, flag, count, soff, _, _ = struct.unpack_from("<6i", raw, 4)
    pos = soff if M30_HEADER_SIZE <= soff < len(raw) else M30_HEADER_SIZE
    out = {}
    for _ in range(max(0, count)):
        if pos + M30_ENTRY_SIZE > len(raw):
            break
        size, codec, _, _, ref, _, _ = struct.unpack_from("<ihhihhi", raw, pos + 32)
        pos += M30_ENTRY_SIZE
        if pos + size > len(raw):
            break
        d = raw[pos:pos + size]
        pos += size
        if flag == 16:
            d = xor4(d, b"nami")
        elif flag == 32:
            d = xor4(d, b"0412")
        rid = (ref + 1000) if codec == 0 else ref
        out[rid] = (codec, d)
    return out


def _rearrange_table():
    src = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
                       "src", "rearrange.rs")
    body = open(src, encoding="utf-8").read().split("REARRANGE_TABLE: [u8; 290] = [", 1)[1].split("]", 1)[0]
    return [int(x, 16) for x in __import__("re").findall(r"0x([0-9A-Fa-f]{2})", body)]


REARRANGE = _rearrange_table()


def _rearrange(buf):
    ln = len(buf)
    block = ln // 17
    if block == 0:
        return bytes(buf)
    key0 = ((ln % 17) << 4) + (ln % 17)
    out = bytearray(buf)
    for i in range(17):
        in_off, idx = block * i, key0 + i
        tbl = REARRANGE[idx] if idx < len(REARRANGE) else 0
        out_off = block * tbl
        if in_off + block <= ln and out_off + block <= ln:
            out[out_off:out_off + block] = buf[in_off:in_off + block]
    return bytes(out)


def _acc_xor(buf, key_byte, counter):
    out = bytearray(buf)
    for i, tmp in enumerate(buf):
        b = tmp
        if ((key_byte << counter) & 0x80) != 0:
            b = (~b) & 0xFF
        out[i] = b
        counter += 1
        if counter > 7:
            counter, key_byte = 0, tmp
    return bytes(out), key_byte, counter


def _wrap_wav(pcm, af, ch, rate, byte_rate, align, bits):
    return (b"RIFF" + struct.pack("<I", len(pcm) + 36) + b"WAVEfmt "
            + struct.pack("<Ihhiihh", 16, af, ch, rate, byte_rate, align, bits)
            + b"data" + struct.pack("<I", len(pcm)) + pcm)


def omc_samples(raw, encrypted=True):
    """{ref: (codec, decodable bytes)} mirroring src/ojm.rs::parse_omc."""
    if raw[:4] not in (b"OMC\x00", b"OJM\x00") or len(raw) < 20:
        return {}
    wav_count, ogg_count, wav_start, ogg_start, file_size = struct.unpack_from("<hhiii", raw, 4)
    limit = min(max(file_size, 20), len(raw))
    out = {}
    pos = wav_start if 20 <= wav_start < len(raw) else 20
    key_byte, counter = 0xFF, 0
    for ref_id in range(max(0, wav_count)):
        if pos + 56 > limit:
            break
        af, ch, rate, byte_rate, align, bits, size = struct.unpack_from(
            "<hhiihh4xi", raw, pos + 32)
        pos += 56
        if size <= 0:
            continue
        if pos + size > limit:
            break
        pcm = raw[pos:pos + size]
        pos += size
        if encrypted:
            pcm = _rearrange(pcm)
            pcm, key_byte, counter = _acc_xor(pcm, key_byte, counter)
        out[ref_id] = (5, _wrap_wav(pcm, af, ch, rate, byte_rate, align, bits))
    opos = ogg_start if 20 <= ogg_start < len(raw) else pos
    for i in range(max(0, ogg_count)):
        if opos + 36 > limit:
            break
        size = struct.unpack_from("<i", raw, opos + 32)[0]
        opos += 36
        if size <= 0:
            continue
        if opos + size > limit:
            break
        out[1000 + i] = (0, raw[opos:opos + size])
        opos += size
    return out


def ojn_events(b, diff):
    """[(time_ms, ref, volume, pan)] replaying chart::Chart::build's timer."""
    h = V.header(b)
    if not h:
        return []
    bpm0, levels, durs, offs = h
    flat = []
    for m, ch, ev in V.packages(b, offs[diff], offs[diff + 1]):
        n = len(ev)
        for j, v in enumerate(ev):
            pos = j / max(n, 1)
            if ch == 0:
                frac = struct.unpack_from("<f", struct.pack("<HBB", *v))[0]
                payload = ("fraction", frac)
            elif ch == 1:
                nb = struct.unpack_from("<f", struct.pack("<HBB", *v))[0]
                payload = ("bpm", nb)
            else:
                value, vol_pan, nt = v
                if value == 0:
                    continue
                payload = ("note", value, vol_pan, nt)
            flat.append((m + pos, m, pos, ch, payload))
    flat.sort(key=lambda x: (x[0], x[3]))
    timer, bpm, fraction = LEAD_IN_MS, max(bpm0, 1.0), 1.0
    measure_pos, current_measure = 0.0, 0
    out = []
    for _, m, pos, ch, payload in flat:
        while m > current_measure:
            remain = max(0.0, fraction - measure_pos)
            timer += BEATS_PER_MSEC * remain / max(bpm, 1.0)
            current_measure += 1
            measure_pos, fraction = 0.0, 1.0
        p = pos * fraction
        timer += BEATS_PER_MSEC * (p - measure_pos) / max(bpm, 1.0)
        measure_pos = p
        if payload[0] == "fraction":
            if payload[1]:
                fraction = min(16.0, max(0.01, payload[1]))
        elif payload[0] == "bpm":
            if payload[1]:
                bpm = max(1.0, payload[1])
        else:
            _, value, vol_pan, nt = payload
            volume = ((vol_pan >> 4) & 15) / 16.0 or 1.0
            pan = (vol_pan & 15) or 8.0
            pan = (pan - 8.0) / 8.0
            ref = max(0, value - 1) + (1000 if nt % 8 > 3 else 0)
            out.append((timer, ref, volume, pan))
    return out


def decode_sample(data):
    """Mono float32 PCM at RATE, or None."""
    if not data:
        return None
    if sf is not None:
        try:
            x, rate = sf.read(io.BytesIO(data), dtype="float32", always_2d=True)
        except Exception:
            return None
    else:
        p = subprocess.run(["ffmpeg", "-v", "error", "-i", "pipe:0", "-f", "f32le",
                            "-ac", "1", "pipe:1"], input=data,
                           stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        x = np.frombuffer(p.stdout, dtype="<f4")
        if x.size == 0:
            return None
        rate = 44100
    x = x.mean(axis=1)
    if rate != RATE:
        # Linear interpolation is enough for an envelope/onset analysis and
        # keeps the whole corpus in one time base.
        n = int(round(len(x) * RATE / rate))
        if n < 16:
            return None
        src = np.arange(len(x), dtype=np.float64) * rate / RATE
        x = np.interp(np.arange(n, dtype=np.float64) * rate / RATE,
                      np.arange(len(x), dtype=np.float64), x).astype(np.float32)
    return x


class Remixer:
    """Decode-once cache per OJM, remix per (OJN, difficulty)."""

    def __init__(self):
        self.cache = {}
        self.decoded = {}
        self.stats = {"decoded": 0, "failed": 0, "missing": 0, "fired": 0}

    def reset_song(self):
        """Drop one song's OJM entries and decoded PCM; keep global stats."""
        self.cache.clear()
        self.decoded.clear()

    def samples(self, raw, key=None):
        k = key if key is not None else (raw[:16], len(raw))
        if k not in self.cache:
            self.cache[k] = (m30_samples(raw) if raw[:4] == b"M30\x00"
                             else omc_samples(raw, raw[:4] == b"OMC\x00"))
        return self.cache[k]

    def pcm(self, events, raw, duration_ms, key=None):
        smp = self.samples(raw, key)
        # The chart's time origin is LEAD_IN_MS; the whole-song Ogg is fired at
        # that same moment, so its PCM t=0 equals the OJN event timeline's
        # t=0 (`m*mm + j*mm/n`). Drop the lead-in to put the remix on the same
        # axis as both the original Ogg and chart_lanes() note times.
        n = int((duration_ms + 4000.0) * RATE / 1000.0)
        out = np.zeros(n, dtype=np.float32)
        cache_key = key if key is not None else (raw[:16], len(raw))
        for t, ref, volume, pan in events:
            self.stats["fired"] += 1
            if ref not in smp:
                self.stats["missing"] += 1
                continue
            dk = (cache_key, ref)
            if dk not in self.decoded:
                d = decode_sample(smp[ref][1])
                self.decoded[dk] = d
                self.stats["decoded" if d is not None else "failed"] += 1
            x = self.decoded[dk]
            if x is None:
                continue
            a = int((t - LEAD_IN_MS) * RATE / 1000.0)
            if a >= n:
                continue
            if a < 0:
                x = x[-a:]
                a = 0
            b = min(n, a + len(x))
            if b > a:
                out[a:b] += x[:b - a] * volume
        return out


def load_packs(paths):
    """(ojn name, ojn bytes, ojm bytes or None, whole-song ogg or None)."""
    import analyze_beat_alignment as B
    out = []
    for z in paths:
        with zipfile.ZipFile(z) as f:
            names = {n.lower(): n for n in f.namelist()}
            for low, orig in names.items():
                if not low.endswith(".ojn"):
                    continue
                ojm = f.read(names[low[:-4] + ".ojm"]) if low[:-4] + ".ojm" in names else None
                out.append((low, f.read(orig), ojm,
                            B.ojm_ogg(ojm) if ojm is not None else None))
    return out


if __name__ == "__main__":
    import analyze_style_profiles as S
    import analyze_beat_alignment as B
    packs = [p for p in sys.argv[1:] if os.path.isfile(p)] or S.default_packs()
    data = load_packs(packs)
    r = Remixer()
    ok = 0
    for name, ojn, ojm, ogg in data:
        if ojm is None or ogg is None:
            continue
        ev = ojn_events(ojn, 2)
        if not ev:
            continue
        h = V.header(ojn)
        dur = (h[2][2] or 180) * 1000.0
        mix = r.pcm(ev, ojm, dur)
        pcm, rate = B.decode_ogg(ogg)
        a = B.envelope(mix)
        b = B.envelope(pcm)
        on_a, on_b = B.peak_pick(a, RATE), B.peak_pick(b, rate)
        # onset-time agreement within one envelope hop (~11.6 ms)
        tb = [x[0] for x in on_b]
        import bisect
        hit = 0
        for t, _ in on_a:
            j = bisect.bisect_left(tb, t)
            c = [tb[k] for k in (j - 1, j) if 0 <= k < len(tb)]
            if c and min(abs(x - t) for x in c) <= 25.0:
                hit += 1
        frac = hit / max(1, len(on_a))
        print("%-18s fired %5d  mix onsets %5d / orig %5d  within25ms %.3f"
              % (name, len(ev), len(on_a), len(on_b), frac))
        ok += 1
        if ok >= 8:
            break
    print("stats", r.stats)
