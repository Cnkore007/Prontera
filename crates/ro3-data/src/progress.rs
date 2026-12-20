//! Level, EXP and stat points, as the client's own tables define them.
//!
//! Ported from `server/Game/Character/CharacterService.Progression.cs` and
//! `CharacterService.LevelRules.cs`: `BaseLvConfig` gives the EXP a level needs and the
//! stat points a level grants, `BasePointConfig` gives the cost of reaching a stat value,
//! `JobLvConfig` gives job EXP needs and the job level cap of a career's rank, and
//! `BaseLvLimitConfig` gives the day-based base level cap (`10000 + server day`).
//!
//! The starting allocation is 48 points and every stat starts at 1, cap 99
//! (`CharacterService.StartingStatPoints`/`MaxStat`).

use crate::{int, GameData};

/// Stat points every role starts with (`CharacterService.StartingStatPoints`).
pub const STARTING_STAT_POINTS: i64 = 48;

/// Highest value one of the six allocated stats may reach (`CharacterService.MaxStat`).
pub const MAX_STAT: i32 = 99;
/// Defensive upper bound for table-driven base levels and loops.
pub const MAX_BASE_LEVEL: i32 = 10_000;
/// Defensive upper bound for job levels and free-level loops.
pub const MAX_JOB_LEVEL: i32 = 100;

/// A role's progression inside its levels: base level and EXP, job level and EXP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub level: i32,
    pub exp: i64,
    pub job_level: i32,
    pub job_exp: i64,
}

impl GameData {
    /// 1-based day since the server opened. Before opening time this is day 0.
    /// This is the same day basis used by task, award and function-open conditions.
    pub fn server_day(open_time_secs: u64, now_secs: u64) -> i64 {
        (i128::from(now_secs) - i128::from(open_time_secs))
            .div_euclid(86_400)
            .saturating_add(1)
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    }

    /// Base level cap for a 1-based server day (`BaseLvLimitConfig[10000 + day]._iBaseLimit`).
    /// A missing/invalid row returns 0, so an unconfigured day fails closed rather than
    /// silently granting the highest level in the table.
    pub fn base_level_limit_on_day(&self, day: i64) -> i32 {
        self.row("BaseLvLimitConfig", 10_000_i64.saturating_add(day))
            .map(|row| int(row, "_iBaseLimit") as i32)
            .unwrap_or(0)
            .clamp(0, MAX_BASE_LEVEL)
    }

    /// EXP needed to leave `level` (`BaseLvConfig._iBaseExp`); 0 when the row is absent.
    pub fn base_exp_need(&self, level: i32) -> i64 {
        self.row("BaseLvConfig", i64::from(level))
            .map(|row| int(row, "_iBaseExp"))
            .unwrap_or(0)
    }

    /// All stat points a role has earned at `level`: the starting 48, the per-level
    /// `BaseLvConfig._iStatusPoint` of every level reached, and GM extras
    /// (`CharacterService.TotalPoints`).
    pub fn total_stat_points(&self, level: i32, bonus_points: i32) -> i64 {
        let mut total = STARTING_STAT_POINTS + i64::from(bonus_points);
        for reached in 2..=level.clamp(1, MAX_BASE_LEVEL) {
            if let Some(row) = self.row("BaseLvConfig", i64::from(reached)) {
                total = total.saturating_add(int(row, "_iStatusPoint"));
            }
        }
        total
    }

    /// Points spent raising one stat from 1 to `value` (`BasePointConfig`: the cost of
    /// reaching each value, summed; `CharacterService.StatCost`).
    pub fn stat_cost(&self, value: i32) -> i64 {
        let mut cost = 0_i64;
        for step in 2..=value.clamp(1, MAX_STAT) {
            if let Some(row) = self.row("BasePointConfig", i64::from(step)) {
                cost = cost.saturating_add(int(row, "_iStatusPoint"));
            }
        }
        cost
    }

