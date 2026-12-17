//! Judgement modes, timing windows and scoring -- matched to O2Mania 1.4.2.
//!
//! Two independent settings drive this module:
//!
//! * [`JudgeMode`] (`ScoreSystem` in O2Mania.ini): `O2Jam` (3 grades + MISS)
//!   or `Mania` (grades 1..10 + MISS).
//! * [`JudgeDifficulty`] (`SetJudgementDifficulty`, arg 0..2): scales the
//!   timing windows. **This is NOT the song/chart difficulty**
//!   (`crate::ojn::Difficulty`, which selects the EX/NM/HD note section of an
//!   OJN). The two are stored, displayed and switched separately.
//!
//! Evidence (O2Mania.exe, ImageBase 0x400000):
//! * O2Jam windows: `0x442700` loads the three f32 triples at
//!   `0x5020f4/0x5020f8/0x502104` (diff 0), `0x5020fc/0x502100/0x502104`
//!   (diff 1), `0x502108/0x50210c/0x502110` (diff 2) into `this+0x50/0x4c/0x48`.
//!   The comparison at `0x44240f` is `W > |delta|` -- equality falls OUT.
//! * Mania window: `0x43d380` loads `0x501680/0x501684/0x501688`
//!   (0.125 / 0.100 / 0.080 measures) into `this+0x6c`, and initialises the 11-entry
//!   base-score table at `this+0x2c` (`0x43d3b1` / `0x43d406` / `0x43d438`).
//!   `0x43d0d3` quantises `grade = 10 - trunc(10*|delta|/W)` with f32 maths
//!   and RC=truncate; `|delta| == W` leaves grade 0 (no score, no display).
//! * Mania scoring `0x43cec0`: `score += round(base[grade] * (1+0.05*c*c))`,
//!   `c = min(combo_points/75, 20)`, `0x501678 = 0.05`; hit rate is
//!   `sum(grades) / (10 * total_points)`.
//! * O2Jam scoring `0x4429c0` -> `0x442810` (GOOD), `0x4428c0` (COOL),
//!   `0x442950` (BAD), `0x442860` (MISS): `100 + 5*level` per GOOD, twice
//!   that per COOL, +4 per BAD, -10 per MISS; a 50-combo roll-over raises
//!   `level`, and 14 consecutive COOLs grant one shield that absorbs a BAD.
//!
//! Kept dependency-light and window-free so it is unit-testable headlessly.

/// The raw grade value O2Mania uses for a forced / expired MISS.
pub const MISS: u32 = 0xFFFF;

/// `ScoreSystem` in O2Mania.ini. `0x43eeb0` returns 1 for Mania,
/// `0x413de0` returns 0 for O2Jam (queried through vtable +0x2c).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JudgeMode {
    O2Jam,
    Mania,
}

impl JudgeMode {
    pub const ALL: [JudgeMode; 2] = [JudgeMode::O2Jam, JudgeMode::Mania];

    pub fn index(self) -> usize {
        match self {
            JudgeMode::O2Jam => 0,
            JudgeMode::Mania => 1,
        }
    }

    pub fn from_index(i: usize) -> JudgeMode {
        JudgeMode::ALL[i % JudgeMode::ALL.len()]
    }

    pub fn next(self) -> JudgeMode {
        JudgeMode::from_index(self.index() + 1)
    }

    pub fn label(self) -> &'static str {
        match self {
            JudgeMode::O2Jam => "O2Jam",
            JudgeMode::Mania => "Mania",
        }
    }

    pub fn max_grade(self) -> u32 {
        match self {
            JudgeMode::O2Jam => 3,
            JudgeMode::Mania => 10,
        }
    }
}

/// The judgement difficulty (0..2) passed to `SetJudgementDifficulty`.
/// Deliberately named apart from `ojn::Difficulty`: changing this never
/// changes which note section of the OJN is loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JudgeDifficulty {
    Easy,
    Normal,
    Hard,
}

impl JudgeDifficulty {
    pub const ALL: [JudgeDifficulty; 3] = [
        JudgeDifficulty::Easy,
        JudgeDifficulty::Normal,
        JudgeDifficulty::Hard,
    ];

    pub fn index(self) -> usize {
        match self {
            JudgeDifficulty::Easy => 0,
            JudgeDifficulty::Normal => 1,
            JudgeDifficulty::Hard => 2,
        }
    }

