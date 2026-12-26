//! Life profession titles, selected skill offers and operation modifiers.
//!
//! Mirrors upstream `LifeJobService.Titles.cs` and `LifeJobService.Skills.cs`.
//! Title state lives in the existing opaque `DBLifeJobInfo`; every mutation is
//! committed with inventory and the vigor cap through `save_life_job_action`.

use std::collections::{HashMap, HashSet};

use prost::Message;
use rand::Rng;
use ro3_data::{int, int_value, GameData};
use ro3_proto::romsg::{
    ChooseTitlePointExReq, ChooseTitlePointExResp, ChooseTitlePointReq, ChooseTitlePointResp,
    DbLifeJobInfo, LifeJobTitleSkillInfo, RefreshTitlePointExReq, RefreshTitlePointExResp,
    RefreshTitlePointReq, RefreshTitlePointResp, UpGradeJobTileReq, UpGradeJobTileResp,
};

use crate::awards::{self, Grant};
use crate::life_forge::{active_level, current, life_condition};
use crate::life_jobs::{ERROR_LIFE_CONFIG, VIGOR_ID};
use crate::{pay_exchange_costs, RoleInWorld};

pub const CHOOSE_TITLE: u32 = 33502;
pub const REFRESH_TITLE: u32 = 33503;
pub const UPGRADE_TITLE: u32 = 33505;
pub const CHOOSE_TITLE_EX: u32 = 33511;
pub const REFRESH_TITLE_EX: u32 = 33512;

pub const ERROR_LIFE_INACTIVE: i32 = 6601;
pub const ERROR_LIFE_SKILL_MISSING: i32 = 6605;
pub const ERROR_LIFE_TITLE_REQUIREMENTS: i32 = 6608;
pub const ERROR_LIFE_TITLE_MISSING: i32 = 6609;

#[derive(Debug, Clone)]
pub(crate) struct SelectedSkill {
    pub job: i64,
    pub slot: i32,
    pub extra: bool,
    pub kind: i64,
    pub value: i64,
    pub extras: Vec<i64>,
    pub config: serde_json::Value,
}

fn numbers(row: &serde_json::Value, field: &str) -> Vec<i64> {
    ro3_data::numbers(row, field)
        .into_iter()
        .filter(|value| value.is_finite())
        .map(|value| value.round().clamp(i64::MIN as f64, i64::MAX as f64) as i64)
        .collect()
}

fn extra(skill: &SelectedSkill, at: usize) -> i64 {
    skill.extras.get(at).copied().unwrap_or(0)
}

fn chance(per_hundred_thousand: i64) -> bool {
    rand::thread_rng().gen_range(0..100_000) < per_hundred_thousand.clamp(0, 100_000)
}

fn can_activate(data: &GameData, id: i64) -> bool {
    data.row("LifeSkillConfig", id)
        .is_some_and(|row| current(data, row) && int(row, "_iFuctionType") != 35)
}

fn slot_row(data: &GameData, job: i64, sort: i32) -> Option<&serde_json::Value> {
    data.table("LifeSkillSlots")
        .values()
        .find(|row| int(row, "_iJobId") == job && int(row, "_iSort") == i64::from(sort))
}

/// Selected effects are accepted only when the authored slot offered the rank
/// and the effective rank is not below that offer.
pub(crate) fn selected_skills(data: &GameData, life: &DbLifeJobInfo) -> Vec<SelectedSkill> {
    let mut result = Vec::new();
    for job in life
        .active_lifejob
        .values()
        .copied()
        .collect::<HashSet<_>>()
    {
        let Some(info) = life.life_job_info_map.get(&job) else {
            continue;
        };
        let Some(title) = info.title_info.as_ref() else {
            continue;
        };
        for (extra_slot, slots) in [
            (false, &title.job_title_detail),
            (true, &title.skill_extra_skill),
        ] {
            for (&sort, chosen) in slots {
                let id = i64::from(chosen.selected_skill);
                let offered_id = i64::from(if chosen.original_skill > 0 {
                    chosen.original_skill
                } else {
                    chosen.selected_skill
                });
                if id <= 0 {
                    continue;
                }
                let Some(skill) = data.row("LifeSkillConfig", id) else {
                    continue;
                };
                let Some(offered) = data.row("LifeSkillConfig", offered_id) else {
                    continue;
                };
                if !current(data, skill)
                    || int(offered, "_iGroup") != int(skill, "_iGroup")
                    || int(skill, "_iLevel") < int(offered, "_iLevel")
                {
                    continue;
                }
                let Some(slot) = slot_row(data, job, sort) else {
                    continue;
                };
                if !ro3_data::pairs(slot, "_kSkillpool")
                    .iter()
                    .any(|(skill, weight)| *skill == offered_id && *weight > 0.0)
                {
                    continue;
                }
                result.push(SelectedSkill {
                    job,
                    slot: sort,
                    extra: extra_slot,
                    kind: int(skill, "_iFuctionType"),
                    value: numbers(skill, "_kFuctionDatas")
                        .first()
                        .copied()
                        .unwrap_or(0),
                    extras: numbers(skill, "_kFuctionExtraData"),
                    config: skill.clone(),
                });
            }
        }
    }
    result
}

fn both_active_of_type(data: &GameData, life: &DbLifeJobInfo, kind: i64) -> bool {
    life.active_lifejob.len() == 2
        && life.active_lifejob.values().all(|job| {
            data.row("LifeJobConfig", *job)
                .is_some_and(|row| int(row, "_iType") == kind)
        })
}

fn has_category(row: &serde_json::Value, forge: bool, category: i64) -> bool {
    category > 0
        && numbers(
            row,
            if forge {
                "_iTypeConfig"
            } else {
                "_iTypeConfigIDs"
            },
        )
        .contains(&category)
}

pub(crate) fn vigor_cost(
    data: &GameData,
    life: &DbLifeJobInfo,
    row: &serde_json::Value,
    forge: bool,
) -> i64 {
    let mut cost = int(row, "_iVitalitycost");
    for skill in selected_skills(data, life) {
        cost -= match skill.kind {
            6 if !forge => skill.value,
            7 if !forge && both_active_of_type(data, life, 1) => skill.value,
            8 if !forge
                && int(row, "_iQuality") >= extra(&skill, 0)
                && has_category(row, false, extra(&skill, 1)) =>
            {
                skill.value
            }
            22 if forge => skill.value,
            23 if forge && both_active_of_type(data, life, 2) => skill.value,
            24 if forge && int(row, "_iQuality") >= extra(&skill, 0) => skill.value,
            _ => 0,
        };
    }
    cost.max(0)
}

pub(crate) fn operation_duration(
    data: &GameData,
    life: &DbLifeJobInfo,
    row: &serde_json::Value,
    forge: bool,
) -> i32 {
    let duration = if forge {
        int(row, "_iTime")
    } else {
        numbers(row, "_iPlayParam").get(1).copied().unwrap_or(0)
    };
    let speed = selected_skills(data, life)
        .into_iter()
        .filter(|skill| skill.kind == if forge { 2 } else { 1 })
        .map(|skill| skill.value)
        .sum::<i64>();
    duration
        .saturating_mul((100_000 - speed).max(0))
        .checked_div(100_000)
        .unwrap_or(1)
        .clamp(1, i32::MAX as i64) as i32
}

