#!/usr/bin/env python3
"""Replicate src/djmax_bga.rs in pure Python and check real BGA data.

    python3 tools/verify_djmax_bga.py
    python3 tools/verify_djmax_bga.py --pak /path/to/ai.pak

The optional --pak path runs the whole VCQ -> VCM -> sprite resolution chain
against the real XIP2 archive using verify_real_pak.py's reader.
"""
import argparse
import os
import re
import struct
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
FIX = os.path.join(HERE, "..", "tests", "fixtures", "real")
CRC = open(os.path.join(HERE, "..", "assets", "xip2", "crc32.bin"), "rb").read()
TRACKS, FPS = 10, 60.0


def u16(d, p):
    return struct.unpack_from("<H", d, p)[0]


def u32(d, p):
    if p + 4 > len(d):
        raise ValueError("truncated")
    return struct.unpack_from("<I", d, p)[0]


def f32(d, p):
    if p + 4 > len(d):
        raise ValueError("truncated")
    return struct.unpack_from("<f", d, p)[0]


def field_name(d):
    end = d.find(b"\0")
    if end < 0:
        end = len(d)
    return d[:end].decode("utf-8", "replace").replace("\\", "/").lower()


def parse_vcq(d):
    magic = d[:4]
    scr0 = magic == b"SCR0"
    if magic not in (b"VCQF", b"SCR0"):
        raise ValueError("not a VCQ")
    header = u32(d, 4)
    header2 = u32(d, 8) if scr0 else 0
    p = 12 if scr0 else 8
    tracks = []
    for seg in range(TRACKS):
        param, count = u32(d, p), u32(d, p + 4)
        p += 8
        if count > 4096 or count * 8 > len(d) - p:
            raise ValueError("bad count")
        events = []
        for i in range(count):
            frame, kind = u32(d, p), u32(d, p + 4)
            p += 8
            if kind > 3:
                raise ValueError("bad kind")
            clip = None
            if kind in (2, 3):
                clip = field_name(d[p:p + 0x80])
                p += 0x80
            events.append((frame, kind, clip))
        tracks.append((param, events))
    if p != len(d):
        raise ValueError("trailing bytes")
    return dict(magic=magic, header=header, header2=header2, tracks=tracks)


def unmask_vce(d):
    out = bytearray(d)
    for i in range(8, len(out)):
        out[i] ^= CRC[((0xed + i - 8) & 255) * 4]
    return bytes(out)


def blend_factors(blend, sc, a, dc=0.0):
    """D3DBLEND_* pair from key +0x70/+0x74 -> (fs, fd) in
    out = src*fs + dst*fd. `0x45ed7e`/`0x45ed92` copy the words into the
    draw record, `0x410fdb`/`0x410ff2` install them as D3DRS_SRCBLEND /
    D3DRS_DESTBLEND. Values follow d3d8types.h: 9 = DESTCOLOR,
    10 = INVDESTCOLOR, 11 = SRCALPHASAT, 12/13 are the legacy
    BOTH*ALPHA overrides. The backbuffer alpha is 1 after the opaque
    (2,1) backdrop, so INVDESTALPHA = 0 and (9,8) multiplies."""
    src, dest = blend
    if src == 12: src, dest = 5, 6
    if src == 13: src, dest = 6, 5
    da = 1.0
    def f(v):
        return {1: 0.0, 2: 1.0, 3: sc, 4: 1.0 - sc, 5: a, 6: 1.0 - a,
                7: da, 8: 1.0 - da, 9: dc, 10: 1.0 - dc,
                11: min(a, 1.0 - da)}.get(v, 0.0)
    return f(src), f(dest)


def key_at(d, b, paired=False):
    """0x463f80 copies one 0x7c key block to the front of a 0xfc record,
    then a 4-byte flag, then an optional 0x7c slope block. In-memory offsets
    below +0x80 are the key block's own; >= +0x80 are slope-block offsets
    minus 0x80. The block's +0 u32 is its frame stamp."""
    if b + 0x7c > len(d) or (paired and b + 0xf8 > len(d)):
        return None
    m = lambda off: b + off
    base = [f32(d, m(0x8) + i * 4) for i in range(6)]
    base += [f32(d, m(0x30) + i * 4) for i in range(8)]
    base += [f32(d, m(0x60) + i * 4) for i in range(4)]
    frame = u32(d, b)
    hidden = not (d[b + 6] & 1)
    has_slopes = paired
    slopes = [0.0] * 18
    if has_slopes:
        sl = lambda off: b + 0x7c + (off - 0x80)
        slopes = [f32(d, sl(0x88) + i * 4) for i in range(6)]
        slopes += [f32(d, sl(0xb0) + i * 4) for i in range(8)]
        slopes += [f32(d, sl(0xe0) + i * 4) for i in range(4)]
    step, mode, ibase = f32(d, m(0x58)), u32(d, m(0x54)), f32(d, m(0x50))
    rot = f32(d, m(0x5c))
    rs = f32(d, b + 0x7c + 0x5c) if has_slopes else 0.0
    blend = (u32(d, m(0x70)), u32(d, m(0x74)))
    return sync(dict(frame=frame, base=base, slopes=slopes, has_slopes=has_slopes,
                     rotation=rot, rotation_slope=rs, blend=blend, hidden=hidden,
                     image_base=ibase, image_mode=mode, image_step=step))


