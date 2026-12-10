//! Timing windows and scoring. Kept separate from rendering so it can be
//! unit-tested without a window.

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
            Judgement::Perfect => "PERFECT",
            Judgement::Great => "GREAT",
            Judgement::Good => "GOOD",
            Judgement::Bad => "BAD",
            Judgement::Miss => "MISS",
        }
    }

    pub fn base_score(self) -> u64 {
        match self {
            Judgement::Perfect => 1000,
            Judgement::Great => 700,
            Judgement::Good => 400,
            Judgement::Bad => 100,
            Judgement::Miss => 0,
        }
    }

    pub fn accuracy_weight(self) -> f64 {
        match self {
            Judgement::Perfect => 1.0,
            Judgement::Great => 0.8,
            Judgement::Good => 0.5,
            Judgement::Bad => 0.2,
            Judgement::Miss => 0.0,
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

#[derive(Debug, Clone)]
pub struct JudgeWindows {
    pub perfect_ms: f64,
    pub great_ms: f64,
    pub good_ms: f64,
    pub bad_ms: f64,
    /// Beyond this the note is an automatic MISS.
    pub miss_ms: f64,
}

impl Default for JudgeWindows {
    fn default() -> Self {
        Self {
            perfect_ms: 45.0,
            great_ms: 90.0,
            good_ms: 135.0,
            bad_ms: 180.0,
            miss_ms: 220.0,
        }
    }
}

/// `delta_ms = now - note.time_ms`. Positive = late.
pub fn judge(delta_ms: f64, w: &JudgeWindows) -> Option<Judgement> {
    let a = delta_ms.abs();
    if a <= w.perfect_ms {
        Some(Judgement::Perfect)
    } else if a <= w.great_ms {
        Some(Judgement::Great)
    } else if a <= w.good_ms {
        Some(Judgement::Good)
    } else if a <= w.bad_ms {
        Some(Judgement::Bad)
    } else {
        None
    }
}

#[derive(Debug, Clone, Default)]
pub struct ScoreBoard {
    pub score: u64,
    pub combo: u32,
    pub max_combo: u32,
    pub counts: [u32; 5],
    pub judged: u32,
    pub total_points: u32,
}

impl ScoreBoard {
    pub fn apply(&mut self, j: Judgement) {
        self.counts[j.index()] += 1;
        self.judged += 1;
        if j == Judgement::Miss {
            self.combo = 0;
        } else {
            self.combo += 1;
            self.max_combo = self.max_combo.max(self.combo);
            self.score += j.base_score() + (self.combo.min(100) as u64) * 2;
        }
    }

    /// Weighted accuracy over judged points.
    pub fn accuracy(&self) -> f64 {
        if self.judged == 0 {
            return 0.0;
        }
        let mut sum = 0.0;
        for (i, &c) in self.counts.iter().enumerate() {
            let j = match i {
                0 => Judgement::Perfect,
                1 => Judgement::Great,
                2 => Judgement::Good,
                3 => Judgement::Bad,
                _ => Judgement::Miss,
            };
            sum += c as f64 * j.accuracy_weight();
        }
        sum / self.judged as f64
    }

    /// Accuracy against the full chart (unjudged notes count as 0).
    pub fn final_accuracy(&self) -> f64 {
        let denom = self.total_points.max(self.judged);
        if denom == 0 {
            return 0.0;
        }
        self.accuracy() * self.judged as f64 / denom as f64
    }
}
