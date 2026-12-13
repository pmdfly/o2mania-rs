//! Equivalence tests for the O2Mania 1.4.2 judgement rules.
//!
//! These values are cross-checked against the original machine code executed
//! under Unicorn (see `O2Mania判定三处动态验证.md` in the workspace root):
//! the upper bound of every window is EXCLUSIVE, and Mania's ten-way split is
//! computed in f32 so the exact decile boundaries can wobble.

use o2mania_rs::judge::{
    JudgeDifficulty, JudgeMode, JudgeRule, Judgement, ScoreBoard, MISS,
};

fn o2jam(d: JudgeDifficulty) -> JudgeRule {
    JudgeRule::new(JudgeMode::O2Jam, d)
}

fn mania(d: JudgeDifficulty) -> JudgeRule {
    JudgeRule::new(JudgeMode::Mania, d)
}

#[test]
fn o2jam_difficulty_tables_match_the_exe() {
    // 0x5020f4..0x502110, written into this+0x50/0x4c/0x48 by 0x442700.
    let e = o2jam(JudgeDifficulty::Easy).o2jam_windows();
    assert!((e.cool - 0.045).abs() < 1e-7);
    assert!((e.good - 0.0798).abs() < 1e-7);
    assert!((e.bad - 0.091).abs() < 1e-7);

    let n = o2jam(JudgeDifficulty::Normal).o2jam_windows();
    assert!((n.cool - 0.0225).abs() < 1e-7);
    assert!((n.good - 0.057).abs() < 1e-7);
    assert!((n.bad - 0.091).abs() < 1e-7);

    let h = o2jam(JudgeDifficulty::Hard).o2jam_windows();
    assert!((h.cool - 0.015).abs() < 1e-7);
    assert!((h.good - 0.038).abs() < 1e-7);
    assert!((h.bad - 0.060666665).abs() < 1e-7);

    assert!((o2jam(JudgeDifficulty::Hard).window_ms() - 60.666665).abs() < 1e-4);
}

#[test]
fn o2jam_upper_bounds_are_exclusive() {
    let r = o2jam(JudgeDifficulty::Normal);
    assert_eq!(r.judge(0.0), Some(3));
    assert_eq!(r.judge(-22.4999), Some(3));
    assert_eq!(r.judge(22.5), Some(2)); // == cool
    assert_eq!(r.judge(56.9999), Some(2));
    assert_eq!(r.judge(57.0), Some(1)); // == good
    assert_eq!(r.judge(90.9999), Some(1));
    assert_eq!(r.judge(91.0), None); // == bad -> grade 0
    assert_eq!(r.judge(120.0), None);
}

#[test]
fn o2jam_scoring_matches_the_disassembly() {
    let r = o2jam(JudgeDifficulty::Normal);
    let mut s = ScoreBoard::with_rule(r);
    s.apply(3); // COOL: 2*(100+5*0) = 200, combo/gauge +2
    assert_eq!(s.score, 200);
    s.apply(2); // GOOD: 100+5*0 = 100
    assert_eq!(s.score, 300);
    s.apply(1); // BAD: +4, breaks the chain
    assert_eq!(s.score, 304);
    assert_eq!(s.combo, 0);
    s.apply(MISS); // -10, clamped at 0
    assert_eq!(s.score, 294);
    assert_eq!(s.misses, 1);
    assert_eq!(s.buckets()[4], 1);
}

#[test]
fn o2jam_cool_shield_absorbs_a_bad() {
    let r = o2jam(JudgeDifficulty::Normal);
    let mut s = ScoreBoard::with_rule(r);
    for _ in 0..15 {
        s.apply(3);
    }
    assert_eq!(s.shield, 1); // +0x44 从 -1 起步，15 个连续 COOL 才发盾
    let before = s.score;
    s.apply(1); // BAD, but the shield promotes it to COOL
    assert_eq!(s.shield, 0);
    assert!(s.score > before + 4);
    assert_eq!(s.counts[1], 0);
}

