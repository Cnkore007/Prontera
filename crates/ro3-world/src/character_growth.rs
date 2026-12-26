//! Pet roster, progression, lineup and incubation protocol.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};

use prost::Message;
use rand::Rng;
use ro3_data::{int, GameData};
use ro3_db::{CharacterGrowthCommit, CharacterGrowthState, DbError, EconomyCommit};
use ro3_proto::romsg::{
    db_emblem_info_increment, db_paragon_level_increment, db_pet_info_increment,
    db_totem_info_increment, CombineTotemReq, CombineTotemResp, DbEmblemInfoIncrement,
    DbEmblemPlan, DbIncubateHistory, DbIncubateInfo, DbParagonLevelIncrement, DbPetInfo,
    DbPetInfoIncrement, DbPetSetUpPlan, DbSlotInfo, DbTotemInfoIncrement, EPetLvUpType,
    EmbleSwitchPlanReq, EmbleSwitchPlanResp, EmblemPlanChangeNameReq, EmblemPlanChangeNameResp,
    ParagonLevelAllocatePointReq, ParagonLevelAllocatePointResp, ParagonLevelResetAllReq,
    ParagonLevelResetAllResp, ParagonLevelResetSingleReq, ParagonLevelResetSingleResp,
    ParagonLevelRuneInstallReq, ParagonLevelRuneInstallResp, ParagonLevelRuneRemoveReq,
    ParagonLevelRuneRemoveResp, PetBreakRes, PetChangePlanNameReq, PetChangePlanNameResp,
    PetCollectActiveReq, PetCollectActiveRes, PetCombineReq, PetCombineResp, PetData, PetEggAccReq,
    PetEggAccRes, PetEggRewardItem, PetEggRewardReq, PetEggRewardRes, PetGenEggReq, PetGenEggRes,
    PetLvUpReq, PetLvUpResp, PetProgressUpReq, PetProgressUpResp, PetRebirthReq, PetRebirthResp,
    PetStarUpReq, PetStarUpResp, PetStateUpdateReq, PetStateUpdateResp, PetSwitchPlanReq,
    PetSwitchPlanResp, RefineTotemAttrReq, RefineTotemAttrResp, RefineTotemSkillReq,
    RefineTotemSkillResp, SetDownEmblemReq, SetDownEmblemResp, SetUpEmblemReq, SetUpEmblemResp,
    SetUpTotemReq, SetUpTotemResp, TotemAppraiseReq, TotemAppraiseResp, TotemChangeTotemNameReq,
    TotemChangeTotemNameResp, TotemPlan, TotemSwapReq, TotemSwapResp, TotemSwitchPlanReq,
    TotemSwitchPlanResp, UpgradeEmblemReq, UpgradeEmblemResp, UpgradeTotemSystemReq,
    UpgradeTotemSystemResp,
};
use tracing::warn;

use crate::{LoopState, RoleInWorld};

pub const PET_SYNC: u32 = 5017;
pub const PET_LEVEL: u32 = 33302;
pub const PET_PROGRESS: u32 = 33303;
pub const PET_STAR: u32 = 33304;
pub const PET_BREAK: u32 = 33323;
pub const PET_COMBINE: u32 = 33308;
pub const PET_REBIRTH: u32 = 33310;
pub const PET_LINEUP: u32 = 33311;
pub const PET_SWITCH_PLAN: u32 = 33314;
pub const PET_RENAME_PLAN: u32 = 33315;
pub const PET_ROOM_LEVEL: u32 = 33316;
pub const PET_OPEN_ROOM: u32 = 33317;
pub const PET_GENERATE_EGG: u32 = 33318;
pub const PET_COLLECT_EGG: u32 = 33319;
pub const PET_SKIP_ANIM: u32 = 33320;
pub const PET_ACCELERATE_EGG: u32 = 33322;
pub const PET_ACTIVATE: u32 = 33324;
pub const TOTEM_SYNC: u32 = 5032;
pub const TOTEM_SETUP: u32 = 82362;
pub const TOTEM_REFINE: u32 = 82363;
pub const TOTEM_LEARN: u32 = 82364;
pub const TOTEM_UPGRADE: u32 = 82365;
pub const TOTEM_COMBINE: u32 = 82366;
pub const TOTEM_SWITCH_PLAN: u32 = 82367;
pub const TOTEM_RENAME_PLAN: u32 = 82368;
pub const TOTEM_SWAP: u32 = 82369;
pub const TOTEM_APPRAISE: u32 = 82370;
pub const EMBLEM_SYNC: u32 = 5005;
pub const EMBLEM_SETUP: u32 = 82422;
pub const EMBLEM_SETDOWN: u32 = 82423;
pub const EMBLEM_UPGRADE: u32 = 82424;
pub const EMBLEM_SWITCH_PLAN: u32 = 82425;
pub const EMBLEM_RENAME_PLAN: u32 = 82426;
pub const PARAGON_SYNC: u32 = 5015;
pub const PARAGON_ALLOCATE: u32 = 83101;
pub const PARAGON_INSTALL: u32 = 83102;
pub const PARAGON_REMOVE: u32 = 83103;
pub const PARAGON_RESET_ALL: u32 = 83104;
pub const PARAGON_RESET_SINGLE: u32 = 83105;
const ERROR_PARAMETER: i32 = 82;
const ERROR_FEATURE: i32 = 2057;
const ERROR_SHORT: i32 = 154;
const ERROR_CONFLICT: i32 = 1972;
const ERROR_ITEM_MISSING: i32 = 150;
const ERROR_PET: i32 = 1853;
const ERROR_PLAN: i32 = 1878;
const ERROR_TOTEM: i32 = 2401;
const ERROR_TOTEM_MISMATCH: i32 = 2404;
const ERROR_TOTEM_ATTRIBUTE: i32 = 2405;
const ERROR_TOTEM_SKILL: i32 = 2406;
const ERROR_TOTEM_COMBINE: i32 = 2409;
const ERROR_TOTEM_JOB: i32 = 2410;
const ERROR_TOTEM_PLAN: i32 = 2412;
const ERROR_APPRAISE: i32 = 651;
const ERROR_UNAPPRAISED: i32 = 653;
const ERROR_SLOT: i32 = 1806;
const ERROR_SLOT_SEALED: i32 = 1811;
const ERROR_ATTEMPTS: i32 = 2065;
const ERROR_EMBLEM: i32 = 3301;
const ERROR_EMBLEM_SLOT: i32 = 3302;
const ERROR_EMBLEM_EMPTY: i32 = 3305;
const ERROR_EMBLEM_DEPLOYED: i32 = 3306;
const ERROR_EMBLEM_MAX: i32 = 3307;
const ERROR_NAME: i32 = 32;
const BOOKS: [(i32, i64); 3] = [(1250701, 500), (1250702, 10_000), (1250703, 100_000)];
const ERROR_ITEM_LOCKED: i32 = 3357;
const ERROR_EQUIPPED: i32 = 663;
const ERROR_MAX_LEVEL: i32 = 1401;
static NEXT_OPERATION: AtomicU64 = AtomicU64::new(1);

fn new_pet(id: i32) -> PetData {
    PetData {
        pet_id: id,
        level: 1,
        star: 1,
        ..Default::default()
    }
}

fn normalize(pets: &mut DbPetInfo) -> bool {
    let mut changed = !pets.inited || pets.incubation_lv == 0 || pets.on_open_ui_room_lv == 0;
    pets.inited = true;
    pets.incubation_lv = pets.incubation_lv.max(1);
    pets.on_open_ui_room_lv = pets.on_open_ui_room_lv.max(1);
    if !pets.setup_plans.contains_key(&0) {
        if let Some(only) = pets.setup_plans.remove(&1) {
            pets.setup_plans.insert(0, only);
            if pets.current_plan == 1 {
                pets.current_plan = 0;
            }
        }
    }
    for index in 0..5 {
        if let std::collections::hash_map::Entry::Vacant(entry) = pets.setup_plans.entry(index) {
            entry.insert(DbPetSetUpPlan::default());
            changed = true;
        }
    }
    if !(0..5).contains(&pets.current_plan) {
        pets.current_plan = 0;
        changed = true;
    }
    let owned = pets.list_pet.keys().copied().collect::<BTreeSet<_>>();
    for plan in pets.setup_plans.values_mut() {
        for map in [&mut plan.set_up_pets, &mut plan.support_pets] {
            map.retain(|_, id| owned.contains(id));
        }
    }
    changed
}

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

fn star_row(data: &GameData, id: i32, star: i32, progress: i32) -> Option<&serde_json::Value> {
    data.table("PetStarConfig").values().find(|row| {
        int(row, "_iPetID") == i64::from(id)
            && int(row, "_iStar") == i64::from(star)
            && int(row, "_iStage") == i64::from(progress)
    })
}

fn piece(data: &GameData, id: i32, star: i32, progress: i32) -> Vec<(i32, i64)> {
    star_row(data, id, star, progress)
        .and_then(|row| row.get("_kPiece"))
        .and_then(serde_json::Value::as_array)
        .and_then(|pair| {
            let [entry, count] = pair.as_slice() else {
                return None;
            };
            let entry = entry.as_i64().filter(|id| *id > 0)?;
            let count = count.as_i64().filter(|count| *count > 0)?;
            Some(vec![(entry as i32, count)])
        })
        .unwrap_or_default()
}

fn pet_row(data: &GameData, id: i32) -> Option<&serde_json::Value> {
    data.row("PetBaseConfig", i64::from(id))
}

fn book_need(data: &GameData, pet: &PetData, count: i32) -> Option<(i32, i64)> {
    let mut level = pet.level;
    let mut needed = -pet.level_exp;
    for _ in 0..count {
        let row = data
            .table("PetExpConfig")
            .values()
            .find(|row| int(row, "_iLv") == i64::from(level))?;
        let exp = int(row, "_iExp");
        if exp <= 0 {
            return None;
        }
        needed += exp;
        level += 1;
    }
    Some((level, needed))
}

fn remaining(data: &GameData, pets: &DbPetInfo, egg: &DbIncubateInfo, now: i64) -> i64 {
    data.row("PetIncubationRoomConfig", pets.incubation_lv)
        .map(|row| {
            (int(row, "_iIncubateTime") - (now - egg.incubate_time).max(0) - egg.acc_time).max(0)
        })
        .unwrap_or(i64::MAX)
}

fn egg_slot_open(data: &GameData, pets: &DbPetInfo, slot: i64) -> bool {
    slot > 0
        && data.table("PetIncubationRoomConfig").values().any(|row| {
            int(row, "_iLv") <= pets.incubation_lv
                && row
                    .get("_iUnlockSlot")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|slots| slots.iter().any(|value| value.as_i64() == Some(slot)))
        })
}

pub(crate) async fn login(state: &mut LoopState, session_id: u64) {
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let mut growth = state
        .growth_store
        .load(role.row.id)
        .await
        .unwrap_or(None)
        .unwrap_or_default();
    let mut changed = normalize(&mut growth.pets);
    if normalize_schemes(state.world_data.data(), &mut growth) {
        changed = true;
    }
    if changed {
        let expected = growth.revision;
        growth.revision += 1;
        if let Err(error) = state
            .growth_store
            .commit(
                role.row.id,
                CharacterGrowthCommit {
                    expected_revision: expected,
                    state: growth,
                    costs: Vec::new(),
                    grants: Vec::new(),
                    stackable_grants: Vec::new(),
                    reward_items: Default::default(),
                    stack_limit: 99,
                    item_updates: Vec::new(),
                    grant_items: Vec::new(),
                    receipt: None,
                },
            )
            .await
        {
            warn!(session_id, %error, "pet login normalization failed");
        }
    }
    if let Some(role) = state
        .sessions
        .get_mut(&session_id)
        .and_then(|session| session.role.as_mut())
    {
        role.growth = state
            .growth_store
            .load(role.row.id)
            .await
            .unwrap_or(None)
            .unwrap_or_default();
    }
    sync(state, session_id).await;
    sync_schemes(state, session_id).await;
    sync_paragon(state, session_id).await;
}

async fn commit_growth(
    state: &mut LoopState,
    role: &RoleInWorld,
    growth: CharacterGrowthState,
    costs: Vec<(i32, i64)>,
    grants: Vec<(i32, i64)>,
) -> Result<CharacterGrowthState, DbError> {
    commit_growth_with_rewards(state, role, growth, costs, grants).await
}

async fn commit_growth_with_rewards(
    state: &mut LoopState,
    role: &RoleInWorld,
    growth: CharacterGrowthState,
    costs: Vec<(i32, i64)>,
    grants: Vec<(i32, i64)>,
) -> Result<CharacterGrowthState, DbError> {
    commit_growth_with_updates(state, role, growth, costs, grants, Vec::new(), Vec::new()).await
}

async fn commit_growth_with_updates(
    state: &mut LoopState,
    role: &RoleInWorld,
    mut growth: CharacterGrowthState,
    costs: Vec<(i32, i64)>,
    grants: Vec<(i32, i64)>,
    item_updates: Vec<ro3_db::ItemRow>,
    grant_items: Vec<ro3_db::ItemRow>,
) -> Result<CharacterGrowthState, DbError> {
    growth.revision += 1;
    let stack_limit = growth_grants_stack_limit(state.world_data.data(), &grants);
    let receipt = growth_receipt(role, &growth, &costs, &grants);
    let mut rewards = crate::reward_items::reward_items(state.world_data.data(), &grants)
        .map_err(|error| DbError::Commit(format!("{error}: {grants:?}")))?;
    for item in grant_items {
        rewards.instances.push(ro3_db::InstanceGrant {
            item,
            capacity: 500,
        });
    }
    let committed = state
        .growth_store
        .commit(
            role.row.id,
            CharacterGrowthCommit {
                expected_revision: growth.revision - 1,
                state: growth.clone(),
                costs,
                grants: Vec::new(),
                stackable_grants: Vec::new(),
                reward_items: rewards,
                stack_limit,
                item_updates,
                grant_items: Vec::new(),
                receipt: Some(receipt),
            },
        )
        .await?;
    if let Some(live) = state.sessions.values_mut().find_map(|session| {
        session
            .role
            .as_mut()
            .filter(|live| live.row.id == role.row.id)
    }) {
        live.growth = committed.clone();
        live.items = state
            .roles
            .load_items(role.row.id)
            .await
            .unwrap_or_else(|_| live.items.clone());
    }
    Ok(committed)
}

fn growth_receipt(
    role: &RoleInWorld,
    growth: &CharacterGrowthState,
    costs: &[(i32, i64)],
    grants: &[(i32, i64)],
) -> EconomyCommit {
    use sha2::{Digest, Sha256};
    let sequence = NEXT_OPERATION.fetch_add(1, Ordering::Relaxed);
    let source = format!(
        "character-growth:{}:{}:{}:{}",
        role.row.id,
        growth.revision,
        crate::now_ms(),
        sequence
    );
    let mut intent = serde_json::to_vec(&(costs, grants)).unwrap_or_default();
    intent.extend(growth.pets.encode_to_vec());
    intent.extend(growth.totems.encode_to_vec());
    intent.extend(growth.emblems.encode_to_vec());
    intent.extend(growth.paragon.encode_to_vec());
    EconomyCommit {
        operation_id: source.clone(),
        actor_account: role.row.account.clone(),
        actor_role: role.row.id,
        command_kind: "character-growth".into(),
        request_fingerprint: hex::encode(Sha256::digest(&intent)),
        source_key: source.clone(),
        intent_hash: hex::encode(Sha256::digest(&intent)),
        intent_payload: intent,
        outcome: growth.pets.encode_to_vec(),
        child_receipts: Vec::new(),
        before_revisions: (growth.revision - 1).to_string(),
        after_revisions: growth.revision.to_string(),
        leg_count: (costs.len() + grants.len() + 1) as i64,
        effective_utc_ms: crate::now_ms() as i64,
    }
}

fn growth_grants_stack_limit(data: &GameData, grants: &[(i32, i64)]) -> i32 {
    grants
        .iter()
        .filter_map(|(entry, _)| data.row("ItemConfig", i64::from(*entry)))
        .map(|row| int(row, "_iStackLimit").max(1) as i32)
        .min()
        .unwrap_or(99)
}

fn increment(pets: &DbPetInfo, version: i64) -> DbPetInfoIncrement {
    use db_pet_info_increment as inc;
    DbPetInfoIncrement {
        version,
        sync_all_mark: true,
        list_pet: pets
            .list_pet
            .iter()
            .map(|(id, pet)| {
                (
                    *id,
                    inc::ListPetFieldIncrement {
                        value: Some(inc::list_pet_field_increment::Value::All(pet.clone())),
                    },
                )
            })
            .collect(),
        setup_plans: pets
            .setup_plans
            .iter()
            .map(|(id, plan)| {
                (
                    *id,
                    inc::SetupPlansFieldIncrement {
                        value: Some(inc::setup_plans_field_increment::Value::All(plan.clone())),
                    },
                )
            })
            .collect(),
        current_plan: Some(pets.current_plan),
        inited: Some(pets.inited),
        incubation_lv: Some(pets.incubation_lv),
        incubation_exp: Some(pets.incubation_exp),
        incubation_slot: pets
            .incubation_slot
            .iter()
            .map(|(id, slot)| {
                (
                    *id,
                    inc::IncubationSlotFieldIncrement {
                        value: Some(inc::incubation_slot_field_increment::Value::All(
                            slot.clone(),
                        )),
                    },
                )
            })
            .collect(),
        incubation_history: Some(inc::IncubationHistoryFieldIncrement {
            value: Some(inc::incubation_history_field_increment::Value::All(
                inc::IncubationHistoryRepeatedOrigin {
                    value: pets.incubation_history.clone(),
                },
            )),
        }),
        incubation_count: Some(pets.incubation_count),
        skip_anim: Some(pets.skip_anim),
        on_open_ui_room_lv: Some(pets.on_open_ui_room_lv),
    }
}

pub(crate) async fn sync(state: &mut LoopState, session_id: u64) {
    let Some(pets) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.as_ref())
        .map(|role| role.growth.pets.clone())
    else {
        return;
    };
    let version = state.next_sync_version(session_id, PET_SYNC);
    state.send_game(session_id, PET_SYNC, &increment(&pets, version));
}

