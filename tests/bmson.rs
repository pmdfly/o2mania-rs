//! bmson parsing, three-version normalisation, pulse timeline and slicing.

use o2mania_rs::bms::BgaLayer;
use o2mania_rs::bmson::{detect_version, BmsonFile, BmsonVersion, SLICE_BASE, STEM_BASE};
use o2mania_rs::chart::{NoteKind, LEAD_IN_MS};
use o2mania_rs::ojn::Difficulty;
use serde_json::Value;

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

#[test]
fn no_version_falls_back_to_v021() {
    let v: Value = serde_json::from_str("{\"info\":{\"title\":\"Legacy\"}}").unwrap();
    assert_eq!(detect_version(&v).unwrap(), BmsonVersion::V021);
    let f = BmsonFile::from_json(
        r#"{
          "info":{"title":"Legacy","artist":"A","genre":"Rock","initBPM":120,
                  "level":3,"chartName":"NORMAL","judgeRank":100,"total":100},
          "lines":[{"y":0,"k":0}],
          "bpmNotes":[{"y":0,"v":120}],
          "stopNotes":[],
          "soundChannel":[{"name":"a.wav","notes":[{"x":1,"y":240,"l":0,"c":false}]}],
          "bga":{"bgaHeader":[],"bgaNotes":[],"layerNotes":[],"poorNotes":[]}
        }"#,
    )
    .unwrap();
    assert_eq!(f.version, BmsonVersion::V021);
    assert_eq!(f.title, "Legacy");
    assert_eq!(f.artist, "A");
    assert_eq!(f.genre, "Rock");
    assert_eq!(f.chart_name, "NORMAL");
    assert_eq!(f.level, 3);
    assert_eq!(f.resolution, 240);
    assert_eq!(f.sound_channels.len(), 1);
    assert_eq!(f.sound_channels[0].name, "a.wav");
    assert_eq!(f.sound_channels[0].notes.len(), 1);
    assert_eq!(f.bpm_events.len(), 1);
    assert_eq!(f.lines.as_ref().unwrap().len(), 1); // BarLine.k is dropped
}

#[test]
fn v1_flat_schema_builds_chart_and_slices() {
    let f = BmsonFile::from_json(
        r#"{
          "version":"1.0.0",
          "info":{"title":"T","artist":"A","genre":"Chiptune","chart_name":"SPA",
                  "level":11,"init_bpm":120,"judge_rank":100,"total":102,
                  "resolution":240},
          "lines":[{"y":0},{"y":960}],
          "bpm_events":[{"y":0,"bpm":120}],
          "stop_events":[],
          "sound_channels":[
            {"name":"stem.ogg","notes":[
              {"x":0,"y":240,"l":0,"c":false},
              {"x":1,"y":480,"l":0,"c":true},
              {"x":8,"y":720,"l":240,"c":true}
            ]}
          ],
          "bga":{"bga_header":[],"bga_events":[],"layer_events":[],"poor_events":[]}
        }"#,
    )
    .unwrap();
    assert_eq!(f.version, BmsonVersion::V100);
    assert_eq!(f.chart_name, "SPA");
    assert_eq!(f.level, 11);
    assert_eq!(f.total, 102.0);
    assert!(near(f.pulse_ms(240), 500.0));
    assert!(near(f.pulse_ms(480), 1000.0));

    let (chart, timeline, bank) = f.build(Difficulty::Easy).unwrap();
    assert!(timeline.events.is_empty());
    assert_eq!(bank.slices.len(), 3);
    let s0 = &bank.slices[&(SLICE_BASE)];
    assert_eq!(s0.source, STEM_BASE);
    assert!(near(s0.start_ms, 0.0));
    assert!(near(s0.end_ms.unwrap(), 500.0));
    let s1 = &bank.slices[&(SLICE_BASE + 1)];
    assert!(near(s1.start_ms, 500.0));
    assert!(near(s1.end_ms.unwrap(), 1000.0));
    let s2 = &bank.slices[&(SLICE_BASE + 2)];
    assert!(near(s2.start_ms, 1000.0));
    assert_eq!(s2.end_ms, None); // last slice runs to the end of the stem

    // x=0 (BGM) and x=8 (scratch) go to the auto/BGSnd group; only x=1 is
    // playable, and its lane is x-1.
    assert_eq!(chart.notes.len(), 1);
    assert_eq!(chart.notes[0].lane, 0);
    assert_eq!(chart.notes[0].kind, NoteKind::Tap);
    assert!(near(chart.notes[0].time_ms, LEAD_IN_MS + 1000.0));
    assert_eq!(chart.auto.len(), 2);
    assert!(near(chart.auto[0].sample_ref as f64, SLICE_BASE as f64));
    assert!(near(chart.auto[0].time_ms, LEAD_IN_MS + 500.0));
    assert_eq!(chart.timings.len(), 2); // initial + the y=0 BPM event
    assert_eq!(chart.total_judgement_points, 1);
}

