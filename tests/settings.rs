//! The mouse settings must survive a restart, and out-of-range values in the
//! on-disk file must not crash the game or produce impossible speeds.
//!
//! Judgement mode / judgement difficulty live here too. They are deliberately
//! separate from the chart difficulty (`ojn::Difficulty`) that selects the
//! EX/NM/HD note section of an OJN.

use o2mania_rs::judge::{JudgeDifficulty, JudgeMode};
use o2mania_rs::keys::{KeyBindings, SLOT_2P, SLOT_COUNT};
use o2mania_rs::settings::{
    parse, serialize, FieldPosition, MAX_SPEED, MIN_SPEED, SPEED_STEP, Settings,
};

#[test]
fn defaults_and_roundtrip() {
    let s = Settings::default();
    assert_eq!(s.offset_ms, 0.0);
    assert_eq!(s.master_volume, 1.0);
    assert_eq!(s.key_volume, 1.0);
    assert_eq!(s.bg_volume, 1.0);
    assert_eq!(s.scroll_speed, 1.0);
    assert_eq!(s.judge_mode, JudgeMode::O2Jam);
    assert_eq!(s.judge_difficulty, JudgeDifficulty::Normal);
    assert_eq!(s.fps_limit, 60);
    assert_eq!(s.cover_size, 1); // 选曲页默认中封面
    assert!(!s.vsync);
    assert!(!s.show_fps);
    assert!(s.play_bga);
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
fn hud_display_toggle_survives_a_restart() {
    for fps in [true, false] {
        let s = Settings { show_fps: fps, ..Settings::default() };
        let text = serialize(&s);
        assert!(text.contains("show_fps = "));
        assert!(!text.contains("show_warning"));
        assert_eq!(parse(&text), s);
    }
    assert!(!parse("show_fps = 0\n").show_fps);
    assert!(!parse("show_fps = nope\n").show_fps);
    // 旧配置里残留的 show_warning 行被忽略，不会让解析失败。
    assert_eq!(parse("show_warning = 1\n").show_fps, Settings::default().show_fps);
}

#[test]
fn play_bga_toggle_survives_a_restart() {
    for on in [true, false] {
        let s = Settings { play_bga: on, ..Settings::default() };
        let text = serialize(&s);
        assert!(text.contains(&format!("play_bga = {}\n", if on { 1 } else { 0 })));
        assert_eq!(parse(&text), s);
    }
    assert!(!parse("play_bga = 0\n").play_bga);
    assert!(parse("play_bga = 1\n").play_bga);
    // 无效值 / 旧配置里没有这一行都保持默认开启。
    assert_eq!(parse("play_bga = nope\n").play_bga, Settings::default().play_bga);
    assert_eq!(parse("[设置]\nshow_fps = 1\n").play_bga, Settings::default().play_bga);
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
fn midi_port_survives_a_restart() {
    assert!(Settings::default().midi_port.is_empty(), "空串表示系统默认端口");
    for name in ["", "Microsoft GS Wavetable Synth", "外部合成器 A"] {
        let s = Settings { midi_port: name.to_string(), ..Settings::default() };
        let text = serialize(&s);
        assert!(text.contains("midi_port = "));
        assert_eq!(parse(&text), s);
    }
    assert_eq!(parse("midi_port = 端口 B\n").midi_port, "端口 B");
    assert_eq!(parse("[设置]\n").midi_port, Settings::default().midi_port);
}

#[test]
fn midi_effects_survive_a_restart() {
    assert!(Settings::default().midi_reverb);
    assert!(!Settings::default().midi_chorus);
    for (rv, cv) in [(true, true), (false, false), (true, false), (false, true)] {
        let s = Settings { midi_reverb: rv, midi_chorus: cv, ..Settings::default() };
        let text = serialize(&s);
        assert!(text.contains("midi_reverb = "));
        assert!(text.contains("midi_chorus = "));
        assert_eq!(parse(&text), s);
    }
    let s = parse("[设置]\nmidi_reverb = 0\nmidi_chorus = 1\n");
    assert!(!s.midi_reverb);
    assert!(s.midi_chorus);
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
fn custom_keybinds_survive_a_restart() {
    let mut s = Settings::default();
    // Binding a key that is the default of a LATER slot produces a swap whose
    // other half is written further down the file; parsing must not reject the
    // first half just because the stale default is still in the way.
    s.keybinds.assign(0, "KeyL");
    assert_eq!(s.keybinds.lanes[0], "KeyL");
    assert_eq!(s.keybinds.lanes[6], "KeyS");
    let text = serialize(&s);
    assert!(text.contains("key_lane_0 = KeyL\n"));
    assert!(text.contains("key_faster = Equal\n"));
    assert_eq!(parse(&text), s);
    // Old numbered shortcut lines are ignored, so a saved binding from the
    // previous slot layout cannot land on a different action.
    assert_eq!(
        parse("[设置]\nkey_short_4 = Enter\n").keybinds,
        KeyBindings::default()
    );
    assert_eq!(
        parse("[设置]\nkey_lane_0 = NoSuchKey\n").keybinds,
        KeyBindings::default()
    );
}

#[test]
fn duplicate_bindings_never_drive_two_actions() {
    // 1P lanes + shortcuts share one swap domain; 2P lanes have their own,
    // so the two players may bind the same physical key on purpose.
    let kb = parse("[设置]\nkey_lane_0 = KeyA\nkey_lane_1 = KeyA\n\
                    key_lane2_0 = KeyA\nkey_lane2_1 = KeyA\n").keybinds;
    for (lo, hi) in [(0, SLOT_2P), (SLOT_2P, SLOT_COUNT)] {
        let mut names: Vec<String> = (lo..hi).map(|s| kb.name_at(s as u8).to_string()).collect();
        names.sort();
        let count = names.len();
        names.dedup();
        assert_eq!(names.len(), count);
    }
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

#[test]
fn page_up_and_page_down_shortcuts_are_configurable() {
    use o2mania_rs::keys::{SH_ENTER, SH_PAGE_DOWN, SH_PAGE_UP, SHORTCUTS};

    let s = Settings::default();
    assert_eq!(SHORTCUTS, 16);
    assert_eq!(s.keybinds.shortcuts[SH_PAGE_UP], "PageUp");
    assert_eq!(s.keybinds.shortcuts[SH_PAGE_DOWN], "PageDown");
    assert_eq!(KeyBindings::slot_label(7), "上翻页");
    assert_eq!(KeyBindings::slot_label(8), "下翻页");
    assert_eq!(KeyBindings::display("PageUp"), "PgUp");
    assert_eq!(KeyBindings::display("PageDown"), "PgDn");

    let text = serialize(&s);
    assert!(text.contains("key_page_up = PageUp\n"));
    assert!(text.contains("key_page_down = PageDown\n"));
    // 两个新槽可以像其它槽一样改绑，且能往返保存。
    let kb = parse("[设置]\nkey_page_up = F3\nkey_page_down = F4\n").keybinds;
    assert_eq!(kb.shortcuts[SH_PAGE_UP], "F3");
    assert_eq!(kb.shortcuts[SH_PAGE_DOWN], "F4");
    assert_eq!(parse(&serialize(&parse("[设置]\nkey_page_up = F3\n"))), parse("[设置]\nkey_page_up = F3\n"));
    // 旧的上/下方向键快捷键行不再被识别，其余槽不受影响。
    let old = parse("[设置]\nkey_up = ArrowUp\nkey_down = ArrowDown\nkey_confirm = KeyZ\n").keybinds;
    assert_eq!(old.shortcuts[SH_PAGE_UP], "PageUp");
    assert_eq!(old.shortcuts[SH_PAGE_DOWN], "PageDown");
    assert_eq!(old.shortcuts[SH_ENTER], "KeyZ");
}

#[test]
fn play_rate_and_function_keys_are_bindable() {
    use o2mania_rs::keys::{
        SH_AUTO_PLAY, SH_FAVORITE, SH_PAUSE, SH_PLAY_START, SH_RATE_DOWN, SH_RATE_NORMAL,
        SH_RATE_UP,
    };
    let s = Settings::default();
    assert_eq!(s.keybinds.shortcuts[SH_RATE_DOWN], "ArrowLeft");
    assert_eq!(s.keybinds.shortcuts[SH_RATE_UP], "ArrowRight");
    assert_eq!(s.keybinds.shortcuts[SH_RATE_NORMAL], "ArrowDown");
    assert_eq!(s.keybinds.shortcuts[SH_AUTO_PLAY], "F5");
    assert_eq!(s.keybinds.shortcuts[SH_PLAY_START], "F6");
    assert_eq!(s.keybinds.shortcuts[SH_PAUSE], "F7");
    assert_eq!(s.keybinds.shortcuts[SH_FAVORITE], "F8");
    let text = serialize(&s);
    assert!(text.contains("key_rate_down = ArrowLeft\n"));
    assert!(text.contains("key_favorite = F8\n"));
    // 新槽同样可以改绑并往返保存。
    let kb = parse("[设置]\nkey_rate_up = F9\nkey_pause = KeyP\n").keybinds;
    assert_eq!(kb.shortcuts[SH_RATE_UP], "F9");
    assert_eq!(kb.shortcuts[SH_PAUSE], "KeyP");
    assert_eq!(parse(&serialize(&parse("[设置]\nkey_rate_up = F9\n"))), parse("[设置]\nkey_rate_up = F9\n"));
}
