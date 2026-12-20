//! Skill plans, learning and the six-slot skill bar.
//!
//! This is a deliberately conservative subset of upstream `SkillService`: five plans, the
//! current career tree, rank skill points, prerequisites, manual/auto load lists and cast
//! admission. Profession builds, replacements, pets, mounts and queue gameplay stay closed.

use std::collections::HashMap;

use prost::Message;
use ro3_data::{int, int_value, GameData};
use ro3_db::RoleRow;
use ro3_proto::romsg::{
    db_skill_data_increment, DbSkillData, DbSkillDataIncrement, SkillData,
    SkillGrowthSkillPlanUpdateReq, SkillLoadOperation, SkillLoadReq, SkillLoadResp, SkillPlan,
    SkillPlanChangeNameReq, SkillPlanChangeNameResp, SkillQueueUpdateReq, SkillQueueUpdateResp,
    SkillResetReq, SkillResetResp, SkillSwitchGenreReq, SkillSwitchGenreResp, SkillWheel,
    SkillWheelSlot, SwitchPlanReq, SwitchPlanResp,
};

pub const SKILL_DATA_SYNC: u32 = 5025;
pub const PLAN_UPDATE: u32 = 31151;
pub const SWITCH_PLAN: u32 = 31152;
pub const SKILL_LOAD: u32 = 31153;
pub const RESET_PLAN: u32 = 31156;
pub const RENAME_PLAN: u32 = 31157;
pub const QUEUE_UPDATE: u32 = 31159;
pub const SWITCH_GENRE: u32 = 31160;

pub const ERROR_PARAMETER: i32 = 82;
pub const ERROR_SKILL_POINTS_SHORT: i32 = 307;
pub const ERROR_SKILL_MAX_LEVEL: i32 = 319;
pub const ERROR_SKILL_PREREQUISITE: i32 = 333;
pub const ERROR_SKILL_NOT_IN_TREE: i32 = 341;
pub const ERROR_SKILL_NOT_LEARNED: i32 = 3002;
pub const ERROR_FEATURE_UNAVAILABLE: i32 = 28;

const PLAN_COUNT: usize = 5;
const BAR_SLOTS: usize = 6;

#[derive(Debug, Clone)]
struct SkillRow {
    group: i32,
    level: i32,
    max_level: i32,
    basic_type: i32,
    initial_level: i32,
    activate_condition: i32,
    pre_required: Vec<(i32, i32)>,
}

#[derive(Debug, Default)]
pub struct SkillIndex {
    rows: HashMap<i32, SkillRow>,
    real: HashMap<(i32, i32), i32>,
    trees: HashMap<i32, Vec<i32>>,
    tree_ranks: HashMap<i32, i32>,
    ranks: HashMap<i32, i32>,
    earned: HashMap<i32, Vec<i32>>,
    normal: HashMap<i32, i32>,
}

