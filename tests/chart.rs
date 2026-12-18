//! The chart -> screen mapping is a piecewise-linear time/measure table, not
//! one BPM for the whole screen. `o2ma4095` changes tempo every ~1.8 s (and
//! some passages flip between 116.67 and 350.6 BPM every ~130 ms), so a
//! single-slope approximation visibly rearranges the whole note field.

use o2mania_rs::chart::{Chart, TimingPoint, LEAD_IN_MS};
use o2mania_rs::ojn::Difficulty;

fn with_tempos(timings: Vec<TimingPoint>) -> Chart {
    Chart {
        difficulty: Difficulty::Hard,
        title: String::new(),
        artist: String::new(),
        level: 0,
        base_bpm: 180.0,
        notes: vec![],
        invisible: vec![],
        auto: vec![],
        timing_pos: Chart::build_timing_pos(&timings),
        timings,
        scroll_events: vec![],
        spacing_events: vec![],
        max_hold_ms: 0.0,
        duration_ms: 0.0,
        total_judgement_points: 0,
    }
}

#[test]
fn chart_delta_integrates_each_tempo_segment() {
    // 180 BPM -> 1 measure = 240000/180 = 1333.33 ms, slope 0.00075 /ms
    // 360 BPM -> slope 0.0015 /ms; 90 BPM -> slope 0.000375 /ms
    let t0 = LEAD_IN_MS;
    let c = with_tempos(vec![
        TimingPoint { time_ms: t0, bpm: 180.0 },
        TimingPoint { time_ms: t0 + 1000.0, bpm: 360.0 },
        TimingPoint { time_ms: t0 + 2000.0, bpm: 90.0 },
    ]);
    // 1000 ms at 180 + 1000 ms at 360 = 0.75 + 1.5 = 2.25 measures.
    // Using the first segment's BPM for the whole span would give 1.5.
    assert!((c.chart_delta(t0, t0 + 2000.0) - 2.25).abs() < 1e-9);
    assert!((c.chart_pos(t0 + 2000.0) - 2.25).abs() < 1e-9);
    // Third segment: +1000 ms at 90 BPM = +0.375 measures.
    assert!((c.chart_delta(t0, t0 + 3000.0) - 2.625).abs() < 1e-9);
    // Reversed interval is antisymmetric.
    assert!((c.chart_delta(t0 + 3000.0, t0) + 2.625).abs() < 1e-9);
    // A partial interval starts inside a segment, not at its boundary.
    assert!((c.chart_delta(t0 + 500.0, t0 + 1500.0) - 1.125).abs() < 1e-9);
}

#[test]
fn chart_delta_finds_a_late_start_segment() {
    // A dense tempo chart (o2ma4095 has 536 points) must not be scanned from
    // the first point on every note. Query an interval that starts deep in the
    // table and spans several segments.
    let t0 = LEAD_IN_MS;
    // TimingPoint.bpm is f32. 175.3 is not exactly representable there, so
    // the expected value must use the same widened f32 value the code does.
    let bpms: [f32; 6] = [90.0, 180.0, 360.0, 120.0, 240.0, 175.3];
    let timings: Vec<TimingPoint> = bpms
        .iter()
        .enumerate()
        .map(|(i, &bpm)| TimingPoint { time_ms: t0 + i as f64 * 1000.0, bpm })
        .collect();
    let c = with_tempos(timings);
    let from = t0 + 3500.0; // in the 120 BPM segment
    let to = t0 + 6500.0;
    let expected = 500.0 * (bpms[3] as f64) / 240000.0
        + 1000.0 * (bpms[4] as f64) / 240000.0
        + 1500.0 * (bpms[5] as f64) / 240000.0;
    assert!((c.chart_delta(from, to) - expected).abs() < 1e-9);
    assert!((c.chart_delta(to, from) + expected).abs() < 1e-9);
}

