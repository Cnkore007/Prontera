//! MVP identity, daily counters and the shared weekly reward banks.
//!
//! Authored spawn groups own refresh; team/rare/ranking awards and offline obligations
//! remain out of scope. The bank projection follows upstream `MvpService.Banks.cs`:
//! both `PublicParamConfig` caps must be positive, a new bank starts with today's
//! remaining daily counts, and each missed 05:00 game day refills the original daily
//! amount up to the cap. Spending uses the bank before today's legacy counter.

use rand::Rng;
use ro3_data::{int, int_value, GameData};
use ro3_db::MvpInfo;
use ro3_proto::romsg::{MvpAwardType, MvpPlayerInfo};

/// Resets the four MVP counters at the realm-local 05:00 boundary.
pub fn rollover_counters(info: &mut MvpPlayerInfo, now_ms: u64, utc_offset_seconds: i64) {
    let _ = project_counters(info, now_ms, utc_offset_seconds, None, None);
}

/// The killing-blow award cap is three per local day in legacy data. With an
/// initialized bank, the shared bank is authoritative instead.
pub fn take_end_award(info: &mut MvpPlayerInfo) -> bool {
    spend_end(info)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BankConfig {
    pub join_cap: i64,
    pub side_cap: i64,
}

impl BankConfig {
    pub(crate) fn from_data(data: &GameData) -> Option<Self> {
        let params = data.table("PublicParamConfig");
        let join_cap = params
            .get("MvpJoinBankCap")
            .and_then(int_value)
            .unwrap_or(0);
        let side_cap = params
            .get("MvpSideBankCap")
            .and_then(int_value)
            .unwrap_or(0);
        (join_cap > 0 && side_cap > 0).then_some(Self { join_cap, side_cap })
    }

    pub(crate) fn cap(self, award: MvpAwardType) -> i64 {
        match award {
            MvpAwardType::Join => self.join_cap,
            MvpAwardType::First | MvpAwardType::End | MvpAwardType::Team => self.side_cap,
            _ => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Marker {
    pub cfg_id: i64,
    pub last_award: i64,
    pub ui_level: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Brief {
    pub cfg_id: i64,
    pub refresh_seconds: i64,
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

pub(crate) fn from_stored(stored: MvpInfo) -> MvpPlayerInfo {
    MvpPlayerInfo {
        player_id: stored.player_id,
        first_num: stored.first_num,
        end_num: stored.end_num,
        join_num: stored.join_num,
        team_num: stored.team_num,
        last_time: stored.last_time,
        join_remain: stored.join_remain.unwrap_or(0),
        team_remain: stored.team_remain.unwrap_or(0),
        first_remain: stored.first_remain.unwrap_or(0),
        last_remain: stored.last_remain.unwrap_or(0),
        mvp_bank_initialized: stored.join_remain.is_some(),
        ..Default::default()
    }
}

pub(crate) fn to_stored(info: MvpPlayerInfo) -> MvpInfo {
    let bank = info.mvp_bank_initialized;
    MvpInfo {
        player_id: info.player_id,
        first_num: info.first_num,
        end_num: info.end_num,
        join_num: info.join_num,
        team_num: info.team_num,
        last_time: info.last_time,
        join_remain: bank.then_some(info.join_remain),
        team_remain: bank.then_some(info.team_remain),
        first_remain: bank.then_some(info.first_remain),
        last_remain: bank.then_some(info.last_remain),
    }
}

pub(crate) fn stored_bank(stored: MvpInfo) -> Option<[i64; 4]> {
    stored.join_remain.map(|join| {
        [
            join,
            stored.team_remain.unwrap_or(0),
            stored.first_remain.unwrap_or(0),
            stored.last_remain.unwrap_or(0),
        ]
    })
}

pub(crate) fn briefs(data: &GameData) -> Vec<Brief> {
    let mut rows = data
        .table("MVPConfig")
        .values()
        .filter_map(|row| {
            let cfg_id = int(row, "_iID");
            let npc_id = int(row, "_iNPCID");
            let map_id = int(row, "_iMapID");
            let npc = data.row("NPCConfig", npc_id)?;
            (cfg_id > 0 && npc_id > 0 && map_id > 0).then_some(Brief {
                cfg_id,
                refresh_seconds: int(row, "_iRefreshTime").max(0),
                ui_level: (int(npc, "_iLevel") + int(row, "_iLevelDiff")) as i32,
            })
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| row.cfg_id);
    rows.dedup_by_key(|row| row.cfg_id);
    rows
}

pub(crate) fn reborn_state_time(respawn_at_ms: u64, refresh_seconds: i64) -> i64 {
    let refresh_ms = i128::from(refresh_seconds.max(0)).saturating_mul(1000);
    i128::from(respawn_at_ms)
        .saturating_sub(refresh_ms)
        .clamp(0, i128::from(i64::MAX)) as i64
}

fn game_day_number(now_ms: u64, utc_offset_seconds: i64) -> i64 {
    let local_now = (now_ms as i64).saturating_add(utc_offset_seconds) / 1000;
    (local_now - 5 * 3600).div_euclid(86_400)
}

fn day_start_ms(now_ms: u64, utc_offset_seconds: i64) -> i64 {
    let day = game_day_number(now_ms, utc_offset_seconds);
    day.saturating_mul(86_400)
        .saturating_add(5 * 3600)
        .saturating_sub(utc_offset_seconds)
        .saturating_mul(1000)
}

fn missed_days(info: &MvpPlayerInfo, now_ms: u64, utc_offset_seconds: i64) -> i64 {
    if info.last_time >= day_start_ms(now_ms, utc_offset_seconds) {
        return 0;
    }
    let last_day = game_day_number(info.last_time.max(0) as u64, utc_offset_seconds);
    game_day_number(now_ms, utc_offset_seconds)
        .saturating_sub(last_day)
        .max(1)
}

fn daily_count(award: MvpAwardType) -> i64 {
    match award {
        MvpAwardType::Join => 5,
        MvpAwardType::First | MvpAwardType::End | MvpAwardType::Team => 3,
        _ => 0,
    }
}

fn used(info: &MvpPlayerInfo, award: MvpAwardType) -> i64 {
    match award {
        MvpAwardType::First => info.first_num,
        MvpAwardType::End => info.end_num,
        MvpAwardType::Join => info.join_num,
        MvpAwardType::Team => info.team_num,
        _ => 0,
    }
}

fn bank(info: &MvpPlayerInfo, award: MvpAwardType) -> i64 {
    match award {
        MvpAwardType::First => info.first_remain,
        MvpAwardType::End => info.last_remain,
        MvpAwardType::Join => info.join_remain,
        MvpAwardType::Team => info.team_remain,
        _ => 0,
    }
}

fn set_bank(info: &mut MvpPlayerInfo, award: MvpAwardType, value: i64) {
    let value = value.max(0);
    match award {
        MvpAwardType::First => info.first_remain = value,
        MvpAwardType::End => info.last_remain = value,
        MvpAwardType::Join => info.join_remain = value,
        MvpAwardType::Team => info.team_remain = value,
        _ => {}
    }
}

fn remaining(info: &MvpPlayerInfo, award: MvpAwardType) -> i64 {
    if info.mvp_bank_initialized {
        bank(info, award)
    } else {
        daily_count(award).saturating_sub(used(info, award))
    }
}

/// Projects missed-day bank refills, then resets today's legacy counters at 05:00.
/// Returns true when the persisted row must change.
pub(crate) fn project_counters(
    info: &mut MvpPlayerInfo,
    now_ms: u64,
    utc_offset_seconds: i64,
    config: Option<BankConfig>,
    stored_bank: Option<[i64; 4]>,
) -> bool {
    let before = *info;
    let days = missed_days(info, now_ms, utc_offset_seconds);
    if let Some(config) = config {
        if let Some([join, team, first, last]) = stored_bank {
            info.join_remain = join;
            info.team_remain = team;
            info.first_remain = first;
            info.last_remain = last;
            if days > 0 {
                for award in [
                    MvpAwardType::Join,
                    MvpAwardType::Team,
                    MvpAwardType::First,
                    MvpAwardType::End,
                ] {
                    let refilled =
                        bank(info, award).saturating_add(days.saturating_mul(daily_count(award)));
                    set_bank(info, award, refilled.min(config.cap(award)));
                }
            }
        } else {
            for award in [
                MvpAwardType::Join,
                MvpAwardType::Team,
                MvpAwardType::First,
                MvpAwardType::End,
            ] {
                let used_today = if days > 0 { 0 } else { used(info, award) };
                set_bank(info, award, daily_count(award).saturating_sub(used_today));
            }
        }
        info.mvp_bank_initialized = true;
    }
    if info.last_time < day_start_ms(now_ms, utc_offset_seconds) {
        info.first_num = 0;
        info.end_num = 0;
        info.join_num = 0;
        info.team_num = 0;
        info.last_time = now_ms as i64;
    }
    *info != before
}

pub(crate) fn end_awards_remaining(info: &MvpPlayerInfo) -> i64 {
    remaining(info, MvpAwardType::End)
}

/// Spends one killing-blow award from the shared bank when initialized, otherwise
/// from today's legacy three-kill allowance.
pub(crate) fn spend_end(info: &mut MvpPlayerInfo) -> bool {
    if end_awards_remaining(info) <= 0 {
        return false;
    }
    if info.mvp_bank_initialized {
        info.last_remain = info.last_remain.saturating_sub(1).max(0);
    }
    info.end_num = info.end_num.saturating_add(1);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn data(caps: Option<(i64, i64)>) -> GameData {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("ro3-mvp-bank-{}-{}", std::process::id(), serial));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        let params = match caps {
            Some((join, side)) => json!({"MvpJoinBankCap": join, "MvpSideBankCap": side}),
            None => json!({}),
        };
        std::fs::write(
            root.join("config/PublicParamConfig.json"),
            serde_json::to_vec(&params).unwrap(),
        )
        .unwrap();
        GameData::load(&root)
    }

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
    fn banking_requires_both_positive_caps() {
        assert_eq!(BankConfig::from_data(&data(None)), None);
        assert_eq!(BankConfig::from_data(&data(Some((70, 0)))), None);
        assert_eq!(
            BankConfig::from_data(&data(Some((70, 42)))),
            Some(BankConfig {
                join_cap: 70,
                side_cap: 42
            })
        );
    }

    #[test]
    fn new_bank_starts_at_daily_counts_and_spends_before_legacy_counter() {
        let mut info = MvpPlayerInfo {
            player_id: 1,
            end_num: 2,
            last_time: 1,
            ..Default::default()
        };
        assert!(project_counters(
            &mut info,
            1_800_000_000_000,
            0,
            BankConfig::from_data(&data(Some((70, 42)))),
            None,
        ));
        assert!(info.mvp_bank_initialized);
        assert_eq!(
            (
                info.join_remain,
                info.team_remain,
                info.first_remain,
                info.last_remain
            ),
            (5, 3, 3, 3)
        );
        assert_eq!(info.end_num, 0);
        assert!(spend_end(&mut info));
        assert_eq!((info.last_remain, info.end_num), (2, 1));
    }

    #[test]
    fn existing_bank_refills_each_missed_day_up_to_its_cap() {
        let config = BankConfig::from_data(&data(Some((70, 42)))).unwrap();
        let mut info = MvpPlayerInfo {
            player_id: 1,
            last_time: 1_700_000_000_000,
            mvp_bank_initialized: true,
            join_remain: 2,
            team_remain: 0,
            first_remain: 3,
            last_remain: 3,
            ..Default::default()
        };
        let three_days = 1_700_000_000_000_i64 + 3 * 86_400_000;
        assert!(project_counters(
            &mut info,
            three_days as u64,
            0,
            Some(config),
            Some([2, 0, 3, 3]),
        ));
        assert_eq!(
            (
                info.join_remain,
                info.team_remain,
                info.first_remain,
                info.last_remain
            ),
            (17, 9, 12, 12)
        );
        info.join_remain = 68;
        info.team_remain = 41;
        info.last_time = 1_700_000_000_000;
        assert!(project_counters(
            &mut info,
            three_days as u64,
            0,
            Some(config),
            Some([68, 41, 12, 12]),
        ));
        assert_eq!((info.join_remain, info.team_remain), (70, 42));
    }

    #[test]
    fn an_exhausted_bank_cannot_fall_back_to_legacy_attempts() {
        let mut info = MvpPlayerInfo {
            player_id: 1,
            mvp_bank_initialized: true,
            last_remain: 0,
            end_num: 1,
            ..Default::default()
        };
        assert_eq!(end_awards_remaining(&info), 0);
        assert!(!spend_end(&mut info));
        assert_eq!(info.end_num, 1);
    }

    #[test]
    fn stored_and_wire_bank_round_trip_preserves_uninitialized_state() {
        let stored = MvpInfo {
            player_id: 7,
            first_num: 1,
            end_num: 2,
            join_num: 3,
            team_num: 4,
            last_time: 5,
            join_remain: Some(6),
            team_remain: Some(7),
            first_remain: Some(8),
            last_remain: Some(9),
        };
        assert_eq!(to_stored(from_stored(stored)), stored);
        let empty = MvpInfo {
            player_id: 7,
            ..Default::default()
        };
        assert!(!from_stored(empty).mvp_bank_initialized);
        assert_eq!(to_stored(from_stored(empty)), empty);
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

    #[test]
    fn briefs_include_all_configured_wild_mvps_in_cfg_order() {
        let root = std::env::temp_dir().join(format!(
            "ro3-mvp-brief-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/NPCConfig.json"),
            br#"{"1":{"_iID":1,"_iLevel":40},"2":{"_iID":2,"_iLevel":50}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/MVPConfig.json"),
            br#"[
                {"_iID":9,"_iNPCID":2,"_iMapID":10220,"_iRefreshTime":3600,"_iLevelDiff":5},
                {"_iID":2,"_iNPCID":1,"_iMapID":10153,"_iRefreshTime":1800,"_iLevelDiff":0},
                {"_iID":3,"_iNPCID":1,"_iMapID":0,"_iRefreshTime":1800,"_iLevelDiff":0}
            ]"#,
        )
        .unwrap();
        let data = GameData::load(&root);
        assert_eq!(
            briefs(&data),
            vec![
                Brief {
                    cfg_id: 2,
                    refresh_seconds: 1800,
                    ui_level: 40,
                },
                Brief {
                    cfg_id: 9,
                    refresh_seconds: 3600,
                    ui_level: 55,
                },
            ]
        );
        assert_eq!(reborn_state_time(10_000_000, 3600), 6_400_000);
        assert_eq!(reborn_state_time(1_000, 3600), 0);
        let _ = std::fs::remove_dir_all(root);
    }
}