    pub fn from_index(i: usize) -> JudgeDifficulty {
        JudgeDifficulty::ALL[i % JudgeDifficulty::ALL.len()]
    }

    pub fn next(self) -> JudgeDifficulty {
        JudgeDifficulty::from_index(self.index() + 1)
    }

    pub fn prev(self) -> JudgeDifficulty {
        JudgeDifficulty::from_index(self.index() + JudgeDifficulty::ALL.len() - 1)
    }

    /// 与设置页「简单 / 普通 / 困难」三个选项同名，播放 HUD 和结算页共用。
    pub fn label(self) -> &'static str {
        match self {
            JudgeDifficulty::Easy => "简单",
            JudgeDifficulty::Normal => "普通",
            JudgeDifficulty::Hard => "困难",
        }
    }
}

/// O2Jam's three windows, in **chart measures** as stored in the exe (f32).
///
/// `0x4423c5` converts the real millisecond delta into a chart-coordinate
/// delta through the tempo table before comparing it with these constants,
/// so the wall-clock window scales with BPM: 0.091 measure is 91 ms at 240
/// BPM but 168 ms at 130 BPM. Earlier builds wrongly read them as seconds.
/// `cool` is the tightest, `bad` the outermost. Equality at any bound falls
/// into the worse grade / out of the window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct O2JamWindows {
    pub cool: f32,
    pub good: f32,
    pub bad: f32,
}

/// A complete, immutable judgement configuration for one play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JudgeRule {
    pub mode: JudgeMode,
    pub difficulty: JudgeDifficulty,
}

impl Default for JudgeRule {
    fn default() -> Self {
        JudgeRule { mode: JudgeMode::O2Jam, difficulty: JudgeDifficulty::Normal }
    }
}

impl JudgeRule {
    pub fn new(mode: JudgeMode, difficulty: JudgeDifficulty) -> Self {
        JudgeRule { mode, difficulty }
    }

    pub fn o2jam_windows(self) -> O2JamWindows {
        match self.difficulty {
            // 0x5020f4 / 0x5020f8 / 0x502104
            JudgeDifficulty::Easy => O2JamWindows { cool: 0.045, good: 0.0798, bad: 0.091 },
            // 0x5020fc / 0x502100 / 0x502104
            JudgeDifficulty::Normal => O2JamWindows { cool: 0.0225, good: 0.057, bad: 0.091 },
            // 0x502108 / 0x50210c / 0x502110
            JudgeDifficulty::Hard => O2JamWindows {
                cool: 0.015,
                good: 0.038,
                bad: 0.060666665,
            },
        }
    }

    pub fn mania_window(self) -> f32 {
        match self.difficulty {
            JudgeDifficulty::Easy => 0.125,   // 0x501680
            JudgeDifficulty::Normal => 0.100, // 0x501684
            JudgeDifficulty::Hard => 0.080,   // 0x501688
        }
    }

    /// Outermost window in chart measures.
    pub fn outer_window(self) -> f32 {
        match self.mode {
            JudgeMode::O2Jam => self.o2jam_windows().bad,
            JudgeMode::Mania => self.mania_window(),
        }
    }

    /// Outermost window converted to real milliseconds at the current BPM.
    /// `measure_ms` is `Chart::measure_ms_at` (240000 / BPM). Multiplying in
    /// f32 first keeps `0.1f32 * 1000.0f32 == 100.0` exact, as the exe does.
    pub fn window_ms_at(self, measure_ms: f64) -> f64 {
        (self.outer_window() * (measure_ms as f32)) as f64
    }

    /// Same window at the 240 BPM reference (1 measure = 1000 ms). Kept for
    /// the headless equivalence tests and the settings-screen readout.
    pub fn window_ms(self) -> f64 {
        self.window_ms_at(1000.0)
    }

    /// Mania base-score table, `this+0x2c + 4*grade`, grade 0..10.
    /// Grade 0 is never scored.
    pub fn base_scores(self) -> [u32; 11] {
        match self.difficulty {
            JudgeDifficulty::Easy => [0, 11, 22, 33, 44, 55, 66, 77, 88, 99, 121],
            // 0x43d406 (idx 1) / 0x43d3b1 (idx 2)：两张表此前对调了。
            JudgeDifficulty::Normal => [0, 11, 22, 33, 44, 65, 86, 107, 138, 179, 239],
            JudgeDifficulty::Hard => [0, 14, 26, 38, 50, 73, 96, 119, 158, 209, 279],
        }
    }

