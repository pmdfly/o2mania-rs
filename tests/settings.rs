//! The mouse settings must survive a restart, and out-of-range values in the
//! on-disk file must not crash the game or produce impossible speeds.
//!
//! Judgement mode / judgement difficulty live here too. They are deliberately
//! separate from the chart difficulty (`ojn::Difficulty`) that selects the
//! EX/NM/HD note section of an OJN.

use o2mania_rs::judge::{JudgeDifficulty, JudgeMode};
use o2mania_rs::settings::{parse, serialize, MAX_SPEED, MIN_SPEED, SPEED_STEP, Settings};

#[test]
fn defaults_and_roundtrip() {
    let s = Settings::default();
    assert_eq!(s.offset_ms, 0.0);
    assert_eq!(s.master_volume, 0.8);
    assert_eq!(s.scroll_speed, 1.0);
    assert_eq!(s.judge_mode, JudgeMode::O2Jam);
    assert_eq!(s.judge_difficulty, JudgeDifficulty::Normal);
    assert_eq!(s.key_volume, 1.0);
    assert_eq!(s.bg_volume, 1.0);
    assert_eq!(parse(&serialize(&s)), s);
}

#[test]
fn custom_speed_and_offset_survive_a_restart() {
    let s = Settings {
        offset_ms: -37.5,
        master_volume: 0.35,
        scroll_speed: 3.25,
        ..Settings::default()
    };
    assert_eq!(parse(&serialize(&s)), s);
    assert_ne!(s.scroll_speed / SPEED_STEP, (s.scroll_speed / SPEED_STEP).floor());
}

#[test]
fn judgement_settings_survive_a_restart() {
    for (mode, diff) in [
        (JudgeMode::O2Jam, JudgeDifficulty::Easy),
        (JudgeMode::O2Jam, JudgeDifficulty::Hard),
        (JudgeMode::Mania, JudgeDifficulty::Normal),
        (JudgeMode::Mania, JudgeDifficulty::Hard),
    ] {
        let s = Settings {
            judge_mode: mode,
            judge_difficulty: diff,
            key_volume: 0.45,
            bg_volume: 0.7,
            ..Settings::default()
        };
        let text = serialize(&s);
        assert!(text.contains("J "));
        assert!(text.contains("D "));
        assert_eq!(parse(&text), s);
    }
}

#[test]
fn corrupt_judgement_values_fall_back_to_defaults() {
    let s = parse("# o2mania-rs settings\nJ 99\nD 42\nK -3\nB 7\n");
    // from_index() wraps, so any integer maps into a valid mode/difficulty.
    assert_eq!(s.judge_mode, JudgeMode::from_index(99));
    assert_eq!(s.judge_difficulty, JudgeDifficulty::from_index(42));
    assert_eq!(s.key_volume, 0.0);
    assert_eq!(s.bg_volume, 1.0);
    assert_eq!(parse("J nope\nD nope\n").judge_mode, JudgeMode::O2Jam);
}

#[test]
fn cover_size_is_persisted_and_clamped() {
    for v in [0u8, 1, 2] {
        let s = Settings { cover_size: v, ..Settings::default() };
        let text = serialize(&s);
        assert!(text.contains(&format!("C {}\n", v)));
        assert_eq!(parse(&text).cover_size, v);
    }
    // 越界值回退到最大档位，不会让界面取到不存在的尺寸。
    assert_eq!(parse("C 99\n").cover_size, 2);
    assert_eq!(parse("C nope\n").cover_size, Settings::default().cover_size);
}

#[test]
fn frame_limit_and_vsync_survive_a_restart() {
    for (fps, vsync) in [(60, true), (150, false), (300, false)] {
        let s = Settings { fps_limit: fps, vsync, ..Settings::default() };
        let text = serialize(&s);
        assert!(text.contains(&format!("F {}\n", fps)));
        assert_eq!(parse(&text), s);
    }
    // 越界值钳到上限，非 30 倍数的落回网格；交换链开关只有 0 / 1。
    assert_eq!(parse("F 99999\nY 0\n").fps_limit, 300);
    assert_eq!(parse("F 1\nY 1\n").fps_limit, 60);
    assert_eq!(parse("F 100\n").fps_limit, 90);
    assert!(!parse("Y 0\n").vsync);
    assert!(parse("Y nope\n").vsync);
}

#[test]
fn hud_display_toggles_survive_a_restart() {
    for (warn, fps) in [(true, true), (false, true), (true, false), (false, false)] {
        let s = Settings { show_warning: warn, show_fps: fps, ..Settings::default() };
        let text = serialize(&s);
        assert!(text.contains("W "));
        assert!(text.contains("P "));
        assert_eq!(parse(&text), s);
    }
    assert!(!parse("W 0\n").show_warning);
    assert!(!parse("P 0\n").show_fps);
    assert!(parse("W nope\nP nope\n").show_warning);
    assert!(parse("W nope\nP nope\n").show_fps);
}

#[test]
fn out_of_range_values_are_clamped_on_load() {
    // 150 > 99.0：自定义速度上限放宽后，越界值仍被钳到 MAX_SPEED。
    let s = parse("# o2mania-rs settings\nO 99999\nV 4\nS 150\n");
    assert_eq!(s.offset_ms, 500.0);
    assert_eq!(s.master_volume, 1.0);
    assert_eq!(s.scroll_speed, MAX_SPEED);
    let s = parse("# o2mania-rs settings\nO -99999\nV -2\nS 0.1\n");
    assert_eq!(s.offset_ms, -500.0);
    assert_eq!(s.master_volume, 0.0);
    assert_eq!(s.scroll_speed, MIN_SPEED);
}
