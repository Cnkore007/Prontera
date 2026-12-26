//! Wardrobe and mount protocol backed by the versioned appearance store.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};

use prost::Message;
use ro3_data::{int, GameData};
use ro3_db::{AppearanceCommit, AppearanceState, EconomyCommit};
use ro3_proto::romsg::{
    db_career_special_increment, db_mounts_info_increment, db_ward_robe_info_increment,
    entity_base, CancelLeaseCareerSpecialItemReq, CancelLeaseCareerSpecialItemRsp,
    DbAppearanceInfo, DbAppearancePlan, DbCareerSpecialIncrement, DbCareerSpecialMountsSlot,
    DbCareerSpecialPendantSlot, DbMount, DbMountsInfoIncrement, DbWardRobeInfoIncrement,
    ERiderType, EntityBase, LeaseCareerSpecialItemReq, LeaseCareerSpecialItemRsp, MountInfo,
    PendantData, PendantUpdate, PlayerMountsSetCfgReq, PlayerMountsSetCfgResp, PlayerRiderMountReq,
    PlayerRiderMountResp, Ro3RiderType, WardRobeApplyAppearancePlanReq,
    WardRobeApplyAppearancePlanRes, WardRobeRedeemUnlockAppearanceReq,
    WardRobeRedeemUnlockAppearanceResp, WardRobeSaveAppearancePlanReq,
    WardRobeSaveAppearancePlanRes, WardRobeSetLikeReq, WardRobeSetLikeResp, WardRobeUnLockNtf,
    WardRobeUseAppearanceAttrReq, WardRobeUseAppearanceAttrRes, WardRobeUseAppearanceReq,
    WardRobeUseAppearanceRes,
};

use tracing::warn;

use crate::{msg_id, LoopState, RoleInWorld};

pub const WARDROBE_SYNC: u32 = 5034;
pub const USE: u32 = 31183;
pub const USE_ATTR: u32 = 31184;
pub const SAVE_PLAN: u32 = 31185;
pub const APPLY_PLAN: u32 = 31186;
pub const SET_LIKE: u32 = 31187;
pub const REDEEM: u32 = 31188;
pub const UNLOCK_NOTICE: u32 = 31189;
pub const MOUNT_SYNC: u32 = 5012;
pub const MOUNT_SET: u32 = 32743;
pub const MOUNT_RIDE: u32 = 32745;
pub const CAREER_SYNC: u32 = 5002;
pub const CAREER_LEASE: u32 = 32721;
pub const CAREER_CANCEL: u32 = 32722;
const ERROR_PARAMETER: i32 = 82;
const ERROR_FEATURE: i32 = 2057;
const ERROR_OWNED: i32 = 2316;
const ERROR_SHORT: i32 = 154;
const ERROR_CONFLICT: i32 = 1972;
const HAIR_SLOT: i32 = 7;
const MOUNT_SLOT: i32 = 6;
const SYSTEM_SLOT: i32 = 1;
const BATTLE_SLOT: i32 = 2;
const ERROR_SPECIAL_MISSING: i32 = 1101;
const ERROR_SPECIAL_LEVEL: i32 = 1102;
const ERROR_SPECIAL_JOB: i32 = 1103;
const ERROR_SPECIAL_QUEST: i32 = 1104;
const ERROR_SPECIAL_SKILL: i32 = 1105;
const ERROR_SPECIAL_LEASE: i32 = 1107;
const ERROR_SPECIAL_CART: i32 = 1111;

static NEXT_OPERATION: AtomicU64 = AtomicU64::new(1);

