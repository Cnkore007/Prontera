//! Pure role base-info, equipment, function-open, power, item, bag, and stat-plan helpers.

use super::*;

pub(crate) fn base_info(role: &RoleRow, account: &str, power: Option<&PowerUnit>) -> RoleBaseInfo {
    RoleBaseInfo {
        id: role.id,
        name: role.name.clone(),
        sex: role.sex,
        career: role.career,
        level: role.level,
        job_level: role.job_level,
        exp: role.exp,
        job_exp: role.job_exp,
        create_time: role.create_time,
        last_login_time: role.last_login_time,
        last_login_scene_line_num: 1,
        account: account.to_string(),
        born_area: role.area as i64,
        cur_power: power.cloned(),
        ..Default::default()
    }
}

/// 5066 as a full increment (`AutoSync.Full(RoleBaseInfo)`): every scalar the client mirrors.
pub(crate) fn role_base_info_increment(
    role: &RoleRow,
    power: &PowerSnapshot,
    version: i64,
) -> RoleBaseInfoIncrement {
    RoleBaseInfoIncrement {
        cur_power: Some(ro3_proto::romsg::role_base_info_increment::CurPowerFieldIncrement {
            value: Some(
                ro3_proto::romsg::role_base_info_increment::cur_power_field_increment::Value::All(
                    power.current,
                ),
            ),
        }),
        history_max_power: Some(
            ro3_proto::romsg::role_base_info_increment::HistoryMaxPowerFieldIncrement {
                value: Some(
                    ro3_proto::romsg::role_base_info_increment::history_max_power_field_increment::Value::All(
                        power.history,
                    ),
                ),
            },
        ),
        version,
        sync_all_mark: true,
        id: Some(role.id),
        name: Some(role.name.clone()),
        sex: Some(role.sex),
        career: Some(role.career),
        level: Some(role.level),
        flags1: Some(0),
        job_level: Some(role.job_level),
        exp: Some(role.exp),
        job_exp: Some(role.job_exp),
        vip_level: Some(0),
        last_friend_recommend_time: Some(0),
        create_time: Some(role.create_time),
        last_login_time: Some(role.last_login_time),
        last_logout_time: Some(0),
        last_login_scene_hash: Some(0),
        last_login_scene_line_num: Some(1),
        login_day_cumulative_num: Some(0),
        achievement_level: Some(0),
        account: Some(String::new()),
        account_nick: Some(String::new()),
        last_atk_player_time: Some(0),
        born_area: Some(role.area as i64),
        patch_version: Some(0),
        excuted_patch: Some(false),
        country: Some(String::new()),
        ..Default::default()
    }
}

/// `EquipPosType` (`ItemConfig._iEquipPart`) → the grids a piece may go to
/// (`CharacterInventoryService.GridsFor`): a one-handed weapon (2) also takes the off-hand
/// grid of a career that wields two, grid 7/8 hold either accessory.
pub(crate) fn equip_grids(part: i32, dual_wield: bool) -> &'static [i32] {
    match part {
        1 => &[1],
        2 if dual_wield => &[1, 2],
        2 => &[1],
        3 => &[2],
        4 => &[3],
        5 => &[4],
        6 => &[5],
        7 => &[6, 7],
        8 => &[8],
        9 => &[9],
        10 => &[10],
        _ => &[],
    }
}

/// A career wields two weapons when its `JobConfig._kWeaponForm` names DoubleHand (3) and
/// not SingleHand (1) (`CharacterInventoryService.DualWields`).
pub(crate) fn dual_wields(data: &ro3_data::GameData, career: i32) -> bool {
    data.row("JobConfig", i64::from(career))
        .map(|row| {
            let forms = ro3_data::numbers(row, "_kWeaponForm");
            forms.iter().any(|form| *form as i32 == 3)
                && !forms.iter().any(|form| *form as i32 == 1)
        })
        .unwrap_or(false)
}

pub(crate) fn strengthen_plan(
    data: &ro3_data::GameData,
    levels: &ro3_db::EquipLevels,
    grid: i32,
    steps: i32,
    role_level: i32,
) -> Result<(ro3_db::EquipLevels, Vec<(i32, i64)>), i32> {
    let steps = steps.clamp(1, 5);
    let level = levels.strength.get(&grid).copied().unwrap_or(0);
    let mut costs = Vec::new();
    for next in level + 1..=level + steps {
        let Some(row) = strengthen_row(data, grid, next) else {
            return Err(ERROR_STRENGTHEN_PARAMETER);
        };
        if ro3_data::int(row, "_iLev") > i64::from(role_level) {
            return Err(ERROR_STRENGTHEN_PARAMETER);
        }
        costs.extend(config_costs(row, "_kDeplete"));
    }
    let mut next_levels = levels.clone();
    next_levels.strength.insert(grid, level + steps);
    Ok((next_levels, costs))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RefinePlan {
    pub(crate) levels: ro3_db::EquipLevels,
    pub(crate) costs: Vec<(i32, i64)>,
    pub(crate) success: bool,
    pub(crate) protect: bool,
    pub(crate) bonus: i64,
}

pub(crate) fn refine_plan(
    data: &ro3_data::GameData,
    levels: &ro3_db::EquipLevels,
    grid: i32,
    role_level: i32,
    extras: &[RefineItemHelperStruct],
    success_roll: i32,
    demote_roll: i32,
) -> Result<RefinePlan, i32> {
    let level = levels.refine.get(&grid).copied().unwrap_or(0);
    let luck = levels.luck.get(&grid).copied().unwrap_or(0);
    let Some(row) = refine_row(data, grid, level + 1) else {
        return Err(ERROR_REFINE_PARAMETER);
    };
    if ro3_data::int(row, "_iLev") > i64::from(role_level) {
        return Err(ERROR_REFINE_PARAMETER);
    }
    let guard = ro3_data::numbers(row, "_kBlessingDeplete01");
    let lucky = ro3_data::numbers(row, "_kBlessingDeplete02");
    let mut costs = config_costs(row, "_kDeplete");
    let mut protect = false;
    let mut bonus = 0_i64;
    for extra in extras {
        if guard.len() >= 2
            && i64::from(extra.item_entry) == guard[0] as i64
            && i64::from(extra.item_count) == guard[1] as i64
        {
            protect = true;
        } else if lucky.len() >= 3
            && i64::from(extra.item_entry) == lucky[0] as i64
            && i64::from(extra.item_count) == lucky[1] as i64
        {
            bonus = lucky[2] as i64;
            protect = true;
        } else {
            return Err(ERROR_REFINE_PARAMETER);
        }
        costs.push((extra.item_entry, i64::from(extra.item_count)));
    }
    let chance = ro3_data::int(row, "_iSuccess")
        .saturating_add(i64::from(luck))
        .saturating_add(bonus);
    let success = i64::from(success_roll) < chance;
    let mut next_levels = levels.clone();
    if success {
        next_levels.refine.insert(grid, level + 1);
        next_levels.luck.remove(&grid);
    } else if level != 0
        && !refine_row(data, grid, level)
            .is_some_and(|current| ro3_data::int(current, "_iSafeLev") != 0)
    {
        next_levels.luck.insert(
            grid,
            luck.saturating_add(ro3_data::int(row, "_iSuccessNum") as i32),
        );
        if !protect && i64::from(demote_roll) < ro3_data::int(row, "_iDemote") {
            next_levels.refine.insert(grid, level - 1);
        }
    }
    Ok(RefinePlan {
        levels: next_levels,
        costs,
        success,
        protect,
        bonus,
    })
}

pub(crate) fn config_costs(row: &serde_json::Value, field: &str) -> Vec<(i32, i64)> {
    ro3_data::pairs(row, field)
        .into_iter()
        .map(|(entry, count)| (entry as i32, count as i64))
        .collect()
}

/// The first grid/level row, matching `CharacterInventoryService.LevelRow`.
pub(crate) fn equipment_level_row<'a>(
    data: &'a ro3_data::GameData,
    table: &str,
    level_field: &str,
    grid: i32,
    level: i32,
) -> Option<&'a serde_json::Value> {
    data.table(table).values().find(|row| {
        ro3_data::int(row, "_iEquipType") as i32 == grid
            && ro3_data::int(row, level_field) as i32 == level
    })
}

pub(crate) fn strengthen_row(
    data: &ro3_data::GameData,
    grid: i32,
    level: i32,
) -> Option<&serde_json::Value> {
    equipment_level_row(data, "StrengthenTable", "_iStrengthenInterval", grid, level)
}

pub(crate) fn refine_row(
    data: &ro3_data::GameData,
    grid: i32,
    level: i32,
) -> Option<&serde_json::Value> {
    equipment_level_row(data, "RefiningTable", "_iRefiningInterval", grid, level)
}

/// Worn grids 1..7; a two-handed weapon in grid 1 also activates grid 2.
pub(crate) fn worn_grids(
    data: &ro3_data::GameData,
    items: &[ItemRow],
) -> std::collections::BTreeSet<i32> {
    let worn: Vec<&ItemRow> = items
        .iter()
        .filter(|item| item.pack == 2 && (1..=7).contains(&item.grid))
        .collect();
    let mut grids: std::collections::BTreeSet<i32> = worn.iter().map(|item| item.grid).collect();
    if worn.iter().any(|item| {
        item.grid == 1
            && data
                .row("ItemConfig", i64::from(item.entry))
                .is_some_and(|row| ro3_data::int(row, "_iEquipPart") == 1)
    }) {
        grids.insert(2);
    }
    grids
}

/// Highest resonance row whose `_kRequest [worn grids, level]` is satisfied.
pub(crate) fn resonance_row<'a>(
    data: &'a ro3_data::GameData,
    table: &str,
    items: &[ItemRow],
    levels: &ro3_db::EquipLevels,
) -> Option<(&'a serde_json::Value, i32)> {
    let strength = table == "StrengthenEffectTable";
    let grids = worn_grids(data, items);
    let mut best = None;
    for row in data.table(table).values() {
        let request = ro3_data::numbers(row, "_kRequest");
        if request.len() < 2 {
            continue;
        }
        let (needed, level) = (request[0], request[1]);
        if needed < 0.0 || level < 0.0 {
            continue;
        }
        let count = grids
            .iter()
            .filter(|&&grid| {
                let current = if strength {
                    levels.strength.get(&grid)
                } else {
                    levels.refine.get(&grid)
                }
                .copied()
                .unwrap_or(0) as f64;
                current >= level
            })
            .count() as f64;
        if count >= needed {
            let effect = ro3_data::int(row, "_iEffectLev") as i32;
            if best.is_none_or(|(best_effect, _)| effect > best_effect) {
                best = Some((effect, row));
            }
        }
    }
    best.map(|(effect, row)| (row, effect))
}

