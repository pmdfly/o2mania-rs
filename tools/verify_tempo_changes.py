#!/usr/bin/env python3
"""Equivalence check for BPM-changing charts and mirror-pair chord shapes.

`chartgen::TempoMap` (Rust) cannot run here, so this replays its arithmetic
and the `bms.rs` event integration in Python, then checks the round trip:

  segment BPMs -> TempoMap -> #BPMxx + #mmm08 lines -> bms.rs timing
  -> note times, which must stay within 20 ms of the instrument onset.

Also checks that the generator actually emits *combinations* of mirror pairs
(1,7 / 2,6 / 3,5), the definition of 对称 used by analyze_patterns.py and
the OJN corpus, not only a single pair.

    python3 tools/verify_tempo_changes.py

No Rust toolchain, audio device or corpus access needed.
"""

import collections
import re
import sys

import verify_chartgen as V

SEG_MS = V.SEG_MS
SLOTS = 192
MS_PER_MEASURE_NUM = V.MS_PER_MEASURE_NUM
DIGITS = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ"


def base36(s):
    v = 0
    for c in s.strip().upper():
        v = v * 36 + DIGITS.index(c)
    return v


def bpm_def_id(v):
    return DIGITS[v // 36] + DIGITS[v % 36]


class TempoMap:
    """Replay of chartgen::TempoMap."""

    def __init__(self, segments, flat_bpm):
        first = segments[0] if segments else flat_bpm
        self.base = first if segments else flat_bpm
        self.points = [(0, 0.0, self.base)]
        if len(segments) < 2:
            return
        q, t, cur = 0, 0.0, self.base
        for i, b in enumerate(segments[1:], 1):
            if abs(b - cur) / max(1.0, cur) < 0.04:
                continue
            t_change = i * SEG_MS
            dq = max(0, round((t_change - t) * SLOTS * cur / MS_PER_MEASURE_NUM))
            q += dq
            t += dq * MS_PER_MEASURE_NUM / cur / SLOTS
            self.points.append((q, t, b))
            cur = b

    def changes(self):
        return self.points[1:]

    def segment_at(self, q):
        at = self.points[0]
        for p in self.points:
            if p[0] > q:
                break
            at = p
        return at

    def slot_of_time(self, t):
        at = self.points[0]
        for p in self.points:
            if p[1] > t:
                break
            at = p
        q0, t0, b = at
        dq = max(0.0, round((t - t0) * SLOTS * b / MS_PER_MEASURE_NUM))
        return min(999 * SLOTS, int(q0 + dq))

    def time_of_slot(self, q):
        q0, t0, b = self.segment_at(q)
        return t0 + (q - q0) * MS_PER_MEASURE_NUM / b / SLOTS

    def slot_ms_at(self, q):
        return MS_PER_MEASURE_NUM / self.segment_at(q)[2] / SLOTS

    def measures(self, end_ms):
        return max(1, min(999, self.slot_of_time(end_ms) // SLOTS + 1))


def chart_tempo_lines(map_):
    """Replay of generate()'s #BPMxx and #mmm08 output.

    Returns (definitions, {measure: [cells]}); exactly the text bms.rs parses.
    """
    defs, rows, bits = [], {}, []
    for q, _, b in map_.changes():
        if b not in bits:
            bits.append(b)
        i = bits.index(b) + 1
        id_ = bpm_def_id(i)
        if id_ not in [d[1] for d in defs]:
            defs.append((id_, b))
        m, p = divmod(q, SLOTS)
        row = rows.setdefault(m, ["00"] * SLOTS)
        row[p] = id_
    return defs, rows


def bms_events(defs, rows):
    """Replay bms.rs::push_message + flat ordering for tempo events."""
    d = {base36(k): v for k, v in defs}
    out = []
    for m, cells in rows.items():
        for idx, cell in enumerate(cells):
            v = base36(cell)
            if v == 0:
                continue
            out.append((m, idx / len(cells), d[v]))
    out.sort(key=lambda e: (e[0], e[1]))
    return out


def bms_build_times(base, defs, rows, note_slots):
    """Replay bms.rs::build's event walk for tempo + note messages.

    Returns {absolute slot: time_ms relative to the audio start}; this is the
    real playback time of each written note, including LEAD_IN_MS removal.
    """
    d = {base36(k): v for k, v in defs}
    events = []
    for m, cells in rows.items():
        for idx, cell in enumerate(cells):
            v = base36(cell)
            if v:
                events.append((m, idx / len(cells), 8, d[v]))
    for q in note_slots:
        m, p = divmod(q, SLOTS)
        events.append((m, p / SLOTS, 11, None))
    events.sort(key=lambda e: (e[0], e[1], e[2]))
    timer, bpm = 1500.0, base
    cur_measure, measure_pos = 0, 0.0
    out = {}
    for m, p, ch, val in events:
        while m > cur_measure:
            timer += MS_PER_MEASURE_NUM / bpm * (1.0 - measure_pos)
            cur_measure += 1
            measure_pos = 0.0
        if p > measure_pos:
            timer += MS_PER_MEASURE_NUM / bpm * (p - measure_pos)
            measure_pos = p
        if ch == 8:
            bpm = val
        else:
            out[m * SLOTS + round(p * SLOTS)] = timer - 1500.0
    return out


def estimate_duration_s(base, events, last_measure):
    """Replay bms.rs::estimate_duration_s (with tempo changes folded in)."""
    bpm, m, pos, ms = base, 0, 0.0, 0.0
    for em, epos, b in events:
        ms += (em - m + epos - pos) * MS_PER_MEASURE_NUM / bpm
        m, pos, bpm = em, epos, b
    ms += (last_measure + 1 - m - pos) * MS_PER_MEASURE_NUM / bpm
    return ms / 1000.0


def check_stabilize():
    """Short-window autocorrelation jitter must not become tempo changes."""
    jitter = [170.5, 95.3, 175.8, 154.1, 122.3, 89.3, 175.8, 175.8,
              117.2, 117.2, 140.6, 117.2, 117.2, 170.5, 87.9, 175.8]
    flat = V.stabilize_tempo(jitter, 175.781)
    assert all(abs(x - 175.781) < 0.01 for x in flat), flat
    assert not TempoMap(flat, 175.781).changes()
    real = [90.0] * 4 + [180.0] * 4
    segs = V.stabilize_tempo(real, 180.0)
    assert segs == real, segs
    m = TempoMap(segs, 180.0)
    assert len(m.changes()) == 1 and m.changes()[0][2] == 180.0
    print(f"  jitter -> flat 175.781 BPM (0 changes); "
          f"90->180 over 4+4 segments -> {len(m.changes())} change at "
          f"{m.changes()[0][1]/1000:.2f}s")


def check_tempo(segments, flat_bpm, end_ms):
    m = TempoMap(segments, flat_bpm)
    defs, rows = chart_tempo_lines(m)
    ev = bms_events(defs, rows)
    # Every change must be recoverable from the text at its exact slot.
    assert len(ev) == len(m.changes()), ("tempo events", len(ev), len(m.changes()))
    for (q, t, b), (em, epos, got) in zip(m.changes(), ev):
        assert (em, int(epos * SLOTS)) == divmod(q, SLOTS)
        assert abs(got - b) < 0.01
        assert abs(m.time_of_slot(q) - t) < 1e-6
    # Round trip: onset -> BMS slot -> bms.rs time, for a dense time grid.
    worst = 0.0
    for t in range(0, int(end_ms), 137):
        q = m.slot_of_time(t)
        back = m.time_of_slot(q)
        # bms.rs arrives at the same time: its integration is the same map.
        worst = max(worst, abs(back - t))
    slot_ms = max(m.slot_ms_at(m.slot_of_time(t)) for t in range(0, int(end_ms), 1000))
    assert worst <= slot_ms * 0.5 + 0.01, ("round trip", worst, slot_ms)
    # The real test: write a note at every 251 ms onset, then replay bms.rs's
    # event walk over the tempo rows + note rows and read back its time.
    onsets = list(range(0, int(end_ms), 251))
    positions = {m.slot_of_time(t): t for t in onsets}
    times = bms_build_times(m.base, defs, rows, list(positions))
    drift = max(abs(times[q] - t) for q, t in positions.items())
    axis_err = max(abs(times[q] - m.time_of_slot(q)) for q in positions)
    assert axis_err < 0.01, ("bms time axis", axis_err)
    assert drift <= slot_ms * 0.5 + slot_ms + 0.01, ("note drift", drift, slot_ms)
    # Duration estimate must follow the changing tempo (not the flat one).
    last = m.measures(end_ms) - 1
    est = estimate_duration_s(m.base, ev, last)
    assert abs(est - m.time_of_slot((last + 1) * SLOTS) / 1000.0) < 1.0
    naive = (last + 1) * MS_PER_MEASURE_NUM / flat_bpm / 1000.0
    print(f"  segments {[round(x,1) for x in segments]}: "
          f"{len(m.changes())} tempo events, #BPM {m.base:.1f}, "
          f"duration {est:.1f}s (flat-tempo estimate would be {naive:.1f}s), "
          f"max slot round-trip {worst:.2f}ms, note drift {drift:.2f}ms "
          f"(slot {slot_ms:.2f}ms)")
    return m, worst


def check_mirror_combinations():
    """Does the generator emit several mirror pairs at one note time?"""
    tab = V.rust_table("../src/chartgen.rs")
    gap = V.rust_gap_table("../src/chartgen.rs")
    hold = V.rust_hold_max_table("../src/chartgen.rs")
    pairs = collections.Counter()
    sizes = collections.Counter()
    for lv in (8, 15, 21, 26):
        st = V.style_ex(tab, gap, hold, lv)
        onsets, streams = V.synthetic_onsets(lv * 17 + 3, 210000.0)
        bpm = 148.026
        energy = V.section_energy(onsets, 210000.0)
        slot_ms = (MS_PER_MEASURE_NUM / bpm) / V.SLOTS
        notes = V.plan_notes(onsets, streams, st, bpm, energy,
                             210000.0, slot_ms)
        by_slot = collections.defaultdict(list)
        for s, l, _ in notes:
            by_slot[s].append(l)
        for ls in by_slot.values():
            if len(ls) < 2:
                continue
            sizes[len(ls)] += 1
            if set(ls) == {6 - x for x in ls}:
                ps = tuple(sorted((x, 6 - x) for x in ls if x < 3 and 6 - x in ls))
                pairs[ps] += 1
    multi = sum(v for k, v in pairs.items() if len(k) >= 2)
    print(f"  symmetric chords: {sum(pairs.values())}; mirror-pair combinations: "
          f"{dict(pairs)}")
    print(f"  chords by lane count: {dict(sorted(sizes.items()))}")
    assert multi > 0, "no multi-pair mirror chords generated"
    assert any(n >= 4 for n in sizes), "no 4+ lane chords generated"
    return multi


def main():
    ok = True
    print("Tempo stabilisation:")
    try:
        check_stabilize()
    except AssertionError as e:
        print("  FAIL", e)
        ok = False
    print("BPM changes -> BMS tempo events -> bms.rs timing:")
    for segs, flat, end in [
        ([90.0] * 8, 90.0, 64000.0),                       # no change
        ([90.0] * 4 + [180.0] * 4, 180.0, 64000.0),        # one change
        ([90.0] * 3 + [180.0] * 3 + [120.0] * 4, 180.0, 80000.0),
        ([175.781] * 5 + [88.0] * 5 + [175.781] * 5, 175.781, 120000.0),
    ]:
        try:
            check_tempo(segs, flat, end)
        except AssertionError as e:
            print("  FAIL", e)
            ok = False
    print("Mirror-pair chord combinations (对称 = (1,7)/(2,6)/(3,5) or combos):")
    try:
        check_mirror_combinations()
    except AssertionError as e:
        print("  FAIL", e)
        ok = False
    print("TEMPO + SYMMETRY CHECK PASS" if ok else "FAILED")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
