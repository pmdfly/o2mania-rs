#!/usr/bin/env python3
"""Verify a real DJMAX Online XIP2 pak against the Rust reader's algorithm.

Pure standard library, no Rust toolchain needed. Reads the same key tables as
`src/pak.rs` from `../assets/xip2/`, decrypts the archive directory, walks all
file descriptors, and (with --full) decompresses every entry and checks CRC32.

    python3 tools/verify_real_pak.py /path/to/ai.pak
    python3 tools/verify_real_pak.py /path/to/ai.pak --full
    python3 tools/verify_real_pak.py /path/to/ai.pak --pt /path/to/ai_7k.pt --di /path/to/di.dat
"""
import argparse
import os
import struct
import sys
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
KEYS = os.path.join(HERE, "..", "assets", "xip2")
K1A = open(os.path.join(KEYS, "key1a.bin"), "rb").read()
K1B = open(os.path.join(KEYS, "key1b.bin"), "rb").read()
K1A_ALT = open(os.path.join(KEYS, "key1a_alt.bin"), "rb").read()
K1B_ALT = open(os.path.join(KEYS, "key1b_alt.bin"), "rb").read()
# `open_pak` selects the table pair from secretA; `read_entry` uses ACTIVE.
ACTIVE = [K1A, K1B]
JAP = open(os.path.join(KEYS, "jap_xor.bin"), "rb").read()
CRC_TAB = open(os.path.join(KEYS, "crc32.bin"), "rb").read()
TXT_KEY = open(os.path.join(KEYS, "txt_key.bin"), "rb").read()
FILE_HEADER_LENGTH = 0x11C


def u64(d, i):
    return struct.unpack_from("<Q", d, i * 8)[0]


