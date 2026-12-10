#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
Generate the bundled demo song for o2mania-rs.

Outputs (under assets/songs/rustymania/):
  rustymania.ojn   -- a real 300-byte-header OJN chart (Easy/Normal empty, Hard playable)
  rustymania.ojm   -- a real M30 OJM sample package, encryption_flag=16 (nami XOR)

The script also implements a small independent reference parser and prints a
"golden" summary. The numbers it prints are the ones asserted by tests/format.rs,
so the Rust implementation and this Python writer cross-check each other.

Usage:  python3 tools/make_demo.py [--out DIR] [--plain]
        --plain writes encryption_flag=0 (plain Ogg) instead of nami-XOR'ed data.

Requires ffmpeg with libvorbis (only for regenerating the assets).
"""

from __future__ import annotations

import argparse
import json
import os
import struct
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
DEFAULT_OUT = ROOT / "assets" / "songs" / "rustymania"

# ---------------------------------------------------------------------------
# OJN constants (from open2jam OJNParser.java / O2Game OJN.h)
# ---------------------------------------------------------------------------
OJN_HEADER_SIZE = 300
START_TIME_MS = 1500.0
BEATS_PER_MSEC = 4.0 * 60.0 * 1000.0
GENRE_DANCE = 2

# sample banks (W### = codec 5 / ref 0.., M### = codec 0 / ref+1000)
W_KICK, W_SNARE, W_HAT, W_TONE = 0, 1, 2, 3
M_BGM = 0                      # -> id 1000 in the sample bank
OJN_BGM_VALUE = 1             # note value 1 + type 4 -> 0 + 1000
OJN_W_VALUE = {W_KICK: 1, W_SNARE: 2, W_HAT: 3, W_TONE: 4}

LANE_CHANNELS = list(range(2, 9))      # 7 lanes
AUTO_CHANNEL = 9
MEASURES = 8
BASE_BPM = 130.0
FAST_BPM = 160.0

# ---------------------------------------------------------------------------
# audio generation
# ---------------------------------------------------------------------------
def ffmpeg_ogg(path: Path, inputs: list[str], filt: str, q: int = 4) -> None:
    cmd = ["ffmpeg", "-hide_banner", "-loglevel", "error", "-y"]
    for src in inputs:
        cmd += ["-f", "lavfi", "-i", src]
    cmd += ["-filter_complex", filt, "-map", "[a]", "-c:a", "libvorbis",
            "-q:a", str(q), "-ar", "44100", "-ac", "2", str(path)]
    subprocess.run(cmd, check=True)
    if not path.exists() or path.stat().st_size == 0:
        raise RuntimeError(f"ffmpeg produced no audio: {path}")


def build_samples(tmp: Path) -> dict[str, bytes]:
    """Five short Ogg Vorbis files: kick / snare / hat / tone / 12s pad."""
    specs = {
        "kick.ogg": (["sine=frequency=120:duration=0.24"],
                     "[0:a]afade=t=in:st=0:d=0.005,afade=t=out:st=0.02:d=0.22,volume=0.85[a]", "[a]"),
        "snare.ogg": (["anoisesrc=color=white:duration=0.18"],
                      "[0:a]highpass=f=900,afade=t=out:st=0.01:d=0.17,volume=0.45[a]", "[a]"),
        "hat.ogg": (["anoisesrc=color=white:duration=0.09"],
                    "[0:a]highpass=f=6000,afade=t=out:st=0.005:d=0.085,volume=0.32[a]", "[a]"),
        "tone.ogg": (["sine=frequency=523.25:duration=0.55"],
                     "[0:a]afade=t=out:st=0.06:d=0.49,volume=0.55[a]", "[a]"),
        "bgm.ogg": (["sine=frequency=220:duration=12",
                     "sine=frequency=277.18:duration=12",
                     "sine=frequency=329.63:duration=12"],
                    "[0:a][1:a][2:a]amix=inputs=3,"
                    "afade=t=in:st=0:d=0.4,afade=t=out:st=10.5:d=1.5,volume=0.22[a]", "[a]"),
    }
    out: dict[str, bytes] = {}
    for name, (inputs, filt, _map) in specs.items():
        p = tmp / name
        ffmpeg_ogg(p, inputs, filt, q=3 if name == "bgm.ogg" else 4)
        out[name] = p.read_bytes()
        assert out[name][:4] == b"OggS", f"{name} is not an Ogg stream"
    return out


# ---------------------------------------------------------------------------
# M30 OJM writer
# ---------------------------------------------------------------------------
MASK_NAMI = bytes((0x6E, 0x61, 0x6D, 0x69))


def xor4(data: bytes, mask: bytes) -> bytes:
    b = bytearray(data)
    for i in range(0, len(b) - 3, 4):
        b[i] ^= mask[0]
        b[i + 1] ^= mask[1]
        b[i + 2] ^= mask[2]
        b[i + 3] ^= mask[3]
    return bytes(b)


def fixed_str(s: str, n: int) -> bytes:
    raw = s.encode("ascii", errors="replace")[: n - 1]
    return raw + b"\x00" * (n - len(raw))


def build_ojm(samples: dict[str, bytes], encryption_flag: int) -> bytes:
    # (file name, codec_code, ref, ogg bytes)
    entries = [
        ("kick.ogg", 5, W_KICK, samples["kick.ogg"]),
        ("snare.ogg", 5, W_SNARE, samples["snare.ogg"]),
        ("hat.ogg", 5, W_HAT, samples["hat.ogg"]),
        ("tone.ogg", 5, W_TONE, samples["tone.ogg"]),
        ("bgm.ogg", 0, M_BGM, samples["bgm.ogg"]),
    ]
    body = bytearray()
    for name, codec, ref, data in entries:
        payload = data
        if encryption_flag == 16:
            payload = xor4(data, MASK_NAMI)
        body += fixed_str(name, 32)
        body += struct.pack("<i", len(payload))
        body += struct.pack("<hh", codec, 0)          # codec_code, unk_fixed
        body += struct.pack("<i", 0)                  # music_flag
        body += struct.pack("<hh", ref, 0)            # ref, unk_zero
        body += struct.pack("<i", 0)                  # pcm_samples
        body += payload

    header = b"M30\x00" + struct.pack(
        "<6i",
        1,                       # file_format_version
        encryption_flag,         # 0 = plain, 16 = nami
        len(entries),            # sample_count
        28,                      # sample_offset
        len(body),               # payload_size
        0,                       # padding
    )
    assert len(header) == 28
    return header + bytes(body)


# ---------------------------------------------------------------------------
# OJN writer
# ---------------------------------------------------------------------------
def pkg(measure: int, channel: int, events: list[bytes]) -> bytes:
    assert len(events) <= 192
    return struct.pack("<IHH", measure, channel, len(events)) + b"".join(events)


def float_ev(v: float) -> bytes:
    return struct.pack("<f", v)


def note_ev(value: int, vol_pan: int = 0, note_type: int = 0) -> bytes:
    # struct note_event { uint16 value; uint8 vol_pan; uint8 type; }
    return struct.pack("<HBB", value, vol_pan, note_type)


def build_chart_section() -> tuple[bytes, dict]:
    """8 measures, 4 subdivisions each. Includes BPM change, fractional measure and holds."""
    packages: list[bytes] = []
    lane_notes = 0
    total_events = 0

    for m in range(MEASURES):
        # --- autoplay accompaniment (channel 9) -------------------------------
        auto = [(OJN_W_VALUE[W_KICK], 0, 0),
                (OJN_W_VALUE[W_HAT], 0, 0),
                (OJN_W_VALUE[W_SNARE], 0, 0),
                (OJN_W_VALUE[W_HAT], 0, 0)]
        if m == 0:
            auto[0] = (OJN_BGM_VALUE, 0, 4)  # type 4 -> M bank (ref + 1000)
        packages.append(pkg(m, AUTO_CHANNEL, [note_ev(*a) for a in auto]))
        total_events += 4

        # --- playable lanes ----------------------------------------------------
        for lane in range(7):
            evs = [note_ev(0, 0, 0) for _ in range(4)]
            # a steady stream, two lanes per beat, shifted every measure
            for beat in range(4):
                if (m * 2 + beat + lane) % 7 in (0, 1):
                    evs[beat] = note_ev(OJN_W_VALUE[W_TONE], 0, 0)
                    lane_notes += 1
            # long notes (hold start / release) on dedicated lanes
            if m == 3 and lane == 1:
                evs = [note_ev(0, 0, 0) for _ in range(4)]
                evs[0] = note_ev(OJN_W_VALUE[W_TONE], 0, 2)  # hold start
                evs[2] = note_ev(OJN_W_VALUE[W_TONE], 0, 3)  # release
                lane_notes += 1
            if m == 6 and lane == 4:
                evs = [note_ev(0, 0, 0) for _ in range(4)]
                evs[1] = note_ev(OJN_W_VALUE[W_TONE], 0, 2)
                evs[3] = note_ev(OJN_W_VALUE[W_TONE], 0, 3)
                lane_notes += 1
            packages.append(pkg(m, LANE_CHANNELS[lane], evs))
            total_events += 4

        # --- timing events -----------------------------------------------------
        if m == 2:
            packages.append(pkg(m, 1, [float_ev(0), float_ev(0),
                                       float_ev(FAST_BPM), float_ev(0)]))
            total_events += 4
        if m == 4:
            packages.append(pkg(m, 0, [float_ev(0.75), float_ev(0),
                                       float_ev(0), float_ev(0)]))
            total_events += 4
        if m == 5:
            packages.append(pkg(m, 1, [float_ev(BASE_BPM), float_ev(0),
                                       float_ev(0), float_ev(0)]))
            total_events += 4

    info = {"packages": len(packages), "events": total_events, "lane_notes": lane_notes}
    return b"".join(packages), info


def build_ojn(section: bytes, info: dict, duration_s: int, ojm_name: str) -> bytes:
    h = bytearray()
    h += struct.pack("<i", 1000)                       # song id
    h += b"ojn\x00"                                     # signature at offset 4
    h += struct.pack("<f", 2.9)                        # encode version
    h += struct.pack("<i", GENRE_DANCE)                # genre
    h += struct.pack("<f", BASE_BPM)                   # bpm
    h += struct.pack("<4h", 3, 7, 12, 0)              # levels
    h += struct.pack("<3i", 0, 0, info["events"])     # event counts
    h += struct.pack("<3i", 0, 0, info["lane_notes"]) # playable note counts
    h += struct.pack("<3i", 0, 0, MEASURES)           # measure counts
    h += struct.pack("<3i", 0, 0, info["packages"])   # package counts
    h += struct.pack("<h", 29)                        # old encode version
    h += struct.pack("<h", 1000)                      # old song id
    h += b"\x00" * 20                                   # old genre string
    h += struct.pack("<i", 0)                          # thumbnail (bmp) size
    h += struct.pack("<i", 0)                          # old file version
    h += fixed_str("Rusty Mania", 64)                  # title (ASCII keeps the demo portable)
    h += fixed_str("o2mania-rs", 32)                   # artist
    h += fixed_str("Yuanbao", 32)                      # noter
    h += fixed_str(ojm_name, 32)                       # ojm file name
    h += struct.pack("<i", 0)                          # cover size
    h += struct.pack("<3i", 0, 0, duration_s)         # duration per difficulty
    h += struct.pack("<4i", 300, 300, 300,
                     OJN_HEADER_SIZE + len(section))   # note offsets + cover offset
    assert len(h) == OJN_HEADER_SIZE, len(h)
    return bytes(h) + section


# ---------------------------------------------------------------------------
# Independent reference parser (mirrors O2Game's ParseNoteData) for golden data
# ---------------------------------------------------------------------------
def reference_timeline(ojn: bytes) -> dict:
    sig = ojn[4:8]
    assert sig == b"ojn\x00"
    bpm = struct.unpack_from("<f", ojn, 16)[0]
    offsets = struct.unpack_from("<4i", ojn, 284)
    section = ojn[offsets[2]:offsets[3]]

    flat = []
    p = 0
    while p + 8 <= len(section):
        measure, channel, count = struct.unpack_from("<IHH", section, p)
        p += 8
        for i in range(count):
            position = i / count
            if channel in (0, 1):
                v = struct.unpack_from("<f", section, p)[0]
                p += 4
                if v == 0:
                    continue
                flat.append((measure + position, channel, "timing", v))
            else:
                value, vol_pan, ntype = struct.unpack_from("<HBB", section, p)
                p += 4
                if value == 0:
                    continue
                flat.append((measure + position, channel, "note",
                             (value - 1 + (1000 if ntype % 8 > 3 else 0),
                              ntype % 4, vol_pan)))
    flat.sort(key=lambda e: (e[0], e[1]))

    timer = START_TIME_MS
    cur_bpm, fraction, measure_pos, cur_measure = float(bpm), 1.0, 0.0, 0
    holds: dict[int, float] = {}
    notes, autos = [], []
    for key, channel, kind, payload in flat:
        measure = int(key)
        while measure > cur_measure:
            timer += BEATS_PER_MSEC * max(0.0, fraction - measure_pos) / cur_bpm
            cur_measure += 1
            measure_pos, fraction = 0.0, 1.0
        pos = (key - measure) * fraction
        timer += BEATS_PER_MSEC * (pos - measure_pos) / cur_bpm
        measure_pos = pos

        if channel == 0:
            fraction = float(payload)
        elif channel == 1:
            cur_bpm = float(payload)
        elif channel >= 9:
            autos.append(round(timer, 4))
        else:
            lane = channel - 2
            ref, ntype, _vp = payload
            if ntype == 2:
                holds[lane] = timer
            elif ntype == 3:
                if lane in holds:
                    notes.append(round(holds.pop(lane), 4))
            else:
                notes.append(round(timer, 4))

    notes.sort()
    autos.sort()
    return {
        "base_bpm": bpm,
        "notes": len(notes),
        "auto_samples": len(autos),
        "first_note_ms": notes[0] if notes else None,
        "last_note_ms": notes[-1] if notes else None,
        "last_auto_ms": autos[-1] if autos else None,
        "start_ms": START_TIME_MS,
    }


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--out", type=Path, default=DEFAULT_OUT)
    ap.add_argument("--plain", action="store_true", help="write M30 with encryption_flag=0")
    args = ap.parse_args()

    out: Path = args.out
    out.mkdir(parents=True, exist_ok=True)
    tmp = out / ".tmp_audio"
    tmp.mkdir(exist_ok=True)

    samples = build_samples(tmp)
    flag = 0 if args.plain else 16
    ojm = build_ojm(samples, flag)
    section, info = build_chart_section()

    # rough duration, refined by the reference timeline below
    ojn = build_ojn(section, info, 20, "rustymania.ojm")
    golden = reference_timeline(ojn)
    duration_s = int((max(golden["last_note_ms"] or 0,
                          golden["last_auto_ms"] or 0) + 2000) / 1000) + 1
    ojn = build_ojn(section, info, duration_s, "rustymania.ojm")

    (out / "rustymania.ojn").write_bytes(ojn)
    (out / "rustymania.ojm").write_bytes(ojm)

    for p in tmp.glob("*.ogg"):
        p.unlink()
    tmp.rmdir()

    golden.update({
        "ojn_bytes": len(ojn),
        "ojm_bytes": len(ojm),
        "section_bytes": len(section),
        "packages": info["packages"],
        "events": info["events"],
        "lane_notes": info["lane_notes"],
        "duration_s": duration_s,
        "encryption_flag": flag,
    })
    print(json.dumps(golden, indent=2, sort_keys=True))
    print(f"\nWrote {out/'rustymania.ojn'} and {out/'rustymania.ojm'}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