pub(crate) fn operation_exp(
    data: &GameData,
    life: &DbLifeJobInfo,
    row: &serde_json::Value,
    forge: bool,
) -> i64 {
    let exp = int(row, if forge { "_iEXPgained" } else { "_iNeedExp" });
    let bonus = selected_skills(data, life)
        .into_iter()
        .filter(|skill| skill.kind == if forge { 31 } else { 19 })
        .map(|skill| skill.value)
        .sum::<i64>();
    exp.saturating_add(exp.saturating_mul(bonus) / 100_000)
}

fn roll_skill_chance(skills: &[SelectedSkill], skill: &SelectedSkill) -> bool {
    let mut value = skill.value;
    if numbers(&skill.config, "_kSkillTags").contains(&2) {
        value += skills
            .iter()
            .filter(|other| other.kind == 42)
            .map(|other| other.value)
            .sum::<i64>();
    }
    chance(value)
}

pub(crate) fn roll_free_vigor(data: &GameData, life: &DbLifeJobInfo, forge: bool) -> bool {
    let skills = selected_skills(data, life);
    skills
        .iter()
        .any(|skill| skill.kind == if forge { 34 } else { 14 } && roll_skill_chance(&skills, skill))
}

pub(crate) fn drop_chance(data: &GameData, life: &DbLifeJobInfo, drop: &serde_json::Value) -> i64 {
    let mut value = int(drop, "_iDropRate");
    if int(drop, "_iIsMain") == 0 {
        for skill in selected_skills(data, life)
            .into_iter()
            .filter(|skill| skill.kind == 15)
        {
            if skill.extras.contains(&int(drop, "_iQuality")) {
                value += skill.value / 10;
            }
        }
    }
    value.clamp(0, 10_000)
}

/// Upstream `PotionAmount`: selected type-45 skills increase a vigor item's
/// authored base recovery by their combined per-hundred-thousand bonus.
pub(crate) fn potion_amount(data: &GameData, life: &DbLifeJobInfo, base: i64) -> Result<i64, i32> {
    let bonus = selected_skills(data, life)
        .into_iter()
        .filter(|skill| skill.kind == 45)
        .try_fold(0_i64, |total, skill| total.checked_add(skill.value))
        .ok_or(ERROR_LIFE_CONFIG)?;
    let amount = i128::from(base) + i128::from(base) * i128::from(bonus) / 100_000;
    i64::try_from(amount).map_err(|_| ERROR_LIFE_CONFIG)
}

pub(crate) fn vigor_limit(data: &GameData, life: &DbLifeJobInfo) -> i64 {
    let ordinary = data
        .row("RestrictConfig", i64::from(VIGOR_ID))
        .map(|row| int(row, "_iMaxRestrictNum"))
        .unwrap_or(0);
    let mut limit = ordinary;
    for skill in selected_skills(data, life) {
        match skill.kind {
            36 => limit = limit.saturating_add(skill.value),
            38..=41 => {
                let required = match skill.kind {
                    38 => 5,
                    39 => 6,
                    40 => 4,
                    _ => 3,
                };
                let professions = life
                    .active_lifejob
                    .values()
                    .copied()
                    .collect::<HashSet<_>>()
                    .iter()
                    .filter(|job| {
                        life.life_job_info_map
                            .get(job)
                            .and_then(|info| info.title_info.as_ref())
                            .is_some_and(|title| i64::from(title.job_level) >= required)
                    })
                    .count();
                limit = limit.saturating_add(skill.value.saturating_mul(professions as i64));
            }
            _ => {}
        }
    }
    limit
}

pub(crate) fn recover_zero_vigor(
    data: &GameData,
    life: &DbLifeJobInfo,
    state: &mut crate::life_jobs::LifeState,
    currency_remaining: i64,
) -> Result<(), i32> {
    let Some(vigor) = state.restrict.restrict_count.get_mut(&VIGOR_ID) else {
        return Err(ERROR_LIFE_CONFIG);
    };
    if vigor.count > 0 || currency_remaining > 0 {
        return Ok(());
    }
    for skill in selected_skills(data, life)
        .into_iter()
        .filter(|skill| skill.kind == 44)
    {
        if chance(skill.value) {
            vigor.count = (vigor_limit(data, life) / 10).max(1);
            return Ok(());
        }
    }
    Ok(())
}

fn description_argument(skill: &SelectedSkill, index: usize) -> i64 {
    skill
        .config
        .get("_iDescription")
        .and_then(serde_json::Value::as_array)
        .and_then(|values| values.get(index))
        .and_then(int_value)
        .unwrap_or(0)
}

fn counter_reached(life: &mut DbLifeJobInfo, skill: &SelectedSkill) -> Result<bool, i32> {
    let every = extra(skill, 0);
    if every <= 0 {
        return Ok(false);
    }
    let info = life
        .life_job_info_map
        .get_mut(&skill.job)
        .ok_or(ERROR_LIFE_CONFIG)?;
    let title = info.title_info.as_mut().ok_or(ERROR_LIFE_CONFIG)?;
    let slots = if skill.extra {
        &mut title.skill_extra_skill
    } else {
        &mut title.job_title_detail
    };
    let chosen = slots.get_mut(&skill.slot).ok_or(ERROR_LIFE_CONFIG)?;
    let counter = chosen.extra_info.get_or_insert_with(Default::default);
    counter.param1 = counter.param1.checked_add(1).ok_or(ERROR_LIFE_CONFIG)?;
    if counter.param1 < every {
        return Ok(false);
    }
    counter.param1 = 0;
    Ok(true)
}

fn main_entries(data: &GameData, row: &serde_json::Value) -> HashSet<i32> {
    let mut result = HashSet::new();
    for id in numbers(row, "_iDropId") {
        let Some(drop) = data.row("LifeDropConfig", id) else {
            continue;
        };
        if int(drop, "_iIsMain") == 1 {
            for entry in numbers(drop, "_iItemId") {
                if let Ok(entry) = i32::try_from(entry) {
                    result.insert(entry);
                }
            }
        }
    }
    result
}

fn add_copies(target: &mut Vec<Grant>, source: &[Grant], copies: i64) -> Result<(), i32> {
    if copies <= 0 {
        return Ok(());
    }
    for grant in source {
        target.push(Grant {
            count: grant.count.checked_mul(copies).ok_or(ERROR_LIFE_CONFIG)?,
            ..grant.clone()
        });
    }
    Ok(())
}

fn add_main_units(target: &mut Vec<Grant>, main: &[Grant], units: i64) -> Result<(), i32> {
    if units <= 0 {
        return Ok(());
    }
    let Some(grant) = main.first() else {
        return Ok(());
    };
    target.push(Grant {
        count: units,
        ..grant.clone()
    });
    Ok(())
}

pub(crate) fn resolve_life_awards(
    data: &GameData,
    role: &RoleInWorld,
    group: i64,
    open_day: i32,
) -> Result<Vec<Grant>, i32> {
    let plan = awards::resolve(
        data,
        group,
        role.row.level,
        role.row.career,
        open_day,
        &mut rand::thread_rng(),
    )
    .map_err(|_| ERROR_LIFE_CONFIG)?;
    for grant in &plan.grants {
        if grant.bind != 0
            || matches!(grant.entry, 100 | 101)
            || data.row("ItemConfig", i64::from(grant.entry)).is_none()
        {
            return Err(ERROR_LIFE_CONFIG);
        }
    }
    Ok(plan.grants)
}

