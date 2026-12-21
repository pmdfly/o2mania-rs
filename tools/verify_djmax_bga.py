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
    """0xf8 on-disk keyframe; in-memory record is 0xfc (frame stamp moved
    from the tail to the front). base + slope*delta is the original's
    evaluation at 0x45ed5f."""
    if p + 0xf8 > len(d):
        return None
    base = [f32(d, p + 8 + i * 4) for i in range(6)]
    base += [f32(d, p + 0x30 + i * 4) for i in range(8)]
    base += [f32(d, p + 0x60 + i * 4) for i in range(4)]
    if not all(v == v and abs(v) != float("inf") and abs(v) <= 8192 for v in base):
        return None
    tail = u32(d, p + 0xf4)
    frame = tail if 0 < tail <= frames + 1 else fallback
    slopes = [0.0] * 18
    if u32(d, p + 0x7c) != 0:
        slopes = [f32(d, p + 0x88 + i * 4) for i in range(6)]
        slopes += [f32(d, p + 0xb0 + i * 4) for i in range(8)]
        slopes += [f32(d, p + 0xe0 + i * 4) for i in range(4)]
        if not all(v == v and abs(v) != float("inf") and abs(v) <= 8192 for v in slopes):
            return None
    step, mode, ibase = f32(d, p + 0x58), u32(d, p + 0x54), f32(d, p + 0x50)
    if step != step or abs(step) == float("inf") or mode > 5:
        step, mode, ibase = 0.0, 0, 0.0
    rot = f32(d, p + 0x5c) if p + 0x60 <= len(d) else 0.0
    rot = rot if rot == rot and abs(rot) != float("inf") and abs(rot) <= 8192 else 0.0
    rs = f32(d, p + 0xdc) if u32(d, p + 0x7c) != 0 and p + 0xe0 <= len(d) else 0.0
    rs = rs if rs == rs and abs(rs) != float("inf") and abs(rs) <= 8192 else 0.0
    # 0x45ed87 copies +0x70 into the draw record's +0xe4; 0x410f60 uses it
    # for SRCBLEND/DESTBLEND. 2 = 0x4101f0's ONE/ONE additive preset,
    # 6 = 0x410190's SRCALPHA/INVSRCALPHA.
    blend = "add" if u32(d, p + 0x70) == 2 else "alpha"
    return sync(dict(frame=frame, base=base, slopes=slopes,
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
    # Two UV corners (u0, v0, u1, v1) at +0x10..+0x1c; real clips hold
    # (0, 1, 1, 0), the v-flipped full texture, not (du, dv) deltas.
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
    keys = clip["keys"]
    k = key_for(clip, frame)
    if k and (k["image_step"] != 0 or k["image_mode"] != 0):
        step, mode, base = k["image_step"], k["image_mode"], k["image_base"]
    else:
        step, mode, base = len(imgs) / max(1, clip["frames"]), 0, 0.0
    raw = f * step + base
    if raw != raw or raw < 0:
        return None
    i = int(raw)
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
    keys = clip["keys"]
    if not keys:
        return None
    idx = 0
    while idx < len(keys) and keys[idx]["frame"] <= frame:
        idx += 1
    return keys[max(0, idx - 1)]


def transform_at(clip, frame):
    """base + slope*delta on the active keyframe, as in 0x45eb50."""
    k = key_for(clip, frame)
    if k is None:
        return dict(frame=frame, origin=(400.0, 300.0), scale=(1.0, 1.0),
                    uv=(0.0, 0.0, 1.0, 1.0),
                    quad=(-128.0, -128.0, 128.0, -128.0, -128.0, 128.0, 128.0, 128.0),
                    color=(255.0,) * 4, alpha=1.0, rotation=0.0, rotation_slope=0.0,
                    blend="alpha")
    t = eval_key(k, max(0, frame - k["frame"]))
    t["frame"] = frame
    return t


def active(timeline, frame):
    out = []
    for track, (_, events) in enumerate(timeline["vcq"]["tracks"]):
        best = None
        for ev_frame, kind, name in events:
            if ev_frame > frame:
                break
            if kind == 1:
                # 0x45ec09: stop the track and the preceding clip array slot.
                best = None
                if out:
                    out.pop()
                continue
            if not name or name not in timeline["clips"]:
                continue
            length = max(1, timeline["clips"][name]["frames"])
            delta = frame - ev_frame
            local = delta % length if kind == 3 else delta
            if kind != 3 and delta >= length:
                continue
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
            b[8:32] = f32s([400.0 + 200.0 * k, 300.0, 0.0, 1.0, 1.0, 0.0])
            b[0x30:0x50] = f32s([-128.0, 128.0, -128.0, 128.0,
                                  -128.0, -128.0, 128.0, 128.0])
            b[0x50:0x54] = f32s([0.0001])
            b[0x54:0x58] = u32s([0])
            b[0x58:0x5c] = f32s([0.0025])
            b[0x60:0x70] = f32s([255.0, 255.0, 255.0, 255.0])
            b[0x7c:0x80] = u32s([65537])
            b[0x88:0x8c] = f32s([0.5 if k == 0 else 0.0])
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
    looped = active(t, 104 + 799)
    assert len(looped) == 1 and looped[0][1] == "bg_8_1.vce" and looped[0][2] == 0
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
        assert image_at(c, 0) is not None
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
    active_count = sum(len(active(timeline, f)) for f in frames)
    print(f"  pak: {len(clips)} clips, {hit} sprite refs resolved, {miss} missing")
    print(f"  active layers over {len(frames)} sample frames: {active_count}")
    assert hit > 0 and active_count > 0
    # Every scheduled clip must resolve at least one sprite from the pak.
    bad = [n for n, c in clips.items() if not c["images"]]
    assert not bad, f"clips with no image table: {bad}"
    # 0x45f04a -> 0x45f1d4: the clip object's first dword is zero, so the
    # original paints the fixed 800x600 rectangle (0,0),(800,0),(0,600),
    # (800,600) over the whole 512² tile. The rotated-quad path is unused
    # for shipped clips; visibility now depends on the UV corner pair,
    # vertex alpha and resolved sprite, not on quad cropping.
    drawn = hidden = 0
    blends = {"add": 0, "alpha": 0}
    for c in clips.values():
        for k in c["keys"]:
            blends[k["blend"]] = blends.get(k["blend"], 0) + 1
            u = k["uv"]
            ok = all(v == v and abs(v) != float("inf") and -0.001 <= v <= 1.001 for v in u)
            ok = ok and abs(u[2] - u[0]) > 0.001 and abs(u[3] - u[1]) > 0.001
            ok = ok and k["alpha"] > 0.0
            ok = ok and image_at(c, min(k["frame"], c["frames"] - 1)) is not None
            if ok:
                drawn += 1
            else:
                hidden += 1
    assert drawn > 0
    print(f"  {drawn + hidden} keyframes: {drawn} full-canvas draws, {hidden} hidden/empty")
    print(f"  blend presets: {blends}")
    assert blends["add"] > 0 and blends["alpha"] > 0, "both D3D blend presets must be present"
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
        # +0x70 selects ONE/ONE for these clips; a uniform source-over
        # composite would mute the additive light/mesh layers.
        assert all(k["blend"] == "add" for k in c["keys"]), file
    print("  real clip keyframes stay fully opaque and additive")


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("--pak", default=os.path.join(HERE, "..", "..", "real_djmax", "ai.pak"))
    a = ap.parse_args()
    print("DJMAX BGA replication check")
    check_synthetic()
    check_hide_rule()
    check_real_clip_visibility()
    vcq = check_fixtures()
    if os.path.isfile(a.pak):
        check_pak(a.pak)
    else:
        print(f"  (no pak at {a.pak}; pass --pak to run the full chain)")
    print("OK")