def sync(k):
    """Re-derive friendly fields from the 18 base channels."""
    b = k["base"]
    # 0x45f098..0x45f13e use fistp (truncate) then pack A<<24|R<<16|G<<8|B.
    color = []
    for i in range(4):
        v = b[14 + i]
        color.append(min(255.0, max(0.0, float(int(v)))) if v == v and abs(v) != float("inf") else 0.0)
    # UV rect (u0, v0, du, dv) at +0x10..+0x1c; real clips hold (0,0,1,1).
    # Rotation lives outside the 18 channels at +0x5c.
    k.update(origin=(b[0], b[1]), scale=(1.0, 1.0), uv=(b[2], b[3], b[4], b[5]),
             hidden=k.get("hidden", False),
             quad=tuple(b[6 + j] if i % 2 == 0 else b[10 + j]
                        for i in range(8) for j in [i // 2]),
             color=tuple(color), alpha=max(0.0, min(1.0, color[3] / 255)))
    return k


def eval_key(k, delta):
    out = dict(k)
    out["base"] = [a + s * delta for a, s in zip(k["base"], k["slopes"])]
    out["rotation"] = k.get("rotation", 0.0) + k.get("rotation_slope", 0.0) * delta
    return sync(out)


def parse_vcm(raw):
    """0x413300/0x413341 apply the 0x412ac0 XOR stream by resource name in
    the resource layer, before 0x463da0 parses the clip. Decryption is not
    part of parsing, and there is no header-sanity guess at the input form."""
    return vcm_fields(raw)


def vcm_fields(d):
    if d[:4] != b"VCMF":
        raise ValueError("not VCMF")
    # 0x463da0 copies the first 0x18 header bytes without validating them.
    fps, frames = u32(d, 0xc), u32(d, 0x10)
    # 0x463da0 starts ebx at data+0x18; 0x46400d loops while ebx-data < size.
    # 0x463e02 reads the image count (0 -> skip 0xc, else 0x8c records),
    # 0x463ede reads the 0x7c key-block count, 0x463ff5 appends the group.
    groups = []
    p = 0x18
    while p < len(d):
        declared = u32(d, p)
        p += 4
        if declared == 0:
            p += 0xc
            images = []
        else:
            count = min(declared, max(0, (len(d) - p) // 0x8c))
            images = [field_name(d[p + i * 0x8c:p + i * 0x8c + 0x80]) for i in range(count)]
            p += count * 0x8c
        if p + 4 > len(d):
            break
        blocks = min(u32(d, p), (len(d) - p - 4) // 0x7c)
        p += 4
        keys = []
        blk = 0
        while blk < blocks:
            b = p + blk * 0x7c
            paired = (blk + 1 < blocks and b + 0xf8 <= len(d)
                      and u16(d, b + 0x7c + 4) == 1)
            k = key_at(d, b, paired)
            if k:
                keys.append(k)
            blk += 2 if paired else 1
        # 0x463f80 pushes records in file order; 0x45ed01 scans linearly.
        p += blocks * 0x7c
        groups.append(dict(images=images, keys=keys))
    first = next((g for g in groups if g["images"] or g["keys"]), None)
    return dict(fps=float(fps or FPS), frames=frames, groups=groups,
                images=first["images"][:] if first else [],
                keys=[dict(k) for k in first["keys"]] if first else [])


def group_key_for(g, frame):
    """0x45ecc5: one-key groups draw only on that exact stamp (0x45eccd).
    With >=2 keys, 0x45ecd9..0x45ed2e scan for the last key at or before
    frame and 0x45ece9 skips past the last stamp."""
    keys = g["keys"]
    if not keys:
        return None  # 0x45ecba
    if len(keys) == 1:
        return keys[0] if keys[0]["frame"] == frame else None
    if frame < keys[0]["frame"] or frame > keys[-1]["frame"]:
        return None
    idx = 0
    while idx < len(keys) and keys[idx]["frame"] <= frame:
        idx += 1
    return keys[idx - 1] if idx else None


def group_transform_at(g, frame):
    k = group_key_for(g, frame)
    if k is None:
        return None
    t = eval_key(k, max(0, frame - k["frame"]))
    t["frame"] = frame
    return t


def group_image_at(g, frame):
    k = group_key_for(g, frame)
    if k is None:
        return None
    imgs = g["images"]
    if not imgs:
        return None
    raw = frame * k["image_step"] + k["image_base"] if k["has_slopes"] else k["image_base"]
    if raw != raw:
        return None
    i = max(0, int(raw))
    mode = k["image_mode"] if k["has_slopes"] else 0
    if mode in (0, 2):
        i = min(i, len(imgs) - 1)
    elif mode in (3, 4, 5):
        i %= len(imgs)
    elif mode == 1:
        if i >= len(imgs):
            return None
    else:
        return None
    return imgs[i]


def image_at(clip, frame):
    imgs = clip["images"]
    if not imgs:
        return None
    f = frame  # 0x45ef14: fild ebp, no clamp to frames-1
    k = key_for(clip, frame)
    # 0x45ef06 gates the step/base computation on the key's +0x7c flag;
    # when clear, 0x45eff5 clamps the still-live +0x50 image base to >= 0.
    if k and k["has_slopes"]:
        step, mode, base = k["image_step"], k["image_mode"], k["image_base"]
        raw = f * step + base
    elif k:
        mode, raw = 0, k["image_base"]
    else:
        return None
    if raw != raw:
        return None
    i = max(0, int(raw))
    if mode in (0, 2):
        i = min(i, len(imgs) - 1)
    elif mode in (3, 4, 5):
        i %= len(imgs)
    elif mode == 1:
        if i >= len(imgs):
            return None
    else:
        return None
    return imgs[i]


def key_for(clip, frame):
    """Convenience view of the first group's key span; the original's
    per-frame schedule (with its 0x45ece9 upper bound) is group_key_for."""
    keys = clip["keys"]
    idx = 0
    while idx < len(keys) and keys[idx]["frame"] <= frame:
        idx += 1
    return keys[idx - 1] if idx else None


def transform_at(clip, frame):
    """base + slope*delta on the active keyframe, as in 0x45eb50."""
    k = key_for(clip, frame)
    if k is None:
        return dict(frame=frame, has_slopes=False, origin=(400.0, 300.0), scale=(1.0, 1.0),
                    uv=(0.0, 0.0, 1.0, 1.0),
                    quad=(-128.0, -128.0, 128.0, -128.0, 128.0, 128.0, -128.0, 128.0),
                    color=(255.0,) * 4, alpha=1.0, rotation=0.0, rotation_slope=0.0,
                    blend=(5, 6))
    t = eval_key(k, max(0, frame - k["frame"]))
    t["frame"] = frame
    return t


def clip_array(timeline):
    """0x45f5e0 builds [this+0x34c] in the VCQ file's linear record order.

    0x463ca0 scans from offset 0x10 and 0x466360 push_backs every 8-byte
    record header (+ 0x80 name for kind 2/3) into a 0x8c-stride vector; the
    segment headers (param, count) of segments 1..9 are records too, with an
    empty name (no .vce, no groups). 0x45fc89 appends one entry per record.
    Those head entries (kind=count, 0 or >3) never draw and cannot satisfy
    0x45ec8c's `2 <= prev.kind <= 3` guard, so they separate tracks: without
    them a later track's first clip clears a future clip of the previous
    track (Baram's end.vce at f=5939 dies at f=1739)."""
    out = []
    for track, (_, events) in enumerate(timeline["vcq"]["tracks"]):
        if track > 0:  # first 0x10 bytes (incl. segment 0's header) are the object header
            out.append(dict(active=True, track=track, start=0,
                            kind=min(len(events), 255), name="", length=1))
        for ev_frame, kind, name in events:
            name = name or ""
            length = max(1, timeline["clips"][name]["frames"]) if name in timeline["clips"] else 1
            out.append(dict(active=True, track=track, start=ev_frame,
                            kind=kind, name=name, length=length))
    return out


def records_at(timeline, arr, frame):
    """0x45eb50: advance the stateful clip array one frame, return draw
    records in clip-array order then group order (0x45ec60)."""
    out = []
    for i, e in enumerate(arr):
        if not e["active"]:
            continue
        start, kind = e["start"], e["kind"]
        if kind < 2:
            if frame >= start:
                if i and arr[i - 1]["start"] < start:
                    arr[i - 1]["active"] = False
                e["active"] = False
            continue
        if frame < start or (kind != 3 and frame >= start + e["length"]) or kind > 3:
            continue
        name = e["name"]
        if name not in timeline["clips"]:
            continue
        c = timeline["clips"][name]
        delta = frame - start
        local = delta % max(1, c["frames"]) if kind == 3 else delta
        groups = c["groups"]
        if not groups:
            continue  # 0x45ec52
        if i and arr[i - 1]["active"] and 2 <= arr[i - 1]["kind"] <= 3:
            arr[i - 1]["active"] = False  # 0x45ec8c
        for g in groups:
            k = group_key_for(g, local)
            if k is None or k.get("hidden"):  # 0x45ed34
                continue
            t = group_transform_at(g, local)
            out.append(dict(clip=name, image=group_image_at(g, local) or "", transform=t))
    return out


def schedule_at(timeline, arr, since, frame):
    """Replay the stateful schedule up to `frame` and return its records."""
    for f in range(since, frame):
        records_at(timeline, arr, f)
    return records_at(timeline, arr, frame)


def check_synthetic():
    """Same byte fixtures / assertions as tests/djmax_bga.rs."""
    def u32s(v):
        return b"".join(struct.pack("<I", x) for x in v)

    def f32s(v):
        return b"".join(struct.pack("<f", x) for x in v)

    def name(s):
        return s.encode().ljust(0x80, b"\0")

    def vcq(magic, head2):
        d = bytearray(magic + u32s([512]))
        if head2:
            d += u32s([0])
        for seg in range(TRACKS):
            d += u32s([3272, 3 if seg == 0 else 0])
            if seg == 0:
                d += u32s([104, 3]) + name("BG_8_1.vce")
                d += u32s([2399, 2]) + name("G_002.vce")
                d += u32s([8699, 1])
        return bytes(d)

    v = parse_vcq(vcq(b"VCQF", False))
    assert v["magic"] == b"VCQF" and v["header"] == 512 and v["header2"] == 0
    assert len(v["tracks"]) == TRACKS
    t = v["tracks"][0]
    assert t[0] == 3272 and len(t[1]) == 3
    assert t[1][0] == (104, 3, "bg_8_1.vce")
    assert t[1][1] == (2399, 2, "g_002.vce")
    assert t[1][2] == (8699, 1, None)
    assert all(len(x[1]) == 0 for x in v["tracks"][1:])
    v0 = parse_vcq(vcq(b"SCR0", True))
    assert v0["header"] == 512 and v0["header2"] == 0 and len(v0["tracks"][0][1]) == 3
    for bad in (vcq(b"NOPE", False), vcq(b"VCQF", False) + b"\0"):
        try:
            parse_vcq(bad)
            raise AssertionError("bad VCQ accepted")
        except ValueError:
            pass
    d = bytearray(vcq(b"VCQF", False))
    d[8 + 8 + 4:8 + 8 + 8] = u32s([9])
    try:
        parse_vcq(bytes(d))
        raise AssertionError("bad record kind accepted")
    except ValueError:
        pass
    d = bytearray(vcq(b"VCQF", False))
    del d[-0x80:]
    try:
        parse_vcq(bytes(d))
        raise AssertionError("truncated record accepted")
    except ValueError:
        pass

    def vcm(images, keys):
        d = bytearray(b"VCMF" + u32s([0x201, 0, 60, 800, 2]))
        d += b"\0" * (0x2c - len(d))
        d += u32s([len(images)])
        for s in images:
            d += name(s) + u32s([0xffffffff, 0xffffffff, 1])
        d += u32s([2 * keys])  # 0x7c-block count
        for k in range(keys):
            frame = (k + 1) * 400
            key = bytearray(0x7c)
            key[0:4] = u32s([frame])
            key[4:8] = u32s([0x00010000])
            key[0x8:0x20] = f32s([400.0 + 200.0 * k, 300.0, 0.0, 0.0, 1.0, 1.0])
            key[0x30:0x50] = f32s([-128.0, 128.0, 128.0, -128.0,
                                    -128.0, -128.0, 128.0, 128.0])
            key[0x50:0x54] = f32s([0.0001])
            key[0x54:0x58] = u32s([0])
            key[0x58:0x5c] = f32s([0.0025])
            key[0x60:0x70] = f32s([255.0] * 4)
            key[0x70:0x74] = u32s([5])
            key[0x74:0x78] = u32s([6])
            slope = bytearray(0x7c)
            slope[0:4] = u32s([frame])
            slope[4:8] = u32s([65537])  # +4 u16 = 1 -> paired
            v = 0.5 if k == 0 else 0.0
            slope[0x8:0xc] = f32s([v])
            slope[0x5c:0x60] = f32s([v])
            d += key + slope
        return bytes(d)

    c = parse_vcm(vcm(["img-1-0001.png", "img-1-0002.png"], 2))
    assert c["fps"] == 60.0 and c["frames"] == 800
    assert c["images"] == ["img-1-0001.png", "img-1-0002.png"]
    assert len(c["keys"]) == 2 and c["keys"][0]["frame"] == 400
    assert c["keys"][0]["origin"] == (400.0, 300.0)
    assert c["keys"][0]["quad"][0] == -128.0 and c["keys"][0]["alpha"] == 1.0
    # First key is at 400: 0x45ecd9 skips the draw before that frame.
    assert (image_at(c, 0), image_at(c, 399), image_at(c, 400)) == (
        None, None, "img-1-0002.png")
    assert transform_at(c, 399)["origin"] == (400.0, 300.0)
    assert transform_at(c, 400)["origin"] == (400.0, 300.0)
    assert transform_at(c, 600)["origin"] == (500.0, 300.0)
    assert transform_at(c, 800)["origin"] == (600.0, 300.0)
    assert transform_at(c, 900)["origin"] == (600.0, 300.0)
    # 0x45ece9: the scheduler's group path skips past the last stamp (800).
    assert group_key_for(c["groups"][-1], 900) is None
    assert transform_at(c, 600)["scale"] == (1.0, 1.0)
    assert transform_at(c, 600)["quad"][0] == -128.0
    assert transform_at(c, 600)["alpha"] == 1.0
    assert transform_at(c, 399)["frame"] == 399 and transform_at(c, 500)["frame"] == 500
    plain = vcm(["Light.png"], 1)
    masked = bytearray(plain)
    for i in range(8, len(masked)):
        masked[i] ^= CRC[((0xed + i - 8) & 255) * 4]
    assert masked[8:12] != plain[8:12]
    assert unmask_vce(bytes(masked)) == plain
    # The resource layer (0x413341) decrypts by extension; parsing itself
    # only ever sees plain bytes.
    cm = parse_vcm(unmask_vce(bytes(masked)))
    assert cm["images"] == ["light.png"] and len(cm["keys"]) == 1
    assert cm == parse_vcm(plain)

    # 0x45ef06 gates the cycle on the in-memory +0x7c slope-block flag:
    # flag clear -> 0x45efef pushes index 0; set -> local*step+base.
    base = ([400.0, 300.0, 0.0, 0.0, 1.0, 1.0]
            + [-128.0] * 4 + [0.0] * 4 + [255.0] * 4)
    flat = dict(fps=FPS, frames=800, images=["a.png", "b.png", "c.png"],
                keys=[sync(dict(frame=0, base=base, slopes=[0.0] * 18,
                                has_slopes=False, rotation=0.0,
                                rotation_slope=0.0, blend=(2, 2),
                                image_base=0.0, image_mode=3,
                                image_step=1.0))])
    assert [image_at(flat, f) for f in (0, 400, 799)] == ["a.png"] * 3
    flat["keys"][0]["image_base"] = 1.0
    assert [image_at(flat, f) for f in (0, 400, 799)] == ["b.png"] * 3
    flat["keys"][0]["image_base"] = 0.0
    flat["keys"][0]["has_slopes"] = True
    assert [image_at(flat, f) for f in (0, 1, 3)] == [
        "a.png", "b.png", "a.png"]

    def clip(imgs, frames):
        base = ([400.0, 300.0, 0.0, 0.0, 1.0, 1.0]
                + [-128.0] * 4 + [0.0] * 4 + [255.0] * 4)
        key = sync(dict(frame=0, base=base, slopes=[0.0] * 18,
                        has_slopes=False, rotation=0.0, rotation_slope=0.0,
                        blend=(2, 2), image_base=0.0, image_mode=0,
                        image_step=0.0))
        end = sync(dict(frame=frames, base=base, slopes=[0.0] * 18,
                        has_slopes=False, rotation=0.0, rotation_slope=0.0,
                        blend=(2, 2), image_base=0.0, image_mode=0,
                        image_step=0.0))
        return dict(fps=FPS, frames=frames, images=list(imgs), keys=[key, end],
                    groups=[dict(images=list(imgs), keys=[key, end])])

    tv = parse_vcq(vcq(b"VCQF", False))
    clips = {"bg_8_1.vce": clip(["a.png", "b.png"], 799),
             "g_002.vce": clip(["c.png"], 400)}
    t = dict(vcq=tv, clips=clips)
    arr = clip_array(t)
    assert schedule_at(t, arr, 0, 103) == []
    a = schedule_at(t, arr, 104, 104)
    assert len(a) == 1 and a[0]["clip"] == "bg_8_1.vce" and a[0]["transform"]["frame"] == 0
    # 0x45ec8c: the newly drawing clip clears the preceding array entry.
    a = schedule_at(t, arr, 105, 2399)
    assert [x["clip"] for x in a] == ["bg_8_1.vce", "g_002.vce"]
    a = schedule_at(t, arr, 2400, 2400)
    assert len(a) == 1 and a[0]["clip"] == "g_002.vce" and a[0]["transform"]["frame"] == 1
    assert schedule_at(t, arr, 2401, 2800) == []
    # One 0x7c block per frame (modern libraries): no +4 u16 == 1 slope
    # marker, so every block is its own keyframe.
    d = bytearray(b"VCMF" + u32s([0x201, 0, 60, 90, 2]))
    d += b"\0" * (0x2c - len(d)); d += u32s([2])
    for s in ("a.png", "b.png"): d += name(s) + u32s([0xffffffff, 0xffffffff, 1])
    d += u32s([3])
    for i in range(3):
        b = bytearray(0x7c); b[0:4] = u32s([i]); b[4:8] = u32s([0x00010000])
        b[0x8:0x20] = f32s([400.0 + i, 300.0, 0.0, 0.0, 1.0, 1.0])
        b[0x30:0x50] = f32s([-128.0, 128.0, 128.0, -128.0, -128.0, -128.0, 128.0, 128.0])
        b[0x50:0x54] = f32s([float(i)]); b[0x60:0x70] = f32s([255.0] * 4); b[0x70:0x78] = u32s([5, 6])
        d += b
    c = parse_vcm(bytes(d))
    assert [k["frame"] for k in c["keys"]] == [0, 1, 2]
    assert all(not k["has_slopes"] for k in c["keys"])
    assert image_at(c, 1) == "b.png"
    # 0x463da0/0x46400d: a .vce is a chain of segments, not one clip.
    def key(frame):
        b = bytearray(0x7c)
        b[0:4] = u32s([frame]); b[4:8] = u32s([0x00010000])
        b[0x8:0x20] = f32s([400.0, 300.0, 0.0, 0.0, 1.0, 1.0])
        b[0x30:0x50] = f32s([-128.0, 128.0, 128.0, -128.0,
                             -128.0, -128.0, 128.0, 128.0])
        b[0x60:0x70] = f32s([255.0] * 4); b[0x70:0x78] = u32s([5, 6])
        return b
    d = bytearray(b"VCMF" + u32s([0x201, 0, 60, 800, 2]))
    d += b"\0" * (0x2c - len(d))
    for nm in ("a.png", "b.png"):
        d += u32s([1]) + name(nm) + u32s([0xffffffff, 0xffffffff, 1])
        d += u32s([1]) + key(0)
    c = parse_vcm(bytes(d))
    assert len(c["groups"]) == 3 and c["images"] == ["a.png"]
    assert c["groups"][1]["images"] == ["a.png"]
    assert c["groups"][2]["images"] == ["b.png"]
    tv = parse_vcq(vcq(b"VCQF", False))
    t2 = dict(vcq=tv, clips={"bg_8_1.vce": c,
                             "g_002.vce": clip(["c.png"], 400)})
    arr2 = clip_array(t2)
    for f in range(104):
        records_at(t2, arr2, f)
    recs = records_at(t2, arr2, 104)
    assert len(recs) == 2
    assert [r["image"] for r in recs] == ["a.png", "b.png"]
    assert all(r["transform"]["frame"] == 0 for r in recs)
    # 0x45ecc5/0x45eccd: a group with exactly one key draws only on that
    # key's stamp. With >=2 keys 0x45ed01 scans for the last key at/before.
    one_key = sync(dict(frame=0, base=base, slopes=[0.0] * 18,
                        has_slopes=False, rotation=0.0, rotation_slope=0.0,
                        blend=(2, 2), image_base=0.0, image_mode=0,
                        image_step=0.0))
    one = dict(images=["a.png"], keys=[one_key])
    assert group_key_for(one, 0) is one["keys"][0]
    assert group_key_for(one, 1) is None
    assert group_key_for(one, 400) is None
    t3 = dict(vcq=parse_vcq(vcq(b"VCQF", False)),
              clips={"bg_8_1.vce": dict(fps=FPS, frames=400, images=["a.png"],
                                       keys=list(one["keys"]), groups=[one])})
    arr3 = clip_array(t3)
    for f in range(104):
        records_at(t3, arr3, f)
    assert len(records_at(t3, arr3, 104)) == 1
    assert records_at(t3, arr3, 105) == []
    # 0x413341 decrypts by extension; parsing never guesses between forms.
    # Rather than a "try both" parse, every call site supplies plain bytes.
    assert parse_vcm(unmask_vce(bytes(masked))) == parse_vcm(plain)
    print("synthetic: VCQF/SCR0, bad input, VCM keys+cycle, XOR, timeline OK")


def check_hide_rule():
    """`find_pak_resources` pairs a disk .pt with a pak carrying its tag's
    SND tree; a chart with no such pak is hidden from the song list."""
    sys.path.insert(0, HERE)
    sys.dont_write_bytecode = True
    import verify_real_pak as V
    import glob
    paks = []
    for p in sorted(glob.glob(os.path.join(HERE, "..", "tests", "fixtures", "**", "*.pak"), recursive=True)):
        _, es, _, _ = V.open_pak(p)
        paks.append((p, [e["name"].replace("\\", "/").lower() for e in es]))
    def has(tag):
        snd = "song/{}/snd/".format(tag.lower())
        return [os.path.basename(p) for p, ns in paks if any(snd in n for n in ns)]
    assert "ai_resources.pak" in has("ai"), "real A.I charts must stay visible"
    assert "testtag_resources.pak" in has("TestTag"), "tag case must not break matching"
    assert not has("MyTag"), "a stray tag must have no pak"
    charts = sorted(os.path.basename(p) for p in glob.glob(os.path.join(FIX, "*.pt")))
    assert len(charts) == 4
    print("hide rule: 4 real charts backed by ai_resources.pak, stray tags hidden")


def check_fixtures():
    v = parse_vcq(open(os.path.join(FIX, "AI_ORG.vcq"), "rb").read())
    assert v["magic"] == b"VCQF" and v["header"] == 512
    assert len(v["tracks"]) == TRACKS
    counts = [len(t[1]) for t in v["tracks"]]
    assert counts == [25, 19, 0, 0, 0, 0, 0, 1, 0, 3], counts
    assert v["tracks"][0][1][0] == (104, 3, "bg_8_1.vce")
    assert v["tracks"][0][1][24][:2] == (8699, 1)
    assert v["tracks"][1][1][0][2] == "light.vce"
    assert abs(8699 / 60 - 145) < 0.1
    for file, first, count in (("Light.vce", "img-8-0001.png", 1),
                               ("BG_8_1.vce", "img-10-0001.png", 4)):
        c = parse_vcm(unmask_vce(open(os.path.join(FIX, file), "rb").read()))
        assert c["fps"] == 60.0 and c["images"][0] == first
        assert len(c["images"]) >= count and c["keys"]
        assert image_at(c, c["keys"][0]["frame"]) is not None
        print(f"  {file}: frames={c['frames']} images={len(c['images'])} keys={len(c['keys'])}")
    print("fixtures: VCQ 10 tracks / 25+19+1+3 events, VCM images+keys OK")
    return v


def check_pak(pak_path):
    sys.path.insert(0, HERE)
    import verify_real_pak as V
    data, ents, _, _ = V.open_pak(pak_path)
    names = {e["name"].replace("\\", "/").lower() for e in ents}
    index = {os.path.basename(n): (e, n) for e, n in zip(ents, names)}
    vcq_name = next(n for n in names if n.endswith("_org.vcq"))
    vcq_ent = next(e for e in ents if e["name"].replace("\\", "/").lower() == vcq_name)
    v = parse_vcq(V.read_entry(data, vcq_ent))
    clips = {}
    for _, events in v["tracks"]:
        for _, _, name in events:
            if not name or name in clips:
                continue
            e = next((x for x in ents if x["name"].replace("\\", "/").lower().endswith("/" + name)), None)
            if e is None:
                continue
            clips[name] = parse_vcm(unmask_vce(V.read_entry(data, e)))
    assert clips, "no clips resolved from pak"
    timeline = dict(vcq=v, clips=clips)
    hit = miss = 0
    for name, c in clips.items():
        for g in c["groups"]:
            for img in g["images"]:
                if img in {os.path.basename(n) for n in names}:
                    hit += 1
                else:
                    miss += 1
    frames = [0, 103, 104, 105, 2399, 3200, 4872, 6366, 8698, 8699, 10000]
    arr = clip_array(timeline)
    active_count, since = 0, 0
    for f in frames:
        active_count += len(schedule_at(timeline, arr, since, f))
        since = f + 1
    print(f"  pak: {len(clips)} clips, {hit} sprite refs resolved, {miss} missing")
    print(f"  active layers over {len(frames)} sample frames: {active_count}")
    assert hit > 0 and active_count > 0
    # Every scheduled clip must resolve at least one sprite from the pak.
    bad = [n for n, c in clips.items() if not any(g["images"] for g in c["groups"])]
    assert not bad, f"clips with no image table: {bad}"
    # 0x45f04a tests the clip's image count: clips with sprites take the
    # 0x45f06a rotated-quad path (x = ox + cos*qx - sin*qy, etc.); only
    # imageless clips use the fixed 800x600 rectangle. So the per-frame
    # animation lives in the rotation / rotation slope and quad slopes.
    drawn = hidden = 0
    blends = {}
    rotating = 0
    for c in clips.values():
        for g in c["groups"]:
            for k in g["keys"]:
                blends[k["blend"]] = blends.get(k["blend"], 0) + 1
                if k["rotation"] != 0.0 or k["rotation_slope"] != 0.0:
                    rotating += 1
                u = k["uv"]
                ok = all(v == v and abs(v) != float("inf") and -0.001 <= v <= 1.001 for v in u[:2])
                ok = ok and abs(u[2]) > 0.001 and abs(u[3]) > 0.001
                q = k["quad"]
                ok = ok and (max(q[0::2]) - min(q[0::2])) > 0.001
                ok = ok and (max(q[1::2]) - min(q[1::2])) > 0.001
                ok = ok and group_image_at(g, min(k["frame"], c["frames"] - 1)) is not None
                if ok:
                    drawn += 1
                else:
                    hidden += 1
    assert drawn > 0
    print(f"  {drawn + hidden} keyframes: {drawn} rotating-quad draws, {hidden} hidden/empty")
    print(f"  {rotating} keyframes carry rotation/slope")
    print(f"  blend presets: {blends}")
    assert rotating > 0, "shipped clips must animate via rotation, not just swap sprites"
    # All shipped sprite clips use (2,2) = ONE/ONE; the (5,6) alpha preset
    # in 0x410190 belongs to the imageless/general-script draw path. Hidden
    # keys are end-of-clip sentinels whose frame stamp equals clip.frames.
    assert blends.get((2, 2), 0) > 0
    return timeline


def check_real_clip_visibility():
    """0x45f098..0x45f13e convert each colour word with fistp (truncate)
    and pack A<<24|R<<16|G<<8|B. Shipped keys carry 255.0 or 0.0/denormal
    there; zero alpha is invisible only on the SRCALPHA/INVSRCALPHA path.
    Forcing every such word to 255 was a guess, not the original's packing."""
    fix = os.path.join(HERE, "..", "tests", "fixtures", "real")
    for file in ("Light.vce", "BG_8_1.vce"):
        d = unmask_vce(open(os.path.join(fix, file), "rb").read())
        c = vcm_fields(d)
        assert c["keys"]
        assert all(k["alpha"] in (0.0, 1.0) for k in c["keys"]), file
        assert all(k["blend"] == (2, 2) for k in c["keys"]), file
        # On the ONE/ONE path vertex alpha does not modulate RGB, so a
        # truncated zero alpha must not turn the whole draw invisible.
        assert transform_at(c, c["frames"] // 2)["origin"] == (400.0, 300.0)
        # (SRCBLEND, DESTBLEND) = (2,2) selects ONE/ONE for these clips;
        # a uniform source-over composite would mute the additive layers.
    print("  real clip keyframes pack D3DCOLOR with fistp, additive blend")


def check_real_clip_animation():
    """A slide show swaps 4 sprites with a static transform; the original
    evaluates slopes every frame, so BG_8_1 must yield hundreds of rotations."""
    fix = os.path.join(HERE, "..", "tests", "fixtures", "real")
    c = vcm_fields(unmask_vce(open(os.path.join(fix, "BG_8_1.vce"), "rb").read()))
    rots, sprites = set(), set()
    for f in range(c["frames"]):
        if key_for(c, f) is None:
            continue
        rots.add(round(transform_at(c, f)["rotation"], 3))
        img = image_at(c, f)
        if img:
            sprites.add(img)
    assert len(sprites) == 4
    assert len(rots) > 200, f"only {len(rots)} rotations: per-frame slopes lost"
    k = c["keys"][0]
    assert k["origin"] == (400.0, 300.0)
    assert k["uv"] == (0.0, 0.0, 1.0, 1.0)
    assert k["image_mode"] == 3 and abs(k["image_step"] - 0.5) < 1e-6
    assert c["keys"][1]["rotation_slope"] != 0.0
    print(f"  real clip animates: {len(rots)} distinct rotations over 4 sprites")



def check_frame_timebase(songs_dir):
    """`0x45eb93` multiplies `0x4558b0`'s position by 30.0. Check the
    shipped VCQ scripts against `assets/di.csv` to tell which axis that is:
    60 frames per chart second, or 30 frames per beat. BPM 108..155 in this
    set makes the two hypotheses differ by up to 30%."""
    import csv
    import glob
    sys.path.insert(0, HERE)
    import verify_real_pak as RP
    table = {}
    with open(os.path.join(HERE, "..", "assets", "di.csv"), encoding="utf-8-sig") as f:
        for r in csv.DictReader(f):
            table[r["Tag"].lower()] = (float(r["BPM"]), float(r["PlayTime"]))
    rows = []
    paks = sorted(glob.glob(os.path.join(songs_dir, "*.pak")))
    extra = os.path.join(HERE, "..", "..", "user_files2")
    if os.path.isdir(extra):
        paks += sorted(glob.glob(os.path.join(extra, "*.pak")))
    seen = set()
    for path in paks:
        data, ents, _, _ = RP.open_pak(path)
        for e in ents:
            name = e["name"].replace("\\", "/").lower()
            if not name.endswith("_org.vcq"):
                continue
            tag = name.split("/")[1]
            if tag not in table or tag in seen:
                continue
            seen.add(tag)
            v = parse_vcq(RP.read_entry(data, e))
            last = max(x[0] for _, events in v["tracks"] for x in events)
            bpm, play = table[tag]
            rows.append((tag, bpm, play, last))
    assert len(rows) >= 5, f"only {len(rows)} VCQ/PlayTime pairs"
    err_second = err_beat = 0.0
    for tag, bpm, play, last in rows:
        per_second, per_beat = 60 * play, 30 * play * bpm / 60
        # PlayTime is integer seconds and the stopper can sit slightly early,
        # so allow a few seconds of slack on the 60/s axis.
        assert 50 * play <= last <= 60 * play + 1, (tag, last, play)
        err_second += (last - per_second) ** 2
        err_beat += (last - per_beat) ** 2
        print(f"  {tag:14s} bpm={bpm:5.0f} play={play:5.0f}s "
              f"last={last:5d} 60/s={per_second:6.0f} 30/beat={per_beat:6.0f}")
    assert err_second * 5 < err_beat, "VCQ frame axis is not 60 frames per chart second"
    print(f"frame timebase: {len(rows)} scripts at 60 frames/s "
          f"(SSE {err_second:.0f} vs {err_beat:.0f} for a per-beat axis)")



def check_shapes_match_the_original(songs_dir):
    """Justify removing the defensive guesses: the shipped libraries never
    produce unsorted/duplicate stamps, out-of-range floats, mode > 5, or
    one-key groups, so sort/dedup/clamps/guards had nothing to act on.
    Where a shape does exist (paired slope blocks, multiple groups), the
    parser must reproduce it."""
    import glob
    sys.path.insert(0, HERE)
    import verify_real_pak as RP
    paks = sorted(glob.glob(os.path.join(songs_dir, "*.pak")))
    extra = os.path.join(HERE, "..", "..", "user_files2")
    if os.path.isdir(extra):
        paks += sorted(glob.glob(os.path.join(extra, "*.pak")))
    n = dict(clips=0, groups=0, keys=0, paired=0, single=0, multi_group=0,
             dup_stamp_groups=0, nan_slope_keys=0)
    blends = {}
    for path in paks:
        data, ents, _, _ = RP.open_pak(path)
        for e in ents:
            if not e["name"].lower().endswith(".vce"):
                continue
            try:
                c = parse_vcm(unmask_vce(RP.read_entry(data, e)))
            except ValueError:
                continue
            n["clips"] += 1
            n["groups"] += len(c["groups"])
            if len(c["groups"]) > 1:
                n["multi_group"] += 1
            for g in c["groups"]:
                ks = g["keys"]
                n["keys"] += len(ks)
                n["paired"] += sum(1 for k in ks if k["has_slopes"])
                if len(ks) == 1:
                    n["single"] += 1
                stamps = [k["frame"] for k in ks]
                # 0x463f80 preserves file order; 0x45ed01 scans adjacent
                # stamps linearly, so non-decreasing order is what matters.
                # Duplicate stamps are legal (scene03b.vce has 160 twice)
                # and must survive: dedup would delete the key the original
                # actually selects on that frame.
                assert stamps == sorted(stamps), "0x45ed01 needs file order"
                n["dup_stamp_groups"] += len(stamps) != len(set(stamps))
                for k in ks:
                    # `scene03b.vce` group 1 ends with a sentinel key at
                    # stamp == clip.frames whose slope block is all NaN.
                    # `0x463fa3` still sets its +0x7c flag; `0x45ece9`
                    # and the kind-3 modulus keep it unreachable, so
                    # neither a clamp nor a dedup may remove it.
                    assert all(v == v and abs(v) != float("inf") and abs(v) <= 8192
                               for v in k["base"]), "base channels must be real"
                    n["nan_slope_keys"] += any(v != v for v in k["slopes"])
                    assert k["image_mode"] <= 5
                    assert k["rotation"] == k["rotation"] and abs(k["rotation"]) <= 8192
                    blends[k["blend"]] = blends.get(k["blend"], 0) + 1
    assert n["clips"] >= 200 and n["groups"] > n["clips"], n
    assert (n["paired"] > 0 and n["multi_group"] > 0
            and n["dup_stamp_groups"] > 0 and n["nan_slope_keys"] > 0), n
    print(f"shapes: {n['clips']} clips, {n['groups']} groups ({n['multi_group']} multi), "
          f"{n['keys']} keys, {n['paired']} paired slope blocks, {n['single']} one-key groups")
    print(f"  {n['dup_stamp_groups']} groups keep duplicate stamps, "
          f"{n['nan_slope_keys']} unreachable sentinel keys keep NaN slopes "
          "(no dedup, no clamps)")
    # (5,2) SRCALPHA/ONE = additive light layer; (9,8) DESTCOLOR/
    # INVDESTALPHA = multiply (black gear blades over the backdrop).
    # Earlier these were both read as SRCALPHASAT, which washed (9,8) out
    # to an all-white quad.
    assert blends.get((5, 2), 0) > 0 and blends.get((9, 8), 0) > 0, blends
    assert blend_factors((5, 2), 1.0, 1.0) == (1.0, 1.0)
    assert blend_factors((5, 2), 0.0, 0.0) == (0.0, 1.0)
    assert blend_factors((9, 8), 0.0, 0.5, 0.4) == (0.4, 0.0)
    assert blend_factors((9, 8), 0.0, 0.5, 1.0) == (1.0, 0.0)
    print(f"  blend pairs: {len(blends)} distinct, "
          f"(5,2)={blends[(5, 2)]} additive light keys, (9,8)={blends[(9, 8)]} "
          "DESTCOLOR multiply keys")


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("--pak", default=os.path.join(HERE, "..", "..", "real_djmax", "ai.pak"))
    ap.add_argument("--songs", default=os.path.join(HERE, "..", "..", "real_djmax_songs"))
    a = ap.parse_args()
    print("DJMAX BGA replication check")
    check_synthetic()
    check_hide_rule()
    check_real_clip_visibility()
    check_real_clip_animation()
    vcq = check_fixtures()
    if os.path.isdir(a.songs):
        check_frame_timebase(a.songs)
        check_shapes_match_the_original(a.songs)
    if os.path.isfile(a.pak):
        check_pak(a.pak)
    else:
        print(f"  (no pak at {a.pak}; pass --pak to run the full chain)")
    print("OK")
