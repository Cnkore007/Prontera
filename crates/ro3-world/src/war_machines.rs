//! Territory-war machine rule model (cannons, war vehicles, permissions, placement, cooldown and durability).
//!
//! Upstream evidence followed:
//! - `GuildWartimeService.Wartime.cs`: war warehouse, prepay/cancel, build, 10-slot Firearm/Vehicle
//!   Tactics pages, `ToolOf`, one slot per member, permission 13 (`MachineRight`), and the
//!   take-machine side effects (reservation/build return to stock, standing machines removed).
//! - `GuildWartimeService.WarVehicles.cs`: 32281 vehicle/repair item resolution through
//!   `ItemConfig._iUseEffect [606, skill]` and `SkillConfig._kScriptLogic` (`GVG_S0_BuildMecha`,
//!   `GVG_S0_RepairArea`), Vehicle permission, stock, and one vehicle per member.
//! - `TerritoryWarsService` / `WarMachineService.WarMachines.cs`: `CheckPlace` (build radius
//!   +3 m, walkable ground, other standing cannons' exclusive radius doubled), `RaiseAsync`,
//!   machine HP from `NPCConfig` + `AttriMonsterConfig` + `_kAttriScale`.
//! - `WarMachineService.CannonFire.cs` / `CannonShots.cs` / `VehicleSeats.cs`: enter/exit
//!   interactions and conditions (`LC_ConditionList` 2200/2201/12001/12002/12003/2202), fire
//!   button/skill/volley validation, one bullet per volley, cooldown `max(_iCD, _iReloadTime)`,
//!   seat conditions/free seat/change seat/quit button.
//! - `WarMachineService.MachineDamage.cs` / `WarRepair.cs`: hostile side by camp (siege) or
//!   guild (territory), HP clamps at zero, destruction ejects operator/riders and ends repair,
//!   repair zone heals `T_AXadd0_etc` basis points of max HP once per tick with a max-HP cap.
//!
//! Deliberately not modeled (reported to the caller): bullet flight/landing, explosion hit
//! selection, combat statistics counters, wreck timers, summon platforms beyond their
//! activator bit (the boarding reject), map nav grounding of the raised vehicle/repair spot
//! (the caller can ground `use_vehicle_item`'s output point), probe/key wiring into `LoopState`
//! and proto responses. War-machine guild/room state is persisted as validated JSON BLOBs
//! (`war_machine_guild` / `war_machine_room`; inferred local schema — no upstream SQLite
//! layout was available for this slice). Unknown/missing config rows, corrupt persisted
//! state and unknown condition kinds fail closed.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use prost::Message;
use ro3_data::{int, int_value, number, pairs, GameData};
use ro3_db::{DbError, WarMachineStore};
use ro3_proto::romsg::{
    GuildAttackCityBuildReq, GuildAttackCityBuildResp, GuildWartimeItem,
    GuildWartimeStoreItemCancelUseReq, GuildWartimeStoreItemCancelUseResp,
    GuildWartimeStoreItemNtf, GuildWartimeStorePrepayReq, GuildWartimeStorePrepayResp,
};
use serde_json::Value;

use crate::LoopState;

/// `ErrorCodes.TerritoryGuild`.
pub const ERROR_TERRITORY_GUILD: i32 = 6001;
/// `ErrorCodes.FeatureUnavailable`.
pub const ERROR_FEATURE_UNAVAILABLE: i32 = 28;
/// `ErrorCodes.Parameter`.
pub const ERROR_PARAMETER: i32 = 82;
/// `ErrorCodes.GuildPermission`.
pub const ERROR_GUILD_PERMISSION: i32 = 466;
/// `ErrorCodes.GuildMemberMissing`.
pub const ERROR_GUILD_MEMBER_MISSING: i32 = 454;
/// `ErrorCodes.GuildSupplies`.
pub const ERROR_GUILD_SUPPLIES: i32 = 535;
/// `ErrorCodes.GuildCannonPlace`.
pub const ERROR_GUILD_CANNON_PLACE: i32 = 530;
/// `ErrorCodes.NpcMissing`.
pub const ERROR_NPC_MISSING: i32 = 801;
/// `ErrorCodes.NpcTooFar`.
pub const ERROR_NPC_TOO_FAR: i32 = 804;
/// `ErrorCodes.NpcParameter`.
pub const ERROR_NPC_PARAMETER: i32 = 806;
/// `ErrorCodes.SkillCooldown`.
pub const ERROR_SKILL_COOLDOWN: i32 = 3012;
/// `ErrorCodes.SkillCostShort`.
pub const ERROR_SKILL_COST_SHORT: i32 = 3013;

/// `GuildWartimeService.FirearmSlots` (inferred upstream: no config row sets the count).
pub const FIREARM_SLOTS: i32 = 10;
/// `GuildWartimeService.VehicleSlots` (inferred upstream: no config row sets the count).
pub const VEHICLE_SLOTS: i32 = 10;
/// `GuildWartimeService.MachineRight`: `GuildPermissionConfig` 13.
pub const MACHINE_RIGHT: i32 = 13;

/// `MG_Define.proto`: TT_GUILD_WARTIME_STORE_PREPAY (32270).
pub const MSG_GUILD_WARTIME_STORE_PREPAY: u32 = 32270;
/// `MG_Define.proto`: TT_GUILD_ATTACK_CITY_BUILD (32271).
pub const MSG_GUILD_ATTACK_CITY_BUILD: u32 = 32271;
/// `MG_Define.proto`: TT_GUILD_WARTIME_STORE_CANCEL_USE (32272).
pub const MSG_GUILD_WARTIME_STORE_CANCEL_USE: u32 = 32272;
/// `MG_Define.proto`: TT_GUILD_WARTIME_STORE_NTF (32273).
pub const MSG_GUILD_WARTIME_STORE_NTF: u32 = 32273;

pub const CANNON_STATUS_TYPE: i64 = 2;
pub const VEHICLE_STATUS_TYPE: i64 = 3;
pub const FIRE_BUTTON: i64 = 2;
pub const QUIT_STATUS_ACTION: i64 = 5004;

pub const CONDITION_CHECK_CAMP: i64 = 2200;
pub const CONDITION_CHECK_BUILDER: i64 = 2201;
pub const CONDITION_GVG_PERMISSION: i64 = 2202;
pub const CONDITION_IN_STATUS: i64 = 12001;
pub const CONDITION_HAS_EMPTY_SEAT: i64 = 12002;
pub const CONDITION_TAKE_ON_SEAT: i64 = 12003;

pub const USE_SKILL_EFFECT: i64 = 606;
pub const BUILD_MECHA_SCRIPT: &str = "GVG_S0_BuildMecha";
pub const REPAIR_AREA_SCRIPT: &str = "GVG_S0_RepairArea";
pub const REPAIR_ZONE_NPC: i64 = 490_1010;
pub const REPAIR_BUFF: i64 = 490_3501;
pub const REPAIR_FORMULA: &str = "T_AXadd0_etc";
pub const ATTR_MAX_HP: i64 = 101;
pub const SILENCE_WAIT_MS: i64 = 1000;

/// `ErrorCodes.*` names in this module carry the upstream integers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WartimeToolType {
    None,
    Firearm,
    Vehicle,
}

impl WartimeToolType {
    pub fn from_i32(value: i32) -> Self {
        match value {
            1 => Self::Firearm,
            2 => Self::Vehicle,
            _ => Self::None,
        }
    }

    pub fn as_i32(self) -> i32 {
        match self {
            Self::None => 0,
            Self::Firearm => 1,
            Self::Vehicle => 2,
        }
    }

    fn as_i64(self) -> i64 {
        i64::from(self.as_i32())
    }

    fn slot_count(self) -> i32 {
        match self {
            Self::Firearm => FIREARM_SLOTS,
            Self::Vehicle => VEHICLE_SLOTS,
            Self::None => 0,
        }
    }
}

fn valid_slot(tool_type: WartimeToolType, index: i32) -> bool {
    index >= 1 && index <= tool_type.slot_count()
}

fn horizontal_distance(a: [f32; 3], b: [f32; 3]) -> f64 {
    let dx = f64::from(a[0]) - f64::from(b[0]);
    let dz = f64::from(a[2]) - f64::from(b[2]);
    (dx * dx + dz * dz).sqrt()
}

fn row_key_id(key: &str) -> Option<i64> {
    key.parse::<i64>().ok().filter(|id| *id > 0)
}

fn ints(row: &Value, field: &str) -> Vec<i64> {
    row.get(field)
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(int_value).collect())
        .unwrap_or_default()
}

fn float_field(row: &Value, field: &str) -> f64 {
    row.get(field).and_then(number).unwrap_or(0.0)
}