/// Grid `_kAttr` totals and reached resonance `_kEffect` rows (`CharacterStatsService`).
pub(crate) fn equipment_progression_attributes(
    data: &ro3_data::GameData,
    items: &[ItemRow],
    levels: &ro3_db::EquipLevels,
) -> Vec<(i64, f64)> {
    let mut attributes = Vec::new();
    for grid in worn_grids(data, items) {
        for row in [
            strengthen_row(data, grid, levels.strength.get(&grid).copied().unwrap_or(0)),
            refine_row(data, grid, levels.refine.get(&grid).copied().unwrap_or(0)),
        ]
        .into_iter()
        .flatten()
        {
            attributes.extend(ro3_data::pairs(row, "_kAttr"));
        }
    }
    for table in ["StrengthenEffectTable", "RefiningEffectTable"] {
        if let Some((row, _)) = resonance_row(data, table, items, levels) {
            attributes.extend(ro3_data::pairs(row, "_kEffect"));
        }
    }
    attributes
}

/// Per-grid table power plus the reached resonance row's power (`PowerService`).
pub(crate) fn equipment_progression_power(
    data: &ro3_data::GameData,
    levels: &ro3_db::EquipLevels,
    resonance_items: &[ItemRow],
    grids: std::collections::BTreeSet<i32>,
) -> (i64, i64) {
    let score =
        |table, effect_table, level_field, values: &std::collections::BTreeMap<i32, i32>| {
            let mut total = 0_i64;
            for grid in &grids {
                if let Some(row) = equipment_level_row(
                    data,
                    table,
                    level_field,
                    *grid,
                    values.get(grid).copied().unwrap_or(0),
                ) {
                    total = total.saturating_add(ro3_data::int(row, "_iPower"));
                }
            }
            if let Some((row, _)) = resonance_row(data, effect_table, resonance_items, levels) {
                total = total.saturating_add(ro3_data::int(row, "_iPower"));
            }
            total
        };
    (
        score(
            "StrengthenTable",
            "StrengthenEffectTable",
            "_iStrengthenInterval",
            &levels.strength,
        ),
        score(
            "RefiningTable",
            "RefiningEffectTable",
            "_iRefiningInterval",
            &levels.refine,
        ),
    )
}

/// The raw attributes worn equipment and active socketed cards add
/// (`CharacterStatsService.AddOwnAttributes` and `AddCards`). All stat-sheet readers use
/// this one contribution path so cards cannot be omitted by a new caller.
pub(crate) fn equipment_and_card_attributes(
    data: &ro3_data::GameData,
    career: i32,
    items: &[ItemRow],
) -> Vec<(i64, f64)> {
    let mut attributes = equipment_attributes(data, items);
    attributes.extend(cards::attributes(data, career, items));
    attributes
}

/// The raw attributes worn equipment adds (`CharacterStatsService.AddOwnAttributes`):
/// rolled base stats (itemInfos 30..49/60..79) replace `_kBasicAttribute` when present, and
/// each paired entry (100..119/140..159) contributes its stored value.
pub(crate) fn equipment_attributes(
    data: &ro3_data::GameData,
    items: &[ItemRow],
) -> Vec<(i64, f64)> {
    let mut attributes = Vec::new();
    for item in items.iter().filter(|item| item.grid > 0) {
        let Some(row) = data.row("ItemConfig", i64::from(item.entry)) else {
            continue;
        };
        let equip_id = ro3_data::int(row, "_iEquipId");
        if equip_id <= 0 {
            continue;
        }
        if let Some(equip) = data.row("EquipConfig", equip_id) {
            if !item.attrs.contains_key(&30) {
                attributes.extend(ro3_data::pairs(equip, "_kBasicAttribute"));
            } else {
                for slot in 0..20 {
                    let Some(id) = item.attrs.get(&(30 + slot)) else {
                        break;
                    };
                    attributes.push((
                        *id,
                        item.attrs.get(&(60 + slot)).copied().unwrap_or(0) as f64,
                    ));
                }
            }
        }
        for slot in 0..20 {
            let (Some(id), Some(value)) =
                (item.attrs.get(&(100 + slot)), item.attrs.get(&(140 + slot)))
            else {
                break;
            };
            attributes.push((*id, *value as f64));
        }
        for installed in item.enchantments.values() {
            attributes.extend(
                installed
                    .attr
                    .iter()
                    .map(|(&id, &value)| (i64::from(id), value as f64)),
            );
        }
    }
    attributes
}

pub(crate) fn pick_dungeon_groups(sizes: &[usize], quantity: usize) -> Option<Vec<usize>> {
    if !(1..=5).contains(&quantity) {
        return None;
    }
    let mut ways: Vec<Option<Vec<usize>>> = vec![None; quantity + 1];
    ways[0] = Some(Vec::new());
    for (index, size) in sizes.iter().copied().enumerate() {
        if size == 0 || size > quantity {
            continue;
        }
        for count in (0..=quantity - size).rev() {
            if ways[count + size].is_none() {
                if let Some(mut picked) = ways[count].clone() {
                    picked.push(index);
                    ways[count + size] = Some(picked);
                }
            }
        }
    }
    ways[quantity].clone()
}

/// An empty task dataset means no quests are loaded, so quest-gated client
/// functions stay in the same permissive state as a missing task book. A real
/// running/delivered task dataset keeps its strict gates.
pub(crate) fn function_task_book(
    book: Option<&ro3_proto::romsg::DbTaskInfo>,
) -> Option<&ro3_proto::romsg::DbTaskInfo> {
    book.filter(|book| !book.infos.is_empty() || !book.complete_task_num.is_empty())
}

/// 5056 as a full increment. Only open functions are present (`FunctionService.Build`).
pub(crate) fn function_increment(
    context: &FunctionContext<'_>,
    version: i64,
) -> FunctionOpenInfoIncrement {
    let mut increment = FunctionOpenInfoIncrement {
        version,
        sync_all_mark: true,
        ..Default::default()
    };
    for row in context.data.table("FunctionConfig").values() {
        let id = ro3_data::int(row, "_iID");
        // To-Do/Dodo wait for the daily-login sync. There is no daily activity owner yet.
        if id > 0 && !matches!(id, 25 | 5902) && function_open(context, id, 0) {
            increment.function_open_infos.insert(
                id,
                ro3_proto::romsg::function_open_info_increment::FunctionOpenInfosFieldIncrement {
                    value: Some(
                        ro3_proto::romsg::function_open_info_increment::function_open_infos_field_increment::Value::All(true),
                    ),
                },
            );
        }
    }
    increment
}

/// A function without a FunctionConfig row is ungated, as in upstream. A depth bound keeps
/// malformed parent-function cycles from recursing forever.
pub(crate) fn function_open(context: &FunctionContext<'_>, id: i64, depth: u8) -> bool {
    if depth >= 32 {
        return false;
    }
    // Season talents still require their skill/talent owners; delivered quests alone
    // must not open this composite feature.
    if id == 1003 {
        return talents::available_for(context);
    }
    context
        .data
        .row("FunctionConfig", id)
        .is_none_or(|row| function_condition(context, ro3_data::int(row, "_kOpenCondition"), depth))
}

/// One LC_ConditionList: every sub-condition must hold; `m_bInverse` negates its result.
/// Conditions owned by unported task/tower/life/guild/activity systems fail closed.
pub(crate) fn function_condition(
    context: &FunctionContext<'_>,
    condition_id: i64,
    depth: u8,
) -> bool {
    if condition_id == 0 {
        return true;
    }
    let Some(condition) = context.data.row("LC_ConditionList", condition_id) else {
        return false;
    };
    let Some(subs) = condition
        .get("m_kSubConditionList")
        .and_then(serde_json::Value::as_array)
    else {
        return true;
    };
    for sub in subs {
        let Some(values) = sub
            .get("m_kData")
            .and_then(serde_json::Value::as_array)
            .filter(|values| !values.is_empty())
        else {
            continue;
        };
        let kind = values.first().and_then(ro3_data::number).unwrap_or(0.0) as i64;
        let param = values.get(1).and_then(ro3_data::number).unwrap_or(0.0) as i64;
        let open = match kind {
            1002 => context.role.level as i64 >= param,
            1019 => {
                context
                    .data
                    .row("JobConfig", i64::from(context.role.career))
                    .map_or(1, |row| ro3_data::int(row, "_iJobRank"))
                    >= param
            }
            3030 => context.now_secs as i128 >= context.server_start_secs as i128 + param as i128,
            3031 => server_open_day(context.server_start_secs, context.now_secs) >= param,
            1101 => tasks::is_running(context.task_book, param),
            4004 => tasks::is_delivered(context.task_book, param),
            1020 if values.len() >= 3 => {
                let need = values[2].as_f64().unwrap_or(0.0) as i64;
                function_item_count(context, param) >= need
            }
            1100 => param != condition_id && function_open(context, param, depth + 1),
            _ => false,
        };
        let inverse = sub
            .get("m_bInverse")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if open == inverse {
            return false;
        }
    }
    true
}

pub(crate) fn server_open_day(start_secs: u64, now_secs: u64) -> i64 {
    ro3_data::GameData::server_day(start_secs, now_secs)
}

/// `CharacterInventoryService.CountOf`: currency balances, or grid-0 item stacks (not worn).
pub(crate) fn function_item_count(context: &FunctionContext<'_>, entry: i64) -> i64 {
    if context
        .data
        .row("ItemConfig", entry)
        .is_some_and(|row| ro3_data::int(row, "_iType") == 1)
    {
        return context
            .currency
            .iter()
            .find(|(id, _)| i64::from(*id) == entry)
            .map_or(0, |(_, amount)| *amount);
    }
    context
        .items
        .iter()
        .filter(|item| item.grid == 0 && i64::from(item.entry) == entry)
        .fold(0_i64, |total, item| {
            total.saturating_add(i64::from(item.stack))
        })
}

