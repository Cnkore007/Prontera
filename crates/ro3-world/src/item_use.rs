//! Item use-count limits (`ItemConfig._kUseTimes`) and their 5009 projection.

use std::collections::BTreeMap;

use ro3_data::GameData;
use ro3_proto::romsg::DbItemsInfo;

pub const STAMP_KEY: i32 = 0;
pub const ERROR_USE_TIMES: i32 = 157;

fn game_day(now_secs: i64, offset: i64) -> i64 {
    now_secs
        .saturating_add(offset)
        .saturating_sub(5 * 3600)
        .div_euclid(86_400)
}

fn rule(row: &serde_json::Value) -> Option<(i32, i32)> {
    let values = row.get("_kUseTimes")?.as_array()?;
    let period = values.first()?.as_i64()?;
    let limit = values.get(1)?.as_i64()?;
    match period {
        1..=3 => Some((period as i32, limit.clamp(0, i32::MAX as i64) as i32)),
        _ => None,
    }
}

fn week_start(day: i64) -> i64 {
    day.saturating_sub((day.saturating_add(3)).rem_euclid(7))
}

/// Civil year and month for a day count relative to 1970-01-01.
fn civil_month(day: i64) -> (i64, i64) {
    let z = day.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    (year, month)
}

fn same_period(period: i32, written: i64, today: i64) -> bool {
    match period {
        1 => written == today,
        2 => week_start(written) == week_start(today),
        3 => civil_month(written) == civil_month(today),
        _ => false,
    }
}

/// Counts still valid for the current game day/week/month.
pub fn current(
    data: &GameData,
    stored: &DbItemsInfo,
    now_secs: i64,
    offset: i64,
) -> BTreeMap<i32, i32> {
    let Some(stamp) = stored.use_times.get(&STAMP_KEY).copied() else {
        return BTreeMap::new();
    };
    let today = game_day(now_secs, offset);
    let mut counts = BTreeMap::new();
    for (entry, used) in &stored.use_times {
        if *entry == STAMP_KEY || *used <= 0 {
            continue;
        }
        let Some(row) = data.row("ItemConfig", i64::from(*entry)) else {
            continue;
        };
        if let Some((period, _)) = rule(row) {
            if same_period(period, i64::from(stamp), today) {
                counts.insert(*entry, *used);
            }
        }
    }
    counts
}

/// Client-facing 5009 counts. The internal stamp key stays in storage only.
pub fn projection(
    data: &GameData,
    stored: &DbItemsInfo,
    now_secs: i64,
    offset: i64,
) -> DbItemsInfo {
    let mut projected = DbItemsInfo::default();
    for (entry, used) in current(data, stored, now_secs, offset) {
        projected.use_times.insert(entry, used);
    }
    projected
}

pub fn check(
    data: &GameData,
    stored: &DbItemsInfo,
    row: &serde_json::Value,
    entry: i32,
    count: i32,
    now_secs: i64,
    offset: i64,
) -> i32 {
    let Some((_, limit)) = rule(row) else {
        return 0;
    };
    let used = current(data, stored, now_secs, offset)
        .get(&entry)
        .copied()
        .unwrap_or(0);
    if i64::from(used).saturating_add(i64::from(count)) > i64::from(limit) {
        ERROR_USE_TIMES
    } else {
        0
    }
}

/// Stages `count` more uses, dropping expired period rows and stamping the game day.
pub fn stage(
    data: &GameData,
    stored: &mut DbItemsInfo,
    row: &serde_json::Value,
    entry: i32,
    count: i32,
    now_secs: i64,
    offset: i64,
) {
    if rule(row).is_none() {
        return;
    }
    let today = game_day(now_secs, offset);
    let mut counts = current(data, stored, now_secs, offset);
    let used = counts.entry(entry).or_default();
    *used = used.saturating_add(count.max(0));
    stored.use_times.clear();
    for (entry, used) in counts {
        if used > 0 {
            stored.use_times.insert(entry, used);
        }
    }
    stored
        .use_times
        .insert(STAMP_KEY, today.clamp(0, i32::MAX as i64) as i32);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn data(value: serde_json::Value) -> GameData {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("ro3-use-times-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(dir.join("config")).unwrap();
        std::fs::write(
            dir.join("config/ItemConfig.json"),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
        GameData::load(dir)
    }

    #[test]
    fn daily_weekly_and_monthly_limits_roll_on_their_own_boundaries() {
        let data = data(json!({
            "1": {"_iID": 1, "_kUseTimes": [1, 2]},
            "2": {"_iID": 2, "_kUseTimes": [2, 5]},
            "3": {"_iID": 3, "_kUseTimes": [3, 7]}
        }));
        let day = 20_000_i64;
        let now = day * 86_400 + 6 * 3600;
        let mut stored = DbItemsInfo::default();
        for entry in [1_i32, 2, 3] {
            let row = data.row("ItemConfig", i64::from(entry)).unwrap();
            assert_eq!(check(&data, &stored, row, entry, 1, now, 0), 0);
            stage(&data, &mut stored, row, entry, 1, now, 0);
            assert_eq!(check(&data, &stored, row, entry, 1, now, 0), 0);
        }
        assert_eq!(
            check(
                &data,
                &stored,
                data.row("ItemConfig", 1).unwrap(),
                1,
                2,
                now,
                0
            ),
            ERROR_USE_TIMES
        );
        assert_eq!(current(&data, &stored, now + 86_400, 0).len(), 2);
        assert_eq!(
            check(
                &data,
                &stored,
                data.row("ItemConfig", 2).unwrap(),
                2,
                1,
                now + 86_400,
                0
            ),
            0
        );
        assert_eq!(
            check(
                &data,
                &stored,
                data.row("ItemConfig", 3).unwrap(),
                3,
                1,
                now + 86_400,
                0
            ),
            0
        );
    }

    #[test]
    fn projection_hides_expired_counts_and_the_internal_stamp() {
        let data = data(json!({"1": {"_iID": 1, "_kUseTimes": [1, 2]}}));
        let row = data.row("ItemConfig", 1).unwrap();
        let mut stored = DbItemsInfo::default();
        let now = 20_000 * 86_400 + 6 * 3600;
        stage(&data, &mut stored, row, 1, 1, now, 0);
        let projected = projection(&data, &stored, now, 0);
        assert_eq!(projected.use_times.get(&1), Some(&1));
        assert!(!projected.use_times.contains_key(&STAMP_KEY));
        let next_day = projection(&data, &stored, now + 86_400, 0);
        assert!(next_day.use_times.is_empty());
    }

    #[test]
    fn stage_uses_the_realm_five_o_clock_day() {
        let data = data(json!({"1": {"_iID": 1, "_kUseTimes": [1, 1]}}));
        let row = data.row("ItemConfig", 1).unwrap();
        let mut stored = DbItemsInfo::default();
        let before = 20_000 * 86_400 + 5 * 3600 - 1;
        let after = before + 1;
        stage(&data, &mut stored, row, 1, 1, before, 0);
        assert_eq!(check(&data, &stored, row, 1, 1, after, 0), 0);
    }
}