#[test]
fn mania_difficulty_tables_match_the_exe() {
    // 0x501680 / 0x501688 / 0x501684, loaded by 0x43d380.
    assert_eq!(mania(JudgeDifficulty::Easy).mania_window(), 0.125);
    assert_eq!(mania(JudgeDifficulty::Normal).mania_window(), 0.100);
    assert_eq!(mania(JudgeDifficulty::Hard).mania_window(), 0.080);
    assert_eq!(mania(JudgeDifficulty::Easy).window_ms(), 125.0);
    assert_eq!(mania(JudgeDifficulty::Normal).window_ms(), 100.0);
    assert_eq!(mania(JudgeDifficulty::Hard).window_ms(), 80.0);

    // Base-score tables at this+0x2c (0x43d3b1 / 0x43d406 / 0x43d438).
    assert_eq!(mania(JudgeDifficulty::Easy).base_scores()[10], 121);
    assert_eq!(mania(JudgeDifficulty::Normal).base_scores()[10], 239);
    assert_eq!(mania(JudgeDifficulty::Hard).base_scores()[10], 279);
}

#[test]
fn mania_grades_and_the_equality_boundary() {
    let e = mania(JudgeDifficulty::Easy);
    assert_eq!(e.judge(0.0), Some(10));
    assert_eq!(e.judge(12.5), Some(9)); // decile boundary, f32
    assert_eq!(e.judge(62.5), Some(5));
    assert_eq!(e.judge(112.5), Some(2));
    assert_eq!(e.judge(124.9999), Some(1));
    assert_eq!(e.judge(125.0), Some(0)); // == W -> grade 0
    assert_eq!(e.judge(125.0001), Some(0));

    let n = mania(JudgeDifficulty::Normal);
    assert_eq!(n.judge(0.0), Some(10));
    assert_eq!(n.judge(10.0), Some(10)); // f32 wobble at the decile
    assert_eq!(n.judge(50.0), Some(5));
    assert_eq!(n.judge(90.0), Some(1));
    assert_eq!(n.judge(100.0), Some(0));

    let h = mania(JudgeDifficulty::Hard);
    assert_eq!(h.judge(8.0), Some(9));
    assert_eq!(h.judge(40.0), Some(5));
    assert_eq!(h.judge(72.0), Some(2));
    assert_eq!(h.judge(80.0), Some(0));
}

#[test]
fn mania_scoring_and_hit_rate() {
    let r = mania(JudgeDifficulty::Normal);
    let mut s = ScoreBoard::with_rule(r);
    s.total_points = 4;
    s.apply(10); // base[10] = 239, c = 0 -> 239
    assert_eq!(s.score, 239);
    s.apply(5); // base[5] = 65, grade < 6 so high_combo stays 1
    assert_eq!(s.score, 304);
    s.apply(MISS);
    assert_eq!(s.misses, 1);
    assert_eq!(s.score, 304); // Mania MISS does not subtract score
    // grade_sum = 15, denominator = 10 * 4 = 40
    assert!((s.accuracy() - 15.0 / 40.0).abs() < 1e-9);
}

/// 0x43cf2a `fiadd [esi+0x14]` + 0x4a3e80：旧分与本次浮点值在同一条 x87
/// 栈上相加后整体截断，不是「每次命中 round 再累加」。第 75 次命中恰好跨
/// c=0→1 边界，两种语义在这里相差 1 分，长连击会把它放大成上千分。
#[test]
fn mania_score_truncates_the_whole_x87_sum() {
    let r = mania(JudgeDifficulty::Normal);
    let mut s = ScoreBoard::with_rule(r);
    for _ in 0..75 {
        s.apply(10);
    }
    assert_eq!(s.score, 17936);
    assert_eq!(s.high_combo, 75);
}

/// 原版 x87 精度控制为单精度：分数过百万后 f32 量化会把 .95 推过整数边界。
/// 两个真实谱面（o2ma548 HD 1440 点、o2ma4095 HD 2624 点）的自动播放分数
/// 分别精确等于 2302584 / 8217586；f64 截断会各少 16 / 75 分。
#[test]
fn mania_score_uses_single_precision_x87_sum() {
    let r = mania(JudgeDifficulty::Normal);
    let mut s = ScoreBoard::with_rule(r);
    for _ in 0..1440 {
        s.apply(10);
    }
    assert_eq!(s.score, 2302584);
    for _ in 1440..2624 {
        s.apply(10);
    }
    assert_eq!(s.score, 8217586);
}