pub(crate) fn power_unit(normal: i64) -> PowerUnit {
    PowerUnit {
        normal_power: normal,
        ..Default::default()
    }
}

pub(crate) fn power_total(unit: &PowerUnit) -> i64 {
    unit.normal_power.saturating_add(unit.season_power)
}

/// `PowerService.StatPoints`: allocated STR..LUK (value - 1), weighted and rounded up.
pub(crate) fn stat_point_power(data: &ro3_data::GameData, stats: [i32; 6]) -> i64 {
    let mut score = 0.0_f64;
    for (index, value) in stats.into_iter().take(6).enumerate() {
        let weight = data
            .row("AttributeConfig", index as i64 + 1)
            .and_then(|row| row.get("_iPower"))
            .and_then(ro3_data::number)
            .unwrap_or(0.0);
        score += (value - 1).max(0) as f64 * weight;
    }
    (score - 1e-9).ceil().max(0.0) as i64
}

/// Worn equipment rating/rank plus per-instance enchant power (`PowerService.EquipRank`).
pub(crate) fn equipment_rank_power(data: &ro3_data::GameData, items: &[ItemRow]) -> (i64, i64) {
    let worn: Vec<_> = items
        .iter()
        .filter(|item| item.pack == 2 && (1..=7).contains(&item.grid))
        .collect();
    equipment_rank_power_at(data, &worn)
}

/// Rank over the supplied equipped copies; saved plans deliberately do not require pack 2.
pub(crate) fn equipment_rank_power_at(data: &ro3_data::GameData, items: &[&ItemRow]) -> (i64, i64) {
    let mut equip_power = 0_i64;
    let mut enchant_normal = 0_i64;
    let mut enchant_season = 0_i64;
    for item in items.iter().filter(|item| (1..=7).contains(&item.grid)) {
        equip_power = equip_power.saturating_add(equipment_rating(data, item));
        if let Some(row) = data.row("ItemConfig", i64::from(item.entry)) {
            let equip_id = ro3_data::int(row, "_iEquipId");
            if equip_id > 0 {
                if let Some(equip) = data.row("EquipConfig", equip_id) {
                    equip_power = equip_power.saturating_add(ro3_data::int(equip, "_iPower"));
                }
            }
        }
        for id in item.enchantments.keys() {
            if let Some(row) = data.row("Enchantment", i64::from(*id)) {
                enchant_normal = enchant_normal.saturating_add(ro3_data::int(row, "_iPower"));
                enchant_season = enchant_season.saturating_add(ro3_data::int(row, "_iSeasonPower"));
            }
        }
    }
    (equip_power.saturating_add(enchant_normal), enchant_season)
}

/// A saved set's rank/enchant and grid progression power (`PowerService.EquipPlan`).
pub(crate) fn equipment_plan_power(
    data: &ro3_data::GameData,
    items: &[ItemRow],
    levels: &ro3_db::EquipLevels,
    plan: &DbEquipPlan,
) -> PowerUnit {
    let mut placed = Vec::new();
    for (&grid, &guid) in &plan.items_equip_grid {
        if guid == 0 || !(1..=7).contains(&grid) {
            continue;
        }
        let Some(item) = items.iter().find(|item| item.guid == guid) else {
            continue;
        };
        if grid == 2
            && plan.items_equip_grid.get(&1) == Some(&guid)
            && item_part(data, item.entry) == 1
        {
            continue;
        }
        let mut item = item.clone();
        item.grid = grid;
        placed.push(item);
    }
    let (mut normal, season) = equipment_rank_power_at(data, &placed.iter().collect::<Vec<_>>());
    let grids = placed.iter().map(|item| item.grid).collect();
    let (strengthen, refine) = equipment_progression_power(data, levels, items, grids);
    normal = normal.saturating_add(strengthen).saturating_add(refine);
    PowerUnit {
        normal_power: normal,
        season_power: season,
    }
}

/// The currently ported `PowerService.Compute` terms: base level, allocated stat points,
/// worn equipment rank and grid strengthen/refine progression. Other owners publish zero.
pub(crate) fn compute_power(
    data: &ro3_data::GameData,
    role: &RoleRow,
    items: &[ItemRow],
    levels: &ro3_db::EquipLevels,
    growth: &ro3_db::CharacterGrowthState,
    paragon_open: bool,
) -> PowerSnapshot {
    let stat_power = stat_point_power(data, role.stats);
    let (equip_power, enchant_season) = equipment_rank_power(data, items);
    let (strengthen_power, refine_power) =
        equipment_progression_power(data, levels, items, worn_grids(data, items));
    let card_power = cards::power(data, items);
    let package = PlayerPowerPackage {
        level_up_add_point_score: Some(power_unit(stat_power)),
        equip_rank_score: Some(PowerUnit {
            normal_power: equip_power,
            season_power: enchant_season,
        }),
        equip_strengthen_score: Some(power_unit(strengthen_power)),
        equip_refine_score: Some(power_unit(refine_power)),
        // No client config or reader defines a card set bonus (`PowerService.Compute`).
        card_suit_score: Some(power_unit(0)),
        card_fill_in_equip_score: Some(power_unit(card_power)),
        totem_score: Some(power_unit(character_growth::totem_power(
            data, items, growth,
        ))),
        emblem_score: Some(power_unit(character_growth::emblem_power(
            data, items, growth,
        ))),
        ..Default::default()
    };
    let base = data
        .row("BaseLvConfig", i64::from(role.level))
        .map_or(0, |row| ro3_data::int(row, "_iPower"));
    let current = PowerUnit {
        normal_power: base
            .saturating_add(stat_power)
            .saturating_add(equip_power)
            .saturating_add(strengthen_power)
            .saturating_add(refine_power)
            .saturating_add(card_power),
        season_power: enchant_season.saturating_add(if paragon_open {
            character_growth::paragon_power_public(data, growth)
        } else {
            0
        }),
    };
    let history = decode_power_history(role.power_record.as_deref()).unwrap_or(current);
    let history = if power_total(&current) > power_total(&history) {
        current
    } else {
        history
    };
    PowerSnapshot {
        current,
        history,
        package,
    }
}

pub(crate) fn encode_power_record(snapshot: &PowerSnapshot) -> Vec<u8> {
    [
        snapshot.current.normal_power,
        snapshot.current.season_power,
        snapshot.history.normal_power,
        snapshot.history.season_power,
    ]
    .into_iter()
    .flat_map(i64::to_be_bytes)
    .collect()
}

pub(crate) fn decode_power_history(bytes: Option<&[u8]>) -> Option<PowerUnit> {
    let bytes = bytes?;
    if bytes.len() != 32 {
        return None;
    }
    Some(PowerUnit {
        normal_power: i64::from_be_bytes(bytes[16..24].try_into().ok()?),
        season_power: i64::from_be_bytes(bytes[24..32].try_into().ok()?),
    })
}

/// 5007 as a full increment (`BuildEquip`): every worn item keyed by guid and the active
/// plan's grid → guid map, plus grid progression and reached refine resonance.
pub(crate) fn equip_increment(
    data: &ro3_data::GameData,
    items: &[ItemRow],
    levels: &ro3_db::EquipLevels,
    plan: i32,
    version: i64,
) -> DbEquipInfoIncrement {
    let mut increment = DbEquipInfoIncrement {
        version,
        sync_all_mark: true,
        current_equip_plan: Some(plan),
        inited: Some(levels.inited || levels.equip_plans.is_empty()),
        ..Default::default()
    };
    let make_grid = |index: i32, saved: Option<&ro3_db::EquipPlan>| {
        let mut grid: DbEquipPlan = saved
            .map(|saved| DbEquipPlan {
                items_equip_grid: saved
                    .items_equip_grid
                    .iter()
                    .map(|(&grid, &guid)| (grid, guid))
                    .collect(),
                plan_name: saved.plan_name.clone(),
                ..Default::default()
            })
            .unwrap_or_default();
        if index == plan && grid.plan_name.is_empty() {
            grid = DbEquipPlan::default();
            for item in items.iter().filter(|item| item.grid > 0) {
                grid.items_equip_grid.insert(item.grid, item.guid);
                if item.grid == 1 && item_part(data, item.entry) == 1 {
                    grid.items_equip_grid.insert(2, item.guid);
                }
            }
        }
        grid.power = Some(equipment_plan_power(data, items, levels, &grid));
        grid
    };
    for (&index, saved) in &levels.equip_plans {
        let grid = make_grid(index, Some(saved));
        increment.equip_plans.insert(
            index,
            db_equip_info_increment::EquipPlansFieldIncrement {
                value: Some(db_equip_info_increment::equip_plans_field_increment::Value::All(grid)),
            },
        );
    }
    increment.equip_plans.entry(plan).or_insert_with(|| {
        let grid = make_grid(plan, None);
        db_equip_info_increment::EquipPlansFieldIncrement {
            value: Some(db_equip_info_increment::equip_plans_field_increment::Value::All(grid)),
        }
    });
    for item in items.iter().filter(|item| item.grid > 0) {
        increment.items.insert(
            item.guid,
            db_equip_info_increment::ItemsFieldIncrement {
                value: Some(db_equip_info_increment::items_field_increment::Value::All(
                    item_base_info(data, item),
                )),
            },
        );
    }
    for grid in 1..=7 {
        increment.items_refine.insert(
            grid,
            db_equip_info_increment::ItemsRefineFieldIncrement {
                value: Some(
                    db_equip_info_increment::items_refine_field_increment::Value::All(
                        levels.refine.get(&grid).copied().unwrap_or(0),
                    ),
                ),
            },
        );
        increment.items_strength.insert(
            grid,
            db_equip_info_increment::ItemsStrengthFieldIncrement {
                value: Some(
                    db_equip_info_increment::items_strength_field_increment::Value::All(
                        levels.strength.get(&grid).copied().unwrap_or(0),
                    ),
                ),
            },
        );
        let luck = levels.luck.get(&grid).copied().unwrap_or(0);
        if luck > 0 {
            increment.refine_lucky_add.insert(
                grid,
                db_equip_info_increment::RefineLuckyAddFieldIncrement {
                    value: Some(
                        db_equip_info_increment::refine_lucky_add_field_increment::Value::All(luck),
                    ),
                },
            );
        }
    }
    increment.refine_effect_lv = Some(
        resonance_row(data, "RefiningEffectTable", items, levels).map_or(0, |(_, effect)| effect),
    );
    for (&recipe_id, counter) in &levels.craft_info {
        increment.craft_info.insert(
            recipe_id,
            db_equip_info_increment::CraftInfoFieldIncrement {
                value: Some(
                    db_equip_info_increment::craft_info_field_increment::Value::All(
                        ro3_proto::romsg::DbEquipCraftInfo {
                            rank: counter.rank,
                            equip_type: counter.equip_type,
                            orange_guarantee: counter.orange_guarantee,
                            red_guarantee: counter.red_guarantee,
                            craft_count: counter.craft_count,
                        },
                    ),
                ),
            },
        );
    }
    for (&rank, &count) in &levels.craft_rank_count {
        increment.craft_rank_count.insert(
            i64::from(rank),
            db_equip_info_increment::CraftRankCountFieldIncrement {
                value: Some(
                    db_equip_info_increment::craft_rank_count_field_increment::Value::All(count),
                ),
            },
        );
    }
    increment
}