    /// Grade from a chart-coordinate (measure) delta. `0x455bf0` integrates
    /// the tempo segments into this value before comparing against the
    /// measure-unit windows, so this is the path used in play. `None` /
    /// `Some(0)` is grade 0: no score, no display, note not consumed. The
    /// comparison is f32, exactly like the original x87 code, so equality at
    /// a bound falls out.
    pub fn judge_chart(self, delta_chart: f32) -> Option<u32> {
        let a = delta_chart.abs();
        if !a.is_finite() {
            return None;
        }
        match self.mode {
            JudgeMode::O2Jam => {
                let w = self.o2jam_windows();
                if a < w.cool {
                    Some(3)
                } else if a < w.good {
                    Some(2)
                } else if a < w.bad {
                    Some(1)
                } else {
                    None
                }
            }
            JudgeMode::Mania => {
                let w = self.mania_window();
                if a >= w {
                    return Some(0);
                }
                // `fdivs W` then `fmull 10.0` then `fistpll` (RC=truncate).
                // Division happens FIRST in x87 extended precision; doing the
                // multiply first changes the decile boundaries (verified
                // against the original machine code under Unicorn).
                let q = ((a as f64) / (w as f64) * 10.0).trunc() as i64;
                Some((10_i64 - q).clamp(1, 10) as u32)
            }
        }
    }

    /// Single-BPM reference: convert a real millisecond delta with
    /// `measure_ms` = 240000/BPM. Kept for the headless equivalence tests and
    /// the settings-screen readout; play uses `judge_chart` after integrating
    /// the tempo segments.
    pub fn judge_at(self, delta_ms: f64, measure_ms: f64) -> Option<u32> {
        self.judge_chart((delta_ms as f32) / (measure_ms as f32))
    }

    /// Same judgement at the 240 BPM reference (1 measure = 1000 ms).
    pub fn judge(self, delta_ms: f64) -> Option<u32> {
        self.judge_at(delta_ms, 1000.0)
    }

    pub fn max_grade(self) -> u32 {
        self.mode.max_grade()
    }

    /// 游玩 HUD 与结算明细上的判定文字。直接沿用原版的英文档名：
    /// O2Jam 三档 `BAD / GOOD / COOL`，失误 `MISS`；Mania 十档
    /// `MAX 10%` … `MAX 100%`，失误 `BREAK`。
    pub fn grade_label(self, grade: u32) -> String {
        if grade == MISS {
            return match self.mode {
                JudgeMode::O2Jam => "MISS",
                JudgeMode::Mania => "BREAK",
            }
            .to_string();
        }
        if grade == 0 {
            return String::new();
        }
        match self.mode {
            JudgeMode::O2Jam => match grade {
                1 => "BAD",
                2 => "GOOD",
                3 => "COOL",
                _ => "?",
            }
            .to_string(),
            JudgeMode::Mania => format!("MAX {}%", grade * 10),
        }
    }

    /// Life capacity, `+0xc` of the scoring system (`0x4422a0` / `0x43ce80`).
    /// O2Jam scales it by judgement difficulty (0x105548: 500 / 750 / 1000);
    /// Mania's capacity is always 1000.
    pub fn life_max(self) -> i32 {
        match self.mode {
            JudgeMode::O2Jam => match self.difficulty {
                JudgeDifficulty::Easy => 500,
                JudgeDifficulty::Normal => 750,
                JudgeDifficulty::Hard => 1000,
            },
            JudgeMode::Mania => 1000,
        }
    }