#[test]
fn v2_split_schema_normalises_multipliers() {
    let f = BmsonFile::from_json(
        r#"{
          "version":"2.0.0",
          "song_info":{"title":"V2","artist":"B","genre":"Jazz"},
          "chart_info":{"chart_name":"HYPER","level":7,
            "bga":{"bga_header":[],"bga_events":[],"layer_events":[],"poor_events":[]}},
          "chart_data":{"mode_hint":"beat-7k","init_bpm":180,
            "judge_multiplier":1.25,"life_multiplier":0.8,"resolution":240,
            "sound_channels":[{"name":"s.ogg","note_events":[{"x":2,"y":240,"l":0,"c":false}]}]}
        }"#,
    )
    .unwrap();
    assert_eq!(f.version, BmsonVersion::V200);
    assert_eq!(f.title, "V2");
    assert_eq!(f.genre, "Jazz");
    assert_eq!(f.chart_name, "HYPER");
    assert_eq!(f.level, 7);
    assert!(near(f.init_bpm as f64, 180.0));
    assert!(near(f.judge_rank as f64, 125.0));
    assert!(near(f.total as f64, 80.0));
    assert_eq!(f.sound_channels.len(), 1);
    assert_eq!(f.sound_channels[0].notes.len(), 1);
    assert_eq!(f.sound_channels[0].notes[0].x, 2);
    let (chart, _, bank) = f.build(Difficulty::Easy).unwrap();
    assert_eq!(chart.notes.len(), 1);
    assert_eq!(chart.notes[0].lane, 1);
    assert_eq!(bank.slices.len(), 1);
}

#[test]
fn one_slice_per_pulse_is_shared_by_all_notes() {
    let f = BmsonFile::from_json(
        r#"{"version":"1.0.0","info":{"init_bpm":120},"sound_channels":[
            {"name":"s","notes":[
              {"x":0,"y":240,"l":0,"c":false},
              {"x":1,"y":240,"l":0,"c":false},
              {"x":3,"y":240,"l":0,"c":true}
            ]}]}"#,
    )
    .unwrap();
    let (chart, _, bank) = f.build(Difficulty::Easy).unwrap();
    assert_eq!(bank.slices.len(), 1);
    // Step 5 of the spec: every note at this pulse is assigned the same
    // slice. Polyphony 1 means the slice sounds once, not that the other
    // notes (especially the BGM one) are discarded.
    assert_eq!(chart.notes.len(), 2);
    assert_eq!(chart.auto.len(), 1);
    let rid = SLICE_BASE;
    assert!(chart.notes.iter().all(|n| n.sample_ref == rid));
    assert_eq!(chart.auto[0].sample_ref, rid);
    assert!(near(chart.auto[0].time_ms, chart.notes[0].time_ms));
}