pub(crate) async fn request(state: &mut LoopState, session_id: u64, msg_id: u32, body: &[u8]) {
    let pet_message = matches!(
        msg_id,
        PET_LEVEL
            | PET_PROGRESS
            | PET_STAR
            | PET_BREAK
            | PET_COMBINE
            | PET_REBIRTH
            | PET_LINEUP
            | PET_SWITCH_PLAN
            | PET_RENAME_PLAN
            | PET_ROOM_LEVEL
            | PET_OPEN_ROOM
            | PET_GENERATE_EGG
            | PET_COLLECT_EGG
            | PET_SKIP_ANIM
            | PET_ACCELERATE_EGG
            | PET_ACTIVATE
    );
    if pet_message {
        let open = state
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_some_and(|role| {
                growth_open(
                    state,
                    role,
                    33,
                    matches!(
                        msg_id,
                        PET_ROOM_LEVEL
                            | PET_OPEN_ROOM
                            | PET_GENERATE_EGG
                            | PET_COLLECT_EGG
                            | PET_SKIP_ANIM
                            | PET_ACCELERATE_EGG
                    ),
                )
            });
        if !open {
            if msg_id == PET_BREAK {
                state.send_game(
                    session_id,
                    PET_BREAK,
                    &PetBreakRes {
                        result: i64::from(ERROR_FEATURE),
                    },
                );
            }
            return;
        }
    }
    match msg_id {
        PET_LEVEL => pet_level(state, session_id, body).await,
        PET_PROGRESS => pet_progress(state, session_id, body).await,
        PET_STAR => pet_star(state, session_id, body).await,
        PET_COMBINE => pet_combine(state, session_id, body).await,
        PET_REBIRTH => pet_rebirth(state, session_id, body).await,
        PET_LINEUP => pet_lineup(state, session_id, body).await,
        PET_SWITCH_PLAN => pet_switch_plan(state, session_id, body).await,
        PET_RENAME_PLAN => pet_rename_plan(state, session_id, body).await,
        PET_ACTIVATE => pet_activate(state, session_id, body).await,
        PET_GENERATE_EGG => pet_generate_egg(state, session_id, body).await,
        PET_COLLECT_EGG => pet_collect_egg(state, session_id, body).await,
        PET_ACCELERATE_EGG => pet_accelerate_egg(state, session_id, body).await,
        TOTEM_SETUP => totem_setup(state, session_id, body).await,
        TOTEM_REFINE => totem_refine(state, session_id, body).await,
        TOTEM_LEARN => totem_learn(state, session_id, body).await,
        TOTEM_UPGRADE => totem_upgrade(state, session_id, body).await,
        TOTEM_COMBINE => totem_combine(state, session_id, body).await,
        TOTEM_SWITCH_PLAN => totem_switch_plan(state, session_id, body).await,
        TOTEM_RENAME_PLAN => totem_rename_plan(state, session_id, body).await,
        TOTEM_SWAP => totem_swap(state, session_id, body).await,
        TOTEM_APPRAISE => totem_appraise(state, session_id, body).await,
        EMBLEM_SETUP => emblem_setup(state, session_id, body).await,
        EMBLEM_SETDOWN => emblem_setdown(state, session_id, body).await,
        EMBLEM_UPGRADE => emblem_upgrade(state, session_id, body).await,
        EMBLEM_SWITCH_PLAN => emblem_switch_plan(state, session_id, body).await,
        EMBLEM_RENAME_PLAN => emblem_rename_plan(state, session_id, body).await,
        PARAGON_ALLOCATE => paragon_allocate(state, session_id, body).await,
        PARAGON_INSTALL => paragon_install(state, session_id, body).await,
        PARAGON_REMOVE => paragon_remove(state, session_id, body).await,
        PARAGON_RESET_ALL => paragon_reset_all(state, session_id, body).await,
        PARAGON_RESET_SINGLE => paragon_reset_single(state, session_id, body).await,
        PET_BREAK => {
            state.send_game(
                session_id,
                PET_BREAK,
                &PetBreakRes {
                    result: i64::from(ERROR_FEATURE),
                },
            );
        }
        _ => {}
    }
}

fn normalize_schemes(_data: &GameData, growth: &mut CharacterGrowthState) -> bool {
    let mut changed = false;
    if !growth.totems.inited {
        growth.totems.inited = true;
        changed = true;
    }
    for index in 0..5 {
        let plan = growth.totems.totem_plans.entry(index).or_insert_with(|| {
            changed = true;
            TotemPlan::default()
        });
        for slot in 1..=3 {
            plan.set_up_totem.entry(slot).or_insert_with(|| {
                changed = true;
                0
            });
        }
    }
    if !growth
        .totems
        .totem_plans
        .contains_key(&growth.totems.current_plan)
    {
        growth.totems.current_plan = 0;
        changed = true;
    }
    if !growth.emblems.inited {
        growth.emblems.inited = true;
        changed = true;
    }
    for index in 0..5 {
        if let std::collections::hash_map::Entry::Vacant(entry) =
            growth.emblems.emble_plans.entry(index)
        {
            entry.insert(DbEmblemPlan::default());
            changed = true;
        }
    }
    if !growth
        .emblems
        .emble_plans
        .contains_key(&growth.emblems.current_plan)
    {
        growth.emblems.current_plan = 0;
        changed = true;
    }
    changed
}

fn item_kind(data: &GameData, entry: i32) -> (bool, bool) {
    let Some(row) = data.row("ItemConfig", i64::from(entry)) else {
        return (false, false);
    };
    (
        int(row, "_iType") == 7,
        int(row, "_iType") == 8 && int(row, "_iSubType") == 800,
    )
}

fn totem_item<'a>(
    role: &'a RoleInWorld,
    data: &GameData,
    guid: i64,
) -> Option<&'a ro3_db::ItemRow> {
    role.items.iter().find(|item| {
        item.guid == guid && item.grid == 0 && item.pack == 4 && item_kind(data, item.entry).0
    })
}

fn emblem_item<'a>(
    role: &'a RoleInWorld,
    data: &GameData,
    guid: i64,
) -> Option<&'a ro3_db::ItemRow> {
    role.items.iter().find(|item| {
        item.guid == guid && item.grid == 0 && item.pack != 100 && item_kind(data, item.entry).1
    })
}

fn growth_open(state: &LoopState, role: &RoleInWorld, function: i64, incubation: bool) -> bool {
    state.role_function_open(role, function)
        && (!incubation
            || state.role_function_open(role, 3301) && state.role_function_open(role, 3302))
        && (function != 55
            || crate::tasks::is_delivered(role.task_book.as_ref().map(|(book, _)| book), 10103040))
}

fn totem_reserved(growth: &CharacterGrowthState, guid: i64) -> bool {
    growth
        .totems
        .totem_plans
        .values()
        .any(|plan| plan.set_up_totem.values().any(|selected| *selected == guid))
}

fn emblem_reserved(growth: &CharacterGrowthState, guid: i64) -> bool {
    growth.emblems.emble_plans.values().any(|plan| {
        plan.set_up_emblem
            .values()
            .any(|selected| *selected == guid)
    })
}

fn public_param(data: &GameData, key: &str) -> i64 {
    data.table("PublicParamConfig")
        .get(key)
        .map(|row| row.get("_kValue").unwrap_or(row))
        .and_then(ro3_data::int_value)
        .unwrap_or(0)
}

fn totem_slot_error(state: &LoopState, role: &RoleInWorld, slot: i32) -> i32 {
    if !(1..=3).contains(&slot) {
        return ERROR_SLOT;
    }
    let levels = public_rows(state.world_data.data(), "TotemHoleUnlockLv");
    let required = levels.get((slot - 1) as usize).copied().unwrap_or(0);
    if required > 0 && i64::from(role.row.level) < required {
        ERROR_SLOT_SEALED
    } else {
        0
    }
}

fn public_rows(data: &GameData, key: &str) -> Vec<i64> {
    fn flatten(value: &serde_json::Value, output: &mut Vec<i64>) {
        if let Some(number) = ro3_data::int_value(value) {
            output.push(number);
        } else if let Some(rows) = value.as_array() {
            for row in rows {
                flatten(row, output);
            }
        }
    }
    let mut output = Vec::new();
    if let Some(value) = data
        .table("PublicParamConfig")
        .get(key)
        .map(|value| value.get("_kValue").unwrap_or(value))
    {
        flatten(value, &mut output);
    }
    output
}

fn totem_target<'a>(
    state: &LoopState,
    role: &'a RoleInWorld,
    slot: i32,
    guid: i64,
) -> (i32, Option<&'a ro3_db::ItemRow>) {
    let data = state.world_data.data();
    let mut error = if !growth_open(state, role, 29, false) {
        ERROR_FEATURE
    } else {
        totem_slot_error(state, role, slot)
    };
    let item = totem_item(role, data, guid);
    if error == 0 {
        error = match item {
            None => ERROR_TOTEM,
            Some(item) if data.row("TotemConfig", i64::from(item.entry)).is_none() => ERROR_TOTEM,
            Some(item) if item.attrs.get(&3) != Some(&1) => ERROR_UNAPPRAISED,
            Some(item)
                if data
                    .row("TotemConfig", i64::from(item.entry))
                    .is_some_and(|row| {
                        int(row, "_iJobRank")
                            > data
                                .row("JobConfig", i64::from(role.row.career))
                                .map(|row| int(row, "_iJobRank"))
                                .unwrap_or(1)
                    }) =>
            {
                ERROR_TOTEM_JOB
            }
            _ => 0,
        };
    }
    (error, item)
}

fn random_range(min: i64, max: i64) -> i64 {
    if max <= min {
        min
    } else {
        rand::thread_rng().gen_range(min..=max)
    }
}

fn weighted_pair(rows: &[serde_json::Value]) -> i64 {
    let total = rows
        .iter()
        .filter_map(|row| row.as_array())
        .filter(|row| row.len() >= 2)
        .map(|row| row[1].as_i64().unwrap_or(0).max(0))
        .sum::<i64>();
    if total <= 0 {
        return 0;
    }
    let mut roll = rand::thread_rng().gen_range(0..total);
    for row in rows
        .iter()
        .filter_map(|row| row.as_array())
        .filter(|row| row.len() >= 2)
    {
        roll -= row[1].as_i64().unwrap_or(0).max(0);
        if roll < 0 {
            return row[0].as_i64().unwrap_or(0);
        }
    }
    0
}

pub(crate) fn totem_attributes(
    data: &GameData,
    entry: i32,
    appraised: bool,
) -> Option<BTreeMap<i32, i64>> {
    let row = data.row("TotemConfig", i64::from(entry))?;
    let limits = data
        .table("PublicParamConfig")
        .get("TotemAttrLimits")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut attrs = BTreeMap::from([(3, i64::from(appraised)), (270, 0)]);
    for (index, attribute) in row
        .get("_kBasicAttribute")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .take(10)
        .enumerate()
    {
        let Some(values) = attribute.as_array().filter(|values| values.len() >= 3) else {
            continue;
        };
        let id = values[0].as_i64().unwrap_or(0);
        let min = values[1].as_i64().unwrap_or(0);
        let max = values[2].as_i64().unwrap_or(min);
        let limit = limits
            .iter()
            .filter_map(serde_json::Value::as_array)
            .find(|limit| limit.len() >= 3 && limit[0].as_i64() == Some(id));
        attrs.insert(220 + index as i32, id);
        attrs.insert(230 + index as i32, random_range(min, max));
        attrs.insert(
            250 + index as i32,
            limit
                .map(|limit| limit[1].as_i64().unwrap_or(min))
                .unwrap_or(min),
        );
        attrs.insert(
            260 + index as i32,
            limit
                .map(|limit| limit[2].as_i64().unwrap_or(max))
                .unwrap_or(max),
        );
    }
    if appraised {
        let mut skills = row
            .get("_kBornSkill")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|skill| {
                let values = skill.as_array()?;
                (values.len() >= 2
                    && rand::thread_rng().gen_bool(
                        (values[1].as_i64().unwrap_or(0).clamp(0, 10_000) as f64) / 10_000.0,
                    ))
                .then(|| values[0].as_i64().unwrap_or(0))
            })
            .collect::<Vec<_>>();
        let mut count = weighted_pair(
            &row.get("_kSkillNumInit")
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default(),
        );
        let mut pool = row
            .get("_kSkillGroup")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        while count > 0 && !pool.is_empty() {
            let skill = weighted_pair(&pool);
            if skill != 0 && !skills.contains(&skill) {
                skills.push(skill);
            }
            pool.retain(|candidate| {
                candidate
                    .as_array()
                    .and_then(|values| values.first())
                    .and_then(serde_json::Value::as_i64)
                    != Some(skill)
            });
            count -= 1;
        }
        write_totem_skills(&mut attrs, skills);
    }
    Some(attrs)
}

fn totem_skills(item: &ro3_db::ItemRow) -> Vec<i32> {
    (240..250)
        .map(|key| item.attrs.get(&key).copied().unwrap_or(0) as i32)
        .take_while(|id| *id > 0)
        .collect()
}

fn write_totem_skills(attrs: &mut BTreeMap<i32, i64>, skills: Vec<i64>) {
    for key in 240..250 {
        attrs.remove(&key);
    }
    for (index, skill) in skills.into_iter().take(10).enumerate() {
        attrs.insert(240 + index as i32, skill);
    }
}

fn superior_skills(data: &GameData, skill: i32) -> BTreeSet<i32> {
    let mut result = BTreeSet::new();
    let mut current = i64::from(skill);
    while let Some(next) = data
        .row("TotemSkillConfig", current)
        .map(|row| int(row, "_iSuperiorSkillID"))
        .filter(|next| *next > 0 && result.insert(*next as i32))
    {
        current = next;
    }
    result
}