fn pairs(value: Option<&serde_json::Value>) -> Vec<(i32, i64)> {
    value
        .and_then(serde_json::Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let row = row.as_array()?;
                    Some((row.first()?.as_i64()? as i32, row.get(1)?.as_i64()?))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn materials(data: &GameData, id: i32) -> Vec<(i32, i64)> {
    pairs(
        data.row("WardRobeConfig", i64::from(id))
            .and_then(|row| row.get("_kMaterial")),
    )
}

fn appearance_row(data: &GameData, id: i32) -> Option<&serde_json::Value> {
    data.row("WardRobeConfig", i64::from(id))
}

fn mount_row(data: &GameData, id: i64) -> Option<&serde_json::Value> {
    data.row("MountsConfig", id)
        .or_else(|| data.row("CartRemouldTable", id))
}

fn slot_of(data: &GameData, id: i64) -> i32 {
    if data.row("MountsConfig", id).is_some() {
        SYSTEM_SLOT
    } else if data.row("CartRemouldTable", id).is_some() {
        BATTLE_SLOT
    } else {
        0
    }
}

fn mount_owned(appearance: &AppearanceState, slot: i32, id: i64) -> bool {
    appearance.mounts.mounts.contains_key(&id)
        || slot == BATTLE_SLOT
            && appearance
                .career_special
                .mounts_slot
                .as_ref()
                .is_some_and(|lease| lease.cart_remould_cfg == id)
}

fn shape_career(state: &mut AppearanceState) -> bool {
    let mut changed = false;
    if state.career_special.pendant_slot.is_none() {
        state.career_special.pendant_slot = Some(DbCareerSpecialPendantSlot::default());
        changed = true;
    }
    if state.career_special.mounts_slot.is_none() {
        state.career_special.mounts_slot = Some(DbCareerSpecialMountsSlot::default());
        changed = true;
    }
    changed
}

fn career_row(data: &GameData, id: i64) -> Option<&serde_json::Value> {
    (id != 0)
        .then(|| data.row("CartRemouldTable", id))
        .flatten()
}

fn career_pendant(data: &GameData, id: i64) -> i32 {
    career_row(data, id)
        .map(|row| int(row, "_iPendantId") as i32)
        .filter(|id| *id != 0 && data.row("PendantConfig", i64::from(*id)).is_some())
        .unwrap_or(0)
}

pub(crate) fn career_pendants(data: &GameData, appearance: &AppearanceState) -> Vec<i32> {
    [
        appearance
            .career_special
            .pendant_slot
            .as_ref()
            .map(|slot| slot.cart_remould_cfg)
            .unwrap_or(0),
        appearance
            .career_special
            .mounts_slot
            .as_ref()
            .map(|slot| slot.cart_remould_cfg)
            .unwrap_or(0),
    ]
    .into_iter()
    .filter_map(|id| {
        let id = career_pendant(data, id);
        (id != 0).then_some(id)
    })
    .collect::<BTreeSet<_>>()
    .into_iter()
    .collect()
}

fn career_entitlement(state: &LoopState, role: &RoleInWorld, id: i64) -> i32 {
    let Some(row) = career_row(state.world_data.data(), id) else {
        return ERROR_SPECIAL_MISSING;
    };
    let jobs = row
        .get("_kProfessionID")
        .and_then(serde_json::Value::as_array);
    if !jobs.is_some_and(|jobs| {
        jobs.iter()
            .any(|job| job.as_i64() == Some(i64::from(role.row.career)))
    }) {
        return ERROR_SPECIAL_JOB;
    }
    if i64::from(role.row.level) < int(row, "_iUnlockBaseLv") {
        return ERROR_SPECIAL_LEVEL;
    }
    let task = int(row, "_iTaskId");
    if task > 0 && !crate::tasks::is_delivered(role.task_book.as_ref().map(|(book, _)| book), task)
    {
        return ERROR_SPECIAL_QUEST;
    }
    let skill = int(row, "_kUnlockSkillID");
    if skill > 0 {
        let data = state.world_data.data();
        let Some(config) = data.row("SkillConfig", skill) else {
            return ERROR_SPECIAL_SKILL;
        };
        let grants = crate::cards::skill_grants(data, role.row.career, &role.items);
        let group = int(config, "_iSkillID") as i32;
        if crate::skills::learned_level(&state.skill_index, &role.row, &role.skills, &grants, group)
            <= 0
        {
            return ERROR_SPECIAL_SKILL;
        }
    }
    0
}

fn repair_career(state: &LoopState, role: &RoleInWorld, appearance: &mut AppearanceState) -> bool {
    let mut changed = false;
    let pendant = appearance
        .career_special
        .pendant_slot
        .as_ref()
        .map(|slot| slot.cart_remould_cfg)
        .unwrap_or(0);
    if pendant != 0
        && (career_entitlement(state, role, pendant) != 0
            || career_row(state.world_data.data(), pendant)
                .is_none_or(|row| int(row, "_iType") != 1))
    {
        if let Some(slot) = appearance.career_special.pendant_slot.as_mut() {
            slot.cart_remould_cfg = 0;
        }
        changed = true;
    }
    let mount = appearance
        .career_special
        .mounts_slot
        .as_ref()
        .map(|slot| slot.cart_remould_cfg)
        .unwrap_or(0);
    if mount != 0
        && (career_entitlement(state, role, mount) != 0
            || career_row(state.world_data.data(), mount).is_none_or(|row| int(row, "_iType") != 2))
    {
        if let Some(slot) = appearance.career_special.mounts_slot.as_mut() {
            slot.cart_remould_cfg = 0;
        }
        changed = true;
    }
    changed
}

fn cart_has_items(role: &RoleInWorld) -> bool {
    role.items
        .iter()
        .any(|item| item.grid == 0 && item.pack == 100 && item.stack > 0)
}

fn is_cart(data: &GameData, id: i64) -> bool {
    career_row(data, id).is_some_and(|row| int(row, "_iSubType") == 1)
}

async fn commit_career(
    state: &mut LoopState,
    _session_id: u64,
    role: &RoleInWorld,
    next: AppearanceState,
    label: &str,
) -> i32 {
    match commit_state(
        state,
        role,
        role.appearance.clone(),
        next,
        Vec::new(),
        label,
    )
    .await
    {
        Ok(_) => 0,
        Err(_) => ERROR_CONFLICT,
    }
}

async fn career_lease(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = LeaseCareerSpecialItemReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let data = state.world_data.data();
    let id = i64::from(request.cart_remould_cfg_id);
    let row = career_row(data, id);
    let kind = row.map(|row| int(row, "_iType")).unwrap_or(0);
    let mut error = if row.is_none() || !matches!(kind, 1 | 2) {
        ERROR_SPECIAL_MISSING
    } else if !state.role_function_open(&role, 16) {
        ERROR_FEATURE
    } else {
        career_entitlement(state, &role, id)
    };
    let previous = if error == 0 {
        if kind == 1 {
            role.appearance
                .career_special
                .pendant_slot
                .as_ref()
                .map(|slot| slot.cart_remould_cfg)
                .unwrap_or(0)
        } else {
            role.appearance
                .career_special
                .mounts_slot
                .as_ref()
                .map(|slot| slot.cart_remould_cfg)
                .unwrap_or(0)
        }
    } else {
        0
    };
    if error == 0
        && previous != id
        && is_cart(data, previous)
        && !is_cart(data, id)
        && cart_has_items(&role)
    {
        error = ERROR_SPECIAL_CART;
    }
    if error == 0 && previous != id {
        let mut next = role.appearance.clone();
        if kind == 1 {
            next.career_special
                .pendant_slot
                .get_or_insert_with(Default::default)
                .cart_remould_cfg = id;
        } else {
            next.career_special
                .mounts_slot
                .get_or_insert_with(Default::default)
                .cart_remould_cfg = id;
            next.mounts.mount_ids.insert(
                BATTLE_SLOT,
                MountInfo {
                    mount_id: id,
                    is_riding: false,
                },
            );
        }
        error = commit_career(state, session_id, &role, next, "career-lease").await;
        if error == 0 {
            publish_career(state, session_id, true).await;
        }
    }
    state.send_game(
        session_id,
        CAREER_LEASE,
        &LeaseCareerSpecialItemRsp { err_code: error },
    );
}

async fn career_cancel(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = CancelLeaseCareerSpecialItemReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let data = state.world_data.data();
    let id = i64::from(request.cart_remould_cfg_id);
    let row = career_row(data, id);
    let kind = row.map(|row| int(row, "_iType")).unwrap_or(0);
    let held = if kind == 1 {
        role.appearance
            .career_special
            .pendant_slot
            .as_ref()
            .map(|slot| slot.cart_remould_cfg)
            .unwrap_or(0)
    } else if kind == 2 {
        role.appearance
            .career_special
            .mounts_slot
            .as_ref()
            .map(|slot| slot.cart_remould_cfg)
            .unwrap_or(0)
    } else {
        0
    };
    let mut error = if row.is_none() || !matches!(kind, 1 | 2) {
        ERROR_SPECIAL_MISSING
    } else if held != id {
        ERROR_SPECIAL_LEASE
    } else if is_cart(data, id) && cart_has_items(&role) {
        ERROR_SPECIAL_CART
    } else {
        0
    };
    if error == 0 {
        let mut next = role.appearance.clone();
        if kind == 1 {
            if let Some(slot) = next.career_special.pendant_slot.as_mut() {
                slot.cart_remould_cfg = 0;
            }
        } else {
            if let Some(slot) = next.career_special.mounts_slot.as_mut() {
                slot.cart_remould_cfg = 0;
            }
            if next
                .mounts
                .mount_ids
                .get(&BATTLE_SLOT)
                .is_some_and(|selected| {
                    selected.mount_id == id && !next.mounts.mounts.contains_key(&id)
                })
            {
                next.mounts.mount_ids.insert(
                    BATTLE_SLOT,
                    MountInfo {
                        mount_id: 0,
                        is_riding: false,
                    },
                );
            }
        }
        error = commit_career(state, session_id, &role, next, "career-cancel").await;
        if error == 0 {
            publish_career(state, session_id, true).await;
        }
    }
    state.send_game(
        session_id,
        CAREER_CANCEL,
        &CancelLeaseCareerSpecialItemRsp { err_code: error },
    );
}

async fn publish_career(state: &mut LoopState, session_id: u64, mount: bool) {
    sync(state, session_id).await;
    if let Some(appearance) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.as_ref())
        .map(|role| role.appearance.clone())
    {
        let version = state.next_sync_version(session_id, CAREER_SYNC);
        state.send_game(
            session_id,
            CAREER_SYNC,
            &career_increment(&appearance, version),
        );
        let data = state.world_data.data().clone();
        let packet = PendantUpdate {
            entity_id: state
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .map(|role| role.row.id)
                .unwrap_or(0),
            pendant_info: career_pendants(&data, &appearance)
                .into_iter()
                .map(|id| {
                    (
                        id,
                        PendantData {
                            pendant_id: id,
                            piles: 1,
                            is_hide: false,
                        },
                    )
                })
                .collect(),
        };
        state.send_game(session_id, msg_id::PENDANT_UPDATE, &packet);
        if let Some(role) = state
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.clone())
        {
            state.broadcast_entity_at_instance(
                role.scene,
                role.instance_id,
                crate::aoi::Entity::Role(role.row.id),
                role.pos,
                0,
                msg_id::PENDANT_UPDATE,
                &packet,
            );
            if mount {
                publish_entity(state, session_id, false).await;
            }
        }
    }
    state.rebuild_player_properties(session_id);
}