#[test]
fn continuation_flag_restarts_the_stem() {
    // No c:false at all: slicing points are the absolute musical times.
    let f = BmsonFile::from_json(
        r#"{"version":"1.0.0","info":{"init_bpm":120},"sound_channels":[
            {"name":"s","notes":[
              {"x":1,"y":240,"l":0,"c":true},
              {"x":2,"y":480,"l":0,"c":true},
              {"x":3,"y":720,"l":0,"c":true}
            ]}]}"#,
    )
    .unwrap();
    let (_, _, bank) = f.build(Difficulty::Easy).unwrap();
    assert!(near(bank.slices[&SLICE_BASE].start_ms, 500.0));
    assert!(near(bank.slices[&(SLICE_BASE + 1)].start_ms, 1000.0));
    assert!(near(bank.slices[&(SLICE_BASE + 2)].start_ms, 1500.0));

    // A c:false in the middle restarts the stem from its beginning there.
    let g = BmsonFile::from_json(
        r#"{"version":"1.0.0","info":{"init_bpm":120},"sound_channels":[
            {"name":"s","notes":[
              {"x":1,"y":240,"l":0,"c":true},
              {"x":2,"y":480,"l":0,"c":false},
              {"x":3,"y":720,"l":0,"c":true}
            ]}]}"#,
    )
    .unwrap();
    let (_, _, bank) = g.build(Difficulty::Easy).unwrap();
    assert!(near(bank.slices[&SLICE_BASE].start_ms, 500.0));
    assert!(near(bank.slices[&SLICE_BASE].end_ms.unwrap(), 1000.0));
    assert!(near(bank.slices[&(SLICE_BASE + 1)].start_ms, 0.0)); // restarted
    assert!(near(bank.slices[&(SLICE_BASE + 1)].end_ms.unwrap(), 500.0));
    assert!(near(bank.slices[&(SLICE_BASE + 2)].start_ms, 500.0));
    assert_eq!(bank.slices[&(SLICE_BASE + 2)].end_ms, None);
}

#[test]
fn pulse_timeline_applies_bpm_then_stop() {
    let f = BmsonFile::from_json(
        r#"{"version":"1.0.0","info":{"init_bpm":120,"resolution":240},
            "bpm_events":[{"y":480,"bpm":240}],
            "stop_events":[{"y":480,"duration":240}],
            "sound_channels":[{"name":"s","notes":[
              {"x":1,"y":240,"c":true},{"x":2,"y":480,"c":true},
              {"x":3,"y":720,"c":true}]}]}"#,
    )
    .unwrap();
    // The note at the stop's own pulse is processed before the stop.
    assert!(near(f.pulse_ms(240), 500.0));
    assert!(near(f.pulse_ms(480), 1000.0));
    assert!(near(f.pulse_ms(720), 1500.0));
    // The stem's audio clock excludes the 250 ms pause (240 pulses @ 240 BPM).
    assert!(near(f.musical_ms(240), 500.0));
    assert!(near(f.musical_ms(480), 1000.0));
    assert!(near(f.musical_ms(720), 1250.0));
    let (chart, _, bank) = f.build(Difficulty::Easy).unwrap();
    assert_eq!(chart.timings.len(), 2);
    assert!(near(chart.timings[1].time_ms, LEAD_IN_MS + 1000.0));
    assert!(near(chart.timings[1].bpm as f64, 240.0));
    // Chart positions use the wall clock, slice boundaries the musical clock.
    let times: Vec<f64> = chart
        .notes
        .iter()
        .map(|n| n.time_ms - LEAD_IN_MS)
        .collect();
    assert_eq!(times.len(), 3);
    for (got, want) in times.iter().zip([500.0, 1000.0, 1500.0]) {
        assert!(near(*got, want));
    }
    // Slicing points are absolute musical times (no c:false restart here):
    // 500 / 1000 / 1250 ms into the stem; stop pauses are excluded.
    let s0 = &bank.slices[&SLICE_BASE];
    assert!(near(s0.start_ms, 500.0));
    assert!(near(s0.end_ms.unwrap(), 1000.0));
    let s1 = &bank.slices[&(SLICE_BASE + 1)];
    assert!(near(s1.start_ms, 1000.0));
    assert!(near(s1.end_ms.unwrap(), 1250.0));
    let s2 = &bank.slices[&(SLICE_BASE + 2)];
    assert!(near(s2.start_ms, 1250.0));
    assert_eq!(s2.end_ms, None);
}