    /// Life delta for a raw grade, applied through `vtable+0x3c` (0x461160:
    /// `+0x8 += arg`, then clamped to 0..max by 0x4611a0).
    ///
    /// O2Jam: COOL +2 (only +1 on Hard, `0x4428fe`), GOOD 0, BAD -5
    /// (`0x442950`), MISS -30 (`0x442860`). Mania: grade 10 +3 (`0x43cf3a`
    /// and `0x43cf58`), 7..9 +1, MISS -70 on Easy/Normal / -120 on Hard
    /// (`0x43cf9e` / `0x43cf91`).
    pub fn life_delta(self, grade: u32) -> i32 {
        match self.mode {
            JudgeMode::O2Jam => match grade {
                MISS => -30,
                3 => if self.difficulty == JudgeDifficulty::Hard { 1 } else { 2 },
                1 => -5,
                _ => 0,
            },
            JudgeMode::Mania => match grade {
                // 0x43cf9e / 0x43cf96 (MISS)、0x43cf3f (push 2)、
                // 0x43cf5d (push 1) 都走 vtable+0x3c = 0x461160。
                MISS => if self.difficulty == JudgeDifficulty::Hard { -120 } else { -70 },
                10 => 2,
                7..=9 => 1,
                _ => 0,
            },
        }
    }

    /// Coarse bucket used only for judgement colours / result rows.
    pub fn display_judgement(self, grade: u32) -> Judgement {
        if grade == MISS || grade == 0 {
            return Judgement::Miss;
        }
        match self.mode {
            JudgeMode::O2Jam => match grade {
                3 => Judgement::Perfect,
                2 => Judgement::Great,
                _ => Judgement::Good,
            },
            JudgeMode::Mania => match grade {
                9 | 10 => Judgement::Perfect,
                7 | 8 => Judgement::Great,
                4..=6 => Judgement::Good,
                _ => Judgement::Bad,
            },
        }
    }
}

/// UI-only coarse judgement (colours / labels). It is NOT the scoring grade;
/// use `JudgeRule::judge` + `ScoreBoard::apply` for the real thing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Judgement {
    Perfect,
    Great,
    Good,
    Bad,
    Miss,
}

impl Judgement {
    pub fn label(self) -> &'static str {
        match self {
            // 与原版五档一一对应：perfect / great / good / bad / miss
            Judgement::Perfect => "精准",
            Judgement::Great => "优秀",
            Judgement::Good => "良好",
            Judgement::Bad => "不良",
            Judgement::Miss => "失误",
        }
    }

    pub fn index(self) -> usize {
        match self {
            Judgement::Perfect => 0,
            Judgement::Great => 1,
            Judgement::Good => 2,
            Judgement::Bad => 3,
            Judgement::Miss => 4,
        }
    }
}

/// The score board, carrying the state the original keeps in its
/// `CScoreSystem` object. `counts[g]` is the number of grade `g` (1..10);
/// `misses` is the 0xffff MISS count.
#[derive(Debug, Clone)]
pub struct ScoreBoard {
    pub rule: JudgeRule,
    /// `+0x8` / `+0xc`: current life and its capacity. Only the survival
    /// toggle acts on it; scoring itself is unchanged.
    pub life: i32,
    pub life_max: i32,
    pub score: u64,
    pub combo: u32,
    pub max_combo: u32,
    pub counts: [u32; 11],
    pub misses: u32,
    pub judged: u32,
    pub total_points: u32,

    // O2Jam (`0x442810` / `0x4428c0` / `0x442950` / `0x442860`)
    /// +0x58: combo roll-over level, `100 + 5*level` is the GOOD unit.
    pub level: u32,
    /// +0x3c: absorbed-BAD shields earned by 14 consecutive COOLs (max 5).
    pub shield: i32,
    /// +0x44: consecutive COOL counter (reset to -1).
    pub cool_streak: i32,
    /// +0x10: true combo; -1 marks a broken chain (and is the O2Jam initial value).
    pub o2_streak: i32,
    /// +0x38: 0..50 combo gauge whose roll-over raises `level`.
    pub o2_gauge: u32,

    // Mania (`0x43cec0`)
    /// +0x10: "combo points", incremented only for grades 6..10.
    pub high_combo: u32,
    /// +0x64: sum of grades, divided by `10 * total_points` for hit rate.
    pub grade_sum: u64,
}

impl Default for ScoreBoard {
    fn default() -> Self {
        ScoreBoard {
            rule: JudgeRule::default(),
            life: JudgeRule::default().life_max(),
            life_max: JudgeRule::default().life_max(),
            score: 0,
            combo: 0,
            max_combo: 0,
            counts: [0; 11],
            misses: 0,
            judged: 0,
            total_points: 0,
            level: 0,
            shield: 0,
            cool_streak: 0,
            o2_streak: 0,
            o2_gauge: 0,
            high_combo: 0,
            grade_sum: 0,
        }
    }
}

