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
        auto: vec![],
        timings,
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
fn chart_delta_matches_single_bpm_on_a_constant_chart() {
    let t0 = LEAD_IN_MS;
    let c = with_tempos(vec![TimingPoint { time_ms: t0, bpm: 180.0 }]);
    let dt = 777.0;
    let expected = dt * 180.0 / 240000.0;
    assert!((c.chart_delta(t0, t0 + dt) - expected).abs() < 1e-12);
    // Before the lead-in there are no chart events; extrapolate with base BPM.
    assert!(c.chart_pos(t0 - 500.0) < 0.0);
}