/// Apply output/material effects once per operation. `next_life` receives only
/// staged counters; the caller commits it with the resulting inventory.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_skill_rewards(
    data: &GameData,
    role: &RoleInWorld,
    life: &DbLifeJobInfo,
    next_life: &mut DbLifeJobInfo,
    row: &serde_json::Value,
    forge: bool,
    grants: &mut Vec<Grant>,
    costs: &mut Vec<(i32, i64)>,
    main_grants: &[Grant],
    extra_main: i32,
    open_day: i32,
    usable_energy: i64,
) -> Result<(), i32> {
    let skills = selected_skills(data, life);
    if skills.iter().any(|skill| skill.kind == 35) {
        return Err(ERROR_LIFE_CONFIG);
    }
    if forge {
        let base = grants.to_vec();
        let mut output_events = 0_i64;
        for skill in &skills {
            let category = if matches!(skill.kind, 25 | 26 | 28) {
                extra(skill, 1)
            } else {
                extra(skill, 0)
            };
            let matches = has_category(row, true, category);
            match skill.kind {
                25 if matches
                    && int(row, "_iQuality") >= extra(skill, 0)
                    && roll_skill_chance(&skills, skill) =>
                {
                    add_copies(grants, &base, 1)?;
                }
                26 if matches && counter_reached(next_life, skill)? => {
                    add_main_units(grants, &base, 1)?;
                    output_events += 1;
                }
                27 if matches && roll_skill_chance(&skills, skill) => {
                    add_main_units(grants, &base, 1)?;
                }
                28 if matches
                    && int(row, "_iQuality") >= extra(skill, 0)
                    && roll_skill_chance(&skills, skill) =>
                {
                    add_main_units(grants, &base, 1)?;
                }
                29 if !costs.is_empty() && chance(skill.value) => {
                    let at = rand::thread_rng().gen_range(0..costs.len());
                    costs.remove(at);
                }
                33 if roll_skill_chance(&skills, skill) => costs.clear(),
                _ => {}
            }
        }
        for skill in skills.iter().filter(|skill| skill.kind == 37) {
            add_main_units(grants, &base, skill.value.saturating_mul(output_events))?;
        }
    } else {
        let allowed = main_entries(data, row);
        let mut main = main_grants
            .iter()
            .filter(|grant| allowed.contains(&grant.entry))
            .cloned()
            .collect::<Vec<_>>();
        for skill in skills.iter().filter(|skill| skill.kind == 16) {
            let upper = extra(skill, 0);
            if upper < 1 {
                continue;
            }
            for item in &mut main {
                let Some(index) = grants.iter().position(|grant| grant == item) else {
                    continue;
                };
                item.count = rand::thread_rng().gen_range(1..=upper);
                grants[index] = item.clone();
            }
        }
        let mut copies = i64::from(extra_main.max(0));
        let mut output_events = 0_i64;
        for skill in &skills {
            match skill.kind {
                9 if next_life
                    .life_job_info_map
                    .get(&skill.job)
                    .and_then(|info| info.title_info.as_ref())
                    .is_some_and(|title| title.job_level >= 5) =>
                {
                    copies = copies.saturating_add(skill.value);
                    output_events += 1;
                }
                10 if int(row, "_iQuality") >= extra(skill, 0)
                    && has_category(row, false, extra(skill, 1)) =>
                {
                    copies = copies.saturating_add(skill.value);
                    output_events += 1;
                }
                11 if usable_energy.saturating_mul(100)
                    < description_argument(skill, 1).saturating_mul(vigor_limit(data, life)) =>
                {
                    copies = copies.saturating_add(skill.value);
                    output_events += 1;
                }
                12 if counter_reached(next_life, skill)? => {
                    copies += 1;
                    output_events += 1;
                }
                13 => {
                    copies = copies.saturating_add(skill.value);
                    output_events += 1;
                }
                _ => {}
            }
        }
        for skill in skills.iter().filter(|skill| skill.kind == 37) {
            copies = copies.saturating_add(skill.value.saturating_mul(output_events));
        }
        add_main_units(grants, &main, copies)?;
        for skill in skills
            .iter()
            .filter(|skill| skill.kind == 21 && roll_skill_chance(&skills, skill))
        {
            grants.extend(resolve_life_awards(data, role, extra(skill, 0), open_day)?);
        }
        if skills
            .iter()
            .any(|skill| skill.kind == 17 && chance(skill.value))
        {
            let snapshot = grants.clone();
            add_copies(grants, &snapshot, 1)?;
        }
    }
    for skill in skills
        .iter()
        .filter(|skill| skill.kind == if forge { 32 } else { 20 })
    {
        let mut extra = resolve_life_awards(data, role, extra(skill, 0), open_day)?;
        for grant in &mut extra {
            grant.count = grant
                .count
                .checked_mul(skill.value.saturating_mul(100))
                .ok_or(ERROR_LIFE_CONFIG)?;
        }
        grants.extend(extra);
    }
    for grant in grants {
        if grant.bind != 0
            || matches!(grant.entry, 100 | 101)
            || data.row("ItemConfig", i64::from(grant.entry)).is_none()
        {
            return Err(ERROR_LIFE_CONFIG);
        }
    }
    Ok(())
}

fn offer(data: &GameData, slot: &serde_json::Value, original: i32) -> LifeJobTitleSkillInfo {
    let mut pool = ro3_data::pairs(slot, "_kSkillpool")
        .into_iter()
        .filter(|(id, weight)| *id > 0 && *weight > 0.0 && can_activate(data, *id))
        .filter_map(|(id, weight)| {
            data.row("LifeSkillConfig", id)
                .map(|row| (id, (weight * int(row, "_iProbability") as f64) as i64))
        })
        .filter(|(_, weight)| *weight > 0)
        .collect::<Vec<_>>();
    let mut result = LifeJobTitleSkillInfo {
        original_skill: original,
        selected_skill: original,
        ..Default::default()
    };
    for _ in 0..3 {
        if pool.is_empty() {
            break;
        }
        let total = pool.iter().map(|(_, weight)| *weight).sum::<i64>();
        if total <= 0 {
            break;
        }
        let mut roll = rand::thread_rng().gen_range(0..total);
        let mut at = 0;
        while at + 1 < pool.len() {
            roll -= pool[at].1;
            if roll < 0 {
                break;
            }
            at += 1;
        }
        let (id, _) = pool.remove(at);
        if let Ok(id) = i32::try_from(id) {
            result.optional_skills.insert(id, id);
        }
    }
    result
}