#[test]
fn null_version_is_rejected_but_missing_version_is_not() {
    assert!(BmsonFile::from_json(r#"{"version":null,"info":{"init_bpm":120}}"#).is_err());
    assert!(BmsonFile::from_json(r#"{"info":{"initBPM":120}}"#).is_ok());
}

#[test]
fn long_notes_and_bga_events_use_the_same_timeline() {
    let f = BmsonFile::from_json(
        r#"{"version":"1.0.0","info":{"init_bpm":120,"resolution":240},
            "bga":{"bga_header":[{"id":1,"name":"bg.png"}],
                   "bga_events":[{"y":240,"id":1}],
                   "layer_events":[{"y":480,"id":1}],
                   "poor_events":[]},
            "sound_channels":[{"name":"s","notes":[{"x":5,"y":240,"l":240}]}]}"#,
    )
    .unwrap();
    let (chart, timeline, _) = f.build(Difficulty::Easy).unwrap();
    assert_eq!(chart.notes.len(), 1);
    assert_eq!(chart.notes[0].lane, 4);
    match chart.notes[0].kind {
        NoteKind::Hold { end_ms } => assert!(near(end_ms, LEAD_IN_MS + 1000.0)),
        _ => panic!("l>0 must be a hold"),
    }
    assert_eq!(chart.total_judgement_points, 2);
    assert_eq!(timeline.bmps.len(), 1);
    assert_eq!(timeline.events.len(), 2);
    assert_eq!(timeline.events[0].layer, BgaLayer::Base);
    assert!(near(timeline.events[0].time_ms, LEAD_IN_MS + 500.0));
    assert_eq!(timeline.events[1].layer, BgaLayer::Layer);
    assert!(near(timeline.events[1].time_ms, LEAD_IN_MS + 1000.0));
}

#[test]
fn unknown_version_is_rejected() {
    assert!(BmsonFile::from_json(r#"{"version":"9.9.9"}"#).is_err());
}

#[test]
fn missing_init_bpm_is_a_fatal_error() {
    // The spec calls an unspecified init_bpm a fatal error; no silent 120.
    assert!(BmsonFile::from_json(r#"{"version":"1.0.0","info":{"title":"T"}}"#).is_err());
    assert!(BmsonFile::from_json(r#"{"version":"1.0.0","info":{"init_bpm":0}}"#).is_err());
    assert!(BmsonFile::from_json(r#"{"version":"1.0.0","info":{"init_bpm":120}}"#).is_ok());
}

#[test]
fn legacy_bga_id_alias_is_read() {
    // 1.0.0 renamed the camelCased `ID` to `id`; a v0.21 file still has `ID`.
    let f = BmsonFile::from_json(
        r#"{"info":{"initBPM":120},
            "bga":{"bgaHeader":[{"ID":7,"name":"bg.png"}],
                   "bgaNotes":[{"y":240,"ID":7}],
                   "layerNotes":[],"poorNotes":[]},
            "soundChannel":[{"name":"s","notes":[{"x":1,"y":240}]}]}"#,
    )
    .unwrap();
    assert_eq!(f.bga_header.len(), 1);
    assert_eq!(f.bga_header[0].id, 7);
    assert_eq!(f.bga_events.len(), 1);
    assert_eq!(f.bga_events[0].id, 7);
}
