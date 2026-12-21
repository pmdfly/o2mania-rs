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


def is_name_at(d, p):
    if p + 0x80 > len(d) or p % 4:
        return False
    f = d[p:p + 0x80]
    end = f.find(b"\0")
    if end < 4 or end >= 64:
        return False
    s = f[:end].decode("latin1").lower()
    return s.endswith((".png", ".jpg", ".jpeg", ".bmp")) and all(
        32 <= b <= 126 for b in f[:end]
    )


def image_table(d):
    starts = [p for p in range(0x30, max(0x30, len(d) - 0x80), 4) if is_name_at(d, p)]
    best = (0, 0)
    for s in starts:
        n = 0
        while is_name_at(d, s + n * 0x8c):
            n += 1
        if n > best[1]:
            best = (s, n)
    start, count = best
    return start, [field_name(d[start + i * 0x8c:start + i * 0x8c + 0x80]) for i in range(count)]


def key_at(d, p, frames, fallback, paired=True):
    """0xf8 on-disk keyframe; in-memory record is 0xfc = frame stamp + this
    whole block, so in-memory offset X lives on disk at X-4. The frame stamp
    itself comes from the slope block's +0xf4 tail (or the lone key block's
    +0x78). 0x45ed5f evaluates base + slope*delta on the active key."""
    if p + 0x7c > len(d) or (paired and p + 0xf8 > len(d)):
        return None
    m = lambda off: p + off - 4
    base = [f32(d, m(0x8) + i * 4) for i in range(6)]
    base += [f32(d, m(0x30) + i * 4) for i in range(8)]
    base += [f32(d, m(0x60) + i * 4) for i in range(4)]
    if not all(v == v and abs(v) != float("inf") and abs(v) <= 8192 for v in base):
        return None
    tail = u32(d, p + 0xf4 if paired else p + 0x78)
    frame = tail if 0 < tail <= frames + 1 else fallback
    # +0x7c is an in-memory flag inserted between the key and slope blocks
    # (0x463f75 = 0, 0x463fa3 = 1 when a slope block was appended).
    has_slopes = paired
    slopes = [0.0] * 18
    if has_slopes:
        slopes = [f32(d, m(0x88) + i * 4) for i in range(6)]
        slopes += [f32(d, m(0xb0) + i * 4) for i in range(8)]
        slopes += [f32(d, m(0xe0) + i * 4) for i in range(4)]
        if not all(v == v and abs(v) != float("inf") and abs(v) <= 8192 for v in slopes):
            return None
    step, mode, ibase = f32(d, m(0x58)), u32(d, m(0x54)), f32(d, m(0x50))
    if step != step or abs(step) == float("inf") or mode > 5:
        step, mode, ibase = 0.0, 0, 0.0
    rot = f32(d, m(0x5c))
    rot = rot if rot == rot and abs(rot) != float("inf") and abs(rot) <= 8192 else 0.0
    rs = f32(d, m(0xdc)) if has_slopes else 0.0
    rs = rs if rs == rs and abs(rs) != float("inf") and abs(rs) <= 8192 else 0.0
    # 0x45ed7e / 0x45ed92 copy in-memory +0x70 (SRCBLEND) and +0x74
    # (DESTBLEND) into the draw record. (2,2) = ONE/ONE additive,
    # (5,6) = SRCALPHA/INVSRCALPHA.
    blend = "add" if (u32(d, m(0x70)), u32(d, m(0x74))) == (2, 2) else "alpha"
    return sync(dict(frame=frame, base=base, slopes=slopes, has_slopes=has_slopes,
                     rotation=rot, rotation_slope=rs, blend=blend,
                     image_base=ibase, image_mode=mode, image_step=step))


