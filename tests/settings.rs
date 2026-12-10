//! The mouse settings must survive a restart, and out-of-range values in the
//! on-disk file must not crash the game or produce impossible speeds.

use o2mania_rs::settings::{parse, serialize, MAX_SPEED, MIN_SPEED, SPEED_STEP, Settings};

#[test]
fn defaults_and_roundtrip() {
    let s = Settings::default();
    assert_eq!(s.offset_ms, 0.0);
    assert_eq!(s.master_volume, 0.8);
    assert_eq!(s.scroll_speed, 1.0);
    assert_eq!(parse(&serialize(&s)), s);
}

#[test]
fn custom_speed_and_offset_survive_a_restart() {
    let s = Settings { offset_ms: -37.5, master_volume: 0.35, scroll_speed: 3.25 };
    assert_eq!(parse(&serialize(&s)), s);
    assert_ne!(s.scroll_speed / SPEED_STEP, (s.scroll_speed / SPEED_STEP).floor());
}

#[test]
fn out_of_range_values_are_clamped_on_load() {
    let s = parse("# o2mania-rs settings\nO 99999\nV 4\nS 42\n");
    assert_eq!(s.offset_ms, 500.0);
    assert_eq!(s.master_volume, 1.0);
    assert_eq!(s.scroll_speed, MAX_SPEED);
    let s = parse("# o2mania-rs settings\nO -99999\nV -2\nS 0.1\n");
    assert_eq!(s.offset_ms, -500.0);
    assert_eq!(s.master_volume, 0.0);
    assert_eq!(s.scroll_speed, MIN_SPEED);
}