async fn totem_refine(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = RefineTotemAttrReq::decode(body) else {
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
    let (mut error, item) = totem_target(state, &role, request.totem_pos, request.totem_guid);
    if error == 0
        && role
            .growth
            .totems
            .totem_plans
            .get(&role.growth.totems.current_plan)
            .is_none_or(|plan| {
                plan.set_up_totem.get(&request.totem_pos) != Some(&request.totem_guid)
            })
    {
        error = ERROR_TOTEM_MISMATCH;
    }
    let mut cost = Vec::new();
    if error == 0 {
        let Some(item) = item else {
            warn!(guid = request.totem_guid, "totem missing after validation");
            state.send_game(
                session_id,
                TOTEM_REFINE,
                &RefineTotemAttrResp {
                    result: ERROR_TOTEM,
                    totem_pos: request.totem_pos,
                    totem_guid: request.totem_guid,
                    attr_id: request.attr_id,
                },
            );
            return;
        };
        let (material, count) = if request.attr_id == 0 {
            let values = public_rows(data, "TotemRefineAttrItem");
            (
                values.first().copied().unwrap_or(0) as i32,
                values.get(1).copied().unwrap_or(0),
            )
        } else {
            let rows = data
                .table("PublicParamConfig")
                .get("TotemReAttrItem")
                .map(|value| value.get("_kValue").unwrap_or(value))
                .and_then(serde_json::Value::as_array);
            rows.and_then(|rows| {
                rows.iter()
                    .filter_map(serde_json::Value::as_array)
                    .find(|row| {
                        row.len() >= 3 && row[2].as_i64() == Some(i64::from(request.attr_id))
                    })
            })
            .map(|row| {
                (
                    row[0].as_i64().unwrap_or(0) as i32,
                    row[1].as_i64().unwrap_or(0),
                )
            })
            .unwrap_or((0, 0))
        };
        let matches = request.attr_id == 0
            || (0..10)
                .any(|index| item.attrs.get(&(220 + index)) == Some(&i64::from(request.attr_id)));
        if material == 0 || count <= 0 || !matches {
            error = ERROR_TOTEM_ATTRIBUTE;
        } else if item.attrs.get(&270).copied().unwrap_or(0)
            >= data
                .table("PublicParamConfig")
                .get("TotemRefineNumPerMultiverse")
                .and_then(ro3_data::int_value)
                .unwrap_or(10)
        {
            error = ERROR_ATTEMPTS;
        } else if let Some(effect) = data
            .row("ItemConfig", i64::from(material))
            .and_then(|row| row.get("_kUseEffect"))
            .and_then(serde_json::Value::as_array)
            .and_then(|rows| {
                rows.iter()
                    .filter_map(serde_json::Value::as_array)
                    .find(|row| row.len() >= 3 && row[0].as_i64() == Some(205))
            })
        {
            let mut next = item.clone();
            for index in 0..10 {
                let id = next.attrs.get(&(220 + index)).copied().unwrap_or(0);
                if id == 0 || request.attr_id != 0 && id != i64::from(request.attr_id) {
                    continue;
                }
                let value = next.attrs.get(&(230 + index)).copied().unwrap_or(0);
                let rolled = value
                    * random_range(
                        effect[1].as_i64().unwrap_or(10_000),
                        effect[2].as_i64().unwrap_or(10_000),
                    )
                    / 10_000;
                let lower = next.attrs.get(&(250 + index)).copied().unwrap_or(value);
                let upper = next.attrs.get(&(260 + index)).copied().unwrap_or(value);
                next.attrs.insert(230 + index, rolled.clamp(lower, upper));
            }
            *next.attrs.entry(270).or_default() += 1;
            cost.push((material, count));
            error = commit_scheme(
                state,
                session_id,
                &role,
                role.growth.clone(),
                cost,
                Vec::new(),
                vec![next],
            )
            .await;
        } else {
            error = ERROR_ITEM_MISSING;
        }
    }
    state.send_game(
        session_id,
        TOTEM_REFINE,
        &RefineTotemAttrResp {
            result: error,
            totem_pos: request.totem_pos,
            totem_guid: request.totem_guid,
            attr_id: request.attr_id,
        },
    );
}

async fn totem_learn(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = RefineTotemSkillReq::decode(body) else {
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
    let (mut error, item) = totem_target(state, &role, request.totem_pos, request.totem_guid);
    if error == 0
        && role
            .growth
            .totems
            .totem_plans
            .get(&role.growth.totems.current_plan)
            .is_none_or(|plan| {
                plan.set_up_totem.get(&request.totem_pos) != Some(&request.totem_guid)
            })
    {
        error = ERROR_TOTEM_MISMATCH;
    }
    if error == 0 {
        let Some(item) = item else {
            warn!(guid = request.totem_guid, "totem missing after validation");
            state.send_game(
                session_id,
                TOTEM_LEARN,
                &RefineTotemSkillResp {
                    result: ERROR_TOTEM,
                    totem_pos: request.totem_pos,
                    totem_guid: request.totem_guid,
                    skill_book_guid: request.skill_book_guid,
                },
            );
            return;
        };
        let book = role
            .items
            .iter()
            .find(|item| item.guid == request.skill_book_guid && item.grid == 0 && !item.is_locked)
            .cloned();
        let skill = book
            .as_ref()
            .and_then(|book| data.row("ItemConfig", i64::from(book.entry)))
            .and_then(|row| row.get("_kUseEffect"))
            .and_then(serde_json::Value::as_array)
            .and_then(|rows| {
                rows.iter()
                    .filter_map(serde_json::Value::as_array)
                    .find(|row| row.len() >= 2 && row[0].as_i64() == Some(206))
            })
            .map(|row| row[1].as_i64().unwrap_or(0) as i32)
            .unwrap_or(0);
        let quality = data
            .row("ItemConfig", i64::from(item.entry))
            .map(|row| int(row, "_iQuality"))
            .unwrap_or(0);
        let mut limit = public_rows(data, "TotemSkillInitMax")
            .chunks(2)
            .find(|row| row[0] == quality)
            .map(|row| row[1])
            .unwrap_or(0);
        let mut skills = totem_skills(item);
        if limit == 0 {
            error = ERROR_TOTEM;
        } else if skill == 0 || data.row("TotemSkillConfig", i64::from(skill)).is_none() {
            error = ERROR_ITEM_MISSING;
        } else if skills.contains(&skill)
            || skills
                .iter()
                .any(|held| superior_skills(data, skill).contains(held))
        {
            error = ERROR_TOTEM_SKILL;
        } else {
            let born = data
                .row("TotemConfig", i64::from(item.entry))
                .map(|row| {
                    row.get("_kBornSkill")
                        .and_then(serde_json::Value::as_array)
                        .map(|rows| {
                            rows.iter()
                                .filter_map(|row| row.as_array())
                                .filter_map(|row| row.first())
                                .filter_map(serde_json::Value::as_i64)
                                .collect::<BTreeSet<_>>()
                        })
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            if let Some(chance) = data
                .table("TotemNewGridPerConfig")
                .values()
                .find(|row| int(row, "_iSkillNum") == skills.len() as i64)
            {
                limit = limit.min(int(chance, "_iSkillMaxNum"));
            }
            let chance = data
                .table("TotemNewGridPerConfig")
                .values()
                .find(|row| int(row, "_iSkillNum") == skills.len() as i64)
                .map(|row| int(row, "_iNewGridPer"))
                .unwrap_or(0);
            if let Some(index) = skills
                .iter()
                .position(|held| superior_skills(data, *held).contains(&skill))
            {
                if !born.contains(&i64::from(skills[index])) {
                    skills[index] = skill;
                }
            } else if (skills.len() as i64) < limit
                && rand::thread_rng().gen_bool((chance.clamp(0, 10_000) as f64) / 10_000.0)
            {
                skills.push(skill);
            } else if let Some(index) = skills
                .iter()
                .position(|held| !born.contains(&i64::from(*held)))
            {
                skills[index] = skill;
            } else {
                error = ERROR_TOTEM_SKILL;
            }
            if error == 0 {
                if let Some(mut consumed) = book.clone() {
                    let mut next = item.clone();
                    write_totem_skills(
                        &mut next.attrs,
                        skills.into_iter().map(i64::from).collect(),
                    );
                    consumed.stack = 0;
                    error = commit_scheme(
                        state,
                        session_id,
                        &role,
                        role.growth.clone(),
                        Vec::new(),
                        Vec::new(),
                        vec![next, consumed],
                    )
                    .await;
                } else {
                    error = ERROR_ITEM_MISSING;
                }
            }
        }
    }
    state.send_game(
        session_id,
        TOTEM_LEARN,
        &RefineTotemSkillResp {
            result: error,
            totem_pos: request.totem_pos,
            totem_guid: request.totem_guid,
            skill_book_guid: request.skill_book_guid,
        },
    );
}

async fn commit_scheme(
    state: &mut LoopState,
    session_id: u64,
    role: &RoleInWorld,
    growth: CharacterGrowthState,
    costs: Vec<(i32, i64)>,
    grants: Vec<(i32, i64)>,
    item_updates: Vec<ro3_db::ItemRow>,
) -> i32 {
    match commit_growth_with_updates(state, role, growth, costs, grants, item_updates, Vec::new())
        .await
    {
        Ok(_) => {
            state.send_items_sync(session_id).await;
            sync_schemes(state, session_id).await;
            state.rebuild_player_properties(session_id);
            state.sync_aoi(session_id, false);
            0
        }
        Err(error) => commit_error(error),
    }
}

fn totem_increment(totems: &ro3_proto::romsg::DbTotemInfo, version: i64) -> DbTotemInfoIncrement {
    use db_totem_info_increment as inc;
    DbTotemInfoIncrement {
        version,
        sync_all_mark: true,
        totem_total_exp: Some(totems.totem_total_exp),
        totem_plans: totems
            .totem_plans
            .iter()
            .map(|(id, plan)| {
                (
                    *id,
                    inc::TotemPlansFieldIncrement {
                        value: Some(inc::totem_plans_field_increment::Value::All(plan.clone())),
                    },
                )
            })
            .collect(),
        current_plan: Some(totems.current_plan),
        inited: Some(totems.inited),
    }
}

fn emblem_increment(
    emblems: &ro3_proto::romsg::DbEmblemInfo,
    version: i64,
) -> DbEmblemInfoIncrement {
    use db_emblem_info_increment as inc;
    DbEmblemInfoIncrement {
        version,
        sync_all_mark: true,
        emble_plans: emblems
            .emble_plans
            .iter()
            .map(|(id, plan)| {
                (
                    *id,
                    inc::EmblePlansFieldIncrement {
                        value: Some(inc::emble_plans_field_increment::Value::All(plan.clone())),
                    },
                )
            })
            .collect(),
        current_plan: Some(emblems.current_plan),
        inited: Some(emblems.inited),
    }
}

async fn sync_schemes(state: &mut LoopState, session_id: u64) {
    let Some(growth) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.as_ref())
        .map(|role| role.growth.clone())
    else {
        return;
    };
    let version = state.next_sync_version(session_id, TOTEM_SYNC);
    state.send_game(
        session_id,
        TOTEM_SYNC,
        &totem_increment(&growth.totems, version),
    );
    let version = state.next_sync_version(session_id, EMBLEM_SYNC);
    state.send_game(
        session_id,
        EMBLEM_SYNC,
        &emblem_increment(&growth.emblems, version),
    );
}

async fn totem_setup(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = SetUpTotemReq::decode(body) else {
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
    let (mut error, _) = if !growth_open(state, &role, 29, false) {
        (ERROR_FEATURE, None)
    } else if request.totem_guid == 0 {
        (totem_slot_error(state, &role, request.totem_pos), None)
    } else {
        totem_target(state, &role, request.totem_pos, request.totem_guid)
    };
    if error == 0 {
        let mut growth = role.growth.clone();
        let current_plan = growth.totems.current_plan;
        let plan = growth.totems.totem_plans.entry(current_plan).or_default();
        let old = plan
            .set_up_totem
            .get(&request.totem_pos)
            .copied()
            .unwrap_or(0);
        for guid in plan.set_up_totem.values_mut() {
            if *guid == request.totem_guid && request.totem_guid != 0 {
                *guid = 0;
            }
        }
        plan.set_up_totem
            .insert(request.totem_pos, request.totem_guid);
        let updates = marker_updates(&growth, &role.items, data);
        error = commit_scheme(
            state,
            session_id,
            &role,
            growth,
            Vec::new(),
            Vec::new(),
            updates,
        )
        .await;
        if error == 0 {
            state.send_game(
                session_id,
                TOTEM_SETUP,
                &SetUpTotemResp {
                    result: error,
                    totem_pos: request.totem_pos,
                    totem_guid: request.totem_guid,
                    old_totem_guid: old,
                },
            );
            return;
        }
    }
    state.send_game(
        session_id,
        TOTEM_SETUP,
        &SetUpTotemResp {
            result: error,
            totem_pos: request.totem_pos,
            totem_guid: request.totem_guid,
            old_totem_guid: 0,
        },
    );
}

fn marker_updates(
    growth: &CharacterGrowthState,
    items: &[ro3_db::ItemRow],
    data: &GameData,
) -> Vec<ro3_db::ItemRow> {
    let totem = growth
        .totems
        .totem_plans
        .get(&growth.totems.current_plan)
        .cloned()
        .unwrap_or_default();
    let emblem = growth
        .emblems
        .emble_plans
        .get(&growth.emblems.current_plan)
        .cloned()
        .unwrap_or_default();
    items
        .iter()
        .filter(|item| item_kind(data, item.entry).0 || item_kind(data, item.entry).1)
        .map(|item| {
            let mut next = item.clone();
            if item_kind(data, item.entry).0 {
                let slot = totem
                    .set_up_totem
                    .iter()
                    .find(|(_, guid)| **guid == item.guid)
                    .map(|(slot, _)| *slot)
                    .unwrap_or(0);
                next.attrs.insert(10001, i64::from(slot > 0));
                next.attrs.insert(10002, i64::from(slot));
            } else {
                let slot = emblem
                    .set_up_emblem
                    .iter()
                    .find(|(_, guid)| **guid == item.guid)
                    .map(|(slot, _)| *slot)
                    .unwrap_or(0);
                next.attrs.insert(10001, i64::from(slot > 0) * 2);
                next.attrs.insert(10002, i64::from(slot));
            }
            next
        })
        .collect()
}

async fn totem_upgrade(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = UpgradeTotemSystemReq::decode(body) else {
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
    let mut error = if !growth_open(state, &role, 29, false) {
        ERROR_FEATURE
    } else {
        0
    };
    let mut exp = 0_i64;
    let mut updates = Vec::new();
    let mut guids = request.totem_guids.clone();
    guids.sort();
    guids.dedup();
    if guids.len() != request.totem_guids.len()
        || guids.is_empty() && request.consume_items.is_empty()
    {
        error = ERROR_PARAMETER;
    }
    for guid in guids {
        let Some(item) = totem_item(&role, data, guid) else {
            error = ERROR_TOTEM;
            break;
        };
        let Some(config) = data.row("TotemConfig", i64::from(item.entry)) else {
            error = ERROR_PET;
            break;
        };
        if item.attrs.get(&3) != Some(&1) {
            error = ERROR_UNAPPRAISED;
            break;
        }
        if item.is_locked {
            error = ERROR_ITEM_LOCKED;
            break;
        }
        if totem_reserved(&role.growth, guid) {
            error = ERROR_EQUIPPED;
            break;
        }
        if int(config, "_iJobRank")
            > data
                .row("JobConfig", i64::from(role.row.career))
                .map(|row| int(row, "_iJobRank"))
                .unwrap_or(1)
        {
            error = ERROR_TOTEM_JOB;
            break;
        }
        let quality = data
            .row("ItemConfig", i64::from(item.entry))
            .map(|row| int(row, "_iQuality"))
            .unwrap_or(0);
        let quality_rows = data
            .table("PublicParamConfig")
            .get("TotemQualityExp")
            .map(|value| value.get("_kValue").unwrap_or(value))
            .and_then(serde_json::Value::as_array);
        exp += quality_rows
            .and_then(|rows| {
                rows.iter()
                    .find(|row| row.get(0).and_then(ro3_data::int_value) == Some(quality))
            })
            .and_then(|row| row.get(1))
            .and_then(ro3_data::int_value)
            .unwrap_or(0);
        let mut next = item.clone();
        next.stack = 0;
        updates.push(next);
    }
    let costs = request
        .consume_items
        .iter()
        .map(|(entry, count)| (*entry, i64::from(*count)))
        .collect::<Vec<_>>();
    for (entry, count) in &costs {
        if *count <= 0 {
            error = ERROR_PARAMETER;
        }
        let currency_rows = data
            .table("PublicParamConfig")
            .get("TotemCurrencyExp")
            .map(|value| value.get("_kValue").unwrap_or(value))
            .and_then(serde_json::Value::as_array);
        let unit = currency_rows
            .and_then(|rows| {
                rows.iter()
                    .find(|row| row.get(0).and_then(ro3_data::int_value) == Some(i64::from(*entry)))
            })
            .and_then(|row| row.get(1))
            .and_then(ro3_data::int_value)
            .unwrap_or(0);
        if unit <= 0 {
            error = ERROR_PARAMETER;
        } else {
            exp += unit * *count;
        }
    }
    if error == 0 && exp <= 0 {
        error = ERROR_PARAMETER;
    }
    let cap = data
        .table("TotemLvConfig")
        .values()
        .map(|row| int(row, "_iExp"))
        .sum::<i64>();
    let mut overflow = exp
        .saturating_sub(cap.saturating_sub(role.growth.totems.totem_total_exp))
        .max(0);
    let denominations = data
        .table("PublicParamConfig")
        .get("TotemCurrencyExp")
        .map(|value| value.get("_kValue").unwrap_or(value))
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut refunds = Vec::new();
    if error == 0 {
        if role.growth.totems.totem_total_exp >= cap {
            error = ERROR_MAX_LEVEL;
        } else {
            let mut rows = denominations
                .iter()
                .filter_map(serde_json::Value::as_array)
                .filter(|row| row.len() >= 2)
                .collect::<Vec<_>>();
            rows.sort_by_key(|row| std::cmp::Reverse(row[1].as_i64().unwrap_or(0)));
            for row in rows {
                let unit = row[1].as_i64().unwrap_or(0);
                if unit <= 0 {
                    continue;
                }
                let count = overflow / unit;
                let Ok(count) = i32::try_from(count) else {
                    error = ERROR_PARAMETER;
                    break;
                };
                if count > 0 {
                    refunds.push((row[0].as_i64().unwrap_or(0) as i32, count));
                }
                overflow %= unit;
            }
        }
    }
    if error == 0 {
        let mut growth = role.growth.clone();
        growth.totems.totem_total_exp = growth.totems.totem_total_exp.saturating_add(exp).min(cap);
        let grants = refunds
            .iter()
            .map(|(entry, count)| (*entry, i64::from(*count)))
            .collect::<Vec<_>>();
        error = commit_scheme(state, session_id, &role, growth, costs, grants, updates).await;
    }
    let gain_items = if error == 0 {
        refunds.into_iter().collect()
    } else {
        HashMap::new()
    };
    state.send_game(
        session_id,
        TOTEM_UPGRADE,
        &UpgradeTotemSystemResp {
            result: error,
            gain_items,
        },
    );
}

async fn totem_combine(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = CombineTotemReq::decode(body) else {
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
    let mut error = if !growth_open(state, &role, 29, false) {
        ERROR_FEATURE
    } else {
        0
    };
    let mut consumed = Vec::new();
    let mut output = None;
    if error == 0 {
        for guid in [request.left_totem_guid, request.right_totem_guid] {
            let Some(item) = totem_item(&role, data, guid) else {
                error = ERROR_TOTEM;
                break;
            };
            let Some(config) = data.row("TotemConfig", i64::from(item.entry)) else {
                error = ERROR_TOTEM;
                break;
            };
            if item.attrs.get(&3) != Some(&1) {
                error = ERROR_UNAPPRAISED;
                break;
            }
            if item.is_locked {
                error = ERROR_ITEM_LOCKED;
                break;
            }
            if totem_reserved(&role.growth, guid) {
                error = ERROR_EQUIPPED;
                break;
            }
            if int(config, "_iJobRank")
                > data
                    .row("JobConfig", i64::from(role.row.career))
                    .map(|row| int(row, "_iJobRank"))
                    .unwrap_or(1)
            {
                error = ERROR_TOTEM_JOB;
                break;
            }
            let mut next = item.clone();
            next.stack = 0;
            consumed.push(next);
        }
        if error == 0 && request.left_totem_guid == request.right_totem_guid {
            error = ERROR_TOTEM_COMBINE;
        }
        if error == 0 {
            let Some((left, right, left_config, right_config)) =
                totem_item(&role, data, request.left_totem_guid)
                    .zip(totem_item(&role, data, request.right_totem_guid))
                    .and_then(|(left, right)| {
                        let left_config = data.row("TotemConfig", i64::from(left.entry))?;
                        let right_config = data.row("TotemConfig", i64::from(right.entry))?;
                        Some((left, right, left_config, right_config))
                    })
            else {
                state.send_game(
                    session_id,
                    TOTEM_COMBINE,
                    &CombineTotemResp {
                        result: ERROR_TOTEM,
                        new_totem_guid: 0,
                    },
                );
                return;
            };
            if int(left_config, "_iIfCompose") != 0 || int(right_config, "_iIfCompose") != 0 {
                error = ERROR_TOTEM_COMBINE;
            } else {
                let quality = data
                    .row("ItemConfig", i64::from(left.entry))
                    .map(|row| int(row, "_iQuality"))
                    .unwrap_or(0);
                let right_quality = data
                    .row("ItemConfig", i64::from(right.entry))
                    .map(|row| int(row, "_iQuality"))
                    .unwrap_or(0);
                if quality != right_quality
                    || int(left_config, "_iJobRank") != int(right_config, "_iJobRank")
                {
                    error = ERROR_TOTEM_COMBINE;
                } else {
                    let mut next = left.clone();
                    next.guid = 0;
                    next.stack = 1;
                    next.sort = 0;
                    next.is_locked = false;
                    next.bind_type = if left.bind_type == 1 || right.bind_type == 1 {
                        1
                    } else {
                        left.bind_type.max(right.bind_type)
                    };
                    next.bind_expire = if next.bind_type == 2 {
                        left.bind_expire.max(right.bind_expire)
                    } else {
                        0
                    };
                    let spread = public_rows(data, "TotemComposeAttrRange");
                    let (low, high) = (
                        spread.first().copied().unwrap_or(0),
                        spread.get(1).copied().unwrap_or(0),
                    );
                    for index in 0..10 {
                        let id = left.attrs.get(&(220 + index)).copied().unwrap_or(0);
                        if id == 0 {
                            continue;
                        }
                        let value = left.attrs.get(&(230 + index)).copied().unwrap_or(0);
                        let other = (0..10)
                            .find(|other| right.attrs.get(&(220 + *other)) == Some(&id))
                            .map(|other| right.attrs.get(&(230 + other)).copied().unwrap_or(0));
                        let center = other.map_or(value, |other| (value + other) / 2);
                        let lower = next
                            .attrs
                            .get(&(250 + index))
                            .copied()
                            .unwrap_or(0)
                            .max((center * (10_000 - low)) / 10_000);
                        let upper = next
                            .attrs
                            .get(&(260 + index))
                            .copied()
                            .unwrap_or(i64::MAX)
                            .min((center * (10_000 + high)) / 10_000);
                        next.attrs
                            .insert(230 + index, random_range(lower, upper.max(lower)));
                    }
                    let pool = totem_skills(left)
                        .into_iter()
                        .chain(totem_skills(right))
                        .collect::<BTreeSet<_>>();
                    let rows = data
                        .table("TotemSkillNumRandom")
                        .values()
                        .filter(|row| {
                            int(row, "_iJobRank") == int(left_config, "_iJobRank")
                                && int(row, "_iQuality") == quality
                                && int(row, "_iTotalSkills") == pool.len() as i64
                        })
                        .cloned()
                        .collect::<Vec<_>>();
                    let count = weighted_totem_skill_count(&rows).unwrap_or(pool.len() as i64);
                    let born = left_config
                        .get("_kBornSkill")
                        .and_then(serde_json::Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|row| row.as_array())
                        .filter_map(|row| row.first())
                        .filter_map(serde_json::Value::as_i64)
                        .collect::<Vec<_>>();
                    let mut skills = born;
                    let mut candidates = pool.into_iter().collect::<Vec<_>>();
                    use rand::seq::SliceRandom;
                    candidates.shuffle(&mut rand::thread_rng());
                    for skill in candidates {
                        if skills.len() as i64 >= count {
                            break;
                        }
                        if !skills.contains(&i64::from(skill)) {
                            skills.push(i64::from(skill));
                        }
                    }
                    write_totem_skills(&mut next.attrs, skills);
                    next.attrs.insert(
                        270,
                        left.attrs
                            .get(&270)
                            .copied()
                            .unwrap_or(0)
                            .max(right.attrs.get(&270).copied().unwrap_or(0)),
                    );
                    output = Some(next);
                }
            }
        }
    }
    let new_guid = if error == 0 {
        if let Some(output) = output.clone() {
            error = commit_growth_with_updates(
                state,
                &role,
                role.growth.clone(),
                Vec::new(),
                Vec::new(),
                consumed,
                vec![output.clone()],
            )
            .await
            .map_or_else(commit_error, |_| 0);
            if error == 0 {
                state.send_items_sync(session_id).await;
                sync_schemes(state, session_id).await;
                state.rebuild_player_properties(session_id);
                state
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                    .and_then(|role| {
                        role.items
                            .iter()
                            .find(|item| item.entry == output.entry)
                            .map(|item| item.guid)
                    })
                    .unwrap_or(0)
            } else {
                0
            }
        } else {
            error = ERROR_TOTEM_COMBINE;
            0
        }
    } else {
        0
    };
    state.send_game(
        session_id,
        TOTEM_COMBINE,
        &CombineTotemResp {
            result: error,
            new_totem_guid: new_guid,
        },
    );
}

fn weighted_totem_skill_count(rows: &[serde_json::Value]) -> Option<i64> {
    let total = rows
        .iter()
        .map(|row| int(row, "_iWeight").max(0))
        .sum::<i64>();
    if total <= 0 {
        return None;
    }
    let mut roll = rand::thread_rng().gen_range(0..total);
    for row in rows {
        roll -= int(row, "_iWeight").max(0);
        if roll < 0 {
            return Some(int(row, "_iSkillNum"));
        }
    }
    None
}

async fn totem_appraise(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = TotemAppraiseReq::decode(body) else {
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
    let mut error = if !growth_open(state, &role, 29, false) {
        ERROR_FEATURE
    } else {
        0
    };
    let mut ids = request.item_guids.clone();
    ids.sort();
    ids.dedup();
    if ids.is_empty() || ids.len() != request.item_guids.len() {
        error = ERROR_PARAMETER;
    }
    let mut updates = Vec::new();
    for guid in ids {
        let Some(item) = totem_item(&role, data, guid) else {
            error = ERROR_TOTEM;
            break;
        };
        let Some(config) = data.row("TotemConfig", i64::from(item.entry)) else {
            error = ERROR_TOTEM;
            break;
        };
        if item.attrs.get(&3) == Some(&1) || int(config, "_iIfAppraise") != 1 {
            error = ERROR_APPRAISE;
            break;
        }
        let Some(attrs) = totem_attributes(data, item.entry, true) else {
            error = ERROR_TOTEM;
            break;
        };
        let mut next = item.clone();
        next.attrs = attrs;
        updates.push(next);
    }
    if error == 0 {
        error = commit_scheme(
            state,
            session_id,
            &role,
            role.growth.clone(),
            Vec::new(),
            Vec::new(),
            updates.clone(),
        )
        .await;
    }
    let data = state.world_data.data();
    let appraise_result = if error == 0 {
        updates
            .iter()
            .map(|item| crate::item_base_info(data, item))
            .collect()
    } else {
        Vec::new()
    };
    state.send_game(
        session_id,
        TOTEM_APPRAISE,
        &TotemAppraiseResp {
            result: error,
            appraise_result,
        },
    );
}

async fn totem_switch_plan(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = TotemSwitchPlanReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let mut error = if !growth_open(state, &role, 29, false) {
        ERROR_FEATURE
    } else if role
        .growth
        .totems
        .totem_plans
        .contains_key(&request.target_index)
    {
        0
    } else {
        ERROR_TOTEM_PLAN
    };
    if error == 0 {
        let mut growth = role.growth.clone();
        growth.totems.current_plan = request.target_index;
        error = commit_scheme(
            state,
            session_id,
            &role,
            growth.clone(),
            Vec::new(),
            Vec::new(),
            marker_updates(&growth, &role.items, state.world_data.data()),
        )
        .await;
    }
    state.send_game(
        session_id,
        TOTEM_SWITCH_PLAN,
        &TotemSwitchPlanResp {
            result: error,
            current_plan: request.target_index,
        },
    );
}

async fn totem_rename_plan(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = TotemChangeTotemNameReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let mut error = if !growth_open(state, &role, 29, false) {
        ERROR_FEATURE
    } else if !role
        .growth
        .totems
        .totem_plans
        .contains_key(&request.target_index)
    {
        ERROR_TOTEM_PLAN
    } else if request.name.trim().is_empty()
        || request.name.chars().count()
            > public_param(state.world_data.data(), "SchemeNameNumMax").max(8) as usize
        || request.name.chars().any(char::is_control)
    {
        ERROR_NAME
    } else {
        0
    };
    if error == 0 {
        let mut growth = role.growth.clone();
        if let Some(plan) = growth.totems.totem_plans.get_mut(&request.target_index) {
            plan.plan_name = request.name;
            error = commit_scheme(
                state,
                session_id,
                &role,
                growth,
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )
            .await;
        } else {
            error = ERROR_TOTEM_PLAN;
        }
    }
    state.send_game(
        session_id,
        TOTEM_RENAME_PLAN,
        &TotemChangeTotemNameResp { result: error },
    );
}

async fn totem_swap(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = TotemSwapReq::decode(body) else {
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
    let mut growth = role.growth.clone();
    let current_plan = growth.totems.current_plan;
    let plan = growth.totems.totem_plans.entry(current_plan).or_default();
    let from = plan
        .set_up_totem
        .iter()
        .find(|(_, guid)| **guid == request.swap_from_guid && request.swap_from_guid != 0)
        .map(|(slot, _)| *slot)
        .unwrap_or(0);
    let to = plan
        .set_up_totem
        .iter()
        .find(|(_, guid)| **guid == request.swap_to_guid && request.swap_to_guid != 0)
        .map(|(slot, _)| *slot)
        .unwrap_or(0);
    let mut error = if !growth_open(state, &role, 29, false) {
        ERROR_FEATURE
    } else if from == 0
        || request.swap_from_guid == request.swap_to_guid
        || totem_item(&role, data, request.swap_to_guid).is_none()
    {
        ERROR_TOTEM
    } else if totem_item(&role, data, request.swap_to_guid)
        .is_some_and(|item| item.attrs.get(&3) != Some(&1))
    {
        ERROR_UNAPPRAISED
    } else if to == 0 {
        totem_slot_error(state, &role, from)
    } else {
        0
    };
    if error == 0 {
        plan.set_up_totem.insert(from, request.swap_to_guid);
        if to != 0 {
            plan.set_up_totem.insert(to, request.swap_from_guid);
        }
        error = commit_scheme(
            state,
            session_id,
            &role,
            growth.clone(),
            Vec::new(),
            Vec::new(),
            marker_updates(&growth, &role.items, data),
        )
        .await;
    }
    state.send_game(
        session_id,
        TOTEM_SWAP,
        &TotemSwapResp {
            result: i64::from(error),
        },
    );
}

async fn emblem_setup(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = SetUpEmblemReq::decode(body) else {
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
    let mut error = if !growth_open(state, &role, 55, false) {
        ERROR_FEATURE
    } else if !(1..=5).contains(&request.emblem_pos)
        || emblem_item(&role, data, request.emblem_guid).is_none()
    {
        ERROR_EMBLEM
    } else if !(1..=5).contains(&request.emblem_pos) {
        ERROR_EMBLEM_SLOT
    } else if emblem_item(&role, data, request.emblem_guid).is_none() {
        ERROR_EMBLEM
    } else if role
        .growth
        .emblems
        .emble_plans
        .get(&role.growth.emblems.current_plan)
        .is_some_and(|plan| {
            plan.set_up_emblem
                .values()
                .any(|guid| *guid == request.emblem_guid)
        })
    {
        ERROR_EMBLEM_DEPLOYED
    } else {
        0
    };
    if error == 0 {
        let mut growth = role.growth.clone();
        let current_plan = growth.emblems.current_plan;
        let plan = growth.emblems.emble_plans.entry(current_plan).or_default();
        let old = plan
            .set_up_emblem
            .get(&request.emblem_pos)
            .copied()
            .unwrap_or(0);
        plan.set_up_emblem
            .insert(request.emblem_pos, request.emblem_guid);
        error = commit_scheme(
            state,
            session_id,
            &role,
            growth.clone(),
            Vec::new(),
            Vec::new(),
            marker_updates(&growth, &role.items, data),
        )
        .await;
        if error == 0 {
            state.send_game(
                session_id,
                EMBLEM_SETUP,
                &SetUpEmblemResp {
                    result: error,
                    emblem_pos: request.emblem_pos,
                    emblem_guid: request.emblem_guid,
                    old_emblem_guid: old,
                },
            );
            return;
        }
    }
    state.send_game(
        session_id,
        EMBLEM_SETUP,
        &SetUpEmblemResp {
            result: error,
            emblem_pos: request.emblem_pos,
            emblem_guid: request.emblem_guid,
            old_emblem_guid: 0,
        },
    );
}

async fn emblem_setdown(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = SetDownEmblemReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let mut growth = role.growth.clone();
    let current_plan = growth.emblems.current_plan;
    let plan = growth.emblems.emble_plans.entry(current_plan).or_default();
    let guid = plan
        .set_up_emblem
        .get(&request.emblem_pos)
        .copied()
        .unwrap_or(0);
    let mut error = if !growth_open(state, &role, 55, false) {
        ERROR_FEATURE
    } else if !(1..=5).contains(&request.emblem_pos) {
        ERROR_EMBLEM_SLOT
    } else if guid == 0 {
        ERROR_EMBLEM_EMPTY
    } else {
        0
    };
    if error == 0 {
        plan.set_up_emblem.remove(&request.emblem_pos);
        error = commit_scheme(
            state,
            session_id,
            &role,
            growth.clone(),
            Vec::new(),
            Vec::new(),
            marker_updates(&growth, &role.items, state.world_data.data()),
        )
        .await;
    }
    state.send_game(
        session_id,
        EMBLEM_SETDOWN,
        &SetDownEmblemResp {
            result: error,
            emblem_pos: request.emblem_pos,
            emblem_guid: guid,
        },
    );
}

async fn emblem_upgrade(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = UpgradeEmblemReq::decode(body) else {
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
    let Some(target) = emblem_item(&role, data, request.emblem_guid) else {
        state.send_game(
            session_id,
            EMBLEM_UPGRADE,
            &UpgradeEmblemResp {
                result: ERROR_EMBLEM,
                emblem_guid: request.emblem_guid,
                gain_items: Default::default(),
            },
        );
        return;
    };
    let quality = data
        .row("ItemConfig", i64::from(target.entry))
        .map(|row| int(row, "_iQuality"))
        .unwrap_or(0);
    let level = target.attrs.get(&1001).copied().unwrap_or(0);
    let cap = data
        .table("EmblemLvConfig")
        .values()
        .filter(|row| int(row, "_iQuality") == quality)
        .map(|row| int(row, "_iLv"))
        .max()
        .unwrap_or(0);
    let mut error = if !growth_open(state, &role, 55, false) {
        ERROR_FEATURE
    } else if cap == 0 || level >= cap {
        ERROR_EMBLEM_MAX
    } else {
        0
    };
    let mut xp = 0_i64;
    let mut feed = request.consume_emblem_guids.clone();
    feed.sort();
    feed.dedup();
    if feed.len() != request.consume_emblem_guids.len() || feed.contains(&request.emblem_guid) {
        error = ERROR_PARAMETER;
    }
    for guid in &feed {
        let Some(item) = emblem_item(&role, data, *guid) else {
            error = ERROR_EMBLEM;
            break;
        };
        if emblem_reserved(&role.growth, *guid) || item.is_locked {
            error = ERROR_EMBLEM;
            break;
        }
        let item_quality = data
            .row("ItemConfig", i64::from(item.entry))
            .map(|row| int(row, "_iQuality"))
            .unwrap_or(0);
        let base = match item_quality {
            2 | 3 => 100,
            4 => 300,
            5 | 6 => 1000,
            _ => 0,
        };
        let item_level = item.attrs.get(&1001).copied().unwrap_or(0);
        let rate = if item_level <= 5 {
            10_000
        } else if item_level <= 10 {
            9_000
        } else if item_level <= 15 {
            8_000
        } else {
            7_000
        };
        xp = xp.saturating_add(base + item.attrs.get(&1003).copied().unwrap_or(0) * rate / 10_000);
    }
    let costs = request
        .consume_items
        .iter()
        .map(|(entry, count)| (*entry, i64::from(*count)))
        .collect::<Vec<_>>();
    for (entry, count) in &costs {
        let unit = match *entry {
            1257000 => 100,
            1257001 => 1_000,
            1257002 => 10_000,
            _ => 0,
        };
        if unit == 0 || *count <= 0 {
            error = ERROR_PARAMETER;
        } else {
            xp = xp.saturating_add(unit * *count);
        }
    }
    if error == 0 && xp <= 0 {
        error = ERROR_PARAMETER;
    }
    if error == 0 {
        let mut next = target.clone();
        ensure_emblem_attributes(data, &mut next);
        let mut remaining = next.attrs.get(&1002).copied().unwrap_or(0) + xp;
        let mut next_level = level;
        while next_level < cap {
            let Some(row) = data
                .table("EmblemLvConfig")
                .values()
                .find(|row| int(row, "_iQuality") == quality && int(row, "_iLv") == next_level + 1)
            else {
                break;
            };
            let need = int(row, "_iExp");
            if remaining < need {
                break;
            }
            remaining -= need;
            next_level += 1;
        }
        next.attrs.insert(1001, next_level);
        next.attrs.insert(1002, remaining);
        next.attrs
            .insert(1003, next.attrs.get(&1003).copied().unwrap_or(0) + xp);
        add_emblem_marks(data, &mut next.attrs, target.entry, next_level);
        add_emblem_subattributes(data, &mut next.attrs, target.entry, next_level);
        let mut updates = marker_updates(&role.growth, &role.items, data);
        updates.retain(|item| item.guid != target.guid);
        for guid in &feed {
            updates.retain(|item| item.guid != *guid);
        }
        updates.extend(
            feed.iter()
                .filter_map(|guid| role.items.iter().find(|item| item.guid == *guid))
                .map(|item| {
                    let mut consumed = item.clone();
                    consumed.stack = 0;
                    consumed
                }),
        );
        updates.push(next);
        error = commit_scheme(
            state,
            session_id,
            &role,
            role.growth.clone(),
            costs,
            Vec::new(),
            updates,
        )
        .await;
    }
    state.send_game(
        session_id,
        EMBLEM_UPGRADE,
        &UpgradeEmblemResp {
            result: error,
            emblem_guid: request.emblem_guid,
            gain_items: Default::default(),
        },
    );
}

pub(crate) fn ensure_emblem_attributes(data: &GameData, item: &mut ro3_db::ItemRow) {
    if data.row("EmblemConfig", i64::from(item.entry)).is_none() {
        return;
    }
    item.attrs.entry(1001).or_insert(0);
    item.attrs.entry(1002).or_insert(0);
    item.attrs.entry(1003).or_insert(0);
    if let Some(config) = data.row("EmblemConfig", i64::from(item.entry)) {
        for (index, attribute) in config
            .get("_kPrimaryAttribute")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .take(10)
            .enumerate()
        {
            let Some(values) = attribute.as_array().filter(|values| values.len() >= 3) else {
                continue;
            };
            if !item.attrs.contains_key(&(1031 + index as i32)) {
                item.attrs
                    .insert(1031 + index as i32, values[0].as_i64().unwrap_or(0));
                item.attrs.insert(
                    1041 + index as i32,
                    random_range(
                        values[1].as_i64().unwrap_or(0),
                        values[2].as_i64().unwrap_or(0),
                    ),
                );
            }
        }
    }
    let level = item.attrs.get(&1001).copied().unwrap_or(0);
    add_emblem_marks(data, &mut item.attrs, item.entry, level);
    add_emblem_subattributes(data, &mut item.attrs, item.entry, level);
}

fn add_emblem_marks(data: &GameData, attrs: &mut BTreeMap<i32, i64>, entry: i32, level: i64) {
    let Some(config) = data.row("EmblemConfig", i64::from(entry)) else {
        return;
    };
    let pool = data
        .table("EmblemMarkConfig")
        .values()
        .filter(|row| int(row, "_iMarkStage") > 0)
        .map(|row| int(row, "_iEmblemMarkID"))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    for (index, mark) in config
        .get("_kInitialMark")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .take(10)
        .enumerate()
    {
        let Some(pair) = mark.as_array().filter(|pair| pair.len() >= 2) else {
            continue;
        };
        if pair[0].as_i64().unwrap_or(0) > level {
            break;
        }
        let mut id = pair[1].as_i64().unwrap_or(0);
        if id == 0 {
            id = attrs
                .get(&(1021 + index as i32))
                .copied()
                .filter(|id| *id > 0)
                .unwrap_or_else(|| {
                    pool.get(rand::thread_rng().gen_range(0..pool.len().max(1)))
                        .copied()
                        .unwrap_or(0)
                });
        }
        attrs.insert(1021 + index as i32, id);
    }
}

fn add_emblem_subattributes(
    data: &GameData,
    attrs: &mut BTreeMap<i32, i64>,
    entry: i32,
    level: i64,
) {
    let Some(config) = data.row("EmblemConfig", i64::from(entry)) else {
        return;
    };
    let wanted = config
        .get("_kSubAttributeNum")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| row.as_array())
        .filter(|row| row.len() >= 2 && row[0].as_i64().unwrap_or(0) <= level)
        .map(|row| row[1].as_i64().unwrap_or(0))
        .sum::<i64>();
    let group = int(config, "_iSubAttributeGroup");
    if group == 0 {
        return;
    }
    let mut existing = (0..20)
        .take_while(|index| {
            attrs.contains_key(&(1051 + index)) && attrs.contains_key(&(1071 + index))
        })
        .count() as i32;
    let mut used = (0..existing)
        .filter_map(|index| {
            attrs
                .get(&(1051 + index))
                .and_then(|id| data.row("EmblemSubAttriGroupConfig", *id))
        })
        .map(|row| int(row, "_iSubAttriID"))
        .collect::<BTreeSet<_>>();
    while i64::from(existing) < wanted.min(20) {
        let pool = data
            .table("EmblemSubAttriGroupConfig")
            .values()
            .filter(|row| {
                int(row, "_iGroup") == group
                    && int(row, "_iWeight") > 0
                    && !used.contains(&int(row, "_iSubAttriId"))
            })
            .cloned()
            .collect::<Vec<_>>();
        let Some(picked) = weighted_emblem_row(&pool) else {
            break;
        };
        let id = int(picked, "_iID");
        attrs.insert(1051 + existing, id);
        attrs.insert(
            1071 + existing,
            random_range(int(picked, "_iMin"), int(picked, "_iMax")),
        );
        used.insert(int(picked, "_iSubAttriID"));
        existing += 1;
    }
}

fn weighted_emblem_row(rows: &[serde_json::Value]) -> Option<&serde_json::Value> {
    let total = rows
        .iter()
        .map(|row| int(row, "_iWeight").max(0))
        .sum::<i64>();
    if total <= 0 {
        return None;
    }
    let mut roll = rand::thread_rng().gen_range(0..total);
    for row in rows {
        roll -= int(row, "_iWeight").max(0);
        if roll < 0 {
            return Some(row);
        }
    }
    None
}

async fn emblem_switch_plan(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = EmbleSwitchPlanReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let mut error = if !growth_open(state, &role, 55, false) {
        ERROR_FEATURE
    } else if role
        .growth
        .emblems
        .emble_plans
        .contains_key(&request.target_index)
    {
        0
    } else {
        ERROR_PLAN
    };
    if error == 0 {
        let mut growth = role.growth.clone();
        growth.emblems.current_plan = request.target_index;
        error = commit_scheme(
            state,
            session_id,
            &role,
            growth.clone(),
            Vec::new(),
            Vec::new(),
            marker_updates(&growth, &role.items, state.world_data.data()),
        )
        .await;
    }
    state.send_game(
        session_id,
        EMBLEM_SWITCH_PLAN,
        &EmbleSwitchPlanResp {
            result: error,
            current_plan: request.target_index,
        },
    );
}

async fn emblem_rename_plan(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = EmblemPlanChangeNameReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let mut error = if !growth_open(state, &role, 55, false) {
        ERROR_FEATURE
    } else if !role
        .growth
        .emblems
        .emble_plans
        .contains_key(&request.target_index)
        || request.name.trim().is_empty()
        || request.name.chars().count()
            > public_param(state.world_data.data(), "SchemeNameNumMax").max(8) as usize
        || request.name.chars().any(char::is_control)
    {
        ERROR_NAME
    } else {
        0
    };
    if error == 0 {
        let mut growth = role.growth.clone();
        if let Some(plan) = growth.emblems.emble_plans.get_mut(&request.target_index) {
            plan.plan_name = request.name;
            error = commit_scheme(
                state,
                session_id,
                &role,
                growth,
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )
            .await;
        } else {
            error = ERROR_NAME;
        }
    }
    state.send_game(
        session_id,
        EMBLEM_RENAME_PLAN,
        &EmblemPlanChangeNameResp { result: error },
    );
}

fn paragon_nodes(data: &GameData) -> std::collections::BTreeMap<i32, (i32, i32, Vec<i32>)> {
    let mut groups = std::collections::BTreeMap::<i32, i32>::new();
    for row in data.table("PatronTalentGroupConfig").values() {
        for id in row
            .get("_kTalentPoints")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(id) = id.as_i64() {
                groups.insert(id as i32, int(row, "_iID") as i32);
            }
        }
    }
    let mut nodes = std::collections::BTreeMap::new();
    for row in data.table("PatronTalentConfig").values() {
        let id = int(row, "_iID") as i32;
        if let Some(group) = groups.get(&id) {
            nodes.insert(
                id,
                (
                    *group,
                    int(row, "_iType") as i32,
                    row.get("_iPostTalentID")
                        .and_then(serde_json::Value::as_array)
                        .map(|ids| {
                            ids.iter()
                                .filter_map(|id| id.as_i64().map(|id| id as i32))
                                .collect()
                        })
                        .unwrap_or_default(),
                ),
            );
        }
    }
    nodes
}

fn paragon_points(data: &GameData, level: i32, growth: &CharacterGrowthState) -> i64 {
    let earned = data
        .table("PatronLevelConfig")
        .values()
        .filter(|row| int(row, "_iPatronLv") <= i64::from(level.max(1)))
        .map(|row| int(row, "_iStatusPoint"))
        .sum::<i64>();
    earned
        - growth
            .paragon
            .runegroup
            .values()
            .map(|rune| i64::from(rune.points))
            .sum::<i64>()
}

fn paragon_groups(data: &GameData, growth: &CharacterGrowthState) -> Vec<i32> {
    let nodes = paragon_nodes(data);
    let groups = nodes
        .values()
        .map(|(group, _, _)| *group)
        .collect::<BTreeSet<_>>();
    let mut active = Vec::new();
    for group in groups {
        if let Some(previous) = active.last() {
            let completed = nodes
                .values()
                .filter(|(node_group, _, _)| node_group == previous)
                .all(|(id, _, _)| {
                    let max = data
                        .table("PatronTalentConfig")
                        .values()
                        .find(|row| int(row, "_iID") == i64::from(*id))
                        .map(|row| int(row, "_iMaxLevel"))
                        .unwrap_or(0);
                    growth
                        .paragon
                        .runegroup
                        .get(id)
                        .map(|rune| rune.points)
                        .unwrap_or(0)
                        >= max as i32
                });
            if !completed {
                break;
            }
        }
        active.push(group);
    }
    active
}

fn paragon_increment(growth: &CharacterGrowthState, version: i64) -> DbParagonLevelIncrement {
    use db_paragon_level_increment as inc;
    DbParagonLevelIncrement {
        version,
        sync_all_mark: true,
        exp: Some(growth.paragon_exp),
        left_points: Some(paragon_points_data(growth)),
        lv: Some(growth.paragon_level.max(1)),
        runegroup: growth
            .paragon
            .runegroup
            .iter()
            .map(|(id, rune)| {
                (
                    *id,
                    inc::RunegroupFieldIncrement {
                        value: Some(inc::runegroup_field_increment::Value::All(rune.clone())),
                    },
                )
            })
            .collect(),
        active_group: growth
            .paragon
            .active_group
            .iter()
            .map(|(id, group)| {
                (
                    *id,
                    inc::ActiveGroupFieldIncrement {
                        value: Some(inc::active_group_field_increment::Value::All(*group)),
                    },
                )
            })
            .collect(),
        lv_power: Some(growth.paragon.lv_power),
        extra_add: Some(growth.paragon.extra_add),
    }
}

fn paragon_points_data(growth: &CharacterGrowthState) -> i64 {
    growth.paragon.left_points
}

pub(crate) async fn sync_paragon(state: &mut LoopState, session_id: u64) {
    let Some(growth) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.as_ref())
        .map(|role| role.growth.clone())
    else {
        return;
    };
    let mut wire = growth.clone();
    wire.paragon.lv = wire.paragon_level.max(1);
    wire.paragon.exp = wire.paragon_exp;
    wire.paragon.left_points = paragon_points(state.world_data.data(), wire.paragon_level, &wire);
    wire.paragon.active_group = paragon_groups(state.world_data.data(), &wire)
        .into_iter()
        .map(|group| (group, group))
        .collect();
    wire.paragon.lv_power =
        paragon_power(state.world_data.data(), &wire).min(i64::from(i32::MAX)) as i32;
    wire.paragon.extra_add = paragon_exp_bonus(
        state.world_data.data(),
        wire.paragon_level,
        state.config.server_open_time_secs,
    ) as f64;
    let nodes = paragon_nodes(state.world_data.data());
    let highest = nodes.keys().copied().max().unwrap_or(0);
    wire.paragon
        .runegroup
        .retain(|id, _| nodes.contains_key(id));
    for id in 1..=highest {
        let rune = wire.paragon.runegroup.entry(id).or_default();
        if !nodes.contains_key(&id) {
            rune.points = 0;
            rune.rune = None;
        } else if nodes.get(&id).is_some_and(|(_, kind, _)| *kind != 1) && rune.rune.is_none() {
            rune.rune = Some(Default::default());
        }
    }
    let version = state.next_sync_version(session_id, PARAGON_SYNC);
    state.send_game(session_id, PARAGON_SYNC, &paragon_increment(&wire, version));
}

pub(crate) fn paragon_power_public(data: &GameData, growth: &CharacterGrowthState) -> i64 {
    paragon_power(data, growth)
}

fn paragon_power(data: &GameData, growth: &CharacterGrowthState) -> i64 {
    let nodes = paragon_nodes(data);
    let active = paragon_groups(data, growth)
        .into_iter()
        .collect::<BTreeSet<_>>();
    let mut power = 0_i64;
    for (id, (group, _, _)) in &nodes {
        if !active.contains(group) {
            continue;
        }
        let points = growth
            .paragon
            .runegroup
            .get(id)
            .map(|rune| rune.points)
            .unwrap_or(0);
        if points > 0 {
            if let Some(values) = data
                .row("PatronTalentConfig", i64::from(*id))
                .and_then(|row| row.get("_iSeasonPower"))
                .and_then(serde_json::Value::as_array)
            {
                power = power.saturating_add(
                    values
                        .get((points - 1) as usize)
                        .and_then(ro3_data::int_value)
                        .unwrap_or(0),
                );
            }
        }
        if let Some(core) = growth
            .paragon
            .runegroup
            .get(id)
            .and_then(|rune| rune.rune.as_ref())
            .filter(|core| core.item_entry > 0)
        {
            power = power.saturating_add(
                data.row("PatronRuneConfig", i64::from(core.item_entry))
                    .map(|row| int(row, "_iSeasonPower"))
                    .unwrap_or(0),
            );
        }
    }
    power
}

pub(crate) fn paragon_exp_bonus(data: &GameData, level: i32, server_start_secs: u64) -> i64 {
    let day = ro3_data::GameData::server_day(server_start_secs, crate::now_secs());
    let server_level = data
        .table("PatronWordLvConfig")
        .values()
        .filter(|row| int(row, "_iDay") == day)
        .map(|row| int(row, "_iServerPatronLv"))
        .next()
        .filter(|level| *level > 0)
        .unwrap_or_else(|| {
            data.table("PatronWordLvConfig")
                .values()
                .map(|row| int(row, "_iServerPatronLv"))
                .max()
                .unwrap_or(0)
        });
    let gap = i64::from(level.max(1)) - server_level;
    data.table("PatronExpAddConfig")
        .values()
        .filter(|row| int(row, "_iBaseLvGap") >= gap)
        .min_by_key(|row| int(row, "_iBaseLvGap"))
        .map(|row| int(row, "_iPursueExpAdditionPercent"))
        .unwrap_or(0)
}

pub(crate) fn paragon_base_overflow(
    data: &GameData,
    _career: i32,
    level: i32,
    exp: i64,
    base_exp: i64,
    day: i64,
) -> i64 {
    let cap = data.base_level_limit_on_day(day);
    if level >= cap {
        return base_exp.max(0);
    }
    let mut level = level;
    let mut remaining = exp.saturating_add(base_exp.max(0));
    while level < cap {
        let need = data.base_exp_need(level);
        if need <= 0 || remaining < need {
            break;
        }
        remaining -= need;
        level += 1;
    }
    if level >= cap {
        remaining
    } else {
        0
    }
}

pub(crate) fn apply_paragon_exp(
    data: &GameData,
    growth: &mut CharacterGrowthState,
    exp: i64,
    server_start_secs: u64,
) {
    let mut level = growth.paragon_level.max(1);
    let bonus = paragon_exp_bonus(data, level, server_start_secs);
    let mut remaining = growth
        .paragon_exp
        .saturating_add(exp.saturating_add(exp.saturating_mul(bonus) / 1_000_000));
    loop {
        let need = data
            .row("PatronLevelConfig", i64::from(level))
            .map(|row| int(row, "_iPatronExp"))
            .unwrap_or(0);
        if need <= 0 || remaining < need {
            break;
        }
        remaining -= need;
        level += 1;
    }
    growth.paragon_level = level;
    growth.paragon_exp = remaining;
}

pub(crate) fn paragon_kill_drop(
    data: &GameData,
    _growth: &CharacterGrowthState,
    npc_id: i32,
    boss: bool,
) -> Option<i32> {
    let _ = npc_id;
    paragon_kill_drop_roll(
        data,
        rand::thread_rng().gen_range(0..if boss { 5 } else { 2_000 }),
        rand::thread_rng().gen_range(0..100),
        rand::thread_rng().gen_range(0..4),
    )
}

pub(crate) fn paragon_kill_drop_roll(
    data: &GameData,
    chance: i32,
    quality_roll: i64,
    candidate_roll: usize,
) -> Option<i32> {
    if chance != 0 {
        return None;
    }
    let weights = [50_i64, 25, 13, 7, 4, 1];
    let mut roll = quality_roll;
    let mut quality = 1;
    for (index, weight) in weights.into_iter().enumerate() {
        if roll < weight {
            quality = index as i64 + 1;
            break;
        }
        roll -= weight;
    }
    let mut candidates = data
        .table("PatronRuneConfig")
        .values()
        .map(|row| int(row, "_iID") as i32)
        .filter(|entry| {
            data.row("ItemConfig", i64::from(*entry))
                .is_some_and(|item| {
                    (920..=923).contains(&int(item, "_iSubType"))
                        && int(item, "_iQuality") == quality
                })
        })
        .collect::<Vec<_>>();
    candidates.sort_unstable();
    candidates
        .get(candidate_roll % candidates.len().max(1))
        .copied()
}

fn paragon_gate(state: &LoopState, role: &RoleInWorld) -> i32 {
    if state.role_function_open(role, 71) {
        0
    } else {
        ERROR_FEATURE
    }
}

pub(crate) fn paragon_attributes(
    data: &GameData,
    growth: &CharacterGrowthState,
) -> Vec<(i64, f64)> {
    let nodes = paragon_nodes(data);
    let active = paragon_groups(data, growth)
        .into_iter()
        .collect::<BTreeSet<_>>();
    let mut attributes = Vec::new();
    for (id, (group, _, _)) in nodes {
        if !active.contains(&group) {
            continue;
        }
        let points = growth
            .paragon
            .runegroup
            .get(&id)
            .map(|rune| rune.points)
            .unwrap_or(0);
        if points <= 0 {
            continue;
        }
        if let Some(row) = data
            .row("PatronTalentConfig", i64::from(id))
            .and_then(|row| row.get("_kTalentAttrIds"))
            .and_then(serde_json::Value::as_array)
            .and_then(|ids| ids.get((points - 1) as usize))
            .and_then(|id| id.as_i64())
            .and_then(|id| data.row("PatronTalentAttrConfig", id))
        {
            attributes.extend(pairs_f64(row.get("_kAttrs")));
        }
        if let Some(core) = growth
            .paragon
            .runegroup
            .get(&id)
            .and_then(|rune| rune.rune.as_ref())
            .filter(|core| core.item_entry > 0)
        {
            if let Some(row) = data.row("PatronRuneConfig", i64::from(core.item_entry)) {
                attributes.extend(pairs_f64(row.get("_kAttrs")));
            }
        }
    }
    attributes
}

pub(crate) fn totem_power(
    data: &GameData,
    items: &[ro3_db::ItemRow],
    growth: &CharacterGrowthState,
) -> i64 {
    let Some(plan) = growth.totems.totem_plans.get(&growth.totems.current_plan) else {
        return 0;
    };
    let mut total = 0_i64;
    for guid in plan.set_up_totem.values() {
        let Some(item) = items
            .iter()
            .find(|item| item.guid == *guid && item_kind(data, item.entry).0)
        else {
            continue;
        };
        let mut power = 0.0_f64;
        for index in 0..10 {
            let id = item.attrs.get(&(220 + index)).copied().unwrap_or(0);
            if id != 0 {
                power += item.attrs.get(&(230 + index)).copied().unwrap_or(0) as f64
                    * data
                        .row("AttributeConfig", id)
                        .map(|row| row.get("_iPower").and_then(ro3_data::number).unwrap_or(0.0))
                        .unwrap_or(0.0);
            }
        }
        for skill in totem_skills(item) {
            power += data
                .row("TotemSkillConfig", i64::from(skill))
                .map(|row| int(row, "_iPower") as f64)
                .unwrap_or(0.0);
        }
        total = total.saturating_add(power.ceil() as i64);
    }
    total
}

pub(crate) fn emblem_power(
    data: &GameData,
    items: &[ro3_db::ItemRow],
    growth: &CharacterGrowthState,
) -> i64 {
    let Some(plan) = growth.emblems.emble_plans.get(&growth.emblems.current_plan) else {
        return 0;
    };
    let mut total = 0_i64;
    for guid in plan.set_up_emblem.values() {
        let Some(item) = items
            .iter()
            .find(|item| item.guid == *guid && item_kind(data, item.entry).1)
        else {
            continue;
        };
        let mut power = data
            .row("EmblemConfig", i64::from(item.entry))
            .map(|row| int(row, "_iSeasonPower"))
            .unwrap_or(0);
        let level = item.attrs.get(&1001).copied().unwrap_or(0);
        power = power.saturating_add(
            data.row("EmblemConfig", i64::from(item.entry))
                .and_then(|row| row.get("_iLvPower"))
                .and_then(serde_json::Value::as_array)
                .and_then(|values| values.get(level.saturating_sub(1).max(0) as usize))
                .and_then(ro3_data::int_value)
                .unwrap_or(0),
        );
        total = total.saturating_add(power);
    }
    total
}

async fn commit_paragon(
    state: &mut LoopState,
    session_id: u64,
    role: &RoleInWorld,
    growth: CharacterGrowthState,
    costs: Vec<(i32, i64)>,
    grant_items: Vec<ro3_db::ItemRow>,
) -> i32 {
    match commit_growth_with_updates(
        state,
        role,
        growth,
        costs,
        Vec::new(),
        Vec::new(),
        grant_items,
    )
    .await
    {
        Ok(_) => {
            state.send_items_sync(session_id).await;
            sync_paragon(state, session_id).await;
            state.rebuild_player_properties(session_id);
            0
        }
        Err(error) => commit_error(error),
    }
}

async fn paragon_allocate(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = ParagonLevelAllocatePointReq::decode(body) else {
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
    let nodes = paragon_nodes(data);
    let Some((group, _, _)) = nodes.get(&request.slot) else {
        state.send_game(
            session_id,
            PARAGON_ALLOCATE,
            &ParagonLevelAllocatePointResp {
                result: ERROR_PARAMETER,
            },
        );
        return;
    };
    let max = data
        .table("PatronTalentConfig")
        .values()
        .find(|row| int(row, "_iID") == i64::from(request.slot))
        .map(|row| int(row, "_iMaxLevel"))
        .unwrap_or(0) as i32;
    let points = role
        .growth
        .paragon
        .runegroup
        .get(&request.slot)
        .map(|rune| rune.points)
        .unwrap_or(0);
    let predecessors = nodes
        .iter()
        .filter(|(_, (_, _, posts))| posts.contains(&request.slot))
        .map(|(id, _)| *id)
        .collect::<Vec<_>>();
    let mut error = if paragon_gate(state, &role) != 0 {
        ERROR_FEATURE
    } else if request.points <= 0
        || !paragon_groups(data, &role.growth).contains(group)
        || points + request.points > max
        || paragon_points(data, role.growth.paragon_level, &role.growth) < i64::from(request.points)
        || predecessors.iter().any(|id| {
            role.growth
                .paragon
                .runegroup
                .get(id)
                .map(|rune| rune.points)
                .unwrap_or(0)
                < data
                    .table("PatronTalentConfig")
                    .values()
                    .find(|row| int(row, "_iID") == i64::from(*id))
                    .map(|row| int(row, "_iMaxLevel"))
                    .unwrap_or(0) as i32
        })
    {
        ERROR_PARAMETER
    } else {
        0
    };
    if error == 0 {
        let mut growth = role.growth.clone();
        let rune = growth.paragon.runegroup.entry(request.slot).or_default();
        rune.points += request.points;
        error = commit_paragon(state, session_id, &role, growth, Vec::new(), Vec::new()).await;
    }
    state.send_game(
        session_id,
        PARAGON_ALLOCATE,
        &ParagonLevelAllocatePointResp { result: error },
    );
}

async fn paragon_install(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = ParagonLevelRuneInstallReq::decode(body) else {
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
    let nodes = paragon_nodes(data);
    let Some((_, kind, _)) = nodes.get(&request.slot) else {
        state.send_game(
            session_id,
            PARAGON_INSTALL,
            &ParagonLevelRuneInstallResp {
                result: ERROR_PARAMETER,
            },
        );
        return;
    };
    let Some(item) = role
        .items
        .iter()
        .find(|item| item.guid == request.rune_guid && item.grid == 0 && !item.is_locked)
    else {
        state.send_game(
            session_id,
            PARAGON_INSTALL,
            &ParagonLevelRuneInstallResp {
                result: ERROR_SHORT,
            },
        );
        return;
    };
    let valid = data
        .row("ItemConfig", i64::from(item.entry))
        .is_some_and(|row| int(row, "_iSubType") == i64::from(*kind))
        && data
            .row("PatronRuneConfig", i64::from(item.entry))
            .is_some();
    let mut error = if paragon_gate(state, &role) != 0 {
        ERROR_FEATURE
    } else if !valid
        || nodes
            .get(&request.slot)
            .is_none_or(|(group, _, _)| !paragon_groups(data, &role.growth).contains(group))
        || role
            .growth
            .paragon
            .runegroup
            .get(&request.slot)
            .map(|rune| rune.points)
            .unwrap_or(0)
            <= 0
        || *kind == 1
    {
        ERROR_PARAMETER
    } else if item.is_locked
        || totem_reserved(&role.growth, item.guid)
        || emblem_reserved(&role.growth, item.guid)
    {
        ERROR_SHORT
    } else {
        0
    };
    if error == 0 {
        let mut growth = role.growth.clone();
        let mut granted = Vec::new();
        if let Some(previous) = growth
            .paragon
            .runegroup
            .get(&request.slot)
            .and_then(|rune| rune.rune.clone())
            .filter(|rune| rune.item_entry > 0)
        {
            granted.push(returned_item(&previous));
        }
        growth
            .paragon
            .runegroup
            .entry(request.slot)
            .or_default()
            .rune = Some(crate::item_base_info(data, item));
        let mut consumed = item.clone();
        consumed.stack = 0;
        error = commit_growth_with_updates(
            state,
            &role,
            growth,
            Vec::new(),
            Vec::new(),
            vec![consumed],
            granted,
        )
        .await
        .map_or_else(commit_error, |_| 0);
        if error == 0 {
            state.send_items_sync(session_id).await;
            sync_paragon(state, session_id).await;
        }
    }
    state.send_game(
        session_id,
        PARAGON_INSTALL,
        &ParagonLevelRuneInstallResp { result: error },
    );
}

fn returned_item(rune: &ro3_proto::romsg::ItemBaseInfo) -> ro3_db::ItemRow {
    ro3_db::ItemRow {
        guid: 0,
        entry: rune.item_entry,
        stack: 1,
        pack: 1,
        sort: 0,
        expire_tm: rune.expire_tm,
        is_locked: rune.is_locked,
        bind_type: rune
            .item_bind_info
            .as_ref()
            .map(|bind| bind.item_bind_type)
            .unwrap_or(0),
        bind_expire: rune
            .item_bind_info
            .as_ref()
            .map(|bind| bind.expire_time_stamp)
            .unwrap_or(0),
        grid: 0,
        attrs: rune
            .item_infos
            .iter()
            .filter_map(|(id, value)| match &value.val {
                Some(ro3_proto::romsg::item_attr_value::Val::LongVal(value)) => Some((*id, *value)),
                _ => None,
            })
            .collect(),
        enchantments: Default::default(),
    }
}

async fn paragon_remove(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = ParagonLevelRuneRemoveReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let gate = paragon_gate(state, &role);
    if gate != 0 {
        state.send_game(
            session_id,
            PARAGON_REMOVE,
            &ParagonLevelRuneRemoveResp { result: gate },
        );
        return;
    }
    let Some(rune) = role
        .growth
        .paragon
        .runegroup
        .get(&request.slot_id)
        .and_then(|rune| rune.rune.clone())
        .filter(|rune| rune.item_entry > 0)
    else {
        state.send_game(
            session_id,
            PARAGON_REMOVE,
            &ParagonLevelRuneRemoveResp {
                result: ERROR_PARAMETER,
            },
        );
        return;
    };
    let mut growth = role.growth.clone();
    if let Some(entry) = growth.paragon.runegroup.get_mut(&request.slot_id) {
        entry.rune = None;
    }
    let error = commit_paragon(
        state,
        session_id,
        &role,
        growth,
        Vec::new(),
        vec![returned_item(&rune)],
    )
    .await;
    state.send_game(
        session_id,
        PARAGON_REMOVE,
        &ParagonLevelRuneRemoveResp { result: error },
    );
}

async fn paragon_reset(state: &mut LoopState, session_id: u64, ids: &[i32]) -> i32 {
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return ERROR_PARAMETER;
    };
    let gate = paragon_gate(state, &role);
    if gate != 0 {
        return gate;
    }
    let mut growth = role.growth.clone();
    let mut granted = Vec::new();
    for id in ids {
        if let Some(rune) = growth.paragon.runegroup.get_mut(id) {
            if let Some(core) = rune.rune.take().filter(|core| core.item_entry > 0) {
                granted.push(returned_item(&core));
            }
            rune.points = 0;
        }
    }
    commit_paragon(state, session_id, &role, growth, Vec::new(), granted).await
}

async fn paragon_reset_all(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(_) = ParagonLevelResetAllReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let ids = paragon_nodes(state.world_data.data())
        .into_keys()
        .collect::<Vec<_>>();
    if paragon_gate(state, &role) != 0
        || role
            .growth
            .paragon
            .runegroup
            .values()
            .all(|rune| rune.points == 0)
    {
        state.send_game(
            session_id,
            PARAGON_RESET_ALL,
            &ParagonLevelResetAllResp {
                result: ERROR_PARAMETER,
            },
        );
        return;
    }
    let error = paragon_reset(state, session_id, &ids).await;
    state.send_game(
        session_id,
        PARAGON_RESET_ALL,
        &ParagonLevelResetAllResp { result: error },
    );
}

async fn paragon_reset_single(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = ParagonLevelResetSingleReq::decode(body) else {
        return;
    };
    let nodes = paragon_nodes(state.world_data.data());
    if !nodes.contains_key(&request.slot_id)
        || state
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_none_or(|role| {
                role.growth
                    .paragon
                    .runegroup
                    .get(&request.slot_id)
                    .map(|rune| rune.points)
                    .unwrap_or(0)
                    <= 0
            })
    {
        state.send_game(
            session_id,
            PARAGON_RESET_SINGLE,
            &ParagonLevelResetSingleResp {
                result: ERROR_PARAMETER,
            },
        );
        return;
    }
    let mut ids = Vec::new();
    let mut open = vec![request.slot_id];
    while let Some(id) = open.pop() {
        if ids.contains(&id) {
            continue;
        }
        if let Some((_, _, posts)) = nodes.get(&id) {
            ids.push(id);
            open.extend(posts);
        }
    }
    let error = paragon_reset(state, session_id, &ids).await;
    state.send_game(
        session_id,
        PARAGON_RESET_SINGLE,
        &ParagonLevelResetSingleResp { result: error },
    );
}

fn pairs_f64(value: Option<&serde_json::Value>) -> Vec<(i64, f64)> {
    value
        .and_then(serde_json::Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let row = row.as_array()?;
                    Some((row.first()?.as_i64()?, row.get(1)?.as_f64()?))
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn resonance_attributes(
    data: &GameData,
    items: &[ro3_db::ItemRow],
    growth: &CharacterGrowthState,
) -> Vec<(i64, f64)> {
    let mut marks = std::collections::BTreeMap::<i64, i64>::new();
    let mut attrs = Vec::new();
    if let Some(plan) = growth.emblems.emble_plans.get(&growth.emblems.current_plan) {
        for guid in plan.set_up_emblem.values() {
            let Some(item) = items
                .iter()
                .find(|item| item.guid == *guid && item_kind(data, item.entry).1)
            else {
                continue;
            };
            let count = data
                .row("EmblemConfig", i64::from(item.entry))
                .map(|row| int(row, "_kInitialMark"))
                .unwrap_or(0);
            for index in 0..count {
                if let Some(mark) = item.attrs.get(&(1021 + index as i32)) {
                    *marks.entry(*mark).or_default() += 1;
                }
            }
        }
    }
    if let Some(plan) = growth.totems.totem_plans.get(&growth.totems.current_plan) {
        let mut level = 0_i64;
        for row in data.table("TotemLvConfig").values() {
            let mut total = 0_i64;
            for prior in data
                .table("TotemLvConfig")
                .values()
                .filter(|prior| int(prior, "_iLv") <= int(row, "_iLv"))
            {
                total += int(prior, "_iExp");
            }
            if total <= growth.totems.totem_total_exp {
                level = level.max(int(row, "_iLv"));
            }
        }
        let multiplier = data
            .table("TotemLvConfig")
            .values()
            .find(|row| int(row, "_iLv") == level)
            .map(|row| 1.0 + int(row, "_iAttributeEnhance") as f64 / 10_000.0)
            .unwrap_or(1.0);
        for guid in plan.set_up_totem.values() {
            let Some(item) = items
                .iter()
                .find(|item| item.guid == *guid && item_kind(data, item.entry).0)
            else {
                continue;
            };
            for index in 0..10 {
                let id = item.attrs.get(&(220 + index)).copied().unwrap_or(0);
                if id != 0 {
                    attrs.push((
                        id,
                        item.attrs.get(&(230 + index)).copied().unwrap_or(0) as f64 * multiplier,
                    ));
                }
            }
        }
    }
    let mut attributes = Vec::new();
    for row in data.table("EmblemMarkConfig").values() {
        if int(row, "_iMarkStage") <= 0
            || marks.get(&int(row, "_iEmblemMarkID")).copied().unwrap_or(0) < int(row, "_iMarkNum")
        {
            continue;
        }
        attributes.extend(pairs_f64(row.get("_kBasicAttribute")));
        for effect in row
            .get("_kSpecialAttribute")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(effect) = data.row("SpecialEffectConfig", effect.as_i64().unwrap_or(0)) else {
                continue;
            };
            for op in effect
                .get("_kSpecialEffect")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(op) = op.as_array() else {
                    continue;
                };
                if op.len() == 3 && op[0].as_i64() == Some(1) {
                    if let (Some(id), Some(value)) = (op[1].as_i64(), op[2].as_f64()) {
                        attributes.push((id, value));
                    }
                }
            }
        }
    }
    attrs.extend(attributes);
    attrs
}

fn commit_error(error: DbError) -> i32 {
    match error {
        DbError::Commit(message) if message == "character growth materials short" => ERROR_SHORT,
        _ => ERROR_CONFLICT,
    }
}

async fn pet_level(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = PetLvUpReq::decode(body) else {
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
    let count = match request.e_type {
        value if value == EPetLvUpType::One as i32 => 1,
        value if value == EPetLvUpType::Ten as i32 => 10,
        _ => 0,
    };
    let mut pet = role.growth.pets.list_pet.get(&request.pet_id).cloned();
    let mut error = if count == 0 || pet.is_none() {
        ERROR_PARAMETER
    } else if pet.as_ref().is_some_and(|pet| pet.level + count > 99) {
        ERROR_PET
    } else {
        0
    };
    let mut costs = Vec::new();
    let mut level_exp = 0;
    if error == 0 {
        let Some(current) = pet.as_mut() else {
            state.send_game(
                session_id,
                PET_LEVEL,
                &PetLvUpResp {
                    result: ERROR_PARAMETER,
                    e_type: request.e_type,
                    pet_id: request.pet_id,
                    new_level: 0,
                    level_exp: 0,
                },
            );
            return;
        };
        if let Some((level, mut need)) = book_need(data, current, count) {
            for (entry, exp) in BOOKS {
                if need <= 0 {
                    break;
                }
                let have = role
                    .items
                    .iter()
                    .filter(|item| item.grid == 0 && item.entry == entry && !item.is_locked)
                    .map(|item| i64::from(item.stack))
                    .sum::<i64>();
                let take = ((need + exp - 1) / exp).min(have);
                if take > 0 {
                    costs.push((entry, take));
                    need -= take * exp;
                }
            }
            if need > 0 {
                error = ERROR_SHORT;
            } else {
                current.level = level;
                current.level_exp = -need;
                level_exp = current.level_exp;
            }
        } else {
            error = ERROR_PET;
        }
    }
    if error == 0 {
        let mut growth = role.growth.clone();
        for (entry, count) in &costs {
            growth
                .pet_books
                .entry(request.pet_id)
                .or_default()
                .entry(*entry)
                .and_modify(|spent| *spent += count)
                .or_insert(*count);
        }
        if let Some(updated_pet) = pet.clone() {
            growth.pets.list_pet.insert(request.pet_id, updated_pet);
            error = commit_growth(state, &role, growth, costs, Vec::new())
                .await
                .map_or_else(commit_error, |_| 0);
            if error == 0 {
                state.send_items_sync(session_id).await;
                sync(state, session_id).await;
            }
        } else {
            error = ERROR_PARAMETER;
        }
    }
    state.send_game(
        session_id,
        PET_LEVEL,
        &PetLvUpResp {
            result: error,
            e_type: request.e_type,
            pet_id: request.pet_id,
            new_level: pet.map(|pet| pet.level).unwrap_or(0),
            level_exp,
        },
    );
}

async fn pet_progress(state: &mut LoopState, session_id: u64, body: &[u8]) {
    pet_advance(state, session_id, body, false).await;
}

async fn pet_star(state: &mut LoopState, session_id: u64, body: &[u8]) {
    pet_advance(state, session_id, body, true).await;
}

async fn pet_advance(state: &mut LoopState, session_id: u64, body: &[u8], star: bool) {
    let pet_id = if star {
        PetStarUpReq::decode(body).map(|request| request.pet_id)
    } else {
        PetProgressUpReq::decode(body).map(|request| request.pet_id)
    };
    let Ok(pet_id) = pet_id else {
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
    let Some(mut pet) = role.growth.pets.list_pet.get(&pet_id).cloned() else {
        return;
    };
    let mut error =
        if pet.star >= 6 || (star && pet.star_progress != 3) || (!star && pet.star_progress >= 3) {
            ERROR_PET
        } else {
            0
        };
    if star {
        pet.star += 1;
        pet.star_progress = 0;
    } else {
        pet.star_progress += 1;
    }
    let costs = piece(data, pet_id, pet.star, pet.star_progress);
    if error == 0 && costs.is_empty() {
        error = ERROR_PET;
    }
    if error == 0 {
        let mut growth = role.growth.clone();
        growth.pets.list_pet.insert(pet_id, pet.clone());
        error = commit_growth(state, &role, growth, costs, Vec::new())
            .await
            .map_or_else(commit_error, |_| 0);
        if error == 0 {
            state.send_items_sync(session_id).await;
            sync(state, session_id).await;
        }
    }
    if star {
        state.send_game(
            session_id,
            PET_STAR,
            &PetStarUpResp {
                result: error,
                pet_id,
                star: pet.star,
                star_progress: pet.star_progress,
            },
        );
    } else {
        state.send_game(
            session_id,
            PET_PROGRESS,
            &PetProgressUpResp {
                result: error,
                pet_id,
                star_progress: pet.star_progress,
            },
        );
    }
}

async fn pet_combine(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = PetCombineReq::decode(body) else {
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
    let mut error = if pet_row(data, request.pet_id).is_none()
        || role.growth.pets.list_pet.contains_key(&request.pet_id)
    {
        ERROR_PET
    } else {
        0
    };
    let costs = piece(data, request.pet_id, 1, 0);
    if error == 0 && costs.is_empty() {
        error = ERROR_PET;
    }
    if error == 0 {
        let mut growth = role.growth.clone();
        growth
            .pets
            .list_pet
            .insert(request.pet_id, new_pet(request.pet_id));
        error = commit_growth(state, &role, growth, costs, Vec::new())
            .await
            .map_or_else(commit_error, |_| 0);
        if error == 0 {
            state.send_items_sync(session_id).await;
            sync(state, session_id).await;
        }
    }
    state.send_game(
        session_id,
        PET_COMBINE,
        &PetCombineResp {
            result: error,
            pet_id: request.pet_id,
        },
    );
}

async fn pet_rebirth(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = PetRebirthReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let Some(mut pet) = role.growth.pets.list_pet.get(&request.pet_id).cloned() else {
        return;
    };
    let mut error = if pet.level <= 1 { ERROR_PET } else { 0 };
    let refund = role
        .growth
        .pet_books
        .get(&request.pet_id)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .collect::<Vec<_>>();
    if error == 0 {
        pet.level = 1;
        pet.level_exp = 0;
        let mut growth = role.growth.clone();
        growth.pet_books.remove(&request.pet_id);
        growth.pets.list_pet.insert(request.pet_id, pet);
        error = commit_growth(state, &role, growth, Vec::new(), refund)
            .await
            .map_or_else(commit_error, |_| 0);
        if error == 0 {
            state.send_items_sync(session_id).await;
            sync(state, session_id).await;
        }
    }
    state.send_game(
        session_id,
        PET_REBIRTH,
        &PetRebirthResp {
            result: error,
            pet_id: request.pet_id,
        },
    );
}

fn slots(pets: &DbPetInfo, source: i32) -> Option<&std::collections::HashMap<i32, i32>> {
    let plan = pets.setup_plans.get(&pets.current_plan)?;
    match source {
        1 => Some(&plan.set_up_pets),
        2 => Some(&plan.support_pets),
        _ => None,
    }
}

fn slots_mut(
    pets: &mut DbPetInfo,
    source: i32,
) -> Option<&mut std::collections::HashMap<i32, i32>> {
    let plan = pets.setup_plans.get_mut(&pets.current_plan)?;
    match source {
        1 => Some(&mut plan.set_up_pets),
        2 => Some(&mut plan.support_pets),
        _ => None,
    }
}

async fn pet_lineup(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = PetStateUpdateReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    if !role
        .growth
        .pets
        .setup_plans
        .contains_key(&role.growth.pets.current_plan)
    {
        let mut growth = role.growth.clone();
        normalize(&mut growth.pets);
        if commit_growth(state, &role, growth, Vec::new(), Vec::new())
            .await
            .is_err()
        {
            return;
        }
    }
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let pets = &role.growth.pets;
    let plan_index = pets.current_plan;
    let source = request.source;
    let target = request.target;
    let invalid_slot = !(0..=2).contains(&source)
        || !(0..=2).contains(&target)
        || source == 0 && request.source_slot_index != 0
        || target == 0 && request.target_slot_index != 0
        || source == target && request.source_slot_index == request.target_slot_index;
    let mut error = if !pets.list_pet.contains_key(&request.pet_id) {
        ERROR_PET
    } else if invalid_slot
        || (source != 0
            && slots(pets, source).and_then(|map| map.get(&request.source_slot_index))
                != Some(&request.pet_id))
    {
        ERROR_PARAMETER
    } else {
        0
    };
    if error == 0 && target != 0 {
        let max = if target == 1 {
            state
                .world_data
                .data()
                .table("PublicParamConfig")
                .values()
                .find_map(|row| row.get("PetFightFieldNum"))
                .and_then(ro3_data::int_value)
                .unwrap_or(4)
        } else {
            state
                .world_data
                .data()
                .table("PublicParamConfig")
                .values()
                .find_map(|row| row.get("PetAssistFieldNum"))
                .and_then(ro3_data::int_value)
                .unwrap_or(5)
        };
        if request.target_slot_index < 1 || request.target_slot_index > max as i32 {
            error = ERROR_PLAN;
        }
    }
    if error == 0 {
        let mut growth = role.growth.clone();
        let displaced = if target == 0 {
            0
        } else {
            slots(&growth.pets, target)
                .and_then(|map| map.get(&request.target_slot_index))
                .copied()
                .unwrap_or(0)
        };
        if source != 0 {
            if let Some(map) = slots_mut(&mut growth.pets, source) {
                map.remove(&request.source_slot_index);
            }
        }
        if target != 0 {
            if let Some(map) = slots_mut(&mut growth.pets, target) {
                map.insert(request.target_slot_index, request.pet_id);
            }
        }
        if displaced != 0 && source != 0 {
            if let Some(map) = slots_mut(&mut growth.pets, source) {
                map.insert(request.source_slot_index, displaced);
            }
        }
        error = commit_growth(state, &role, growth, Vec::new(), Vec::new())
            .await
            .map_or_else(commit_error, |_| 0);
        if error == 0 {
            sync(state, session_id).await;
        }
    }
    let (set_up_pets, support_pets) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.as_ref())
        .and_then(|role| role.growth.pets.setup_plans.get(&plan_index))
        .map(|plan| (plan.set_up_pets.clone(), plan.support_pets.clone()))
        .unwrap_or_default();
    state.send_game(
        session_id,
        PET_LINEUP,
        &PetStateUpdateResp {
            result: error,
            req: Some(request),
            set_up_pets,
            support_pets,
        },
    );
}

async fn pet_switch_plan(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = PetSwitchPlanReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let mut error = if role
        .growth
        .pets
        .setup_plans
        .contains_key(&request.target_index)
    {
        0
    } else {
        ERROR_PLAN
    };
    if error == 0 {
        let mut growth = role.growth.clone();
        growth.pets.current_plan = request.target_index;
        error = commit_growth(state, &role, growth, Vec::new(), Vec::new())
            .await
            .map_or_else(commit_error, |_| 0);
        if error == 0 {
            sync(state, session_id).await;
        }
    }
    state.send_game(
        session_id,
        PET_SWITCH_PLAN,
        &PetSwitchPlanResp {
            result: error,
            current_plan: request.target_index,
        },
    );
}

async fn pet_rename_plan(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = PetChangePlanNameReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let mut error = if !role
        .growth
        .pets
        .setup_plans
        .contains_key(&request.target_index)
    {
        ERROR_PLAN
    } else if request.name.chars().count() > 32 || request.name.chars().any(char::is_control) {
        ERROR_PARAMETER
    } else {
        0
    };
    if error == 0 {
        let mut growth = role.growth.clone();
        if let Some(plan) = growth.pets.setup_plans.get_mut(&request.target_index) {
            plan.plan_name = request.name;
            error = commit_growth(state, &role, growth, Vec::new(), Vec::new())
                .await
                .map_or_else(commit_error, |_| 0);
            if error == 0 {
                sync(state, session_id).await;
            }
        } else {
            error = ERROR_PLAN;
        }
    }
    state.send_game(
        session_id,
        PET_RENAME_PLAN,
        &PetChangePlanNameResp { result: error },
    );
}

async fn pet_activate(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = PetCollectActiveReq::decode(body) else {
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session_id)
        .and_then(|session| session.role.clone())
    else {
        return;
    };
    let pet_id = i32::try_from(request.pet_id).unwrap_or(0);
    let mut error = if pet_id <= 0
        || role
            .growth
            .pets
            .list_pet
            .get(&pet_id)
            .is_none_or(|pet| pet.is_active_collect)
    {
        ERROR_PET
    } else {
        0
    };
    let mut grants = Vec::new();
    if error == 0 {
        if let Some(row) = pet_row(state.world_data.data(), pet_id) {
            let award = int(row, "_iActiveAward");
            if award > 0 {
                if let Some(group) = state.world_data.data().row("MultiverseGroupConfig", award) {
                    let id = int(group, "_iValue_default");
                    if id > 0 {
                        let configs = state
                            .world_data
                            .data()
                            .row("AwardConfig", id)
                            .and_then(|row| row.as_array());
                        for config in configs.into_iter().flatten() {
                            for (entry, count) in pairs(config.get("_kItem")) {
                                grants.push((entry, count));
                            }
                        }
                    }
                }
            }
        }
        let mut growth = role.growth.clone();
        let mut earned = 0_i64;
        if let Some(row) = pet_row(state.world_data.data(), pet_id) {
            earned = int(row, "_iActiveAwardExp");
        }
        if let Some(current) = growth.pets.list_pet.get_mut(&pet_id) {
            if earned > 0 {
                current.level_exp = current.level_exp.saturating_add(earned);
            }
            current.is_active_collect = true;
            error = commit_growth(state, &role, growth, Vec::new(), grants)
                .await
                .map_or_else(commit_error, |_| 0);
            if error == 0 {
                state.send_items_sync(session_id).await;
                sync(state, session_id).await;
            }
        } else {
            error = ERROR_PET;
        }
    }
    state.send_game(
        session_id,
        PET_ACTIVATE,
        &PetCollectActiveRes {
            result: i64::from(error),
            pet_id: request.pet_id,
        },
    );
}

async fn pet_generate_egg(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = PetGenEggReq::decode(body) else {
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
    let Some(config) = data.row("PetIncubationSlotConfig", request.round_id) else {
        return;
    };
    let mut error = if !egg_slot_open(data, &role.growth.pets, request.slot_id)
        || role
            .growth
            .pets
            .incubation_slot
            .get(&request.slot_id)
            .is_some_and(|slot| slot.incubate_info.contains_key(&request.round_id))
    {
        ERROR_PARAMETER
    } else {
        0
    };
    let costs = pairs(config.get("_kMaterial"));
    if error == 0 && costs.is_empty() {
        error = ERROR_FEATURE;
    }
    if error == 0 {
        let pool_id = config
            .get("_kSubBanner")
            .and_then(serde_json::Value::as_array)
            .and_then(|pools| pools.first())
            .and_then(ro3_data::int_value)
            .unwrap_or(0);
        let result = data
            .table("DrawPoolConfig")
            .values()
            .find(|row| int(row, "_iID") == pool_id);
        let Some(result) = result else {
            return;
        };
        let Some(item) = result
            .get("_kItem")
            .and_then(serde_json::Value::as_array)
            .and_then(|items| items.first())
        else {
            return;
        };
        let award_type = if item.get(0).and_then(ro3_data::int_value) == Some(1) {
            1
        } else {
            2
        };
        let award_id = item.get(1).and_then(ro3_data::int_value).unwrap_or(0);
        let award_count = item.get(2).and_then(ro3_data::int_value).unwrap_or(0);
        if award_id <= 0 || award_count <= 0 {
            return;
        }
        let now = crate::now_secs() as i64;
        let mut growth = role.growth.clone();
        let slot = growth
            .pets
            .incubation_slot
            .entry(request.slot_id)
            .or_insert(DbSlotInfo {
                slot_id: request.slot_id,
                ..Default::default()
            });
        slot.incubate_info.insert(
            request.round_id,
            DbIncubateInfo {
                incubate_time: now,
                acc_time: 0,
                award_type,
                award_id,
                award_count,
            },
        );
        error = commit_growth(state, &role, growth, costs, Vec::new())
            .await
            .map_or_else(commit_error, |_| 0);
        if error == 0 {
            state.send_items_sync(session_id).await;
            sync(state, session_id).await;
        }
    }
    state.send_game(
        session_id,
        PET_GENERATE_EGG,
        &PetGenEggRes {
            result: i64::from(error),
        },
    );
}

async fn pet_collect_egg(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = PetEggRewardReq::decode(body) else {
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
    let now = crate::now_secs() as i64;
    let mut error = if request.slot_ids.is_empty()
        || request.slot_ids.len() > 5
        || request.slot_ids.iter().collect::<BTreeSet<_>>().len() != request.slot_ids.len()
    {
        ERROR_PARAMETER
    } else {
        0
    };
    let mut rewards = Vec::new();
    if error == 0 {
        for slot in &request.slot_ids {
            let Some(egg) = role
                .growth
                .pets
                .incubation_slot
                .get(slot)
                .and_then(|slot| slot.incubate_info.get(&request.round_id))
            else {
                error = ERROR_PARAMETER;
                break;
            };
            if remaining(data, &role.growth.pets, egg, now) > 0 {
                error = ERROR_PARAMETER;
                break;
            }
            rewards.push((*slot, *egg));
        }
    }
    let mut pets = Vec::new();
    let mut normals = Vec::new();
    let mut broken = Vec::new();
    let mut grants = Vec::new();
    if error == 0 {
        let mut growth = role.growth.clone();
        for (slot, egg) in rewards {
            if data
                .row("PetIncubationResultConfig", egg.award_id)
                .is_none()
            {
                error = ERROR_PET;
                break;
            }
            if egg.award_type == 1
                && egg.award_count == 1
                && pet_row(data, egg.award_id as i32).is_some()
            {
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    growth.pets.list_pet.entry(egg.award_id as i32)
                {
                    entry.insert(new_pet(egg.award_id as i32));
                    pets.push(PetEggRewardItem {
                        item_id: egg.award_id,
                        count: egg.award_count,
                    });
                } else {
                    let Some(decompose) = pet_row(data, egg.award_id as i32)
                        .and_then(|row| row.get("_kDecompose"))
                        .and_then(serde_json::Value::as_array)
                    else {
                        error = ERROR_PET;
                        break;
                    };
                    let entry = decompose.first().and_then(ro3_data::int_value).unwrap_or(0) as i32;
                    let count = decompose.get(1).and_then(ro3_data::int_value).unwrap_or(0);
                    if entry <= 0 || count <= 0 {
                        error = ERROR_PET;
                        break;
                    }
                    grants.push((entry, count));
                    broken.push(PetEggRewardItem {
                        item_id: egg.award_id,
                        count,
                    });
                }
            } else if egg.award_type == 2 && data.row("ItemConfig", egg.award_id).is_some() {
                grants.push((egg.award_id as i32, egg.award_count));
                normals.push(PetEggRewardItem {
                    item_id: egg.award_id,
                    count: egg.award_count,
                });
            } else {
                error = ERROR_PET;
                break;
            }
            if let Some(slot_entry) = growth.pets.incubation_slot.get_mut(&slot) {
                slot_entry.incubate_info.remove(&request.round_id);
            }
            growth
                .pets
                .incubation_slot
                .retain(|_, slot| !slot.incubate_info.is_empty());
            growth.pets.incubation_count += 1;
            growth.pets.incubation_exp += data
                .row("PetIncubationResultConfig", egg.award_id)
                .map(|row| int(row, "_iExp"))
                .unwrap_or(0);
            growth.pets.incubation_history.push(DbIncubateHistory {
                round_id: request.round_id,
                item_id: egg.award_id,
                r#type: egg.award_type,
                time: now,
            });
        }
        if error == 0 {
            error = commit_growth(state, &role, growth, Vec::new(), grants)
                .await
                .map_or_else(commit_error, |_| 0);
            if error == 0 {
                state.send_items_sync(session_id).await;
                sync(state, session_id).await;
            }
        }
    }
    if error != 0 {
        pets.clear();
        normals.clear();
        broken.clear();
    }
    state.send_game(
        session_id,
        PET_COLLECT_EGG,
        &PetEggRewardRes {
            result: i64::from(error),
            pet_items: pets,
            normal_items: normals,
            broken_items: broken,
        },
    );
}

async fn pet_accelerate_egg(state: &mut LoopState, session_id: u64, body: &[u8]) {
    let Ok(request) = PetEggAccReq::decode(body) else {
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
    let Some(egg) = role
        .growth
        .pets
        .incubation_slot
        .get(&request.slot_id)
        .and_then(|slot| slot.incubate_info.get(&request.round_id))
        .cloned()
    else {
        return;
    };
    let now = crate::now_secs() as i64;
    let left = remaining(data, &role.growth.pets, &egg, now);
    let mut error = 0;
    let mut costs = Vec::new();
    let mut need = 0;
    if left > 0 {
        need = (left + 299) / 300;
        let have = role
            .items
            .iter()
            .filter(|item| item.grid == 0 && item.entry == 1250724 && !item.is_locked)
            .map(|item| i64::from(item.stack))
            .sum::<i64>();
        let used = need.min(have);
        if used > 0 {
            costs.push((1250724, used));
        }
        let token_need = (need - used) * 100;
        let tokens = role
            .currency
            .iter()
            .find(|(entry, _)| *entry == 3)
            .map(|(_, amount)| *amount)
            .unwrap_or(0);
        if tokens < token_need {
            error = ERROR_SHORT;
        } else if token_need > 0 {
            costs.push((3, token_need));
        }
    }
    if error == 0 {
        let mut growth = role.growth.clone();
        if let Some(egg) = growth
            .pets
            .incubation_slot
            .get_mut(&request.slot_id)
            .and_then(|slot| slot.incubate_info.get_mut(&request.round_id))
        {
            egg.acc_time += need * 300;
            error = commit_growth(state, &role, growth, costs, Vec::new())
                .await
                .map_or_else(commit_error, |_| 0);
            if error == 0 {
                state.send_items_sync(session_id).await;
                sync(state, session_id).await;
            }
        } else {
            error = ERROR_PET;
        }
    }
    state.send_game(
        session_id,
        PET_ACCELERATE_EGG,
        &PetEggAccRes {
            result: i64::from(error),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{checkpoint_fixture, checkpoint_state, test_game_frame, TestRoot};
    use ro3_db::ItemRow;
    use std::collections::{BTreeMap, HashMap};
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
                root.join("data/config/PetBaseConfig.json"),
                serde_json::to_vec(&serde_json::json!({
                    "42": {"_iID": 42, "_kDecompose": [9002, 2], "_iActiveAwardExp": 50}
                }))
                .unwrap(),
            )
            .unwrap();
            std::fs::write(
                root.join("data/config/ItemConfig.json"),
                serde_json::to_vec(&serde_json::json!({
                    "9001": {"_iID": 9001, "_iType": 2, "_iStackLimit": 99},
                    "9002": {"_iID": 9002, "_iType": 2, "_iStackLimit": 99},
                    "1250701": {"_iID": 1250701, "_iType": 2, "_iStackLimit": 99},
                    "1250724": {"_iID": 1250724, "_iType": 2, "_iStackLimit": 99},
                    "1256000": {"_iID": 1256000, "_iType": 1},
                    "1256001": {"_iID": 1256001, "_iType": 1},
                    "1256007": {"_iID": 1256007, "_iType": 1},
                    "9003": {"_iID": 9003, "_iType": 1},
                    "1257000": {"_iID": 1257000, "_iType": 1},
                    "9100": {"_iID": 9100, "_iType": 7, "_iStackLimit": 1},
                    "9101": {"_iID": 9101, "_iType": 7, "_iStackLimit": 1},
                    "9200": {"_iID": 9200, "_iType": 8, "_iSubType": 800, "_iStackLimit": 1}
                }))
                .unwrap(),
            )
            .unwrap();
            std::fs::write(
                root.join("data/config/PetStarConfig.json"),
                serde_json::to_vec(&serde_json::json!({
                    "1": {"_iPetID": 42, "_iStar": 1, "_iStage": 0, "_kPiece": [9001, 1]},
                    "2": {"_iPetID": 42, "_iStar": 1, "_iStage": 1, "_kPiece": [9001, 1]}
                }))
                .unwrap(),
            )
            .unwrap();
            std::fs::write(
                root.join("data/config/PetExpConfig.json"),
                serde_json::to_vec(&serde_json::json!({
                    "1": {"_iQuality": 1, "_iLv": 1, "_iExp": 500}
                }))
                .unwrap(),
            )
            .unwrap();
            std::fs::write(
                root.join("data/config/PetIncubationRoomConfig.json"),
                serde_json::to_vec(&serde_json::json!({
                    "1": {"_iLv": 1, "_iUnlockSlot": [1], "_iIncubateTime": 300}
                }))
                .unwrap(),
            )
            .unwrap();
            std::fs::write(
                root.join("data/config/PetIncubationSlotConfig.json"),
                serde_json::to_vec(&serde_json::json!({
                    "10001": {"_iID": 10001, "_kMaterial": [[9001, 1]], "_kSubBanner": [5001]}
                }))
                .unwrap(),
            )
            .unwrap();
            std::fs::write(
                root.join("data/config/DrawPoolConfig.json"),
                serde_json::to_vec(&serde_json::json!({
                    "5001": {"_iID": 5001, "_kItem": [[1, 42, 1]]}
                }))
                .unwrap(),
            )
            .unwrap();
            std::fs::write(
                root.join("data/config/PetIncubationResultConfig.json"),
                serde_json::to_vec(&serde_json::json!({
                    "42": {"_iID": 42, "_iExp": 20}
                }))
                .unwrap(),
            )
            .unwrap();
            std::fs::write(
                root.join("data/config/PublicParamConfig.json"),
                serde_json::to_vec(&serde_json::json!({
                    "PetFightFieldNum": 2, "PetAssistFieldNum": 1
                }))
                .unwrap(),
            )
            .unwrap();
            let data = Arc::new(ro3_data::WorldData::new(Arc::new(
                ro3_data::GameData::load(root.join("data")),
            )));
            let (mut state, _) = checkpoint_state(roles, data).await;
            let (tx, mut rx) = tokio::sync::mpsc::channel(512);
            state.sessions.get_mut(&1).unwrap().channel = ro3_net::ChannelHandle::test_channel(tx);
            login(&mut state, 1).await;
            while rx.try_recv().is_ok() {}
            let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
            let items: Vec<ItemRow> = [9001, 1250701, 1250724]
                .into_iter()
                .enumerate()
                .map(|(index, entry)| ItemRow {
                    guid: index as i64 + 1,
                    entry,
                    stack: 5,
                    pack: 1,
                    sort: index as i64 + 1,
                    expire_tm: 0,
                    is_locked: false,
                    bind_type: 0,
                    bind_expire: 0,
                    grid: 0,
                    attrs: Default::default(),
                    enchantments: Default::default(),
                })
                .collect();
            state
                .roles
                .save_bag(role_id, items.clone(), vec![(3, 500)])
                .await
                .unwrap();
            state
                .sessions
                .get_mut(&1)
                .unwrap()
                .role
                .as_mut()
                .unwrap()
                .items = items;
            state
                .sessions
                .get_mut(&1)
                .unwrap()
                .role
                .as_mut()
                .unwrap()
                .currency = vec![(3, 500)];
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
                let (actual, payload) = test_game_frame(self.rx.recv().await.unwrap());
                if actual == id {
                    return M::decode(payload.as_slice()).unwrap();
                }
            }
        }
    }

    #[tokio::test]
    async fn pet_progression_lineup_rebirth_and_incubation_round_trip() {
        let mut fixture = Fixture::new().await;
        fixture
            .send(PET_COMBINE, &PetCombineReq { pet_id: 42 }.encode_to_vec())
            .await;
        assert_eq!(
            fixture.response::<PetCombineResp>(PET_COMBINE).await.result,
            0
        );
        assert_eq!(
            fixture
                .role()
                .items
                .iter()
                .find(|item| item.entry == 9001)
                .unwrap()
                .stack,
            4
        );
        fixture
            .send(
                PET_PROGRESS,
                &PetProgressUpReq { pet_id: 42 }.encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<PetProgressUpResp>(PET_PROGRESS)
                .await
                .result,
            0
        );
        fixture
            .send(PET_STAR, &PetStarUpReq { pet_id: 42 }.encode_to_vec())
            .await;
        assert_ne!(fixture.response::<PetStarUpResp>(PET_STAR).await.result, 0);
        fixture
            .send(
                PET_LINEUP,
                &PetStateUpdateReq {
                    pet_id: 42,
                    source: 0,
                    source_slot_index: 0,
                    target: 1,
                    target_slot_index: 1,
                }
                .encode_to_vec(),
            )
            .await;
        let lineup = fixture.response::<PetStateUpdateResp>(PET_LINEUP).await;
        assert_eq!(lineup.result, 0);
        assert_eq!(lineup.set_up_pets[&1], 42);
        fixture
            .send(
                PET_SWITCH_PLAN,
                &PetSwitchPlanReq { target_index: 2 }.encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<PetSwitchPlanResp>(PET_SWITCH_PLAN)
                .await
                .result,
            0
        );
        fixture
            .send(
                PET_RENAME_PLAN,
                &PetChangePlanNameReq {
                    target_index: 2,
                    name: "Companions".into(),
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<PetChangePlanNameResp>(PET_RENAME_PLAN)
                .await
                .result,
            0
        );
        fixture
            .send(
                PET_LEVEL,
                &PetLvUpReq {
                    e_type: EPetLvUpType::One as i32,
                    pet_id: 42,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(fixture.response::<PetLvUpResp>(PET_LEVEL).await.result, 0);
        fixture
            .send(PET_REBIRTH, &PetRebirthReq { pet_id: 42 }.encode_to_vec())
            .await;
        assert_eq!(
            fixture.response::<PetRebirthResp>(PET_REBIRTH).await.result,
            0
        );
        assert_eq!(fixture.role().growth.pets.list_pet[&42].level, 1);
        assert_eq!(
            fixture
                .role()
                .items
                .iter()
                .find(|item| item.entry == 1250701)
                .unwrap()
                .stack,
            5
        );

        fixture
            .send(
                PET_GENERATE_EGG,
                &PetGenEggReq {
                    round_id: 10001,
                    slot_id: 1,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<PetGenEggRes>(PET_GENERATE_EGG)
                .await
                .result,
            0
        );
        assert!(!fixture.role().growth.pets.list_pet.contains_key(&999));
        fixture
            .send(
                PET_ACCELERATE_EGG,
                &PetEggAccReq {
                    round_id: 10001,
                    slot_id: 1,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<PetEggAccRes>(PET_ACCELERATE_EGG)
                .await
                .result,
            0
        );
        assert_eq!(
            fixture
                .role()
                .items
                .iter()
                .find(|item| item.entry == 1250724)
                .unwrap()
                .stack,
            4
        );
        fixture
            .send(
                PET_COLLECT_EGG,
                &PetEggRewardReq {
                    round_id: 10001,
                    slot_ids: vec![1],
                }
                .encode_to_vec(),
            )
            .await;
        let reward = fixture.response::<PetEggRewardRes>(PET_COLLECT_EGG).await;
        assert_eq!(reward.result, 0);
        assert_eq!(reward.broken_items[0].item_id, 42);
        assert_eq!(
            fixture
                .role()
                .items
                .iter()
                .find(|item| item.entry == 9002)
                .unwrap()
                .stack,
            2
        );
        assert!(!fixture.role().growth.pets.incubation_slot.contains_key(&1));
        let role_id = fixture.role().row.id;
        let expected = fixture.role().growth.clone();
        assert_eq!(
            fixture
                .state
                .growth_store
                .load(role_id)
                .await
                .unwrap()
                .unwrap(),
            expected
        );
    }

    #[tokio::test]
    async fn invalid_pet_and_insufficient_books_do_not_mutate_roster() {
        let mut fixture = Fixture::new().await;
        let before = fixture.role().growth.clone();
        fixture
            .send(
                PET_LEVEL,
                &PetLvUpReq {
                    e_type: EPetLvUpType::One as i32,
                    pet_id: 42,
                }
                .encode_to_vec(),
            )
            .await;
        assert_ne!(fixture.response::<PetLvUpResp>(PET_LEVEL).await.result, 0);
        fixture
            .send(PET_COMBINE, &PetCombineReq { pet_id: 999 }.encode_to_vec())
            .await;
        assert_ne!(
            fixture.response::<PetCombineResp>(PET_COMBINE).await.result,
            0
        );
        assert_eq!(fixture.role().growth, before);
        assert_eq!(
            fixture
                .role()
                .items
                .iter()
                .find(|item| item.entry == 9001)
                .unwrap()
                .stack,
            5
        );
    }

    #[tokio::test]
    async fn totem_and_emblem_deployment_upgrade_switching_and_resonance_are_atomic() {
        let mut fixture = Fixture::new().await;
        let role_id = fixture.role().row.id;
        let totem = ItemRow {
            guid: 10,
            entry: 9100,
            stack: 2,
            pack: 4,
            sort: 10,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: BTreeMap::from([(3, 1), (220, 1), (230, 20)]),
            enchantments: Default::default(),
        };
        let emblems = (11..=13)
            .map(|guid| ItemRow {
                guid,
                entry: 9200,
                stack: 1,
                pack: 5,
                sort: guid,
                expire_tm: 0,
                is_locked: false,
                bind_type: 0,
                bind_expire: 0,
                grid: 0,
                attrs: BTreeMap::from([(1001, 1), (1002, 0), (1003, 100), (1021, 7)]),
                enchantments: Default::default(),
            })
            .collect::<Vec<_>>();
        let mut items = fixture.role().items.clone();
        items.push(ItemRow {
            guid: 20,
            entry: 1257000,
            stack: 1,
            pack: 1,
            sort: 20,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        });
        items.push(totem);
        items.extend(emblems);
        items.extend([
            ItemRow {
                guid: 14,
                entry: 9101,
                stack: 1,
                pack: 4,
                sort: 14,
                expire_tm: 0,
                is_locked: false,
                bind_type: 0,
                bind_expire: 0,
                grid: 0,
                attrs: BTreeMap::from([(3, 0)]),
                enchantments: Default::default(),
            },
            ItemRow {
                guid: 15,
                entry: 1256000,
                stack: 10,
                pack: 1,
                sort: 15,
                expire_tm: 0,
                is_locked: false,
                bind_type: 0,
                bind_expire: 0,
                grid: 0,
                attrs: Default::default(),
                enchantments: Default::default(),
            },
            ItemRow {
                guid: 16,
                entry: 1256007,
                stack: 1,
                pack: 1,
                sort: 16,
                expire_tm: 0,
                is_locked: false,
                bind_type: 0,
                bind_expire: 0,
                grid: 0,
                attrs: Default::default(),
                enchantments: Default::default(),
            },
            ItemRow {
                guid: 17,
                entry: 9200,
                stack: 1,
                pack: 5,
                sort: 17,
                expire_tm: 0,
                is_locked: false,
                bind_type: 0,
                bind_expire: 0,
                grid: 0,
                attrs: BTreeMap::from([(1001, 1), (1002, 0), (1003, 100)]),
                enchantments: Default::default(),
            },
            ItemRow {
                guid: 18,
                entry: 1256001,
                stack: 100,
                pack: 1,
                sort: 18,
                expire_tm: 0,
                is_locked: false,
                bind_type: 0,
                bind_expire: 0,
                grid: 0,
                attrs: Default::default(),
                enchantments: Default::default(),
            },
            ItemRow {
                guid: 19,
                entry: 9101,
                stack: 1,
                pack: 4,
                sort: 19,
                expire_tm: 0,
                is_locked: false,
                bind_type: 0,
                bind_expire: 0,
                grid: 0,
                attrs: BTreeMap::from([(3, 0)]),
                enchantments: Default::default(),
            },
        ]);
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
        for (name, value) in [
            (
                "ItemConfig",
                serde_json::json!({
                    "9100": {"_iID": 9100, "_iType": 7, "_iQuality": 1},
                    "9101": {"_iID": 9101, "_iType": 7, "_iQuality": 1},
                    "1256000": {"_iID": 1256000, "_iType": 1, "_kUseEffect": [[205, 9000, 11000]]},
                    "1256001": {"_iID": 1256001, "_iType": 1},
                    "1256007": {"_iID": 1256007, "_iType": 1, "_kUseEffect": [[206, 1001]]},
                    "9200": {"_iID": 9200, "_iType": 8, "_iSubType": 800, "_iQuality": 2},
                    "9003": {"_iID": 9003, "_iType": 1}
                }),
            ),
            (
                "TotemConfig",
                serde_json::json!({"9100": {"_iID": 9100, "_iIfAppraise": 0, "_iJobRank": 1}, "9101": {"_iID": 9101, "_iIfAppraise": 1, "_iJobRank": 1, "_kBasicAttribute": [[1, 10, 10]], "_kBornSkill": [], "_kSkillGroup": [], "_kSkillNumInit": []}}),
            ),
            (
                "TotemSkillConfig",
                serde_json::json!({"1001": {"_iID": 1001, "_iSuperiorSkillID": 0}}),
            ),
            (
                "JobConfig",
                serde_json::json!({"1000": {"_iID": 1000, "_iJobRank": 1}}),
            ),
            (
                "TotemNewGridPerConfig",
                serde_json::json!({"1": {"_iSkillNum": 0, "_iSkillMaxNum": 2, "_iNewGridPer": 10000}}),
            ),
            (
                "TotemLvConfig",
                serde_json::json!({"1": {"_iLv": 1, "_iExp": 10, "_iAttributeEnhance": 5000}}),
            ),
            (
                "EmblemConfig",
                serde_json::json!({"9200": {"_iID": 9200, "_kInitialMark": 1}}),
            ),
            (
                "EmblemLvConfig",
                serde_json::json!({"1": {"_iQuality": 2, "_iLv": 1, "_iExp": 100}, "2": {"_iQuality": 2, "_iLv": 2, "_iExp": 100}}),
            ),
            (
                "EmblemMarkConfig",
                serde_json::json!({"1": {"_iEmblemMarkID": 7, "_iMarkStage": 1, "_iMarkNum": 2, "_kBasicAttribute": [[2, 5]], "_kSpecialAttribute": []}}),
            ),
        ] {
            std::fs::write(
                fixture._cleanup.0.join(format!("data/config/{name}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let public_path = fixture
            ._cleanup
            .0
            .join("data/config/PublicParamConfig.json");
        let mut public: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&public_path).unwrap()).unwrap();
        public["_kValue"] = public.clone();
        public["TotemQualityExp"] = serde_json::json!([[1, 10]]);
        public["TotemCurrencyExp"] = serde_json::json!([[1256001, 1]]);
        public["TotemRefineAttrItem"] = serde_json::json!([1256000, 10]);
        public["TotemRefineNumPerMultiverse"] = serde_json::json!(10);
        public["TotemReAttrItem"] = serde_json::json!([[1256000, 10, 1]]);
        public["TotemSkillInitMax"] = serde_json::json!([[1, 2]]);
        public["TotemHoleUnlockLv"] = serde_json::json!([1, 50, 60]);
        std::fs::write(public_path, serde_json::to_vec(&public).unwrap()).unwrap();
        fixture.state.world_data = Arc::new(ro3_data::WorldData::new(Arc::new(
            ro3_data::GameData::load(fixture._cleanup.0.join("data")),
        )));

        fixture
            .send(
                TOTEM_SETUP,
                &SetUpTotemReq {
                    totem_pos: 1,
                    totem_guid: 10,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture.response::<SetUpTotemResp>(TOTEM_SETUP).await.result,
            0
        );
        assert_eq!(
            fixture
                .role()
                .items
                .iter()
                .find(|item| item.guid == 10)
                .unwrap()
                .attrs[&10002],
            1
        );
        fixture
            .send(
                TOTEM_REFINE,
                &RefineTotemAttrReq {
                    totem_pos: 1,
                    totem_guid: 10,
                    attr_id: 1,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<RefineTotemAttrResp>(TOTEM_REFINE)
                .await
                .result,
            0
        );
        assert_eq!(
            fixture
                .role()
                .items
                .iter()
                .find(|item| item.guid == 10)
                .unwrap()
                .attrs[&270],
            1
        );
        fixture
            .send(
                TOTEM_LEARN,
                &RefineTotemSkillReq {
                    totem_pos: 1,
                    totem_guid: 10,
                    skill_book_guid: 16,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<RefineTotemSkillResp>(TOTEM_LEARN)
                .await
                .result,
            0
        );
        assert!(fixture.role().items.iter().all(|item| item.guid != 16));
        assert_eq!(
            resonance_attributes(
                fixture.state.world_data.data(),
                &fixture.role().items,
                &fixture.role().growth
            )
            .iter()
            .find(|(id, _)| *id == 1)
            .map(|(_, value)| *value),
            Some(20.0)
        );
        for guid in 11..=13 {
            fixture
                .send(
                    EMBLEM_SETUP,
                    &SetUpEmblemReq {
                        emblem_pos: guid as i32 - 10,
                        emblem_guid: guid,
                    }
                    .encode_to_vec(),
                )
                .await;
            assert_eq!(
                fixture
                    .response::<SetUpEmblemResp>(EMBLEM_SETUP)
                    .await
                    .result,
                0
            );
        }
        let resonance = resonance_attributes(
            fixture.state.world_data.data(),
            &fixture.role().items,
            &fixture.role().growth,
        );
        assert!(resonance.contains(&(2, 5.0)));
        fixture
            .send(
                EMBLEM_UPGRADE,
                &UpgradeEmblemReq {
                    emblem_guid: 11,
                    consume_emblem_guids: vec![],
                    consume_items: HashMap::from([(1257000, 1)]),
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<UpgradeEmblemResp>(EMBLEM_UPGRADE)
                .await
                .result,
            0
        );
        assert_eq!(
            fixture
                .role()
                .items
                .iter()
                .find(|item| item.guid == 11)
                .unwrap()
                .attrs[&1001],
            2
        );
        fixture
            .send(
                EMBLEM_UPGRADE,
                &UpgradeEmblemReq {
                    emblem_guid: 12,
                    consume_emblem_guids: vec![17],
                    consume_items: HashMap::new(),
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<UpgradeEmblemResp>(EMBLEM_UPGRADE)
                .await
                .result,
            0
        );
        assert_eq!(
            fixture
                .role()
                .items
                .iter()
                .find(|item| item.guid == 12)
                .unwrap()
                .attrs[&1001],
            2
        );
        assert!(fixture.role().items.iter().all(|item| item.guid != 17));
        fixture
            .send(
                TOTEM_SWITCH_PLAN,
                &TotemSwitchPlanReq { target_index: 1 }.encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<TotemSwitchPlanResp>(TOTEM_SWITCH_PLAN)
                .await
                .result,
            0
        );
        assert_eq!(
            fixture
                .role()
                .items
                .iter()
                .find(|item| item.guid == 10)
                .unwrap()
                .attrs[&10001],
            0
        );
        fixture
            .send(
                TOTEM_SWITCH_PLAN,
                &TotemSwitchPlanReq { target_index: 0 }.encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<TotemSwitchPlanResp>(TOTEM_SWITCH_PLAN)
                .await
                .result,
            0
        );
        fixture
            .send(
                TOTEM_SETUP,
                &SetUpTotemReq {
                    totem_pos: 1,
                    totem_guid: 0,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture.response::<SetUpTotemResp>(TOTEM_SETUP).await.result,
            0
        );
        fixture
            .send(
                TOTEM_UPGRADE,
                &UpgradeTotemSystemReq {
                    totem_guids: vec![10],
                    consume_items: HashMap::from([(1256001, 100)]),
                }
                .encode_to_vec(),
            )
            .await;
        let upgrade = fixture
            .response::<UpgradeTotemSystemResp>(TOTEM_UPGRADE)
            .await;
        assert_eq!(upgrade.result, 0);
        assert_eq!(upgrade.gain_items[&1256001], 100);
        fixture
            .send(
                TOTEM_APPRAISE,
                &TotemAppraiseReq {
                    item_guids: vec![14, 19],
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<TotemAppraiseResp>(TOTEM_APPRAISE)
                .await
                .result,
            0
        );
        assert_eq!(
            fixture
                .role()
                .items
                .iter()
                .find(|item| item.guid == 14)
                .unwrap()
                .attrs[&3],
            1
        );
        fixture
            .send(
                TOTEM_COMBINE,
                &CombineTotemReq {
                    left_totem_guid: 14,
                    right_totem_guid: 19,
                }
                .encode_to_vec(),
            )
            .await;
        let combined = fixture.response::<CombineTotemResp>(TOTEM_COMBINE).await;
        assert_eq!(combined.result, 0);
        assert!(
            fixture
                .role()
                .items
                .iter()
                .all(|item| item.guid != 14 && item.guid != 19),
            "{:?}",
            fixture
                .role()
                .items
                .iter()
                .map(|item| (item.guid, item.entry, item.stack))
                .collect::<Vec<_>>()
        );
        assert!(fixture
            .role()
            .items
            .iter()
            .any(|item| item.guid == combined.new_totem_guid));
        fixture
            .send(
                EMBLEM_SWITCH_PLAN,
                &EmbleSwitchPlanReq { target_index: 1 }.encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<EmbleSwitchPlanResp>(EMBLEM_SWITCH_PLAN)
                .await
                .result,
            0
        );
        assert!(resonance_attributes(
            fixture.state.world_data.data(),
            &fixture.role().items,
            &fixture.role().growth
        )
        .is_empty());
        let expected = fixture.role().growth.clone();
        assert_eq!(
            fixture
                .state
                .growth_store
                .load(role_id)
                .await
                .unwrap()
                .unwrap(),
            expected
        );
    }

    #[tokio::test]
    async fn paragon_allocation_core_install_remove_and_subtree_reset_are_durable() {
        let mut fixture = Fixture::new().await;
        for (name, value) in [
            (
                "ItemConfig",
                serde_json::json!({"9300": {"_iID": 9300, "_iType": 1, "_iSubType": 2}, "9301": {"_iID": 9301, "_iType": 1, "_iSubType": 920, "_iQuality": 1}}),
            ),
            (
                "PatronLevelConfig",
                serde_json::json!({"1": {"_iPatronLv": 1, "_iStatusPoint": 3, "_iPatronExp": 100}}),
            ),
            (
                "PatronTalentGroupConfig",
                serde_json::json!({"1": {"_iID": 1, "_kTalentPoints": [1, 2]}}),
            ),
            (
                "PatronTalentConfig",
                serde_json::json!({
                    "1": {"_iID": 1, "_iType": 1, "_iMaxLevel": 1, "_iPostTalentID": [2], "_iSeasonPower": [7], "_kTalentAttrIds": [1]},
                    "2": {"_iID": 2, "_iType": 2, "_iMaxLevel": 1, "_iPostTalentID": [], "_iSeasonPower": [11]}
                }),
            ),
            (
                "PatronRuneConfig",
                serde_json::json!({"9300": {"_iID": 9300, "_iSeasonPower": 5, "_kAttrs": [[1, 2]]}, "9301": {"_iID": 9301, "_iSeasonPower": 3}}),
            ),
            (
                "PatronTalentAttrConfig",
                serde_json::json!({"1": {"_iID": 1, "_kAttrs": [[1, 3]]}}),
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
        let mut items = fixture.role().items.clone();
        items.push(ItemRow {
            guid: 30,
            entry: 9300,
            stack: 1,
            pack: 1,
            sort: 30,
            expire_tm: 0,
            is_locked: false,
            bind_type: 1,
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
                PARAGON_ALLOCATE,
                &ParagonLevelAllocatePointReq { slot: 1, points: 1 }.encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<ParagonLevelAllocatePointResp>(PARAGON_ALLOCATE)
                .await
                .result,
            0
        );
        fixture
            .send(
                PARAGON_ALLOCATE,
                &ParagonLevelAllocatePointReq { slot: 2, points: 1 }.encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<ParagonLevelAllocatePointResp>(PARAGON_ALLOCATE)
                .await
                .result,
            0
        );
        fixture
            .send(
                PARAGON_INSTALL,
                &ParagonLevelRuneInstallReq {
                    slot: 2,
                    rune_guid: 30,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<ParagonLevelRuneInstallResp>(PARAGON_INSTALL)
                .await
                .result,
            0
        );
        assert!(fixture.role().items.iter().all(|item| item.guid != 30));
        fixture
            .send(
                PARAGON_REMOVE,
                &ParagonLevelRuneRemoveReq { slot_id: 2 }.encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<ParagonLevelRuneRemoveResp>(PARAGON_REMOVE)
                .await
                .result,
            0
        );
        assert_eq!(
            fixture
                .role()
                .items
                .iter()
                .find(|item| item.entry == 9300)
                .unwrap()
                .bind_type,
            1
        );
        fixture
            .send(
                PARAGON_INSTALL,
                &ParagonLevelRuneInstallReq {
                    slot: 2,
                    rune_guid: fixture
                        .role()
                        .items
                        .iter()
                        .find(|item| item.entry == 9300)
                        .unwrap()
                        .guid,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<ParagonLevelRuneInstallResp>(PARAGON_INSTALL)
                .await
                .result,
            0
        );
        fixture
            .send(
                PARAGON_RESET_SINGLE,
                &ParagonLevelResetSingleReq { slot_id: 1 }.encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .response::<ParagonLevelResetSingleResp>(PARAGON_RESET_SINGLE)
                .await
                .result,
            0
        );
        assert_eq!(fixture.role().growth.paragon.runegroup[&1].points, 0);
        assert_eq!(fixture.role().growth.paragon.runegroup[&2].points, 0);
        assert_eq!(
            fixture
                .role()
                .items
                .iter()
                .filter(|item| item.entry == 9300)
                .count(),
            1
        );
        assert_eq!(fixture.role().growth.paragon.left_points, 0);
        assert!(
            paragon_attributes(fixture.state.world_data.data(), &fixture.role().growth).is_empty()
        );
        let mut levelled = fixture.role().growth.clone();
        apply_paragon_exp(
            fixture.state.world_data.data(),
            &mut levelled,
            100,
            fixture.state.config.server_open_time_secs,
        );
        assert_eq!(levelled.paragon_level, 2);
        assert_eq!(levelled.paragon_exp, 0);
        assert_eq!(
            paragon_kill_drop_roll(fixture.state.world_data.data(), 1, 0, 0),
            None
        );
        assert_eq!(
            paragon_kill_drop_roll(fixture.state.world_data.data(), 0, 0, 0),
            Some(9301)
        );
        let expected = fixture.role().growth.clone();
        assert_eq!(
            fixture
                .state
                .growth_store
                .load(role_id)
                .await
                .unwrap()
                .unwrap(),
            expected
        );
    }
}
