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
    for _ in 0..14 {
        s.apply(3);
    }
    assert_eq!(s.shield, 1); // 14 consecutive COOLs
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
    assert_eq!(mania(JudgeDifficulty::Normal).base_scores()[10], 279);
    assert_eq!(mania(JudgeDifficulty::Hard).base_scores()[10], 239);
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
    s.apply(10); // base[10] = 279, c = 0 -> 279
    assert_eq!(s.score, 279);
    s.apply(5); // base[5] = 73, grade < 6 so high_combo stays 1
    assert_eq!(s.score, 352);
    s.apply(MISS);
    assert_eq!(s.misses, 1);
    assert_eq!(s.score, 352); // Mania MISS does not subtract score
    // grade_sum = 15, denominator = 10 * 4 = 40
    assert!((s.accuracy() - 15.0 / 40.0).abs() < 1e-9);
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
    // miss / bad / good / great / perfect 的中文一一对应，不可互换。
    assert_eq!(Judgement::Miss.label(), "失误");
    assert_eq!(Judgement::Bad.label(), "不良");
    assert_eq!(Judgement::Good.label(), "良好");
    assert_eq!(Judgement::Great.label(), "优秀");
    assert_eq!(Judgement::Perfect.label(), "精准");

    // HUD 文字：O2Jam 的 1=BAD / 2=GOOD / 3=COOL + MISS。
    let r = JudgeRule::new(JudgeMode::O2Jam, JudgeDifficulty::Normal);
    assert_eq!(r.grade_label(MISS), "失误");
    assert_eq!(r.grade_label(1), "不良");
    assert_eq!(r.grade_label(2), "良好");
    assert_eq!(r.grade_label(3), "精准");
}