#[test]
fn judge_difficulty_is_not_the_song_difficulty() {
    // A HARD chart can be played with EASY judgement windows and vice versa.
    use o2mania_rs::ojn::Difficulty;
    let chart = Difficulty::Hard;
    assert_eq!(chart.index(), 2);
    let r = JudgeRule::new(JudgeMode::Mania, JudgeDifficulty::Easy);
    assert_eq!(r.difficulty, JudgeDifficulty::Easy);
    assert_eq!(r.window_ms(), 125.0);
    assert_eq!(r.mode, JudgeMode::Mania);
    assert_ne!(r.difficulty.index(), 2);

    // Cycling one must not touch the other.
    let d = JudgeDifficulty::Normal.next().prev();
    assert_eq!(d, JudgeDifficulty::Normal);
    assert_eq!(JudgeMode::O2Jam.next(), JudgeMode::Mania);
    assert_eq!(JudgeMode::Mania.next(), JudgeMode::O2Jam);
}

/// 判定窗口是谱面小节单位，不是固定毫秒：240 BPM 下 1 小节 = 1000 ms，
/// 130 BPM 下 1 小节 = 240000/130 ≈ 1846 ms。原版 `0x455bf0` 按当前段
/// `div[k] = 240/BPM` 换算后才比较。
#[test]
fn judgement_windows_scale_with_bpm() {
    let r = o2jam(JudgeDifficulty::Normal);
    let measure_240 = 240_000.0 / 240.0; // 1000 ms
    let measure_130 = 240_000.0 / 130.0; // 1846.15 ms

    assert!((r.window_ms_at(measure_240) - 91.0).abs() < 1e-3);
    assert!((r.window_ms_at(measure_130) - 168.0).abs() < 0.1);

    // 同一个 100 ms 偏差：快歌出窗，慢歌仍落在 GOOD 档。
    assert_eq!(r.judge_at(100.0, measure_240), None);
    assert_eq!(r.judge_at(100.0, measure_130), Some(2));

    // 换算到小节域后档位照旧；等号仍归更差档 / 出窗。
    assert_eq!(r.judge_at(0.05 * measure_130, measure_130), Some(2));
    assert_eq!(r.judge_at(0.091 * measure_130, measure_130), None);

    // Mania 的十档量化同样按小节走。
    let m = mania(JudgeDifficulty::Hard);
    assert_eq!(m.judge_at(0.0, measure_130), Some(10));
    assert_eq!(m.judge_at(0.08 * measure_130, measure_130), Some(0));
    assert_eq!(m.judge_at(0.04 * measure_130, measure_130), Some(5));
}

#[test]
fn five_judgement_labels_match_the_original_grades() {
    // 颜色枚举的内部中文映射；显示文字统一走下面的 grade_label。
    assert_eq!(Judgement::Miss.label(), "失误");
    assert_eq!(Judgement::Bad.label(), "不良");
    assert_eq!(Judgement::Good.label(), "良好");
    assert_eq!(Judgement::Great.label(), "优秀");
    assert_eq!(Judgement::Perfect.label(), "精准");

    // HUD / 结算：O2Jam 的 1=BAD / 2=GOOD / 3=COOL，失误 MISS。
    let r = JudgeRule::new(JudgeMode::O2Jam, JudgeDifficulty::Normal);
    assert_eq!(r.grade_label(MISS), "MISS");
    assert_eq!(r.grade_label(1), "BAD");
    assert_eq!(r.grade_label(2), "GOOD");
    assert_eq!(r.grade_label(3), "COOL");

    // Mania 十档 MAX 10% ~ MAX 100%，失误 BREAK。
    let m = JudgeRule::new(JudgeMode::Mania, JudgeDifficulty::Normal);
    assert_eq!(m.grade_label(MISS), "BREAK");
    assert_eq!(m.grade_label(1), "MAX 10%");
    assert_eq!(m.grade_label(10), "MAX 100%");
}

#[test]
fn judgement_difficulty_label_matches_settings_options() {
    // 播放 HUD 与结算页显示的判定难度，须与设置页三个单选项同名。
    assert_eq!(JudgeDifficulty::Easy.label(), "简单");
    assert_eq!(JudgeDifficulty::Normal.label(), "普通");
    assert_eq!(JudgeDifficulty::Hard.label(), "困难");
    let options = ["简单", "普通", "困难"];
    for d in JudgeDifficulty::ALL {
        assert_eq!(d.label(), options[d.index()]);
    }
}