def sync(k):
    """Re-derive friendly fields from the 18 base channels."""
    b = k["base"]
    color = [b[14 + i] for i in range(4)]
    # The fourth channel is a packed D3DCOLOR word read as f32; real clips
    # carry denormal bit patterns there ("no modulation"), which the original
    # forces to 0xff. Anything below a plausible 0..255 byte is that case.
    if all(v <= 0 for v in color):
        color = [255.0] * 4
    elif color[3] < 1.0:
        color[3] = 255.0
    # UV rect (u0, v0, du, dv) at +0x10..+0x1c; real clips hold (0,0,1,1).
    # Rotation lives outside the 18 channels at +0x5c.
    k.update(origin=(b[0], b[1]), scale=(1.0, 1.0), uv=(b[2], b[3], b[4], b[5]),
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
    # The XOR stream starts at byte 8, so a masked clip still begins with
    # VCMF; fps / frame count decide which variant is real.
    try:
        return vcm_fields(unmask_vce(raw))
    except ValueError:
        return vcm_fields(raw)


def vcm_fields(d):
    if d[:4] != b"VCMF":
        raise ValueError("not VCMF")
    fps = float(u32(d, 0x0c))
    frames = u32(d, 0x10)
    if not (1 <= fps <= 240) or not (1 <= frames <= 1000000):
        raise ValueError("bad VCMF header")
    start, images = image_table(d)
    end = start + len(images) * 0x8c
    # 0x463ede reads the 0x7c-block count after the image table; 0x463f80
    # then copies each block into a 0xfc keyframe record (pairs on 0xf8).
    begin = end + 8
    blocks = min(u32(d, end), (len(d) - begin) // 0x7c + 1)
    keys = []
    for idx in range((blocks + 1) // 2):
        p = begin + idx * 0xf8
        paired = 2 * idx + 1 < blocks and p + 0xf8 <= len(d)
        k = key_at(d, p, frames, min(idx * frames // 8, frames), paired)
        if k:
            keys.append(k)
    keys.sort(key=lambda k: k["frame"])
    seen, uniq = set(), []
    for k in keys:
        if k["frame"] not in seen:
            seen.add(k["frame"])
            uniq.append(k)
    return dict(fps=fps, frames=frames, images=images, keys=uniq)


def image_at(clip, frame):
    imgs = clip["images"]
    if not imgs:
        return None
    f = min(frame, clip["frames"] - 1)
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
    """0x45ecd9: before the first keyframe the original skips the draw."""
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
                    blend="alpha")
    t = eval_key(k, max(0, frame - k["frame"]))
    t["frame"] = frame
    return t


def clip_array(timeline):
    """0x466430 builds a flat clip array in track then event order."""
    out = []
    for track, (_, events) in enumerate(timeline["vcq"]["tracks"]):
        for ev_frame, kind, name in events:
            name = name or ""
            length = max(1, timeline["clips"][name]["frames"]) if name in timeline["clips"] else 1
            out.append(dict(active=True, track=track, start=ev_frame,
                            kind=kind, name=name, length=length))
    return out


def records_at(timeline, arr, frame):
    """0x45eb50: advance the stateful clip array one frame, return draw
    records (name, transform) in array order."""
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
        if key_for(c, local) is None:
            continue
        out.append((name, transform_at(c, local)))
        if i and arr[i - 1]["active"] and 2 <= arr[i - 1]["kind"] <= 3:
            arr[i - 1]["active"] = False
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
        d += u32s([2 * keys, 0])  # 0x7c-block count, then first frame
        for k in range(keys):
            b = bytearray(0xf8)
            b[0:4] = u32s([0x00010000])
            # In-memory offsets are +4 from these (frame stamp is prepended).
            b[0x4:0x1c] = f32s([400.0 + 200.0 * k, 300.0, 0.0, 0.0, 1.0, 1.0])
            b[0x2c:0x4c] = f32s([-128.0, 128.0, 128.0, -128.0,
                                  -128.0, -128.0, 128.0, 128.0])
            b[0x4c:0x50] = f32s([0.0001])
            b[0x50:0x54] = u32s([0])
            b[0x54:0x58] = f32s([0.0025])
            b[0x5c:0x6c] = f32s([255.0, 255.0, 255.0, 255.0])
            b[0x6c:0x70] = u32s([5])  # SRCALPHA
            b[0x70:0x74] = u32s([6])  # INVSRCALPHA
            b[0x78:0x7c] = u32s([65537])
            b[0x84:0x88] = f32s([0.5 if k == 0 else 0.0])
            b[0xf4:0xf8] = u32s([(k + 1) * 400])
            d += b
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
    cm = parse_vcm(bytes(masked))
    assert cm["images"] == ["light.png"] and len(cm["keys"]) == 1

    # 0x45ef06 gates the cycle on the in-memory +0x7c slope-block flag:
    # flag clear -> 0x45efef pushes index 0; set -> local*step+base.
    base = ([400.0, 300.0, 0.0, 0.0, 1.0, 1.0]
            + [-128.0] * 4 + [0.0] * 4 + [255.0] * 4)
    flat = dict(fps=FPS, frames=800, images=["a.png", "b.png", "c.png"],
                keys=[sync(dict(frame=0, base=base, slopes=[0.0] * 18,
                                has_slopes=False, rotation=0.0,
                                rotation_slope=0.0, blend="add",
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
                        blend="add", image_base=0.0, image_mode=0,
                        image_step=0.0))
        return dict(fps=FPS, frames=frames, images=list(imgs), keys=[key])

    tv = parse_vcq(vcq(b"VCQF", False))
    clips = {"bg_8_1.vce": clip(["a.png", "b.png"], 799),
             "g_002.vce": clip(["c.png"], 400)}
    t = dict(vcq=tv, clips=clips)
    arr = clip_array(t)
    assert schedule_at(t, arr, 0, 103) == []
    a = schedule_at(t, arr, 104, 104)
    assert len(a) == 1 and a[0][0] == "bg_8_1.vce" and a[0][1]["frame"] == 0
    # 0x45ec8c: the newly drawing clip clears the preceding array entry.
    a = schedule_at(t, arr, 105, 2399)
    assert [x[0] for x in a] == ["bg_8_1.vce", "g_002.vce"]
    a = schedule_at(t, arr, 2400, 2400)
    assert len(a) == 1 and a[0][0] == "g_002.vce" and a[0][1]["frame"] == 1
    assert schedule_at(t, arr, 2401, 2800) == []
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
        c = parse_vcm(open(os.path.join(FIX, file), "rb").read())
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
            clips[name] = parse_vcm(V.read_entry(data, e))
    assert clips, "no clips resolved from pak"
    timeline = dict(vcq=v, clips=clips)
    hit = miss = 0
    for name, c in clips.items():
        for img in c["images"]:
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
    bad = [n for n, c in clips.items() if not c["images"]]
    assert not bad, f"clips with no image table: {bad}"
    # 0x45f04a tests the clip's image count: clips with sprites take the
    # 0x45f06a rotated-quad path (x = ox + cos*qx - sin*qy, etc.); only
    # imageless clips use the fixed 800x600 rectangle. So the per-frame
    # animation lives in the rotation / rotation slope and quad slopes.
    drawn = hidden = 0
    blends = {"add": 0, "alpha": 0}
    rotating = 0
    for c in clips.values():
        for k in c["keys"]:
            blends[k["blend"]] = blends.get(k["blend"], 0) + 1
            if k["rotation"] != 0.0 or k["rotation_slope"] != 0.0:
                rotating += 1
            u = k["uv"]
            ok = all(v == v and abs(v) != float("inf") and -0.001 <= v <= 1.001 for v in u[:2])
            ok = ok and abs(u[2]) > 0.001 and abs(u[3]) > 0.001
            q = k["quad"]
            ok = ok and (max(q[0::2]) - min(q[0::2])) > 0.001
            ok = ok and (max(q[1::2]) - min(q[1::2])) > 0.001
            ok = ok and k["alpha"] > 0.0
            ok = ok and image_at(c, min(k["frame"], c["frames"] - 1)) is not None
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
    assert blends["add"] > 0
    return timeline


def check_real_clip_visibility():
    """Real VCMF keys hold denormal D3DCOLOR words in the alpha channel.
    Compositing those as a normalised alpha produced an all-black BGA tile."""
    fix = os.path.join(HERE, "..", "tests", "fixtures", "real")
    for file in ("Light.vce", "BG_8_1.vce"):
        d = unmask_vce(open(os.path.join(fix, file), "rb").read())
        c = vcm_fields(d)
        assert c["keys"]
        assert all(abs(k["alpha"] - 1.0) < 1e-9 for k in c["keys"]), file
        assert abs(transform_at(c, c["frames"] // 2)["alpha"] - 1.0) < 1e-9
        # (SRCBLEND, DESTBLEND) = (2,2) selects ONE/ONE for these clips;
        # a uniform source-over composite would mute the additive layers.
        assert all(k["blend"] == "add" for k in c["keys"]), file
    print("  real clip keyframes stay fully opaque and additive")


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


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("--pak", default=os.path.join(HERE, "..", "..", "real_djmax", "ai.pak"))
    a = ap.parse_args()
    print("DJMAX BGA replication check")
    check_synthetic()
    check_hide_rule()
    check_real_clip_visibility()
    check_real_clip_animation()
    vcq = check_fixtures()
    if os.path.isfile(a.pak):
        check_pak(a.pak)
    else:
        print(f"  (no pak at {a.pak}; pass --pak to run the full chain)")
    print("OK")