/// `_kCDGroup[0]`: the shared cooldown group of an `ItemConfig` row (0 without one).
pub(crate) fn item_cd_group(row: &serde_json::Value) -> i32 {
    ro3_data::numbers(row, "_kCDGroup")
        .first()
        .map_or(0, |group| *group as i32)
}

/// The end times of a use's item cooldown (`_iCD`) and shared-group cooldown
/// (`_kCDGroup[1]`), in ms; 0 for a cooldown the row does not name.
pub(crate) fn item_cooldowns(row: &serde_json::Value, group: i32, now: u64) -> (i64, i64) {
    let item_cd = ro3_data::int(row, "_iCD").max(0);
    let share = if group > 0 {
        ro3_data::numbers(row, "_kCDGroup")
            .get(1)
            .map_or(0, |value| *value as i64)
            .max(0)
    } else {
        0
    };
    (
        if item_cd > 0 {
            (now + item_cd as u64) as i64
        } else {
            0
        },
        if share > 0 {
            (now + share as u64) as i64
        } else {
            0
        },
    )
}

/// The refusals of a 31323 use before its effects run (`ItemUseCoreAsync` and
/// `ItemRuleError`): count bounds, the item and its row, `_iGroupUse`, life state,
/// cooldowns and the level/job/sex needs.
pub(crate) fn item_use_check(
    data: &ro3_data::GameData,
    role: &RoleInWorld,
    req: &ItemUseReq,
    now: u64,
) -> i32 {
    if req.item_count <= 0 || req.item_count > 999 {
        return ERROR_PARAMETER;
    }
    let Some(item) = role.items.iter().find(|item| item.guid == req.item_guid) else {
        return ERROR_ITEM_MISSING;
    };
    if item.stack < req.item_count {
        return ERROR_ITEMS_SHORT;
    }
    let Some(row) = data.row("ItemConfig", i64::from(item.entry)) else {
        return ERROR_ITEM_NO_CONFIG;
    };
    if req.item_count > 1 && ro3_data::int(row, "_iGroupUse") == 0 && !life_forge::is_life_item(row)
    {
        return ERROR_PARAMETER;
    }
    if role.dead {
        return ERROR_USE_WHILE_DEAD;
    }
    if role.control.forbidden & forbidden_mask(12) != 0 {
        return ERROR_ITEM_USE_FORBIDDEN;
    }
    let group = item_cd_group(row);
    if role.item_cds.get(&item.entry).is_some_and(|end| *end > now)
        || group > 0
            && role
                .item_group_cds
                .get(&group)
                .is_some_and(|end| *end > now)
    {
        return ERROR_COOLDOWN;
    }
    if i64::from(role.row.level) < ro3_data::int(row, "_iLevelNeed") {
        return ERROR_LEVEL_NEED;
    }
    let jobs = ro3_data::numbers(row, "_kJobNeed");
    if !jobs.is_empty()
        && !jobs
            .iter()
            .any(|job| *job as i32 == 0 || *job as i32 == role.row.career)
    {
        return ERROR_JOB_NEED;
    }
    let sex = ro3_data::int(row, "_iSexNeed") as i32;
    if sex != 0 && sex != role.row.sex {
        return ERROR_SEX_NEED;
    }
    0
}

/// Resolves an award box's plain roll or self-choice. Base EXP from `_kEXP` is staged for
/// progression; other virtual EXP, binding and expiring policies remain unsupported.
pub(crate) fn item_box_grants(
    data: &ro3_data::GameData,
    row: &serde_json::Value,
    req: &ItemUseReq,
    role: &RoleInWorld,
    server_start: u64,
    now: u64,
) -> Result<Vec<awards::Grant>, i32> {
    let choice = awards::is_choice_box(data, row);
    let param = match req.item_param.as_slice() {
        [] if !choice => None,
        [param] if !choice => match param.var {
            Some(ItemUseParam::IsFirstHeartBox(_)) => None,
            _ => return Err(ERROR_ITEM_USE_PARAMETER),
        },
        [param] if choice => match param.var {
            Some(ItemUseParam::SelfChooseGift(ref pick)) => Some(pick),
            _ => return Err(ERROR_ITEM_USE_PARAMETER),
        },
        _ => return Err(ERROR_ITEM_USE_PARAMETER),
    };
    let open_day =
        i32::try_from(ro3_data::GameData::server_day(server_start, now)).unwrap_or(i32::MAX);
    let resolve = || {
        awards::resolve(
            data,
            ro3_data::int(row, "_iAward"),
            role.row.level,
            role.row.career,
            open_day,
            &mut rand::thread_rng(),
        )
    };
    let grants = if choice {
        let pick = param.ok_or(ERROR_ITEM_USE_PARAMETER)?;
        let plan = resolve().map_err(|error| match error {
            awards::Error::Condition => ERROR_LEVEL_NEED,
            awards::Error::Resolution => ERROR_ITEM_NO_CONFIG,
        })?;
        if pick.choose_gift.is_empty()
            || pick
                .choose_gift
                .values()
                .map(|units| i64::from(*units))
                .sum::<i64>()
                != i64::from(req.item_count)
            || pick.choose_gift.iter().any(|(index, units)| {
                *index < 1 || *index as usize > plan.grants.len() || *units <= 0
            })
        {
            return Err(ERROR_ITEM_USE_PARAMETER);
        }
        let mut grants = Vec::new();
        for (index, units) in &pick.choose_gift {
            let option = &plan.grants[*index as usize - 1];
            let Some(count) = option.count.checked_mul(i64::from(*units)) else {
                return Err(ERROR_ITEM_USE_PARAMETER);
            };
            grants.push(awards::Grant {
                count,
                ..option.clone()
            });
        }
        grants
    } else {
        let mut grants = Vec::new();
        for _ in 0..req.item_count {
            grants.extend(
                resolve()
                    .map_err(|error| match error {
                        awards::Error::Condition => ERROR_LEVEL_NEED,
                        awards::Error::Resolution => ERROR_ITEM_NO_CONFIG,
                    })?
                    .grants,
            );
        }
        grants
    };
    let mut merged = std::collections::BTreeMap::<(i32, i32), i64>::new();
    for grant in grants {
        if grant.bind != 0 || grant.entry == 101 {
            return Err(ERROR_FEATURE_UNAVAILABLE);
        }
        let total = merged.entry((grant.entry, grant.bind)).or_default();
        *total = total.checked_add(grant.count).ok_or(ERROR_PARAMETER)?;
        if *total > i64::from(i32::MAX) {
            return Err(ERROR_PARAMETER);
        }
    }
    if merged.is_empty() {
        return Err(ERROR_FEATURE_UNAVAILABLE);
    }
    Ok(merged
        .into_iter()
        .map(|((entry, bind), count)| awards::Grant { entry, count, bind })
        .collect())
}

/// Stage the whole use's base EXP before deriving job EXP (`StageAwardGrants`).
pub(crate) fn award_box_progress(
    data: &ro3_data::GameData,
    role: &RoleInWorld,
    base_exp: i64,
    server_start: u64,
) -> Result<Progress, i32> {
    let percent = data
        .table("PublicParamConfig")
        .get("BaseToJobConversionPercent")
        .and_then(ro3_data::int_value)
        .unwrap_or(0)
        .max(0);
    if percent > 0 && base_exp > i64::MAX / percent {
        return Err(ERROR_PARAMETER);
    }
    let job = rewards::job_exp(data, base_exp);
    Ok(data.apply_exp_on_day(
        role.row.career,
        Progress {
            level: role.row.level,
            exp: role.row.exp,
            job_level: role.row.job_level,
            job_exp: role.row.job_exp,
        },
        base_exp,
        job,
        ro3_data::GameData::server_day(server_start, now_secs()),
    ))
}

/// Validated item effects: recovery clamped to the missing pools, and each 203 buff applied once.
pub(crate) struct ItemEffects {
    pub(crate) hp: i64,
    pub(crate) sp: i64,
    pub(crate) buffs: Vec<i32>,
    pub(crate) jump_same_map: bool,
    pub(crate) jump_other_map: bool,
}