/// 原版评分对象 +0x8/+0xc：O2Jam 按判定难度给 500/750/1000 血，
/// Mania 恒为 1000（0x4422a0 / 0x43ce80）。
#[test]
fn life_capacity_matches_the_exe() {
    assert_eq!(o2jam(JudgeDifficulty::Easy).life_max(), 500);
    assert_eq!(o2jam(JudgeDifficulty::Normal).life_max(), 750);
    assert_eq!(o2jam(JudgeDifficulty::Hard).life_max(), 1000);
    assert_eq!(mania(JudgeDifficulty::Easy).life_max(), 1000);
    assert_eq!(mania(JudgeDifficulty::Normal).life_max(), 1000);
    assert_eq!(mania(JudgeDifficulty::Hard).life_max(), 1000);
    let s = ScoreBoard::with_rule(o2jam(JudgeDifficulty::Normal));
    assert_eq!(s.life, 750);
    assert_eq!(s.life_max, 750);
    assert_eq!(s.life_ratio(), 1.0);
}

/// 0x442860 / 0x442950 / 0x4428c0 / 0x4428fe：O2Jam
/// MISS -30、BAD -5、COOL +2（严格难度只 +1）、GOOD 0。
#[test]
fn o2jam_life_deltas_match_the_exe() {
    let r = o2jam(JudgeDifficulty::Normal);
    assert_eq!(r.life_delta(MISS), -30);
    assert_eq!(r.life_delta(1), -5);
    assert_eq!(r.life_delta(2), 0);
    assert_eq!(r.life_delta(3), 2);
    assert_eq!(o2jam(JudgeDifficulty::Hard).life_delta(3), 1);

    let mut s = ScoreBoard::with_rule(r);
    s.apply(MISS);
    assert_eq!(s.life, 720);
    s.apply(1);
    assert_eq!(s.life, 715);
    s.apply(2);
    assert_eq!(s.life, 715);
    s.apply(3);
    assert_eq!(s.life, 717);
    for _ in 0..400 {
        s.apply(MISS);
    }
    assert_eq!(s.life, 0); // 0x4611a0 的下限钳制
    for _ in 0..400 {
        s.apply(3);
    }
    assert_eq!(s.life, 750); // 上限钳制
}

/// 0x43cf3a / 0x43cf58 / 0x43cf91 / 0x43cf9e：Mania
/// 10 档 +2、7..9 档 +1、MISS 在宽松/标准扣 70、严格扣 120。
#[test]
fn mania_life_deltas_match_the_exe() {
    let r = mania(JudgeDifficulty::Normal);
    assert_eq!(r.life_delta(MISS), -70);
    assert_eq!(mania(JudgeDifficulty::Hard).life_delta(MISS), -120);
    assert_eq!(r.life_delta(10), 2);
    assert_eq!(r.life_delta(7), 1);
    assert_eq!(r.life_delta(6), 0);

    let mut s = ScoreBoard::with_rule(r);
    s.apply(MISS);
    assert_eq!(s.life, 930);
    s.apply(10);
    assert_eq!(s.life, 932);
    s.apply(7);
    assert_eq!(s.life, 933);

    // 护盾把 BAD 提升成 COOL 后再走回血回调。
    let o = o2jam(JudgeDifficulty::Normal);
    let mut t = ScoreBoard::with_rule(o);
    t.life = 700;
    for _ in 0..15 {
        t.apply(3);
    }
    assert_eq!(t.shield, 1);
    t.apply(1);
    assert_eq!(t.life, 732); // 15*2=30 回血到 730，再 +2 = 732，不是 -5
    assert_eq!(t.shield, 0);
}

/// Combo 加成进度：O2Jam +0x38 每 50 点升级，Mania c=min(combo/75,20)。
#[test]
fn combo_bonus_progress_uses_each_engine_gauge() {
    let mut o = ScoreBoard::with_rule(o2jam(JudgeDifficulty::Normal));
    assert_eq!(o.combo_bonus().0, 0.0);
    for _ in 0..26 {
        o.apply(3); // 每次 +2 个 gauge 点，52 > 50 才升级
    }
    assert_eq!(o.o2_gauge, 2);
    assert_eq!(o.level, 1);
    assert_eq!(o.combo_bonus().0, 0.04);
    assert_eq!(o.combo_bonus().1, "加成 Lv1");

    let mut m = ScoreBoard::with_rule(mania(JudgeDifficulty::Normal));
    for _ in 0..75 {
        m.apply(10);
    }
    assert_eq!(m.combo_bonus().0, 0.05); // c=1 -> 1/20
    assert_eq!(m.combo_bonus().1, "x1.05");
}
