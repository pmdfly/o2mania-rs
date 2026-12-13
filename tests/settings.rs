//! The mouse settings must survive a restart, and out-of-range values in the
//! on-disk file must not crash the game or produce impossible speeds.
//!
//! Judgement mode / judgement difficulty live here too. They are deliberately
//! separate from the chart difficulty (`ojn::Difficulty`) that selects the
//! EX/NM/HD note section of an OJN.

use o2mania_rs::judge::{JudgeDifficulty, JudgeMode};
use o2mania_rs::settings::{
    parse, serialize, FieldPosition, MAX_SPEED, MIN_SPEED, SPEED_STEP, Settings,
};

#[test]
fn defaults_and_roundtrip() {
    let s = Settings::default();
    assert_eq!(s.offset_ms, 0.0);
    assert_eq!(s.master_volume, 0.8);
    assert_eq!(s.key_volume, 1.0);
    assert_eq!(s.bg_volume, 1.0);
    assert_eq!(s.scroll_speed, 1.0);
    assert_eq!(s.judge_mode, JudgeMode::O2Jam);
    assert_eq!(s.judge_difficulty, JudgeDifficulty::Normal);
    assert_eq!(s.fps_limit, 60);
    assert!(!s.vsync);
    assert!(!s.show_warning);
    assert!(!s.show_fps);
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
        assert!(text.contains("judge_mode = "));
        assert!(text.contains("judge_difficulty = "));
        assert_eq!(parse(&text), s);
    }
}

#[test]
fn corrupt_judgement_values_fall_back_to_defaults() {
    let s = parse("[设置]\njudge_mode = 99\njudge_difficulty = 42\nkey_volume = -300%\nbg_volume = 700%\n");
    // from_index() wraps, so any integer maps into a valid mode/difficulty.
    assert_eq!(s.judge_mode, JudgeMode::from_index(99));
    assert_eq!(s.judge_difficulty, JudgeDifficulty::from_index(42));
    assert_eq!(s.key_volume, 0.0);
    assert_eq!(s.bg_volume, 1.0);
    assert_eq!(parse("judge_mode = nope\n").judge_mode, JudgeMode::O2Jam);
}

#[test]
fn cover_size_is_persisted_and_clamped() {
    for v in [0u8, 1, 2] {
        let s = Settings { cover_size: v, ..Settings::default() };
        let text = serialize(&s);
        assert!(text.contains(&format!("cover_size = {}\n", v)));
        assert_eq!(parse(&text).cover_size, v);
    }
    assert_eq!(parse("cover_size = 99\n").cover_size, 2);
    assert_eq!(parse("cover_size = nope\n").cover_size, Settings::default().cover_size);
}

#[test]
fn frame_limit_and_vsync_survive_a_restart() {
    for (fps, vsync) in [(60, true), (150, false), (300, false)] {
        let s = Settings { fps_limit: fps, vsync, ..Settings::default() };
        let text = serialize(&s);
        assert!(text.contains(&format!("fps_limit = {}\n", fps)));
        assert_eq!(parse(&text), s);
    }
    assert_eq!(parse("fps_limit = 99999\nvsync = 0\n").fps_limit, 300);
    assert_eq!(parse("fps_limit = 1\nvsync = 1\n").fps_limit, 60);
    assert_eq!(parse("fps_limit = 100\n").fps_limit, 90);
    assert!(!parse("vsync = 0\n").vsync);
    assert!(!parse("vsync = nope\n").vsync);
    assert!(parse("vsync = 1\n").vsync);
}

#[test]
fn hud_display_toggles_survive_a_restart() {
    for (warn, fps) in [(true, true), (false, true), (true, false), (false, false)] {
        let s = Settings { show_warning: warn, show_fps: fps, ..Settings::default() };
        let text = serialize(&s);
        assert!(text.contains("show_warning = "));
        assert!(text.contains("show_fps = "));
        assert_eq!(parse(&text), s);
    }
    assert!(!parse("show_warning = 0\n").show_warning);
    assert!(!parse("show_fps = 0\n").show_fps);
    assert!(!parse("show_warning = nope\nshow_fps = nope\n").show_warning);
    assert!(!parse("show_warning = nope\nshow_fps = nope\n").show_fps);
}

#[test]
fn field_position_survives_a_restart() {
    assert_eq!(Settings::default().field_position, FieldPosition::Center);
    for p in [FieldPosition::Left, FieldPosition::Center, FieldPosition::Right] {
        let s = Settings { field_position: p, ..Settings::default() };
        let text = serialize(&s);
        assert!(text.contains(&format!("field_position = {}\n", p.index())));
        assert_eq!(parse(&text), s);
    }
    assert_eq!(parse("field_position = 99\n").field_position, FieldPosition::Center);
    assert_eq!(
        parse("field_position = nope\n").field_position,
        FieldPosition::Center
    );
}

#[test]
fn out_of_range_values_are_clamped_on_load() {
    let s = parse("[设置]\noffset_ms = 99999\nmaster_volume = 400%\nscroll_speed = 150\n");
    assert_eq!(s.offset_ms, 500.0);
    assert_eq!(s.master_volume, 1.0);
    assert_eq!(s.scroll_speed, MAX_SPEED);
    let s = parse("[设置]\noffset_ms = -99999\nmaster_volume = -200%\nscroll_speed = 0.1\n");
    assert_eq!(s.offset_ms, -500.0);
    assert_eq!(s.master_volume, 0.0);
    assert_eq!(s.scroll_speed, MIN_SPEED);
}

#[test]
fn comments_sections_and_unknown_keys_are_ignored() {
    let text = format!(
        "; 中文注释\n[设置]\nmaster_volume = 55% ; 行内注释\nunknown = 1\n{}\n",
        serialize(&Settings::default()).lines().find(|l| l.starts_with("offset_ms")).unwrap()
    );
    assert_eq!(parse(&text).master_volume, 0.55);
    assert_eq!(parse(&text).offset_ms, 0.0);
}