impl ScoreBoard {
    /// +0x3c 护盾数量上限（0x4428fe 起的连续 COOL 链钳制）。
    pub const SHIELD_MAX: i32 = 5;

    pub fn with_rule(rule: JudgeRule) -> Self {
        // 原版 0x4422a0（O2Jam 的 vtable+0x04 重置）把 +0x10 combo 与
        // +0x44 cool_streak 都置为 -1；Mania 的 0x43ce80 只调 0x4610c0
        // 清零，所以只有 O2Jam 用 -1 起步。差 1 会在全连时一直保留到结算。
        let o2jam = rule.mode == JudgeMode::O2Jam;
        ScoreBoard {
            rule,
            life: rule.life_max(),
            life_max: rule.life_max(),
            o2_streak: if o2jam { -1 } else { 0 },
            cool_streak: if o2jam { -1 } else { 0 },
            ..ScoreBoard::default()
        }
    }

    /// Fraction of the life bar (0..1).
    pub fn life_ratio(&self) -> f32 {
        if self.life_max <= 0 { return 0.0; }
        (self.life as f32 / self.life_max as f32).clamp(0.0, 1.0)
    }

    /// Combo-bonus progress and its caption, using each engine's own gauge:
    /// O2Jam's `+0x38` rolls over every 50 points into `+0x58` level
    /// (`0x44282e` / `0x4428e2`), Mania's `c = min(high_combo/75, 20)` feeds
    /// `1 + 0.05c²` (`0x43cef2`).
    pub fn combo_bonus(&self) -> (f32, String) {
        match self.rule.mode {
            JudgeMode::O2Jam => (
                (self.o2_gauge as f32 / 50.0).clamp(0.0, 1.0),
                format!("Lv{}", self.level),
            ),
            JudgeMode::Mania => {
                let c = (self.high_combo / 75).min(20) as f64;
                (c as f32 / 20.0, format!("x{:.2}", 1.0 + 0.05 * c * c))
            }
        }
    }

    /// Apply a raw grade (use [`MISS`] for an expired / forced miss).
    pub fn apply(&mut self, grade: u32) {
        // A shield promotes a BAD into COOL before the original reaches the
        // life callback (0x442950 -> 0x4428c0), so use the effective grade.
        let effective = if grade == 1
            && self.rule.mode == JudgeMode::O2Jam
            && self.shield > 0
        {
            3
        } else {
            grade
        };
        self.life = (self.life + self.rule.life_delta(effective)).clamp(0, self.life_max);
        if grade == MISS {
            self.apply_miss();
            return;
        }
        if grade == 0 {
            // Original grade 0: no score, no display, note not consumed.
            return;
        }
        let g = (grade as usize).min(10);
        self.counts[g] = self.counts[g].saturating_add(1);
        self.judged = self.judged.saturating_add(1);
        match self.rule.mode {
            JudgeMode::O2Jam => self.apply_o2jam(grade),
            JudgeMode::Mania => self.apply_mania(grade),
        }
    }

    fn apply_miss(&mut self) {
        self.misses = self.misses.saturating_add(1);
        self.judged = self.judged.saturating_add(1);
        if self.rule.mode == JudgeMode::O2Jam {
            // 0x442860: score -= 10, clamped at 0.
            self.score = self.score.saturating_sub(10);
        }
        self.combo = 0;
        self.o2_streak = -1;
        self.o2_gauge = 0;
        self.level = 0;
        self.cool_streak = -1;
        self.shield = self.shield.min(Self::SHIELD_MAX);
        self.high_combo = 0;
    }

    fn apply_o2jam(&mut self, grade: u32) {
        if grade == 1 && self.shield > 0 {
            // 0x442950: a shield consumes the BAD and promotes it to COOL
            // (returns grade 3), so the recorded grade must move too.
            self.shield -= 1;
            self.counts[1] = self.counts[1].saturating_sub(1);
            self.counts[3] = self.counts[3].saturating_add(1);
            self.apply_o2jam_cool();
            return;
        }
        match grade {
            3 => self.apply_o2jam_cool(),
            2 => {
                self.score = self.score.saturating_add((100 + 5 * self.level) as u64);
                self.o2_streak += 1;
                self.o2_gauge += 1;
                self.cool_streak = -1;
                self.roll_gauge();
                self.after_o2jam();
            }
            1 => {
                self.score = self.score.saturating_add(4);
                self.o2_streak = -1;
                self.cool_streak = -1;
                self.normalize_o2jam();
                self.combo = 0;
            }
            _ => {}
        }
    }

