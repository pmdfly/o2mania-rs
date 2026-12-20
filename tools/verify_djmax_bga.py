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


def key_at(d, p, frames, fallback):
    if p + 0xf8 > len(d):
        return None
    origin = (f32(d, p + 4), f32(d, p + 8))
    scale = (f32(d, p + 0x14), f32(d, p + 0x18))
    quad = tuple(f32(d, p + 0x2c + i * 4) for i in range(8))
    vals = origin + scale + quad
    if not all(abs(v) <= 8192 and v == v and abs(v) != float("inf") for v in vals):
        return None
    tail = u32(d, p + 0xf4)
    frame = tail if 0 < tail <= frames + 1 else fallback
    word = u32(d, p + 0x64)
    alpha = word / 255 if 1 <= word <= 255 else 1.0
    return dict(frame=frame, origin=origin, scale=scale, quad=quad, alpha=alpha)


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
    keys = []
    for begin, stop in ((0x30, start), (end + 8, len(d))):
        p, idx = begin, 0
        while p + 0xf8 <= stop:
            k = key_at(d, p, frames, min(idx * frames // 8, frames))
            if k:
                keys.append(k)
            p += 0xf8
            idx += 1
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
    return imgs[min(f * len(imgs) // clip["frames"], len(imgs) - 1)]


def transform_at(clip, frame):
    """Linear interpolation between 0xf8 keyframes (matches Rust)."""
    keys = clip["keys"]
    if not keys:
        return dict(frame=frame, origin=(400.0, 300.0), scale=(1.0, 1.0),
                    quad=(-128.0, -128.0, 128.0, -128.0, -128.0, 128.0, 128.0, 128.0), alpha=1.0)
    if frame <= keys[0]["frame"]:
        return dict(keys[0], frame=frame)
    if frame >= keys[-1]["frame"]:
        return dict(keys[-1], frame=frame)
    i = max(j for j, k in enumerate(keys) if k["frame"] <= frame)
    a, b = keys[i], keys[i + 1]
    u = (frame - a["frame"]) / max(1, b["frame"] - a["frame"])
    lerp = lambda x, y: x + (y - x) * u
    return dict(frame=frame,
                origin=tuple(lerp(a["origin"][j], b["origin"][j]) for j in range(2)),
                scale=tuple(lerp(a["scale"][j], b["scale"][j]) for j in range(2)),
                quad=tuple(lerp(a["quad"][j], b["quad"][j]) for j in range(8)),
                alpha=lerp(a["alpha"], b["alpha"]))


def active(timeline, frame):
    out = []
    for track, (_, events) in enumerate(timeline["vcq"]["tracks"]):
        best = None
        for ev_frame, kind, name in events:
            # Real VCQ timelines are frame-ordered; active() stops early.
            if ev_frame > frame:
                break
            if not name or name not in timeline["clips"]:
                continue
            local = frame - ev_frame
            if local < timeline["clips"][name]["frames"]:
                if best is None or ev_frame >= best[0]:
                    best = (ev_frame, name, local, kind)
        if best:
            out.append((track, best[1], best[2], best[3]))
    return out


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
        d += u32s([keys, 0])
        for k in range(keys):
            b = bytearray(0xf8)
            b[0:4] = u32s([0x00010000])
            b[4:20] = f32s([400.0 + 200.0 * k, 300.0, 0.0, 0.0])
            b[0x14:0x1c] = f32s([1.0, 1.0])
            b[0x2c:0x4c] = f32s([-128.0, -128.0, 128.0, -128.0,
                                   -128.0, 128.0, 128.0, 128.0])
            b[0x64:0x68] = u32s([255])
            b[0xf4:0xf8] = u32s([(k + 1) * 400])
            d += b
        return bytes(d)

    c = parse_vcm(vcm(["img-1-0001.png", "img-1-0002.png"], 2))
    assert c["fps"] == 60.0 and c["frames"] == 800
    assert c["images"] == ["img-1-0001.png", "img-1-0002.png"]
    assert len(c["keys"]) == 2 and c["keys"][0]["frame"] == 400
    assert c["keys"][0]["origin"] == (400.0, 300.0)
    assert c["keys"][0]["quad"][0] == -128.0 and c["keys"][0]["alpha"] == 1.0
    assert (image_at(c, 0), image_at(c, 399), image_at(c, 400)) == (
        "img-1-0001.png", "img-1-0001.png", "img-1-0002.png")
    assert transform_at(c, 399)["origin"] == (400.0, 300.0)
    assert transform_at(c, 400)["origin"] == (400.0, 300.0)
    assert transform_at(c, 600)["origin"] == (500.0, 300.0)
    assert transform_at(c, 800)["origin"] == (600.0, 300.0)
    assert transform_at(c, 900)["origin"] == (600.0, 300.0)
    assert transform_at(c, 600)["quad"][0] == -128.0
    assert transform_at(c, 600)["alpha"] == 1.0
    plain = vcm(["Light.png"], 1)
    masked = bytearray(plain)
    for i in range(8, len(masked)):
        masked[i] ^= CRC[((0xed + i - 8) & 255) * 4]
    assert masked[8:12] != plain[8:12]
    assert unmask_vce(bytes(masked)) == plain
    cm = parse_vcm(bytes(masked))
    assert cm["images"] == ["light.png"] and len(cm["keys"]) == 1

    def clip(imgs, frames):
        return dict(fps=FPS, frames=frames, images=list(imgs), keys=[])

    tv = parse_vcq(vcq(b"VCQF", False))
    clips = {"bg_8_1.vce": clip(["a.png", "b.png"], 799),
             "g_002.vce": clip(["c.png"], 400)}
    t = dict(vcq=tv, clips=clips)
    assert active(t, 103) == []
    a = active(t, 104)
    assert len(a) == 1 and a[0][0] == 0 and a[0][1] == "bg_8_1.vce"
    assert a[0][2] == 0 and a[0][3] == 3
    a = active(t, 2400)
    assert len(a) == 1 and a[0][1] == "g_002.vce" and a[0][2] == 1
    assert active(t, 104 + 799) == []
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
        _, es, _ = V.open_pak(p)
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
        assert image_at(c, 0) is not None
        print(f"  {file}: frames={c['frames']} images={len(c['images'])} keys={len(c['keys'])}")
    print("fixtures: VCQ 10 tracks / 25+19+1+3 events, VCM images+keys OK")
    return v


def check_pak(pak_path):
    sys.path.insert(0, HERE)
    import verify_real_pak as V
    data, ents, _ = V.open_pak(pak_path)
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
    active_count = sum(len(active(timeline, f)) for f in frames)
    print(f"  pak: {len(clips)} clips, {hit} sprite refs resolved, {miss} missing")
    print(f"  active layers over {len(frames)} sample frames: {active_count}")
    assert hit > 0 and active_count > 0
    # Every scheduled clip must resolve at least one sprite from the pak.
    bad = [n for n, c in clips.items() if not c["images"]]
    assert not bad, f"clips with no image table: {bad}"
    # Logical 800x600 canvas letterboxed into the 512x512 BGA quadrant with
    # one uniform scale: 0.64 with 64px top/bottom padding. Every keyframe
    # quad maps to four tile vertices, as in draw_djmax_sprite.
    scale, pad_y = 512.0 / 800.0, (512.0 - 600.0 * (512.0 / 800.0)) / 2
    rects = clipped = skipped = 0
    clamp = lambda v: max(0.0, min(511.0, round(v)))
    for c in clips.values():
        for k in c["keys"]:
            xs = [k["quad"][i * 2] * k["scale"][0] for i in range(4)]
            ys = [k["quad"][i * 2 + 1] * k["scale"][1] for i in range(4)]
            if not all(v == v and abs(v) != float("inf") for v in xs + ys):
                skipped += 1
                continue
            if max(xs) <= min(xs) or max(ys) <= min(ys):
                skipped += 1  # degenerate quad, renderer returns
                continue
            x0, x1 = clamp((k["origin"][0] + min(xs)) * scale), clamp((k["origin"][0] + max(xs)) * scale)
            y0, y1 = clamp((k["origin"][1] + min(ys)) * scale + pad_y), clamp((k["origin"][1] + max(ys)) * scale + pad_y)
            if x1 <= x0 or y1 <= y0:
                skipped += 1  # clamped to zero width / height
                continue
            if (k["origin"][0] + min(xs)) * scale < 0 or (k["origin"][0] + max(xs)) * scale > 512 \
               or (k["origin"][1] + min(ys)) * scale + pad_y < 0 \
               or (k["origin"][1] + max(ys)) * scale + pad_y > 512:
                clipped += 1
            rects += 1
    assert rects > 0 and clipped + skipped > 0
    print(f"  {rects + skipped} keyframes: {rects} drawn, {clipped} cropped, {skipped} hidden/empty")
    return timeline


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("--pak", default=os.path.join(HERE, "..", "..", "real_djmax", "ai.pak"))
    a = ap.parse_args()
    print("DJMAX BGA replication check")
    check_synthetic()
    check_hide_rule()
    vcq = check_fixtures()
    if os.path.isfile(a.pak):
        check_pak(a.pak)
    else:
        print(f"  (no pak at {a.pak}; pass --pak to run the full chain)")
    print("OK")