/// The HP and SP an item's `_iUseEffect` rows recover over `count` units
/// (`ApplyUseEffectsAsync` action 100 RecoverFixed: `[100, 1 HP / 2 SP, flat, per-10000 of
/// max]`, multiplied by the count as `EquipmentStunts.PotionRecovery` does). Action 203
/// `[203, buffId]` gives that player buff once per use. Actions 101/102 select same-map and
/// Butterfly Wing transitions respectively. Client-hosted actions are accepted
/// only on a wing row, as upstream's `CanApplyUseEffects` does; every other action is
/// refused with `FeatureUnavailable` before the item is spent.
pub(crate) fn item_effects(
    data: &ro3_data::GameData,
    row: &serde_json::Value,
    count: i64,
    max_hp: i64,
    max_sp: i64,
    hp: i64,
    sp: i64,
) -> Result<ItemEffects, i32> {
    let effects = row
        .get("_iUseEffect")
        .and_then(serde_json::Value::as_array)
        .ok_or(ERROR_ITEM_CANNOT_BE_USED)?;
    if ro3_data::int(row, "_iIsUse") != 1 || effects.is_empty() {
        return Err(ERROR_ITEM_CANNOT_BE_USED);
    }
    let wing = effects
        .iter()
        .any(|effect| matches!(effect.get(0).and_then(ro3_data::int_value), Some(101 | 102)));
    let mut gain_hp = 0;
    let mut gain_sp = 0;
    let mut buffs = Vec::new();
    let mut jump_same_map = false;
    let mut jump_other_map = false;
    for effect in effects {
        let Some(action) = effect.get(0).and_then(ro3_data::int_value) else {
            return Err(ERROR_ITEM_CANNOT_BE_USED);
        };
        match action {
            100 => {
                let sp_effect = effect.get(1).and_then(ro3_data::int_value) == Some(2);
                let flat = effect.get(2).and_then(ro3_data::int_value).unwrap_or(0);
                let percent = effect.get(3).and_then(ro3_data::int_value).unwrap_or(0);
                let max = if sp_effect { max_sp } else { max_hp };
                let per_unit = flat + max * percent / 10000;
                if sp_effect {
                    gain_sp += per_unit * count;
                } else {
                    gain_hp += per_unit * count;
                }
            }
            203 => buffs.push(effect.get(1).and_then(ro3_data::int_value).unwrap_or(0) as i32),
            101 => jump_same_map = true,
            102 => jump_other_map = true,
            _ if wing
                && data
                    .row("ActionConfig", action)
                    .is_some_and(|action| ro3_data::int(action, "_iEXECHost") == 0) => {}
            _ => return Err(ERROR_FEATURE_UNAVAILABLE),
        }
    }
    // The pools only take what fits; the reply still reports the item's own numbers.
    Ok(ItemEffects {
        hp: gain_hp.min((max_hp - hp).max(0)),
        sp: gain_sp.min((max_sp - sp).max(0)),
        buffs,
        jump_same_map,
        jump_other_map,
    })
}

/// `CharacterInventoryService.SortAsync`: the pack's rows by `ItemConfig._iSort`, then
/// entry, then the larger stack first, renumbered from 1. Returns how many rows changed.
pub(crate) fn sort_pack(data: &ro3_data::GameData, items: &mut [ItemRow], pack: i32) -> usize {
    let mut indices: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.grid == 0 && item.pack == pack)
        .map(|(index, _)| index)
        .collect();
    indices.sort_by_key(|&index| {
        let item = &items[index];
        let order = data
            .row("ItemConfig", i64::from(item.entry))
            .map(|row| ro3_data::int(row, "_iSort"))
            .unwrap_or(0);
        (order, item.entry, -i64::from(item.stack), item.guid)
    });
    let mut changed = 0;
    for (position, index) in indices.into_iter().enumerate() {
        let sort = position as i64 + 1;
        if items[index].sort != sort {
            items[index].sort = sort;
            changed += 1;
        }
    }
    changed
}

/// 5009 as a full increment (`AutoSync.Full(DBItemsInfo)`): every item of every bag pack,
/// keyed by guid, with its sort index and the pack's capacity.
#[cfg(test)]
pub(crate) fn items_increment(
    data: &ro3_data::GameData,
    items: &[ItemRow],
    currency: &[(i32, i64)],
    auto_decompose: &AutoDecomposeSetting,
    version: i64,
) -> DbItemsInfoIncrement {
    items_increment_with_use_times(
        data,
        items,
        currency,
        auto_decompose,
        &DbItemsInfo::default(),
        version,
    )
}

pub(crate) fn items_increment_with_use_times(
    data: &ro3_data::GameData,
    items: &[ItemRow],
    currency: &[(i32, i64)],
    auto_decompose: &AutoDecomposeSetting,
    use_times: &DbItemsInfo,
    version: i64,
) -> DbItemsInfoIncrement {
    let mut packs: HashMap<i32, DbPackInfo> = HashMap::new();
    for item in items.iter().filter(|item| item.grid == 0) {
        let pack = packs.entry(item.pack).or_insert_with(|| DbPackInfo {
            pack_capacity: data
                .row("BackpackConfig", i64::from(item.pack))
                .map(|row| ro3_data::int(row, "_iTabCapacity") as i32)
                .unwrap_or(0),
            ..Default::default()
        });
        pack.items.insert(item.guid, item_base_info(data, item));
        pack.sorted_index.insert(item.guid, item.sort);
    }
    let mut increment = DbItemsInfoIncrement {
        version,
        sync_all_mark: true,
        storage_pack: Some(db_items_info_increment::StoragePackFieldIncrement {
            value: Some(
                db_items_info_increment::storage_pack_field_increment::Value::All(
                    cards::storage_pack(data, items),
                ),
            ),
        }),
        ..Default::default()
    };
    for (pack, info) in packs {
        increment.pack_info.insert(
            pack,
            db_items_info_increment::PackInfoFieldIncrement {
                value: Some(db_items_info_increment::pack_info_field_increment::Value::All(info)),
            },
        );
    }
    for &(entry, amount) in currency {
        increment.currency.insert(
            entry,
            db_items_info_increment::CurrencyFieldIncrement {
                value: Some(db_items_info_increment::currency_field_increment::Value::All(amount)),
            },
        );
    }
    increment.auto_decompose_setting = Some(
        db_items_info_increment::AutoDecomposeSettingFieldIncrement {
            value: Some(
                db_items_info_increment::auto_decompose_setting_field_increment::Value::All(
                    auto_decompose.clone(),
                ),
            ),
        },
    );
    for (entry, count) in &use_times.use_times {
        increment.use_times.insert(
            *entry,
            db_items_info_increment::UseTimesFieldIncrement {
                value: Some(db_items_info_increment::use_times_field_increment::Value::All(*count)),
            },
        );
    }
    increment
}

/// The bag tab an item belongs to (`CharacterInventoryService.ConfigPack`): the first
/// `BackpackConfig` row 1..=5 whose `_iTabContent` names the item's `_iType`, else pack 1.
pub(crate) fn config_pack(data: &ro3_data::GameData, row: &serde_json::Value) -> i32 {
    let kind = ro3_data::int(row, "_iType");
    for pack in 1..=5 {
        if let Some(content) = data
            .row("BackpackConfig", pack)
            .and_then(|row| row.get("_iTabContent"))
            .and_then(serde_json::Value::as_array)
        {
            if content
                .iter()
                .any(|value| ro3_data::int_value(value) == Some(kind))
            {
                return pack as i32;
            }
        }
    }
    1
}

/// The authoritative `_kCombine` recipe, aggregated by entry and multiplied by the output
/// count. Malformed pairs are ignored, matching the other `_k...` pair readers.
pub(crate) fn combine_costs(row: &serde_json::Value, count: i32) -> Vec<(i32, i64)> {
    let mut costs = std::collections::BTreeMap::<i32, i64>::new();
    if let Some(serde_json::Value::Array(pairs)) = row.get("_kCombine") {
        for pair in pairs {
            let Some(pair) = pair.as_array() else {
                continue;
            };
            let (Some(entry), Some(amount)) = (
                pair.first().and_then(ro3_data::int_value),
                pair.get(1).and_then(ro3_data::int_value),
            ) else {
                continue;
            };
            if let Ok(entry) = i32::try_from(entry) {
                *costs.entry(entry).or_default() += amount.saturating_mul(i64::from(count));
            }
        }
    }
    costs.into_iter().collect()
}

/// `EquipmentService.Returns`: gear first matches EquipReturnConfig by rank, quality and
/// actual entry/special counts, then falls back to the ordinary ItemConfig yield.
pub(crate) fn decompose_returns(data: &ro3_data::GameData, item: &ItemRow) -> Vec<(i32, i64)> {
    let Some(row) = data.row("ItemConfig", i64::from(item.entry)) else {
        return Vec::new();
    };
    if ro3_data::int(row, "_iType") == 5
        && ro3_data::int(row, "_iEquipId") > 0
        && data
            .row("EquipConfig", ro3_data::int(row, "_iEquipId"))
            .is_some()
    {
        let equip = data
            .row("EquipConfig", ro3_data::int(row, "_iEquipId"))
            .expect("checked above");
        let entries = (0..20)
            .filter(|slot| {
                item.attrs.contains_key(&(100 + slot)) && item.attrs.contains_key(&(140 + slot))
            })
            .count() as i64;
        let specials = (0..10)
            .filter(|slot| item.attrs.get(&(80 + slot)).is_some_and(|id| *id > 0))
            .count() as i64;
        let mut matches: Vec<_> = data
            .table("EquipReturnConfig")
            .iter()
            .filter(|(_, candidate)| {
                ro3_data::int(candidate, "_iRank") == ro3_data::int(equip, "_iRank")
                    && ro3_data::int(candidate, "_iQuality") == ro3_data::int(row, "_iQuality")
                    && ro3_data::int(candidate, "_iEntriesNum") == entries
                    && ro3_data::int(candidate, "_iSpecialNum") == specials
            })
            .collect();
        matches.sort_by_key(|(key, _)| *key);
        if let Some((_, matched)) = matches.first() {
            let returns: Vec<_> = ro3_data::pairs(matched, "_kReturn")
                .into_iter()
                .filter_map(|(entry, amount)| {
                    i32::try_from(entry)
                        .ok()
                        .map(|entry| (entry, amount as i64))
                })
                .collect();
            if !returns.is_empty() {
                return returns;
            }
        }
    }
    ro3_data::pairs(row, "_kDecompose")
        .into_iter()
        .filter_map(|(entry, amount)| {
            i32::try_from(entry)
                .ok()
                .map(|entry| (entry, amount as i64))
        })
        .collect()
}