fn mount_appearance(data: &GameData, mount_id: i64) -> i32 {
    data.table("WardRobeConfig")
        .values()
        .filter(|row| {
            int(row, "_iType") == i64::from(MOUNT_SLOT)
                && int(row, "_iDisable") <= 0
                && int(row, "_iSystemID") == mount_id
                && int(row, "_iID") > 0
        })
        .map(|row| int(row, "_iID") as i32)
        .min()
        .unwrap_or(0)
}

fn system_mount(data: &GameData, appearance: i32) -> i64 {
    appearance_row(data, appearance)
        .filter(|row| int(row, "_iType") == i64::from(MOUNT_SLOT) && int(row, "_iDisable") <= 0)
        .map(|row| int(row, "_iSystemID"))
        .filter(|id| *id > 0 && mount_row(data, *id).is_some())
        .unwrap_or(0)
}

fn owns(state: &AppearanceState, id: i32, now: i64) -> bool {
    state
        .wardrobe
        .all_light_up_appearances
        .get(&id)
        .is_some_and(|appearance| {
            appearance.overdue_time_ms == 0 || appearance.overdue_time_ms > now
        })
}

fn remove_expired(state: &mut AppearanceState, now: i64) -> bool {
    let expired = state
        .wardrobe
        .all_light_up_appearances
        .iter()
        .filter_map(|(id, appearance)| {
            (appearance.overdue_time_ms > 0 && appearance.overdue_time_ms <= now).then_some(*id)
        })
        .collect::<std::collections::BTreeSet<_>>();
    let expired_mounts = state
        .mounts
        .mounts
        .iter()
        .filter_map(|(id, mount)| {
            (mount.overdue_time_ms > 0 && mount.overdue_time_ms <= now).then_some(*id)
        })
        .collect::<std::collections::BTreeSet<_>>();
    let changed = !expired.is_empty() || !expired_mounts.is_empty();
    state
        .wardrobe
        .all_light_up_appearances
        .retain(|id, _| !expired.contains(id));
    state
        .wardrobe
        .cur_use_appearances
        .retain(|_, id| !expired.contains(id));
    state
        .wardrobe
        .cur_use_appearance_attrs
        .retain(|_, id| !expired.contains(id));
    for plan in state.wardrobe.appearance_plans.values_mut() {
        plan.appearances.retain(|_, id| !expired.contains(id));
    }
    state
        .mounts
        .mounts
        .retain(|id, _| !expired_mounts.contains(id));
    state.mounts.mount_ids.retain(|_, choice| {
        if expired_mounts.contains(&choice.mount_id) {
            choice.mount_id = 0;
            choice.is_riding = false;
        }
        true
    });
    changed
}

fn ensure_defaults(data: &GameData, role: &RoleInWorld, state: &mut AppearanceState) -> bool {
    let mut changed = !state.wardrobe.is_init;
    state.wardrobe.is_init = true;
    for row in data.table("WardRobeConfig").values() {
        let id = int(row, "_iID") as i32;
        let sex = int(row, "_iSexNeed") as i32;
        if id <= 0 || int(row, "_iDefaultLightUp") <= 0 || int(row, "_iDisable") > 0 {
            continue;
        }
        if sex != 0 && sex != role.row.sex {
            continue;
        }
        if let std::collections::hash_map::Entry::Vacant(entry) =
            state.wardrobe.all_light_up_appearances.entry(id)
        {
            entry.insert(DbAppearanceInfo {
                appearance_id: id,
                overdue_time_ms: 0,
            });
            changed = true;
        }
    }
    let hair = role.row.hair;
    let valid_hair =
        appearance_row(data, hair).is_some_and(|row| int(row, "_iType") == i64::from(HAIR_SLOT));
    let fallback = state
        .wardrobe
        .all_light_up_appearances
        .keys()
        .copied()
        .find(|id| {
            appearance_row(data, *id).is_some_and(|row| int(row, "_iType") == i64::from(HAIR_SLOT))
        });
    let hair = if valid_hair {
        hair
    } else {
        fallback.unwrap_or(0)
    };
    if hair != 0 && !state.wardrobe.cur_use_appearances.contains_key(&HAIR_SLOT) {
        state.wardrobe.cur_use_appearances.insert(HAIR_SLOT, hair);
        changed = true;
    }
    for index in 0..5 {
        if !state.wardrobe.appearance_plans.contains_key(&index) {
            let mut plan = DbAppearancePlan {
                index,
                is_unlock: true,
                name: if index == 0 {
                    "Default".into()
                } else {
                    format!("Plan {}", index + 1)
                },
                ..Default::default()
            };
            if let Some(hair) = state.wardrobe.cur_use_appearances.get(&HAIR_SLOT) {
                plan.appearances.insert(HAIR_SLOT, *hair);
            }
            state.wardrobe.appearance_plans.insert(index, plan);
            changed = true;
        }
    }
    for plan in state.wardrobe.appearance_plans.values_mut() {
        if let std::collections::hash_map::Entry::Vacant(entry) = plan.appearances.entry(HAIR_SLOT)
        {
            if let Some(hair) = state.wardrobe.cur_use_appearances.get(&HAIR_SLOT) {
                entry.insert(*hair);
                changed = true;
            }
        }
    }
    changed
}

fn validate_appearance(
    data: &GameData,
    role: &RoleInWorld,
    state: &AppearanceState,
    id: i32,
    owned: bool,
    now: i64,
) -> i32 {
    let Some(row) = appearance_row(data, id) else {
        return ERROR_PARAMETER;
    };
    if !(1..=9).contains(&int(row, "_iType")) || int(row, "_iDisable") > 0 {
        return ERROR_FEATURE;
    }
    let sex = int(row, "_iSexNeed") as i32;
    if sex != 0 && sex != role.row.sex {
        return ERROR_PARAMETER;
    }
    if owned && !owns(state, id, now) {
        return ERROR_FEATURE;
    }
    0
}

fn validate_map(
    data: &GameData,
    role: &RoleInWorld,
    state: &AppearanceState,
    map: &std::collections::HashMap<i32, i32>,
    now: i64,
) -> i32 {
    if map.len() > 9 {
        return ERROR_PARAMETER;
    }
    for (slot, id) in map {
        if !(1..=9).contains(slot) {
            return ERROR_PARAMETER;
        }
        if *id == 0 {
            continue;
        }
        let Some(row) = appearance_row(data, *id) else {
            return ERROR_PARAMETER;
        };
        if int(row, "_iType") != i64::from(*slot) {
            return ERROR_PARAMETER;
        }
        let error = validate_appearance(data, role, state, *id, true, now);
        if error != 0 {
            return error;
        }
    }
    0
}

fn default_state() -> AppearanceState {
    AppearanceState::default()
}