// ---------------------------------------------------------------------------
// Config views (all rows are looked up by table key, as `GameData.Row` does).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct GvgCannonConfig {
    pub id: i64,
    pub item_id: i64,
    pub npc_id: i64,
    pub build_radius: i64,
    pub exclusive_radius: i64,
    pub build_time_ms: i64,
    pub skill_id: i64,
    pub bullet_num_limit: i64,
    pub single_shot_num: i64,
    pub reload_time_ms: i64,
    pub exit_interact_id: i64,
    pub button_action_ids: Vec<i64>,
    pub fire_offset: Vec<i64>,
    pub indicator_radius: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NpcConfig {
    pub id: i64,
    pub npc_type: i64,
    pub npc_sub_type: i64,
    pub sub_type_value: i64,
    pub interact_ids: Vec<i64>,
    pub interact_distance: f64,
    pub level: i64,
    pub attribute: i64,
    pub attribute_variated: i64,
    pub attri_scale: Vec<(i64, f64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NpcInteractConfig {
    pub id: i64,
    pub status_id: i64,
    pub condition: i64,
    pub npc_condition: i64,
    pub status_location: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameplayStatus {
    pub id: i64,
    pub status_type: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameplayButton {
    pub id: i64,
    pub button_func_type: i64,
    pub skill: i64,
    pub quits_status: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConditionLeaf {
    pub data: Vec<i64>,
    pub inverse: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConditionNode {
    pub data: Vec<i64>,
    pub inverse: bool,
    pub sub_conditions: Option<Vec<ConditionLeaf>>,
}

impl ConditionNode {
    fn parse(row: &Value) -> Self {
        let sub_conditions = match row.get("m_kSubConditionList") {
            Some(Value::Array(list)) => Some(
                list.iter()
                    .map(|sub| ConditionLeaf {
                        data: ints(sub, "m_kData"),
                        inverse: sub
                            .get("m_bInverse")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    })
                    .collect(),
            ),
            _ => None,
        };
        Self {
            data: ints(row, "m_kData"),
            inverse: row
                .get("m_bInverse")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            sub_conditions,
        }
    }

    fn eval<F>(&self, mut check: F) -> bool
    where
        F: FnMut(&[i64]) -> Option<bool>,
    {
        match &self.sub_conditions {
            Some(leaves) => leaves
                .iter()
                .all(|leaf| matches!(check(&leaf.data), Some(value) if value != leaf.inverse)),
            None => matches!(check(&self.data), Some(value) if value != self.inverse),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VehicleConfig {
    pub id: i64,
    pub seats: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VehicleSeatConfig {
    pub id: i64,
    pub seat_type: i64,
    pub exit_npc_action: i64,
    pub change_3c: i64,
    pub gameplay_btn_ids: Vec<i64>,
    pub main_skills: Vec<i64>,
    pub skills: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillConfigRow {
    pub id: i64,
    pub cd: i64,
    pub script_logic: String,
    pub logic_data: Vec<i64>,
    pub distance_max: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ItemConfigRow {
    pub id: i64,
    pub use_effects: Vec<(f64, i64)>,
    pub description_seconds: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct WarConfig {
    pub cannons: BTreeMap<i64, GvgCannonConfig>,
    cannon_by_item: BTreeMap<i64, i64>,
    pub items: BTreeMap<i64, ItemConfigRow>,
    pub skills: BTreeMap<i64, SkillConfigRow>,
    pub npcs: BTreeMap<i64, NpcConfig>,
    pub npc_interacts: BTreeMap<i64, NpcInteractConfig>,
    pub statuses: BTreeMap<i64, GameplayStatus>,
    pub buttons: BTreeMap<i64, GameplayButton>,
    pub conditions: BTreeMap<i64, ConditionNode>,
    pub vehicles: BTreeMap<i64, VehicleConfig>,
    pub vehicle_seats: BTreeMap<i64, VehicleSeatConfig>,
    pub attri_rows: BTreeMap<i64, BTreeMap<i64, f64>>,
    pub initial_stock: BTreeMap<i64, i64>,
    pub repair_basis_points: Option<i64>,
}

impl WarConfig {
    /// Parses every table this model reads. Missing tables/rows stay absent and all checks
    /// that need them fail closed.
    pub fn from_data(data: &GameData) -> Self {
        let mut cannons = BTreeMap::new();
        let mut cannon_by_item = BTreeMap::new();
        for (key, row) in data.table("GVGCannonConfig") {
            let Some(key_id) = row_key_id(key) else {
                continue;
            };
            let id = int(row, "_iID");
            let cfg = GvgCannonConfig {
                id,
                item_id: int(row, "_iItemID"),
                npc_id: int(row, "_iNPCID"),
                build_radius: int(row, "_iBuildRadius"),
                exclusive_radius: int(row, "_iExclusiveRadius"),
                build_time_ms: int(row, "_iBuildTime"),
                skill_id: int(row, "_iSkillID"),
                bullet_num_limit: int(row, "_iBulletNumLimit"),
                single_shot_num: int(row, "_iSingleShotNum"),
                reload_time_ms: int(row, "_iReloadTime"),
                exit_interact_id: int(row, "_iExitInteractID"),
                button_action_ids: ints(row, "_kButtonActionIDs"),
                fire_offset: ints(row, "_kFireOffset"),
                indicator_radius: float_field(row, "_fIndicatorRadius"),
            };
            if cfg.item_id > 0 {
                cannon_by_item.entry(cfg.item_id).or_insert(key_id);
            }
            cannons.insert(key_id, cfg);
        }

        let items: BTreeMap<i64, ItemConfigRow> = data
            .table("ItemConfig")
            .iter()
            .filter_map(|(key, row)| {
                let id = row_key_id(key)?;
                let mut use_effects = Vec::new();
                if let Some(Value::Array(effects)) = row.get("_iUseEffect") {
                    for effect in effects {
                        let Some(pair) = effect.as_array() else {
                            continue;
                        };
                        if pair.len() < 2 {
                            continue;
                        }
                        let (Some(kind), Some(skill)) = (number(&pair[0]), number(&pair[1])) else {
                            continue;
                        };
                        use_effects.push((kind, skill as i64));
                    }
                }
                let description_seconds = row
                    .get("_iDescription")
                    .and_then(Value::as_array)
                    .and_then(|list| list.get(1))
                    .and_then(|value| match value {
                        Value::String(text) => text.trim().parse::<i64>().ok(),
                        Value::Number(num) => num.as_i64(),
                        _ => None,
                    });
                Some((
                    id,
                    ItemConfigRow {
                        id: int(row, "_iID"),
                        use_effects,
                        description_seconds,
                    },
                ))
            })
            .collect();

        let skills: BTreeMap<i64, SkillConfigRow> = data
            .table("SkillConfig")
            .iter()
            .filter_map(|(key, row)| {
                let key_id = row_key_id(key)?;
                Some((
                    key_id,
                    SkillConfigRow {
                        id: int(row, "_iID"),
                        cd: int(row, "_iCD"),
                        script_logic: row
                            .get("_kScriptLogic")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        logic_data: ints(row, "_kLogicData"),
                        distance_max: int(row, "_iDistanceMax"),
                    },
                ))
            })
            .collect();

        let npcs: BTreeMap<i64, NpcConfig> = data
            .table("NPCConfig")
            .iter()
            .filter_map(|(key, row)| {
                let key_id = row_key_id(key)?;
                Some((
                    key_id,
                    NpcConfig {
                        id: int(row, "_iID"),
                        npc_type: int(row, "_iNPCType"),
                        npc_sub_type: int(row, "_iNPCSubType"),
                        sub_type_value: int(row, "_iSubTypeValue"),
                        interact_ids: ints(row, "_iInteractID"),
                        interact_distance: float_field(row, "_iInteractDistance"),
                        level: int(row, "_iLevel"),
                        attribute: int(row, "_iAttribute"),
                        attribute_variated: int(row, "_iAttributeVariated"),
                        attri_scale: pairs(row, "_kAttriScale"),
                    },
                ))
            })
            .collect();

        let npc_interacts: BTreeMap<i64, NpcInteractConfig> = data
            .table("NPCInteractConfig")
            .iter()
            .filter_map(|(key, row)| {
                let id = row_key_id(key)?;
                Some((
                    id,
                    NpcInteractConfig {
                        id,
                        status_id: int(row, "_iStatusID"),
                        condition: int(row, "_iCondition"),
                        npc_condition: int(row, "_iNPCCondition"),
                        status_location: int(row, "_iStatusLocation"),
                    },
                ))
            })
            .collect();

        let statuses: BTreeMap<i64, GameplayStatus> = data
            .table("GameplayStatusConfig")
            .iter()
            .filter_map(|(key, row)| {
                let id = row_key_id(key)?;
                Some((
                    id,
                    GameplayStatus {
                        id,
                        status_type: int(row, "_iStatusType"),
                    },
                ))
            })
            .collect();

        let quit_action = data
            .row("ActionConfig", QUIT_STATUS_ACTION)
            .and_then(|row| row.get("_iFunctionName"))
            .and_then(Value::as_str)
            == Some("QuitStatus");
        let buttons: BTreeMap<i64, GameplayButton> = data
            .table("GameplayStatusButtonConfig")
            .iter()
            .filter_map(|(key, row)| {
                let id = row_key_id(key)?;
                let has_quit_action = row
                    .get("_kAction")
                    .map(|action| action.to_string().contains(&QUIT_STATUS_ACTION.to_string()))
                    .unwrap_or(false);
                Some((
                    id,
                    GameplayButton {
                        id,
                        button_func_type: int(row, "_iButtonFuncType"),
                        skill: int(row, "_iSkill"),
                        quits_status: has_quit_action && quit_action,
                    },
                ))
            })
            .collect();

        let conditions: BTreeMap<i64, ConditionNode> = data
            .table("LC_ConditionList")
            .iter()
            .filter_map(|(key, row)| {
                let id = row_key_id(key)?;
                Some((id, ConditionNode::parse(row)))
            })
            .collect();

        let vehicles: BTreeMap<i64, VehicleConfig> = data
            .table("VehicleConfig")
            .iter()
            .filter_map(|(key, row)| {
                let id = row_key_id(key)?;
                Some((
                    id,
                    VehicleConfig {
                        id,
                        seats: ints(row, "_kSeats"),
                    },
                ))
            })
            .collect();

        let vehicle_seats: BTreeMap<i64, VehicleSeatConfig> = data
            .table("VehicleSeatConfig")
            .iter()
            .filter_map(|(key, row)| {
                let id = row_key_id(key)?;
                Some((
                    id,
                    VehicleSeatConfig {
                        id,
                        seat_type: int(row, "_iType"),
                        exit_npc_action: int(row, "_iExitNpcAction"),
                        change_3c: int(row, "_iChange3C"),
                        gameplay_btn_ids: ints(row, "_kGameplayBtnId"),
                        main_skills: ints(row, "_kMainSkills"),
                        skills: ints(row, "_kSkills"),
                    },
                ))
            })
            .collect();

        let attri_rows: BTreeMap<i64, BTreeMap<i64, f64>> = data
            .table("AttriMonsterConfig")
            .iter()
            .filter_map(|(key, row)| {
                let id = row_key_id(key)?;
                Some((id, pairs(row, "_kAttri").into_iter().collect()))
            })
            .collect();

        let mut initial_stock = BTreeMap::new();
        if let Some(Value::Array(list)) = data.table("PublicParamConfig").get("SiegeInitItemList") {
            for pair in list {
                let Some(values) = pair.as_array() else {
                    continue;
                };
                if values.len() != 2 {
                    continue;
                }
                let (Some(item), Some(count)) = (int_value(&values[0]), int_value(&values[1]))
                else {
                    continue;
                };
                if count > 0 {
                    *initial_stock.entry(item).or_insert(0) += count;
                }
            }
        }

        let repair_basis_points = data.row("BuffConfig", REPAIR_BUFF).and_then(|row| {
            let formula = row.get("_kDamageFormulaExtra")?.as_array()?;
            if formula.first()?.as_str()? != REPAIR_FORMULA {
                return None;
            }
            let params = row.get("_kDamageParamExtra")?.as_array()?;
            let first = params.first()?.as_array()?;
            if first.len() < 3 || int_value(&first[0])? != 2 || int_value(&first[2])? != ATTR_MAX_HP
            {
                return None;
            }
            int_value(&first[1])
        });

        Self {
            cannons,
            cannon_by_item,
            items,
            skills,
            npcs,
            npc_interacts,
            statuses,
            buttons,
            conditions,
            vehicles,
            vehicle_seats,
            attri_rows,
            initial_stock,
            repair_basis_points,
        }
    }

    /// The `GVGCannonConfig` row whose `_iItemID` is `item` (first row in id order).
    pub fn cannon_for_item(&self, item: i64) -> Option<&GvgCannonConfig> {
        if item <= 0 {
            return None;
        }
        self.cannon_by_item
            .get(&item)
            .and_then(|id| self.cannons.get(id))
    }

    /// The skill of an item's `_iUseEffect [606, skill]`, as `UseSkill` returns it.
    pub fn use_skill(&self, item: i64) -> Option<&SkillConfigRow> {
        let item_row = self.items.get(&item)?;
        for &(kind, skill) in &item_row.use_effects {
            if kind == USE_SKILL_EFFECT as f64 {
                if let Some(row) = self.skills.get(&skill) {
                    return Some(row);
                }
            }
        }
        None
    }

    /// The NPC a vehicle item raises (`GVG_S0_BuildMecha` `_kLogicData[0]`), or 0.
    pub fn vehicle_npc_for_item(&self, item: i64) -> i64 {
        let Some(skill) = self.use_skill(item) else {
            return 0;
        };
        if skill.script_logic != BUILD_MECHA_SCRIPT {
            return 0;
        }
        let Some(npc) = skill.logic_data.first().copied() else {
            return 0;
        };
        if npc > 0 && self.npcs.contains_key(&npc) {
            npc
        } else {
            0
        }
    }

    /// The repair skill id of a repair item (`GVG_S0_RepairArea`), or 0.
    pub fn repair_skill_for_item(&self, item: i64) -> i64 {
        match self.use_skill(item) {
            Some(skill) if skill.script_logic == REPAIR_AREA_SCRIPT => skill.id,
            _ => 0,
        }
    }

    /// The repair item description's `@{1}` seconds, else 30 (inferred upstream).
    pub fn repair_seconds_for_item(&self, item: i64) -> i64 {
        self.items
            .get(&item)
            .and_then(|row| row.description_seconds)
            .filter(|seconds| *seconds > 0)
            .unwrap_or(30)
    }

    /// `NPCConfig _iNPCSubType 103` -> `VehicleConfig _kSeats` (non-empty).
    pub fn vehicle_config_for_npc(&self, npc_id: i64) -> Option<(&NpcConfig, &VehicleConfig)> {
        let npc = self.npcs.get(&npc_id)?;
        if npc.npc_sub_type != 103 {
            return None;
        }
        let vehicle = self.vehicles.get(&npc.sub_type_value)?;
        if vehicle.seats.is_empty() {
            return None;
        }
        Some((npc, vehicle))
    }

    /// `MonsterService.MachineTemplate` max HP: `_kAttri` of `AttriMonsterConfig`
    /// (`_iAttribute`, else `_iAttributeVariated * 1000 + level`), scaled by `_kAttriScale`
    /// per 10000, rounded and clamped to at least 1. Unknown NPC -> None.
    pub fn machine_max_hp(&self, npc_id: i64) -> Option<i64> {
        let npc = self.npcs.get(&npc_id)?;
        let mut attr_id = npc.attribute;
        if attr_id == 0 {
            attr_id = npc
                .attribute_variated
                .saturating_mul(1000)
                .saturating_add(npc.level);
        }
        let mut attrs = self.attri_rows.get(&attr_id).cloned().unwrap_or_default();
        for (id, scale) in &npc.attri_scale {
            if let Some(value) = attrs.get_mut(id) {
                *value = *value * *scale / 10000.0;
            }
        }
        let value = attrs.get(&ATTR_MAX_HP).copied().unwrap_or(0.0);
        Some((value.round_ties_even() as i64).max(1))
    }

    fn cannon_condition_holds(
        &self,
        condition_id: i64,
        actor: &ActorState,
        cannon: &CannonUnit,
        ctx: &WarRoomContext,
        in_status: bool,
    ) -> bool {
        if condition_id == 0 {
            return true;
        }
        let Some(node) = self.conditions.get(&condition_id) else {
            return false;
        };
        node.eval(|data| {
            let kind = *data.first()?;
            match kind {
                CONDITION_CHECK_BUILDER => Some(cannon.builder == actor.role_id),
                CONDITION_CHECK_CAMP => Some(ctx.own_side(cannon.camp, cannon.guild)),
                CONDITION_IN_STATUS => Some(in_status),
                _ => None,
            }
        })
    }

    fn seat_condition_holds(
        &self,
        condition_id: i64,
        actor: &ActorState,
        vehicle: &VehicleUnit,
        same_side: bool,
        riding: bool,
    ) -> bool {
        if condition_id == 0 {
            return true;
        }
        let Some(node) = self.conditions.get(&condition_id) else {
            return false;
        };
        node.eval(|data| {
            if data.len() < 2 {
                return None;
            }
            let kind = data[0];
            let arg = data[1];
            match kind {
                CONDITION_HAS_EMPTY_SEAT => Some(
                    same_side
                        && vehicle
                            .seat_types
                            .iter()
                            .enumerate()
                            .any(|(index, seat_type)| {
                                *seat_type == arg && vehicle.seats[index].is_none()
                            }),
                ),
                CONDITION_TAKE_ON_SEAT => Some(!riding),
                CONDITION_CHECK_CAMP => Some(same_side),
                CONDITION_IN_STATUS => Some(arg == VEHICLE_STATUS_TYPE && riding),
                CONDITION_GVG_PERMISSION => Some(actor.tool_type.as_i64() == arg),
                _ => None,
            }
        })
    }
}

// ---------------------------------------------------------------------------
// Battle context.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarKind {
    Siege,
    Territory,
}

/// `WarRoomOf` / `WarSideOf`: only an active, loaded member counts. Territory machines
/// require `DungeonConfig._iGamePlayType == 18`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WarRoomContext {
    pub room_id: i64,
    pub kind: WarKind,
    pub side: i32,
    pub camp: i64,
    pub guild: i64,
    pub active: bool,
    pub member: bool,
    pub room_closed: bool,
    pub gameplay_type: i64,
}

impl WarRoomContext {
    pub fn siege(room_id: i64, side: i32, camp: i64, guild: i64) -> Self {
        Self {
            room_id,
            kind: WarKind::Siege,
            side,
            camp,
            guild,
            active: true,
            member: true,
            room_closed: false,
            gameplay_type: 0,
        }
    }

    pub fn territory(room_id: i64, guild: i64, gameplay_type: i64) -> Self {
        Self {
            room_id,
            kind: WarKind::Territory,
            side: 3,
            camp: 1,
            guild,
            active: true,
            member: true,
            room_closed: false,
            gameplay_type,
        }
    }

    pub fn war_side(&self) -> i32 {
        if !self.active || !self.member || self.room_closed {
            return 0;
        }
        match self.kind {
            WarKind::Siege if self.side == 1 || self.side == 2 => self.side,
            WarKind::Territory if self.gameplay_type == 18 && self.side == 3 => 3,
            _ => 0,
        }
    }

    /// `OwnSide`: same guild in territory battles, same camp in a siege.
    pub fn own_side(&self, camp: i64, guild: i64) -> bool {
        match self.kind {
            WarKind::Territory => self.guild == guild,
            WarKind::Siege => self.camp == camp,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActorState {
    pub role_id: i64,
    pub pos: [f32; 3],
    pub face: f32,
    pub alive: bool,
    pub scene_loading: bool,
    pub tool_type: WartimeToolType,
}

impl ActorState {
    pub fn alive(role_id: i64, pos: [f32; 3]) -> Self {
        Self {
            role_id,
            pos,
            face: 0.0,
            alive: true,
            scene_loading: false,
            tool_type: WartimeToolType::None,
        }
    }

    pub fn with_tool(mut self, tool_type: WartimeToolType) -> Self {
        self.tool_type = tool_type;
        self
    }

    pub fn with_face(mut self, face: f32) -> Self {
        self.face = face;
        self
    }
}

// ---------------------------------------------------------------------------
// Guild warehouse, slots, prepay and build jobs (GuildWartimeService.Wartime).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BuildJob {
    pub role: i64,
    pub token: i64,
    pub item: i64,
    pub config_id: i64,
    pub pos: [f32; 3],
    pub face: f32,
    pub complete_time_ms: i64,
}

/// Local persisted snapshot of one guild's war-machine runtime (inferred schema: upstream
/// has no committed SQLite layout for this slice). `build_rooms` records the battle room
/// of each in-progress build so restart can still finish/refund it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedGuildWarState {
    members: BTreeSet<i64>,
    managers: BTreeSet<i64>,
    slots: BTreeMap<i32, BTreeMap<i32, i64>>,
    stocked: bool,
    stock: BTreeMap<i64, i64>,
    prepay: BTreeMap<i64, i64>,
    building: BTreeMap<i64, BuildJob>,
    cannon_of: BTreeMap<i64, i64>,
    vehicle_of: BTreeMap<i64, i64>,
    next_build_token: i64,
    build_rooms: BTreeMap<i64, i64>,
}

impl PersistedGuildWarState {
    fn from_state(state: &GuildWarState, build_rooms: BTreeMap<i64, i64>) -> Self {
        let slots = state
            .slots
            .iter()
            .map(|(tool_type, slots)| (tool_type.as_i32(), slots.clone()))
            .collect();
        Self {
            members: state.members.clone(),
            managers: state.managers.clone(),
            slots,
            stocked: state.stocked,
            stock: state.stock.clone(),
            prepay: state.prepay.clone(),
            building: state.building.clone(),
            cannon_of: state.cannon_of.clone(),
            vehicle_of: state.vehicle_of.clone(),
            next_build_token: state.next_build_token,
            build_rooms,
        }
    }

    fn validate(&self) -> Result<(), &'static str> {
        if self.members.iter().any(|role| *role <= 0) {
            return Err("invalid guild member");
        }
        if self
            .managers
            .iter()
            .any(|role| !self.members.contains(role))
        {
            return Err("manager is not a member");
        }
        let mut holders = BTreeSet::new();
        for (tool_id, slots) in &self.slots {
            let tool_type = WartimeToolType::from_i32(*tool_id);
            if !matches!(
                tool_type,
                WartimeToolType::Firearm | WartimeToolType::Vehicle
            ) {
                return Err("invalid tool page");
            }
            for (index, holder) in slots {
                if !valid_slot(tool_type, *index) {
                    return Err("invalid tool slot");
                }
                if *holder <= 0 || !self.members.contains(holder) || !holders.insert(*holder) {
                    return Err("invalid tool slot holder");
                }
            }
        }
        if self
            .stock
            .iter()
            .any(|(item, count)| *item <= 0 || *count < 0)
        {
            return Err("invalid warehouse stock");
        }
        if self
            .prepay
            .iter()
            .any(|(role, item)| *role <= 0 || !self.members.contains(role) || *item <= 0)
        {
            return Err("invalid prepay reservation");
        }
        for (role, job) in &self.building {
            if *role <= 0
                || job.role != *role
                || !self.members.contains(role)
                || job.item <= 0
                || job.config_id <= 0
                || job.token <= 0
                || job.pos.iter().any(|value| !value.is_finite())
                || !job.face.is_finite()
            {
                return Err("invalid build job");
            }
        }
        if self.next_build_token < 0
            || self
                .building
                .values()
                .any(|job| job.token > self.next_build_token)
        {
            return Err("invalid build token");
        }
        for (role, uid) in self.cannon_of.iter().chain(self.vehicle_of.iter()) {
            if *role <= 0 || !self.members.contains(role) || *uid <= 0 {
                return Err("invalid machine owner");
            }
        }
        if self
            .build_rooms
            .iter()
            .any(|(role, room)| !self.building.contains_key(role) || *room <= 0)
        {
            return Err("invalid build room link");
        }
        Ok(())
    }

    fn into_parts(self) -> (GuildWarState, BTreeMap<i64, i64>) {
        let slots = self
            .slots
            .into_iter()
            .map(|(tool_id, slots)| (WartimeToolType::from_i32(tool_id), slots))
            .collect();
        (
            GuildWarState {
                members: self.members,
                managers: self.managers,
                slots,
                stocked: self.stocked,
                stock: self.stock,
                prepay: self.prepay,
                building: self.building,
                cannon_of: self.cannon_of,
                vehicle_of: self.vehicle_of,
                next_build_token: self.next_build_token,
            },
            self.build_rooms,
        )
    }

    fn decode(bytes: &[u8]) -> Result<(GuildWarState, BTreeMap<i64, i64>), serde_json::Error> {
        use serde::de::Error as _;
        let snapshot: Self = serde_json::from_slice(bytes)?;
        snapshot.validate().map_err(serde_json::Error::custom)?;
        Ok(snapshot.into_parts())
    }

    fn encode(
        state: &GuildWarState,
        build_rooms: BTreeMap<i64, i64>,
    ) -> Result<Vec<u8>, serde_json::Error> {
        use serde::de::Error as _;
        let snapshot = Self::from_state(state, build_rooms);
        snapshot.validate().map_err(serde_json::Error::custom)?;
        serde_json::to_vec(&snapshot)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TakenMachines {
    pub returned_prepay: Option<i64>,
    pub canceled_build: Option<BuildJob>,
    pub cannon: Option<i64>,
    pub vehicle: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GuildWarState {
    pub members: BTreeSet<i64>,
    pub managers: BTreeSet<i64>,
    pub slots: BTreeMap<WartimeToolType, BTreeMap<i32, i64>>,
    pub stocked: bool,
    pub stock: BTreeMap<i64, i64>,
    pub prepay: BTreeMap<i64, i64>,
    pub building: BTreeMap<i64, BuildJob>,
    pub cannon_of: BTreeMap<i64, i64>,
    pub vehicle_of: BTreeMap<i64, i64>,
    next_build_token: i64,
}

impl Default for GuildWarState {
    fn default() -> Self {
        Self::new([], [])
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AssignOutcome {
    pub result: i32,
    pub tool_type: WartimeToolType,
    pub bag_index: i32,
    pub role_guild_id: i64,
    pub changed: bool,
    pub slots_changed: Vec<(WartimeToolType, i32)>,
    pub permission_changed: Vec<i64>,
    pub taken: TakenMachines,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExchangeOutcome {
    pub result: i32,
    pub tool_type: WartimeToolType,
    pub src_bag_index: i32,
    pub target_bag_index: i32,
    pub changed: bool,
    pub slots_changed: Vec<(WartimeToolType, i32)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepayOutcome {
    pub result: i32,
    pub prepay_item: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelPrepayOutcome {
    pub result: i32,
    pub returned_item: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DropMemberOutcome {
    pub freed_slots: Vec<(WartimeToolType, i32)>,
    pub taken: TakenMachines,
}

impl GuildWarState {
    pub fn new(
        members: impl IntoIterator<Item = i64>,
        managers: impl IntoIterator<Item = i64>,
    ) -> Self {
        Self {
            members: members.into_iter().collect(),
            managers: managers.into_iter().collect(),
            slots: BTreeMap::new(),
            stocked: false,
            stock: BTreeMap::new(),
            prepay: BTreeMap::new(),
            building: BTreeMap::new(),
            cannon_of: BTreeMap::new(),
            vehicle_of: BTreeMap::new(),
            next_build_token: 0,
        }
    }

    pub fn has_right(&self, role: i64) -> bool {
        self.members.contains(&role) && self.managers.contains(&role)
    }

    pub fn holder(&self, tool_type: WartimeToolType, index: i32) -> i64 {
        self.slots
            .get(&tool_type)
            .and_then(|slots| slots.get(&index))
            .copied()
            .filter(|role| *role != 0 && self.members.contains(role))
            .unwrap_or(0)
    }

    pub fn tool_of(&self, role: i64) -> WartimeToolType {
        if role == 0 || !self.members.contains(&role) {
            return WartimeToolType::None;
        }
        for tool_type in [WartimeToolType::Firearm, WartimeToolType::Vehicle] {
            if let Some(slots) = self.slots.get(&tool_type) {
                if slots
                    .iter()
                    .any(|(index, holder)| *holder == role && valid_slot(tool_type, *index))
                {
                    return tool_type;
                }
            }
        }
        WartimeToolType::None
    }

    pub fn slots_of(&self, role: i64) -> Vec<(WartimeToolType, i32)> {
        let mut result = Vec::new();
        for tool_type in [WartimeToolType::Firearm, WartimeToolType::Vehicle] {
            if let Some(slots) = self.slots.get(&tool_type) {
                for (index, holder) in slots {
                    if *holder == role && valid_slot(tool_type, *index) {
                        result.push((tool_type, *index));
                    }
                }
            }
        }
        result
    }

    fn ensure_stocked(&mut self, config: &WarConfig) {
        if !self.stocked {
            self.stock = config.initial_stock.clone();
            self.stocked = true;
        }
    }

    fn return_prepay(&mut self, role: i64) -> Option<i64> {
        let item = self.prepay.remove(&role)?;
        *self.stock.entry(item).or_insert(0) += 1;
        Some(item)
    }

    /// `TakeMachinesAsync`: reservation and in-progress build return to the warehouse, the
    /// member's standing cannon/vehicle are handed back to the caller to remove.
    pub fn take_machines(&mut self, role: i64) -> TakenMachines {
        let mut taken = TakenMachines {
            returned_prepay: self.return_prepay(role),
            ..TakenMachines::default()
        };
        if let Some(build) = self.building.remove(&role) {
            *self.stock.entry(build.item).or_insert(0) += 1;
            taken.canceled_build = Some(build);
        }
        taken.cannon = self.cannon_of.remove(&role);
        taken.vehicle = self.vehicle_of.remove(&role);
        taken
    }

    /// Machine destruction: clear the owner's slot's `roleUsingToolId` only when it named
    /// this machine (upstream `MachineGoneAsync`).
    pub fn machine_gone(&mut self, role: i64, machine: i64) -> bool {
        let mut gone = false;
        if self.cannon_of.get(&role) == Some(&machine) {
            self.cannon_of.remove(&role);
            gone = true;
        }
        if self.vehicle_of.get(&role) == Some(&machine) {
            self.vehicle_of.remove(&role);
            gone = true;
        }
        gone
    }

    /// `MachineOf`: the standing machine of the member's page (`roleUsingToolId`).
    pub fn machine_of(&self, site: &MachineSite, role: i64, tool_type: WartimeToolType) -> i64 {
        let uid = match tool_type {
            WartimeToolType::Firearm => self.cannon_of.get(&role).copied(),
            WartimeToolType::Vehicle => self.vehicle_of.get(&role).copied(),
            WartimeToolType::None => None,
        };
        uid.filter(|uid| site.standing(*uid)).unwrap_or(0)
    }

    /// 32270: reserve one cannon item from the warehouse.
    pub fn prepay(
        &mut self,
        config: &WarConfig,
        ctx: &WarRoomContext,
        role: i64,
        item: i64,
    ) -> PrepayOutcome {
        let result = if !self.members.contains(&role) {
            ERROR_TERRITORY_GUILD
        } else if ctx.war_side() <= 0 {
            ERROR_FEATURE_UNAVAILABLE
        } else if config.cannon_for_item(item).is_none() {
            ERROR_PARAMETER
        } else if self.tool_of(role) != WartimeToolType::Firearm {
            ERROR_GUILD_PERMISSION
        } else {
            0
        };
        if result != 0 {
            return PrepayOutcome {
                result,
                prepay_item: None,
            };
        }
        self.ensure_stocked(config);
        let available = self.stock.get(&item).copied().unwrap_or(0)
            + i64::from(self.prepay.get(&role) == Some(&item));
        if available <= 0 {
            return PrepayOutcome {
                result: ERROR_GUILD_SUPPLIES,
                prepay_item: None,
            };
        }
        self.return_prepay(role);
        *self.stock.entry(item).or_insert(0) -= 1;
        self.prepay.insert(role, item);
        PrepayOutcome {
            result: 0,
            prepay_item: Some(item),
        }
    }

    /// 32272: Esc on the blueprint returns the reservation; nothing held is still 0.
    pub fn cancel_prepay(&mut self, role: i64) -> CancelPrepayOutcome {
        if !self.members.contains(&role) {
            return CancelPrepayOutcome {
                result: ERROR_TERRITORY_GUILD,
                returned_item: None,
            };
        }
        CancelPrepayOutcome {
            result: 0,
            returned_item: self.return_prepay(role),
        }
    }

    /// 32282: set or clear (`target_role == 0`) one slot of a Tactics page.
    pub fn assign_tool(
        &mut self,
        actor: i64,
        tool_type: WartimeToolType,
        bag_index: i32,
        target_role: i64,
    ) -> AssignOutcome {
        let refused = |result: i32| AssignOutcome {
            result,
            tool_type,
            bag_index,
            role_guild_id: target_role,
            changed: false,
            slots_changed: Vec::new(),
            permission_changed: Vec::new(),
            taken: TakenMachines::default(),
        };
        if !self.members.contains(&actor) {
            return refused(ERROR_TERRITORY_GUILD);
        }
        if !self.has_right(actor) {
            return refused(ERROR_GUILD_PERMISSION);
        }
        if !valid_slot(tool_type, bag_index) {
            return refused(ERROR_PARAMETER);
        }
        if target_role != 0 && !self.members.contains(&target_role) {
            return refused(ERROR_GUILD_MEMBER_MISSING);
        }
        let before = self.holder(tool_type, bag_index);
        if target_role != 0
            && target_role != before
            && self.tool_of(target_role) != WartimeToolType::None
        {
            return refused(ERROR_PARAMETER);
        }
        if before == target_role {
            return AssignOutcome {
                result: 0,
                tool_type,
                bag_index,
                role_guild_id: target_role,
                changed: false,
                slots_changed: Vec::new(),
                permission_changed: Vec::new(),
                taken: TakenMachines::default(),
            };
        }
        {
            let slots = self.slots.entry(tool_type).or_default();
            if target_role == 0 {
                slots.remove(&bag_index);
            } else {
                slots.insert(bag_index, target_role);
            }
        }
        let taken = if before != 0 {
            self.take_machines(before)
        } else {
            TakenMachines::default()
        };
        let mut permission_changed = Vec::new();
        if before != 0 {
            permission_changed.push(before);
        }
        if target_role != 0 {
            permission_changed.push(target_role);
        }
        AssignOutcome {
            result: 0,
            tool_type,
            bag_index,
            role_guild_id: target_role,
            changed: true,
            slots_changed: vec![(tool_type, bag_index)],
            permission_changed,
            taken,
        }
    }

    /// 32283: swap two slots of one page (an empty slot moves the name).
    pub fn exchange_tool(
        &mut self,
        actor: i64,
        tool_type: WartimeToolType,
        src_bag_index: i32,
        target_bag_index: i32,
    ) -> ExchangeOutcome {
        let refused = |result: i32| ExchangeOutcome {
            result,
            tool_type,
            src_bag_index,
            target_bag_index,
            changed: false,
            slots_changed: Vec::new(),
        };
        if !self.members.contains(&actor) {
            return refused(ERROR_TERRITORY_GUILD);
        }
        if !self.has_right(actor) {
            return refused(ERROR_GUILD_PERMISSION);
        }
        if !valid_slot(tool_type, src_bag_index)
            || !valid_slot(tool_type, target_bag_index)
            || src_bag_index == target_bag_index
        {
            return refused(ERROR_PARAMETER);
        }
        let source = self.holder(tool_type, src_bag_index);
        let destination = self.holder(tool_type, target_bag_index);
        if source == destination {
            return ExchangeOutcome {
                result: 0,
                tool_type,
                src_bag_index,
                target_bag_index,
                changed: false,
                slots_changed: Vec::new(),
            };
        }
        let slots = self.slots.entry(tool_type).or_default();
        if destination == 0 {
            slots.remove(&src_bag_index);
        } else {
            slots.insert(src_bag_index, destination);
        }
        if source == 0 {
            slots.remove(&target_bag_index);
        } else {
            slots.insert(target_bag_index, source);
        }
        ExchangeOutcome {
            result: 0,
            tool_type,
            src_bag_index,
            target_bag_index,
            changed: true,
            slots_changed: vec![(tool_type, src_bag_index), (tool_type, target_bag_index)],
        }
    }

    /// Member leaves/is removed: free every valid slot and take their machines back.
    pub fn drop_member(&mut self, role: i64) -> DropMemberOutcome {
        self.members.remove(&role);
        self.managers.remove(&role);
        let mut freed_slots = Vec::new();
        for (tool_type, slots) in &mut self.slots {
            let held: Vec<i32> = slots
                .iter()
                .filter_map(|(index, holder)| (*holder == role).then_some(*index))
                .collect();
            for index in held {
                slots.remove(&index);
                if valid_slot(*tool_type, index) {
                    freed_slots.push((*tool_type, index));
                }
            }
        }
        let taken = self.take_machines(role);
        DropMemberOutcome { freed_slots, taken }
    }
}

// ---------------------------------------------------------------------------
// Machine units and pure transitions.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CannonUnit {
    pub uid: i64,
    pub room_id: i64,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub face: f32,
    pub npc_id: i64,
    pub builder: i64,
    pub camp: i64,
    pub guild: i64,
    pub config_id: i64,
    pub hp: i64,
    pub max_hp: i64,
    pub bullets: i64,
    pub cd_start_ms: i64,
    pub ready_ms: i64,
    pub operator: Option<i64>,
    pub removed: bool,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct VehicleUnit {
    pub uid: i64,
    pub room_id: i64,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub face: f32,
    pub owner: i64,
    pub camp: i64,
    pub guild: i64,
    pub npc_id: i64,
    pub hp: i64,
    pub max_hp: i64,
    pub seat_rows: Vec<i64>,
    pub seat_types: Vec<i64>,
    pub seats: Vec<Option<i64>>,
    pub fire_dirs: BTreeMap<i32, f32>,
    pub removed: bool,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RepairZone {
    pub uid: i64,
    pub room_id: i64,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub face: f32,
    pub owner: i64,
    pub camp: i64,
    pub guild: i64,
    pub radius: f64,
    pub born_ms: i64,
    pub end_ms: i64,
    pub removed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MachineKind {
    Cannon,
    Vehicle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestroyedMachine {
    pub uid: i64,
    pub kind: MachineKind,
    pub owner: i64,
    pub camp: i64,
    pub guild: i64,
    pub ejected: Vec<i64>,
    pub repair_ended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DamageOutcome {
    Ignored,
    Damaged {
        hp: i64,
        max_hp: i64,
        destroyed: Option<DestroyedMachine>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CannonChange {
    Entered {
        uid: i64,
        config_id: i64,
        bullets: i64,
        ready_ms: i64,
    },
    Left {
        uid: i64,
    },
    Fired {
        uid: i64,
        skill_id: i64,
        bullets: i64,
        cd_start_ms: i64,
        ready_ms: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CannonOutcome {
    pub result: i32,
    pub change: Option<CannonChange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VehicleChange {
    Boarded {
        uid: i64,
        seat: i32,
        seat_type: i64,
        change_3c: Option<i64>,
    },
    Left {
        uid: i64,
        seat: i32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VehicleOutcome {
    pub result: i32,
    pub change: Option<VehicleChange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatChangeOutcome {
    pub seat_idx: i32,
    pub result: i32,
    pub change_3c: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VehicleButtonOutcome {
    pub result: i32,
    pub left: Option<(i64, i32)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VehicleFaceSync {
    Ignored,
    Driver { face: f32 },
    Gunner { seat: i32, face: f32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildBeginOutcome {
    pub result: i32,
    pub item_id: Option<i64>,
    pub config_id: Option<i64>,
    pub token: Option<i64>,
    pub complete_time_ms: Option<i64>,
    pub build_time_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishBuildOutcome {
    pub ignored: bool,
    pub raised_uid: Option<i64>,
    pub refunded_item: Option<i64>,
    pub replaced_cannon: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VehicleUseOutcome {
    pub result: i32,
    pub vehicle_uid: Option<i64>,
    pub repair_zone_uid: Option<i64>,
    pub replaced_vehicle: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairTickOutcome {
    pub live: bool,
    pub ended: bool,
    pub healed: Vec<(i64, i64, i64)>,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineSite {
    pub cannons: BTreeMap<i64, CannonUnit>,
    pub vehicles: BTreeMap<i64, VehicleUnit>,
    pub repair_zones: BTreeMap<i64, RepairZone>,
    /// Vehicles carrying the repair zone's buff (`_repairing`).
    pub repairing: BTreeMap<i64, i64>,
    /// Summon-platform activators; only used to refuse boarding, as upstream `_activators`.
    pub activators: BTreeSet<i64>,
    next_uid: i64,
}

fn validate_room_snapshot(site: &MachineSite, room_id: i64) -> Result<(), &'static str> {
    if site.next_uid < 0 {
        return Err("negative room uid cursor");
    }
    let mut max_uid = 0_i64;
    for (uid, cannon) in &site.cannons {
        max_uid = max_uid.max(*uid);
        if *uid <= 0
            || cannon.uid != *uid
            || cannon.room_id != room_id
            || cannon.x.is_nan()
            || cannon.y.is_nan()
            || cannon.z.is_nan()
            || cannon.face.is_nan()
            || !cannon.x.is_finite()
            || !cannon.y.is_finite()
            || !cannon.z.is_finite()
            || !cannon.face.is_finite()
            || cannon.max_hp <= 0
            || cannon.hp < 0
            || cannon.hp > cannon.max_hp
            || cannon.bullets < 0
            || cannon.builder <= 0
            || cannon.npc_id <= 0
            || cannon.config_id <= 0
        {
            return Err("invalid cannon unit");
        }
    }
    for (uid, vehicle) in &site.vehicles {
        max_uid = max_uid.max(*uid);
        if *uid <= 0
            || vehicle.uid != *uid
            || vehicle.room_id != room_id
            || !vehicle.x.is_finite()
            || !vehicle.y.is_finite()
            || !vehicle.z.is_finite()
            || !vehicle.face.is_finite()
            || vehicle.max_hp <= 0
            || vehicle.hp < 0
            || vehicle.hp > vehicle.max_hp
            || vehicle.owner <= 0
            || vehicle.npc_id <= 0
            || vehicle.seats.len() != vehicle.seat_rows.len()
            || vehicle.seats.len() != vehicle.seat_types.len()
            || vehicle.seats.iter().flatten().any(|role| *role <= 0)
            || vehicle.fire_dirs.iter().any(|(seat, face)| {
                *seat < 0 || *seat as usize >= vehicle.seats.len() || !face.is_finite()
            })
        {
            return Err("invalid vehicle unit");
        }
    }
    for (uid, zone) in &site.repair_zones {
        max_uid = max_uid.max(*uid);
        if *uid <= 0
            || zone.uid != *uid
            || zone.room_id != room_id
            || !zone.x.is_finite()
            || !zone.y.is_finite()
            || !zone.z.is_finite()
            || !zone.face.is_finite()
            || !zone.radius.is_finite()
            || zone.radius <= 0.0
            || zone.owner <= 0
            || zone.end_ms < zone.born_ms
        {
            return Err("invalid repair zone");
        }
    }
    if max_uid > site.next_uid {
        return Err("room uid cursor behind units");
    }
    if site
        .repairing
        .iter()
        .any(|(uid, zone)| *uid <= 0 || *zone <= 0 || !site.vehicles.contains_key(uid))
    {
        return Err("invalid repairing link");
    }
    if site.activators.iter().any(|role| *role <= 0) {
        return Err("invalid activator");
    }
    Ok(())
}

fn decode_room_state(bytes: &[u8], room_id: i64) -> Result<MachineSite, serde_json::Error> {
    use serde::de::Error as _;
    let site: MachineSite = serde_json::from_slice(bytes)?;
    validate_room_snapshot(&site, room_id).map_err(serde_json::Error::custom)?;
    Ok(site)
}

fn encode_room_state(site: &MachineSite, room_id: i64) -> Result<Vec<u8>, serde_json::Error> {
    use serde::de::Error as _;
    validate_room_snapshot(site, room_id).map_err(serde_json::Error::custom)?;
    serde_json::to_vec(site)
}

impl MachineSite {
    fn alloc_uid(&mut self) -> i64 {
        self.next_uid += 1;
        self.next_uid
    }

    pub fn standing(&self, uid: i64) -> bool {
        self.cannons.get(&uid).is_some_and(|cannon| !cannon.removed)
            || self
                .vehicles
                .get(&uid)
                .is_some_and(|vehicle| !vehicle.removed)
    }

    pub fn cannon_operated_by(&self, role: i64) -> Option<i64> {
        self.cannons.values().find_map(|cannon| {
            (!cannon.removed && cannon.operator == Some(role)).then_some(cannon.uid)
        })
    }

    fn rider_of(&self, role: i64) -> Option<(i64, usize)> {
        self.vehicles.values().find_map(|vehicle| {
            if vehicle.removed {
                return None;
            }
            vehicle
                .seats
                .iter()
                .position(|seat| *seat == Some(role))
                .map(|seat| (vehicle.uid, seat))
        })
    }

    fn leave_cannon(&mut self, role: i64) {
        for cannon in self.cannons.values_mut() {
            if cannon.operator == Some(role) {
                cannon.operator = None;
            }
        }
    }

    fn leave_vehicle(&mut self, role: i64) -> Option<(i64, i32)> {
        let (uid, seat) = self.rider_of(role)?;
        if let Some(vehicle) = self.vehicles.get_mut(&uid) {
            vehicle.seats[seat] = None;
            vehicle.fire_dirs.remove(&(seat as i32));
        }
        Some((uid, seat as i32))
    }

    pub fn remove_cannon(&mut self, uid: i64) {
        if let Some(cannon) = self.cannons.get_mut(&uid) {
            cannon.removed = true;
            cannon.operator = None;
        }
    }

    pub fn remove_vehicle(&mut self, uid: i64) {
        if let Some(vehicle) = self.vehicles.get_mut(&uid) {
            vehicle.removed = true;
            vehicle.seats.fill(None);
            vehicle.fire_dirs.clear();
        }
        self.repairing.remove(&uid);
    }

    /// `MachineSite.CheckPlace` (LC_GVGBuildCannon): battle room, build radius +3 m,
    /// walkable ground when a nav grid exists, and other cannons' exclusive radius doubled.
    pub fn check_cannon_place(
        &self,
        ctx: &WarRoomContext,
        actor: &ActorState,
        cannon: &GvgCannonConfig,
        pos: [f32; 3],
        nav_walkable: Option<bool>,
    ) -> i32 {
        if actor.role_id <= 0 || ctx.war_side() <= 0 {
            return ERROR_GUILD_CANNON_PLACE;
        }
        let reach = cannon.build_radius as f64 / 100.0 + 3.0;
        if horizontal_distance(actor.pos, pos) > reach {
            return ERROR_GUILD_CANNON_PLACE;
        }
        if nav_walkable == Some(false) {
            return ERROR_GUILD_CANNON_PLACE;
        }
        let exclusive = cannon.exclusive_radius as f64 / 100.0;
        for other in self.cannons.values() {
            if other.removed || other.room_id != ctx.room_id {
                continue;
            }
            if horizontal_distance([other.x, other.y, other.z], pos) < exclusive * 2.0 {
                return ERROR_GUILD_CANNON_PLACE;
            }
        }
        0
    }

    /// 32271: confirm the blueprint. The reserved item is consumed and the build job starts.
    #[allow(clippy::too_many_arguments)]
    pub fn begin_build_cannon(
        &mut self,
        config: &WarConfig,
        guild: &mut GuildWarState,
        ctx: &WarRoomContext,
        actor: ActorState,
        pos: Option<[f32; 3]>,
        face: f32,
        now_ms: i64,
        nav_walkable: Option<bool>,
    ) -> BuildBeginOutcome {
        let refused = |result: i32| BuildBeginOutcome {
            result,
            item_id: None,
            config_id: None,
            token: None,
            complete_time_ms: None,
            build_time_ms: None,
        };
        let role = actor.role_id;
        if !guild.members.contains(&role) {
            return refused(ERROR_TERRITORY_GUILD);
        }
        if ctx.war_side() <= 0 {
            return refused(ERROR_FEATURE_UNAVAILABLE);
        }
        let item = guild.prepay.get(&role).copied().unwrap_or(0);
        let cannon = config.cannon_for_item(item).cloned();
        if cannon.is_none() || pos.is_none() || guild.building.contains_key(&role) {
            return refused(ERROR_PARAMETER);
        }
        let cannon = cannon.unwrap();
        let pos = pos.unwrap();
        let code = self.check_cannon_place(ctx, &actor, &cannon, pos, nav_walkable);
        if code != 0 {
            return refused(code);
        }
        guild.prepay.remove(&role);
        guild.next_build_token += 1;
        let token = guild.next_build_token;
        let build_ms = cannon.build_time_ms.max(0);
        let complete_time_ms = now_ms.saturating_add(build_ms);
        guild.building.insert(
            role,
            BuildJob {
                role,
                token,
                item,
                config_id: cannon.id,
                pos,
                face,
                complete_time_ms,
            },
        );
        BuildBeginOutcome {
            result: 0,
            item_id: Some(item),
            config_id: Some(cannon.id),
            token: Some(token),
            complete_time_ms: Some(complete_time_ms),
            build_time_ms: Some(build_ms),
        }
    }

    fn raise_cannon(
        &mut self,
        config: &WarConfig,
        ctx: &WarRoomContext,
        builder: i64,
        cannon_cfg: &GvgCannonConfig,
        pos: [f32; 3],
        face: f32,
    ) -> Option<i64> {
        if ctx.war_side() <= 0 || builder == 0 {
            return None;
        }
        config.npcs.get(&cannon_cfg.npc_id)?;
        let max_hp = config.machine_max_hp(cannon_cfg.npc_id)?;
        let uid = self.alloc_uid();
        self.cannons.insert(
            uid,
            CannonUnit {
                uid,
                room_id: ctx.room_id,
                x: pos[0],
                y: pos[1],
                z: pos[2],
                face,
                npc_id: cannon_cfg.npc_id,
                builder,
                camp: ctx.camp,
                guild: ctx.guild,
                config_id: cannon_cfg.id,
                hp: max_hp,
                max_hp,
                bullets: cannon_cfg.bullet_num_limit,
                cd_start_ms: 0,
                ready_ms: 0,
                operator: None,
                removed: false,
            },
        );
        Some(uid)
    }

    /// Build timer fires: raise the cannon for a living builder still in the battle with the
    /// Firearm slot, otherwise refund the item; the previous standing cannon is destroyed.
    #[allow(clippy::too_many_arguments)]
    pub fn finish_build_cannon(
        &mut self,
        config: &WarConfig,
        guild: &mut GuildWarState,
        ctx: &WarRoomContext,
        actor: Option<ActorState>,
        role: i64,
        token: i64,
    ) -> FinishBuildOutcome {
        let Some(job) = guild.building.get(&role).cloned() else {
            return FinishBuildOutcome {
                ignored: true,
                raised_uid: None,
                refunded_item: None,
                replaced_cannon: None,
            };
        };
        if job.token != token {
            return FinishBuildOutcome {
                ignored: true,
                raised_uid: None,
                refunded_item: None,
                replaced_cannon: None,
            };
        }
        guild.building.remove(&role);
        let here =
            actor.is_some_and(|actor| actor.role_id == role && actor.alive && ctx.war_side() > 0);
        let mut raised = if here {
            config.cannons.get(&job.config_id).and_then(|cannon_cfg| {
                self.raise_cannon(config, ctx, role, cannon_cfg, job.pos, job.face)
            })
        } else {
            None
        };
        if !guild.members.contains(&role) {
            if let Some(uid) = raised {
                self.remove_cannon(uid);
            }
            return FinishBuildOutcome {
                ignored: false,
                raised_uid: None,
                refunded_item: None,
                replaced_cannon: None,
            };
        }
        if raised.is_some() && guild.tool_of(role) != WartimeToolType::Firearm {
            if let Some(uid) = raised {
                self.remove_cannon(uid);
            }
            raised = None;
        }
        if let Some(uid) = raised {
            let old = guild.cannon_of.insert(role, uid);
            let replaced = old.filter(|old| *old != uid);
            if let Some(old) = replaced {
                self.remove_cannon(old);
            }
            FinishBuildOutcome {
                ignored: false,
                raised_uid: Some(uid),
                refunded_item: None,
                replaced_cannon: replaced,
            }
        } else {
            *guild.stock.entry(job.item).or_insert(0) += 1;
            FinishBuildOutcome {
                ignored: false,
                raised_uid: None,
                refunded_item: Some(job.item),
                replaced_cannon: None,
            }
        }
    }

    /// 32281: one vehicle/repair item leaves the warehouse. A vehicle stands 2 m in front of
    /// its owner (inferred upstream script); one per member, a second replaces the first.
    pub fn use_vehicle_item(
        &mut self,
        config: &WarConfig,
        guild: &mut GuildWarState,
        ctx: &WarRoomContext,
        actor: ActorState,
        item: i64,
        now_ms: i64,
    ) -> VehicleUseOutcome {
        let refused = |result: i32| VehicleUseOutcome {
            result,
            vehicle_uid: None,
            repair_zone_uid: None,
            replaced_vehicle: None,
        };
        let role = actor.role_id;
        if !guild.members.contains(&role) {
            return refused(ERROR_TERRITORY_GUILD);
        }
        if ctx.war_side() <= 0 {
            return refused(ERROR_FEATURE_UNAVAILABLE);
        }
        let npc = config.vehicle_npc_for_item(item);
        let repair = if npc == 0 {
            config.repair_skill_for_item(item)
        } else {
            0
        };
        if npc == 0 && repair == 0 {
            return refused(ERROR_PARAMETER);
        }
        if guild.tool_of(role) != WartimeToolType::Vehicle {
            return refused(ERROR_GUILD_PERMISSION);
        }
        guild.ensure_stocked(config);
        if guild.stock.get(&item).copied().unwrap_or(0) <= 0 {
            return refused(ERROR_GUILD_SUPPLIES);
        }
        *guild.stock.entry(item).or_insert(0) -= 1;

        if repair != 0 {
            let Some(skill) = config.skills.get(&repair) else {
                *guild.stock.entry(item).or_insert(0) += 1;
                return refused(ERROR_FEATURE_UNAVAILABLE);
            };
            if !config.npcs.contains_key(&REPAIR_ZONE_NPC) {
                *guild.stock.entry(item).or_insert(0) += 1;
                return refused(ERROR_FEATURE_UNAVAILABLE);
            }
            let uid = self.alloc_uid();
            let seconds = config.repair_seconds_for_item(item);
            self.repair_zones.insert(
                uid,
                RepairZone {
                    uid,
                    room_id: ctx.room_id,
                    x: actor.pos[0],
                    y: actor.pos[1],
                    z: actor.pos[2],
                    face: actor.face,
                    owner: role,
                    camp: ctx.camp,
                    guild: ctx.guild,
                    radius: skill.distance_max.max(1) as f64 / 100.0,
                    born_ms: now_ms,
                    end_ms: now_ms.saturating_add(seconds.saturating_mul(1000)),
                    removed: false,
                },
            );
            return VehicleUseOutcome {
                result: 0,
                vehicle_uid: None,
                repair_zone_uid: Some(uid),
                replaced_vehicle: None,
            };
        }

        let Some((_, vehicle_cfg)) = config.vehicle_config_for_npc(npc) else {
            *guild.stock.entry(item).or_insert(0) += 1;
            return refused(ERROR_FEATURE_UNAVAILABLE);
        };
        let Some(max_hp) = config.machine_max_hp(npc) else {
            *guild.stock.entry(item).or_insert(0) += 1;
            return refused(ERROR_FEATURE_UNAVAILABLE);
        };
        let rad = actor.face.to_radians();
        let spot = [
            actor.pos[0] + 2.0 * rad.sin(),
            actor.pos[1],
            actor.pos[2] + 2.0 * rad.cos(),
        ];
        let seat_rows = vehicle_cfg.seats.clone();
        let seat_types = seat_rows
            .iter()
            .map(|row| {
                config
                    .vehicle_seats
                    .get(row)
                    .map(|seat| seat.seat_type)
                    .unwrap_or(0)
            })
            .collect::<Vec<_>>();
        let seats = vec![None; seat_rows.len()];
        let uid = self.alloc_uid();
        self.vehicles.insert(
            uid,
            VehicleUnit {
                uid,
                room_id: ctx.room_id,
                x: spot[0],
                y: spot[1],
                z: spot[2],
                face: actor.face,
                owner: role,
                camp: ctx.camp,
                guild: ctx.guild,
                npc_id: npc,
                hp: max_hp,
                max_hp,
                seat_rows,
                seat_types,
                seats,
                fire_dirs: BTreeMap::new(),
                removed: false,
            },
        );
        let old = guild.vehicle_of.insert(role, uid);
        let replaced = old.filter(|old| *old != uid);
        if let Some(old) = replaced {
            self.remove_vehicle(old);
        }
        VehicleUseOutcome {
            result: 0,
            vehicle_uid: Some(uid),
            repair_zone_uid: None,
            replaced_vehicle: replaced,
        }
    }

    /// 32700 on a cannon: enter, exit, or refuse.
    pub fn cannon_interact(
        &mut self,
        config: &WarConfig,
        ctx: &WarRoomContext,
        actor: ActorState,
        cannon_uid: i64,
        interaction_id: i64,
    ) -> CannonOutcome {
        let refused = |result: i32| CannonOutcome {
            result,
            change: None,
        };
        let Some(cannon) = self.cannons.get(&cannon_uid).cloned() else {
            return refused(ERROR_NPC_MISSING);
        };
        let Some(cfg) = config.cannons.get(&cannon.config_id) else {
            return refused(ERROR_NPC_MISSING);
        };
        let operating = self.cannon_operated_by(actor.role_id);
        if let Some(operating_uid) = operating {
            if operating_uid != cannon_uid || interaction_id != cfg.exit_interact_id {
                return refused(ERROR_NPC_PARAMETER);
            }
            self.leave_cannon(actor.role_id);
            return CannonOutcome {
                result: 0,
                change: Some(CannonChange::Left { uid: cannon_uid }),
            };
        }
        if actor.role_id <= 0
            || !actor.alive
            || actor.scene_loading
            || ctx.room_id != cannon.room_id
            || ctx.war_side() <= 0
            || cannon.removed
        {
            return refused(ERROR_NPC_MISSING);
        }
        let Some(npc) = config.npcs.get(&cannon.npc_id) else {
            return refused(ERROR_NPC_PARAMETER);
        };
        if !npc.interact_ids.contains(&interaction_id) {
            return refused(ERROR_NPC_PARAMETER);
        }
        let Some(interaction) = config.npc_interacts.get(&interaction_id) else {
            return refused(ERROR_NPC_PARAMETER);
        };
        let Some(status) = config.statuses.get(&interaction.status_id) else {
            return refused(ERROR_NPC_PARAMETER);
        };
        if status.status_type != CANNON_STATUS_TYPE {
            return refused(ERROR_NPC_PARAMETER);
        }
        if horizontal_distance(actor.pos, [cannon.x, cannon.y, cannon.z])
            > npc.interact_distance.max(3.0) + 1.0
        {
            return refused(ERROR_NPC_TOO_FAR);
        }
        if !config.cannon_condition_holds(
            interaction.npc_condition,
            &actor,
            &cannon,
            ctx,
            operating.is_some(),
        ) {
            return refused(ERROR_NPC_PARAMETER);
        }
        if let Some(other) = cannon.operator {
            if other != actor.role_id {
                return refused(ERROR_NPC_PARAMETER);
            }
        }
        if let Some(unit) = self.cannons.get_mut(&cannon_uid) {
            unit.operator = Some(actor.role_id);
            return CannonOutcome {
                result: 0,
                change: Some(CannonChange::Entered {
                    uid: unit.uid,
                    config_id: unit.config_id,
                    bullets: unit.bullets,
                    ready_ms: unit.ready_ms,
                }),
            };
        }
        refused(ERROR_NPC_MISSING)
    }

    /// 32703 of the cannon's operator: quit button leaves, fire button fires.
    #[allow(clippy::too_many_arguments)]
    pub fn cannon_action(
        &mut self,
        config: &WarConfig,
        actor: ActorState,
        button_id: i64,
        skill_id: Option<i64>,
        bullet_count: usize,
        now_ms: i64,
    ) -> CannonOutcome {
        let refused = |result: i32| CannonOutcome {
            result,
            change: None,
        };
        let Some(operating_uid) = self.cannon_operated_by(actor.role_id) else {
            return refused(ERROR_NPC_PARAMETER);
        };
        let Some(unit) = self.cannons.get(&operating_uid).cloned() else {
            return refused(ERROR_NPC_PARAMETER);
        };
        let Some(cfg) = config.cannons.get(&unit.config_id) else {
            return refused(ERROR_NPC_PARAMETER);
        };
        if !cfg.button_action_ids.contains(&button_id) {
            return refused(ERROR_NPC_PARAMETER);
        }
        let Some(button) = config.buttons.get(&button_id) else {
            return refused(ERROR_NPC_PARAMETER);
        };
        if button.button_func_type == 0 && button.quits_status {
            self.leave_cannon(actor.role_id);
            return CannonOutcome {
                result: 0,
                change: Some(CannonChange::Left { uid: operating_uid }),
            };
        }
        if button.button_func_type != FIRE_BUTTON || button.skill != cfg.skill_id {
            return refused(ERROR_NPC_PARAMETER);
        }
        if skill_id != Some(cfg.skill_id)
            || bullet_count == 0
            || bullet_count as i64 > cfg.single_shot_num.max(1)
        {
            return refused(ERROR_NPC_PARAMETER);
        }
        let Some(skill) = config.skills.get(&cfg.skill_id) else {
            return refused(ERROR_NPC_PARAMETER);
        };
        if unit.removed || !actor.alive {
            return refused(ERROR_NPC_PARAMETER);
        }
        if now_ms < unit.ready_ms {
            return refused(ERROR_SKILL_COOLDOWN);
        }
        if unit.bullets <= 0 {
            return refused(ERROR_SKILL_COST_SHORT);
        }
        let mut updated = unit;
        updated.bullets -= 1;
        updated.cd_start_ms = now_ms;
        updated.ready_ms = now_ms.saturating_add(skill.cd.max(cfg.reload_time_ms));
        let change = CannonChange::Fired {
            uid: updated.uid,
            skill_id: cfg.skill_id,
            bullets: updated.bullets,
            cd_start_ms: updated.cd_start_ms,
            ready_ms: updated.ready_ms,
        };
        self.cannons.insert(operating_uid, updated);
        CannonOutcome {
            result: 0,
            change: Some(change),
        }
    }

    /// 32700 on a vehicle: board a free seat or get off through the seat's exit action.
    pub fn vehicle_interact(
        &mut self,
        config: &WarConfig,
        ctx: &WarRoomContext,
        actor: ActorState,
        vehicle_uid: i64,
        interaction_id: i64,
    ) -> VehicleOutcome {
        let refused = |result: i32| VehicleOutcome {
            result,
            change: None,
        };
        let Some(vehicle) = self.vehicles.get(&vehicle_uid).cloned() else {
            return refused(ERROR_NPC_MISSING);
        };
        if let Some((riding_uid, seat)) = self.rider_of(actor.role_id) {
            if riding_uid == vehicle_uid {
                let seat_row = vehicle.seat_rows.get(seat).copied().unwrap_or(0);
                if config
                    .vehicle_seats
                    .get(&seat_row)
                    .is_some_and(|seat_cfg| seat_cfg.exit_npc_action == interaction_id)
                {
                    self.leave_vehicle(actor.role_id);
                    return VehicleOutcome {
                        result: 0,
                        change: Some(VehicleChange::Left {
                            uid: vehicle_uid,
                            seat: seat as i32,
                        }),
                    };
                }
            }
            return refused(ERROR_NPC_PARAMETER);
        }
        if actor.role_id <= 0
            || !actor.alive
            || actor.scene_loading
            || ctx.room_id != vehicle.room_id
            || ctx.war_side() <= 0
            || vehicle.removed
        {
            return refused(ERROR_NPC_MISSING);
        }
        let Some(npc) = config.npcs.get(&vehicle.npc_id) else {
            return refused(ERROR_NPC_PARAMETER);
        };
        if !npc.interact_ids.contains(&interaction_id) {
            return refused(ERROR_NPC_PARAMETER);
        }
        let Some(interaction) = config.npc_interacts.get(&interaction_id) else {
            return refused(ERROR_NPC_PARAMETER);
        };
        let Some(status) = config.statuses.get(&interaction.status_id) else {
            return refused(ERROR_NPC_PARAMETER);
        };
        if status.status_type != VEHICLE_STATUS_TYPE {
            return refused(ERROR_NPC_PARAMETER);
        }
        if horizontal_distance(actor.pos, [vehicle.x, vehicle.y, vehicle.z])
            > npc.interact_distance.max(3.0) + 1.0
        {
            return refused(ERROR_NPC_TOO_FAR);
        }
        let seat_i64 = interaction.status_location - 1;
        if seat_i64 < 0
            || seat_i64 as usize >= vehicle.seats.len()
            || vehicle.seats[seat_i64 as usize].is_some()
        {
            return refused(ERROR_NPC_PARAMETER);
        }
        let same_side = ctx.own_side(vehicle.camp, vehicle.guild);
        if !config.seat_condition_holds(interaction.condition, &actor, &vehicle, same_side, false)
            || !config.seat_condition_holds(
                interaction.npc_condition,
                &actor,
                &vehicle,
                same_side,
                false,
            )
        {
            return refused(ERROR_NPC_PARAMETER);
        }
        if self.cannon_operated_by(actor.role_id).is_some()
            || self.activators.contains(&actor.role_id)
        {
            return refused(ERROR_NPC_PARAMETER);
        }
        let seat = seat_i64 as usize;
        let seat_type = vehicle.seat_types.get(seat).copied().unwrap_or(0);
        let change_3c = vehicle
            .seat_rows
            .get(seat)
            .and_then(|row| config.vehicle_seats.get(row))
            .map(|seat_cfg| seat_cfg.change_3c);
        if let Some(unit) = self.vehicles.get_mut(&vehicle_uid) {
            unit.seats[seat] = Some(actor.role_id);
        }
        VehicleOutcome {
            result: 0,
            change: Some(VehicleChange::Boarded {
                uid: vehicle_uid,
                seat: seat as i32,
                seat_type,
                change_3c,
            }),
        }
    }

    /// 32708: change to another free 0-based seat.
    pub fn vehicle_change_seat(
        &mut self,
        config: &WarConfig,
        role: i64,
        target_seat: i32,
    ) -> SeatChangeOutcome {
        let refused = |result: i32| SeatChangeOutcome {
            seat_idx: target_seat,
            result,
            change_3c: None,
        };
        let Some((uid, current)) = self.rider_of(role) else {
            return refused(ERROR_NPC_PARAMETER);
        };
        let Some(vehicle) = self.vehicles.get(&uid).cloned() else {
            return refused(ERROR_NPC_PARAMETER);
        };
        let to = target_seat;
        if to < 0
            || to as usize >= vehicle.seats.len()
            || to as usize == current
            || vehicle.seats[to as usize].is_some()
        {
            return refused(ERROR_NPC_PARAMETER);
        }
        let to = to as usize;
        let change_3c = vehicle
            .seat_rows
            .get(to)
            .and_then(|row| config.vehicle_seats.get(row))
            .map(|seat_cfg| seat_cfg.change_3c);
        if let Some(unit) = self.vehicles.get_mut(&uid) {
            unit.seats[current] = None;
            unit.fire_dirs.remove(&(current as i32));
            unit.seats[to] = Some(role);
        }
        SeatChangeOutcome {
            seat_idx: to as i32,
            result: 0,
            change_3c,
        }
    }

    /// 32703 of a rider: only the seat's QuitStatus button is accepted here.
    pub fn vehicle_button(
        &mut self,
        config: &WarConfig,
        role: i64,
        button_id: i64,
    ) -> VehicleButtonOutcome {
        let Some((uid, seat)) = self.rider_of(role) else {
            return VehicleButtonOutcome {
                result: ERROR_NPC_PARAMETER,
                left: None,
            };
        };
        let Some(vehicle) = self.vehicles.get(&uid) else {
            return VehicleButtonOutcome {
                result: ERROR_NPC_PARAMETER,
                left: None,
            };
        };
        let Some(seat_row) = vehicle.seat_rows.get(seat) else {
            return VehicleButtonOutcome {
                result: ERROR_NPC_PARAMETER,
                left: None,
            };
        };
        let Some(seat_cfg) = config.vehicle_seats.get(seat_row) else {
            return VehicleButtonOutcome {
                result: ERROR_NPC_PARAMETER,
                left: None,
            };
        };
        if !seat_cfg.gameplay_btn_ids.contains(&button_id) {
            return VehicleButtonOutcome {
                result: ERROR_NPC_PARAMETER,
                left: None,
            };
        }
        let Some(button) = config.buttons.get(&button_id) else {
            return VehicleButtonOutcome {
                result: ERROR_NPC_PARAMETER,
                left: None,
            };
        };
        if button.button_func_type != 0 || !button.quits_status {
            return VehicleButtonOutcome {
                result: ERROR_NPC_PARAMETER,
                left: None,
            };
        }
        self.leave_vehicle(role);
        VehicleButtonOutcome {
            result: 0,
            left: Some((uid, seat as i32)),
        }
    }

    /// 31074: valid face range [-360, 720]; the driver turns the vehicle, a gunner aims its
    /// seat's `fire_dir`.
    pub fn vehicle_sync_face(&mut self, role: i64, face: f32) -> VehicleFaceSync {
        if !face.is_finite() || face < -360.0 || face > 720.0 {
            return VehicleFaceSync::Ignored;
        }
        let Some((uid, seat)) = self.rider_of(role) else {
            return VehicleFaceSync::Ignored;
        };
        let Some(vehicle) = self.vehicles.get_mut(&uid) else {
            return VehicleFaceSync::Ignored;
        };
        if vehicle.seat_types.get(seat).copied().unwrap_or(0) == 0 {
            vehicle.face = face;
            VehicleFaceSync::Driver { face }
        } else {
            vehicle.fire_dirs.insert(seat as i32, face);
            VehicleFaceSync::Gunner {
                seat: seat as i32,
                face,
            }
        }
    }

    /// Hostile side: an active member of the same battle room, different camp in a siege or
    /// different guild in a territory battle.
    fn hostile_to(&self, ctx: &WarRoomContext, room_id: i64, camp: i64, guild: i64) -> bool {
        ctx.room_id == room_id && ctx.war_side() > 0 && !ctx.own_side(camp, guild)
    }

    /// Damage a cannon from the opposing side. HP clamps at 0; destruction ejects the
    /// operator and removes the unit from standing.
    pub fn damage_cannon(&mut self, ctx: &WarRoomContext, uid: i64, amount: i64) -> DamageOutcome {
        let Some(cannon) = self.cannons.get(&uid).cloned() else {
            return DamageOutcome::Ignored;
        };
        if amount <= 0
            || cannon.removed
            || !self.hostile_to(ctx, cannon.room_id, cannon.camp, cannon.guild)
        {
            return DamageOutcome::Ignored;
        }
        let hp = (cannon.hp - amount).max(0);
        let destroyed = hp == 0;
        let mut destroyed_info = None;
        if let Some(unit) = self.cannons.get_mut(&uid) {
            unit.hp = hp;
            if destroyed {
                unit.removed = true;
                let ejected = unit.operator.take().into_iter().collect::<Vec<_>>();
                destroyed_info = Some(DestroyedMachine {
                    uid,
                    kind: MachineKind::Cannon,
                    owner: unit.builder,
                    camp: unit.camp,
                    guild: unit.guild,
                    ejected,
                    repair_ended: false,
                });
            }
        }
        DamageOutcome::Damaged {
            hp,
            max_hp: cannon.max_hp,
            destroyed: destroyed_info,
        }
    }

    /// Damage a vehicle from the opposing side. Destruction puts every rider on foot and
    /// ends the repair buff.
    pub fn damage_vehicle(&mut self, ctx: &WarRoomContext, uid: i64, amount: i64) -> DamageOutcome {
        let Some(vehicle) = self.vehicles.get(&uid).cloned() else {
            return DamageOutcome::Ignored;
        };
        if amount <= 0
            || vehicle.removed
            || !self.hostile_to(ctx, vehicle.room_id, vehicle.camp, vehicle.guild)
        {
            return DamageOutcome::Ignored;
        }
        let hp = (vehicle.hp - amount).max(0);
        let destroyed = hp == 0;
        let mut destroyed_info = None;
        if let Some(unit) = self.vehicles.get_mut(&uid) {
            unit.hp = hp;
            if destroyed {
                unit.removed = true;
                let ejected = unit
                    .seats
                    .iter_mut()
                    .filter_map(|seat| seat.take())
                    .collect::<Vec<_>>();
                unit.fire_dirs.clear();
                let repair_ended = self.repairing.remove(&uid).is_some();
                destroyed_info = Some(DestroyedMachine {
                    uid,
                    kind: MachineKind::Vehicle,
                    owner: unit.owner,
                    camp: unit.camp,
                    guild: unit.guild,
                    ejected,
                    repair_ended,
                });
            }
        }
        DamageOutcome::Damaged {
            hp,
            max_hp: vehicle.max_hp,
            destroyed: destroyed_info,
        }
    }

    /// One repair-zone tick (`RepairTickAsync`): same-side living vehicles inside the radius
    /// carry the buff and heal `max_hp * basis_points / 10000`, capped at max HP. The zone
    /// lives strictly before `end_ms` and ends when the room closes.
    pub fn repair_tick(
        &mut self,
        config: &WarConfig,
        zone_uid: i64,
        room_closed: bool,
        now_ms: i64,
    ) -> RepairTickOutcome {
        let Some(zone) = self.repair_zones.get(&zone_uid).cloned() else {
            return RepairTickOutcome {
                live: false,
                ended: false,
                healed: Vec::new(),
            };
        };
        if zone.removed {
            return RepairTickOutcome {
                live: false,
                ended: false,
                healed: Vec::new(),
            };
        }
        let live = !room_closed && !zone.removed && now_ms < zone.end_ms;
        let vehicle_uids = self
            .vehicles
            .iter()
            .filter(|(_, vehicle)| vehicle.room_id == zone.room_id)
            .map(|(uid, _)| *uid)
            .collect::<Vec<_>>();
        let mut healed = Vec::new();
        for uid in vehicle_uids {
            let Some(vehicle) = self.vehicles.get(&uid).cloned() else {
                continue;
            };
            let inside = live
                && !vehicle.removed
                && vehicle.camp == zone.camp
                && vehicle.guild == zone.guild
                && horizontal_distance([vehicle.x, vehicle.y, vehicle.z], [zone.x, zone.y, zone.z])
                    <= zone.radius;
            if inside {
                if self.repairing.get(&uid) != Some(&zone_uid) {
                    self.repairing.insert(uid, zone_uid);
                }
                let heal = config
                    .repair_basis_points
                    .filter(|basis| *basis > 0)
                    .map(|basis| vehicle.max_hp.saturating_mul(basis) / 10000)
                    .unwrap_or(0);
                if heal > 0 && vehicle.hp < vehicle.max_hp {
                    let before = vehicle.hp;
                    let after = vehicle.hp.saturating_add(heal).min(vehicle.max_hp);
                    if let Some(unit) = self.vehicles.get_mut(&uid) {
                        unit.hp = after;
                    }
                    healed.push((uid, before, after));
                }
            } else if self.repairing.get(&uid) == Some(&zone_uid) {
                self.repairing.remove(&uid);
            }
        }
        if live {
            return RepairTickOutcome {
                live: true,
                ended: false,
                healed,
            };
        }
        let ended_uids = self
            .repairing
            .iter()
            .filter(|(_, assigned)| **assigned == zone_uid)
            .map(|(uid, _)| *uid)
            .collect::<Vec<_>>();
        for uid in ended_uids {
            self.repairing.remove(&uid);
        }
        if let Some(zone) = self.repair_zones.get_mut(&zone_uid) {
            zone.removed = true;
        }
        RepairTickOutcome {
            live: false,
            ended: true,
            healed,
        }
    }
}

// ---------------------------------------------------------------------------
// LoopState adapters (32270 prepay, 32272 cancel, 32271 blueprint/build, 32273 status).
//
// The durable guild roster/permissions come from `GuildStore`; the active battle comes
// from the caller's `TerritoryInstance`. War-machine stock/prepay/build jobs and standing
// machines live in `WarMachineRuntime` and persist as one validated JSON BLOB per guild
// and one per battle room (`WarMachineStore`). Requests, room loads and ticks hydrate;
// every mutation saves; corrupt rows fail closed without overwrite; room/guild cleanup
// deletes the rows. Missing guild/roster/permission persistence, missing/inactive
// territory context, missing config rows and stale builders fail closed instead of
// inventing state. Role bags are not charged: the pure model reserves and refunds guild
// warehouse stock only. Projectile flight/hits, AOI and vehicle runtime remain outside
// this slice.
// ---------------------------------------------------------------------------

/// Durable war-machine runtime. `LoopState` field:
/// `war_machines: war_machines::WarMachineRuntime` (default). Guild and room snapshots are
/// hydrated from SQLite on room load / request / tick and saved after every mutation.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct WarMachineRuntime {
    guilds: BTreeMap<i64, GuildWarState>,
    sites: BTreeMap<i64, MachineSite>,
    /// `(guild_id, role_id) -> territory instance id` for in-progress builds.
    build_rooms: BTreeMap<(i64, i64), i64>,
    /// Guilds whose stored blob failed decode/validation; operations fail closed.
    corrupt_guilds: BTreeSet<i64>,
    /// Rooms whose stored blob failed decode/validation; operations fail closed.
    corrupt_rooms: BTreeSet<i64>,
    /// Deferred SQLite deletes triggered by sync cleanup paths (`remove_room`/`remove_guild`).
    pending_room_deletes: BTreeSet<i64>,
    pending_guild_deletes: BTreeSet<i64>,
    /// Sites mutated without an await point (`remove_guild`); flushed on the next LoopState
    /// operation/tick.
    dirty_rooms: BTreeSet<i64>,
}

impl WarMachineRuntime {
    pub(crate) fn guild_state(&self, guild_id: i64) -> Option<&GuildWarState> {
        self.guilds.get(&guild_id)
    }

    pub(crate) fn guild_state_mut(&mut self, guild_id: i64) -> Option<&mut GuildWarState> {
        self.guilds.get_mut(&guild_id)
    }

    pub(crate) fn site(&self, room_id: i64) -> Option<&MachineSite> {
        self.sites.get(&room_id)
    }

    pub(crate) fn site_mut(&mut self, room_id: i64) -> Option<&mut MachineSite> {
        self.sites.get_mut(&room_id)
    }

    pub(crate) fn building_room(&self, guild_id: i64, role_id: i64) -> Option<i64> {
        self.build_rooms.get(&(guild_id, role_id)).copied()
    }

    fn guild_build_rooms(&self, guild_id: i64) -> BTreeMap<i64, i64> {
        self.build_rooms
            .iter()
            .filter_map(|((guild, role), room)| (*guild == guild_id).then_some((*role, *room)))
            .collect()
    }

    fn encode_guild(
        &self,
        guild_id: i64,
        state: &GuildWarState,
    ) -> Result<Vec<u8>, serde_json::Error> {
        PersistedGuildWarState::encode(state, self.guild_build_rooms(guild_id))
    }

    fn encode_guild_with_rooms(
        guild_id: i64,
        state: &GuildWarState,
        build_rooms: &BTreeMap<(i64, i64), i64>,
    ) -> Result<Vec<u8>, serde_json::Error> {
        let rooms = build_rooms
            .iter()
            .filter_map(|((guild, role), room)| (*guild == guild_id).then_some((*role, *room)))
            .collect();
        PersistedGuildWarState::encode(state, rooms)
    }

    fn stock_items(state: &GuildWarState) -> Vec<GuildWartimeItem> {
        state
            .stock
            .iter()
            .filter(|(_, count)| **count > 0)
            .map(|(item, count)| GuildWartimeItem {
                item_id: (*item).clamp(0, i64::from(i32::MAX)) as i32,
                item_count: (*count).clamp(0, i64::from(i32::MAX)) as i32,
            })
            .collect()
    }

    /// Territory instance closed/removed: drop its standing machine site and any build
    /// room link (the next tick refunds those builds with an inactive context). The
    /// persisted room row is deleted on the next tick/hydrate flush.
    pub(crate) fn remove_room(&mut self, room_id: i64) {
        self.sites.remove(&room_id);
        let keys = self
            .build_rooms
            .iter()
            .filter(|(_, room)| **room == room_id)
            .map(|(key, _)| *key)
            .collect::<Vec<_>>();
        for key in keys {
            self.build_rooms.remove(&key);
        }
        self.dirty_rooms.remove(&room_id);
        self.corrupt_rooms.remove(&room_id);
        if room_id > 0 {
            self.pending_room_deletes.insert(room_id);
        }
    }

    /// Guild disband cleanup: remove its warehouse state and standing machines. The
    /// persisted guild row (and updated room rows) are deleted on the next tick/hydrate
    /// flush; `LoopState::delete_guild_war_machines` awaits it directly.
    pub(crate) fn remove_guild(&mut self, guild_id: i64) {
        self.guilds.remove(&guild_id);
        self.build_rooms.retain(|(guild, _), _| *guild != guild_id);
        self.corrupt_guilds.remove(&guild_id);
        if guild_id > 0 {
            self.pending_guild_deletes.insert(guild_id);
        }
        for (room_id, site) in self.sites.iter_mut() {
            let cannons = site
                .cannons
                .iter()
                .filter(|(_, cannon)| cannon.guild == guild_id)
                .map(|(uid, _)| *uid)
                .collect::<Vec<_>>();
            for uid in cannons {
                site.remove_cannon(uid);
            }
            let vehicles = site
                .vehicles
                .iter()
                .filter(|(_, vehicle)| vehicle.guild == guild_id)
                .map(|(uid, _)| *uid)
                .collect::<Vec<_>>();
            for uid in vehicles {
                site.remove_vehicle(uid);
            }
            if !self.corrupt_rooms.contains(room_id) && !self.pending_room_deletes.contains(room_id)
            {
                self.dirty_rooms.insert(*room_id);
            }
        }
    }
}

fn wartime_item(item: i64) -> GuildWartimeItem {
    GuildWartimeItem {
        item_id: item.clamp(0, i64::from(i32::MAX)) as i32,
        item_count: 1,
    }
}

fn sync_war_machine_guild(
    runtime: &mut WarMachineRuntime,
    guild_id: i64,
    members: BTreeSet<i64>,
    managers: BTreeSet<i64>,
) {
    let WarMachineRuntime {
        guilds,
        sites,
        build_rooms,
        ..
    } = runtime;
    let state = guilds.entry(guild_id).or_default();
    let removed = state
        .members
        .iter()
        .copied()
        .filter(|role| !members.contains(role))
        .collect::<Vec<_>>();
    for role in removed {
        let taken = state.drop_member(role).taken;
        if taken.canceled_build.is_some() {
            build_rooms.remove(&(guild_id, role));
        }
        if let Some(uid) = taken.cannon {
            for site in sites.values_mut() {
                site.remove_cannon(uid);
            }
        }
        if let Some(uid) = taken.vehicle {
            for site in sites.values_mut() {
                site.remove_vehicle(uid);
            }
        }
    }
    for role in members {
        state.members.insert(role);
    }
    state.managers = managers;
}

impl LoopState {
    fn war_machine_store(&self) -> WarMachineStore {
        WarMachineStore::new(Arc::clone(self.roles.db()))
    }

    /// Applies deferred deletes/site saves recorded by synchronous cleanup paths. Failures
    /// are retried on the next request/tick; fail-closed rows are never overwritten.
    async fn flush_war_machine_store(&mut self) {
        let store = self.war_machine_store();
        let pending_guilds = self
            .war_machines
            .pending_guild_deletes
            .iter()
            .copied()
            .collect::<Vec<_>>();
        for guild_id in pending_guilds {
            match store.delete_guild(guild_id).await {
                Ok(_) => {
                    self.war_machines.pending_guild_deletes.remove(&guild_id);
                }
                Err(error) => {
                    tracing::warn!(guild = guild_id, %error, "war machine guild delete failed");
                }
            }
        }
        let pending_rooms = self
            .war_machines
            .pending_room_deletes
            .iter()
            .copied()
            .collect::<Vec<_>>();
        for room_id in pending_rooms {
            match store.delete_room(room_id).await {
                Ok(_) => {
                    self.war_machines.pending_room_deletes.remove(&room_id);
                    self.war_machines.dirty_rooms.remove(&room_id);
                }
                Err(error) => {
                    tracing::warn!(room = room_id, %error, "war machine room delete failed");
                }
            }
        }
        let dirty_rooms = self
            .war_machines
            .dirty_rooms
            .iter()
            .copied()
            .collect::<Vec<_>>();
        for room_id in dirty_rooms {
            if self.war_machines.pending_room_deletes.contains(&room_id)
                || self.war_machines.corrupt_rooms.contains(&room_id)
            {
                self.war_machines.dirty_rooms.remove(&room_id);
                continue;
            }
            let Some(site) = self.war_machines.sites.get(&room_id) else {
                self.war_machines.dirty_rooms.remove(&room_id);
                continue;
            };
            let encoded = match encode_room_state(site, room_id) {
                Ok(encoded) => encoded,
                Err(error) => {
                    tracing::warn!(room = room_id, %error, "war machine room encode failed");
                    self.war_machines.dirty_rooms.remove(&room_id);
                    continue;
                }
            };
            if let Err(error) = store.save_room(room_id, encoded).await {
                tracing::warn!(room = room_id, %error, "war machine room save failed");
            } else {
                self.war_machines.dirty_rooms.remove(&room_id);
            }
        }
    }

    async fn load_war_machine_guild(&mut self, guild_id: i64) -> Result<(), ()> {
        if self.war_machines.corrupt_guilds.contains(&guild_id) {
            return Err(());
        }
        if self.war_machines.guilds.contains_key(&guild_id) {
            return Ok(());
        }
        if self.war_machines.pending_guild_deletes.contains(&guild_id) {
            return Err(());
        }
        let store = self.war_machine_store();
        let blob = match store.load_guild(guild_id).await {
            Ok(blob) => blob,
            Err(error) => {
                tracing::warn!(guild = guild_id, %error, "war machine guild state load failed");
                return Err(());
            }
        };
        let Some(bytes) = blob else {
            return Ok(());
        };
        match PersistedGuildWarState::decode(&bytes) {
            Ok((state, rooms)) => {
                self.war_machines.guilds.insert(guild_id, state);
                for (role, room) in rooms {
                    self.war_machines.build_rooms.insert((guild_id, role), room);
                }
                Ok(())
            }
            Err(error) => {
                tracing::warn!(guild = guild_id, %error, "war machine guild state is corrupt");
                self.war_machines.corrupt_guilds.insert(guild_id);
                Err(())
            }
        }
    }

    async fn load_war_machine_room(&mut self, room_id: i64) -> Result<(), ()> {
        if room_id <= 0 {
            return Ok(());
        }
        if self.war_machines.corrupt_rooms.contains(&room_id) {
            return Err(());
        }
        if self.war_machines.sites.contains_key(&room_id) {
            return Ok(());
        }
        if self.war_machines.pending_room_deletes.contains(&room_id) {
            return Err(());
        }
        let store = self.war_machine_store();
        let blob = match store.load_room(room_id).await {
            Ok(blob) => blob,
            Err(error) => {
                tracing::warn!(room = room_id, %error, "war machine room state load failed");
                return Err(());
            }
        };
        let Some(bytes) = blob else {
            return Ok(());
        };
        match decode_room_state(&bytes, room_id) {
            Ok(site) => {
                self.war_machines.sites.insert(room_id, site);
                Ok(())
            }
            Err(error) => {
                tracing::warn!(room = room_id, %error, "war machine room state is corrupt");
                self.war_machines.corrupt_rooms.insert(room_id);
                Err(())
            }
        }
    }

    /// Hydrate one battle room from SQLite (call when a territory battle room loads).
    pub(crate) async fn hydrate_war_machine_room(&mut self, room_id: i64) -> bool {
        self.flush_war_machine_store().await;
        self.load_war_machine_room(room_id).await.is_ok()
    }

    async fn hydrate_all_war_machine_rooms(&mut self, fail_on_read_error: bool) -> Result<(), ()> {
        let store = self.war_machine_store();
        let ids = match store.list_room_ids().await {
            Ok(ids) => ids,
            Err(error) => {
                tracing::warn!(%error, "war machine room list failed");
                return Err(());
            }
        };
        for room_id in ids {
            if self.war_machines.sites.contains_key(&room_id)
                || self.war_machines.corrupt_rooms.contains(&room_id)
            {
                continue;
            }
            let blob = match store.load_room(room_id).await {
                Ok(blob) => blob,
                Err(error) => {
                    tracing::warn!(room = room_id, %error, "war machine room state load failed");
                    if fail_on_read_error {
                        return Err(());
                    }
                    continue;
                }
            };
            let Some(bytes) = blob else {
                continue;
            };
            match decode_room_state(&bytes, room_id) {
                Ok(site) => {
                    self.war_machines.sites.insert(room_id, site);
                }
                Err(error) => {
                    tracing::warn!(room = room_id, %error, "war machine room state is corrupt");
                    self.war_machines.corrupt_rooms.insert(room_id);
                }
            }
        }
        Ok(())
    }

    /// Hydrate all persisted guild/room snapshots on tick. Corrupt rows mark their key
    /// fail-closed and are left untouched; a storage read error aborts the tick.
    async fn hydrate_all_war_machines_from_store(&mut self) -> Result<(), ()> {
        self.flush_war_machine_store().await;
        let store = self.war_machine_store();
        let guild_ids = match store.list_guild_ids().await {
            Ok(ids) => ids,
            Err(error) => {
                tracing::warn!(%error, "war machine guild list failed");
                return Err(());
            }
        };
        for guild_id in guild_ids {
            if self.war_machines.guilds.contains_key(&guild_id)
                || self.war_machines.corrupt_guilds.contains(&guild_id)
            {
                continue;
            }
            let blob = match store.load_guild(guild_id).await {
                Ok(blob) => blob,
                Err(error) => {
                    tracing::warn!(guild = guild_id, %error, "war machine guild state load failed");
                    return Err(());
                }
            };
            let Some(bytes) = blob else {
                continue;
            };
            match PersistedGuildWarState::decode(&bytes) {
                Ok((state, rooms)) => {
                    self.war_machines.guilds.insert(guild_id, state);
                    for (role, room) in rooms {
                        self.war_machines.build_rooms.insert((guild_id, role), room);
                    }
                }
                Err(error) => {
                    tracing::warn!(guild = guild_id, %error, "war machine guild state is corrupt");
                    self.war_machines.corrupt_guilds.insert(guild_id);
                }
            }
        }
        self.hydrate_all_war_machine_rooms(true).await
    }

    /// Explicit disband cleanup: removes memory, deletes the guild row, and flushes dirty
    /// room rows. Parent should call this from the guild disband path.
    pub(crate) async fn delete_guild_war_machines(
        &mut self,
        guild_id: i64,
    ) -> Result<bool, DbError> {
        self.war_machines.remove_guild(guild_id);
        let result = self.war_machine_store().delete_guild(guild_id).await;
        if result.is_ok() {
            self.war_machines.pending_guild_deletes.remove(&guild_id);
        }
        self.flush_war_machine_store().await;
        result
    }

    /// Explicit battle-room cleanup: removes memory and deletes the room row.
    pub(crate) async fn delete_war_machine_room(&mut self, room_id: i64) -> Result<bool, DbError> {
        self.war_machines.remove_room(room_id);
        let result = self.war_machine_store().delete_room(room_id).await;
        if result.is_ok() {
            self.war_machines.pending_room_deletes.remove(&room_id);
        }
        self.flush_war_machine_store().await;
        result
    }

    fn war_machine_session_role(&self, session_id: u64) -> Option<crate::RoleInWorld> {
        self.sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
    }

    fn war_machine_role_by_id(&self, role_id: i64) -> Option<crate::RoleInWorld> {
        if let Some(session_id) = self.role_owner.get(&role_id) {
            if let Some(role) = self
                .sessions
                .get(session_id)
                .and_then(|session| session.role.as_ref())
                .filter(|role| role.row.id == role_id)
            {
                return Some(role.clone());
            }
        }
        self.sessions.values().find_map(|session| {
            session
                .role
                .as_ref()
                .filter(|role| role.row.id == role_id)
                .cloned()
        })
    }

    async fn war_machine_guild_roster(
        &self,
        guild: &ro3_db::GuildRow,
    ) -> Result<(BTreeSet<i64>, BTreeSet<i64>), i32> {
        let members = self
            .guild_store
            .members(guild.id)
            .await
            .map_err(|_| crate::ERROR_UNKNOWN)?;
        let rights = self
            .guild_store
            .rights(guild.id)
            .await
            .map_err(|_| crate::ERROR_UNKNOWN)?;
        let mut member_ids = BTreeSet::new();
        let mut managers = BTreeSet::new();
        for member in &members {
            member_ids.insert(member.role_id);
            let permitted = member.role_id == guild.leader_id
                || member.official == 1
                || rights.iter().any(|(official, ids)| {
                    *official == member.official && ids.contains(&i64::from(MACHINE_RIGHT))
                });
            if permitted {
                managers.insert(member.role_id);
            }
        }
        Ok((member_ids, managers))
    }

    async fn sync_war_machine_guild_persisted(
        &mut self,
        guild_id: i64,
        members: BTreeSet<i64>,
        managers: BTreeSet<i64>,
    ) -> Result<(), i32> {
        self.flush_war_machine_store().await;
        self.load_war_machine_guild(guild_id)
            .await
            .map_err(|_| crate::ERROR_UNKNOWN)?;
        let old_state = self.war_machines.guilds.get(&guild_id).cloned();
        let old_build_rooms = self.war_machines.build_rooms.clone();
        let removed_machines = old_state
            .as_ref()
            .map(|state| {
                state
                    .members
                    .iter()
                    .filter(|role| !members.contains(role))
                    .flat_map(|role| {
                        state
                            .cannon_of
                            .get(role)
                            .into_iter()
                            .chain(state.vehicle_of.get(role))
                    })
                    .copied()
                    .collect::<BTreeSet<_>>()
            })
            .unwrap_or_default();
        let mut affected_rooms = BTreeSet::new();
        if !removed_machines.is_empty() {
            self.hydrate_all_war_machine_rooms(true)
                .await
                .map_err(|_| crate::ERROR_UNKNOWN)?;
            for (room_id, site) in &self.war_machines.sites {
                if removed_machines
                    .iter()
                    .any(|uid| site.cannons.contains_key(uid) || site.vehicles.contains_key(uid))
                {
                    affected_rooms.insert(*room_id);
                }
            }
        }
        let old_sites = affected_rooms
            .iter()
            .filter_map(|room_id| {
                self.war_machines
                    .sites
                    .get(room_id)
                    .map(|site| (*room_id, site.clone()))
            })
            .collect::<BTreeMap<_, _>>();

        sync_war_machine_guild(&mut self.war_machines, guild_id, members, managers);

        let new_state = self
            .war_machines
            .guilds
            .get(&guild_id)
            .cloned()
            .expect("guild sync created war state");
        let guild_changed = old_state.as_ref() != Some(&new_state)
            || old_build_rooms != self.war_machines.build_rooms;
        let mut changed_rooms = Vec::new();
        for room_id in &affected_rooms {
            let site = self
                .war_machines
                .sites
                .get(room_id)
                .expect("affected room still loaded");
            if old_sites.get(room_id) != Some(site) {
                match encode_room_state(site, *room_id) {
                    Ok(encoded) => changed_rooms.push((*room_id, encoded)),
                    Err(error) => {
                        tracing::warn!(room = room_id, %error, "war machine room encode failed");
                        self.rollback_guild_sync(guild_id, old_state, old_build_rooms, &old_sites);
                        return Err(crate::ERROR_UNKNOWN);
                    }
                }
            }
        }
        if !guild_changed && changed_rooms.is_empty() {
            return Ok(());
        }
        let guild_blob = match WarMachineRuntime::encode_guild_with_rooms(
            guild_id,
            &new_state,
            &self.war_machines.build_rooms,
        ) {
            Ok(blob) => blob,
            Err(error) => {
                tracing::warn!(guild = guild_id, %error, "war machine guild encode failed");
                self.rollback_guild_sync(guild_id, old_state, old_build_rooms, &old_sites);
                return Err(crate::ERROR_UNKNOWN);
            }
        };
        if let Err(error) = self
            .war_machine_store()
            .save_guild_with_rooms(guild_id, guild_blob, changed_rooms)
            .await
        {
            tracing::warn!(guild = guild_id, %error, "war machine guild state save failed");
            self.rollback_guild_sync(guild_id, old_state, old_build_rooms, &old_sites);
            return Err(crate::ERROR_UNKNOWN);
        }
        Ok(())
    }

    fn rollback_guild_sync(
        &mut self,
        guild_id: i64,
        old_state: Option<GuildWarState>,
        old_build_rooms: BTreeMap<(i64, i64), i64>,
        old_sites: &BTreeMap<i64, MachineSite>,
    ) {
        match old_state {
            Some(state) => {
                self.war_machines.guilds.insert(guild_id, state);
            }
            None => {
                self.war_machines.guilds.remove(&guild_id);
            }
        }
        self.war_machines.build_rooms = old_build_rooms;
        for (room_id, site) in old_sites {
            self.war_machines.sites.insert(*room_id, site.clone());
        }
    }

    async fn war_machine_sync_role(&mut self, role_id: i64) -> Result<i64, i32> {
        let (guild, _member) = match self.guild_store.for_role(role_id).await {
            Ok(Some(found)) => found,
            Ok(None) => return Err(ERROR_TERRITORY_GUILD),
            Err(_) => return Err(crate::ERROR_UNKNOWN),
        };
        let (members, managers) = self.war_machine_guild_roster(&guild).await?;
        if !members.contains(&role_id) {
            return Err(ERROR_TERRITORY_GUILD);
        }
        self.sync_war_machine_guild_persisted(guild.id, members, managers)
            .await?;
        Ok(guild.id)
    }

    async fn war_machine_sync_guild(&mut self, guild_id: i64) -> bool {
        let Ok(Some(guild)) = self.guild_store.get(guild_id).await else {
            return false;
        };
        let Ok((members, managers)) = self.war_machine_guild_roster(&guild).await else {
            return false;
        };
        self.sync_war_machine_guild_persisted(guild_id, members, managers)
            .await
            .is_ok()
    }

    async fn war_machine_context(
        &self,
        role: &crate::RoleInWorld,
        guild_id: i64,
    ) -> Option<WarRoomContext> {
        if role.instance_id <= 0 || role.scene_loading || role.dead {
            return None;
        }
        let instance = self.territory_instances.get(&role.instance_id)?;
        if instance.scene != role.scene || instance.settled {
            return None;
        }
        let now = crate::now_secs() as i64;
        if now < instance.start_time || now >= instance.end_time {
            return None;
        }
        if !instance.guild_ids.contains(&guild_id) {
            return None;
        }
        let gameplay_type = self
            .world_data
            .data()
            .row("DungeonConfig", instance.scene)
            .map(|row| int(row, "_iGamePlayType"))
            .unwrap_or(0);
        if gameplay_type != 18 {
            return None;
        }
        let ctx = WarRoomContext::territory(role.instance_id, guild_id, gameplay_type);
        (ctx.war_side() > 0).then_some(ctx)
    }

    fn war_machine_actor(role: &crate::RoleInWorld, guild_state: &GuildWarState) -> ActorState {
        ActorState {
            role_id: role.row.id,
            pos: role.pos,
            face: role.face,
            alive: !role.dead,
            scene_loading: role.scene_loading,
            tool_type: guild_state.tool_of(role.row.id),
        }
    }

    /// 32270 `GuildWartimeStorePrepayReq`: reserve one cannon item from the guild warehouse.
    pub(crate) async fn guild_wartime_store_prepay(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = GuildWartimeStorePrepayReq::decode(body)
            .map_err(|_| "bad GuildWartimeStorePrepayReq")?;
        let Some(role) = self.war_machine_session_role(session_id) else {
            return Ok(());
        };
        let refused = |result: i32| GuildWartimeStorePrepayResp {
            result,
            prepay_item: None,
        };
        let Some(item) = req
            .item
            .filter(|item| item.item_id > 0 && (0..=1).contains(&item.item_count))
        else {
            self.send_game(
                session_id,
                MSG_GUILD_WARTIME_STORE_PREPAY,
                &refused(ERROR_PARAMETER),
            );
            return Ok(());
        };
        let guild_id = match self.war_machine_sync_role(role.row.id).await {
            Ok(guild_id) => guild_id,
            Err(result) => {
                self.send_game(session_id, MSG_GUILD_WARTIME_STORE_PREPAY, &refused(result));
                return Ok(());
            }
        };
        let Some(ctx) = self.war_machine_context(&role, guild_id).await else {
            self.send_game(
                session_id,
                MSG_GUILD_WARTIME_STORE_PREPAY,
                &refused(ERROR_FEATURE_UNAVAILABLE),
            );
            return Ok(());
        };
        let config = WarConfig::from_data(self.world_data.data());
        let outcome = {
            let current = self
                .war_machines
                .guilds
                .get(&guild_id)
                .expect("guild sync created war state")
                .clone();
            let mut next = current.clone();
            let outcome = next.prepay(&config, &ctx, role.row.id, i64::from(item.item_id));
            if next == current {
                outcome
            } else {
                match self.war_machines.encode_guild(guild_id, &next) {
                    Ok(encoded) => {
                        match self.war_machine_store().save_guild(guild_id, encoded).await {
                            Ok(()) => {
                                self.war_machines.guilds.insert(guild_id, next);
                                outcome
                            }
                            Err(error) => {
                                tracing::warn!(guild = guild_id, %error, "war machine prepay save failed");
                                PrepayOutcome {
                                    result: crate::ERROR_UNKNOWN,
                                    prepay_item: None,
                                }
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(guild = guild_id, %error, "war machine prepay encode failed");
                        PrepayOutcome {
                            result: crate::ERROR_UNKNOWN,
                            prepay_item: None,
                        }
                    }
                }
            }
        };
        self.send_game(
            session_id,
            MSG_GUILD_WARTIME_STORE_PREPAY,
            &GuildWartimeStorePrepayResp {
                result: outcome.result,
                prepay_item: outcome.prepay_item.map(wartime_item),
            },
        );
        Ok(())
    }

    /// 32272 `GuildWartimeStoreItemCancelUseReq`: return the reservation; empty is idempotent.
    pub(crate) async fn guild_wartime_store_cancel_use(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let _req = GuildWartimeStoreItemCancelUseReq::decode(body)
            .map_err(|_| "bad GuildWartimeStoreItemCancelUseReq")?;
        let Some(role) = self.war_machine_session_role(session_id) else {
            return Ok(());
        };
        let refused = |result: i32| GuildWartimeStoreItemCancelUseResp { result, item: None };
        let guild_id = match self.war_machine_sync_role(role.row.id).await {
            Ok(guild_id) => guild_id,
            Err(result) => {
                self.send_game(
                    session_id,
                    MSG_GUILD_WARTIME_STORE_CANCEL_USE,
                    &refused(result),
                );
                return Ok(());
            }
        };
        if self.war_machine_context(&role, guild_id).await.is_none() {
            self.send_game(
                session_id,
                MSG_GUILD_WARTIME_STORE_CANCEL_USE,
                &refused(ERROR_FEATURE_UNAVAILABLE),
            );
            return Ok(());
        }
        let outcome = {
            let current = self
                .war_machines
                .guilds
                .get(&guild_id)
                .expect("guild sync created war state")
                .clone();
            let mut next = current.clone();
            let outcome = next.cancel_prepay(role.row.id);
            if next == current {
                outcome
            } else {
                match self.war_machines.encode_guild(guild_id, &next) {
                    Ok(encoded) => {
                        match self.war_machine_store().save_guild(guild_id, encoded).await {
                            Ok(()) => {
                                self.war_machines.guilds.insert(guild_id, next);
                                outcome
                            }
                            Err(error) => {
                                tracing::warn!(guild = guild_id, %error, "war machine cancel save failed");
                                CancelPrepayOutcome {
                                    result: crate::ERROR_UNKNOWN,
                                    returned_item: None,
                                }
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(guild = guild_id, %error, "war machine cancel encode failed");
                        CancelPrepayOutcome {
                            result: crate::ERROR_UNKNOWN,
                            returned_item: None,
                        }
                    }
                }
            }
        };
        self.send_game(
            session_id,
            MSG_GUILD_WARTIME_STORE_CANCEL_USE,
            &GuildWartimeStoreItemCancelUseResp {
                result: outcome.result,
                item: outcome.returned_item.map(wartime_item),
            },
        );
        Ok(())
    }

    /// 32271 `GuildAttackCityBuildReq`: confirm the blueprint with the reserved item.
    pub(crate) async fn guild_attack_city_build(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let now = i64::try_from(crate::now_ms()).unwrap_or(i64::MAX);
        self.guild_attack_city_build_at(session_id, body, now).await
    }

    /// Clock-injected form of [`Self::guild_attack_city_build`] for tests.
    pub(crate) async fn guild_attack_city_build_at(
        &mut self,
        session_id: u64,
        body: &[u8],
        now_ms: i64,
    ) -> Result<(), String> {
        let req =
            GuildAttackCityBuildReq::decode(body).map_err(|_| "bad GuildAttackCityBuildReq")?;
        let Some(role) = self.war_machine_session_role(session_id) else {
            return Ok(());
        };
        let refused = |result: i32| GuildAttackCityBuildResp { result, item: None };
        let Some(pos) = req.pos else {
            self.send_game(
                session_id,
                MSG_GUILD_ATTACK_CITY_BUILD,
                &refused(ERROR_PARAMETER),
            );
            return Ok(());
        };
        let pos_values = [pos.x, pos.y, pos.z];
        if pos_values.iter().any(|value| !value.is_finite()) || !req.face.is_finite() {
            self.send_game(
                session_id,
                MSG_GUILD_ATTACK_CITY_BUILD,
                &refused(ERROR_PARAMETER),
            );
            return Ok(());
        }
        let guild_id = match self.war_machine_sync_role(role.row.id).await {
            Ok(guild_id) => guild_id,
            Err(result) => {
                self.send_game(session_id, MSG_GUILD_ATTACK_CITY_BUILD, &refused(result));
                return Ok(());
            }
        };
        let Some(ctx) = self.war_machine_context(&role, guild_id).await else {
            self.send_game(
                session_id,
                MSG_GUILD_ATTACK_CITY_BUILD,
                &refused(ERROR_FEATURE_UNAVAILABLE),
            );
            return Ok(());
        };
        let config = WarConfig::from_data(self.world_data.data());
        let nav_walkable = self
            .world_data
            .map(role.scene)
            .nav
            .as_ref()
            .map(|nav| nav.is_walkable(pos.x, pos.y, pos.z));
        if !self.hydrate_war_machine_room(ctx.room_id).await {
            self.send_game(
                session_id,
                MSG_GUILD_ATTACK_CITY_BUILD,
                &refused(crate::ERROR_UNKNOWN),
            );
            return Ok(());
        }
        let actor = {
            let guild_state = self
                .war_machines
                .guilds
                .get(&guild_id)
                .expect("guild sync created war state");
            Self::war_machine_actor(&role, guild_state)
        };
        let outcome = {
            let current = self
                .war_machines
                .guilds
                .get(&guild_id)
                .expect("guild sync created war state")
                .clone();
            let mut next = current.clone();
            let outcome = {
                let site = self.war_machines.sites.entry(ctx.room_id).or_default();
                site.begin_build_cannon(
                    &config,
                    &mut next,
                    &ctx,
                    actor,
                    Some(pos_values),
                    req.face,
                    now_ms,
                    nav_walkable,
                )
            };
            if outcome.result != 0 || next == current {
                outcome
            } else {
                let mut next_rooms = self.war_machines.build_rooms.clone();
                next_rooms.insert((guild_id, role.row.id), ctx.room_id);
                match WarMachineRuntime::encode_guild_with_rooms(guild_id, &next, &next_rooms) {
                    Ok(encoded) => {
                        match self.war_machine_store().save_guild(guild_id, encoded).await {
                            Ok(()) => {
                                self.war_machines.guilds.insert(guild_id, next);
                                self.war_machines.build_rooms = next_rooms;
                                outcome
                            }
                            Err(error) => {
                                tracing::warn!(guild = guild_id, %error, "war machine build save failed");
                                BuildBeginOutcome {
                                    result: crate::ERROR_UNKNOWN,
                                    item_id: None,
                                    config_id: None,
                                    token: None,
                                    complete_time_ms: None,
                                    build_time_ms: None,
                                }
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(guild = guild_id, %error, "war machine build encode failed");
                        BuildBeginOutcome {
                            result: crate::ERROR_UNKNOWN,
                            item_id: None,
                            config_id: None,
                            token: None,
                            complete_time_ms: None,
                            build_time_ms: None,
                        }
                    }
                }
            }
        };
        self.send_game(
            session_id,
            MSG_GUILD_ATTACK_CITY_BUILD,
            &GuildAttackCityBuildResp {
                result: outcome.result,
                item: outcome.item_id.map(wartime_item),
            },
        );
        Ok(())
    }

    /// 32273 `GuildWartimeStoreItemNtf`: current guild warehouse stock snapshot for the
    /// caller's active territory battle. The proto carries only `wartimeItems`
    /// (`itemId`/`itemCount`); no build-role/time fields are invented.
    pub(crate) async fn guild_wartime_store_status(
        &mut self,
        session_id: u64,
        _body: &[u8],
    ) -> Result<(), String> {
        let Some(role) = self.war_machine_session_role(session_id) else {
            return Ok(());
        };
        let Ok(guild_id) = self.war_machine_sync_role(role.row.id).await else {
            return Ok(());
        };
        if self.war_machine_context(&role, guild_id).await.is_none() {
            return Ok(());
        }
        let config = WarConfig::from_data(self.world_data.data());
        let current = self
            .war_machines
            .guilds
            .get(&guild_id)
            .expect("guild sync created war state")
            .clone();
        let mut next = current.clone();
        next.ensure_stocked(&config);
        let wartime_items = WarMachineRuntime::stock_items(&next);
        if next != current {
            let encoded = match self.war_machines.encode_guild(guild_id, &next) {
                Ok(encoded) => encoded,
                Err(error) => {
                    tracing::warn!(guild = guild_id, %error, "war machine status encode failed");
                    return Ok(());
                }
            };
            if let Err(error) = self.war_machine_store().save_guild(guild_id, encoded).await {
                tracing::warn!(guild = guild_id, %error, "war machine status save failed");
                return Ok(());
            }
            self.war_machines.guilds.insert(guild_id, next);
        }
        self.send_game(
            session_id,
            MSG_GUILD_WARTIME_STORE_NTF,
            &GuildWartimeStoreItemNtf { wartime_items },
        );
        Ok(())
    }

    /// Wire into `LoopState::tick`: finishes due builds, syncs roster revocations and
    /// prunes closed territory machine sites.
    pub(crate) async fn tick_war_machines(&mut self) {
        let now = i64::try_from(crate::now_ms()).unwrap_or(i64::MAX);
        if (now.max(0) as u64) < self.next_war_machine_tick_ms {
            return;
        }
        self.next_war_machine_tick_ms = (now.max(0) as u64).saturating_add(1_000);
        self.tick_war_machines_at(now).await;
    }

    /// Clock-injected form of [`Self::tick_war_machines`] for tests.
    pub(crate) async fn tick_war_machines_at(&mut self, now_ms: i64) {
        if self.hydrate_all_war_machines_from_store().await.is_err() {
            return;
        }
        let guild_ids = self.war_machines.guilds.keys().copied().collect::<Vec<_>>();
        let mut config: Option<WarConfig> = None;
        for guild_id in guild_ids {
            if !self.war_machine_sync_guild(guild_id).await {
                continue;
            }
            let jobs = self
                .war_machines
                .guilds
                .get(&guild_id)
                .map(|state| state.building.values().cloned().collect::<Vec<_>>())
                .unwrap_or_default();
            for job in jobs {
                let room_id = self
                    .war_machines
                    .build_rooms
                    .get(&(guild_id, job.role))
                    .copied();
                if room_id.is_some_and(|room| self.war_machines.corrupt_rooms.contains(&room)) {
                    continue;
                }
                let room_live =
                    room_id.is_some_and(|room| self.territory_instances.contains_key(&room));
                if job.complete_time_ms > now_ms && room_live {
                    continue;
                }
                let role = self.war_machine_role_by_id(job.role);
                let ctx = match (room_id, role.as_ref(), room_live) {
                    (Some(room), Some(role), true) if role.instance_id == room => self
                        .war_machine_context(role, guild_id)
                        .await
                        .unwrap_or_else(|| WarRoomContext::territory(room, guild_id, 0)),
                    (Some(room), _, _) => WarRoomContext::territory(room, guild_id, 0),
                    (None, _, _) => WarRoomContext::territory(0, guild_id, 0),
                };
                let actor = if ctx.war_side() > 0 {
                    role.as_ref().and_then(|role| {
                        self.war_machines
                            .guilds
                            .get(&guild_id)
                            .map(|state| Self::war_machine_actor(role, state))
                    })
                } else {
                    None
                };
                let config =
                    config.get_or_insert_with(|| WarConfig::from_data(self.world_data.data()));
                let Some(old_guild) = self.war_machines.guilds.get(&guild_id).cloned() else {
                    continue;
                };
                let room_key = room_id.unwrap_or(0);
                let old_site = self.war_machines.sites.get(&room_key).cloned();
                let mut next_guild = old_guild.clone();
                let mut next_site = old_site.clone().unwrap_or_default();
                let _outcome = next_site.finish_build_cannon(
                    config,
                    &mut next_guild,
                    &ctx,
                    actor,
                    job.role,
                    job.token,
                );
                let still_building = next_guild
                    .building
                    .get(&job.role)
                    .is_some_and(|pending| pending.token == job.token);
                let mut next_rooms = self.war_machines.build_rooms.clone();
                if !still_building {
                    next_rooms.remove(&(guild_id, job.role));
                }
                let guild_changed =
                    next_guild != old_guild || next_rooms != self.war_machines.build_rooms;
                let site_changed = old_site.as_ref() != Some(&next_site);
                if !guild_changed && !site_changed {
                    continue;
                }
                let guild_blob = match WarMachineRuntime::encode_guild_with_rooms(
                    guild_id,
                    &next_guild,
                    &next_rooms,
                ) {
                    Ok(blob) => blob,
                    Err(error) => {
                        tracing::warn!(guild = guild_id, %error, "war machine tick guild encode failed");
                        continue;
                    }
                };
                let mut room_blobs = Vec::new();
                if site_changed && room_key > 0 {
                    match encode_room_state(&next_site, room_key) {
                        Ok(blob) => room_blobs.push((room_key, blob)),
                        Err(error) => {
                            tracing::warn!(room = room_key, %error, "war machine tick room encode failed");
                            continue;
                        }
                    }
                }
                if let Err(error) = self
                    .war_machine_store()
                    .save_guild_with_rooms(guild_id, guild_blob, room_blobs)
                    .await
                {
                    tracing::warn!(guild = guild_id, %error, "war machine tick state save failed");
                    continue;
                }
                self.war_machines.guilds.insert(guild_id, next_guild);
                self.war_machines.build_rooms = next_rooms;
                if site_changed {
                    self.war_machines.sites.insert(room_key, next_site);
                    self.war_machines.dirty_rooms.remove(&room_key);
                }
            }
        }
        {
            let WarMachineRuntime {
                guilds,
                build_rooms,
                ..
            } = &mut self.war_machines;
            build_rooms.retain(|(guild_id, role), _| {
                guilds
                    .get(guild_id)
                    .is_some_and(|state| state.building.contains_key(role))
            });
        }
        let live_rooms = self
            .territory_instances
            .keys()
            .copied()
            .collect::<HashSet<_>>();
        let removed_rooms = self
            .war_machines
            .sites
            .keys()
            .filter(|room| !live_rooms.contains(room))
            .copied()
            .collect::<Vec<_>>();
        for room_id in removed_rooms {
            self.war_machines.sites.remove(&room_id);
            self.war_machines.dirty_rooms.remove(&room_id);
            self.war_machines.corrupt_rooms.remove(&room_id);
            if room_id > 0 {
                self.war_machines.pending_room_deletes.insert(room_id);
            }
        }
        self.flush_war_machine_store().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    const ALICE: i64 = 101;
    const BOB: i64 = 102;
    const ENEMY: i64 = 201;
    const ROOM: i64 = 9001;
    const CANNON_ITEM: i64 = 1_006_001;
    const CANNON_ITEM_2: i64 = 1_006_002;
    const CANNON_ITEM_3: i64 = 1_006_003;
    const TANK_ITEM: i64 = 1_006_008;
    const REPAIR_ITEM: i64 = 1_006_010;
    const CANNON_NPC: i64 = 490_0013;
    const TANK_NPC: i64 = 490_0301;
    const CANNON_SKILL: i64 = 490_0701;
    const ENTER_INTERACT: i64 = 490_0005;
    const EXIT_INTERACT: i64 = 490_0002;

    struct TestRoot(PathBuf);

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_root(prefix: &str) -> TestRoot {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "{prefix}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => return TestRoot(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("failed to create temp root: {error}"),
            }
        }
    }

    fn base_configs() -> Value {
        serde_json::json!({
            "GVGCannonConfig": {
                "1": {
                    "_iID": 1,
                    "_iItemID": CANNON_ITEM,
                    "_iNPCID": CANNON_NPC,
                    "_iBuildRadius": 500,
                    "_iExclusiveRadius": 200,
                    "_iBuildTime": 3000,
                    "_iSkillID": CANNON_SKILL,
                    "_iBulletNumLimit": 2,
                    "_iSingleShotNum": 2,
                    "_iReloadTime": 5000,
                    "_iExitInteractID": EXIT_INTERACT,
                    "_kButtonActionIDs": [2, 3],
                    "_kFireOffset": [0, 100, 50],
                    "_fIndicatorRadius": 10000
                },
                "2": {
                    "_iID": 2,
                    "_iItemID": CANNON_ITEM_2,
                    "_iNPCID": CANNON_NPC,
                    "_iBuildRadius": 500,
                    "_iExclusiveRadius": 200,
                    "_iBuildTime": 3000,
                    "_iSkillID": CANNON_SKILL,
                    "_iBulletNumLimit": 2,
                    "_iSingleShotNum": 2,
                    "_iReloadTime": 5000,
                    "_iExitInteractID": EXIT_INTERACT,
                    "_kButtonActionIDs": [2, 3],
                    "_kFireOffset": [0, 100, 50],
                    "_fIndicatorRadius": 10000
                },
                "3": {
                    "_iID": 3,
                    "_iItemID": CANNON_ITEM_3,
                    "_iNPCID": CANNON_NPC,
                    "_iBuildRadius": 500,
                    "_iExclusiveRadius": 200,
                    "_iBuildTime": 3000,
                    "_iSkillID": CANNON_SKILL,
                    "_iBulletNumLimit": 2,
                    "_iSingleShotNum": 2,
                    "_iReloadTime": 5000,
                    "_iExitInteractID": EXIT_INTERACT,
                    "_kButtonActionIDs": [2, 3],
                    "_kFireOffset": [0, 100, 50],
                    "_fIndicatorRadius": 10000
                }
            },
            "NPCConfig": {
                "4900013": {
                    "_iID": CANNON_NPC,
                    "_iNPCType": 2,
                    "_iNPCSubType": 102,
                    "_iInteractID": [ENTER_INTERACT],
                    "_iInteractDistance": 2,
                    "_iLevel": 10,
                    "_iAttribute": 1,
                    "_kAttriScale": []
                },
                "4900301": {
                    "_iID": TANK_NPC,
                    "_iNPCType": 2,
                    "_iNPCSubType": 103,
                    "_iSubTypeValue": TANK_NPC,
                    "_iInteractID": [4900022, 4900023, 4900025],
                    "_iInteractDistance": 2,
                    "_iLevel": 10,
                    "_iAttribute": 2,
                    "_kAttriScale": []
                },
                "4901010": {
                    "_iID": 4901010,
                    "_iNPCType": 4,
                    "_iNPCSubType": 0,
                    "_iInteractID": [],
                    "_iInteractDistance": 2,
                    "_iLevel": 1,
                    "_iAttribute": 1,
                    "_kAttriScale": []
                }
            },
            "NPCInteractConfig": {
                "4900005": {
                    "_iStatusID": 2,
                    "_iCondition": 0,
                    "_iNPCCondition": 4900001,
                    "_iStatusLocation": 0
                },
                "4900002": {
                    "_iStatusID": 2,
                    "_iCondition": 0,
                    "_iNPCCondition": 4900001,
                    "_iStatusLocation": 0
                },
                "4900022": {
                    "_iStatusID": 3,
                    "_iCondition": 4910002,
                    "_iNPCCondition": 4910003,
                    "_iStatusLocation": 1
                },
                "4900023": {
                    "_iStatusID": 3,
                    "_iCondition": 4910004,
                    "_iNPCCondition": 4910003,
                    "_iStatusLocation": 2
                },
                "4900025": {
                    "_iStatusID": 3,
                    "_iCondition": 0,
                    "_iNPCCondition": 0,
                    "_iStatusLocation": 0
                }
            },
            "GameplayStatusConfig": {
                "2": {"_iStatusType": 2},
                "3": {"_iStatusType": 3}
            },
            "GameplayStatusButtonConfig": {
                "2": {"_iButtonFuncType": 2, "_iSkill": CANNON_SKILL, "_kAction": []},
                "3": {"_iButtonFuncType": 0, "_kAction": [5004]},
                "4": {"_iButtonFuncType": 0, "_kAction": [5004]},
                "5": {"_iButtonFuncType": 2, "_iSkill": 999999, "_kAction": []}
            },
            "ActionConfig": {
                "5004": {"_iFunctionName": "QuitStatus"}
            },
            "LC_ConditionList": {
                "4900001": {
                    "m_kSubConditionList": [
                        {"m_kData": [2201]},
                        {"m_kData": [2200]},
                        {"m_kData": [12001], "m_bInverse": true}
                    ]
                },
                "4910002": {"m_kData": [12002, 0]},
                "4910004": {"m_kData": [12002, 1]},
                "4910003": {
                    "m_kSubConditionList": [
                        {"m_kData": [12003, 0]},
                        {"m_kData": [2202, 2]},
                        {"m_kData": [2200, 0]}
                    ]
                }
            },
            "VehicleConfig": {
                "4900301": {"_kSeats": [4900302, 4900303]}
            },
            "VehicleSeatConfig": {
                "4900302": {
                    "_iType": 0,
                    "_iExitNpcAction": 4900025,
                    "_iChange3C": 9,
                    "_kGameplayBtnId": [4],
                    "_kMainSkills": [4906601],
                    "_kSkills": []
                },
                "4900303": {
                    "_iType": 1,
                    "_iExitNpcAction": 4900025,
                    "_iChange3C": 10,
                    "_kGameplayBtnId": [],
                    "_kMainSkills": [],
                    "_kSkills": [4906602]
                }
            },
            "SkillConfig": {
                "4900701": {
                    "_iID": CANNON_SKILL,
                    "_iCD": 4000,
                    "_kLogicData": [0, 0, 4900101, 0, 500],
                    "_kScriptLogic": ""
                },
                "4903501": {
                    "_iID": 4903501,
                    "_kLogicData": [TANK_NPC],
                    "_kScriptLogic": "GVG_S0_BuildMecha"
                },
                "4901901": {
                    "_iID": 4901901,
                    "_kLogicData": [],
                    "_kScriptLogic": "GVG_S0_RepairArea",
                    "_iDistanceMax": 500
                }
            },
            "ItemConfig": {
                "1006001": {"_iID": CANNON_ITEM, "_iSubType": 0},
                "1006002": {"_iID": CANNON_ITEM_2, "_iSubType": 0},
                "1006008": {
                    "_iID": TANK_ITEM,
                    "_iSubType": 1402,
                    "_iUseEffect": [[606, 4903501]]
                },
                "1006010": {
                    "_iID": REPAIR_ITEM,
                    "_iSubType": 1402,
                    "_iUseEffect": [[606, 4901901]],
                    "_iDescription": [12390100289_i64, "30"]
                }
            },
            "AttriMonsterConfig": {
                "1": {"_kAttri": [[101, 1000], [102, 500]]},
                "2": {"_kAttri": [[101, 2000], [102, 500]]}
            },
            "BuffConfig": {
                "4903501": {
                    "_kDamageFormulaExtra": ["T_AXadd0_etc"],
                    "_kDamageParamExtra": [[2, 100, 101, 2]]
                }
            },
            "PublicParamConfig": {
                "SiegeInitItemList": [[CANNON_ITEM, 2], [CANNON_ITEM_2, 1]]
            }
        })
    }

    fn load(configs: Value) -> (TestRoot, WarConfig) {
        let root = temp_root("ro3-war-machines");
        let dir = root.0.join("data/config");
        std::fs::create_dir_all(&dir).unwrap();
        for (name, value) in configs.as_object().unwrap() {
            std::fs::write(
                dir.join(format!("{name}.json")),
                serde_json::to_vec(value).unwrap(),
            )
            .unwrap();
        }
        let data = GameData::load(root.0.join("data"));
        let config = WarConfig::from_data(&data);
        (root, config)
    }

    fn fixture() -> (TestRoot, WarConfig) {
        load(base_configs())
    }

    fn siege_ctx() -> WarRoomContext {
        WarRoomContext::siege(ROOM, 1, 1, 777)
    }

    fn guild() -> GuildWarState {
        GuildWarState::new([ALICE, BOB], [ALICE])
    }

    fn give_stock(guild: &mut GuildWarState, item: i64, count: i64) {
        guild.stocked = true;
        guild.stock.insert(item, count);
    }

    #[allow(clippy::too_many_arguments)]
    fn equip_cannon(
        config: &WarConfig,
        site: &mut MachineSite,
        guild: &mut GuildWarState,
        actor: &ActorState,
        ctx: &WarRoomContext,
        item: i64,
        pos: [f32; 3],
        now_ms: i64,
    ) -> i64 {
        let prepay = guild.prepay(config, ctx, actor.role_id, item);
        assert_eq!(prepay.result, 0);
        let begin = site.begin_build_cannon(
            config,
            guild,
            ctx,
            *actor,
            Some(pos),
            90.0,
            now_ms,
            Some(true),
        );
        assert_eq!(begin.result, 0);
        let token = begin.token.unwrap();
        let finish =
            site.finish_build_cannon(config, guild, ctx, Some(*actor), actor.role_id, token);
        assert!(!finish.ignored);
        finish.raised_uid.unwrap()
    }

    #[test]
    fn unknown_or_missing_config_fails_closed() {
        // Empty export: no panic, every config-dependent rule refuses.
        let (_root, empty) = load(serde_json::json!({}));
        assert!(empty.cannon_for_item(CANNON_ITEM).is_none());
        assert!(empty.vehicle_config_for_npc(TANK_NPC).is_none());
        assert!(empty.machine_max_hp(CANNON_NPC).is_none());
        assert_eq!(empty.vehicle_npc_for_item(TANK_ITEM), 0);
        assert_eq!(empty.repair_skill_for_item(REPAIR_ITEM), 0);
        assert_eq!(empty.repair_basis_points, None);
        let mut site = MachineSite::default();
        let mut g = guild();
        give_stock(&mut g, CANNON_ITEM, 1);
        assert_eq!(
            g.assign_tool(ALICE, WartimeToolType::Firearm, 1, ALICE)
                .result,
            0
        );
        let ctx = siege_ctx();
        let actor = ActorState::alive(ALICE, [0.0, 0.0, 0.0]).with_tool(WartimeToolType::Firearm);
        assert_eq!(
            g.prepay(&empty, &ctx, ALICE, CANNON_ITEM).result,
            ERROR_PARAMETER
        );
        assert_eq!(
            site.use_vehicle_item(
                &empty,
                &mut g,
                &ctx,
                ActorState::alive(ALICE, [0.0, 0.0, 0.0]),
                TANK_ITEM,
                1000
            )
            .result,
            ERROR_PARAMETER
        );
        assert_eq!(site.cannons.len(), 0);
        assert_eq!(site.vehicles.len(), 0);
        // Unknown condition kind fails closed on enter (and missing condition row would too).
        let mut configs = base_configs();
        configs["LC_ConditionList"]["4900001"] = serde_json::json!({
            "m_kSubConditionList": [{"m_kData": [2201]}, {"m_kData": [999999]}]
        });
        let (_root2, broken) = load(configs);
        let mut g2 = guild();
        give_stock(&mut g2, CANNON_ITEM, 1);
        assert_eq!(
            g2.assign_tool(ALICE, WartimeToolType::Firearm, 1, ALICE)
                .result,
            0
        );
        let mut s2 = MachineSite::default();
        let uid = equip_cannon(
            &broken,
            &mut s2,
            &mut g2,
            &actor,
            &ctx,
            CANNON_ITEM,
            [0.0, 0.0, 0.0],
            1000,
        );
        assert_eq!(
            s2.cannon_interact(&broken, &ctx, actor, uid, ENTER_INTERACT)
                .result,
            ERROR_NPC_PARAMETER
        );
        let mut configs = base_configs();
        configs["NPCInteractConfig"]["4900005"]["_iNPCCondition"] = serde_json::json!(4999999);
        let (_root3, missing_condition) = load(configs);
        let mut g3 = guild();
        give_stock(&mut g3, CANNON_ITEM, 1);
        g3.assign_tool(ALICE, WartimeToolType::Firearm, 1, ALICE);
        let mut s3 = MachineSite::default();
        let uid3 = equip_cannon(
            &missing_condition,
            &mut s3,
            &mut g3,
            &actor,
            &ctx,
            CANNON_ITEM,
            [0.0, 0.0, 0.0],
            1000,
        );
        assert_eq!(
            s3.cannon_interact(&missing_condition, &ctx, actor, uid3, ENTER_INTERACT)
                .result,
            ERROR_NPC_PARAMETER
        );

        // Vehicle NPC exists but VehicleConfig is missing: the item is consumed then refunded
        // and the answer is FeatureUnavailable (raise failure).
        let mut configs = base_configs();
        configs["VehicleConfig"] = serde_json::json!({});
        let (_r2, no_vehicle_cfg) = load(configs);
        let mut g4 = guild();
        g4.assign_tool(ALICE, WartimeToolType::Vehicle, 1, ALICE);
        give_stock(&mut g4, TANK_ITEM, 1);
        let mut s4 = MachineSite::default();
        let actor_v = ActorState::alive(ALICE, [0.0, 0.0, 0.0]).with_tool(WartimeToolType::Vehicle);
        let outcome = s4.use_vehicle_item(&no_vehicle_cfg, &mut g4, &ctx, actor_v, TANK_ITEM, 1000);
        assert_eq!(outcome.result, ERROR_FEATURE_UNAVAILABLE);
        assert_eq!(g4.stock.get(&TANK_ITEM), Some(&1));
        assert_eq!(s4.vehicles.len(), 0);
    }

    #[test]
    fn guild_slots_permissions_and_prepay_duplicate_operations() {
        let (_root, config) = fixture();
        let ctx = siege_ctx();
        let mut g = guild();
        give_stock(&mut g, CANNON_ITEM, 2);
        give_stock(&mut g, CANNON_ITEM_2, 1);

        // Outsider: 6001. Member without right 13: 466.
        assert_eq!(
            g.assign_tool(999, WartimeToolType::Firearm, 1, ALICE)
                .result,
            ERROR_TERRITORY_GUILD
        );
        assert_eq!(
            g.assign_tool(BOB, WartimeToolType::Firearm, 1, BOB).result,
            ERROR_GUILD_PERMISSION
        );
        // Valid slot 1..10 and both real tool types.
        assert_eq!(
            g.assign_tool(ALICE, WartimeToolType::Firearm, 11, BOB)
                .result,
            ERROR_PARAMETER
        );
        assert_eq!(
            g.assign_tool(ALICE, WartimeToolType::None, 1, BOB).result,
            ERROR_PARAMETER
        );
        assert_eq!(g.holder(WartimeToolType::Firearm, 1), 0);

        assert_eq!(
            g.assign_tool(ALICE, WartimeToolType::Firearm, 1, BOB)
                .result,
            0
        );
        assert_eq!(g.holder(WartimeToolType::Firearm, 1), BOB);
        assert_eq!(g.tool_of(BOB), WartimeToolType::Firearm);
        // Repeated identical assignment is an idempotent success with no pushes.
        let repeated = g.assign_tool(ALICE, WartimeToolType::Firearm, 1, BOB);
        assert_eq!(repeated.result, 0);
        assert!(!repeated.changed);
        // One slot per member and only members.
        assert_eq!(
            g.assign_tool(ALICE, WartimeToolType::Vehicle, 1, BOB)
                .result,
            ERROR_PARAMETER
        );
        assert_eq!(
            g.assign_tool(ALICE, WartimeToolType::Vehicle, 1, 999)
                .result,
            ERROR_GUILD_MEMBER_MISSING
        );
        // Exchange moves a name into an empty slot and swaps back; same pair twice is stable.
        let moved = g.exchange_tool(ALICE, WartimeToolType::Firearm, 1, 5);
        assert_eq!(moved.result, 0);
        assert!(moved.changed);
        assert_eq!(g.holder(WartimeToolType::Firearm, 1), 0);
        assert_eq!(g.holder(WartimeToolType::Firearm, 5), BOB);
        let noop = g.exchange_tool(ALICE, WartimeToolType::Firearm, 1, 2);
        assert_eq!(noop.result, 0);
        assert!(!noop.changed); // both empty
        assert_eq!(
            g.exchange_tool(ALICE, WartimeToolType::Firearm, 5, 5)
                .result,
            ERROR_PARAMETER
        );
        // Prepay needs Firearm, a cannon item, battle side > 0 and stock.
        assert_eq!(
            g.prepay(&config, &ctx, ALICE, CANNON_ITEM).result,
            ERROR_GUILD_PERMISSION
        );
        assert_eq!(g.prepay(&config, &ctx, BOB, 999999).result, ERROR_PARAMETER);
        let inactive = WarRoomContext {
            active: false,
            ..ctx
        };
        assert_eq!(
            g.prepay(&config, &inactive, BOB, CANNON_ITEM).result,
            ERROR_FEATURE_UNAVAILABLE
        );
        let first = g.prepay(&config, &ctx, BOB, CANNON_ITEM);
        assert_eq!(first.result, 0);
        assert_eq!(first.prepay_item, Some(CANNON_ITEM));
        assert_eq!(g.stock[&CANNON_ITEM], 1);
        // Repeating the same reservation keeps the same stock/prepay.
        let again = g.prepay(&config, &ctx, BOB, CANNON_ITEM);
        assert_eq!(again.result, 0);
        assert_eq!(g.stock[&CANNON_ITEM], 1);
        assert_eq!(g.prepay.get(&BOB), Some(&CANNON_ITEM));
        // A second item returns the first reservation; a refusal keeps it.
        assert_eq!(g.prepay(&config, &ctx, BOB, CANNON_ITEM_2).result, 0);
        assert_eq!(g.stock[&CANNON_ITEM], 2);
        assert_eq!(g.stock[&CANNON_ITEM_2], 0);
        assert_eq!(g.prepay.get(&BOB), Some(&CANNON_ITEM_2));
        let no_stock = g.prepay(&config, &ctx, BOB, CANNON_ITEM_3);
        assert_eq!(no_stock.result, ERROR_GUILD_SUPPLIES);
        assert_eq!(g.prepay.get(&BOB), Some(&CANNON_ITEM_2));
        // Cancel returns the item once; repeating with nothing held is still 0.
        let cancel = g.cancel_prepay(BOB);
        assert_eq!(
            (cancel.result, cancel.returned_item),
            (0, Some(CANNON_ITEM_2))
        );
        assert_eq!(g.stock[&CANNON_ITEM_2], 1);
        let cancel_again = g.cancel_prepay(BOB);
        assert_eq!((cancel_again.result, cancel_again.returned_item), (0, None));
        // Revoking the slot takes back the reservation and standing machine.
        assert_eq!(g.prepay(&config, &ctx, BOB, CANNON_ITEM).result, 0);
        let cleared = g.assign_tool(ALICE, WartimeToolType::Firearm, 5, 0);
        assert_eq!(cleared.result, 0);
        assert!(cleared.changed);
        assert_eq!(cleared.taken.returned_prepay, Some(CANNON_ITEM));
        assert_eq!(g.stock[&CANNON_ITEM], 2);
        assert_eq!(g.tool_of(BOB), WartimeToolType::None);
        // A member leaving frees their slot and drops warehouse holdings.
        assert_eq!(
            g.assign_tool(ALICE, WartimeToolType::Vehicle, 2, BOB)
                .result,
            0
        );
        let drop = g.drop_member(BOB);
        assert_eq!(drop.freed_slots, vec![(WartimeToolType::Vehicle, 2)]);
        assert_eq!(g.holder(WartimeToolType::Vehicle, 2), 0);
    }

    #[test]
    fn deployment_site_stage_and_build_boundaries() {
        let (_root, config) = fixture();
        let ctx = siege_ctx();
        let mut g = guild();
        give_stock(&mut g, CANNON_ITEM, 2);
        give_stock(&mut g, CANNON_ITEM_2, 1);
        assert_eq!(
            g.assign_tool(ALICE, WartimeToolType::Firearm, 1, ALICE)
                .result,
            0
        );
        let actor = ActorState::alive(ALICE, [0.0, 0.0, 0.0]).with_tool(WartimeToolType::Firearm);
        let mut site = MachineSite::default();
        let cannon_cfg = config.cannon_for_item(CANNON_ITEM).unwrap().clone();
        // Battle phase/type-18 gate.
        assert_eq!(WarRoomContext::territory(ROOM, 777, 6).war_side(), 0);
        assert_eq!(WarRoomContext::territory(ROOM, 777, 18).war_side(), 3);
        let territory = WarRoomContext::territory(ROOM, 777, 18);
        assert_eq!(g.prepay(&config, &territory, ALICE, CANNON_ITEM).result, 0);
        g.cancel_prepay(ALICE);
        // No reservation -> 82; build radius is 5 m + 3 m = 8 m (inclusive).
        assert_eq!(
            site.begin_build_cannon(
                &config,
                &mut g,
                &ctx,
                actor,
                Some([0.0, 0.0, 0.0]),
                0.0,
                1000,
                Some(true)
            )
            .result,
            ERROR_PARAMETER
        );
        assert_eq!(g.prepay(&config, &ctx, ALICE, CANNON_ITEM).result, 0);
        assert_eq!(
            site.check_cannon_place(&ctx, &actor, &cannon_cfg, [8.01, 0.0, 0.0], Some(true)),
            ERROR_GUILD_CANNON_PLACE
        );
        assert_eq!(
            site.check_cannon_place(&ctx, &actor, &cannon_cfg, [8.0, 0.0, 0.0], Some(true)),
            0
        );
        assert_eq!(
            site.check_cannon_place(&ctx, &actor, &cannon_cfg, [1.0, 0.0, 0.0], Some(false)),
            ERROR_GUILD_CANNON_PLACE
        );
        let began = site.begin_build_cannon(
            &config,
            &mut g,
            &ctx,
            actor,
            Some([8.0, 0.0, 0.0]),
            90.0,
            1_000,
            Some(true),
        );
        assert_eq!(began.result, 0);
        assert_eq!(began.item_id, Some(CANNON_ITEM));
        assert_eq!(began.complete_time_ms, Some(4_000));
        assert_eq!(g.prepay.get(&ALICE), None);
        assert!(g.building.contains_key(&ALICE));
        // While building, another build (even with a fresh reservation) is refused 82.
        assert_eq!(g.prepay(&config, &ctx, ALICE, CANNON_ITEM).result, 0);
        assert_eq!(
            site.begin_build_cannon(
                &config,
                &mut g,
                &ctx,
                actor,
                Some([0.0, 0.0, 0.0]),
                0.0,
                1_500,
                Some(true)
            )
            .result,
            ERROR_PARAMETER
        );
        let token = began.token.unwrap();
        // Wrong token is ignored; the correct token raises the cannon with configured HP/bullets.
        let wrong = site.finish_build_cannon(&config, &mut g, &ctx, Some(actor), ALICE, token + 1);
        assert!(wrong.ignored);
        let finished = site.finish_build_cannon(&config, &mut g, &ctx, Some(actor), ALICE, token);
        assert!(!finished.ignored);
        let uid = finished.raised_uid.unwrap();
        let repeated = site.finish_build_cannon(&config, &mut g, &ctx, Some(actor), ALICE, token);
        assert!(repeated.ignored);
        assert_eq!(g.cannon_of.get(&ALICE), Some(&uid));
        let cannon = site.cannons.get(&uid).unwrap();
        assert_eq!(cannon.hp, 1000);
        assert_eq!(cannon.bullets, 2);
        assert_eq!(cannon.config_id, 1);
        assert!(site.standing(uid));
        // Exclusive radius: 2 m radius * 2 = 4 m (strict < distance). Measure from a
        // builder standing next to the first cannon so only the exclusivity check differs.
        let near_actor =
            ActorState::alive(ALICE, [8.0, 0.0, 0.0]).with_tool(WartimeToolType::Firearm);
        assert_eq!(
            site.check_cannon_place(
                &ctx,
                &near_actor,
                &cannon_cfg,
                [8.0 + 3.99, 0.0, 0.0],
                Some(true)
            ),
            ERROR_GUILD_CANNON_PLACE
        );
        assert_eq!(
            site.check_cannon_place(
                &ctx,
                &near_actor,
                &cannon_cfg,
                [8.0 + 4.0, 0.0, 0.0],
                Some(true)
            ),
            0
        );
        // A builder who is dead when the timer fires gets the item back; permission revoked
        // during the build also refunds instead of standing a cannon.
        let mut dead_actor = actor;
        dead_actor.alive = false;
        // Reset slot/build state for a clean second build from Bob (manager promotes? use same role
        // after clearing the first cannon through permission revoke).
        let revoke_first = g.assign_tool(ALICE, WartimeToolType::Firearm, 1, 0);
        assert_eq!(revoke_first.result, 0);
        assert_eq!(revoke_first.taken.cannon, Some(uid));
        site.remove_cannon(uid);
        assert!(site.cannons.get(&uid).unwrap().removed);
        assert_eq!(
            g.assign_tool(ALICE, WartimeToolType::Firearm, 1, ALICE)
                .result,
            0
        );
        let prepay_before = g.stock[&CANNON_ITEM];
        assert_eq!(g.prepay(&config, &ctx, ALICE, CANNON_ITEM).result, 0);
        let begin2 = site.begin_build_cannon(
            &config,
            &mut g,
            &ctx,
            actor,
            Some([0.0, 0.0, 0.0]),
            0.0,
            5_000,
            Some(true),
        );
        assert_eq!(begin2.result, 0);
        // Revoking the Firearm permission while building returns the build item and clears the job.
        let revoke = g.assign_tool(ALICE, WartimeToolType::Firearm, 1, 0);
        assert_eq!(
            revoke.taken.canceled_build.as_ref().map(|b| b.item),
            Some(CANNON_ITEM)
        );
        assert_eq!(g.building.get(&ALICE), None);
        assert_eq!(g.stock[&CANNON_ITEM], prepay_before);
        // Dead builder at finish: start a job and finish with dead actor -> refund.
        assert_eq!(
            g.assign_tool(ALICE, WartimeToolType::Firearm, 1, ALICE)
                .result,
            0
        );
        assert_eq!(g.prepay(&config, &ctx, ALICE, CANNON_ITEM).result, 0);
        let begin3 = site.begin_build_cannon(
            &config,
            &mut g,
            &ctx,
            actor,
            Some([0.0, 0.0, 0.0]),
            0.0,
            7_000,
            Some(true),
        );
        assert_eq!(begin3.result, 0);
        let dead_finish = site.finish_build_cannon(
            &config,
            &mut g,
            &ctx,
            Some(dead_actor),
            ALICE,
            begin3.token.unwrap(),
        );
        assert_eq!(dead_finish.raised_uid, None);
        assert_eq!(dead_finish.refunded_item, Some(CANNON_ITEM));
    }

    #[test]
    fn cannon_access_permissions_cooldown_and_bullet_boundaries() {
        let (_root, config) = fixture();
        let ctx = siege_ctx();
        let mut g = guild();
        give_stock(&mut g, CANNON_ITEM, 1);
        assert_eq!(
            g.assign_tool(ALICE, WartimeToolType::Firearm, 1, ALICE)
                .result,
            0
        );
        let builder = ActorState::alive(ALICE, [0.0, 0.0, 0.0]).with_tool(WartimeToolType::Firearm);
        let mut site = MachineSite::default();
        let uid = equip_cannon(
            &config,
            &mut site,
            &mut g,
            &builder,
            &ctx,
            CANNON_ITEM,
            [0.0, 0.0, 0.0],
            1000,
        );
        // Another member/camp cannot man it: CheckBuilder + CheckCamp fail -> 806.
        let other = ActorState::alive(BOB, [0.0, 0.0, 0.0]);
        assert_eq!(
            site.cannon_interact(&config, &ctx, other, uid, ENTER_INTERACT)
                .result,
            ERROR_NPC_PARAMETER
        );
        // Too far beyond max(2,3)+1 = 4 m -> 804.
        let far = ActorState::alive(ALICE, [4.01, 0.0, 0.0]);
        assert_eq!(
            site.cannon_interact(&config, &ctx, far, uid, ENTER_INTERACT)
                .result,
            ERROR_NPC_TOO_FAR
        );
        // Wrong interaction id -> 806.
        assert_eq!(
            site.cannon_interact(&config, &ctx, builder, uid, 12345)
                .result,
            ERROR_NPC_PARAMETER
        );
        let entered = site.cannon_interact(&config, &ctx, builder, uid, ENTER_INTERACT);
        assert_eq!(entered.result, 0);
        assert!(matches!(
            entered.change,
            Some(CannonChange::Entered { bullets: 2, .. })
        ));
        // Repeating the enter interaction while operating is refused 806.
        assert_eq!(
            site.cannon_interact(&config, &ctx, builder, uid, ENTER_INTERACT)
                .result,
            ERROR_NPC_PARAMETER
        );
        // Wrong button / wrong skill / wrong volley size are all 806 without cost.
        assert_eq!(
            site.cannon_action(&config, builder, 99, Some(CANNON_SKILL), 1, 1_000)
                .result,
            ERROR_NPC_PARAMETER
        );
        assert_eq!(
            site.cannon_action(&config, builder, 2, Some(123), 1, 1_000)
                .result,
            ERROR_NPC_PARAMETER
        );
        assert_eq!(
            site.cannon_action(&config, builder, 2, Some(CANNON_SKILL), 0, 1_000)
                .result,
            ERROR_NPC_PARAMETER
        );
        assert_eq!(
            site.cannon_action(&config, builder, 2, Some(CANNON_SKILL), 3, 1_000)
                .result,
            ERROR_NPC_PARAMETER
        );
        // Cooldown is max(skill _iCD 4000, reload 5000) = 5000 ms.
        let first = site.cannon_action(&config, builder, 2, Some(CANNON_SKILL), 2, 1_000);
        assert_eq!(first.result, 0);
        match &first.change {
            Some(CannonChange::Fired {
                bullets,
                cd_start_ms,
                ready_ms,
                ..
            }) => {
                assert_eq!(*bullets, 1);
                assert_eq!(*cd_start_ms, 1_000);
                assert_eq!(*ready_ms, 6_000);
            }
            other => panic!("unexpected outcome {other:?}"),
        }
        // Repeated fire during cooldown -> 3012 and no ammo/time change.
        assert_eq!(
            site.cannon_action(&config, builder, 2, Some(CANNON_SKILL), 1, 5_999)
                .result,
            ERROR_SKILL_COOLDOWN
        );
        let still = site.cannons.get(&uid).unwrap();
        assert_eq!(
            (still.bullets, still.cd_start_ms, still.ready_ms),
            (1, 1_000, 6_000)
        );
        // Exactly at ready_ms is allowed; it spends the last bullet.
        let second = site.cannon_action(&config, builder, 2, Some(CANNON_SKILL), 1, 6_000);
        assert_eq!(second.result, 0);
        match &second.change {
            Some(CannonChange::Fired {
                bullets, ready_ms, ..
            }) => {
                assert_eq!(*bullets, 0);
                assert_eq!(*ready_ms, 11_000);
            }
            other => panic!("unexpected outcome {other:?}"),
        }
        // No bullets at the next ready time -> 3013; repeated attempt still 3013.
        assert_eq!(
            site.cannon_action(&config, builder, 2, Some(CANNON_SKILL), 1, 11_000)
                .result,
            ERROR_SKILL_COST_SHORT
        );
        assert_eq!(
            site.cannon_action(&config, builder, 2, Some(CANNON_SKILL), 1, 12_000)
                .result,
            ERROR_SKILL_COST_SHORT
        );
        // Quit button leaves; the builder may enter again and another member cannot.
        let quit = site.cannon_action(&config, builder, 3, None, 0, 12_000);
        assert_eq!(quit.result, 0);
        assert!(matches!(quit.change, Some(CannonChange::Left { .. })));
        assert_eq!(
            site.cannon_interact(&config, &ctx, builder, uid, ENTER_INTERACT)
                .result,
            0
        );
        let exit = site.cannon_interact(&config, &ctx, builder, uid, EXIT_INTERACT);
        assert_eq!(exit.result, 0);
        assert!(matches!(exit.change, Some(CannonChange::Left { .. })));
        assert_eq!(
            site.cannon_interact(&config, &ctx, builder, uid, EXIT_INTERACT)
                .result,
            ERROR_NPC_PARAMETER
        );
    }

    #[test]
    fn durability_hostility_destruction_and_repair_boundaries() {
        let (_root, config) = fixture();
        let ctx = siege_ctx();
        let enemy_ctx = WarRoomContext::siege(ROOM, 2, 2, 888);
        let mut g = guild();
        g.assign_tool(ALICE, WartimeToolType::Firearm, 1, ALICE);
        give_stock(&mut g, CANNON_ITEM, 1);
        let actor = ActorState::alive(ALICE, [0.0, 0.0, 0.0]).with_tool(WartimeToolType::Firearm);
        let mut site = MachineSite::default();
        let uid = equip_cannon(
            &config,
            &mut site,
            &mut g,
            &actor,
            &ctx,
            CANNON_ITEM,
            [0.0, 0.0, 0.0],
            1000,
        );
        assert_eq!(
            site.cannon_interact(&config, &ctx, actor, uid, ENTER_INTERACT)
                .result,
            0
        );
        // Same side cannot damage; wrong room cannot damage; non-positive amount ignored.
        assert_eq!(site.damage_cannon(&ctx, uid, 500), DamageOutcome::Ignored);
        assert_eq!(
            site.damage_cannon(&WarRoomContext::siege(1234, 1, 1, 777), uid, 500),
            DamageOutcome::Ignored
        );
        assert_eq!(
            site.damage_cannon(&enemy_ctx, uid, 0),
            DamageOutcome::Ignored
        );
        // Damage leaves HP; repeated hits accumulate; destruction clamps to 0 and ejects.
        assert_eq!(
            site.damage_cannon(&enemy_ctx, uid, 400),
            DamageOutcome::Damaged {
                hp: 600,
                max_hp: 1000,
                destroyed: None
            }
        );
        assert_eq!(
            site.damage_cannon(&enemy_ctx, uid, 600),
            DamageOutcome::Damaged {
                hp: 0,
                max_hp: 1000,
                destroyed: Some(DestroyedMachine {
                    uid,
                    kind: MachineKind::Cannon,
                    owner: ALICE,
                    camp: 1,
                    guild: 777,
                    ejected: vec![ALICE],
                    repair_ended: false
                })
            }
        );
        assert_eq!(site.cannons.get(&uid).unwrap().operator, None);
        assert!(!site.standing(uid));
        assert!(g.machine_gone(ALICE, uid));
        assert_eq!(g.machine_of(&site, ALICE, WartimeToolType::Firearm), 0);
        // Repeated damage on a destroyed machine is ignored.
        assert_eq!(
            site.damage_cannon(&enemy_ctx, uid, 1),
            DamageOutcome::Ignored
        );

        // Territory hostility compares guild, not camp (all camps are 1 there).
        let territory_a = WarRoomContext::territory(ROOM, 777, 18);
        let territory_b = WarRoomContext::territory(ROOM, 888, 18);
        let mut g2 = guild();
        g2.assign_tool(ALICE, WartimeToolType::Vehicle, 1, ALICE);
        give_stock(&mut g2, TANK_ITEM, 1);
        let v_actor = ActorState::alive(ALICE, [0.0, 0.0, 0.0])
            .with_tool(WartimeToolType::Vehicle)
            .with_face(0.0);
        let mut s2 = MachineSite::default();
        let use_vehicle =
            s2.use_vehicle_item(&config, &mut g2, &territory_a, v_actor, TANK_ITEM, 1000);
        assert_eq!(use_vehicle.result, 0);
        let vehicle_uid = use_vehicle.vehicle_uid.unwrap();
        let spot = [s2.vehicles[&vehicle_uid].x, s2.vehicles[&vehicle_uid].z];
        assert!((spot[0] - 0.0).abs() < 1e-6 && (spot[1] - 2.0).abs() < 1e-6);
        assert_eq!(
            s2.damage_vehicle(&territory_a, vehicle_uid, 100),
            DamageOutcome::Ignored
        );
        let vehicle_hit = s2.damage_vehicle(&territory_b, vehicle_uid, 100);
        assert!(matches!(
            vehicle_hit,
            DamageOutcome::Damaged { hp: 1900, .. }
        ));

        // Repair zone: 1% of 2000 max HP = 20 per tick; radius 5 m inclusive; started at origin,
        // ending at 30 s.
        let repair_actor =
            ActorState::alive(ALICE, [0.0, 0.0, 0.0]).with_tool(WartimeToolType::Vehicle);
        give_stock(&mut g2, REPAIR_ITEM, 1);
        let zone_out = s2.use_vehicle_item(
            &config,
            &mut g2,
            &territory_a,
            repair_actor,
            REPAIR_ITEM,
            2000,
        );
        assert_eq!(zone_out.result, 0);
        let zone_uid = zone_out.repair_zone_uid.unwrap();
        let zone = s2.repair_zones[&zone_uid].clone();
        assert_eq!(zone.end_ms, 2000 + 30_000);
        assert!((zone.radius - 5.0).abs() < 1e-6);
        // Move the vehicle inside the radius boundary (5 m inclusive) and damage it.
        s2.vehicles.get_mut(&vehicle_uid).unwrap().x = 5.0;
        s2.vehicles.get_mut(&vehicle_uid).unwrap().z = 0.0;
        s2.vehicles.get_mut(&vehicle_uid).unwrap().hp = 1500;
        let tick = s2.repair_tick(&config, zone_uid, false, 3000);
        assert!(tick.live && !tick.ended);
        assert_eq!(tick.healed, vec![(vehicle_uid, 1500, 1520)]);
        assert_eq!(s2.repairing.get(&vehicle_uid), Some(&zone_uid));
        assert_eq!(s2.vehicles[&vehicle_uid].hp, 1520);
        // Healing caps at max HP.
        s2.vehicles.get_mut(&vehicle_uid).unwrap().hp = 1995;
        let capped = s2.repair_tick(&config, zone_uid, false, 4000);
        assert_eq!(capped.healed, vec![(vehicle_uid, 1995, 2000)]);
        // At max HP no heal event, buff remains; repeated tick no duplicate side effects.
        let full = s2.repair_tick(&config, zone_uid, false, 5000);
        assert!(full.healed.is_empty());
        assert_eq!(s2.repairing.get(&vehicle_uid), Some(&zone_uid));
        // 5.01 m is outside; leaving drops the buff and does not heal.
        s2.vehicles.get_mut(&vehicle_uid).unwrap().x = 5.01;
        s2.vehicles.get_mut(&vehicle_uid).unwrap().hp = 1000;
        let outside = s2.repair_tick(&config, zone_uid, false, 6000);
        assert!(outside.healed.is_empty());
        assert_eq!(s2.repairing.get(&vehicle_uid), None);
        assert_eq!(s2.vehicles[&vehicle_uid].hp, 1000);
        // Zone dies strictly before end_ms: now == end_ms ends it and clears all buffs.
        s2.vehicles.get_mut(&vehicle_uid).unwrap().x = 0.0;
        s2.vehicles.get_mut(&vehicle_uid).unwrap().z = 0.0;
        s2.repair_tick(&config, zone_uid, false, 7000);
        assert_eq!(s2.repairing.get(&vehicle_uid), Some(&zone_uid));
        let ended = s2.repair_tick(&config, zone_uid, false, 32_000);
        assert!(!ended.live);
        assert!(ended.ended);
        assert_eq!(s2.repairing.get(&vehicle_uid), None);
        assert!(s2.repair_zones[&zone_uid].removed);
        let after_end = s2.repair_tick(&config, zone_uid, false, 33_000);
        assert!(!after_end.live && !after_end.ended);
    }

    #[test]
    fn vehicle_operability_permissions_boarding_seats_and_replace() {
        let (_root, config) = fixture();
        let ctx = siege_ctx();
        let enemy_ctx = WarRoomContext::siege(ROOM, 2, 2, 888);
        let mut g = guild();
        give_stock(&mut g, TANK_ITEM, 2);
        give_stock(&mut g, CANNON_ITEM, 1);
        let mut site = MachineSite::default();

        // Wrong permission (Firearm) -> 466; non-vehicle item -> 82; then stock gate.
        g.assign_tool(ALICE, WartimeToolType::Firearm, 1, ALICE);
        let actor_plain = ActorState::alive(ALICE, [0.0, 0.0, 0.0]).with_face(0.0);
        assert_eq!(
            site.use_vehicle_item(&config, &mut g, &ctx, actor_plain, TANK_ITEM, 1000)
                .result,
            ERROR_GUILD_PERMISSION
        );
        assert_eq!(
            g.assign_tool(ALICE, WartimeToolType::Firearm, 1, 0).result,
            0
        );
        g.assign_tool(ALICE, WartimeToolType::Vehicle, 1, ALICE);
        let actor_v = ActorState::alive(ALICE, [0.0, 0.0, 0.0])
            .with_tool(WartimeToolType::Vehicle)
            .with_face(0.0);
        assert_eq!(
            site.use_vehicle_item(&config, &mut g, &ctx, actor_v, CANNON_ITEM, 1000)
                .result,
            ERROR_PARAMETER
        );
        // Feature 6 territory battle refuses vehicles before permission/stock.
        assert_eq!(
            site.use_vehicle_item(
                &config,
                &mut g,
                &WarRoomContext::territory(ROOM, 777, 6),
                actor_v,
                TANK_ITEM,
                1000
            )
            .result,
            ERROR_FEATURE_UNAVAILABLE
        );
        // First vehicle: 2 m in front (face 0 => +z), stock decremented.
        let first = site.use_vehicle_item(&config, &mut g, &ctx, actor_v, TANK_ITEM, 1000);
        assert_eq!(first.result, 0);
        let first_uid = first.vehicle_uid.unwrap();
        assert_eq!(first.replaced_vehicle, None);
        assert_eq!(g.stock[&TANK_ITEM], 1);
        let vehicle = site.vehicles[&first_uid].clone();
        assert_eq!(
            (vehicle.owner, vehicle.camp, vehicle.guild),
            (ALICE, 1, 777)
        );
        assert!((vehicle.x - 0.0).abs() < 1e-6 && (vehicle.z - 2.0).abs() < 1e-6);
        assert_eq!(vehicle.max_hp, 2000);
        assert_eq!(vehicle.seats.len(), 2);
        assert_eq!(vehicle.seat_types, vec![0, 1]);

        // Enemy (same room, other camp) cannot board: HasEmptySeat/CheckCamp fail -> 806.
        let enemy = ActorState::alive(ENEMY, [vehicle.x, vehicle.y, vehicle.z])
            .with_tool(WartimeToolType::Vehicle);
        assert_eq!(
            site.vehicle_interact(&config, &enemy_ctx, enemy, first_uid, 4900022)
                .result,
            ERROR_NPC_PARAMETER
        );
        // Same side without Vehicle permission (2202) fails -> 806.
        g.assign_tool(ALICE, WartimeToolType::Vehicle, 2, BOB);
        let bob_bad_tool = ActorState::alive(BOB, [vehicle.x, vehicle.y, vehicle.z])
            .with_tool(WartimeToolType::Firearm);
        assert_eq!(
            site.vehicle_interact(&config, &ctx, bob_bad_tool, first_uid, 4900022)
                .result,
            ERROR_NPC_PARAMETER
        );
        // Too far -> 804.
        let bob_far = ActorState::alive(BOB, [vehicle.x + 4.01, vehicle.y, vehicle.z])
            .with_tool(WartimeToolType::Vehicle);
        assert_eq!(
            site.vehicle_interact(&config, &ctx, bob_far, first_uid, 4900022)
                .result,
            ERROR_NPC_TOO_FAR
        );
        // Owner boards driver seat 0; repeated board while riding fails 806 (only exit action).
        let owner_at = ActorState::alive(ALICE, [vehicle.x, vehicle.y, vehicle.z])
            .with_tool(WartimeToolType::Vehicle);
        let boarded = site.vehicle_interact(&config, &ctx, owner_at, first_uid, 4900022);
        assert_eq!(boarded.result, 0);
        assert_eq!(
            boarded.change,
            Some(VehicleChange::Boarded {
                uid: first_uid,
                seat: 0,
                seat_type: 0,
                change_3c: Some(9)
            })
        );
        assert_eq!(
            site.vehicle_interact(&config, &ctx, owner_at, first_uid, 4900022)
                .result,
            ERROR_NPC_PARAMETER
        );
        // Bob's same-side Vehicle permission boards the free gunner seat 1.
        let bob_at = ActorState::alive(BOB, [vehicle.x, vehicle.y, vehicle.z])
            .with_tool(WartimeToolType::Vehicle);
        let bob_board = site.vehicle_interact(&config, &ctx, bob_at, first_uid, 4900023);
        assert_eq!(bob_board.result, 0);
        assert!(matches!(
            bob_board.change,
            Some(VehicleChange::Boarded {
                seat: 1,
                seat_type: 1,
                ..
            })
        ));
        // Occupied seat refuses the next boarder (owner already in seat 0; clearing not allowed
        // while operating) — use a third member not present in guild -> member check isn't part
        // of seat rules, but 12002 sees no free seat of that type after occupancy.
        let alice_other = ActorState::alive(ALICE, [vehicle.x, vehicle.y, vehicle.z]);
        assert_eq!(
            site.vehicle_interact(&config, &ctx, alice_other, first_uid, 4900023)
                .result,
            ERROR_NPC_PARAMETER
        );
        // Seat change 32708: driver 0 -> gunner 1 is occupied; invalid/same fail; change requires
        // a free seat, so have Bob leave first.
        assert_eq!(
            site.vehicle_change_seat(&config, ALICE, 1).result,
            ERROR_NPC_PARAMETER
        );
        assert_eq!(
            site.vehicle_change_seat(&config, ALICE, 0).result,
            ERROR_NPC_PARAMETER
        );
        assert_eq!(
            site.vehicle_change_seat(&config, ALICE, 9).result,
            ERROR_NPC_PARAMETER
        );
        // Bob gets off via his seat's exit action 4900025.
        let bob_exit = site.vehicle_interact(&config, &ctx, bob_at, first_uid, 4900025);
        assert_eq!(bob_exit.result, 0);
        assert_eq!(
            bob_exit.change,
            Some(VehicleChange::Left {
                uid: first_uid,
                seat: 1
            })
        );
        // Repeated exit while not riding now targets exit as a seat interaction (location 0 => -1)
        // and is refused 806.
        assert_eq!(
            site.vehicle_interact(&config, &ctx, bob_at, first_uid, 4900025)
                .result,
            ERROR_NPC_PARAMETER
        );
        // Driver changes to the now-free gunner seat and back; repeating same target fails.
        let moved = site.vehicle_change_seat(&config, ALICE, 1);
        assert_eq!((moved.seat_idx, moved.result), (1, 0));
        assert_eq!(moved.change_3c, Some(10));
        assert_eq!(
            site.vehicle_change_seat(&config, ALICE, 1).result,
            ERROR_NPC_PARAMETER
        );
        // Driver face sync turns the vehicle; gunner face sync sets fire_dir; bad range ignored.
        assert_eq!(
            site.vehicle_sync_face(ALICE, 721.0),
            VehicleFaceSync::Ignored
        );
        assert_eq!(
            site.vehicle_sync_face(ALICE, 45.0),
            VehicleFaceSync::Gunner {
                seat: 1,
                face: 45.0
            }
        );
        assert_eq!(site.vehicles[&first_uid].fire_dirs.get(&1), Some(&45.0));
        // Quit button on driver seat works only when in that seat; driver moved to gunner seat
        // (no gameplay buttons) so button 4 refuses.
        assert_eq!(
            site.vehicle_button(&config, ALICE, 4).result,
            ERROR_NPC_PARAMETER
        );
        site.vehicle_change_seat(&config, ALICE, 0);
        let quit = site.vehicle_button(&config, ALICE, 4);
        assert_eq!(quit.result, 0);
        assert_eq!(quit.left, Some((first_uid, 0)));
        // Second vehicle replaces the first (old unit removed from standing).
        let second = site.use_vehicle_item(&config, &mut g, &ctx, actor_v, TANK_ITEM, 2000);
        assert_eq!(second.result, 0);
        assert_eq!(second.replaced_vehicle, Some(first_uid));
        assert!(!site.standing(first_uid));
        let second_uid = second.vehicle_uid.unwrap();
        assert_eq!(g.vehicle_of.get(&ALICE), Some(&second_uid));
        assert_eq!(g.stock[&TANK_ITEM], 0);
        // A third use has no stock -> 535 and leaves the current vehicle.
        assert_eq!(
            site.use_vehicle_item(&config, &mut g, &ctx, actor_v, TANK_ITEM, 3000)
                .result,
            ERROR_GUILD_SUPPLIES
        );
        assert!(site.standing(second_uid));
    }

    // -----------------------------------------------------------------------
    // LoopState adapter tests (GuildStore + TerritoryInstance + config fixtures)
    // -----------------------------------------------------------------------

    use crate::{
        power_unit, reconnect, Checkpoint, DeferredGame, PowerSnapshot, RoleInWorld, Session,
        Stage, WorldConfig, WorldMetrics,
    };
    use ro3_data::WorldData;
    use ro3_db::{Db, DbConfig, NewRole, RoleRow, RoleStore, Spawn};
    use ro3_micro::GateAuthRegistry;
    use ro3_net::{ChannelHandle, Outbound};
    use ro3_proto::phonest::EntityMessage;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::Arc;
    use tokio::sync::mpsc;

    const WAR_SCENE: i64 = 900_001;
    const WAR_INSTANCE: i64 = 77;

    fn adapter_configs() -> Value {
        let mut configs = base_configs();
        configs["DungeonConfig"] = serde_json::json!({
            "900001": {"_iID": WAR_SCENE, "_iGamePlayType": 18}
        });
        configs
    }

    fn war_role_world(row: RoleRow) -> RoleInWorld {
        let id = row.id;
        RoleInWorld {
            row,
            scene: WAR_SCENE,
            scene_generation: 1,
            instance_id: WAR_INSTANCE,
            pos: [0.0, 0.0, 0.0],
            face: 0.0,
            scene_loading: false,
            scene_loading_deadline_ms: 0,
            scene_recovery_required: false,
            checkpoint: Checkpoint {
                id,
                revision: 0,
                scene: WAR_SCENE,
                pos: [0.0, 0.0, 0.0],
                face: 0.0,
            },
            dirty: false,
            last_save: std::time::Instant::now(),
            retry_after: None,
            properties: Vec::new(),
            speed_cm: 0,
            allowance: Default::default(),
            walk_hold_until_ms: 0,
            walk_hold_cast_id: 0,
            hp: 0,
            sp: 0,
            dead: false,
            revive_deadline_ms: 0,
            next_swing_ms: 0,
            skill_cds: HashMap::new(),
            skill_cd_starts: HashMap::new(),
            skill_mode_cds: HashMap::new(),
            skill_mode_cd_starts: HashMap::new(),
            skills: Default::default(),
            skills_raw: None,
            stat_plans: Default::default(),
            mvp_info: Default::default(),
            power: PowerSnapshot {
                current: power_unit(0),
                history: power_unit(0),
                package: Default::default(),
            },
            equip_levels: Default::default(),
            card_plans: Default::default(),
            talents: Default::default(),
            talent_attributes: Vec::new(),
            new_activity: Default::default(),
            new_activity_raw: None,
            daily_activity: Default::default(),
            daily_epoch: 0,
            weekly_epoch: 0,
            auto_decompose: Default::default(),
            stage_rewards: Default::default(),
            growth_class: Default::default(),
            items: Vec::new(),
            currency: Vec::new(),
            item_use_times: Default::default(),
            shop: Default::default(),
            task_book: None,
            item_cds: HashMap::new(),
            item_group_cds: HashMap::new(),
            buffs: Vec::new(),
            control: Default::default(),
        }
    }

    fn insert_war_session(
        state: &mut LoopState,
        session_id: u64,
        row: RoleRow,
    ) -> mpsc::Receiver<Outbound> {
        let (tx, rx) = mpsc::channel(256);
        let channel = ChannelHandle::test_channel(tx);
        let account = row.account.clone();
        let role_id = row.id;
        let role = war_role_world(row);
        state.sessions.insert(
            session_id,
            Session {
                id: session_id,
                account,
                channel: channel.clone(),
                self_pending: false,
                reload_generation: None,
                deferred: RefCell::new(DeferredGame::default()),
                stage: Stage::InWorld,
                role: Some(role),
                settings: None,
                sync_versions: HashMap::new(),
                view_limit: crate::aoi::MAX_VIEW,
                name_board_limit: 1000,
                name_board_snapshot: RefCell::new(Vec::new()),
                initial_ready: true,
                interrupted_casts: Vec::new(),
                unit_team_id: 0,
            },
        );
        state.role_owner.insert(role_id, session_id);
        state.live_transports.insert(session_id);
        state.live_channels.insert(channel.id());
        rx
    }

    type AdapterFixture = (
        LoopState,
        TestRoot,
        i64,
        [RoleRow; 3],
        [mpsc::Receiver<Outbound>; 3],
    );

    async fn adapter_state_with(configs: Value) -> AdapterFixture {
        let root = temp_root("ro3-war-adapter");
        let dir = root.0.join("data/config");
        std::fs::create_dir_all(&dir).unwrap();
        for (name, value) in configs.as_object().unwrap() {
            std::fs::write(
                dir.join(format!("{name}.json")),
                serde_json::to_vec(value).unwrap(),
            )
            .unwrap();
        }
        let db = Arc::new(Db::open(DbConfig::new(root.0.join("prontera.db"))).unwrap());
        let roles = Arc::new(RoleStore::new(db, 6));
        let spawn = Spawn {
            scene_entry: WAR_SCENE,
            x: 0.0,
            y: 0.0,
            z: 0.0,
            face: 0.0,
        };
        let alice = roles
            .create(NewRole {
                account: "war-alice",
                area: 1,
                name: "Alice",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn,
            })
            .await
            .unwrap();
        let bob = roles
            .create(NewRole {
                account: "war-bob",
                area: 1,
                name: "Bob",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn,
            })
            .await
            .unwrap();
        let outsider = roles
            .create(NewRole {
                account: "war-outsider",
                area: 1,
                name: "Outsider",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn,
            })
            .await
            .unwrap();
        let data = Arc::new(WorldData::new(Arc::new(GameData::load(
            root.0.join("data"),
        ))));
        let mut state = LoopState::new(
            WorldConfig::default(),
            roles.clone(),
            data,
            Arc::new(WorldMetrics::default()),
            GateAuthRegistry::new(),
            Arc::new(parking_lot::Mutex::new(reconnect::RefusalLimiter::default())),
        );
        let guild_id = state
            .guild_store
            .create(
                alice.id,
                "Machines".into(),
                1000,
                40,
                0,
                String::new(),
                Vec::new(),
                1_000,
            )
            .await
            .unwrap();
        state
            .guild_store
            .add_member(guild_id, bob.id, "Bob".into(), 1000, 40, 0, 1_000)
            .await
            .unwrap();
        let now = crate::now_secs() as i64;
        state.territory_instances.insert(
            WAR_INSTANCE,
            crate::territory::TerritoryInstance {
                zone_id: 1,
                scene: WAR_SCENE,
                start_time: now - 600,
                end_time: now + 7_200,
                owner: guild_id,
                guild_ids: vec![guild_id],
                npc_id: 0,
                point_id: 0,
                objective_uid: None,
                phase: 1,
                fields_spawned: false,
                fields: Vec::new(),
                scores: Default::default(),
                role_stats: Default::default(),
                last_capture_tick: 0,
                settled: false,
            },
        );
        let mut rxs = Vec::new();
        for (index, row) in [alice.clone(), bob.clone(), outsider.clone()]
            .into_iter()
            .enumerate()
        {
            rxs.push(insert_war_session(&mut state, index as u64 + 1, row));
        }
        let rxs: [mpsc::Receiver<Outbound>; 3] = rxs.try_into().ok().unwrap();
        (state, root, guild_id, [alice, bob, outsider], rxs)
    }

    async fn adapter_state() -> AdapterFixture {
        adapter_state_with(adapter_configs()).await
    }

    fn drain_frames(rx: &mut mpsc::Receiver<Outbound>) -> Vec<(u32, Vec<u8>)> {
        let mut outputs = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            let Outbound::Frame { body, .. } = frame else {
                continue;
            };
            let envelope = EntityMessage::decode(body.as_ref()).unwrap();
            let msg_id = u32::from_le_bytes(envelope.parameters[..4].try_into().unwrap());
            outputs.push((msg_id, envelope.parameters[4..].to_vec()));
        }
        outputs
    }

    fn response<T: prost::Message + Default>(rx: &mut mpsc::Receiver<Outbound>, msg_id: u32) -> T {
        let frames = drain_frames(rx);
        let (_, body) = frames
            .into_iter()
            .rev()
            .find(|(id, _)| *id == msg_id)
            .expect("expected response frame");
        T::decode(body.as_slice()).unwrap()
    }

    fn prepay_req(item: i64, count: i32) -> Vec<u8> {
        GuildWartimeStorePrepayReq {
            item: Some(GuildWartimeItem {
                item_id: item as i32,
                item_count: count,
            }),
        }
        .encode_to_vec()
    }

    fn build_req(pos: [f32; 3], face: f32) -> Vec<u8> {
        GuildAttackCityBuildReq {
            pos: Some(ro3_proto::romsg::Vec3 {
                x: pos[0],
                y: pos[1],
                z: pos[2],
            }),
            face,
        }
        .encode_to_vec()
    }

    async fn seed_builder_slot(
        state: &mut LoopState,
        guild_id: i64,
        alice_id: i64,
        bob_id: i64,
        alice_rx: &mut mpsc::Receiver<Outbound>,
    ) {
        state.guild_wartime_store_status(1, &[]).await.unwrap();
        let _ = drain_frames(alice_rx);
        let assigned = state
            .war_machines
            .guild_state_mut(guild_id)
            .unwrap()
            .assign_tool(alice_id, WartimeToolType::Firearm, 1, bob_id);
        assert_eq!(assigned.result, 0);
    }

    #[tokio::test]
    async fn loop_state_prepay_permissions_duplicate_and_cancel_idempotent() {
        let (mut state, _root, guild_id, roles, mut rxs) = adapter_state().await;
        let [alice, bob, _outsider] = roles;
        let [alice_rx, bob_rx, outsider_rx] = &mut rxs;

        // Permission 13 reproduces through GuildStore rights for official 20.
        state.guild_wartime_store_status(1, &[]).await.unwrap();
        let _ = drain_frames(alice_rx);
        assert!(state
            .war_machines
            .guild_state(guild_id)
            .unwrap()
            .has_right(alice.id));
        assert!(!state
            .war_machines
            .guild_state(guild_id)
            .unwrap()
            .has_right(bob.id));
        state
            .guild_store
            .set_rights(
                guild_id,
                alice.id,
                vec![(20, vec![i64::from(MACHINE_RIGHT)])],
            )
            .await
            .unwrap();
        state.guild_wartime_store_status(1, &[]).await.unwrap();
        let _ = drain_frames(alice_rx);
        assert!(state
            .war_machines
            .guild_state(guild_id)
            .unwrap()
            .has_right(bob.id));
        state
            .guild_store
            .set_rights(guild_id, alice.id, vec![])
            .await
            .unwrap();
        state.guild_wartime_store_status(1, &[]).await.unwrap();
        let _ = drain_frames(alice_rx);
        assert!(!state
            .war_machines
            .guild_state(guild_id)
            .unwrap()
            .has_right(bob.id));

        // Member without a Firearm slot -> 466; non-member -> 6001; bad count -> 82.
        let body = prepay_req(CANNON_ITEM, 1);
        state.guild_wartime_store_prepay(2, &body).await.unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, ERROR_GUILD_PERMISSION);
        assert!(resp.prepay_item.is_none());
        state.guild_wartime_store_prepay(3, &body).await.unwrap();
        let resp: GuildWartimeStorePrepayResp =
            response(outsider_rx, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, ERROR_TERRITORY_GUILD);
        state
            .guild_wartime_store_prepay(2, &prepay_req(CANNON_ITEM, 2))
            .await
            .unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, ERROR_PARAMETER);

        let assigned = state
            .war_machines
            .guild_state_mut(guild_id)
            .unwrap()
            .assign_tool(alice.id, WartimeToolType::Firearm, 1, bob.id);
        assert_eq!(assigned.result, 0);

        // First reservation, then duplicate (same stock/prepay), then switching item.
        state.guild_wartime_store_prepay(2, &body).await.unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, 0);
        assert_eq!(
            resp.prepay_item,
            Some(GuildWartimeItem {
                item_id: CANNON_ITEM as i32,
                item_count: 1
            })
        );
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .stock
                .get(&CANNON_ITEM),
            Some(&1)
        );
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .prepay
                .get(&bob.id),
            Some(&CANNON_ITEM)
        );
        state.guild_wartime_store_prepay(2, &body).await.unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, 0);
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .stock
                .get(&CANNON_ITEM),
            Some(&1)
        );
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .prepay
                .get(&bob.id),
            Some(&CANNON_ITEM)
        );

        state
            .guild_wartime_store_prepay(2, &prepay_req(CANNON_ITEM_2, 1))
            .await
            .unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, 0);
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .stock
                .get(&CANNON_ITEM),
            Some(&2)
        );
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .stock
                .get(&CANNON_ITEM_2),
            Some(&0)
        );
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .prepay
                .get(&bob.id),
            Some(&CANNON_ITEM_2)
        );
        state
            .guild_wartime_store_prepay(2, &prepay_req(CANNON_ITEM_3, 1))
            .await
            .unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, ERROR_GUILD_SUPPLIES);
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .prepay
                .get(&bob.id),
            Some(&CANNON_ITEM_2)
        );

        // Cancel returns once; repeating is an idempotent success with no item.
        let cancel_body = GuildWartimeStoreItemCancelUseReq {}.encode_to_vec();
        state
            .guild_wartime_store_cancel_use(2, &cancel_body)
            .await
            .unwrap();
        let resp: GuildWartimeStoreItemCancelUseResp =
            response(bob_rx, MSG_GUILD_WARTIME_STORE_CANCEL_USE);
        assert_eq!(resp.result, 0);
        assert_eq!(
            resp.item,
            Some(GuildWartimeItem {
                item_id: CANNON_ITEM_2 as i32,
                item_count: 1
            })
        );
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .stock
                .get(&CANNON_ITEM_2),
            Some(&1)
        );
        state
            .guild_wartime_store_cancel_use(2, &cancel_body)
            .await
            .unwrap();
        let resp: GuildWartimeStoreItemCancelUseResp =
            response(bob_rx, MSG_GUILD_WARTIME_STORE_CANCEL_USE);
        assert_eq!(resp.result, 0);
        assert_eq!(resp.item, None);
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .stock
                .get(&CANNON_ITEM_2),
            Some(&1)
        );
        state
            .guild_wartime_store_cancel_use(3, &cancel_body)
            .await
            .unwrap();
        let resp: GuildWartimeStoreItemCancelUseResp =
            response(outsider_rx, MSG_GUILD_WARTIME_STORE_CANCEL_USE);
        assert_eq!(resp.result, ERROR_TERRITORY_GUILD);

        // 32273 status snapshot lists positive warehouse stock only.
        state.guild_wartime_store_status(1, &[]).await.unwrap();
        let frames = drain_frames(alice_rx);
        let (_, ntf_body) = frames
            .into_iter()
            .rev()
            .find(|(id, _)| *id == MSG_GUILD_WARTIME_STORE_NTF)
            .expect("status notification");
        let ntf = GuildWartimeStoreItemNtf::decode(ntf_body.as_slice()).unwrap();
        assert_eq!(
            ntf.wartime_items,
            vec![
                GuildWartimeItem {
                    item_id: CANNON_ITEM as i32,
                    item_count: 2
                },
                GuildWartimeItem {
                    item_id: CANNON_ITEM_2 as i32,
                    item_count: 1
                }
            ]
        );
    }

    #[tokio::test]
    async fn loop_state_build_completion_and_revocation_refund() {
        let (mut state, _root, guild_id, roles, mut rxs) = adapter_state().await;
        let [alice, bob, _outsider] = roles;
        let [alice_rx, bob_rx, _outsider_rx] = &mut rxs;
        seed_builder_slot(&mut state, guild_id, alice.id, bob.id, alice_rx).await;

        let prepay_body = prepay_req(CANNON_ITEM, 1);
        state
            .guild_wartime_store_prepay(2, &prepay_body)
            .await
            .unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, 0);

        let build_body = build_req([7.0, 0.0, 0.0], 90.0);
        state
            .guild_attack_city_build_at(2, &build_body, 1_000_000)
            .await
            .unwrap();
        let resp: GuildAttackCityBuildResp = response(bob_rx, MSG_GUILD_ATTACK_CITY_BUILD);
        assert_eq!(resp.result, 0);
        assert_eq!(
            resp.item,
            Some(GuildWartimeItem {
                item_id: CANNON_ITEM as i32,
                item_count: 1
            })
        );
        let job = state
            .war_machines
            .guild_state(guild_id)
            .unwrap()
            .building
            .get(&bob.id)
            .unwrap()
            .clone();
        assert_eq!(job.complete_time_ms, 1_003_000);
        assert_eq!(
            state.war_machines.building_room(guild_id, bob.id),
            Some(WAR_INSTANCE)
        );
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .stock
                .get(&CANNON_ITEM),
            Some(&1)
        );

        // Before the configured 3000 ms build time: nothing is raised.
        state.tick_war_machines_at(1_002_999).await;
        assert!(state
            .war_machines
            .site(WAR_INSTANCE)
            .is_none_or(|site| site.cannons.is_empty()));
        assert!(state
            .war_machines
            .guild_state(guild_id)
            .unwrap()
            .building
            .contains_key(&bob.id));

        // At the completion time the cannon is raised with configured HP/bullets.
        state.tick_war_machines_at(1_003_000).await;
        let uid = state
            .war_machines
            .guild_state(guild_id)
            .unwrap()
            .cannon_of
            .get(&bob.id)
            .copied()
            .unwrap();
        let cannon = &state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&uid];
        assert_eq!(cannon.config_id, 1);
        assert_eq!(cannon.hp, 1000);
        assert_eq!(cannon.bullets, 2);
        assert!(state
            .war_machines
            .guild_state(guild_id)
            .unwrap()
            .building
            .get(&bob.id)
            .is_none());
        assert_eq!(state.war_machines.building_room(guild_id, bob.id), None);
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .stock
                .get(&CANNON_ITEM),
            Some(&1)
        );

        // A second build revoked through persistent guild membership refunds on tick.
        state
            .guild_wartime_store_prepay(2, &prepay_body)
            .await
            .unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, 0);
        state
            .guild_attack_city_build_at(2, &build_req([-7.0, 0.0, 0.0], 0.0), 2_000_000)
            .await
            .unwrap();
        let resp: GuildAttackCityBuildResp = response(bob_rx, MSG_GUILD_ATTACK_CITY_BUILD);
        assert_eq!(resp.result, 0);
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .stock
                .get(&CANNON_ITEM),
            Some(&0)
        );
        state.guild_store.leave(bob.id).await.unwrap();
        state.tick_war_machines_at(2_001_000).await;
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .stock
                .get(&CANNON_ITEM),
            Some(&1)
        );
        assert!(state
            .war_machines
            .guild_state(guild_id)
            .unwrap()
            .building
            .get(&bob.id)
            .is_none());
        assert_eq!(state.war_machines.building_room(guild_id, bob.id), None);
        // The later completion time cannot raise a cannon for the revoked member.
        state.tick_war_machines_at(2_010_000).await;
        assert_eq!(
            state.war_machines.site(WAR_INSTANCE).unwrap().cannons.len(),
            1
        );
    }

    #[tokio::test]
    async fn loop_state_missing_config_context_and_persistence_fail_closed() {
        // Missing cannon config -> 82, nothing reserved.
        let configs = serde_json::json!({
            "DungeonConfig": {"900001": {"_iID": WAR_SCENE, "_iGamePlayType": 18}}
        });
        let (mut state, _root, guild_id, roles, mut rxs) = adapter_state_with(configs).await;
        let [alice, bob, _outsider] = roles;
        let [alice_rx, bob_rx, _outsider_rx] = &mut rxs;
        seed_builder_slot(&mut state, guild_id, alice.id, bob.id, alice_rx).await;
        let body = prepay_req(CANNON_ITEM, 1);
        state.guild_wartime_store_prepay(2, &body).await.unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, ERROR_PARAMETER);
        assert!(state
            .war_machines
            .guild_state(guild_id)
            .unwrap()
            .prepay
            .get(&bob.id)
            .is_none());

        // Settled territory instance -> 28, nothing reserved.
        let (mut state2, _root2, guild_id2, roles2, mut rxs2) = adapter_state().await;
        let [alice2, bob2, _] = roles2;
        let [alice_rx2, bob_rx2, _] = &mut rxs2;
        seed_builder_slot(&mut state2, guild_id2, alice2.id, bob2.id, alice_rx2).await;
        state2
            .territory_instances
            .get_mut(&WAR_INSTANCE)
            .unwrap()
            .settled = true;
        state2.guild_wartime_store_prepay(2, &body).await.unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx2, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, ERROR_FEATURE_UNAVAILABLE);
        assert!(state2
            .war_machines
            .guild_state(guild_id2)
            .unwrap()
            .prepay
            .get(&bob2.id)
            .is_none());

        // Missing NPCConfig at build completion: refund stock, raise nothing.
        let mut configs3 = adapter_configs();
        configs3["NPCConfig"]
            .as_object_mut()
            .unwrap()
            .remove("4900013");
        let (mut state3, _root3, guild_id3, roles3, mut rxs3) = adapter_state_with(configs3).await;
        let [alice3, bob3, _] = roles3;
        let [alice_rx3, bob_rx3, _] = &mut rxs3;
        seed_builder_slot(&mut state3, guild_id3, alice3.id, bob3.id, alice_rx3).await;
        state3.guild_wartime_store_prepay(2, &body).await.unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx3, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, 0);
        state3
            .guild_attack_city_build_at(2, &build_req([7.0, 0.0, 0.0], 0.0), 5_000)
            .await
            .unwrap();
        let resp: GuildAttackCityBuildResp = response(bob_rx3, MSG_GUILD_ATTACK_CITY_BUILD);
        assert_eq!(resp.result, 0);
        let before = state3.war_machines.guild_state(guild_id3).unwrap().stock[&CANNON_ITEM];
        state3.tick_war_machines_at(8_000).await;
        assert_eq!(
            state3.war_machines.guild_state(guild_id3).unwrap().stock[&CANNON_ITEM],
            before + 1
        );
        assert!(state3
            .war_machines
            .guild_state(guild_id3)
            .unwrap()
            .building
            .get(&bob3.id)
            .is_none());
        assert!(state3
            .war_machines
            .site(WAR_INSTANCE)
            .is_none_or(|site| site.cannons.is_empty()));

        // Missing DungeonConfig gameplay row also fails the context closed (28).
        let mut configs4 = adapter_configs();
        configs4.as_object_mut().unwrap().remove("DungeonConfig");
        let (mut state4, _root4, guild_id4, roles4, mut rxs4) = adapter_state_with(configs4).await;
        let [alice4, bob4, _] = roles4;
        let [alice_rx4, bob_rx4, _] = &mut rxs4;
        state4.guild_wartime_store_status(1, &[]).await.unwrap();
        let _ = drain_frames(alice_rx4);
        assert_eq!(
            state4
                .war_machines
                .guild_state_mut(guild_id4)
                .unwrap()
                .assign_tool(alice4.id, WartimeToolType::Firearm, 1, bob4.id)
                .result,
            0
        );
        state4.guild_wartime_store_prepay(2, &body).await.unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx4, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, ERROR_FEATURE_UNAVAILABLE);

        // Missing guild-member persistence -> 24, nothing reserved.
        let (mut state5, _root5, guild_id5, roles5, mut rxs5) = adapter_state().await;
        let [alice5, bob5, _] = roles5;
        let [alice_rx5, bob_rx5, _] = &mut rxs5;
        seed_builder_slot(&mut state5, guild_id5, alice5.id, bob5.id, alice_rx5).await;
        state5
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch("DROP TABLE guild_member;")?;
                Ok(())
            })
            .await
            .unwrap();
        state5.guild_wartime_store_prepay(2, &body).await.unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx5, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, crate::ERROR_UNKNOWN);
        assert!(state5
            .war_machines
            .guild_state(guild_id5)
            .unwrap()
            .prepay
            .get(&bob5.id)
            .is_none());
    }

    fn war_machine_store(state: &LoopState) -> WarMachineStore {
        WarMachineStore::new(Arc::clone(state.roles.db()))
    }

    #[tokio::test]
    async fn war_machine_guild_state_saves_reopens_and_corrupt_fails_closed() {
        let (mut state, _root, guild_id, roles, mut rxs) = adapter_state().await;
        let alice = roles[0].clone();
        let bob = roles[1].clone();
        let [_alice_rx, bob_rx, _outsider_rx] = &mut rxs;
        seed_builder_slot(&mut state, guild_id, alice.id, bob.id, _alice_rx).await;

        let prepay_body = prepay_req(CANNON_ITEM, 1);
        state
            .guild_wartime_store_prepay(2, &prepay_body)
            .await
            .unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, 0);

        let store = war_machine_store(&state);
        let bytes = store.load_guild(guild_id).await.unwrap().unwrap();
        let (persisted, rooms) = PersistedGuildWarState::decode(&bytes).unwrap();
        assert_eq!(persisted.prepay.get(&bob.id), Some(&CANNON_ITEM));
        assert_eq!(persisted.stock.get(&CANNON_ITEM), Some(&1));
        assert!(rooms.is_empty());

        // Simulate a process reopen: memory is empty, the request hydrates from SQLite.
        state.war_machines = WarMachineRuntime::default();
        let cancel_body = GuildWartimeStoreItemCancelUseReq {}.encode_to_vec();
        state
            .guild_wartime_store_cancel_use(2, &cancel_body)
            .await
            .unwrap();
        let resp: GuildWartimeStoreItemCancelUseResp =
            response(bob_rx, MSG_GUILD_WARTIME_STORE_CANCEL_USE);
        assert_eq!(resp.result, 0);
        assert_eq!(
            resp.item,
            Some(GuildWartimeItem {
                item_id: CANNON_ITEM as i32,
                item_count: 1
            })
        );
        let bytes = store.load_guild(guild_id).await.unwrap().unwrap();
        let (persisted, _) = PersistedGuildWarState::decode(&bytes).unwrap();
        assert!(persisted.prepay.is_empty());
        assert_eq!(persisted.stock.get(&CANNON_ITEM), Some(&2));

        // Corrupt persisted guild state fails closed and is never overwritten.
        let corrupt = b"{broken".to_vec();
        store.save_guild(guild_id, corrupt.clone()).await.unwrap();
        state.war_machines = WarMachineRuntime::default();
        state
            .guild_wartime_store_prepay(2, &prepay_body)
            .await
            .unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, crate::ERROR_UNKNOWN);
        assert_eq!(store.load_guild(guild_id).await.unwrap(), Some(corrupt));
        assert!(state.war_machines.guild_state(guild_id).is_none());
        assert!(state.war_machines.corrupt_guilds.contains(&guild_id));
    }

    #[tokio::test]
    async fn war_machine_build_completion_persists_and_reloads_after_reopen() {
        let (mut state, _root, guild_id, roles, mut rxs) = adapter_state().await;
        let alice = roles[0].clone();
        let bob = roles[1].clone();
        let [alice_rx, bob_rx, _outsider_rx] = &mut rxs;
        seed_builder_slot(&mut state, guild_id, alice.id, bob.id, alice_rx).await;

        state
            .guild_wartime_store_prepay(2, &prepay_req(CANNON_ITEM, 1))
            .await
            .unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, 0);
        state
            .guild_attack_city_build_at(2, &build_req([7.0, 0.0, 0.0], 90.0), 1_000_000)
            .await
            .unwrap();
        let resp: GuildAttackCityBuildResp = response(bob_rx, MSG_GUILD_ATTACK_CITY_BUILD);
        assert_eq!(resp.result, 0);

        let store = war_machine_store(&state);
        let bytes = store.load_guild(guild_id).await.unwrap().unwrap();
        let (persisted, rooms) = PersistedGuildWarState::decode(&bytes).unwrap();
        assert!(persisted.building.contains_key(&bob.id));
        assert_eq!(rooms.get(&bob.id), Some(&WAR_INSTANCE));

        // Reopen with empty runtime; tick restores the build job and room link, then raises.
        state.war_machines = WarMachineRuntime::default();
        state.tick_war_machines_at(1_003_000).await;
        let uid = state
            .war_machines
            .guild_state(guild_id)
            .unwrap()
            .cannon_of
            .get(&bob.id)
            .copied()
            .unwrap();
        let cannon = &state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&uid];
        assert_eq!(cannon.config_id, 1);
        assert_eq!(cannon.hp, 1000);
        assert_eq!(cannon.bullets, 2);
        assert!(state
            .war_machines
            .guild_state(guild_id)
            .unwrap()
            .building
            .is_empty());
        let room_bytes = store.load_room(WAR_INSTANCE).await.unwrap().unwrap();
        let room = decode_room_state(&room_bytes, WAR_INSTANCE).unwrap();
        assert_eq!(
            room.cannons.get(&uid).map(|cannon| cannon.config_id),
            Some(1)
        );
        assert_eq!(room.next_uid, uid);

        // Reopen again: explicit room load hydrates the standing cannon, status hydrates guild.
        state.war_machines = WarMachineRuntime::default();
        assert!(state.hydrate_war_machine_room(WAR_INSTANCE).await);
        assert_eq!(
            state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&uid].config_id,
            1
        );
        let _ = drain_frames(alice_rx);
        state.guild_wartime_store_status(1, &[]).await.unwrap();
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .cannon_of
                .get(&bob.id),
            Some(&uid)
        );
    }

    #[tokio::test]
    async fn war_machine_corrupt_room_fails_closed_without_overwrite() {
        let (mut state, _root, guild_id, roles, mut rxs) = adapter_state().await;
        let alice = roles[0].clone();
        let bob = roles[1].clone();
        let [_alice_rx, bob_rx, _outsider_rx] = &mut rxs;
        seed_builder_slot(&mut state, guild_id, alice.id, bob.id, _alice_rx).await;
        state
            .guild_wartime_store_prepay(2, &prepay_req(CANNON_ITEM, 1))
            .await
            .unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, 0);

        let store = war_machine_store(&state);
        let corrupt = b"{\"Cannons\":".to_vec();
        store
            .save_room(WAR_INSTANCE, corrupt.clone())
            .await
            .unwrap();
        state.war_machines = WarMachineRuntime::default();
        state
            .guild_attack_city_build_at(2, &build_req([7.0, 0.0, 0.0], 0.0), 1_000_000)
            .await
            .unwrap();
        let resp: GuildAttackCityBuildResp = response(bob_rx, MSG_GUILD_ATTACK_CITY_BUILD);
        assert_eq!(resp.result, crate::ERROR_UNKNOWN);
        assert_eq!(store.load_room(WAR_INSTANCE).await.unwrap(), Some(corrupt));
        assert!(state.war_machines.site(WAR_INSTANCE).is_none());
        assert!(state.war_machines.corrupt_rooms.contains(&WAR_INSTANCE));
        assert!(state
            .war_machines
            .guild_state(guild_id)
            .unwrap()
            .building
            .is_empty());
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .prepay
                .get(&bob.id),
            Some(&CANNON_ITEM)
        );
    }

    #[tokio::test]
    async fn war_machine_revocation_refund_persists_after_reopen() {
        let (mut state, _root, guild_id, roles, mut rxs) = adapter_state().await;
        let alice = roles[0].clone();
        let bob = roles[1].clone();
        let [_alice_rx, bob_rx, _outsider_rx] = &mut rxs;
        seed_builder_slot(&mut state, guild_id, alice.id, bob.id, _alice_rx).await;
        state
            .guild_wartime_store_prepay(2, &prepay_req(CANNON_ITEM, 1))
            .await
            .unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, 0);
        state
            .guild_attack_city_build_at(2, &build_req([7.0, 0.0, 0.0], 0.0), 2_000_000)
            .await
            .unwrap();
        let resp: GuildAttackCityBuildResp = response(bob_rx, MSG_GUILD_ATTACK_CITY_BUILD);
        assert_eq!(resp.result, 0);
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .stock
                .get(&CANNON_ITEM),
            Some(&1)
        );

        state.guild_store.leave(bob.id).await.unwrap();
        state.tick_war_machines_at(2_001_000).await;
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .stock
                .get(&CANNON_ITEM),
            Some(&2)
        );
        let store = war_machine_store(&state);
        let bytes = store.load_guild(guild_id).await.unwrap().unwrap();
        let (persisted, rooms) = PersistedGuildWarState::decode(&bytes).unwrap();
        assert_eq!(persisted.stock.get(&CANNON_ITEM), Some(&2));
        assert!(persisted.building.is_empty());
        assert!(rooms.is_empty());

        // Reopen and tick past the old completion time: no second refund, no raise.
        state.war_machines = WarMachineRuntime::default();
        state.tick_war_machines_at(2_010_000).await;
        assert_eq!(
            state
                .war_machines
                .guild_state(guild_id)
                .unwrap()
                .stock
                .get(&CANNON_ITEM),
            Some(&2)
        );
        assert!(state
            .war_machines
            .site(WAR_INSTANCE)
            .is_none_or(|site| site.cannons.is_empty()));
        let bytes = store.load_guild(guild_id).await.unwrap().unwrap();
        let (persisted, _) = PersistedGuildWarState::decode(&bytes).unwrap();
        assert_eq!(persisted.stock.get(&CANNON_ITEM), Some(&2));
    }

    #[tokio::test]
    async fn war_machine_room_cleanup_and_guild_disband_delete_rows() {
        let (mut state, _root, guild_id, roles, mut rxs) = adapter_state().await;
        let alice = roles[0].clone();
        let bob = roles[1].clone();
        let [alice_rx, bob_rx, _outsider_rx] = &mut rxs;
        seed_builder_slot(&mut state, guild_id, alice.id, bob.id, alice_rx).await;
        state
            .guild_wartime_store_prepay(2, &prepay_req(CANNON_ITEM, 1))
            .await
            .unwrap();
        let resp: GuildWartimeStorePrepayResp = response(bob_rx, MSG_GUILD_WARTIME_STORE_PREPAY);
        assert_eq!(resp.result, 0);
        state
            .guild_attack_city_build_at(2, &build_req([7.0, 0.0, 0.0], 0.0), 1_000_000)
            .await
            .unwrap();
        let resp: GuildAttackCityBuildResp = response(bob_rx, MSG_GUILD_ATTACK_CITY_BUILD);
        assert_eq!(resp.result, 0);
        state.tick_war_machines_at(1_003_000).await;

        let store = war_machine_store(&state);
        assert!(store.load_room(WAR_INSTANCE).await.unwrap().is_some());
        assert!(store.load_guild(guild_id).await.unwrap().is_some());

        // Territory cleanup path mirrors lib.rs: drop instance + sync remove_room, then tick.
        state.territory_instances.remove(&WAR_INSTANCE);
        state.war_machines.remove_room(WAR_INSTANCE);
        state.tick_war_machines_at(1_003_001).await;
        assert_eq!(store.load_room(WAR_INSTANCE).await.unwrap(), None);
        assert!(state.war_machines.site(WAR_INSTANCE).is_none());
        // Guild warehouse state survives a room cleanup.
        assert!(store.load_guild(guild_id).await.unwrap().is_some());

        // Guild disband cleanup removes memory and the persisted guild row.
        assert!(state.delete_guild_war_machines(guild_id).await.unwrap());
        assert_eq!(store.load_guild(guild_id).await.unwrap(), None);
        assert!(state.war_machines.guild_state(guild_id).is_none());
        assert!(!state.delete_guild_war_machines(guild_id).await.unwrap());
    }
}