/// Applies saved automatic filters to only the quantity gained by this award. Returns are
/// granted once and never fed back through the filter. All validation happens before the
/// staged bag/currency are changed (`CharacterInventoryService.PlanAutoDecompose`).
pub(crate) fn auto_decompose_award(
    data: &ro3_data::GameData,
    settings: &AutoDecomposeSetting,
    before: &HashMap<i64, i32>,
    items: &mut Vec<ItemRow>,
    currency: &mut Vec<(i32, i64)>,
) -> ItemAutoDecomposeTipsNtf {
    let mut notice = ItemAutoDecomposeTipsNtf::default();
    let mut sources = Vec::new();
    let mut gains = std::collections::BTreeMap::<i32, i64>::new();
    for (index, item) in items.iter().enumerate() {
        let count = item
            .stack
            .saturating_sub(before.get(&item.guid).copied().unwrap_or(0));
        if count <= 0 || item.is_locked || item.grid != 0 {
            continue;
        }
        let Some(row) = data.row("ItemConfig", i64::from(item.entry)) else {
            continue;
        };
        let mut returns = Vec::new();
        for setting in settings.tab_option_setting.values() {
            if !setting.is_open
                || validate_auto_decompose_setting(data, setting).is_err()
                || !auto_setting_matches(data, setting, row, item)
            {
                continue;
            }
            returns = decompose_returns(data, item);
            break;
        }
        if returns.is_empty() {
            continue;
        }
        let mut rewards = std::collections::BTreeMap::<i32, i64>::new();
        for (entry, amount) in returns {
            *rewards.entry(entry).or_default() += amount.saturating_mul(i64::from(count));
        }
        let source_total = i64::from(
            notice
                .decompose_item_info
                .get(&item.entry)
                .copied()
                .unwrap_or(0),
        )
        .saturating_add(i64::from(count));
        if source_total > i64::from(i32::MAX)
            || rewards.iter().any(|(entry, amount)| {
                *amount <= 0
                    || amount.saturating_add(gains.get(entry).copied().unwrap_or(0))
                        > i64::from(i32::MAX)
            })
        {
            continue;
        }
        let source_gains = notice
            .decompose_gain_item_info
            .entry(item.entry)
            .or_insert_with(Default::default);
        for (&entry, &amount) in &rewards {
            *gains.entry(entry).or_default() += amount;
            *source_gains.item_info.entry(entry).or_default() += amount as i32;
        }
        notice.decompose_item_info.insert(
            item.entry,
            notice
                .decompose_item_info
                .get(&item.entry)
                .copied()
                .unwrap_or(0)
                + count,
        );
        sources.push((index, count));
    }
    for (index, count) in sources {
        items[index].stack -= count;
    }
    let returns: Vec<(i64, i64)> = gains
        .into_iter()
        .map(|(entry, count)| (i64::from(entry), count))
        .collect();
    grant_items(data, items, currency, &returns);
    items.retain(|item| item.stack > 0);
    notice
}

pub(crate) fn auto_setting_matches(
    data: &ro3_data::GameData,
    setting: &ItemAutoDecomposeSettingReq,
    row: &serde_json::Value,
    item: &ItemRow,
) -> bool {
    let Some(tab) = data.row("DecomposeConfig", i64::from(setting.tab_id)) else {
        return false;
    };
    let kind = ro3_data::int(row, "_iType");
    let subtype = ro3_data::int(row, "_iSubType");
    let type_match = ro3_data::numbers(tab, "_iType")
        .iter()
        .any(|value| *value as i64 == kind)
        || ro3_data::pairs(tab, "_iSubType")
            .iter()
            .any(|(ty, sub)| *ty == kind && *sub as i64 == subtype);
    if !type_match {
        return false;
    }
    let selected: Vec<_> = setting
        .option_setting
        .iter()
        .filter(|(_, group)| !group.options.is_empty())
        .collect();
    if selected.is_empty() {
        return false;
    }
    selected.iter().all(|(&id, group)| {
        let Some(condition) = data.row("DecomposeConditionConfig", i64::from(id)) else {
            return false;
        };
        let condition_type = ro3_data::int(condition, "_iType");
        group.options.iter().any(|option| match condition_type {
            1 => ro3_data::int(row, "_iQuality") == i64::from(*option),
            2 => ro3_data::int(row, "_iEquipPart") == i64::from(*option),
            3 => {
                item.attrs.get(&3) == Some(&1)
                    && (0..20)
                        .filter(|slot| {
                            item.attrs.contains_key(&(100 + slot))
                                && item.attrs.contains_key(&(140 + slot))
                        })
                        .count() as i64
                        == i64::from(*option)
            }
            4 => {
                item.attrs.get(&3) == Some(&1)
                    && ((0..10)
                        .filter(|slot| item.attrs.get(&(80 + slot)).is_some_and(|id| *id > 0))
                        .count()
                        == 0)
                        == (*option == 0)
            }
            _ => false,
        })
    })
}

/// Validates one replacement tab against `DecomposeConfig._kAutomatic` and each
/// `DecomposeConditionConfig._kParam`, including duplicate and unknown option rejection.
pub(crate) fn validate_auto_decompose_setting(
    data: &ro3_data::GameData,
    req: &ItemAutoDecomposeSettingReq,
) -> Result<(), i32> {
    let Some(tab) = data.row("DecomposeConfig", i64::from(req.tab_id)) else {
        return Err(ERROR_DECOMPOSE_TAB_MISSING);
    };
    let allowed: Vec<i64> = ro3_data::numbers(tab, "_kAutomatic")
        .into_iter()
        .map(|value| value as i64)
        .collect();
    if allowed.is_empty() {
        return Err(ERROR_PARAMETER);
    }
    for (&id, group) in &req.option_setting {
        if !allowed.contains(&i64::from(id))
            || data
                .row("DecomposeConditionConfig", i64::from(id))
                .is_none()
        {
            return Err(ERROR_PARAMETER);
        }
        let condition = data
            .row("DecomposeConditionConfig", i64::from(id))
            .expect("checked above");
        let options: Vec<i64> = ro3_data::numbers(condition, "_kParam")
            .into_iter()
            .map(|value| value as i64)
            .collect();
        let mut seen = std::collections::HashSet::new();
        if group
            .options
            .iter()
            .any(|option| !seen.insert(*option) || !options.contains(&i64::from(*option)))
        {
            return Err(ERROR_PARAMETER);
        }
    }
    Ok(())
}

/// Sets protection on one owned instance without toggling it. Returns the staged bag and
/// the item's grid so the caller can publish the dataset that owns it after committing.
pub(crate) fn lock_decompose_protection(
    items: &[ItemRow],
    guid: i64,
    is_locked: bool,
) -> Result<(Vec<ItemRow>, i32), i32> {
    let index = items
        .iter()
        .position(|item| item.guid == guid)
        .ok_or(ERROR_ITEM_MISSING)?;
    let mut staged = items.to_vec();
    staged[index].is_locked = is_locked;
    let grid = staged[index].grid;
    Ok((staged, grid))
}

/// Stages one 31327 dismantle on copies. Ordinary items use `_kDecompose`; gear first matches
/// EquipReturnConfig using the per-instance numeric itemInfos stored on the item row.
pub(crate) fn decompose_exchange(
    data: &ro3_data::GameData,
    items: &[ItemRow],
    currency: &[(i32, i64)],
    requested: &[(i64, i32)],
) -> Result<BagExchange, i32> {
    if requested.is_empty() {
        return Err(ERROR_NOTHING_TO_DECOMPOSE);
    }
    let mut next_items = items.to_vec();
    let mut next_currency = currency.to_vec();
    let mut gains = std::collections::BTreeMap::<i32, i64>::new();
    for &(guid, count) in requested {
        let Some(index) = next_items.iter().position(|item| item.guid == guid) else {
            return Err(ERROR_ITEM_MISSING);
        };
        let item = &next_items[index];
        if item.is_locked {
            return Err(ERROR_ITEM_LOCKED);
        }
        if item.grid != 0 {
            return Err(ERROR_CANNOT_DECOMPOSE_EQUIPPED);
        }
        let Some(row) = data.row("ItemConfig", i64::from(item.entry)) else {
            return Err(ERROR_ITEM_NO_CONFIG);
        };
        if ro3_data::int(row, "_iSeasonResetType") != 0 {
            return Err(ERROR_FEATURE_UNAVAILABLE);
        }
        if count < 1 {
            return Err(ERROR_PARAMETER);
        }
        if count > item.stack {
            return Err(ERROR_ITEMS_SHORT);
        }
        let returns = decompose_returns(data, item);
        if returns.is_empty() {
            return Err(ERROR_PARAMETER);
        }
        for (entry, amount) in returns {
            let Some(total) = gains
                .get(&entry)
                .copied()
                .unwrap_or(0)
                .checked_add(amount.saturating_mul(i64::from(count)))
            else {
                return Err(ERROR_PARAMETER);
            };
            if !(1..=i64::from(i32::MAX)).contains(&total) {
                return Err(ERROR_PARAMETER);
            }
            gains.insert(entry, total);
        }
        next_items[index].stack -= count;
        if next_items[index].stack == 0 {
            next_items.remove(index);
        }
    }
    let goods: Vec<(i64, i64)> = gains
        .into_iter()
        .map(|(entry, count)| (i64::from(entry), count))
        .collect();
    grant_items(data, &mut next_items, &mut next_currency, &goods);
    Ok((next_items, next_currency))
}

/// A staged bag snapshot and its currency balances.
pub(crate) type BagExchange = (Vec<ItemRow>, Vec<(i32, i64)>);

/// Stages one 31326 exchange on copies, so a refused recipe or shortage leaves the live bag
/// untouched. Costs are paid before goods are granted, allowing a recipe to reuse materials.
pub(crate) fn combine_exchange(
    data: &ro3_data::GameData,
    items: &[ItemRow],
    currency: &[(i32, i64)],
    item_id: i32,
    item_count: i32,
    supplied: &[(i32, i32)],
) -> Result<BagExchange, i32> {
    let Some(row) = data.row("ItemConfig", i64::from(item_id)) else {
        return Err(ERROR_ITEM_NO_CONFIG);
    };
    let costs = combine_costs(row, item_count);
    if costs.is_empty() || item_count < 1 {
        return Err(ERROR_PARAMETER);
    }
    if !supplied.is_empty() {
        let mut supplied = supplied.to_vec();
        supplied.sort_unstable();
        let supplied: Vec<(i32, i64)> = supplied
            .into_iter()
            .map(|(entry, count)| (entry, i64::from(count)))
            .collect();
        if supplied != costs {
            return Err(ERROR_PARAMETER);
        }
    }
    let (mut next_items, mut next_currency) = pay_exchange_costs(data, items, currency, &costs)?;
    grant_items(
        data,
        &mut next_items,
        &mut next_currency,
        &[(i64::from(item_id), i64::from(item_count))],
    );
    Ok((next_items, next_currency))
}