impl SkillIndex {
    pub fn new(data: &GameData) -> Self {
        let mut index = Self::default();
        for row in data.table("SkillConfig").values() {
            let id = int(row, "_iID") as i32;
            if id <= 0 {
                continue;
            }
            let group = int(row, "_iSkillID") as i32;
            let level = int(row, "_iLevel") as i32;
            let pre_required = row
                .get("_kPreSkillRequired")
                .and_then(serde_json::Value::as_array)
                .map(|values| {
                    values
                        .iter()
                        .filter_map(|value| {
                            let pair = value.as_array()?;
                            if pair.len() < 2 {
                                return None;
                            }
                            Some((int_value(&pair[0])? as i32, int_value(&pair[1])? as i32))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let skill = SkillRow {
                group,
                level,
                max_level: int(row, "_iMaxLevel") as i32,
                basic_type: int(row, "_iBasicType") as i32,
                initial_level: int(row, "_iInitialLevel") as i32,
                activate_condition: int(row, "_iActivateCondition") as i32,
                pre_required,
            };
            if int(row, "_iMode") == 0 {
                index.real.insert((group, level), id);
            }
            index.rows.insert(id, skill);
        }
        for row in data.table("JobConfig").values() {
            let career = int(row, "_iID") as i32;
            index
                .ranks
                .insert(career, int(row, "_iJobRank").max(1) as i32);
            let normal = row
                .get("_kSkillNormalID")
                .and_then(serde_json::Value::as_array)
                .and_then(|values| values.first())
                .and_then(int_value)
                .unwrap_or(1_000_001) as i32;
            index.normal.insert(career, normal);
        }
        for career in index.ranks.keys() {
            let chain = career_chain(data, *career);
            let mut groups = Vec::new();
            let mut group_ranks = HashMap::new();
            for job in chain {
                for row in data.table("SkillTreeConfig").values() {
                    if int(row, "_iJob") as i32 != job {
                        continue;
                    }
                    for x in 1..=7 {
                        let group = int(row, &format!("_iX{x}")) as i32;
                        if group > 0 && !groups.contains(&group) {
                            groups.push(group);
                            group_ranks.insert(group, index.ranks.get(&job).copied().unwrap_or(1));
                        }
                    }
                }
            }
            index.trees.insert(*career, groups);
            for (group, rank) in group_ranks {
                index.tree_ranks.entry(group).or_insert(rank);
            }
        }
        for rank in 1..=10 {
            let mut sums = vec![0];
            for level in 1..=100 {
                let Some(row) = data.row("JobLvConfig", i64::from(rank * 100 + level)) else {
                    break;
                };
                let next = sums.last().copied().unwrap_or(0) + int(row, "_iSkillPoint") as i32;
                sums.push(next);
            }
            index.earned.insert(rank, sums);
        }
        index
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    fn row(&self, id: i32) -> Option<&SkillRow> {
        self.rows.get(&id)
    }

    fn real_id(&self, group: i32, level: i32) -> Option<i32> {
        self.real.get(&(group, level)).copied()
    }

    fn max_level(&self, group: i32) -> i32 {
        self.real_id(group, 1)
            .and_then(|id| self.row(id))
            .map(|row| row.max_level)
            .unwrap_or(0)
    }

    fn initial_level(&self, group: i32) -> i32 {
        self.real_id(group, 1)
            .and_then(|id| self.row(id))
            .map(|row| row.initial_level)
            .unwrap_or(0)
    }

    fn activate_condition(&self, group: i32) -> i32 {
        self.real_id(group, 1)
            .and_then(|id| self.row(id))
            .map(|row| row.activate_condition)
            .unwrap_or(0)
    }

    fn initial(&self, role: &RoleRow, group: i32) -> i32 {
        let activate = self.activate_condition(group);
        if activate > 0 && role.level < activate {
            0
        } else {
            self.initial_level(group)
        }
    }

    fn tree(&self, career: i32) -> &[i32] {
        self.trees.get(&career).map(Vec::as_slice).unwrap_or(&[])
    }

    fn rank(&self, career: i32) -> i32 {
        self.ranks.get(&career).copied().unwrap_or(1)
    }

    fn earned(&self, rank: i32, job_level: i32) -> i32 {
        self.earned
            .get(&rank)
            .and_then(|values| values.get(job_level.clamp(0, 100) as usize))
            .copied()
            .unwrap_or(0)
    }

    fn normal_attack(&self, career: i32) -> i32 {
        self.normal.get(&career).copied().unwrap_or(1_000_001)
    }

    fn normal_group(&self, career: i32) -> i32 {
        self.row(self.normal_attack(career))
            .map(|row| row.group)
            .unwrap_or(0)
    }

    fn is_tree_group(&self, career: i32, group: i32) -> bool {
        group > 0 && (group == self.normal_group(career) || self.tree(career).contains(&group))
    }

    fn points(&self, role: &RoleRow, assignments: &HashMap<i32, SkillData>) -> HashMap<i32, i32> {
        let mut points = HashMap::new();
        let current_rank = self.rank(role.career);
        for rank in 1..=current_rank {
            let job_level = if rank == current_rank {
                role.job_level
            } else {
                100
            };
            points.insert(rank, self.earned(rank, job_level));
        }
        for group in self.tree(role.career) {
            let rank = self.tree_ranks.get(group).copied().unwrap_or(current_rank);
            let spent = assignments
                .get(group)
                .map(|assigned| {
                    assigned
                        .skill_level
                        .saturating_sub(self.initial(role, *group))
                })
                .unwrap_or(0);
            if let Some(value) = points.get_mut(&rank) {
                *value -= spent;
            }
        }
        points
    }

    fn prerequisites_met(&self, role: &RoleRow, assignments: &HashMap<i32, SkillData>) -> bool {
        for group in self.tree(role.career) {
            let level = assignments
                .get(group)
                .map(|assigned| assigned.skill_level)
                .unwrap_or_else(|| self.initial(role, *group));
            if level <= self.initial(role, *group) {
                continue;
            }
            let Some(row_id) = self.real_id(*group, level) else {
                return false;
            };
            let Some(row) = self.row(row_id) else {
                return false;
            };
            for (required_group, required_level) in &row.pre_required {
                let actual = if *required_group == self.normal_group(role.career) {
                    1
                } else {
                    assignments
                        .get(required_group)
                        .map(|assigned| assigned.skill_level)
                        .unwrap_or_else(|| self.initial(role, *required_group))
                };
                if *required_level == -1 {
                    if actual <= 0 {
                        return false;
                    }
                } else if *required_level > 0 && actual < *required_level {
                    return false;
                }
            }
        }
        true
    }

    fn active(&self, group: i32) -> bool {
        self.real_id(group, 1)
            .and_then(|id| self.row(id))
            .is_some_and(|row| row.basic_type == 1)
    }

    fn learned_with_grants(
        &self,
        role: &RoleRow,
        assignments: &HashMap<i32, SkillData>,
        granted: &HashMap<i32, i32>,
        group: i32,
    ) -> i32 {
        self.learned_from_assignments(role, assignments, group)
            .max(granted.get(&group).copied().unwrap_or(0))
    }

    fn wheel(&self, role: &RoleRow, plan: &SkillPlan, granted: &HashMap<i32, i32>) -> SkillWheel {
        let mut wheel = SkillWheel {
            atk_skill_id: self.normal_attack(role.career),
            ..Default::default()
        };
        let mut slot = 1_i32;
        let normal_group = self.normal_group(role.career);
        if normal_group > 0 {
            if let Some(id) = self.real_id(normal_group, 1) {
                wheel.whell_skills.insert(
                    slot,
                    SkillWheelSlot {
                        skill_config_id: id,
                        enable: true,
                        ..Default::default()
                    },
                );
                slot += 1;
            }
        }
        for group in self.tree(role.career) {
            if slot > BAR_SLOTS as i32 {
                break;
            }
            let level = self.learned_with_grants(role, &plan.skill_assigns, granted, *group);
            if level > 0 && self.active(*group) {
                if let Some(id) = self.real_id(*group, level) {
                    wheel.whell_skills.insert(
                        slot,
                        SkillWheelSlot {
                            skill_config_id: id,
                            enable: true,
                            ..Default::default()
                        },
                    );
                    slot += 1;
                }
            }
        }
        if plan
            .manual_load_skill
            .iter()
            .any(|skill| skill.skill_id > 0)
        {
            wheel.whell_skills.clear();
            for (index, skill) in plan.manual_load_skill.iter().take(BAR_SLOTS).enumerate() {
                if skill.skill_id <= 0 {
                    continue;
                }
                let level =
                    self.learned_with_grants(role, &plan.skill_assigns, granted, skill.skill_id);
                if let Some(id) = self.real_id(skill.skill_id, level.max(skill.skill_level)) {
                    wheel.whell_skills.insert(
                        index as i32 + 1,
                        SkillWheelSlot {
                            skill_config_id: id,
                            enable: true,
                            ..Default::default()
                        },
                    );
                }
            }
        }
        wheel
    }

    fn learned_from_assignments(
        &self,
        role: &RoleRow,
        assignments: &HashMap<i32, SkillData>,
        group: i32,
    ) -> i32 {
        if group == self.normal_group(role.career) {
            return 1;
        }
        assignments
            .get(&group)
            .map(|assigned| assigned.skill_level)
            .unwrap_or_else(|| self.initial(role, group))
    }
}

fn loads_from_wheel(index: &SkillIndex, wheel: &SkillWheel) -> Vec<SkillData> {
    let mut loads = vec![SkillData::default(); BAR_SLOTS];
    for (slot, skill) in &wheel.whell_skills {
        if *slot >= 1 && *slot <= BAR_SLOTS as i32 {
            loads[(*slot - 1) as usize] = SkillData {
                skill_id: index
                    .row(skill.skill_config_id)
                    .map(|row| row.group)
                    .unwrap_or(0),
                skill_level: index
                    .row(skill.skill_config_id)
                    .map(|row| row.level)
                    .unwrap_or(0),
            };
        }
    }
    while loads.len() > 1 && loads.last().is_some_and(|skill| skill.skill_id == 0) {
        loads.pop();
    }
    loads
}

fn career_chain(data: &GameData, career: i32) -> Vec<i32> {
    let mut chain = Vec::new();
    let mut current = career;
    while current > 0 && chain.len() < 8 {
        chain.push(current);
        let Some(row) = data.row("JobConfig", i64::from(current)) else {
            break;
        };
        current = int(row, "_iParentId") as i32;
    }
    chain.reverse();
    chain
}

pub fn fresh(index: &SkillIndex, role: &RoleRow) -> DbSkillData {
    let normal_group = index.normal_group(role.career);
    let mut groups = Vec::new();
    if normal_group > 0 {
        groups.push(normal_group);
    }
    for group in index.tree(role.career) {
        if !groups.contains(group) {
            groups.push(*group);
        }
    }
    let mut state = DbSkillData {
        max_plan_count: PLAN_COUNT as i32,
        current_plan_index: 0,
        current_atk_skill_id: index.normal_attack(role.career),
        skill_list: groups.iter().copied().filter(|group| *group > 0).collect(),
        ..Default::default()
    };
    for plan_index in 0..PLAN_COUNT {
        let mut assignments = HashMap::new();
        for group in &groups {
            let level = if *group == normal_group {
                1
            } else {
                index.initial(role, *group)
            };
            assignments.insert(
                *group,
                SkillData {
                    skill_id: *group,
                    skill_level: level,
                },
            );
        }
        let mut plan = SkillPlan {
            is_unlock: true,
            skill_assigns: assignments,
            manual_load_skill: vec![SkillData::default()],
            auto_load_skill: vec![SkillData::default()],
            skill_queue: HashMap::from([(0, SkillData::default())]),
            ..Default::default()
        };
        let points = index.points(role, &plan.skill_assigns);
        plan.skill_points = points
            .into_iter()
            .map(|(rank, value)| (rank, value.max(0)))
            .collect();
        if plan_index == 0 {
            let wheel = index.wheel(role, &plan, &HashMap::new());
            plan.manual_load_skill = loads_from_wheel(index, &wheel);
            state.skill_wheel = Some(wheel.clone());
            state.origin_skill_wheel = Some(wheel);
        }
        state.skill_assign_plans.push(plan);
    }
    state
}

fn reconcile_loads(
    index: &SkillIndex,
    role: &RoleRow,
    plan: &mut SkillPlan,
    granted: &HashMap<i32, i32>,
) {
    for skill in plan
        .manual_load_skill
        .iter_mut()
        .chain(plan.auto_load_skill.iter_mut())
        .chain(plan.skill_queue.values_mut())
    {
        if skill.skill_id > 0 {
            let learned =
                index.learned_with_grants(role, &plan.skill_assigns, granted, skill.skill_id);
            if learned <= 0 {
                skill.skill_id = 0;
                skill.skill_level = 0;
            } else {
                skill.skill_level = skill.skill_level.clamp(1, learned);
            }
        }
    }
    plan.skill_queue.retain(|_, skill| skill.skill_id > 0);
    if plan.skill_queue.is_empty() {
        plan.skill_queue.insert(0, SkillData::default());
    }
    if plan.manual_load_skill.is_empty() {
        plan.manual_load_skill.push(SkillData::default());
    }
    if plan.auto_load_skill.is_empty() {
        plan.auto_load_skill.push(SkillData::default());
    }
}

pub fn normalize(
    index: &SkillIndex,
    role: &RoleRow,
    state: &mut DbSkillData,
    granted: &HashMap<i32, i32>,
) -> bool {
    let before = state.encode_to_vec();
    let fresh = fresh(index, role);
    state.max_plan_count = PLAN_COUNT as i32;
    if state.current_plan_index < 0 || state.current_plan_index as usize >= PLAN_COUNT {
        state.current_plan_index = 0;
    }
    while state.skill_assign_plans.len() > PLAN_COUNT {
        state.skill_assign_plans.pop();
    }
    while state.skill_assign_plans.len() < PLAN_COUNT {
        state
            .skill_assign_plans
            .push(fresh.skill_assign_plans[state.skill_assign_plans.len()].clone());
    }
    state.skill_list = fresh.skill_list.clone();
    state.current_atk_skill_id = fresh.current_atk_skill_id;
    for plan in &mut state.skill_assign_plans {
        for group in &state.skill_list {
            plan.skill_assigns
                .entry(*group)
                .or_insert_with(|| SkillData {
                    skill_id: *group,
                    skill_level: index.initial(role, *group),
                });
        }
        let points = index.points(role, &plan.skill_assigns);
        plan.skill_points = points
            .into_iter()
            .map(|(rank, value)| (rank, value.max(0)))
            .collect();
        reconcile_loads(index, role, plan, granted);
    }
    let selected = state.skill_assign_plans[state.current_plan_index as usize].clone();
    let wheel = index.wheel(role, &selected, granted);
    state.skill_wheel = Some(wheel.clone());
    state.origin_skill_wheel = Some(wheel);
    state.encode_to_vec() != before
}

/// The client-visible plans (`SkillService.Shown`): derived card grants are listed in the
/// selected plan and skill list only for this sync. The stored plans never learn them.
pub fn shown(
    index: &SkillIndex,
    role: &RoleRow,
    stored: &DbSkillData,
    granted: &HashMap<i32, i32>,
) -> DbSkillData {
    let mut state = stored.clone();
    let mut skill_list = stored.skill_list.clone();
    let mut groups = granted.keys().copied().collect::<Vec<_>>();
    groups.sort_unstable();
    for group in groups {
        if !skill_list.contains(&group) {
            skill_list.push(group);
        }
    }
    state.skill_list = skill_list;
    for plan in &mut state.skill_assign_plans {
        reconcile_loads(index, role, plan, granted);
    }
    if let Some(plan) = state
        .skill_assign_plans
        .get_mut(state.current_plan_index as usize)
    {
        for (&group, &level) in granted {
            let assigned = plan.skill_assigns.entry(group).or_default();
            assigned.skill_id = group;
            assigned.skill_level = assigned.skill_level.max(level);
        }
    }
    let Some(selected) = state
        .skill_assign_plans
        .get(state.current_plan_index as usize)
        .cloned()
    else {
        return state;
    };
    let wheel = index.wheel(role, &selected, granted);
    state.skill_wheel = Some(wheel.clone());
    state.origin_skill_wheel = Some(wheel);
    state
}

pub fn learned_level(
    index: &SkillIndex,
    role: &RoleRow,
    state: &DbSkillData,
    granted: &HashMap<i32, i32>,
    group: i32,
) -> i32 {
    let Some(plan) = state
        .skill_assign_plans
        .get(state.current_plan_index as usize)
    else {
        return 0;
    };
    index.learned_with_grants(role, &plan.skill_assigns, granted, group)
}

pub fn spent_points(index: &SkillIndex, role: &RoleRow, state: &DbSkillData) -> i32 {
    let Some(plan) = state
        .skill_assign_plans
        .get(state.current_plan_index as usize)
    else {
        return 0;
    };
    plan.skill_assigns
        .values()
        .map(|assigned| {
            assigned
                .skill_level
                .saturating_sub(index.initial(role, assigned.skill_id))
        })
        .sum()
}

pub fn learned_row_level(
    index: &SkillIndex,
    role: &RoleRow,
    state: &DbSkillData,
    granted: &HashMap<i32, i32>,
    row_id: i32,
) -> Option<i32> {
    let row = index.row(row_id)?;
    if row.basic_type == 0 {
        return Some(0);
    }
    let learned = learned_level(index, role, state, granted, row.group);
    (learned >= row.level).then_some(row.level)
}

pub fn update_plan(
    index: &SkillIndex,
    role: &RoleRow,
    state: &mut DbSkillData,
    req: &SkillGrowthSkillPlanUpdateReq,
) -> i32 {
    if req.plan < 0 || req.plan as usize >= PLAN_COUNT {
        return ERROR_PARAMETER;
    }
    let Some(plan) = state.skill_assign_plans.get_mut(req.plan as usize) else {
        return ERROR_PARAMETER;
    };
    if !plan.is_unlock {
        return ERROR_PARAMETER;
    }
    for (group, target) in &req.level_up_list {
        if !index.is_tree_group(role.career, *group) {
            return ERROR_SKILL_NOT_IN_TREE;
        }
        if target.skill_id != 0 && target.skill_id != *group {
            return ERROR_PARAMETER;
        }
        if target.skill_level < 0 || target.skill_level > index.max_level(*group) {
            return ERROR_SKILL_MAX_LEVEL;
        }
        let initial = index.initial(role, *group);
        if target.skill_level < initial {
            return ERROR_PARAMETER;
        }
        plan.skill_assigns.insert(
            *group,
            SkillData {
                skill_id: *group,
                skill_level: target.skill_level,
            },
        );
    }
    if index
        .points(role, &plan.skill_assigns)
        .values()
        .any(|value| *value < 0)
    {
        return ERROR_SKILL_POINTS_SHORT;
    }
    if !index.prerequisites_met(role, &plan.skill_assigns) {
        return ERROR_SKILL_PREREQUISITE;
    }
    let points = index.points(role, &plan.skill_assigns);
    plan.skill_points = points
        .into_iter()
        .map(|(rank, value)| (rank, value.max(0)))
        .collect();
    plan.skill_genre = 0;
    0
}

pub fn load_skill(
    index: &SkillIndex,
    role: &RoleRow,
    state: &mut DbSkillData,
    granted: &HashMap<i32, i32>,
    req: &SkillLoadReq,
) -> SkillLoadResp {
    let mut result = ERROR_PARAMETER;
    if req.socket_num < 0 || req.socket_num as usize >= BAR_SLOTS {
        return SkillLoadResp {
            result,
            is_manual: req.is_manual,
        };
    }
    let Some(plan) = state
        .skill_assign_plans
        .get_mut(state.current_plan_index as usize)
    else {
        return SkillLoadResp {
            result,
            is_manual: req.is_manual,
        };
    };
    let assignments = plan.skill_assigns.clone();
    let mut visible_plan = plan.clone();
    reconcile_loads(index, role, &mut visible_plan, granted);
    let initial_wheel = index.wheel(role, &visible_plan, granted);
    let mut visible_list = if req.is_manual {
        visible_plan.manual_load_skill.clone()
    } else {
        visible_plan.auto_load_skill.clone()
    };
    let list = if req.is_manual {
        &mut plan.manual_load_skill
    } else {
        &mut plan.auto_load_skill
    };
    if req.is_manual && visible_list.iter().all(|skill| skill.skill_id == 0) {
        let loads = loads_from_wheel(index, &initial_wheel);
        *list = loads.clone();
        visible_list = loads;
    }
    let group = req.info.as_ref().map(|info| info.skill_id).unwrap_or(0);
    let op =
        SkillLoadOperation::try_from(req.op_type).unwrap_or(SkillLoadOperation::SkillLoadOpNone);
    match op {
        SkillLoadOperation::SkillLoadOpUnload => {
            if req.socket_num as usize >= visible_list.len()
                || visible_list[req.socket_num as usize].skill_id != group
                || (req.is_manual
                    && visible_list
                        .iter()
                        .filter(|skill| skill.skill_id > 0)
                        .count()
                        <= 1)
            {
                return SkillLoadResp {
                    result,
                    is_manual: req.is_manual,
                };
            }
            list[req.socket_num as usize] = SkillData::default();
            result = 0;
        }
        SkillLoadOperation::SkillLoadOpLoad | SkillLoadOperation::SkillLoadOpReplace => {
            let Some(info) = req.info.as_ref() else {
                return SkillLoadResp {
                    result,
                    is_manual: req.is_manual,
                };
            };
            let learned = index.learned_with_grants(role, &assignments, granted, group);
            if group <= 0
                || learned <= 0
                || !index.active(group)
                || info.skill_level < 1
                || info.skill_level > learned
            {
                result = ERROR_SKILL_NOT_LEARNED;
            } else {
                if op == SkillLoadOperation::SkillLoadOpReplace {
                    let replace = req
                        .replace_info
                        .as_ref()
                        .map(|info| info.skill_id)
                        .unwrap_or(0);
                    if req.socket_num as usize >= visible_list.len()
                        || visible_list[req.socket_num as usize].skill_id != replace
                    {
                        return SkillLoadResp {
                            result,
                            is_manual: req.is_manual,
                        };
                    }
                }
                while list.len() <= req.socket_num as usize {
                    list.push(SkillData::default());
                }
                for skill in list.iter_mut() {
                    if skill.skill_id == group {
                        skill.skill_id = 0;
                        skill.skill_level = 0;
                    }
                }
                list[req.socket_num as usize] = *info;
                result = 0;
            }
        }
        SkillLoadOperation::SkillLoadOpNone => {}
    }
    if result == 0 {
        let mut selected = plan.clone();
        reconcile_loads(index, role, &mut selected, granted);
        let wheel = index.wheel(role, &selected, granted);
        state.skill_wheel = Some(wheel.clone());
        state.origin_skill_wheel = Some(wheel);
    }
    SkillLoadResp {
        result,
        is_manual: req.is_manual,
    }
}

pub fn switch_plan(
    state: &mut DbSkillData,
    req: &SwitchPlanReq,
    index: &SkillIndex,
    role: &RoleRow,
    granted: &HashMap<i32, i32>,
) -> SwitchPlanResp {
    if req.plan < 0 || req.plan as usize >= PLAN_COUNT {
        return SwitchPlanResp {
            result: ERROR_PARAMETER,
            plan: state.current_plan_index,
            flag: 0,
        };
    }
    state.current_plan_index = req.plan;
    let selected = state.skill_assign_plans[req.plan as usize].clone();
    let wheel = index.wheel(role, &selected, granted);
    state.skill_wheel = Some(wheel.clone());
    state.origin_skill_wheel = Some(wheel);
    SwitchPlanResp {
        result: 0,
        plan: req.plan,
        flag: 0,
    }
}

pub fn reset_plan(
    index: &SkillIndex,
    role: &RoleRow,
    state: &mut DbSkillData,
    granted: &HashMap<i32, i32>,
    req: &SkillResetReq,
) -> SkillResetResp {
    if req.plan < 0 || req.plan as usize >= PLAN_COUNT {
        return SkillResetResp {
            result: ERROR_PARAMETER,
            plan: req.plan,
        };
    }
    let Some(plan) = state.skill_assign_plans.get_mut(req.plan as usize) else {
        return SkillResetResp {
            result: ERROR_PARAMETER,
            plan: req.plan,
        };
    };
    for (group, assigned) in &mut plan.skill_assigns {
        *assigned = SkillData {
            skill_id: *group,
            skill_level: if *group == index.normal_group(role.career) {
                1
            } else {
                index.initial(role, *group)
            },
        };
    }
    plan.skill_genre = 0;
    let points = index.points(role, &plan.skill_assigns);
    plan.skill_points = points
        .into_iter()
        .map(|(rank, value)| (rank, value.max(0)))
        .collect();
    if req.plan == state.current_plan_index {
        let selected = plan.clone();
        let wheel = index.wheel(role, &selected, granted);
        state.skill_wheel = Some(wheel.clone());
        state.origin_skill_wheel = Some(wheel);
    }
    SkillResetResp {
        result: 0,
        plan: req.plan,
    }
}

pub fn rename_plan(
    state: &mut DbSkillData,
    req: &SkillPlanChangeNameReq,
) -> SkillPlanChangeNameResp {
    if req.plan < 0
        || req.plan as usize >= PLAN_COUNT
        || req.name.chars().count() > 8
        || req.name.trim().is_empty()
    {
        return SkillPlanChangeNameResp {
            result: ERROR_PARAMETER,
            plan: req.plan,
            name: String::new(),
        };
    }
    let Some(plan) = state.skill_assign_plans.get_mut(req.plan as usize) else {
        return SkillPlanChangeNameResp {
            result: ERROR_PARAMETER,
            plan: req.plan,
            name: String::new(),
        };
    };
    plan.name = req.name.clone();
    SkillPlanChangeNameResp {
        result: 0,
        plan: req.plan,
        name: req.name.clone(),
    }
}

pub fn queue_update(state: &mut DbSkillData, req: &SkillQueueUpdateReq) -> SkillQueueUpdateResp {
    if req.plan < 0 || req.plan as usize >= PLAN_COUNT {
        return SkillQueueUpdateResp {
            result: ERROR_PARAMETER,
            plan: req.plan,
        };
    }
    let Some(plan) = state.skill_assign_plans.get_mut(req.plan as usize) else {
        return SkillQueueUpdateResp {
            result: ERROR_PARAMETER,
            plan: req.plan,
        };
    };
    let op =
        SkillLoadOperation::try_from(req.op_type).unwrap_or(SkillLoadOperation::SkillLoadOpNone);
    match op {
        SkillLoadOperation::SkillLoadOpLoad | SkillLoadOperation::SkillLoadOpReplace => {
            if let Some(info) = &req.info {
                if info.skill_id > 0 {
                    plan.skill_queue.insert(req.queue_index, *info);
                }
            }
        }
        SkillLoadOperation::SkillLoadOpUnload => {
            plan.skill_queue.remove(&req.queue_index);
        }
        SkillLoadOperation::SkillLoadOpNone => {}
    }
    plan.skill_queue.retain(|_, skill| skill.skill_id > 0);
    if plan.skill_queue.is_empty() {
        plan.skill_queue.insert(0, SkillData::default());
    }
    SkillQueueUpdateResp {
        result: 0,
        plan: req.plan,
    }
}

pub fn switch_genre(_state: &mut DbSkillData, _req: &SkillSwitchGenreReq) -> SkillSwitchGenreResp {
    SkillSwitchGenreResp {
        result: ERROR_FEATURE_UNAVAILABLE,
    }
}

pub fn full_increment(state: &DbSkillData, version: i64) -> DbSkillDataIncrement {
    use db_skill_data_increment::{
        origin_skill_wheel_field_increment, skill_assign_plans_field_increment,
        skill_list_field_increment, skill_wheel_field_increment, OriginSkillWheelFieldIncrement,
        SkillAssignPlansFieldIncrement, SkillAssignPlansRepeatedOrigin, SkillListFieldIncrement,
        SkillListRepeatedOrigin, SkillWheelFieldIncrement,
    };
    DbSkillDataIncrement {
        version,
        sync_all_mark: true,
        max_plan_count: Some(state.max_plan_count),
        current_plan_index: Some(state.current_plan_index),
        skill_list: Some(SkillListFieldIncrement {
            value: Some(skill_list_field_increment::Value::All(
                SkillListRepeatedOrigin {
                    value: state.skill_list.clone(),
                },
            )),
        }),
        skill_assign_plans: Some(SkillAssignPlansFieldIncrement {
            value: Some(skill_assign_plans_field_increment::Value::All(
                SkillAssignPlansRepeatedOrigin {
                    value: state.skill_assign_plans.clone(),
                },
            )),
        }),
        current_atk_skill_id: Some(state.current_atk_skill_id),
        skill_wheel: state
            .skill_wheel
            .clone()
            .map(|wheel| SkillWheelFieldIncrement {
                value: Some(skill_wheel_field_increment::Value::All(wheel)),
            }),
        skill_cd_data: Some(state.skill_cd_data.clone()),
        origin_skill_wheel: state.origin_skill_wheel.clone().map(|wheel| {
            OriginSkillWheelFieldIncrement {
                value: Some(origin_skill_wheel_field_increment::Value::All(wheel)),
            }
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

    fn data() -> GameData {
        let root = std::env::temp_dir().join(format!(
            "ro3-skills-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        for (name, value) in [
            (
                "JobConfig",
                json!({"1000":{"_iID":1000,"_iJobRank":1,"_iParentId":0,"_kSkillNormalID":[1000001]}}),
            ),
            ("JobLvConfig", json!({"101":{"_iID":101,"_iSkillPoint":1}})),
            (
                "SkillConfig",
                json!({
                    "1000001":{"_iID":1000001,"_iSkillID":10000,"_iLevel":1,"_iMode":0,"_iMaxLevel":1,"_iBasicType":1,"_iIsNormalAtk":1},
                    "1000101":{"_iID":1000101,"_iSkillID":10001,"_iLevel":1,"_iMode":0,"_iMaxLevel":3,"_iBasicType":1,"_iInitialLevel":1},
                    "1000102":{"_iID":1000102,"_iSkillID":10001,"_iLevel":2,"_iMode":0,"_iMaxLevel":3,"_iBasicType":1,"_iInitialLevel":1,"_kPreSkillRequired":[[10000,1]]},
                    "1000201":{"_iID":1000201,"_iSkillID":10002,"_iLevel":1,"_iMode":0,"_iMaxLevel":2,"_iBasicType":1},
                    "1000202":{"_iID":1000202,"_iSkillID":10002,"_iLevel":2,"_iMode":0,"_iMaxLevel":2,"_iBasicType":1}
                }),
            ),
            (
                "SkillTreeConfig",
                json!({"1":{"_iID":1,"_iJob":1000,"_iX1":10001}}),
            ),
        ] {
            std::fs::write(
                root.join("config").join(format!("{name}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = GameData::load(&root);
        let _ = std::fs::remove_dir_all(root);
        data
    }

    fn role() -> RoleRow {
        RoleRow {
            id: 1,
            account: "a".into(),
            area: 1,
            name: "Hero".into(),
            sex: 1,
            career: 1000,
            level: 10,
            hair: 1,
            create_time: 0,
            last_login_time: 0,
            scene_entry: 1,
            pos_x: 0.0,
            pos_y: 0.0,
            pos_z: 0.0,
            face: 0.0,
            settings: None,
            exp: 0,
            job_level: 1,
            job_exp: 0,
            bonus_points: 0,
            stats: [1; 6],
            stat_plans: None,
            auto_decompose: None,
            power_record: None,
            equip_levels: None,
            card_plans: None,
            shop: None,
            season_talent: None,
            new_activity_info: None,
            daily_activity: None,
            stage_rewards: None,
            growth_class: None,
            skill_info: None,
            guild_id: 0,
        }
    }

    #[test]
    fn fresh_has_five_plans_points_and_normal_attack() {
        let data = data();
        let index = SkillIndex::new(&data);
        let role = role();
        let mut state = fresh(&index, &role);
        let granted = HashMap::new();
        assert_eq!(state.skill_assign_plans.len(), 5);
        assert_eq!(state.skill_list, vec![10000, 10001]);
        assert_eq!(state.skill_assign_plans[0].skill_points[&1], 1);
        assert_eq!(learned_level(&index, &role, &state, &granted, 10001), 1);
        normalize(&index, &role, &mut state, &granted);
        let once = state.clone();
        normalize(&index, &role, &mut state, &granted);
        assert_eq!(state, once);
    }

    #[test]
    fn learning_checks_points_caps_and_prerequisites() {
        let data = data();
        let index = SkillIndex::new(&data);
        let role = role();
        let mut state = fresh(&index, &role);
        let granted = HashMap::new();
        let mut req = SkillGrowthSkillPlanUpdateReq {
            plan: 0,
            level_up_list: HashMap::from([(
                10001,
                SkillData {
                    skill_id: 10001,
                    skill_level: 2,
                },
            )]),
        };
        assert_eq!(update_plan(&index, &role, &mut state, &req), 0);
        assert_eq!(learned_level(&index, &role, &state, &granted, 10001), 2);
        req.level_up_list.insert(
            10001,
            SkillData {
                skill_id: 10001,
                skill_level: 4,
            },
        );
        assert_eq!(
            update_plan(&index, &role, &mut state, &req),
            ERROR_SKILL_MAX_LEVEL
        );
        req.level_up_list.insert(
            10001,
            SkillData {
                skill_id: 10001,
                skill_level: 3,
            },
        );
        assert_eq!(
            update_plan(&index, &role, &mut state, &req),
            ERROR_SKILL_POINTS_SHORT
        );
    }

    #[test]
    fn skill_bar_load_remove_and_cast_admission() {
        let data = data();
        let index = SkillIndex::new(&data);
        let role = role();
        let mut state = fresh(&index, &role);
        let granted = HashMap::new();
        let req = SkillLoadReq {
            op_type: SkillLoadOperation::SkillLoadOpLoad as i32,
            is_manual: true,
            socket_num: 1,
            info: Some(SkillData {
                skill_id: 10001,
                skill_level: 1,
            }),
            replace_info: None,
        };
        assert_eq!(
            load_skill(&index, &role, &mut state, &granted, &req).result,
            0
        );
        assert_eq!(
            state.skill_assign_plans[0].manual_load_skill[1].skill_id,
            10001
        );
        assert_eq!(
            learned_row_level(&index, &role, &state, &granted, 1000101),
            Some(1)
        );
        assert_eq!(
            learned_row_level(&index, &role, &state, &granted, 1000102),
            None
        );
    }

    #[test]
    fn replacing_a_revoked_card_slot_uses_the_visible_bar() {
        let data = data();
        let index = SkillIndex::new(&data);
        let role = role();
        let granted = HashMap::from([(10_002, 2)]);
        let mut state = fresh(&index, &role);
        let load_card = SkillLoadReq {
            op_type: SkillLoadOperation::SkillLoadOpLoad as i32,
            is_manual: true,
            socket_num: 1,
            info: Some(SkillData {
                skill_id: 10_002,
                skill_level: 1,
            }),
            replace_info: None,
        };
        assert_eq!(
            load_skill(&index, &role, &mut state, &granted, &load_card).result,
            0
        );
        let visible = shown(&index, &role, &state, &HashMap::new());
        assert_eq!(
            visible.skill_assign_plans[0].manual_load_skill[1].skill_id,
            0
        );

        let replace = SkillLoadReq {
            op_type: SkillLoadOperation::SkillLoadOpReplace as i32,
            is_manual: true,
            socket_num: 1,
            info: Some(SkillData {
                skill_id: 10_001,
                skill_level: 1,
            }),
            replace_info: Some(SkillData::default()),
        };
        assert_eq!(
            load_skill(&index, &role, &mut state, &HashMap::new(), &replace).result,
            0
        );
        assert_eq!(
            state.skill_assign_plans[0].manual_load_skill[1].skill_id,
            10_001
        );
    }

    #[test]
    fn card_grants_survive_reconciliation_but_are_not_saved_as_learned_skills() {
        let data = data();
        let index = SkillIndex::new(&data);
        let role = role();
        let granted = HashMap::from([(10_002, 2)]);
        let mut state = fresh(&index, &role);
        for (is_manual, socket_num, level) in [(true, 1, 2), (false, 2, 1)] {
            let req = SkillLoadReq {
                op_type: SkillLoadOperation::SkillLoadOpLoad as i32,
                is_manual,
                socket_num,
                info: Some(SkillData {
                    skill_id: 10_002,
                    skill_level: level,
                }),
                replace_info: None,
            };
            assert_eq!(
                load_skill(&index, &role, &mut state, &granted, &req).result,
                0
            );
        }
        normalize(&index, &role, &mut state, &granted);
        let stored = state.clone();
        let plan = &stored.skill_assign_plans[0];
        assert_eq!(plan.manual_load_skill[1].skill_id, 10_002);
        assert_eq!(plan.auto_load_skill[2].skill_level, 1);
        assert!(!plan.skill_assigns.contains_key(&10_002));

        let visible = shown(&index, &role, &stored, &granted);
        assert!(visible.skill_list.contains(&10_002));
        assert_eq!(
            visible.skill_assign_plans[0].skill_assigns[&10_002].skill_level,
            2
        );
        assert_eq!(
            visible.skill_wheel.as_ref().unwrap().whell_skills[&2].skill_config_id,
            1000202
        );

        let revoked = shown(&index, &role, &stored, &HashMap::new());
        assert!(!revoked.skill_list.contains(&10_002));
        assert!(!revoked.skill_assign_plans[0]
            .skill_assigns
            .contains_key(&10_002));
        assert_eq!(
            revoked.skill_assign_plans[0].manual_load_skill[1].skill_id,
            0
        );
        assert_eq!(revoked.skill_assign_plans[0].auto_load_skill[2].skill_id, 0);
        assert_eq!(
            learned_row_level(&index, &role, &stored, &HashMap::new(), 1000201),
            None
        );

        normalize(&index, &role, &mut state, &HashMap::new());
        assert_eq!(state.skill_assign_plans[0].manual_load_skill[1].skill_id, 0);
        assert_eq!(state.skill_assign_plans[0].auto_load_skill[2].skill_id, 0);
    }
}