pub(crate) async fn login(state: &mut LoopState, session_id: u64) {
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let mut appearance = state
        .appearance_store
        .load(role.row.id)
        .await
        .unwrap_or(None)
        .unwrap_or_else(default_state);
    let now = crate::now_ms() as i64;
    let mut changed = shape_career(&mut appearance);
    changed |= remove_expired(&mut appearance, now)
        | ensure_defaults(state.world_data.data(), &role, &mut appearance)
        | repair_career(state, &role, &mut appearance);
    if changed {
        let mut next = appearance.clone();
        next.revision += 1;
        if let Err(error) = commit_state(state, &role, appearance, next, Vec::new(), "login").await
        {
            warn!(session_id, %error, "appearance login reconciliation failed");
        }
    }
    if let Some(role) = state
        .sessions
        .get_mut(&session_id)
        .and_then(|session| session.role.as_mut())
    {
        role.appearance = state
            .appearance_store
            .load(role.row.id)
            .await
            .unwrap_or(None)
            .unwrap_or_else(default_state);
    }
    sync(state, session_id).await;
    if changed {
        publish_career(state, session_id, false).await;
    }
}

fn wardrobe_increment(state: &AppearanceState, version: i64) -> DbWardRobeInfoIncrement {
    use db_ward_robe_info_increment as increment;
    DbWardRobeInfoIncrement {
        version,
        sync_all_mark: true,
        is_init: Some(state.wardrobe.is_init),
        all_light_up_appearances: state
            .wardrobe
            .all_light_up_appearances
            .iter()
            .map(|(id, value)| {
                (
                    *id,
                    increment::AllLightUpAppearancesFieldIncrement {
                        value: Some(
                            increment::all_light_up_appearances_field_increment::Value::All(*value),
                        ),
                    },
                )
            })
            .collect(),
        cur_use_appearances: state
            .wardrobe
            .cur_use_appearances
            .iter()
            .map(|(slot, id)| {
                (
                    *slot,
                    increment::CurUseAppearancesFieldIncrement {
                        value: Some(increment::cur_use_appearances_field_increment::Value::All(
                            *id,
                        )),
                    },
                )
            })
            .collect(),
        cur_use_appearance_attrs: state
            .wardrobe
            .cur_use_appearance_attrs
            .iter()
            .map(|(slot, id)| {
                (
                    *slot,
                    increment::CurUseAppearanceAttrsFieldIncrement {
                        value: Some(
                            increment::cur_use_appearance_attrs_field_increment::Value::All(*id),
                        ),
                    },
                )
            })
            .collect(),
        appearance_plans: state
            .wardrobe
            .appearance_plans
            .iter()
            .map(|(id, value)| {
                (
                    *id,
                    increment::AppearancePlansFieldIncrement {
                        value: Some(increment::appearance_plans_field_increment::Value::All(
                            value.clone(),
                        )),
                    },
                )
            })
            .collect(),
        like_appearance: state
            .wardrobe
            .like_appearance
            .iter()
            .map(|(id, value)| {
                (
                    *id,
                    increment::LikeAppearanceFieldIncrement {
                        value: Some(increment::like_appearance_field_increment::Value::All(
                            *value,
                        )),
                    },
                )
            })
            .collect(),
    }
}

fn career_increment(state: &AppearanceState, version: i64) -> DbCareerSpecialIncrement {
    use db_career_special_increment as increment;
    DbCareerSpecialIncrement {
        version,
        sync_all_mark: true,
        pendant_slot: Some(increment::PendantSlotFieldIncrement {
            value: Some(increment::pendant_slot_field_increment::Value::All(
                state.career_special.pendant_slot.unwrap_or_default(),
            )),
        }),
        mounts_slot: Some(increment::MountsSlotFieldIncrement {
            value: Some(increment::mounts_slot_field_increment::Value::All(
                state.career_special.mounts_slot.unwrap_or_default(),
            )),
        }),
    }
}

fn mounts_increment(state: &AppearanceState, version: i64) -> DbMountsInfoIncrement {
    use db_mounts_info_increment as increment;
    DbMountsInfoIncrement {
        version,
        sync_all_mark: true,
        mounts: state
            .mounts
            .mounts
            .iter()
            .map(|(id, value)| {
                (
                    *id,
                    increment::MountsFieldIncrement {
                        value: Some(increment::mounts_field_increment::Value::All(value.clone())),
                    },
                )
            })
            .collect(),
        mount_ids: state
            .mounts
            .mount_ids
            .iter()
            .map(|(id, value)| {
                (
                    *id,
                    increment::MountIdsFieldIncrement {
                        value: Some(increment::mount_ids_field_increment::Value::All(*value)),
                    },
                )
            })
            .collect(),
    }
}

pub(crate) async fn sync(state: &mut LoopState, session_id: u64) {
    let Some(appearance) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.as_ref())
        .map(|role| role.appearance.clone())
    else {
        return;
    };
    let version = state.next_sync_version(session_id, WARDROBE_SYNC);
    state.send_game(
        session_id,
        WARDROBE_SYNC,
        &wardrobe_increment(&appearance, version),
    );
    let version = state.next_sync_version(session_id, MOUNT_SYNC);
    state.send_game(
        session_id,
        MOUNT_SYNC,
        &mounts_increment(&appearance, version),
    );
    let version = state.next_sync_version(session_id, CAREER_SYNC);
    state.send_game(
        session_id,
        CAREER_SYNC,
        &career_increment(&appearance, version),
    );
}

fn receipt(role: &RoleInWorld, label: &str, body: &[u8], before: i64, after: i64) -> EconomyCommit {
    use sha2::{Digest, Sha256};
    let sequence = NEXT_OPERATION.fetch_add(1, Ordering::Relaxed);
    let source = format!(
        "appearance:{}:{label}:{}:{sequence}",
        role.row.id,
        crate::now_ms()
    );
    EconomyCommit {
        operation_id: source.clone(),
        actor_account: role.row.account.clone(),
        actor_role: role.row.id,
        command_kind: format!("appearance/{label}"),
        request_fingerprint: hex::encode(Sha256::digest(body)),
        source_key: source.clone(),
        intent_hash: hex::encode(Sha256::digest(body)),
        intent_payload: body.to_vec(),
        outcome: Vec::new(),
        child_receipts: Vec::new(),
        before_revisions: before.to_string(),
        after_revisions: after.to_string(),
        leg_count: 2,
        effective_utc_ms: crate::now_ms() as i64,
    }
}

pub(crate) async fn dismount_for_madogear(
    state: &mut LoopState,
    session_id: u64,
) -> Result<bool, ro3_db::DbError> {
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.as_ref())
        .cloned()
    else {
        return Ok(false);
    };
    let mut next = role.appearance.clone();
    let mut changed = false;
    for choice in next.mounts.mount_ids.values_mut() {
        if choice.is_riding {
            choice.is_riding = false;
            changed = true;
        }
    }
    if !changed {
        return Ok(false);
    }
    commit_state(
        state,
        &role,
        role.appearance.clone(),
        next,
        Vec::new(),
        "madogear-dismount",
    )
    .await?;
    sync(state, session_id).await;
    publish_entity(state, session_id, false).await;
    Ok(true)
}