/// Rebuild effective ranks and extra-slot entitlement after every life commit.
pub(crate) fn normalize_titles(data: &GameData, life: &mut DbLifeJobInfo) {
    let active = life
        .active_lifejob
        .values()
        .copied()
        .collect::<HashSet<_>>()
        .into_iter()
        .filter(|job| life.life_job_info_map.contains_key(job))
        .collect::<Vec<_>>();
    for info in life.life_job_info_map.values_mut() {
        let Some(title) = info.title_info.as_mut() else {
            continue;
        };
        for chosen in title
            .job_title_detail
            .values_mut()
            .chain(title.skill_extra_skill.values_mut())
        {
            if chosen.original_skill == 0 {
                chosen.original_skill = chosen.selected_skill;
            }
            chosen.selected_skill = chosen.original_skill;
        }
    }
    let mut eligible = active
        .iter()
        .map(|job| (*job, HashSet::<i32>::new()))
        .collect::<HashMap<_, _>>();
    for _ in 0..6 {
        let mut slots = Vec::new();
        for job in &active {
            let Some(title) = life
                .life_job_info_map
                .get(job)
                .and_then(|info| info.title_info.as_ref())
            else {
                continue;
            };
            for (sort, chosen) in &title.job_title_detail {
                slots.push((*job, *sort, false, chosen.clone()));
            }
            for (sort, chosen) in &title.skill_extra_skill {
                if eligible
                    .get(job)
                    .is_some_and(|allowed| allowed.contains(sort))
                {
                    slots.push((*job, *sort, true, chosen.clone()));
                }
            }
        }
        let ascension = slots
            .iter()
            .filter_map(|(_, _, _, chosen)| {
                data.row("LifeSkillConfig", i64::from(chosen.original_skill))
            })
            .filter(|row| int(row, "_iFuctionType") == 43)
            .map(|row| numbers(row, "_kFuctionDatas").first().copied().unwrap_or(0))
            .sum::<i64>();
        let mut effective = Vec::new();
        for (job, sort, extra_slot, chosen) in &slots {
            let Some(original) = data.row("LifeSkillConfig", i64::from(chosen.original_skill))
            else {
                effective.push((*job, *sort, *extra_slot, chosen.selected_skill));
                continue;
            };
            let own = if int(original, "_iFuctionType") == 43 {
                numbers(original, "_kFuctionDatas")
                    .first()
                    .copied()
                    .unwrap_or(0)
            } else {
                0
            };
            let rank = int(original, "_iLevel")
                .saturating_add(ascension)
                .saturating_sub(own);
            let id = data
                .table("LifeSkillConfig")
                .values()
                .filter(|row| {
                    current(data, row)
                        && int(row, "_iGroup") == int(original, "_iGroup")
                        && int(row, "_iLevel") <= rank
                })
                .max_by_key(|row| int(row, "_iLevel"))
                .and_then(|row| i32::try_from(int(row, "_iID")).ok())
                .unwrap_or(chosen.original_skill);
            effective.push((*job, *sort, *extra_slot, id));
        }
        for (job, sort, extra_slot, id) in &effective {
            let Some(title) = life
                .life_job_info_map
                .get_mut(job)
                .and_then(|info| info.title_info.as_mut())
            else {
                continue;
            };
            let slots = if *extra_slot {
                &mut title.skill_extra_skill
            } else {
                &mut title.job_title_detail
            };
            if let Some(chosen) = slots.get_mut(sort) {
                chosen.selected_skill = *id;
            }
        }
        let mut changed = false;
        for (job, _, _, id) in &effective {
            let Some(effect) = data.row("LifeSkillConfig", i64::from(*id)) else {
                continue;
            };
            if int(effect, "_iFuctionType") != 46 {
                continue;
            }
            for sort in numbers(effect, "_kFuctionExtraData") {
                let Ok(sort) = i32::try_from(sort) else {
                    continue;
                };
                let Some(allowed) = eligible.get_mut(job) else {
                    continue;
                };
                let Some(slot) = slot_row(data, *job, sort) else {
                    continue;
                };
                if !allowed.insert(sort) {
                    continue;
                }
                changed = true;
                if let Some(title) = life
                    .life_job_info_map
                    .get_mut(job)
                    .and_then(|info| info.title_info.as_mut())
                {
                    title
                        .skill_extra_skill
                        .entry(sort)
                        .or_insert_with(|| offer(data, slot, 0));
                }
            }
        }
        if !changed {
            break;
        }
    }
    for job in active {
        if let Some(title) = life
            .life_job_info_map
            .get_mut(&job)
            .and_then(|info| info.title_info.as_mut())
        {
            if let Some(allowed) = eligible.get(&job) {
                title
                    .skill_extra_skill
                    .retain(|sort, _| allowed.contains(sort));
            }
        }
    }
}