    /// Points spent by six allocated values.
    pub fn stat_plan_used(&self, stats: &[i32; 6]) -> i64 {
        stats.iter().fold(0_i64, |total, value| {
            total.saturating_add(self.stat_cost(*value))
        })
    }

    /// `JobConfig._iJobRank`, at least 1 (`CharacterService.JobRank`).
    pub fn job_rank(&self, career: i32) -> i32 {
        self.row("JobConfig", i64::from(career))
            .map(|row| int(row, "_iJobRank") as i32)
            .unwrap_or(1)
            .clamp(1, 10)
    }

    /// A career's job level cap: `JobLvConfig[rank * 100 + 1]._iMaxJobLv`, else 10
    /// (`CharacterService.MaxJobLevel`).
    pub fn max_job_level(&self, career: i32) -> i32 {
        let key = i64::from(self.job_rank(career)).saturating_mul(100) + 1;
        self.row("JobLvConfig", key)
            .map(|row| int(row, "_iMaxJobLv") as i32)
            .unwrap_or(10)
            .clamp(1, MAX_JOB_LEVEL)
    }

    /// Job EXP needed to leave `job_level` (`JobLvConfig[rank * 100 + job_level]._iJobeExp`).
    pub fn job_exp_need(&self, career: i32, job_level: i32) -> i64 {
        let key = i64::from(self.job_rank(career))
            .saturating_mul(100)
            .saturating_add(i64::from(job_level));
        self.row("JobLvConfig", key)
            .map(|row| int(row, "_iJobeExp"))
            .unwrap_or(0)
    }

    /// Adds base and job EXP, levelling up through the tables on the given server day
    /// (`CharacterService.ApplyExp`). Base EXP past the daily cap is dropped. Job levels
    /// that need no EXP are passed through first and remain independent of the base cap.
    pub fn apply_exp_on_day(
        &self,
        career: i32,
        mut progress: Progress,
        base_exp: i64,
        job_exp: i64,
        day: i64,
    ) -> Progress {
        let max_level = self.base_level_limit_on_day(day);
        progress.level = progress.level.clamp(1, MAX_BASE_LEVEL);
        progress.job_level = progress.job_level.clamp(1, MAX_JOB_LEVEL);
        progress.exp = progress.exp.saturating_add(base_exp.max(0));
        loop {
            let need = self.base_exp_need(progress.level);
            if progress.level >= max_level || need <= 0 || progress.exp < need {
                break;
            }
            progress.exp -= need;
            progress.level += 1;
        }
        if progress.level >= max_level {
            progress.exp = 0;
        }
        let max_job = self.max_job_level(career);
        progress.job_exp = progress.job_exp.saturating_add(job_exp.max(0));
        while progress.job_level < max_job && self.job_exp_need(career, progress.job_level) == 0 {
            progress.job_level += 1;
        }
        loop {
            let need = self.job_exp_need(career, progress.job_level);
            if progress.job_level >= max_job || need <= 0 || progress.job_exp < need {
                break;
            }
            progress.job_exp -= need;
            progress.job_level += 1;
        }
        if progress.job_level >= max_job {
            progress.job_exp = progress
                .job_exp
                .min(self.job_exp_need(career, progress.job_level).max(0));
        }
        progress
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::Path;

    fn write(path: &Path, value: &serde_json::Value) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
    }

