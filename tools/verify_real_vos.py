#!/usr/bin/env python3
"""Verify the two real VOS charts against src/vos.rs's Python mirror.

`cargo test` is the authoritative check; this script exists so the same
corpus can be exercised on a machine without a Rust toolchain. It reads the
files shipped in tests/fixtures/real_vos/ and asserts the values that the
Rust integration tests in tests/vos.rs expect.
"""
import sys
from collections import Counter
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import verify_vos as V  # noqa: E402

REAL = Path(__file__).resolve().parent.parent / "tests" / "fixtures" / "real_vos"

# events / note_ons / note_offs count only the accompaniment clock queue;
# the playable notes are key-driven keysounds packed into chart note refs.
EXPECT = {
    "Contra.vos": dict(
        fmt="Original", title="»ê¶·ÂÞ", genre="Game & Anime", level=8,
        secs=643, midi_addr=375435, division=480, tempos=14, notes=28765,
        lanes=[613, 472, 194, 455, 543, 585, 172], holds=0,
        chart_notes=3034, events=51470, programs=8,
        note_ons=25731, note_offs=25731, points=3034, timings=14,
    ),
    "salamander(沙罗曼蛇)super ver.vos": dict(
        fmt="Original", title="Salamander (É³ÂÞÂüÉß) Super.ver",
        genre="Game & Anime", level=9, secs=562, midi_addr=323574,
        division=480, tempos=10, notes=24771,
        lanes=[729, 848, 839, 893, 909, 847, 730], holds=1328,
        chart_notes=5795, events=37965, programs=13,
        note_ons=18976, note_offs=18976, points=6459, timings=10,
    ),
}


def lane_counts(notes):
    c = Counter(n["lane"] for n in notes if n["lane"] is not None)
    return [c.get(i, 0) for i in range(7)]


def main():
    ok = True
    for name, e in EXPECT.items():
        path = REAL / name
        if not path.is_file():
            print(f"MISSING {path}")
            return 1
        try:
            x = V.parse(path)
            r = V.build(x)
        except V.Bad as err:
            print(f"{name}: PARSE/BUILD FAIL: {err}")
            ok = False
            continue
        got = dict(
            fmt=x["fmt"], title=x["title"], genre=x["genre"], level=x["level"],
            secs=x["secs"], midi_addr=x["midi_addr"], division=x["division"],
            tempos=len(x["tempos"]), notes=len(x["notes"]),
            lanes=lane_counts(x["notes"]),
            holds=sum(n["hold"] for n in x["notes"]),
            chart_notes=len(r["notes"]), events=len(r["events"]),
            programs=r["programs"], note_ons=r["note_ons"],
            note_offs=r["note_offs"], points=r["points"], timings=len(r["tp"]),
        )
        bad = {k: (got[k], e[k]) for k in e if got[k] != e[k]}
        print(f"\n=== {name} ({len(x['d'])} bytes)")
        print(f"  {x['fmt']} / {got['genre']} / Lv{got['level']} / {got['secs']}s"
              f" / {got['division']} ticks-per-quarter / {got['tempos']} tempo events")
        print(f"  notes={got['notes']} lanes={got['lanes']} holds={got['holds']}")
        print(f"  chart: {got['chart_notes']} playable, {got['points']} judgement points,"
              f" 0 waveform samples")
        print(f"  MIDI: {got['events']} messages = {got['note_ons']} on +"
              f" {got['note_offs']} off + {got['programs']} program changes")
        print(f"  duration {r['dur'] / 1000:.1f}s, max hold {r['max_hold']:.0f}ms")
        if bad:
            print("  MISMATCH:", bad)
            ok = False
        else:
            print("  all expectations match")
        # Sanity ranges shared with the Rust test.
        assert r["dur"] > e["secs"] * 1000
        assert r["notes"][-1][0] > e["secs"] * 1000
        assert r["auto"] == []
        assert all(ev[2] <= 127 and ev[3] <= 127 for ev in r["events"])
        assert r["ordered"] == sorted(
            r["events"], key=lambda ev: (ev[0], V.midi_order(ev[1])))
    print("\nREAL CORPUS OK" if ok else "\nREAL CORPUS FAILED")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
