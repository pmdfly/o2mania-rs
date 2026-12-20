#!/usr/bin/env python3
"""Build small synthetic .vos files for the four container generations.

Layouts come from the community format notes ("Vos File Analysis" by
vilinwei, "VOS vs. MIDI", Fudan BBS VOS022 repost):

original / VOS1(rank)
  0x00 u32 3, u32 0x40
  0x08 "inf\\0"+13 zeros, u32 mid address
  0x1c "mid\\0"+13 zeros, u32 EOF address
  0x30 "EOF\\0"+13 zeros  (rank: some zeros -> CD, "VOS1" marker)
  0x40 four u8-length metadata strings, 7-byte tail, 1022 padding
       then 17 channels: u32 instrument, u32 count, 14 zeros, 13*count
       records; then the trailing SMF.

VOS022 / VOS006
  0x00 u32 2, u32 12, "Vosctemp.trk", u32 midi address, "VOS022"/"VOS006",
       2 ignored bytes
  0x20 five u16-length metadata strings, 19-byte tail, 1024-byte Effect
       part, instrument table, difficulty divider, note blocks, optional
       4-byte blank (VOS022 only), playing information, VOSCTEMP.mid wrapper,
       trailing SMF.
"""
import struct
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FIX = ROOT / "tests" / "fixtures"

# Original-format 13-byte record: u32 tick, u32 length, track, pitch,
# velocity, key byte `(slot << 4) | (channel & 0x0f)`, hold flag.
# On the play channel slot 8..14 = lane 0..6 (confirmed on Contra.vos and
# salamander...super ver.vos); accompaniment channels use slots 0..6, but
# real charts also reuse 8..E there -- hence the channel check in the parser.
def rec13(tick, length, track, pitch, velocity, key, hold=False):
    return struct.pack("<IIBBBBB", tick, length, track, pitch, velocity, key,
                       0x80 if hold else 0)


# VOS022/VOS006 15-byte record: u32 tick, pitch, track, volume, e, const,
# long, u32 sound length, h (FF = playable, 00 = autoplay).
def rec15(tick, length, track, pitch, velocity, playable, hold=False):
    return struct.pack("<IBBBBBBIB", tick, pitch, track, velocity,
                       0 if playable else 1, 1, 1 if hold else 0, length,
                       0xff if playable else 0x00)


def original_channels():
    out = bytearray()
    for ch in range(17):
        instrument = 40 if ch == 0 else 0
        notes = []
        if ch == 0:
            # Accompaniment: slots in the high nibble too, low nibble = ch & 0xf.
            notes = [rec13(0, 3072, 0x90, 48, 80, (8 << 4) | (ch & 0xf)),
                     rec13(1536, 768, 0x90, 50, 70, (3 << 4) | (ch & 0xf))]
        elif ch == 16:
            # Playable: slot 8+lane, low nibble = 16 & 0xf = 0.
            notes = [rec13(0, 768, 0x90, 60, 100, (8 + 0) << 4),
                     rec13(768, 1536, 0x91, 64, 110, (8 + 2) << 4, hold=True),
                     rec13(2304, 768, 0x92, 67, 90, (8 + 6) << 4)]
        out += struct.pack("<II", instrument, len(notes)) + b"\0" * 14
        for n in notes:
            out += n
    return bytes(out)


def smf(tempos):
    """tempos: list of (delta_tick, microseconds_per_quarter)."""
    body = bytearray()
    for dt, us in tempos:
        body += bytes([dt]) + b"\xff\x51\x03" + us.to_bytes(3, "big")
    body += b"\x00\xff\x2f\x00"
    return (b"MThd" + struct.pack(">IHHH", 6, 0, 1, 120)
            + b"MTrk" + struct.pack(">I", len(body)) + bytes(body))