def rsa_decrypt(data, idx, keys=None):
    """8 encrypted bytes -> 4 plain bytes, key index wraps at 256."""
    ka, kb = ACTIVE if keys is None else keys
    out = bytearray()
    for i in range(len(data) // 8):
        x = struct.unpack_from("<Q", data, i * 8)[0]
        k = (idx + i) % 256
        out += struct.pack("<I", pow(x, u64(kb, k), u64(ka, k)) & 0xFFFFFFFF)
    return bytes(out)


def crc32(data):
    c = 0xFFFFFFFF
    for b in data:
        c = (c >> 8) ^ struct.unpack_from("<I", CRC_TAB, ((c ^ b) & 0xFF) * 4)[0]
    return c ^ 0xFFFFFFFF


def jap_unxor(data, offset):
    return bytes(b ^ JAP[(offset + i) & 255] for i, b in enumerate(data))


def sizes(a1, a2):
    crypt = (((((a2 >> 8) & 0xFF) << 8 | (a1 & 0xFF)) << 8 | (a1 >> 0x18)) << 8
             | ((a1 >> 8) & 0xFF))
    rsa = (((((a1 >> 0x10) & 0xFF) << 8 | (a2 >> 0x18)) << 8 | (a2 & 0xFF)) << 8
           | ((a2 >> 0x10) & 0xFF))
    return crypt, rsa


def lzo1x(src, out_len):
    """LZO1X block decoder with the same state machine as src/pak.rs."""
    out = bytearray(out_len)
    ip = op = 0

    def take():
        nonlocal ip
        if ip >= len(src):
            raise ValueError("LZO1X input truncated")
        b = src[ip]
        ip += 1
        return b

    def lit(n):
        nonlocal ip, op
        if ip + n > len(src) or op + n > len(out):
            raise ValueError("LZO1X literal overrun")
        out[op:op + n] = src[ip:ip + n]
        ip += n
        op += n

    def match(pos, n):
        nonlocal op
        if pos < 0 or pos >= len(out) or op + n > len(out):
            raise ValueError("LZO1X match overrun")
        for k in range(n):
            out[op + k] = out[pos + k]
        op += n

    def ext(add):
        n = 0
        while True:
            b = take()
            if b:
                return n + add + b
            n += 255

    b = take()
    if b > 0x11:
        lit(b - 0x11)
        t = take()
        stage = ("dispatch" if t >= 0x10 else "short", t)
    else:
        stage = ("literal", b)
    while True:
        kind, t = stage
        if kind == "literal":
            if t >= 0x10:
                stage = ("dispatch", t)
                continue
            lit((t if t else ext(15)) + 3)
            t = take()
            stage = ("dispatch" if t >= 0x10 else "short", t)
            continue
        if kind == "short":
            match(op - (1 + (t >> 2) + (take() << 2)), 3)
            stage = ("done", t & 3)
            continue
        if kind == "done":
            if t > 0:
                lit(t)
                stage = ("dispatch", take())
            else:
                stage = ("literal", take())
            continue
        if t >= 0x40:
            match(op - (1 + ((t >> 2) & 7) + (take() << 3)), (t >> 5) + 1)
            stage = ("done", t & 3)
            continue
        if t >= 0x20:
            n = (t & 0x1F) or ext(31)
            raw = struct.unpack_from("<H", src, ip)[0]
            ip += 2
            match(op - 1 - (raw >> 2), n + 2)
            stage = ("done", raw & 3)
            continue
        if t >= 0x10:
            n = (t & 7) or ext(7)
            raw = struct.unpack_from("<H", src, ip)[0]
            ip += 2
            bias = (t & 8) << 11
            rel = bias + (raw >> 2)
            if rel == 0:
                break  # end marker
            match(op - rel - 0x4000, n + 2)
            stage = ("done", raw & 3)
            continue
        match(op - (1 + (t >> 2) + (take() << 2)), 3)
        stage = ("done", t & 3)
    if op != out_len:
        raise ValueError(f"LZO1X size mismatch {op} != {out_len}")
    return bytes(out)


def open_pak(path):
    data = open(path, "rb").read()
    if data[:4] != b"XIP2":
        raise ValueError("not an XIP2 pak")
    off = data[4] | data[6] << 8 | data[8] << 16 | data[11] << 24
    skip = data[9] | data[7] << 8
    ACTIVE[:] = [K1A, K1B]
    secret = data[off:off + 24]
    plain = rsa_decrypt(secret, 0x0C, (K1A, K1B))
    _, file_offset, count, _, _ = struct.unpack("<HIIBB", plain)
    if file_offset > 0x3000 or not 0 < count <= 10000:
        plain = rsa_decrypt(secret, 0x0C, (K1A_ALT, K1B_ALT))
        _, file_offset, count, _, _ = struct.unpack("<HIIBB", plain)
        ACTIVE[:] = [K1A_ALT, K1B_ALT]
    if file_offset > 0x3000 or not 0 < count <= 10000:
        raise ValueError("bad directory / wrong keys")
    entries = []
    cur = file_offset
    for i in range(count):
        if cur == off:
            cur += skip
        d = jap_unxor(data[cur:cur + FILE_HEADER_LENGTH], (count - i) & 255)
        block, usize = struct.unpack_from("<II", d, 0)
        name = d[0xC:0xC + 0x104].split(b"\0")[0].decode("latin1")
        a1, a2 = struct.unpack_from("<II", data, cur + FILE_HEADER_LENGTH)
        crypt, rsa = sizes(a1, a2)
        entries.append(dict(name=name, base=cur, block=block, usize=usize,
                            crc=struct.unpack_from("<I", d, 0x110)[0],
                            ki=d[0x118], crypt=crypt, rsa=rsa))
        cur += FILE_HEADER_LENGTH + block
    return data, entries, cur, skip


def unmask_txt(data):
    out = bytearray(data)
    off = len(out) % 256
    for i in range(len(out) // 4):
        k = (off + i) & 255
        v = (struct.unpack_from("<I", out, i * 4)[0] - struct.unpack_from("<I", TXT_KEY, k * 4)[0]) & 0xFFFFFFFF
        struct.pack_into("<I", out, i * 4, v)
    return bytes(out)


def read_entry(data, e):
    o1 = e["base"] + FILE_HEADER_LENGTH + 8
    comp = rsa_decrypt(data[o1:o1 + 2 * e["rsa"]], e["ki"])
    comp += data[o1 + e["crypt"]:o1 + e["crypt"] + e["block"] - 8 - e["crypt"]]
    out = lzo1x(comp, e["usize"])
    if crc32(out) != e["crc"]:
        # `.ini` / `.crc` descriptors may store the CRC after the text unmask.
        lower = e["name"].lower()
        if any(lower.endswith(x) for x in (".ini", ".crc", ".cvs", ".vgi", ".gsi", ".txt", ".gds")):
            plain = unmask_txt(out)
            if crc32(plain) == e["crc"]:
                return plain
        raise ValueError(f"CRC mismatch: {e['name']}")
    return out


def pt_oggs(path):
    d = open(path, "rb").read()
    if d[:4] != b"PTFF":
        raise ValueError("not a PTFF chart")
    n = struct.unpack_from("<H", d, 0x16)[0]
    return [d[0x18 + 0x42 * i + 2:0x18 + 0x42 * (i + 1)].split(b"\0")[0].decode("latin1")
            for i in range(n)]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("pak")
    ap.add_argument("--full", action="store_true", help="decompress and CRC-check every entry")
    ap.add_argument("--pt", help="PTFF chart whose OGG references must resolve in the pak")
    ap.add_argument("--di", help="di.dat to report the matching song row")
    a = ap.parse_args()

    data, entries, end, skip = open_pak(a.pak)
    size = os.path.getsize(a.pak)
    variant = "alt" if ACTIVE[0] is K1A_ALT else "official"
    print(f"pak: {size} bytes, {len(entries)} entries, directory ends at 0x{end:x}, keys: {variant}")
    # secretA may sit at the very end of the directory stream.
    assert end == size or end + skip == size, "directory does not end at EOF"
    by_tail = {}
    for e in entries:
        by_tail.setdefault(e["name"].replace("\\", "/").lower().rsplit("/", 1)[-1], e)

    checked = 0
    targets = entries if a.full else [
        next(e for e in entries if e["name"].lower().endswith(".ogg")),
        next((e for e in entries if e["name"].lower().endswith(".vce")), entries[0]),
        next((e for e in entries if "eyecatch" in e["name"].lower() and e["name"].lower().endswith(".jpg")), entries[0]),
    ]
    for e in targets:
        out = read_entry(data, e)
        checked += 1
        if not a.full:
            print(f"  {e['name']}: {len(out)} bytes, crc ok, magic {out[:4].hex()}")
    if a.full:
        print(f"  all {checked} entries decompressed and CRC32-verified")

    if a.pt:
        names = pt_oggs(a.pt)
        hit = [n for n in names if n.lower() in by_tail]
        print(f"chart: {os.path.basename(a.pt)} -> {len(names)} OGG refs, {len(hit)} found in pak")
        assert len(hit) == len(names), "missing keysounds"
    if a.di:
        text = open(a.di, "rb").read().decode("utf-8-sig")
        for line in text.splitlines():
            c = line.split(",")
            if len(c) >= 24 and c[13].lower() == "ai":
                print(f"di.dat: {c[1]} / {c[7]} / BPM {c[6]} / {c[12]}s / 7K levels {c[21]}")
                break
    print("OK")


if __name__ == "__main__":
    try:
        main()
    except Exception as e:
        print("FAIL:", e, file=sys.stderr)
        sys.exit(1)