    fn apply_o2jam_cool(&mut self) {
        self.score = self.score.saturating_add((2 * (100 + 5 * self.level)) as u64);
        self.o2_streak += 1;
        self.o2_gauge += 2;
        self.cool_streak += 1;
        if self.cool_streak >= 14 {
            self.shield = (self.shield + 1).min(Self::SHIELD_MAX);
            self.cool_streak = -1;
        }
        self.roll_gauge();
        self.after_o2jam();
    }

    fn roll_gauge(&mut self) {
        if self.o2_gauge > 50 {
            self.o2_gauge %= 50;
            self.level = self.level.saturating_add(1);
        }
    }

    /// `0x4426a0` (vtable +0x38): a negative combo resets gauge/level, then
    /// `0x461140` updates the maximum.
    fn after_o2jam(&mut self) {
        if self.o2_streak < 0 {
            self.normalize_o2jam();
            return;
        }
        self.combo = self.o2_streak as u32;
        self.max_combo = self.max_combo.max(self.combo);
    }

    fn normalize_o2jam(&mut self) {
        self.o2_gauge = 0;
        self.level = 0;
        self.o2_streak = -1;
        self.cool_streak = -1;
    }

    fn apply_mania(&mut self, grade: u32) {
        let base = self.rule.base_scores();
        let g = (grade as usize).min(10);
        // 0x43cec0: grades 6..10 call AddCombo(1).
        if grade >= 6 {
            self.high_combo = self.high_combo.saturating_add(1);
        }
        let c = (self.high_combo / 75).min(20) as f64;
        let mult = 1.0 + 0.05 * c * c;
        // 0x43cec0: ST0 = (1+0.05c²)*base[grade]，0x43cf2a `fiadd [esi+0x14]`
        // 把旧分加到同一条 x87 栈上，0x4a3e80 再整体转 int（截断）。
        // 原版 x87 精度控制为单精度（24-bit 尾数），所以整条和先按 f32
        // 量化：分数过百万后 f32 的 ULP 会把 .95 这类小数推过整数边界，
        // 与 f64 截断在长连击的带小数档位段上每次差 1 分。
        // 不是「每次命中 round 后累加」——那样每步最多多吃 1 分。
        let total = (base[g] as f64 * mult + self.score as f64) as f32;
        self.score = total as u64;
        self.grade_sum = self.grade_sum.saturating_add(grade as u64);
        self.combo = self.high_combo;
        self.max_combo = self.max_combo.max(self.high_combo);
    }

    /// Accuracy against the full chart (unjudged points count as zero).
    /// Mania: `sum(grades) / (10 * total_points)` (`0x43cf6d`).
    /// O2Jam: same shape with max grade 3.
    pub fn accuracy(&self) -> f64 {
        let points = self.total_points.max(self.judged) as f64;
        let denom = points * self.rule.max_grade() as f64;
        if denom <= 0.0 {
            return 0.0;
        }
        let sum = match self.rule.mode {
            JudgeMode::Mania => self.grade_sum as f64,
            JudgeMode::O2Jam => {
                let mut s = 0u64;
                for g in 1usize..=3 {
                    s = s.saturating_add(self.counts[g] as u64 * g as u64);
                }
                s as f64
            }
        };
        (sum / denom).clamp(0.0, 1.0)
    }

    pub fn final_accuracy(&self) -> f64 {
        self.accuracy()
    }

    /// Compatibility helper for the results screen: five coarse buckets.
    pub fn buckets(&self) -> [u32; 5] {
        let mut b = [0u32; 5];
        if self.rule.mode == JudgeMode::O2Jam {
            b[0] = self.counts[3];
            b[1] = self.counts[2];
            b[2] = self.counts[1];
            b[4] = self.misses;
        } else {
            for g in 9usize..=10 {
                b[0] += self.counts[g];
            }
            for g in 7usize..=8 {
                b[1] += self.counts[g];
            }
            for g in 4usize..=6 {
                b[2] += self.counts[g];
            }
            for g in 1usize..=3 {
                b[3] += self.counts[g];
            }
            b[4] = self.misses;
        }
        b
    }
}