#[test]
fn chart_delta_matches_single_bpm_on_a_constant_chart() {
    let t0 = LEAD_IN_MS;
    let c = with_tempos(vec![TimingPoint { time_ms: t0, bpm: 180.0 }]);
    let dt = 777.0;
    let expected = dt * 180.0 / 240000.0;
    assert!((c.chart_delta(t0, t0 + dt) - expected).abs() < 1e-12);
    // Before the lead-in there are no chart events; extrapolate with base BPM.
    assert!(c.chart_pos(t0 - 500.0) < 0.0);
}

#[test]
fn time_at_measure_inverts_measure_at_across_segments() {
    let t0 = LEAD_IN_MS;
    let c = with_tempos(vec![
        TimingPoint { time_ms: t0, bpm: 180.0 },
        TimingPoint { time_ms: t0 + 1000.0, bpm: 360.0 },
        TimingPoint { time_ms: t0 + 2000.0, bpm: 90.0 },
    ]);
    // 前导外推段、每个变速段内部、段边界、末段之后都要往返一致。
    for t in [
        t0 - 500.0, t0, t0 + 1.0, t0 + 500.0, t0 + 1000.0,
        t0 + 1500.0, t0 + 2000.0, t0 + 3000.0, t0 + 12_000.0,
    ] {
        let back = c.time_at_measure(c.measure_at(t));
        assert!((back - t).abs() < 1e-6, "t={t} back={back}");
    }
}

#[test]
fn chaos_ring_shuffle_is_a_lane_permutation() {
    use o2mania_rs::chart::{fresh_seed, Note, NoteKind, LANE_COUNT};
    let mut c = with_tempos(vec![TimingPoint { time_ms: LEAD_IN_MS, bpm: 180.0 }]);
    c.notes = (0..LANE_COUNT)
        .map(|lane| Note {
            time_ms: LEAD_IN_MS + lane as f64 * 100.0,
            lane,
            kind: NoteKind::Hold { end_ms: LEAD_IN_MS + 900.0 },
            sample_ref: 100 + lane as u32,
            volume: 1.0,
            pan: 0.0,
        })
        .collect();
    let before: Vec<(f64, u32)> = c.notes.iter().map(|n| (n.time_ms, n.sample_ref)).collect();
    let delta = c.chart_delta(LEAD_IN_MS, LEAD_IN_MS + 2000.0);
    c.shuffle_lanes(fresh_seed());
    // Exactly one note per lane, keysounds and times unchanged, timeline intact.
    let mut lanes: Vec<usize> = c.notes.iter().map(|n| n.lane).collect();
    lanes.sort_unstable();
    assert_eq!(lanes, (0..LANE_COUNT).collect::<Vec<_>>());
    let after: Vec<(f64, u32)> = c.notes.iter().map(|n| (n.time_ms, n.sample_ref)).collect();
    assert_eq!(after, before);
    assert_eq!(c.chart_delta(LEAD_IN_MS, LEAD_IN_MS + 2000.0), delta);
    assert!(c.notes.iter().all(|n| matches!(n.kind, NoteKind::Hold { .. })));
}

#[test]
fn chaos_ring_can_produce_different_arrangements() {
    use o2mania_rs::chart::{Note, NoteKind, LANE_COUNT};
    let mut seen = std::collections::HashSet::new();
    for seed in 0..64u64 {
        let mut c = with_tempos(vec![TimingPoint { time_ms: LEAD_IN_MS, bpm: 180.0 }]);
        c.notes = (0..LANE_COUNT)
            .map(|lane| Note {
                time_ms: LEAD_IN_MS,
                lane,
                kind: NoteKind::Tap,
                sample_ref: lane as u32,
                volume: 1.0,
                pan: 0.0,
            })
            .collect();
        c.shuffle_lanes(seed);
        let mut by_sample: Vec<usize> = vec![0; LANE_COUNT];
        for n in &c.notes {
            by_sample[n.sample_ref as usize] = n.lane;
        }
        seen.insert(by_sample);
    }
    assert!(seen.len() > 1, "different seeds must be able to give different rings");
}