async fn commit_state(
    state: &mut LoopState,
    role: &RoleInWorld,
    before: AppearanceState,
    mut next: AppearanceState,
    costs: Vec<(i32, i64)>,
    label: &str,
) -> Result<AppearanceState, ro3_db::DbError> {
    remove_expired(&mut next, crate::now_ms() as i64);
    next.revision = before.revision + 1;
    let receipt = receipt(role, label, &[], before.revision, next.revision);
    let committed = state
        .appearance_store
        .commit(
            role.row.id,
            AppearanceCommit {
                expected_revision: before.revision,
                state: next.clone(),
                costs,
                receipt,
            },
        )
        .await?;
    if let Some(live) = state.sessions.values_mut().find_map(|session| {
        session
            .role
            .as_mut()
            .filter(|live| live.row.id == role.row.id)
    }) {
        live.appearance = committed.clone();
        live.items = state
            .roles
            .load_items(role.row.id)
            .await
            .unwrap_or_else(|_| live.items.clone());
    }
    Ok(committed)
}

pub(crate) async fn request(state: &mut LoopState, session_id: u64, msg_id: u32, body: &[u8]) {
    match msg_id {
        USE => use_appearance(state, session_id, body).await,
        USE_ATTR => use_attr(state, session_id, body).await,
        SAVE_PLAN => save_plan(state, session_id, body).await,
        APPLY_PLAN => apply_plan(state, session_id, body).await,
        SET_LIKE => set_like(state, session_id, body).await,
        REDEEM => redeem(state, session_id, body).await,
        MOUNT_SET => mount_set(state, session_id, body).await,
        MOUNT_RIDE => mount_ride(state, session_id, body).await,
        CAREER_LEASE => career_lease(state, session_id, body).await,
        CAREER_CANCEL => career_cancel(state, session_id, body).await,
        _ => {}
    }
}

async fn use_appearance(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = WardRobeUseAppearanceReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let data = state.world_data.data();
    let now = crate::now_ms() as i64;
    let mut selected = std::collections::HashMap::<i32, i32>::new();
    let mut error = 0;
    for id in &request.appearance_ids {
        let slot = appearance_row(data, *id)
            .map(|row| int(row, "_iType") as i32)
            .unwrap_or(0);
        error = validate_appearance(data, &role, &role.appearance, *id, true, now);
        if error == 0 && (!(1..=9).contains(&slot) || selected.insert(slot, *id).is_some()) {
            error = ERROR_PARAMETER;
        }
        if error != 0 {
            break;
        }
    }
    if error == 0 {
        if let std::collections::hash_map::Entry::Vacant(entry) = selected.entry(HAIR_SLOT) {
            if let Some(hair) = role.appearance.wardrobe.cur_use_appearances.get(&HAIR_SLOT) {
                entry.insert(*hair);
            }
        }
        let mut next = role.appearance.clone();
        next.wardrobe.cur_use_appearances = selected;
        error = commit_state(
            state,
            &role,
            role.appearance.clone(),
            next,
            Vec::new(),
            "use",
        )
        .await
        .map_or(ERROR_CONFLICT, |_| 0);
        if error == 0 {
            sync(state, session_id).await;
            publish_entity(state, session_id, true).await;
        }
    }
    state.send_game(
        session_id,
        USE,
        &WardRobeUseAppearanceRes {
            result: error,
            req: Some(request),
        },
    );
}

async fn use_attr(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = WardRobeUseAppearanceAttrReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let data = state.world_data.data();
    let now = crate::now_ms() as i64;
    let mut error = validate_appearance(
        data,
        &role,
        &role.appearance,
        request.appearance_id,
        true,
        now,
    );
    if error == 0 {
        if let Some(row) = appearance_row(data, request.appearance_id) {
            let slot = int(row, "_iType") as i32;
            let mut next = role.appearance.clone();
            next.wardrobe
                .cur_use_appearance_attrs
                .insert(slot, request.appearance_id);
            error = commit_state(
                state,
                &role,
                role.appearance.clone(),
                next,
                Vec::new(),
                "use-attr",
            )
            .await
            .map_or(ERROR_CONFLICT, |_| 0);
            if error == 0 {
                sync(state, session_id).await;
            }
        } else {
            warn!(
                appearance_id = request.appearance_id,
                "appearance config missing after validation"
            );
            error = ERROR_PARAMETER;
        }
    }
    state.send_game(
        session_id,
        USE_ATTR,
        &WardRobeUseAppearanceAttrRes {
            result: error,
            req: Some(request),
        },
    );
}

async fn save_plan(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = WardRobeSaveAppearancePlanReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let data = state.world_data.data();
    let now = crate::now_ms() as i64;
    let mut error = if !(0..5).contains(&request.index) {
        ERROR_PARAMETER
    } else {
        validate_map(data, &role, &role.appearance, &request.appearances, now)
    };
    if error == 0 {
        let mut next = role.appearance.clone();
        let plan = next
            .wardrobe
            .appearance_plans
            .entry(request.index)
            .or_insert_with(|| DbAppearancePlan {
                index: request.index,
                is_unlock: true,
                ..Default::default()
            });
        if !plan.is_unlock {
            error = ERROR_FEATURE;
        } else {
            plan.appearances = request
                .appearances
                .iter()
                .filter(|(_, id)| **id != 0)
                .map(|(slot, id)| (*slot, *id))
                .collect();
            if let std::collections::hash_map::Entry::Vacant(entry) =
                plan.appearances.entry(HAIR_SLOT)
            {
                if let Some(hair) = next.wardrobe.cur_use_appearances.get(&HAIR_SLOT) {
                    entry.insert(*hair);
                }
            }
            error = commit_state(
                state,
                &role,
                role.appearance.clone(),
                next,
                Vec::new(),
                "save-plan",
            )
            .await
            .map_or(ERROR_CONFLICT, |_| 0);
            if error == 0 {
                sync(state, session_id).await;
            }
        }
    }
    state.send_game(
        session_id,
        SAVE_PLAN,
        &WardRobeSaveAppearancePlanRes {
            result: error,
            req: Some(request),
        },
    );
}

async fn apply_plan(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = WardRobeApplyAppearancePlanReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let data = state.world_data.data();
    let now = crate::now_ms() as i64;
    let plan = (0..5)
        .contains(&request.index)
        .then(|| {
            role.appearance
                .wardrobe
                .appearance_plans
                .get(&request.index)
        })
        .flatten();
    let mut error = match plan {
        None => ERROR_PARAMETER,
        Some(plan) if !plan.is_unlock => ERROR_FEATURE,
        Some(plan) => validate_map(data, &role, &role.appearance, &plan.appearances, now),
    };
    if error == 0 {
        if let Some(plan) = plan {
            let mut next = role.appearance.clone();
            next.wardrobe.cur_use_appearances = plan
                .appearances
                .iter()
                .filter(|(_, id)| **id != 0)
                .map(|(slot, id)| (*slot, *id))
                .collect();
            if let std::collections::hash_map::Entry::Vacant(entry) =
                next.wardrobe.cur_use_appearances.entry(HAIR_SLOT)
            {
                if let Some(hair) = role.appearance.wardrobe.cur_use_appearances.get(&HAIR_SLOT) {
                    entry.insert(*hair);
                }
            }
            error = commit_state(
                state,
                &role,
                role.appearance.clone(),
                next,
                Vec::new(),
                "apply-plan",
            )
            .await
            .map_or(ERROR_CONFLICT, |_| 0);
            if error == 0 {
                sync(state, session_id).await;
                publish_entity(state, session_id, true).await;
            }
        }
    }
    state.send_game(
        session_id,
        APPLY_PLAN,
        &WardRobeApplyAppearancePlanRes {
            result: error,
            req: Some(request),
        },
    );
}