def original(tempos, rank=False, level_byte=4):
    fields = [b"Test Song", b"Composer", b"", b"Charter"]
    meta = bytearray()
    for s in fields:
        meta += bytes([len(s)]) + s
    # u8 music type (3 = Rock), u8 extended type, u32 total time ms, u8 level
    meta += struct.pack("<BBIB", 3, 0, 8000, level_byte)

    chan = original_channels()
    mid = smf(tempos)
    midi_addr = 0x40 + len(meta) + 1022 + len(chan)
    total = midi_addr + len(mid)
    out = bytearray(struct.pack("<II", 3, 0x40))
    out += b"inf\0" + b"\0" * 12 + struct.pack("<I", midi_addr)
    out += b"mid\0" + b"\0" * 12 + struct.pack("<I", total)
    out += b"EOF\0" + b"\0" * 12
    if rank:
        # Rank songs replace some reserved zeros with CD and carry a VOS1
        # marker; the segment names and the two addresses stay untouched.
        out[0x0b] = 0xCD
        out[0x1f] = 0xCD
        out[0x33] = 0xCD
        out[0x34:0x38] = b"VOS1"
        out[0x3c] = 0xCD
    assert len(out) == 0x40, len(out)
    out += meta + b"\0" * 1022 + chan
    assert len(out) == midi_addr, (len(out), midi_addr)
    out += mid
    assert len(out) == total
    return bytes(out)


def creator(tempos, version, level_byte=4):
    assert version in (b"VOS022", b"VOS006")
    fields = [b"Creator Song", b"Composer", b"Sequencer", b"Charter", b"Rock"]
    meta = bytearray()
    for s in fields:
        meta += struct.pack("<H", len(s)) + s
    # u8 song type, u8 volume(0x64), u32 ignored, u32 speed, u8 ignored,
    # u32 MTIME, u32 RTIME(ms)
    meta += struct.pack("<BBIIBII", 3, 0x64, 0, 0x00000600, 0, 4 * 3072, 8000)
    assert len(meta) == sum(2 + len(s) for s in fields) + 19

    # instrument table: u32 count, then 05-byte (04 + u32 instrument) entries
    chan = bytearray(struct.pack("<I", 2))
    chan += b"\x04" + struct.pack("<I", 40)
    chan += b"\x04" + struct.pack("<I", 0)
    # divider: 00 [level] 0A 00 "Mixed Mode" 00 00 00 00
    chan += b"\x00" + bytes([level_byte]) + b"\x0a\x00" + b"Mixed Mode" + b"\0" * 4
    assert len(chan) == 4 + 10 + 18

    # note blocks: u32 count, 00, then 15-byte records with 1-byte dividers
    # between records (the last record has no divider).
    blocks = [
        [rec15(0, 3072, 0x90, 48, 80, False),
         rec15(1536, 768, 0x90, 50, 70, False)],
        [rec15(0, 768, 0x91, 60, 100, True),
         rec15(768, 1536, 0x92, 64, 110, True, hold=True),
         rec15(2304, 768, 0x93, 67, 90, True)],
    ]
    for notes in blocks:
        chan += struct.pack("<I", len(notes)) + b"\x00"
        for i, n in enumerate(notes):
            chan += n
            if i + 1 < len(notes):
                chan += b"\x00"
    if version == b"VOS022":
        chan += b"\0" * 4

    # playing information: u32 count, then (track, u32 tone, key 0..6)
    playing = [(0x91, 0, 0), (0x92, 0, 2), (0x93, 0, 6)]
    chan += struct.pack("<I", len(playing))
    for track, tone, key in playing:
        chan += struct.pack("<BIB", track, tone, key)

    # VOSCTEMP.mid wrapper, then the SMF
    mid = smf(tempos)
    wrapper = (b"\0" * 8 + struct.pack("<I", 12) + b"VOSCTEMP.mid"
               + struct.pack("<I", len(mid)))

    out = bytearray(struct.pack("<II", 2, 12) + b"Vosctemp.trk"
                    + struct.pack("<I", 0) + version + b"\0\0")
    assert len(out) == 0x20
    out += meta + b"\0" * 1024 + chan + wrapper + mid
    return bytes(out)


def main():
    FIX.mkdir(parents=True, exist_ok=True)
    files = {
        "example.vos": original([(0, 500000)]),
        "example_tempo.vos": original([(0, 500000), (120, 1000000)]),
        "example_rank.vos": original([(0, 500000)], rank=True, level_byte=5),
        "example_vos022.vos": creator([(0, 500000)], b"VOS022"),
        "example_vos006.vos": creator([(0, 500000), (120, 1000000)], b"VOS006"),
    }
    for name, data in files.items():
        (FIX / name).write_bytes(data)
        print(name, len(data))
    return 0


if __name__ == "__main__":
    sys.exit(main())