/// Pays bag/currency costs on copies, leaving the live state untouched on any shortage.
pub(crate) fn pay_exchange_costs(
    data: &ro3_data::GameData,
    items: &[ItemRow],
    currency: &[(i32, i64)],
    costs: &[(i32, i64)],
) -> Result<BagExchange, i32> {
    let mut next_items = items.to_vec();
    let mut next_currency = currency.to_vec();
    for &(entry, needed) in costs {
        if needed < 0 {
            return Err(ERROR_ITEMS_SHORT);
        }
        if needed == 0 {
            continue;
        }
        if data
            .row("ItemConfig", i64::from(entry))
            .is_some_and(|row| ro3_data::int(row, "_iType") == 1)
        {
            let Some((_, amount)) = next_currency.iter_mut().find(|(known, _)| *known == entry)
            else {
                return Err(ERROR_ITEMS_SHORT);
            };
            if *amount < needed {
                return Err(ERROR_ITEMS_SHORT);
            }
            *amount -= needed;
            continue;
        }
        let mut positions: Vec<usize> = next_items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.grid == 0 && item.entry == entry && item.stack > 0)
            .map(|(index, _)| index)
            .collect();
        positions.sort_by_key(|&index| next_items[index].stack);
        let mut left = needed;
        for index in positions {
            let take = left.min(i64::from(next_items[index].stack));
            next_items[index].stack -= take as i32;
            left -= take;
            if left == 0 {
                break;
            }
        }
        if left > 0 {
            return Err(ERROR_ITEMS_SHORT);
        }
        next_items.retain(|item| item.stack > 0);
    }
    Ok((next_items, next_currency))
}

/// Flat or nested numeric config rows (`EquipmentAffixes.Rows`).
pub(crate) fn number_rows(row: &serde_json::Value, field: &str) -> Vec<Vec<i64>> {
    let Some(serde_json::Value::Array(values)) = row.get(field) else {
        return Vec::new();
    };
    if values.first().is_some_and(|value| !value.is_array()) {
        return vec![ro3_data::numbers(row, field)
            .into_iter()
            .map(|value| value as i64)
            .collect()];
    }
    values
        .iter()
        .filter_map(|value| {
            value.as_array().map(|values| {
                values
                    .iter()
                    .filter_map(|value| value.as_f64())
                    .map(|value| value as i64)
                    .collect()
            })
        })
        .collect()
}

/// Weighted draw over table rows in stable key order. Returns the final row if rounding
/// leaves the roll at the total weight (`EquipmentAffixes.Draw`).
pub(crate) fn weighted_row<'a>(
    rows: &[(i64, &'a serde_json::Value)],
    roll: u64,
) -> Option<&'a serde_json::Value> {
    let total: u64 = rows.iter().map(|(weight, _)| *weight as u64).sum();
    let mut roll = roll.min(total.saturating_sub(1));
    for &(weight, row) in rows {
        if roll < weight as u64 {
            return Some(row);
        }
        roll -= weight as u64;
    }
    rows.last().map(|(_, row)| *row)
}

pub(crate) fn equipment_pool<'a>(
    data: &'a ro3_data::GameData,
    table: &str,
    key_field: &str,
    key: i64,
) -> Vec<(i64, &'a serde_json::Value)> {
    let mut rows: Vec<_> = data
        .table(table)
        .iter()
        .filter(|(_, row)| {
            ro3_data::int(row, key_field) == key && ro3_data::int(row, "_iWeight") > 0
        })
        .map(|(id, row)| (id.parse::<i64>().unwrap_or(0), row))
        .collect();
    rows.sort_by_key(|(id, _)| *id);
    rows.into_iter()
        .map(|(_, row)| (ro3_data::int(row, "_iWeight"), row))
        .collect()
}

pub(crate) fn add_equipment_special(
    data: &ro3_data::GameData,
    id: i64,
    attrs: &mut std::collections::BTreeMap<i32, i64>,
    specials: &mut HashSet<i64>,
    families: &mut HashSet<i64>,
    special_slot: &mut i32,
) {
    let Some(effect) = data.row("SpecialEffectConfig", id) else {
        return;
    };
    let family = ro3_data::int(effect, "_iGroupID");
    if id <= 0
        || *special_slot >= 10
        || specials.contains(&id)
        || (family != 0 && families.contains(&family))
    {
        return;
    }
    attrs.insert(80 + *special_slot, id);
    *special_slot += 1;
    specials.insert(id);
    if family != 0 {
        families.insert(family);
    }
}

/// Creates numeric itemInfos for a new equipment instance (`EquipmentAffixes.Create`).
/// Base rolls are quality-weighted; entries and specials use weighted pools without
/// replacement. Appraisal-required gear stores only its base rolls until appraisal exists.
pub(crate) fn roll_equipment_attributes(
    data: &ro3_data::GameData,
    entry: i32,
    mut random: impl FnMut(u64) -> u64,
) -> Option<std::collections::BTreeMap<i32, i64>> {
    let item = data.row("ItemConfig", i64::from(entry))?;
    if ro3_data::int(item, "_iType") != 5 {
        return None;
    }
    let equip = data.row("EquipConfig", ro3_data::int(item, "_iEquipId"))?;
    let mut attrs = std::collections::BTreeMap::from([(
        3,
        i64::from(ro3_data::int(equip, "_iIfAppraise") != 1),
    )]);
    let ratios = equipment_pool(
        data,
        "EquipAttriRandom",
        "_iQuality",
        ro3_data::int(item, "_iQuality"),
    );
    let mut slot = 0;
    for base in number_rows(equip, "_kBasicAttribute") {
        if base.len() < 2 || slot >= 20 {
            continue;
        }
        let min = base[1];
        let max = base.get(2).copied().unwrap_or(min);
        let ratio = if ratios.is_empty() {
            5000
        } else {
            let total = ratios.iter().map(|(weight, _)| *weight as u64).sum();
            weighted_row(&ratios, random(total))
                .map(|row| ro3_data::int(row, "_iRatio"))
                .unwrap_or(5000)
        };
        attrs.insert(30 + slot, base[0]);
        attrs.insert(60 + slot, min + (max - min) * ratio / 10000);
        slot += 1;
    }
    if attrs.get(&3) != Some(&1) {
        return Some(attrs);
    }

    let mut entry_ids = HashSet::new();
    let mut entry_slot = 0;
    for fixed in number_rows(equip, "_kFixedEntries") {
        if fixed.len() >= 2 && fixed[0] > 0 && entry_ids.insert(fixed[0]) && entry_slot < 20 {
            attrs.insert(100 + entry_slot, fixed[0]);
            attrs.insert(140 + entry_slot, fixed[1]);
            entry_slot += 1;
        }
    }
    let group = ro3_data::int(equip, "_iEntries");
    if group > 0 {
        let counts = equipment_pool(
            data,
            "EquipEntryRandom",
            "_iQuality",
            ro3_data::int(item, "_iQuality"),
        );
        let count = if counts.is_empty() {
            0
        } else {
            let total = counts.iter().map(|(weight, _)| *weight as u64).sum();
            weighted_row(&counts, random(total))
                .map(|row| ro3_data::int(row, "_iNum"))
                .unwrap_or(0)
        };
        let mut pool: Vec<_> = equipment_pool(data, "EquipAttriGroupConfig", "_iGroup", group)
            .into_iter()
            .filter(|(_, row)| {
                let id = ro3_data::int(row, "_iAttriID");
                let min = ro3_data::int(row, "_iMin");
                let max = ro3_data::int(row, "_iMax");
                id > 0 && max >= min
            })
            .filter(|(_, row)| !entry_ids.contains(&ro3_data::int(row, "_iAttriID")))
            .collect();
        for _ in 0..count.max(0) {
            if entry_slot >= 20 || pool.is_empty() {
                break;
            }
            let total = pool.iter().map(|(weight, _)| *weight as u64).sum();
            let Some(row) = weighted_row(&pool, random(total)) else {
                break;
            };
            let id = ro3_data::int(row, "_iAttriID");
            let min = ro3_data::int(row, "_iMin");
            let max = ro3_data::int(row, "_iMax");
            let value = if min == max {
                min
            } else {
                (random((max - min + 1) as u64) as i64).saturating_add(min)
            };
            attrs.insert(100 + entry_slot, id);
            attrs.insert(140 + entry_slot, value);
            entry_slot += 1;
            entry_ids.insert(id);
            pool.retain(|(_, row)| !entry_ids.contains(&ro3_data::int(row, "_iAttriID")));
        }
    }

    let mut specials = HashSet::new();
    let mut families = HashSet::new();
    let mut special_slot = 0;
    for id in ro3_data::numbers(equip, "_kFixedSpecialAttribute") {
        add_equipment_special(
            data,
            id as i64,
            &mut attrs,
            &mut specials,
            &mut families,
            &mut special_slot,
        );
    }
    for directive in number_rows(equip, "_kSpecial") {
        if directive.len() < 2 || special_slot >= 10 || random(10000) >= directive[1] as u64 {
            continue;
        }
        let mut pool = equipment_pool(data, "EquipSpecialGroupConfig", "_iGroup", directive[0]);
        pool.retain(|(_, row)| {
            let id = ro3_data::int(row, "_iSpecialID");
            id == 0
                || data.row("SpecialEffectConfig", id).is_some_and(|effect| {
                    let family = ro3_data::int(effect, "_iGroupID");
                    id > 0
                        && !specials.contains(&id)
                        && (family == 0 || !families.contains(&family))
                })
        });
        let total = pool.iter().map(|(weight, _)| *weight as u64).sum();
        if !pool.is_empty() {
            if let Some(row) = weighted_row(&pool, random(total)) {
                add_equipment_special(
                    data,
                    ro3_data::int(row, "_iSpecialID"),
                    &mut attrs,
                    &mut specials,
                    &mut families,
                    &mut special_slot,
                );
            }
        }
    }
    Some(attrs)
}

