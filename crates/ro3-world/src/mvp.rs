//! Basic MVP identity and killing-blow awards. Authored spawn groups own refresh;
//! team/rare/ranking awards and offline obligations remain out of scope.

use rand::Rng;
use ro3_data::GameData;
use ro3_proto::romsg::MvpPlayerInfo;

/// Resets the four MVP counters at the realm-local 05:00 boundary.
pub fn rollover_counters(info: &mut MvpPlayerInfo, now_ms: u64, utc_offset_seconds: i64) {
    let local_now = now_ms as i64 / 1000 + utc_offset_seconds;
    let day_start =
        (local_now - 5 * 3600).div_euclid(86_400) * 86_400 + 5 * 3600 - utc_offset_seconds;
    if info.last_time < day_start.saturating_mul(1000) {
        info.first_num = 0;
        info.end_num = 0;
        info.join_num = 0;
        info.team_num = 0;
        info.last_time = now_ms as i64;
    }
}

/// The killing-blow award cap is three per local day; the fourth and later kills still
/// publish MVP notifications, but give no End award.
pub fn take_end_award(info: &mut MvpPlayerInfo) -> bool {
    if info.end_num >= 3 {
        return false;
    }
    info.end_num += 1;
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Marker {
    pub cfg_id: i64,
    pub last_award: i64,
    pub ui_level: i32,
}

pub(crate) fn marker(data: &GameData, npc_id: i32) -> Option<Marker> {
    data.table("MVPConfig")
        .values()
        .filter(|row| int(row, "_iNPCID") == i64::from(npc_id))
        .min_by_key(|row| int(row, "_iID"))
        .and_then(|row| {
            let npc = data.row("NPCConfig", i64::from(npc_id))?;
            let cfg_id = int(row, "_iID");
            (cfg_id > 0).then_some(Marker {
                cfg_id,
                last_award: int(row, "_iLastDamageAward"),
                ui_level: (int(npc, "_iLevel") + int(row, "_iLevelDiff")) as i32,
            })
        })
}

/// Resolves the killing-blow award. Bound grants are rejected rather than silently
/// becoming tradeable; the caller keeps ordinary kill rewards unchanged.
pub(crate) fn last_awards(
    data: &GameData,
    marker: Marker,
    level: i32,
    career: i32,
    open_day: i32,
    rng: &mut impl Rng,
) -> Option<Vec<crate::awards::Grant>> {
    if marker.last_award <= 0 {
        return Some(Vec::new());
    }
    let plan =
        crate::awards::resolve(data, marker.last_award, level, career, open_day, rng).ok()?;
    if plan
        .grants
        .iter()
        .any(|grant| grant.bind != 0 || grant.entry == 101)
    {
        return None;
    }
    Some(plan.grants)
}

fn int(row: &serde_json::Value, field: &str) -> i64 {
    ro3_data::int(row, field)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn end_award_is_capped_and_rolls_over_at_five() {
        let mut info = MvpPlayerInfo {
            player_id: 1,
            last_time: 1,
            ..Default::default()
        };
        assert!(take_end_award(&mut info));
        assert!(take_end_award(&mut info));
        assert!(take_end_award(&mut info));
        assert!(!take_end_award(&mut info));
        assert_eq!(info.end_num, 3);
        let now = 1_800_000_000_000;
        rollover_counters(&mut info, now, 0);
        assert_eq!(info.end_num, 0);
        assert_eq!(info.last_time, now as i64);
        assert!(take_end_award(&mut info));
    }

    #[test]
    fn mvp_marker_uses_npc_level_plus_ui_offset() {
        let root = std::env::temp_dir().join(format!("ro3-mvp-{}", std::process::id()));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/NPCConfig.json"),
            br#"{"1":{"_iID":1,"_iLevel":40}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/MVPConfig.json"),
            br#"{"9":{"_iID":9,"_iNPCID":1,"_iLevelDiff":5,"_iLastDamageAward":88}}"#,
        )
        .unwrap();
        let data = GameData::load(&root);
        assert_eq!(
            marker(&data, 1),
            Some(Marker {
                cfg_id: 9,
                last_award: 88,
                ui_level: 45
            })
        );
        assert_eq!(marker(&data, 2), None);
        let _ = std::fs::remove_dir_all(root);
    }
}