impl crate::LoopState {
    async fn commit_title_action(
        &mut self,
        session_id: u64,
        next_job: DbLifeJobInfo,
        next_items: Vec<ro3_db::ItemRow>,
        next_currency: Vec<(i32, i64)>,
    ) -> Result<(), String> {
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
            .ok_or("missing role")?;
        let data = self.world_data.data();
        let mut next_life = self
            .life_jobs
            .get(&role_id)
            .ok_or("missing life state")?
            .state
            .clone();
        next_life.reconcile_day(
            data,
            crate::now_secs() as i64,
            self.config.utc_offset_seconds,
        );
        if let Some(vigor) = next_life.restrict.restrict_count.get_mut(&VIGOR_ID) {
            vigor.limit_count = vigor_limit(data, &next_job);
        }
        let bytes = next_job.encode_to_vec();
        let life_bytes = crate::life_forge::next_life_bytes(&next_life);
        let life_update = self
            .life_jobs
            .get(&role_id)
            .map(|runtime| ro3_db::LifeStateUpdate {
                expected: runtime.persisted.clone(),
                restrict: life_bytes.0.clone(),
                runtime: life_bytes.1.clone(),
            });
        let expected_forge = self
            .life_forge
            .get(&role_id)
            .ok_or("missing life forge state")?
            .persisted
            .clone();
        self.roles
            .save_life_job_action(
                role_id,
                next_items.clone(),
                next_currency.clone(),
                None,
                life_update,
                ro3_db::LifeJobUpdate {
                    expected: expected_forge,
                    next: bytes.clone(),
                },
            )
            .await
            .map_err(|error| format!("life title save failed: {error}"))?;
        let runtime = self
            .life_forge
            .get_mut(&role_id)
            .ok_or("missing life forge state")?;
        runtime.job = next_job;
        runtime.persisted = Some(bytes);
        let life = self
            .life_jobs
            .get_mut(&role_id)
            .ok_or("missing life state")?;
        life.state = next_life;
        life.persisted = Some(life_bytes);
        if let Some(live) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            live.items = next_items;
            live.currency = next_currency;
        }
        self.send_life_job_sync(session_id);
        self.send_life_sync(session_id);
        self.send_items_sync(session_id).await;
        self.send_life_health(session_id, None, 0);
        Ok(())
    }

    pub(crate) async fn handle_life_title_message(
        &mut self,
        session_id: u64,
        msg_id: u32,
        body: &[u8],
    ) -> Result<(), String> {
        match msg_id {
            UPGRADE_TITLE => {
                let req = UpGradeJobTileReq::decode(body).map_err(|_| "bad UpGradeJobTileReq")?;
                self.upgrade_title(session_id, req).await
            }
            CHOOSE_TITLE => {
                let req =
                    ChooseTitlePointReq::decode(body).map_err(|_| "bad ChooseTitlePointReq")?;
                self.choose_title(
                    session_id,
                    req.level,
                    req.title_point,
                    i64::from(req.lifejob_id),
                    false,
                )
                .await
            }
            CHOOSE_TITLE_EX => {
                let req =
                    ChooseTitlePointExReq::decode(body).map_err(|_| "bad ChooseTitlePointExReq")?;
                self.choose_title(
                    session_id,
                    req.level,
                    req.title_point,
                    i64::from(req.lifejob_id),
                    true,
                )
                .await
            }
            REFRESH_TITLE => {
                let req =
                    RefreshTitlePointReq::decode(body).map_err(|_| "bad RefreshTitlePointReq")?;
                self.refresh_title(session_id, req.level, req.lifejob_id, false)
                    .await
            }
            REFRESH_TITLE_EX => {
                let req = RefreshTitlePointExReq::decode(body)
                    .map_err(|_| "bad RefreshTitlePointExReq")?;
                self.refresh_title(session_id, req.level, req.lifejob_id, true)
                    .await
            }
            _ => Err("unknown life-title message".into()),
        }
    }

    async fn upgrade_title(
        &mut self,
        session_id: u64,
        req: UpGradeJobTileReq,
    ) -> Result<(), String> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.clone())
        else {
            return Ok(());
        };
        let data = self.world_data.data();
        let Some(mut next) = self
            .life_forge
            .get(&role.row.id)
            .map(|runtime| runtime.job.clone())
        else {
            tracing::warn!(role_id = role.row.id, "missing life forge state");
            return Ok(());
        };
        let job_id = i64::from(req.job_id);
        let mut result = if active_level(&next, job_id) < 0 {
            ERROR_LIFE_INACTIVE
        } else {
            0
        };
        let mut items = role.items.clone();
        let mut currency = role.currency.clone();
        if result == 0 {
            let title = next
                .life_job_info_map
                .get(&job_id)
                .and_then(|info| info.title_info.as_ref());
            let next_level = title.map_or(1, |title| title.job_level.saturating_add(1));
            let row = data.table("LifeJobTitleConfig").values().find(|row| {
                int(row, "_iJobId") == job_id && int(row, "_iLevel") == i64::from(next_level)
            });
            match row {
                None => result = ERROR_LIFE_TITLE_MISSING,
                Some(row)
                    if !life_condition(
                        data,
                        &role,
                        &next,
                        int(row, "_iCondition"),
                        self.config.server_open_time_secs,
                    ) =>
                {
                    result = ERROR_LIFE_TITLE_REQUIREMENTS
                }
                Some(row) => {
                    if let Some(job_info) = next.life_job_info_map.get_mut(&job_id) {
                        let title = job_info.title_info.get_or_insert_with(Default::default);
                        title.job_level = next_level;
                        let slot_id = int(row, "_iSlotId");
                        if let Some(slot) = data.row("LifeSkillSlots", slot_id) {
                            title
                                .job_title_detail
                                .insert(int(slot, "_iSort") as i32, offer(data, slot, 0));
                        }
                        match crate::life_forge::costs(row, "_kUnlockcost", 1)
                            .and_then(|cost| pay_exchange_costs(data, &items, &currency, &cost))
                        {
                            Ok((next_items, next_currency)) => {
                                items = next_items;
                                currency = next_currency;
                                normalize_titles(data, &mut next);
                            }
                            Err(error) => result = error,
                        }
                    } else {
                        result = ERROR_LIFE_INACTIVE;
                    }
                }
            }
        }
        if result == 0 {
            match self
                .commit_title_action(session_id, next, items, currency)
                .await
            {
                Ok(()) => {}
                Err(error) => {
                    tracing::warn!(%error, "life title upgrade failed");
                    result = crate::ERROR_UNKNOWN;
                }
            }
        }
        self.send_game(session_id, UPGRADE_TITLE, &UpGradeJobTileResp { result });
        Ok(())
    }

    async fn choose_title(
        &mut self,
        session_id: u64,
        level: i64,
        title_point: i64,
        job: i64,
        extra_slot: bool,
    ) -> Result<(), String> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.clone())
        else {
            return Ok(());
        };
        let data = self.world_data.data();
        let Some(mut next) = self
            .life_forge
            .get(&role.row.id)
            .map(|runtime| runtime.job.clone())
        else {
            tracing::warn!(role_id = role.row.id, "missing life forge state");
            return Ok(());
        };
        let mut result = if active_level(&next, job) < 0 {
            ERROR_LIFE_INACTIVE
        } else if !(1..=i32::MAX as i64).contains(&level)
            || !(1..=i32::MAX as i64).contains(&title_point)
        {
            crate::ERROR_PARAMETER
        } else {
            0
        };
        if result == 0 {
            let Some(title) = next
                .life_job_info_map
                .get_mut(&job)
                .and_then(|info| info.title_info.as_mut())
            else {
                return self
                    .send_choice_reply(session_id, extra_slot, ERROR_LIFE_SKILL_MISSING)
                    .await;
            };
            let slots = if extra_slot {
                &mut title.skill_extra_skill
            } else {
                &mut title.job_title_detail
            };
            let Some(chosen) = slots.get_mut(&(level as i32)) else {
                result = ERROR_LIFE_SKILL_MISSING;
                return self.send_choice_reply(session_id, extra_slot, result).await;
            };
            if !can_activate(data, title_point)
                || (!chosen
                    .optional_skills
                    .values()
                    .any(|id| *id as i64 == title_point)
                    && i64::from(chosen.original_skill) != title_point)
            {
                result = ERROR_LIFE_SKILL_MISSING;
            } else {
                if chosen.original_skill as i64 != title_point {
                    chosen.extra_info = None;
                }
                chosen.selected_skill = title_point as i32;
                chosen.original_skill = title_point as i32;
                normalize_titles(data, &mut next);
            }
        }
        if result == 0 {
            match self
                .commit_title_action(session_id, next, role.items, role.currency)
                .await
            {
                Ok(()) => {}
                Err(error) => {
                    tracing::warn!(%error, "life title choose failed");
                    result = crate::ERROR_UNKNOWN;
                }
            }
        }
        self.send_choice_reply(session_id, extra_slot, result).await
    }

    async fn send_choice_reply(
        &mut self,
        session_id: u64,
        extra_slot: bool,
        result: i32,
    ) -> Result<(), String> {
        if extra_slot {
            self.send_game(
                session_id,
                CHOOSE_TITLE_EX,
                &ChooseTitlePointExResp { result },
            );
        } else {
            self.send_game(session_id, CHOOSE_TITLE, &ChooseTitlePointResp { result });
        }
        Ok(())
    }

    async fn refresh_title(
        &mut self,
        session_id: u64,
        level: i64,
        job: i64,
        extra_slot: bool,
    ) -> Result<(), String> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.clone())
        else {
            return Ok(());
        };
        let data = self.world_data.data();
        let Some(mut next) = self
            .life_forge
            .get(&role.row.id)
            .map(|runtime| runtime.job.clone())
        else {
            tracing::warn!(role_id = role.row.id, "missing life forge state");
            return Ok(());
        };
        let mut result = if active_level(&next, job) < 0 {
            ERROR_LIFE_INACTIVE
        } else if !(1..=i32::MAX as i64).contains(&level) {
            crate::ERROR_PARAMETER
        } else {
            0
        };
        let mut items = role.items.clone();
        let mut currency = role.currency.clone();
        if result == 0 {
            let Some(slot) = slot_row(data, job, level as i32) else {
                result = ERROR_LIFE_SKILL_MISSING;
                return self
                    .send_refresh_reply(session_id, extra_slot, result)
                    .await;
            };
            let Some(title) = next
                .life_job_info_map
                .get_mut(&job)
                .and_then(|info| info.title_info.as_mut())
            else {
                return self
                    .send_refresh_reply(session_id, extra_slot, ERROR_LIFE_SKILL_MISSING)
                    .await;
            };
            let slots = if extra_slot {
                &mut title.skill_extra_skill
            } else {
                &mut title.job_title_detail
            };
            let Some(old) = slots.get_mut(&(level as i32)) else {
                result = ERROR_LIFE_SKILL_MISSING;
                return self
                    .send_refresh_reply(session_id, extra_slot, result)
                    .await;
            };
            let original = if old.original_skill > 0 {
                old.original_skill
            } else {
                old.selected_skill
            };
            let mut refreshed = offer(data, slot, original);
            refreshed.extra_info = old.extra_info;
            *old = refreshed;
            match crate::life_forge::costs(slot, "_kRefreshcost", 1)
                .and_then(|cost| pay_exchange_costs(data, &items, &currency, &cost))
            {
                Ok((next_items, next_currency)) => {
                    items = next_items;
                    currency = next_currency;
                    normalize_titles(data, &mut next);
                }
                Err(error) => result = error,
            }
        }
        if result == 0 {
            match self
                .commit_title_action(session_id, next, items, currency)
                .await
            {
                Ok(()) => {}
                Err(error) => {
                    tracing::warn!(%error, "life title refresh failed");
                    result = crate::ERROR_UNKNOWN;
                }
            }
        }
        self.send_refresh_reply(session_id, extra_slot, result)
            .await
    }

    async fn send_refresh_reply(
        &mut self,
        session_id: u64,
        extra_slot: bool,
        result: i32,
    ) -> Result<(), String> {
        if extra_slot {
            self.send_game(
                session_id,
                REFRESH_TITLE_EX,
                &RefreshTitlePointExResp { result },
            );
        } else {
            self.send_game(session_id, REFRESH_TITLE, &RefreshTitlePointResp { result });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    static NEXT_ROOT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn data() -> GameData {
        let root = std::env::temp_dir().join(format!(
            "ro3-life-title-{}-{}",
            std::process::id(),
            NEXT_ROOT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        for (name, value) in [
            (
                "RestrictConfig.json",
                json!({"1004":{"_iID":1004,"_iMaxRestrictNum":7000}}),
            ),
            (
                "LifeJobConfig.json",
                json!({"1":{"_iID":1,"_iType":1},"2":{"_iID":2,"_iType":2}}),
            ),
            (
                "LifeSkillSlots.json",
                json!([
                    {"_iID":1,"_iJobId":1,"_iSort":1,"_kSkillpool":[[1000,1000],[1100,1000],[1130,1000],[2210,1000]],"_kRefreshcost":[[1290999,10]]},
                    {"_iID":2,"_iJobId":1,"_iSort":2,"_kSkillpool":[[1100,1000]],"_kRefreshcost":[[1290999,10]]},
                    {"_iID":3,"_iJobId":3,"_iSort":6,"_kSkillpool":[[3103,1000]],"_kRefreshcost":[[1290999,10]]},
                    {"_iID":4,"_iJobId":3,"_iSort":7,"_kSkillpool":[[3103,1000]],"_kRefreshcost":[[1290999,10]]},
                    {"_iID":5,"_iJobId":1,"_iSort":4,"_kSkillpool":[[3090,1000]],"_kRefreshcost":[]}
                ]),
            ),
            (
                "LifeSkillConfig.json",
                json!({
                    "1000":{"_iID":1000,"_iFuctionType":6,"_iGroup":1000,"_iLevel":1,"_iProbability":10000,"_kFuctionDatas":[1],"_kFuctionExtraData":{},"_kSkillTags":{}},
                    "1100":{"_iID":1100,"_iFuctionType":12,"_iGroup":1100,"_iLevel":1,"_iProbability":10000,"_kFuctionDatas":{},"_kFuctionExtraData":[20]," _kSkillTags":{}},
                    "1130":{"_iID":1130,"_iFuctionType":15,"_iGroup":1130,"_iLevel":1,"_iProbability":10000,"_kFuctionDatas":[5000],"_kFuctionExtraData":[2,3,4,5],"_kSkillTags":{}},
                    "2210":{"_iID":2210,"_iFuctionType":35,"_iGroup":2210,"_iLevel":1,"_iProbability":10000,"_kFuctionDatas":{},"_kFuctionExtraData":[20054],"_kSkillTags":{}},
                    "3074":{"_iID":3074,"_iFuctionType":43,"_iGroup":3070,"_iLevel":4,"_iProbability":2000,"_kFuctionDatas":[1],"_kFuctionExtraData":{},"_kSkillTags":{}},
                    "3103":{"_iID":3103,"_iFuctionType":9,"_iGroup":3100,"_iLevel":4,"_iProbability":2000,"_kFuctionDatas":[1],"_kFuctionExtraData":{},"_kSkillTags":{}},
                    "3104":{"_iID":3104,"_iFuctionType":46,"_iGroup":3100,"_iLevel":5,"_iProbability":500,"_kFuctionDatas":[2],"_kFuctionExtraData":[6,7],"_kSkillTags":{}},
                    "3090":{"_iID":3090,"_iFuctionType":45,"_iGroup":3090,"_iLevel":1,"_iProbability":10000,"_kFuctionDatas":[5000],"_kFuctionExtraData":{},"_kSkillTags":{}}
                }),
            ),
        ] {
            std::fs::write(
                root.join("config").join(name),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        GameData::load(root)
    }

    async fn integration_fixture() -> (
        crate::LoopState,
        tokio::sync::mpsc::Receiver<ro3_net::Outbound>,
        crate::tests::TestRoot,
    ) {
        let (mut state, rx, cleanup) = crate::life_forge::tests::fixture().await;
        let root = cleanup.0.clone();
        for (name, value) in [
            (
                "LifeSkillSlots.json",
                json!([
                    {"_iID":1,"_iJobId":2,"_iSort":1,"_kSkillpool":[[1000,1000],[1200,1000]],"_kRefreshcost":[[1290999,10]]},
                    {"_iID":2,"_iJobId":2,"_iSort":2,"_kSkillpool":[[1201,1000]],"_kRefreshcost":[]},
                    {"_iID":3,"_iJobId":2,"_iSort":3,"_kSkillpool":[[1202,1000]],"_kRefreshcost":[]}
                ]),
            ),
            (
                "LifeSkillConfig.json",
                json!({
                    "1000":{"_iID":1000,"_iFuctionType":6,"_iGroup":1000,"_iLevel":1,"_iProbability":10000,"_kFuctionDatas":[1],"_kFuctionExtraData":{},"_kSkillTags":{}},
                    "1100":{"_iID":1100,"_iFuctionType":12,"_iGroup":1100,"_iLevel":1,"_iProbability":10000,"_kFuctionDatas":{},"_kFuctionExtraData":[20],"_kSkillTags":{}},
                    "1130":{"_iID":1130,"_iFuctionType":15,"_iGroup":1130,"_iLevel":1,"_iProbability":10000,"_kFuctionDatas":[5000],"_kFuctionExtraData":[2,3,4,5],"_kSkillTags":{}},
                    "1200":{"_iID":1200,"_iFuctionType":22,"_iGroup":1200,"_iLevel":1,"_iProbability":10000,"_kFuctionDatas":[2],"_kFuctionExtraData":{},"_kSkillTags":{}},
                    "1201":{"_iID":1201,"_iFuctionType":2,"_iGroup":1201,"_iLevel":1,"_iProbability":10000,"_kFuctionDatas":[5000],"_kFuctionExtraData":{},"_kSkillTags":{}},
                    "1202":{"_iID":1202,"_iFuctionType":31,"_iGroup":1202,"_iLevel":1,"_iProbability":10000,"_kFuctionDatas":[50000],"_kFuctionExtraData":{},"_kSkillTags":{}},
                    "3090":{"_iID":3090,"_iFuctionType":45,"_iGroup":3090,"_iLevel":1,"_iProbability":10000,"_kFuctionDatas":[5000],"_kFuctionExtraData":{},"_kSkillTags":{}}
                }),
            ),
            (
                "LifeJobTitleConfig.json",
                json!({
                    "2":{"_iID":2,"_iJobId":2,"_iLevel":2,"_iSlotId":1,"_iCondition":0,"_kUnlockcost":[[1290998,20]]}
                }),
            ),
            (
                "ItemConfig.json",
                json!({
                    "501":{"_iID":501,"_iType":2,"_iTrade":0,"_iStackLimit":99},
                    "502":{"_iID":502,"_iType":2,"_iTrade":0,"_iStackLimit":99},
                    "1290998":{"_iID":1290998,"_iType":2,"_iTrade":0,"_iStackLimit":99},
                    "1290999":{"_iID":1290999,"_iType":2,"_iTrade":0,"_iStackLimit":99}
                }),
            ),
        ] {
            std::fs::write(
                root.join("data/config").join(name),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = ro3_data::GameData::load(root.join("data"));
        state.task_index = ro3_data::tasks::TaskIndex::new(&data);
        state.world_data = std::sync::Arc::new(crate::WorldData::new(std::sync::Arc::new(data)));
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        {
            let job = &mut state.life_forge.get_mut(&role_id).unwrap().job;
            job.active_lifejob.insert(1, 2);
            let info = job.life_job_info_map.entry(2).or_default();
            info.job_level = 1;
            info.title_info = Some(ro3_proto::romsg::LifeJobTitleInfo {
                job_level: 1,
                ..Default::default()
            });
            info.gather_info
                .get_or_insert_with(Default::default)
                .item_details
                .insert(100100, 1);
        }
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.items.extend([
                ro3_db::ItemRow {
                    guid: 2,
                    entry: 1290998,
                    stack: 20,
                    pack: 1,
                    sort: 2,
                    expire_tm: 0,
                    is_locked: false,
                    bind_type: 0,
                    bind_expire: 0,
                    grid: 0,
                    attrs: Default::default(),
                    enchantments: Default::default(),
                },
                ro3_db::ItemRow {
                    guid: 3,
                    entry: 1290999,
                    stack: 10,
                    pack: 1,
                    sort: 3,
                    expire_tm: 0,
                    is_locked: false,
                    bind_type: 0,
                    bind_expire: 0,
                    grid: 0,
                    attrs: Default::default(),
                    enchantments: Default::default(),
                },
            ]);
        }
        state.persist_life_job(role_id).await.unwrap();
        state.reconcile_life_vigor_limit(role_id).await.unwrap();
        (state, rx, cleanup)
    }

    fn outputs(rx: &mut tokio::sync::mpsc::Receiver<ro3_net::Outbound>) -> Vec<(u32, Vec<u8>)> {
        crate::tests::chat_outputs(rx)
    }

    #[test]
    fn offers_are_unique_weighted_and_exclude_unsupported_specials() {
        let data = data();
        let slot = data
            .table("LifeSkillSlots")
            .values()
            .find(|row| int(row, "_iSort") == 1)
            .unwrap();
        for _ in 0..50 {
            let offered = offer(&data, slot, 0);
            assert_eq!(offered.optional_skills.len(), 3);
            assert!(!offered.optional_skills.contains_key(&2210));
            assert!(offered
                .optional_skills
                .keys()
                .all(|id| [1000, 1100, 1130].contains(id)));
        }
    }

    #[test]
    fn potion_amount_uses_selected_type45_and_rejects_overflow() {
        let data = data();
        let mut life = DbLifeJobInfo::default();
        life.active_lifejob.insert(1, 1);
        let mut title = ro3_proto::romsg::LifeJobTitleInfo {
            job_level: 1,
            ..Default::default()
        };
        title.job_title_detail.insert(
            4,
            LifeJobTitleSkillInfo {
                original_skill: 3090,
                selected_skill: 3090,
                optional_skills: HashMap::from([(3090, 3090)]),
                ..Default::default()
            },
        );
        life.life_job_info_map.insert(
            1,
            ro3_proto::romsg::DbLifeJobInfoDetail {
                job_id: 1,
                job_level: 1,
                title_info: Some(title),
                ..Default::default()
            },
        );
        assert_eq!(potion_amount(&data, &life, 1_000).unwrap(), 1_050);
        assert_eq!(
            potion_amount(&data, &life, i64::MAX),
            Err(ERROR_LIFE_CONFIG)
        );
    }

    #[test]
    fn selected_cost_and_counter_are_staged_without_live_mutation() {
        let data = data();
        let mut life = DbLifeJobInfo::default();
        life.active_lifejob.insert(1, 1);
        let mut info = ro3_proto::romsg::DbLifeJobInfoDetail {
            job_id: 1,
            job_level: 1,
            ..Default::default()
        };
        let mut title = ro3_proto::romsg::LifeJobTitleInfo {
            job_level: 1,
            ..Default::default()
        };
        title.job_title_detail.insert(
            1,
            LifeJobTitleSkillInfo {
                original_skill: 1000,
                selected_skill: 1000,
                optional_skills: HashMap::from([(1000, 1000)]),
                ..Default::default()
            },
        );
        title.job_title_detail.insert(
            2,
            LifeJobTitleSkillInfo {
                original_skill: 1100,
                selected_skill: 1100,
                optional_skills: HashMap::from([(1100, 1100)]),
                ..Default::default()
            },
        );
        info.title_info = Some(title);
        life.life_job_info_map.insert(1, info);
        let row = json!({"_iVitalitycost":20,"_iQuality":1,"_iTypeConfigIDs":[2]});
        assert_eq!(vigor_cost(&data, &life, &row, false), 19);
        assert_eq!(
            operation_duration(&data, &life, &json!({"_iPlayParam":[0,1000]}), false),
            1000
        );
        let mut next = life.clone();
        let skills = selected_skills(&data, &life);
        let counter = skills.iter().find(|skill| skill.kind == 12).unwrap();
        for _ in 0..19 {
            assert!(!counter_reached(&mut next, counter).unwrap());
        }
        assert!(counter_reached(&mut next, counter).unwrap());
        assert_eq!(
            next.life_job_info_map[&1]
                .title_info
                .as_ref()
                .unwrap()
                .job_title_detail[&2]
                .extra_info
                .unwrap()
                .param1,
            0
        );
        assert_eq!(
            life.life_job_info_map[&1]
                .title_info
                .as_ref()
                .unwrap()
                .job_title_detail[&2]
                .extra_info,
            None
        );
    }

    #[test]
    fn ascension_promotes_rank_and_grants_then_removes_extra_slots() {
        let data = data();
        let mut life = DbLifeJobInfo::default();
        life.active_lifejob.insert(1, 3);
        let mut info = ro3_proto::romsg::DbLifeJobInfoDetail {
            job_id: 3,
            job_level: 1,
            ..Default::default()
        };
        let mut title = ro3_proto::romsg::LifeJobTitleInfo {
            job_level: 5,
            ..Default::default()
        };
        title.job_title_detail.insert(
            4,
            LifeJobTitleSkillInfo {
                original_skill: 3103,
                selected_skill: 3103,
                optional_skills: HashMap::from([(3103, 3103)]),
                ..Default::default()
            },
        );
        title.job_title_detail.insert(
            5,
            LifeJobTitleSkillInfo {
                original_skill: 3074,
                selected_skill: 3074,
                optional_skills: HashMap::from([(3074, 3074)]),
                ..Default::default()
            },
        );
        info.title_info = Some(title);
        life.life_job_info_map.insert(3, info);
        normalize_titles(&data, &mut life);
        let title = life.life_job_info_map[&3].title_info.as_ref().unwrap();
        assert_eq!(title.job_title_detail[&4].original_skill, 3103);
        assert_eq!(title.job_title_detail[&4].selected_skill, 3104);
        assert_eq!(title.skill_extra_skill.len(), 2);
        assert!(title.skill_extra_skill.contains_key(&6));
        assert!(title.skill_extra_skill.contains_key(&7));
        life.life_job_info_map
            .get_mut(&3)
            .unwrap()
            .title_info
            .as_mut()
            .unwrap()
            .job_title_detail
            .remove(&4);
        normalize_titles(&data, &mut life);
        assert!(life.life_job_info_map[&3]
            .title_info
            .as_ref()
            .unwrap()
            .skill_extra_skill
            .is_empty());
    }
    #[tokio::test]
    async fn title_upgrade_choose_refresh_and_selected_gather_cost_are_atomic() {
        let (mut state, mut rx, _cleanup) = integration_fixture().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state
            .handle_life_title_message(
                1,
                UPGRADE_TITLE,
                &UpGradeJobTileReq { job_id: 2 }.encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == UPGRADE_TITLE
                && UpGradeJobTileResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == 0)));
        let title = state.life_forge[&role_id].job.life_job_info_map[&2]
            .title_info
            .as_ref()
            .unwrap();
        assert_eq!(title.job_level, 2);
        assert!(title.job_title_detail[&1]
            .optional_skills
            .contains_key(&1000));
        assert!(state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .items
            .iter()
            .all(|item| item.entry != 1290998));

        state
            .handle_life_title_message(
                1,
                CHOOSE_TITLE,
                &ChooseTitlePointReq {
                    level: 1,
                    title_point: 1000,
                    lifejob_id: 2,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx).iter().any(|(id, body)| *id == CHOOSE_TITLE
            && ChooseTitlePointResp::decode(body.as_slice()).is_ok_and(|reply| reply.result == 0)));
        assert_eq!(
            state.life_forge[&role_id].job.life_job_info_map[&2]
                .title_info
                .as_ref()
                .unwrap()
                .job_title_detail[&1]
                .selected_skill,
            1000
        );

        state
            .handle_life_forge_message(
                1,
                crate::life_forge::HEALTH_ONE,
                &ro3_proto::romsg::GetHealthCostReq {
                    id: 100100,
                    r#type: 1,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == crate::life_forge::HEALTH_NOTIFY
                && ro3_proto::romsg::GetHealthCostNtf::decode(body.as_slice())
                    .is_ok_and(|reply| reply.collect_health_cost.get(&100100) == Some(&6)
                        && reply.forge_health_cost.get(&20001) == Some(&20))));

        let role = state.sessions[&1].role.as_ref().unwrap();
        let plan = crate::life_forge::resolve_gather(
            state.world_data.data(),
            role,
            &state.life_forge[&role_id].job,
            &state.life_jobs[&role_id].state,
            &role.items,
            &role.currency,
            100100,
            10,
            1,
            0,
            crate::now_secs() as i64,
            state.config.utc_offset_seconds,
            state.config.server_open_time_secs,
        )
        .unwrap();
        assert_eq!(plan.next_life.restrict.restrict_count[&VIGOR_ID].count, 499);
        assert_eq!(
            plan.next_currency
                .iter()
                .find(|(id, _)| *id == crate::life_jobs::VIGOR_CURRENCY_ID)
                .unwrap()
                .1,
            0
        );

        state
            .handle_life_title_message(
                1,
                REFRESH_TITLE,
                &RefreshTitlePointReq {
                    level: 1,
                    lifejob_id: 2,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == REFRESH_TITLE
                && RefreshTitlePointResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == 0)));
        let title = state.life_forge[&role_id].job.life_job_info_map[&2]
            .title_info
            .as_ref()
            .unwrap();
        assert_eq!(title.job_title_detail[&1].selected_skill, 1000);
        assert_eq!(title.job_title_detail[&1].original_skill, 1000);
        assert!(!title.job_title_detail[&1].optional_skills.is_empty());
        assert!(state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .items
            .iter()
            .all(|item| item.entry != 1290999));
        assert_eq!(
            state.roles.load_life_job(role_id).await.unwrap(),
            Some(state.life_forge[&role_id].bytes())
        );
    }

    #[tokio::test]
    async fn selected_forge_modifiers_change_quote_and_committed_cost() {
        let (mut state, mut rx, _cleanup) = integration_fixture().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        {
            let job = &mut state.life_forge.get_mut(&role_id).unwrap().job;
            let title = job
                .life_job_info_map
                .get_mut(&2)
                .unwrap()
                .title_info
                .as_mut()
                .unwrap();
            for (slot, skill) in [(1, 1200), (2, 1201), (3, 1202)] {
                title.job_title_detail.insert(
                    slot,
                    LifeJobTitleSkillInfo {
                        original_skill: skill,
                        selected_skill: skill,
                        optional_skills: HashMap::from([(skill, skill)]),
                        ..Default::default()
                    },
                );
            }
            job.life_job_info_map
                .get_mut(&2)
                .unwrap()
                .build_info
                .get_or_insert_with(Default::default)
                .recipe_list
                .insert(20001, true);
        }
        state.persist_life_job(role_id).await.unwrap();
        state
            .handle_life_forge_message(
                1,
                crate::life_forge::FORGE_TIME,
                &ro3_proto::romsg::GetForgeCostTimeReq { forge_id: 20001 }.encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == crate::life_forge::FORGE_TIME
                && ro3_proto::romsg::GetForgeCostTimeResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == 0 && reply.cost_time == 950)));
        state
            .handle_life_forge_message(
                1,
                crate::life_forge::START_FORGE,
                &ro3_proto::romsg::StartForgeReq {
                    item_unique_id: 20001,
                    item_num: 1,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == crate::life_forge::START_FORGE
                && ro3_proto::romsg::StartForgeResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == 0)));
        assert_eq!(
            state.life_jobs[&role_id].state.restrict.restrict_count[&VIGOR_ID].count,
            487
        );
        assert_eq!(state.life_jobs[&role_id].state.runtime.energy_spent, 18);
        assert_eq!(
            state.life_forge[&role_id].job.life_job_info_map[&2].job_level,
            2
        );
        assert_eq!(
            state.life_forge[&role_id].job.life_job_info_map[&2].job_exp,
            0
        );
    }

    #[tokio::test]
    async fn title_cas_failure_leaves_live_and_durable_state_unchanged() {
        let (mut state, mut rx, _cleanup) = integration_fixture().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let before = (
            state.life_forge[&role_id].bytes(),
            state.life_jobs[&role_id].bytes(),
            state.sessions[&1].role.as_ref().unwrap().items.clone(),
        );
        let persisted = state.roles.load_life_job(role_id).await.unwrap();
        state.life_forge.get_mut(&role_id).unwrap().persisted = Some(b"stale".into());
        state
            .handle_life_title_message(
                1,
                UPGRADE_TITLE,
                &UpGradeJobTileReq { job_id: 2 }.encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == UPGRADE_TITLE
                && UpGradeJobTileResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == crate::ERROR_UNKNOWN)));
        assert_eq!(state.life_forge[&role_id].bytes(), before.0);
        assert_eq!(state.life_jobs[&role_id].bytes(), before.1);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().items, before.2);
        assert_eq!(state.roles.load_life_job(role_id).await.unwrap(), persisted);
    }
}