/// Validates an appraisal batch and stages it on a detached bag (`AppraisalService`).
/// Existing base rolls and unrelated itemInfos survive; only affixes and the flag change.
pub(crate) fn appraise_equipment(
    data: &ro3_data::GameData,
    items: &[ItemRow],
    guids: &[i64],
    mut random: impl FnMut(u64) -> u64,
) -> Result<(Vec<ItemRow>, Vec<ItemBaseInfo>), i32> {
    if guids.is_empty() || guids.iter().collect::<HashSet<_>>().len() != guids.len() {
        return Err(ERROR_PARAMETER);
    }
    let mut next = items.to_vec();
    let mut appraised = Vec::new();
    for &guid in guids {
        let Some(item) = next.iter().find(|item| item.guid == guid) else {
            return Err(ERROR_ITEM_MISSING);
        };
        let Some(row) = data.row("ItemConfig", i64::from(item.entry)) else {
            return Err(ERROR_ITEM_NO_CONFIG);
        };
        if ro3_data::int(row, "_iType") != 5 {
            return Err(ERROR_NOT_EQUIPMENT);
        }
        if data
            .row("EquipConfig", ro3_data::int(row, "_iEquipId"))
            .is_none()
        {
            return Err(ERROR_ITEM_NO_CONFIG);
        }
        if item.grid != 0 {
            return Err(ERROR_EQUIP_NOT_IN_BAG);
        }
        if item.stack != 1 || item.attrs.get(&3) == Some(&1) {
            return Err(ERROR_APPRAISE_PARAMETER);
        }
        let rolled =
            roll_equipment_attributes(data, item.entry, &mut random).ok_or(ERROR_ITEM_NO_CONFIG)?;
        let index = next
            .iter()
            .position(|item| item.guid == guid)
            .expect("checked above");
        let target = &mut next[index];
        for key in (80..90).chain(100..120).chain(140..160) {
            target.attrs.remove(&key);
        }
        for (key, value) in rolled {
            if !(30..50).contains(&key) && !(60..80).contains(&key) {
                target.attrs.insert(key, value);
            }
        }
        target.attrs.insert(3, 1);
        appraised.push(item_base_info(data, target));
    }
    Ok((next, appraised))
}

/// Adds rolled drops to the bag (`CharacterInventoryService.GrantPlain`): fills existing
/// stacks of the same entry in the same pack, then appends new stacks. Equipment
/// (`_iType` 5) never stacks; currency rows go to the currency balance. Returns how many item
/// instances were created or grown.
pub(crate) fn grant_items(
    data: &ro3_data::GameData,
    items: &mut Vec<ItemRow>,
    currency: &mut Vec<(i32, i64)>,
    drops: &[(i64, i64)],
) -> u32 {
    let mut granted = 0;
    let mut next_guid = items.iter().map(|item| item.guid).max().unwrap_or(0);
    for &(entry, count) in drops {
        if count <= 0 {
            continue;
        }
        let entry = entry.clamp(0, i64::from(i32::MAX)) as i32;
        let Some(row) = data.row("ItemConfig", i64::from(entry)) else {
            continue;
        };
        if ro3_data::int(row, "_iType") == 1 {
            // Currency (`ItemTypeCurrency`) lives in DBItemsInfo.currency, not the bag.
            match currency
                .iter_mut()
                .find(|(known, _)| i64::from(*known) == i64::from(entry))
            {
                Some((_, amount)) => *amount = amount.saturating_add(count),
                None => currency.push((entry, count)),
            }
            granted += 1;
            continue;
        }
        let pack = config_pack(data, row);
        let limit = if ro3_data::int(row, "_iType") == 5 {
            1
        } else {
            ro3_data::int(row, "_iStackLimit").clamp(1, i64::from(i32::MAX)) as i32
        };
        let mut left = count;
        for item in items.iter_mut().filter(|item| {
            item.grid == 0 && item.pack == pack && item.entry == entry && item.stack < limit
        }) {
            let take = left.min(i64::from(limit - item.stack)) as i32;
            item.stack += take;
            left -= i64::from(take);
            granted += 1;
            if left == 0 {
                break;
            }
        }
        while left > 0 {
            let take = left.min(i64::from(limit)) as i32;
            next_guid += 1;
            let sort = items
                .iter()
                .filter(|item| item.grid == 0 && item.pack == pack)
                .map(|item| item.sort)
                .max()
                .unwrap_or(0)
                + 1;
            items.push(ItemRow {
                guid: next_guid,
                entry,
                stack: take,
                pack,
                sort,
                expire_tm: 0,
                is_locked: false,
                bind_type: 0,
                bind_expire: 0,
                grid: 0,
                attrs: roll_equipment_attributes(data, entry, |max| {
                    if max == 0 {
                        0
                    } else {
                        rand::thread_rng().gen_range(0..max)
                    }
                })
                .unwrap_or_default(),
                enchantments: Default::default(),
            });
            left -= i64::from(take);
            granted += 1;
        }
    }
    granted
}

/// The six values of a plan (missing entries read as the client's default 1).
pub(crate) fn plan_values(plan: &PlanBaseProperty) -> [i32; 6] {
    let mut values = [1; 6];
    for index in 1..=6 {
        if let Some(value) = plan.base_property.get(&index) {
            values[(index - 1) as usize] = *value;
        }
    }
    values
}

pub(crate) fn set_plan_values(plan: &mut PlanBaseProperty, values: &[i32; 6]) {
    for index in 1..=6 {
        plan.base_property
            .insert(index, values[(index - 1) as usize]);
    }
}

/// Grid progression, craft counters and saved equipment sets stored with the role.
pub(crate) fn load_equip_levels(role: &RoleRow) -> ro3_db::EquipLevels {
    role.equip_levels
        .as_deref()
        .and_then(|bytes| serde_json::from_slice(bytes).ok())
        .unwrap_or_default()
}

pub(crate) fn record_worn(
    data: &ro3_data::GameData,
    levels: &mut ro3_db::EquipLevels,
    index: i32,
    items: &[ItemRow],
) {
    let Some(plan) = levels.equip_plans.get_mut(&index) else {
        return;
    };
    plan.items_equip_grid.clear();
    for item in items
        .iter()
        .filter(|item| item.pack == 2 && item.grid > 0 && item.grid <= 8)
    {
        plan.items_equip_grid.insert(item.grid, item.guid);
        if item.grid == 1 && item_part(data, item.entry) == 1 {
            plan.items_equip_grid.insert(2, item.guid);
        }
    }
}

/// Removes references to instances that no longer exist (`PruneEquipmentPlans`).
pub(crate) fn prune_equipment_plans(levels: &mut ro3_db::EquipLevels, items: &[ItemRow]) -> bool {
    let owned: HashSet<i64> = items.iter().map(|item| item.guid).collect();
    let mut changed = false;
    for plan in levels.equip_plans.values_mut() {
        let before = plan.items_equip_grid.len();
        plan.items_equip_grid.retain(|_, guid| owned.contains(guid));
        changed |= plan.items_equip_grid.len() != before;
    }
    changed
}

/// Creates the three initial plans, restores the selected plan from the worn rows and
/// removes references to instances that no longer exist (`LoadEquipmentPlans`).
pub(crate) fn initialize_equip_plans(
    data: &ro3_data::GameData,
    levels: &mut ro3_db::EquipLevels,
    items: &[ItemRow],
) -> bool {
    let mut changed = false;
    for index in 0..EQUIP_PLAN_COUNT {
        if let std::collections::btree_map::Entry::Vacant(entry) = levels.equip_plans.entry(index) {
            entry.insert(Default::default());
            changed = true;
        }
    }
    if !levels.equip_plans.contains_key(&levels.current_equip_plan) {
        levels.current_equip_plan = 0;
        changed = true;
    }
    changed |= prune_equipment_plans(levels, items);
    let current = levels.current_equip_plan;
    let before = levels.equip_plans.get(&current).cloned();
    record_worn(data, levels, current, items);
    changed |= before != levels.equip_plans.get(&current).cloned();
    if !levels.inited {
        levels.inited = true;
        changed = true;
    }
    changed
}

pub(crate) fn load_stat_plans(data: &ro3_data::GameData, role: &RoleRow) -> BaseAttrInfo {
    let mut info = role
        .stat_plans
        .as_deref()
        .and_then(|bytes| BaseAttrInfo::decode(bytes).ok())
        .unwrap_or_default();
    if !(0..STAT_PLAN_COUNT).contains(&info.cur_plan_index) {
        info.cur_plan_index = 0;
    }
    let total = data.total_stat_points(role.level, role.bonus_points);
    for index in 0..STAT_PLAN_COUNT {
        let plan = info
            .all_plan_base_property
            .entry(index)
            .or_insert_with(|| PlanBaseProperty {
                attr_points: total as i32,
                ..Default::default()
            });
        set_plan_values(plan, &plan_values(plan));
    }
    let selected = info.cur_plan_index;
    if let Some(plan) = info.all_plan_base_property.get_mut(&selected) {
        set_plan_values(plan, &role.stats);
    }
    refresh_stat_plans(data, total, &info)
}

/// Recomputes every plan's used and free points against the earned budget
/// (`CharacterService.RefreshPlanBudgets`).
pub(crate) fn refresh_stat_plans(
    data: &ro3_data::GameData,
    total: i64,
    plans: &BaseAttrInfo,
) -> BaseAttrInfo {
    let mut info = plans.clone();
    info.all_attr_points = total as i32;
    for plan in info.all_plan_base_property.values_mut() {
        let used = data.stat_plan_used(&plan_values(plan));
        plan.used_attr_points = used as i32;
        plan.attr_points = (total - used).max(0) as i32;
    }
    info
}

/// 5067 as a full increment (`AutoSync.Full(BaseAttrInfo)`): every plan as a map entry
/// holding its whole value, plus the selected index and the earned points.
pub(crate) fn base_attr_increment(
    data: &ro3_data::GameData,
    total: i64,
    plans: &BaseAttrInfo,
    version: i64,
) -> BaseAttrInfoIncrement {
    use ro3_proto::romsg::base_attr_info_increment::all_plan_base_property_field_increment::Value;
    use ro3_proto::romsg::base_attr_info_increment::AllPlanBasePropertyFieldIncrement;
    let refreshed = refresh_stat_plans(data, total, plans);
    let mut inc = BaseAttrInfoIncrement {
        version,
        sync_all_mark: true,
        cur_plan_index: Some(refreshed.cur_plan_index),
        all_attr_points: Some(refreshed.all_attr_points),
        ..Default::default()
    };
    for (index, plan) in refreshed.all_plan_base_property {
        inc.all_plan_base_property.insert(
            index,
            AllPlanBasePropertyFieldIncrement {
                value: Some(Value::All(plan)),
            },
        );
    }
    inc
}
