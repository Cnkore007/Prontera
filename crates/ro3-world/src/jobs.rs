//! Job advancement rules (`CharacterService.TransformJobError`).

use ro3_data::{int, GameData};

pub const ERROR_JOB_NOT_EXIST: i32 = 2051;
pub const ERROR_JOB_CANNOT_ADVANCE: i32 = 2054;
pub const ERROR_JOB_BASE_LEVEL: i32 = 2058;
pub const ERROR_JOB_JOB_LEVEL: i32 = 2059;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobTransform {
    pub job_level: i32,
}

/// Validates the direct-parent transform chain and returns the new job level after
/// skipping zero-EXP rows. Rank thresholds and error mappings are upstream-inferred.
pub fn plan(
    data: &GameData,
    current_career: i32,
    target_career: i32,
    sex: i32,
    base_level: i32,
    job_level: i32,
) -> Result<JobTransform, i32> {
    let Some(row) = data.row("JobConfig", i64::from(target_career)) else {
        return Err(ERROR_JOB_NOT_EXIST);
    };
    if int(row, "_iParentId") != i64::from(current_career) || int(row, "_iNotTransformJob") != 1 {
        return Err(ERROR_JOB_CANNOT_ADVANCE);
    }
    let gender_limit = int(row, "_iGenderLimit") as i32;
    if gender_limit != 0 && sex != 0 && sex != gender_limit {
        return Err(ERROR_JOB_CANNOT_ADVANCE);
    }
    let rank = data.job_rank(target_career);
    let minimum = match rank {
        2 => Some((10, 10)),
        3 => Some((30, 40)),
        4 => Some((40, 40)),
        5 => Some((50, 40)),
        _ => None,
    };
    if let Some((base, job)) = minimum {
        if base_level < base {
            return Err(ERROR_JOB_BASE_LEVEL);
        }
        if job_level < job {
            return Err(ERROR_JOB_JOB_LEVEL);
        }
    }
    let max_job = data.max_job_level(target_career);
    let mut next_job_level = 1;
    while next_job_level < max_job && data.job_exp_need(target_career, next_job_level) == 0 {
        next_job_level += 1;
    }
    Ok(JobTransform {
        job_level: next_job_level,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn data() -> GameData {
        let root = std::env::temp_dir().join(format!(
            "ro3-jobs-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        let tables = json!({
            "JobConfig": {
                "1000": {"_iID": 1000, "_iJobRank": 1},
                "1001": {"_iID": 1001, "_iParentId": 1000, "_iNotTransformJob": 1, "_iJobRank": 2, "_iGenderLimit": 1},
                "1002": {"_iID": 1002, "_iParentId": 1000, "_iNotTransformJob": 1, "_iJobRank": 2},
                "1003": {"_iID": 1003, "_iParentId": 1001, "_iNotTransformJob": 1, "_iJobRank": 3},
                "1004": {"_iID": 1004, "_iParentId": 1003, "_iNotTransformJob": 1, "_iJobRank": 4},
                "1005": {"_iID": 1005, "_iParentId": 1004, "_iNotTransformJob": 0, "_iJobRank": 5},
                "2000": {"_iID": 2000, "_iParentId": 1000, "_iNotTransformJob": 1, "_iJobRank": 6}
            },
            "JobLvConfig": {
                "201": {"_iID": 201, "_iMaxJobLv": 50},
                "202": {"_iID": 202, "_iJobeExp": 0},
                "203": {"_iID": 203, "_iJobeExp": 100},
                "301": {"_iID": 301, "_iMaxJobLv": 50},
                "302": {"_iID": 302, "_iJobeExp": 100}
            }
        });
        for (name, rows) in tables.as_object().unwrap() {
            std::fs::write(
                root.join("config").join(format!("{name}.json")),
                serde_json::to_vec(rows).unwrap(),
            )
            .unwrap();
        }
        GameData::load(&root)
    }

    #[test]
    fn transform_checks_existence_parent_flag_and_gender_in_order() {
        let data = data();
        assert_eq!(plan(&data, 1000, 9999, 1, 99, 99), Err(ERROR_JOB_NOT_EXIST));
        assert_eq!(
            plan(&data, 1000, 1003, 1, 99, 99),
            Err(ERROR_JOB_CANNOT_ADVANCE)
        );
        assert_eq!(
            plan(&data, 1004, 1005, 1, 99, 99),
            Err(ERROR_JOB_CANNOT_ADVANCE)
        );
        assert_eq!(
            plan(&data, 1000, 1001, 2, 99, 99),
            Err(ERROR_JOB_CANNOT_ADVANCE)
        );
        assert!(plan(&data, 1000, 1001, 0, 10, 10).is_ok());
    }

    #[test]
    fn transform_enforces_each_rank_threshold() {
        let data = data();
        assert_eq!(plan(&data, 1000, 1002, 1, 9, 10), Err(ERROR_JOB_BASE_LEVEL));
        assert_eq!(plan(&data, 1000, 1002, 1, 10, 9), Err(ERROR_JOB_JOB_LEVEL));
        assert_eq!(
            plan(&data, 1001, 1003, 1, 29, 40),
            Err(ERROR_JOB_BASE_LEVEL)
        );
        assert_eq!(plan(&data, 1001, 1003, 1, 30, 39), Err(ERROR_JOB_JOB_LEVEL));
        assert!(plan(&data, 1001, 1003, 1, 30, 40).is_ok());
        assert!(plan(&data, 1003, 1004, 1, 40, 40).is_ok());
        assert!(plan(&data, 1000, 2000, 1, 1, 1).is_ok());
    }

    #[test]
    fn successful_transform_starts_at_one_and_skips_only_free_levels() {
        let data = data();
        assert_eq!(
            plan(&data, 1000, 1002, 1, 10, 10),
            Ok(JobTransform { job_level: 3 })
        );
        assert_eq!(
            plan(&data, 1001, 1003, 1, 30, 40),
            Ok(JobTransform { job_level: 2 })
        );
    }
}