async fn set_like(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = WardRobeSetLikeReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let data = state.world_data.data();
    let mut error = if appearance_row(data, request.appreance_id).is_none()
        || !(0..=1).contains(&request.op_type)
    {
        ERROR_PARAMETER
    } else {
        0
    };
    if error == 0 {
        let mut next = role.appearance.clone();
        if request.op_type == 0 {
            next.wardrobe
                .like_appearance
                .insert(request.appreance_id, 0);
        } else {
            next.wardrobe.like_appearance.remove(&request.appreance_id);
        }
        error = commit_state(
            state,
            &role,
            role.appearance.clone(),
            next,
            Vec::new(),
            "like",
        )
        .await
        .map_or(ERROR_CONFLICT, |_| 0);
        if error == 0 {
            sync(state, session_id).await;
        }
    }
    state.send_game(session_id, SET_LIKE, &WardRobeSetLikeResp { result: error });
}

async fn redeem(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = WardRobeRedeemUnlockAppearanceReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let data = state.world_data.data();
    let now = crate::now_ms() as i64;
    let mut error = validate_appearance(
        data,
        &role,
        &role.appearance,
        request.appearance_id,
        false,
        now,
    );
    let costs = materials(data, request.appearance_id);
    if error == 0 && owns(&role.appearance, request.appearance_id, now) {
        error = ERROR_OWNED;
    }
    if error == 0 && costs.is_empty() {
        error = ERROR_FEATURE;
    }
    if error == 0 {
        let mut next = role.appearance.clone();
        next.wardrobe.all_light_up_appearances.insert(
            request.appearance_id,
            DbAppearanceInfo {
                appearance_id: request.appearance_id,
                overdue_time_ms: 0,
            },
        );
        let mount = system_mount(data, request.appearance_id);
        if mount > 0 {
            next.mounts.mounts.insert(
                mount,
                DbMount {
                    mount_id: mount,
                    unique_id: mount,
                    r#type: slot_of(data, mount),
                    ..Default::default()
                },
            );
            next.mounts
                .mount_ids
                .entry(slot_of(data, mount))
                .or_insert(MountInfo {
                    mount_id: mount,
                    is_riding: false,
                });
            let linked = mount_appearance(data, mount);
            if linked != 0 {
                next.wardrobe
                    .all_light_up_appearances
                    .entry(linked)
                    .or_insert(DbAppearanceInfo {
                        appearance_id: linked,
                        overdue_time_ms: 0,
                    });
            }
        }
        error = match commit_state(state, &role, role.appearance.clone(), next, costs, "redeem")
            .await
        {
            Ok(_) => 0,
            Err(ro3_db::DbError::Commit(message)) if message == "appearance materials short" => {
                ERROR_SHORT
            }
            Err(_) => ERROR_CONFLICT,
        };
        if error == 0 {
            state.send_game(
                session_id,
                UNLOCK_NOTICE,
                &WardRobeUnLockNtf {
                    appearance_id: request.appearance_id,
                },
            );
            state.send_items_sync(session_id).await;
            sync(state, session_id).await;
        }
    }
    state.send_game(
        session_id,
        REDEEM,
        &WardRobeRedeemUnlockAppearanceResp { result: error },
    );
}

async fn mount_set(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = PlayerMountsSetCfgReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let data = state.world_data.data();
    let slot = if request.tp == Ro3RiderType::None as i32 {
        SYSTEM_SLOT
    } else {
        request.tp
    };
    let mut error = if !(SYSTEM_SLOT..=BATTLE_SLOT).contains(&slot) {
        ERROR_PARAMETER
    } else if request.mount_id != 0
        && (slot_of(data, i64::from(request.mount_id)) != slot
            || !mount_owned(&role.appearance, slot, request.mount_id.into()))
    {
        ERROR_FEATURE
    } else {
        0
    };
    let riding = role
        .appearance
        .mounts
        .mount_ids
        .get(&slot)
        .is_some_and(|choice| choice.is_riding);
    if error == 0 {
        let mut next = role.appearance.clone();
        next.mounts.mount_ids.insert(
            slot,
            MountInfo {
                mount_id: i64::from(request.mount_id),
                is_riding: riding && request.mount_id != 0,
            },
        );
        error = commit_state(
            state,
            &role,
            role.appearance.clone(),
            next,
            Vec::new(),
            "mount-set",
        )
        .await
        .map_or(ERROR_CONFLICT, |_| 0);
        if error == 0 {
            sync(state, session_id).await;
            publish_entity(state, session_id, false).await;
        }
    }
    state.send_game(
        session_id,
        MOUNT_SET,
        &PlayerMountsSetCfgResp {
            result: error,
            change_tp: i64::from(slot),
            mount_id: request.mount_id,
        },
    );
}

async fn mount_ride(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = PlayerRiderMountReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let tp = request.tp;
    let slot = if tp < ERiderType::OffBattle as i32 {
        SYSTEM_SLOT
    } else {
        BATTLE_SLOT
    };
    let on = tp == ERiderType::OnSystem as i32 || tp == ERiderType::OnBattle as i32;
    let selected = role
        .appearance
        .mounts
        .mount_ids
        .get(&slot)
        .map(|choice| choice.mount_id)
        .unwrap_or(0);
    let mut error = if !state.role_function_open(&role, 27) {
        ERROR_FEATURE
    } else if !(0..=3).contains(&tp) {
        ERROR_PARAMETER
    } else if on && !mount_owned(&role.appearance, slot, selected) {
        ERROR_FEATURE
    } else {
        0
    };
    if error == 0 {
        let mut next = role.appearance.clone();
        for (key, choice) in &mut next.mounts.mount_ids {
            if *key == slot {
                choice.is_riding = on;
            } else if on && slot == BATTLE_SLOT {
                choice.is_riding = false;
            }
        }
        error = commit_state(
            state,
            &role,
            role.appearance.clone(),
            next,
            Vec::new(),
            "mount-ride",
        )
        .await
        .map_or(ERROR_CONFLICT, |_| 0);
        if error == 0 {
            sync(state, session_id).await;
            let rider = rider_mount(state.world_data.data(), &role.appearance);
            let change = EntityBase {
                uuid: role.row.id as u64,
                cur_rider: rider,
                notify_type: entity_base::NotifyType::Rider as i32,
                ..Default::default()
            };
            state.send_game(session_id, msg_id::ENTITY_BASE_CHANGE, &change);
            publish_entity(state, session_id, false).await;
        }
    }
    state.send_game(
        session_id,
        MOUNT_RIDE,
        &PlayerRiderMountResp { result: error, tp },
    );
}

pub(crate) fn rider_mount(data: &GameData, appearance: &AppearanceState) -> i64 {
    appearance
        .mounts
        .mount_ids
        .iter()
        .filter(|(_, choice)| choice.is_riding)
        .filter_map(|(slot, choice)| {
            mount_row(data, choice.mount_id)?;
            Some((*slot, choice.mount_id))
        })
        .min_by_key(|(slot, _)| *slot)
        .map(|(_, id)| id)
        .unwrap_or(0)
}