    fn data() -> GameData {
        let root = std::env::temp_dir().join(format!(
            "ro3-progress-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        write(
            &root.join("config/BaseLvLimitConfig.json"),
            &json!({
                "10001": {"_iID": 10001, "_iDay": 1, "_iBaseLimit": 39},
                "10002": {"_iID": 10002, "_iDay": 2, "_iBaseLimit": 50},
                "10036": {"_iID": 10036, "_iDay": 36, "_iBaseLimit": 99}
            }),
        );
        write(
            &root.join("config/BaseLvConfig.json"),
            &json!({
                "1": {"_iID": 1, "_iBaseExp": 0, "_iStatusPoint": 0},
                "2": {"_iID": 2, "_iBaseExp": 100, "_iStatusPoint": 3},
                "3": {"_iID": 3, "_iBaseExp": 250, "_iStatusPoint": 3},
                "4": {"_iID": 4, "_iBaseExp": 0, "_iStatusPoint": 3},
                "38": {"_iID": 38, "_iBaseExp": 10, "_iStatusPoint": 3},
                "39": {"_iID": 39, "_iBaseExp": 10, "_iStatusPoint": 3},
                "40": {"_iID": 40, "_iBaseExp": 10, "_iStatusPoint": 3},
                "41": {"_iID": 41, "_iBaseExp": 10, "_iStatusPoint": 3}
            }),
        );
        write(
            &root.join("config/BasePointConfig.json"),
            &json!({
                "2": {"_iID": 2, "_iStatusPoint": 2},
                "3": {"_iID": 3, "_iStatusPoint": 4},
                "4": {"_iID": 4, "_iStatusPoint": 6}
            }),
        );
        write(
            &root.join("config/JobConfig.json"),
            &json!({"1000": {"_iID": 1000, "_iJobRank": 2}}),
        );
        write(
            &root.join("config/JobLvConfig.json"),
            &json!({
                "201": {"_iID": 201, "_iMaxJobLv": 3, "_iJobeExp": 0},
                "202": {"_iID": 202, "_iJobeExp": 50},
                "203": {"_iID": 203, "_iJobeExp": 0}
            }),
        );
        GameData::load(&root)
    }

    #[test]
    fn level_cap_comes_from_the_current_server_day() {
        let data = data();
        assert_eq!(data.base_level_limit_on_day(1), 39);
        assert_eq!(data.base_level_limit_on_day(2), 50);
        assert_eq!(data.base_level_limit_on_day(3), 0);
        assert_eq!(GameData::server_day(1_000, 1_000), 1);
        assert_eq!(GameData::server_day(1_000, 87_399), 1);
        assert_eq!(GameData::server_day(1_000, 87_400), 2);
        assert_eq!(GameData::server_day(1_000, 999), 0);
    }

    #[test]
    fn daily_cap_drops_base_overflow_but_keeps_job_progression() {
        let data = data();
        let progress = Progress {
            level: 38,
            exp: 5,
            job_level: 2,
            job_exp: 0,
        };
        let capped = data.apply_exp_on_day(1000, progress, 1_000, 60, 1);
        assert_eq!(capped.level, 39);
        assert_eq!(capped.exp, 0);
        assert_eq!(capped.job_level, 3);

        let next_day = data.apply_exp_on_day(1000, capped, 25, 0, 2);
        assert_eq!(next_day.level, 41);
        assert_eq!(next_day.exp, 5);

        let missing_day = data.apply_exp_on_day(1000, next_day, 100, 0, 3);
        assert_eq!(
            missing_day.level, 41,
            "a missing cap must not demote a role"
        );
        assert_eq!(missing_day.exp, 0);
    }

    #[test]
    fn exp_needs_and_stat_points_follow_the_level_tables() {
        let data = data();
        assert_eq!(data.base_exp_need(2), 100);
        assert_eq!(data.base_exp_need(9), 0);
        assert_eq!(data.total_stat_points(1, 0), STARTING_STAT_POINTS);
        // Levels 2 and 3 grant 3 points each.
        assert_eq!(data.total_stat_points(3, 4), STARTING_STAT_POINTS + 6 + 4);
    }

    #[test]
    fn stat_cost_sums_every_step() {
        let data = data();
        assert_eq!(data.stat_cost(1), 0);
        assert_eq!(data.stat_cost(2), 2);
        assert_eq!(data.stat_cost(4), 12);
        assert_eq!(data.stat_plan_used(&[4, 1, 1, 1, 1, 1]), 12);
    }

    #[test]
    fn job_levels_use_the_rank_row_and_skip_free_levels() {
        let data = data();
        assert_eq!(data.job_rank(1000), 2);
        assert_eq!(data.max_job_level(1000), 3);
        assert_eq!(data.job_exp_need(1000, 2), 50);
        let mut progress = Progress {
            level: 2,
            exp: 0,
            job_level: 1,
            job_exp: 0,
        };
        // 100 base EXP: level 2 -> 3 (100), 3 -> 4 needs 250 of which 0 is left.
        progress = data.apply_exp_on_day(1000, progress, 100, 60, 1);
        assert_eq!(progress.level, 3);
        assert_eq!(progress.exp, 0);
        // Job level 1 needs no EXP, so it passes to 2 and 60 covers level 2's 50: level 3,
        // the cap, clamps the rest to its own zero need.
        assert_eq!(progress.job_level, 3);
        assert_eq!(progress.job_exp, 0);
        progress = data.apply_exp_on_day(1000, progress, 250, 0, 1);
        assert_eq!(progress.level, 4);
    }

    #[test]
    fn malformed_level_caps_and_free_level_loops_are_bounded() {
        let root = std::env::temp_dir().join(format!(
            "ro3-progress-bounds-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        write(
            &root.join("config/BaseLvLimitConfig.json"),
            &json!({"10001": {"_iID": 10001, "_iBaseLimit": i32::MAX}}),
        );
        write(
            &root.join("config/JobLvConfig.json"),
            &json!({"101": {"_iID": 101, "_iMaxJobLv": i32::MAX, "_iJobeExp": 0}}),
        );
        let data = GameData::load(&root);
        assert_eq!(data.base_level_limit_on_day(1), MAX_BASE_LEVEL);
        assert_eq!(data.max_job_level(1000), MAX_JOB_LEVEL);
        let progress = data.apply_exp_on_day(
            1000,
            Progress {
                level: i32::MAX,
                exp: 0,
                job_level: i32::MAX,
                job_exp: 0,
            },
            0,
            0,
            1,
        );
        assert_eq!(progress.level, MAX_BASE_LEVEL);
        assert_eq!(progress.job_level, MAX_JOB_LEVEL);
        assert_eq!(data.total_stat_points(i32::MAX, 0), STARTING_STAT_POINTS);
        assert_eq!(data.stat_cost(i32::MAX), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn missing_limit_rows_fail_closed_without_blocking_job_exp() {
        // Without a limit row, base EXP cannot level the role; job EXP still can.
        let root = std::env::temp_dir().join(format!(
            "ro3-progress-cap-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        write(
            &root.join("config/BaseLvConfig.json"),
            &json!({
                "1": {"_iID": 1, "_iBaseExp": 100, "_iStatusPoint": 0},
                "2": {"_iID": 2, "_iBaseExp": 100, "_iStatusPoint": 3},
                "3": {"_iID": 3, "_iBaseExp": 250, "_iStatusPoint": 3},
                "4": {"_iID": 4, "_iBaseExp": 0, "_iStatusPoint": 3}
            }),
        );
        write(
            &root.join("config/JobLvConfig.json"),
            &json!({
                "101": {"_iID": 101, "_iMaxJobLv": 3, "_iJobeExp": 0},
                "102": {"_iID": 102, "_iJobeExp": 50},
                "103": {"_iID": 103, "_iJobeExp": 0}
            }),
        );
        let data = GameData::load(&root);
        assert_eq!(data.base_level_limit_on_day(1), 0);
        let progress = Progress {
            level: 2,
            exp: 0,
            job_level: 1,
            job_exp: 0,
        };
        let progress = data.apply_exp_on_day(1000, progress, 1_000, 1_000, 1);
        assert_eq!(progress.level, 2);
        assert_eq!(progress.exp, 0);
        assert_eq!(progress.job_level, 3);
        assert_eq!(progress.job_exp, 0);
    }
}