pub(crate) async fn publish_entity(state: &mut LoopState, session_id: u64, wardrobe: bool) {
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let mut entity = EntityBase {
        uuid: role.row.id as u64,
        cur_rider: rider_mount(state.world_data.data(), &role.appearance),
        ..Default::default()
    };
    if wardrobe {
        entity.cur_use_appearances = role.appearance.wardrobe.cur_use_appearances.clone();
        entity.notify_type = entity_base::NotifyType::WardRobe as i32;
    } else {
        entity.notify_type = entity_base::NotifyType::Rider as i32;
    }
    let (scene, instance_id, pos) = (role.scene, role.instance_id, role.pos);
    state.broadcast_entity_at_instance(
        scene,
        instance_id,
        crate::aoi::Entity::Role(role.row.id),
        pos,
        0,
        msg_id::ENTITY_BASE_CHANGE,
        &entity,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{checkpoint_fixture, checkpoint_state, TestRoot};
    use ro3_db::{Db, DbConfig, ItemRow};
    use std::collections::HashMap;
    use std::sync::Arc;

    struct Fixture {
        state: LoopState,
        rx: tokio::sync::mpsc::Receiver<ro3_net::Outbound>,
        _cleanup: TestRoot,
    }

    impl Fixture {
        async fn new() -> Self {
            let (root, roles, _) = checkpoint_fixture();
            std::fs::write(
                root.join("data/config/WardRobeConfig.json"),
                serde_json::to_vec(&serde_json::json!({
                    "7": {"_iID": 7, "_iType": 7, "_iSexNeed": 1, "_iDefaultLightUp": 1},
                    "100": {"_iID": 100, "_iType": 6, "_iSystemID": 2000001, "_iSexNeed": 0,
                        "_kMaterial": [[9001, 1]], "_iFashionScore": 10},
                    "101": {"_iID": 101, "_iType": 4, "_iSexNeed": 0,
                        "_kMaterial": [[9001, 1]], "_iFashionScore": 10},
                    "200": {"_iID": 200, "_iType": 4, "_iSystemID": 2000001,
                        "_iSexNeed": 0, "_iFashionScore": 20}
                }))
                .unwrap(),
            )
            .unwrap();
            std::fs::write(
                root.join("data/config/MountsConfig.json"),
                serde_json::to_vec(&serde_json::json!({
                    "2000001": {"_iID": 2000001, "_kJob": [0], "_iSubType": 1}
                }))
                .unwrap(),
            )
            .unwrap();
            let data = Arc::new(ro3_data::WorldData::new(Arc::new(
                ro3_data::GameData::load(root.join("data")),
            )));
            let (mut state, _) = checkpoint_state(roles, data).await;
            let (tx, mut rx) = tokio::sync::mpsc::channel(256);
            state.sessions.get_mut(&1).unwrap().channel = ro3_net::ChannelHandle::test_channel(tx);
            login(&mut state, 1).await;
            while rx.try_recv().is_ok() {}
            let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
            let item = ItemRow {
                guid: 1,
                entry: 9001,
                stack: 2,
                pack: 1,
                sort: 1,
                expire_tm: 0,
                is_locked: false,
                bind_type: 0,
                bind_expire: 0,
                grid: 0,
                attrs: Default::default(),
                enchantments: Default::default(),
            };
            state
                .roles
                .save_bag(role_id, vec![item.clone()], Vec::new())
                .await
                .unwrap();
            state
                .sessions
                .get_mut(&1)
                .unwrap()
                .role
                .as_mut()
                .unwrap()
                .items = vec![item];
            Self {
                state,
                rx,
                _cleanup: TestRoot(root),
            }
        }

        fn role(&self) -> &RoleInWorld {
            self.state.sessions[&1].role.as_ref().unwrap()
        }

        async fn send(&mut self, id: u32, body: &[u8]) {
            request(&mut self.state, 1, id, body).await;
        }

        async fn response<M: prost::Message + Default>(&mut self, id: u32) -> M {
            loop {
                let (actual, payload) =
                    crate::tests::test_game_frame(self.rx.recv().await.unwrap());
                if actual == id {
                    return M::decode(payload.as_slice()).unwrap();
                }
            }
        }
    }

    #[tokio::test]
    async fn wardrobe_redeem_use_plan_and_mount_ride_survive_reload() {
        let mut fixture = Fixture::new().await;
        assert!(fixture
            .role()
            .appearance
            .wardrobe
            .all_light_up_appearances
            .contains_key(&7));
        assert_eq!(fixture.role().appearance.wardrobe.appearance_plans.len(), 5);
        fixture
            .send(
                REDEEM,
                &WardRobeRedeemUnlockAppearanceReq { appearance_id: 101 }.encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<WardRobeRedeemUnlockAppearanceResp>(REDEEM)
                .await
                .result,
            0
        );
        assert_eq!(fixture.role().items.len(), 1);
        assert_eq!(fixture.role().items[0].stack, 1);
        assert!(!fixture
            .role()
            .appearance
            .mounts
            .mounts
            .contains_key(&2_000_001));
        fixture
            .send(
                REDEEM,
                &WardRobeRedeemUnlockAppearanceReq { appearance_id: 101 }.encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<WardRobeRedeemUnlockAppearanceResp>(REDEEM)
                .await
                .result,
            ERROR_OWNED
        );

        fixture
            .send(
                USE,
                &WardRobeUseAppearanceReq {
                    appearance_ids: vec![101],
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<WardRobeUseAppearanceRes>(USE)
                .await
                .result,
            0
        );
        assert_eq!(
            fixture
                .role()
                .appearance
                .wardrobe
                .cur_use_appearances
                .get(&4),
            Some(&101)
        );
        fixture
            .send(
                SAVE_PLAN,
                &WardRobeSaveAppearancePlanReq {
                    index: 1,
                    appearances: HashMap::from([(4, 101), (7, 7)]),
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<WardRobeSaveAppearancePlanRes>(SAVE_PLAN)
                .await
                .result,
            0
        );
        fixture
            .send(
                USE,
                &WardRobeUseAppearanceReq {
                    appearance_ids: vec![7],
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<WardRobeUseAppearanceRes>(USE)
                .await
                .result,
            0
        );
        fixture
            .send(
                APPLY_PLAN,
                &WardRobeApplyAppearancePlanReq { index: 1 }.encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<WardRobeApplyAppearancePlanRes>(APPLY_PLAN)
                .await
                .result,
            0
        );
        assert_eq!(
            fixture
                .role()
                .appearance
                .wardrobe
                .cur_use_appearances
                .get(&4),
            Some(&101)
        );

        fixture
            .send(
                REDEEM,
                &WardRobeRedeemUnlockAppearanceReq { appearance_id: 100 }.encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<WardRobeRedeemUnlockAppearanceResp>(REDEEM)
                .await
                .result,
            0
        );
        assert!(fixture
            .role()
            .appearance
            .mounts
            .mounts
            .contains_key(&2_000_001));
        fixture
            .send(
                MOUNT_SET,
                &PlayerMountsSetCfgReq {
                    tp: Ro3RiderType::System as i32,
                    mount_id: 2_000_001,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<PlayerMountsSetCfgResp>(MOUNT_SET)
                .await
                .result,
            0
        );
        fixture
            .send(
                MOUNT_RIDE,
                &PlayerRiderMountReq {
                    tp: ERiderType::OnSystem as i32,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<PlayerRiderMountResp>(MOUNT_RIDE)
                .await
                .result,
            0
        );
        assert_eq!(
            rider_mount(fixture.state.world_data.data(), &fixture.role().appearance),
            2_000_001
        );

        let role_id = fixture.role().row.id;
        let expected = fixture.role().appearance.clone();
        let stored = fixture
            .state
            .appearance_store
            .load(role_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored, expected);
        drop(fixture.state);
        let reopened = Db::open(DbConfig::new(fixture._cleanup.0.join("prontera.db"))).unwrap();
        let store = ro3_db::AppearanceStore::new(Arc::new(reopened));
        assert_eq!(store.load(role_id).await.unwrap().unwrap(), expected);
    }

    #[tokio::test]
    async fn wardrobe_refusals_and_failed_payment_leave_state_and_materials_unchanged() {
        let mut fixture = Fixture::new().await;
        let before = fixture.role().appearance.clone();
        fixture
            .send(
                USE,
                &WardRobeUseAppearanceReq {
                    appearance_ids: vec![100],
                }
                .encode_to_vec(),
            )
            .await;
        assert_ne!(
            fixture
                .response::<WardRobeUseAppearanceRes>(USE)
                .await
                .result,
            0
        );
        fixture
            .send(
                REDEEM,
                &WardRobeRedeemUnlockAppearanceReq { appearance_id: 999 }.encode_to_vec(),
            )
            .await;
        assert_ne!(
            fixture
                .response::<WardRobeRedeemUnlockAppearanceResp>(REDEEM)
                .await
                .result,
            0
        );
        fixture
            .send(
                MOUNT_RIDE,
                &PlayerRiderMountReq {
                    tp: ERiderType::OnSystem as i32,
                }
                .encode_to_vec(),
            )
            .await;
        assert_ne!(
            fixture
                .response::<PlayerRiderMountResp>(MOUNT_RIDE)
                .await
                .result,
            0
        );
        assert_eq!(fixture.role().appearance, before);
        assert_eq!(fixture.role().items[0].stack, 2);
        let role_id = fixture.role().row.id;
        fixture
            .state
            .roles
            .save_bag(role_id, Vec::new(), Vec::new())
            .await
            .unwrap();
        fixture
            .state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .items
            .clear();
        fixture
            .send(
                REDEEM,
                &WardRobeRedeemUnlockAppearanceReq { appearance_id: 100 }.encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<WardRobeRedeemUnlockAppearanceResp>(REDEEM)
                .await
                .result,
            ERROR_SHORT
        );
        assert_eq!(fixture.role().appearance, before);
        assert_eq!(
            fixture
                .state
                .appearance_store
                .load(role_id)
                .await
                .unwrap()
                .unwrap(),
            before
        );
    }

    #[tokio::test]
    async fn career_special_lease_cancel_and_battle_mount_are_atomic() {
        let mut fixture = Fixture::new().await;
        for (name, value) in [
            (
                "CartRemouldTable",
                serde_json::json!({
                    "3001": {"_iID": 3001, "_iType": 2, "_iSubType": 5, "_kProfessionID": [1000], "_iUnlockBaseLv": 10},
                    "3002": {"_iID": 3002, "_iType": 1, "_iSubType": 1, "_iPendantId": 5001, "_kProfessionID": [1000], "_iUnlockBaseLv": 10}
                }),
            ),
            ("PendantConfig", serde_json::json!({"5001": {"_iID": 5001}})),
            (
                "FunctionConfig",
                serde_json::json!({"16": {"_iID": 16}, "27": {"_iID": 27}}),
            ),
        ] {
            std::fs::write(
                fixture._cleanup.0.join(format!("data/config/{name}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        fixture.state.world_data = Arc::new(ro3_data::WorldData::new(Arc::new(
            ro3_data::GameData::load(fixture._cleanup.0.join("data")),
        )));
        let role_id = fixture.role().row.id;
        fixture
            .state
            .roles
            .save_progress(role_id, 10, 0, 1, 0)
            .await
            .unwrap();
        fixture
            .state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .row
            .level = 10;
        fixture
            .send(
                CAREER_LEASE,
                &LeaseCareerSpecialItemReq {
                    cart_remould_cfg_id: 3001,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<LeaseCareerSpecialItemRsp>(CAREER_LEASE)
                .await
                .err_code,
            0
        );
        assert_eq!(
            fixture
                .role()
                .appearance
                .career_special
                .mounts_slot
                .as_ref()
                .unwrap()
                .cart_remould_cfg,
            3001
        );
        assert_eq!(
            fixture.role().appearance.mounts.mount_ids[&BATTLE_SLOT].mount_id,
            3001
        );
        fixture
            .send(
                MOUNT_RIDE,
                &PlayerRiderMountReq {
                    tp: ERiderType::OnBattle as i32,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<PlayerRiderMountResp>(MOUNT_RIDE)
                .await
                .result,
            0
        );
        assert_eq!(
            rider_mount(fixture.state.world_data.data(), &fixture.role().appearance),
            3001
        );
        fixture
            .send(
                CAREER_LEASE,
                &LeaseCareerSpecialItemReq {
                    cart_remould_cfg_id: 3002,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<LeaseCareerSpecialItemRsp>(CAREER_LEASE)
                .await
                .err_code,
            0
        );
        assert_eq!(
            career_pendants(fixture.state.world_data.data(), &fixture.role().appearance),
            vec![5001]
        );
        fixture
            .send(
                CAREER_CANCEL,
                &CancelLeaseCareerSpecialItemReq {
                    cart_remould_cfg_id: 3002,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<CancelLeaseCareerSpecialItemRsp>(CAREER_CANCEL)
                .await
                .err_code,
            0
        );
        fixture
            .send(
                CAREER_CANCEL,
                &CancelLeaseCareerSpecialItemReq {
                    cart_remould_cfg_id: 3001,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<CancelLeaseCareerSpecialItemRsp>(CAREER_CANCEL)
                .await
                .err_code,
            0
        );
        assert_eq!(
            fixture.role().appearance.mounts.mount_ids[&BATTLE_SLOT].mount_id,
            0
        );
        assert_eq!(
            fixture
                .state
                .appearance_store
                .load(role_id)
                .await
                .unwrap()
                .unwrap(),
            fixture.role().appearance
        );
        let mut items = fixture.role().items.clone();
        items.push(ItemRow {
            guid: 50,
            entry: 9001,
            stack: 1,
            pack: 100,
            sort: 50,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        });
        fixture
            .state
            .roles
            .save_bag(role_id, items.clone(), fixture.role().currency.clone())
            .await
            .unwrap();
        fixture
            .state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .items = items;
        fixture
            .send(
                CAREER_LEASE,
                &LeaseCareerSpecialItemReq {
                    cart_remould_cfg_id: 3002,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<LeaseCareerSpecialItemRsp>(CAREER_LEASE)
                .await
                .err_code,
            0
        );
        fixture
            .send(
                CAREER_CANCEL,
                &CancelLeaseCareerSpecialItemReq {
                    cart_remould_cfg_id: 3002,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<CancelLeaseCareerSpecialItemRsp>(CAREER_CANCEL)
                .await
                .err_code,
            ERROR_SPECIAL_CART
        );
    }
}
