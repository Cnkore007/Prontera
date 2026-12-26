//! Spirit Tower's owner-bound combat pets, their configured stats and AI.

use std::collections::BTreeMap;

use prost::Message;
use rand::Rng;
use ro3_data::{int, GameData};
use ro3_proto::romsg::{AoIProperty, EntityBase, EntityState, MovementChangeNtf, MovementInfo};

use super::dungeon_specials::{TowerAttempt, TowerPetState};
use super::msg_id::{ERROR_PET_ALREADY_ASSIGNED, ERROR_PET_NO_CONFIG, ERROR_PET_SETUP_SLOT};
use super::{aoi, facing_offset, ActiveBuff, RoleInWorld};

pub const UID_BASE: i64 = 1_i64 << 51;
pub const UID_LIMIT: i64 = 1_i64 << 52;

pub fn support_resistance(
    damage: i64,
    changes: &[(i32, f64)],
    row: Option<&serde_json::Value>,
    fallback_element: i32,
) -> i64 {
    if damage <= 0 {
        return 0;
    }
    let value = |id| {
        changes
            .iter()
            .filter(|(attribute, _)| *attribute == id)
            .map(|(_, amount)| *amount)
            .sum::<f64>()
    };
    let mut reduction = value(216) + value(1216);
    if let Some(row) = row {
        let physical = int(row, "_iDmgType") != 2;
        reduction += value(if physical { 1212 } else { 1214 });
        if physical && int(row, "_iDistanceType") == 2 {
            reduction += value(1230);
        }
        let configured = int(row, "_iEleType") as i32;
        let element = if configured > 1 {
            configured
        } else {
            fallback_element
        };
        if (1..=10).contains(&element) {
            reduction += value(311 + element - 1);
        }
    }
    (damage as f64 * (1.0 - reduction / 10_000.0).clamp(0.0, 10.0))
        .round()
        .max(0.0) as i64
}

pub fn owned_pets(bytes: Option<&[u8]>) -> BTreeMap<i32, TowerPetState> {
    bytes
        .and_then(|bytes| ro3_proto::romsg::DbPetInfo::decode(bytes).ok())
        .map(|roster| {
            roster
                .list_pet
                .into_iter()
                .filter_map(|(id, pet)| {
                    Some(id).map(|id| {
                        (
                            id,
                            TowerPetState {
                                level: pet.level,
                                star: pet.star,
                                star_progress: pet.star_progress,
                            },
                        )
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Debug, Clone)]
pub struct AttackSkill {
    pub id: i32,
    pub cooldown_ms: u64,
    pub action_ms: u64,
    pub range: f32,
    pub support: Option<SupportKind>,
    pub attack_speed_influenced: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupportKind {
    Buff,
    AttributeHeal,
    MagicHeal,
}

#[derive(Debug, Clone)]
pub struct TowerPetUnit {
    pub uid: i64,
    pub owner_role: i64,
    pub owner_session: u64,
    pub pet_id: i32,
    pub npc_id: i32,
    pub instance_id: i64,
    pub scene: i64,
    pub pos: [f32; 3],
    pub face: f32,
    pub level: i32,
    pub element: i32,
    pub camp: i32,
    pub speed_cm: i32,
    pub hp: i64,
    pub max_hp: i64,
    pub stats: BTreeMap<i32, f64>,
    pub base_stats: BTreeMap<i32, f64>,
    pub skills: Vec<AttackSkill>,
    pub buffs: Vec<ActiveBuff>,
    pub next_attack_ms: u64,
    pub skill_ready_ms: BTreeMap<i32, u64>,
    pub next_search_ms: u64,
    pub next_move_ms: u64,
    pub target: Option<i64>,
    pub dead: bool,
    pub removed: bool,
}

impl TowerPetUnit {
    pub fn attribute(&self, id: i32) -> i64 {
        self.stats.get(&id).copied().unwrap_or(0.0).max(0.0) as i64
    }

    pub fn entity(&self, now: u64) -> EntityBase {
        EntityBase {
            uuid: self.uid as u64,
            entity_template_id: self.npc_id as u64,
            owner: self.owner_role,
            entity_type: 7,
            entity_camp: i64::from(self.camp),
            element_type: self.element,
            state: if self.dead {
                EntityState::Dead as i32
            } else {
                EntityState::Alive as i32
            },
            face: self.face,
            born_time_ms: now as i64,
            movement_info: Some(MovementInfo {
                pos: Some(ro3_proto::romsg::Vec3 {
                    x: self.pos[0],
                    y: self.pos[1],
                    z: self.pos[2],
                }),
                face: self.face,
                server_time: now as i64,
                ..Default::default()
            }),
            property: self
                .stats
                .iter()
                .map(|(id, value)| AoIProperty {
                    idx: i64::from(*id),
                    data: *value as i64,
                    base_data: *value as i64,
                })
                .chain([
                    AoIProperty {
                        idx: i64::from(super::attr::HP),
                        data: self.hp,
                        base_data: self.hp,
                    },
                    AoIProperty {
                        idx: i64::from(super::attr::MAX_HP),
                        data: self.max_hp,
                        base_data: self.max_hp,
                    },
                ])
                .collect(),
            buff_data: Some(super::AoIBuffInfo {
                add_buffs: self
                    .buffs
                    .iter()
                    .filter(|buff| buff.expire_ms > now)
                    .map(super::wire_buff)
                    .collect(),
                remove_buffs: Vec::new(),
            }),
            ..Default::default()
        }
    }

    pub fn movement(&self, now: u64, duration_ms: u64) -> MovementChangeNtf {
        MovementChangeNtf {
            uid: self.uid,
            trans_type: ro3_proto::romsg::MovementTransitionType::MoveTransNormal as i32,
            movement_info: Some(MovementInfo {
                pos: Some(ro3_proto::romsg::Vec3 {
                    x: self.pos[0],
                    y: self.pos[1],
                    z: self.pos[2],
                }),
                server_time: now as i64,
                face: self.face,
                move_duration: duration_ms as i32,
                move_type: ro3_proto::romsg::MovementType::MoveTypeWalk as i32,
                ..Default::default()
            }),
            ..Default::default()
        }
    }
}

pub fn formation_code(
    data: &GameData,
    role: &RoleInWorld,
    owned: &BTreeMap<i32, TowerPetState>,
    ids: &[i32],
    condition_met: impl Fn(i64) -> bool,
) -> i32 {
    if ids.len() != 4 {
        return super::ERROR_PARAMETER;
    }
    let mut seen = std::collections::HashSet::new();
    for (slot, id) in ids.iter().copied().enumerate() {
        if id == 0 {
            continue;
        }
        if !seen.insert(id) {
            return ERROR_PET_ALREADY_ASSIGNED;
        }
        let Some(base) = data.row("PetBaseConfig", i64::from(id)) else {
            return ERROR_PET_NO_CONFIG;
        };
        let npc_id = int(base, "_iMonster");
        if data
            .row("NPCConfig", npc_id)
            .is_none_or(|npc| int(npc, "_iNPCType") != 7)
            || !owned.contains_key(&id)
            || stats(data, id, &owned[&id]).is_none()
        {
            return ERROR_PET_NO_CONFIG;
        }
        let levels = [33, 33, 45, 50];
        if role.row.level < levels[slot]
            || data
                .row("PetSetLimitConfig", slot as i64 + 1)
                .is_none_or(|row| !condition_met(int(row, "_iCondition")))
        {
            return ERROR_PET_SETUP_SLOT;
        }
    }
    0
}

pub fn stats(data: &GameData, id: i32, pet: &TowerPetState) -> Option<BTreeMap<i32, f64>> {
    let base = data.row("PetBaseConfig", i64::from(id))?;
    let npc = data.row("NPCConfig", int(base, "_iMonster"))?;
    let level = pet.level.max(1);
    let display = data.row(
        "AttriMonsterConfig",
        int(npc, "_iAttributeVariated") * 1000 + i64::from(level),
    )?;
    let star = data.table("PetStarConfig").values().find(|row| {
        int(row, "_iPetID") == i64::from(id)
            && int(row, "_iStar") == i64::from(pet.star)
            && int(row, "_iStage") == i64::from(pet.star_progress)
    })?;
    let mut values = ro3_data::pairs(display, "_kAttri")
        .into_iter()
        .map(|(id, value)| (id as i32, value))
        .collect::<BTreeMap<_, _>>();
    let battle_type = int(npc, "_iBattleAttributeVariated");
    if battle_type > 0 {
        let battle = data.row("AttriMonsterConfig", battle_type * 1000 + i64::from(level))?;
        for (id, value) in ro3_data::pairs(battle, "_kAttri") {
            values.insert(id as i32, value);
        }
    }
    let unchanged = data
        .row("PublicParamConfig", 0)
        .and_then(|row| row.get("PetNotImproveBaseAttr"))
        .and_then(serde_json::Value::as_array)
        .map(|ids| {
            ids.iter()
                .filter_map(serde_json::Value::as_i64)
                .collect::<std::collections::HashSet<_>>()
        })
        .unwrap_or_default();
    let changes = data
        .table("PetAttrChangeConfig")
        .values()
        .find(|row| {
            int(row, "_iQuality") == int(base, "_iQuality")
                && int(row, "_iStar") == i64::from(pet.star)
                && int(row, "_iStage") == i64::from(pet.star_progress)
        })
        .map(|row| {
            ro3_data::pairs(row, "_kAttrPerc")
                .into_iter()
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    for (id, value) in values.iter_mut() {
        if !unchanged.contains(&i64::from(*id)) {
            let multiplier = changes
                .get(&i64::from(*id))
                .copied()
                .unwrap_or(int(star, "_iBaseAttr") as f64);
            *value *= multiplier as f64 / 10_000.0;
        }
    }
    values.entry(109).or_insert(f64::from(level + 1));
    values.entry(110).or_insert(f64::from(level));
    values.entry(115).or_insert(100.0);
    values.insert(113, int(npc, "_iSpeed") as f64);
    Some(values)
}

pub fn attack_skills(data: &GameData, id: i32, pet: &TowerPetState) -> Vec<AttackSkill> {
    let Some(star) = data.table("PetStarConfig").values().find(|row| {
        int(row, "_iPetID") == i64::from(id)
            && int(row, "_iStar") == i64::from(pet.star)
            && int(row, "_iStage") == i64::from(pet.star_progress)
    }) else {
        return Vec::new();
    };
    let mut skills = Vec::new();
    for value in star
        .get("_kActiveSkill")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(id) = value.as_i64().and_then(|id| i32::try_from(id).ok()) else {
            continue;
        };
        let Some(row) = data.row("SkillConfig", i64::from(id)) else {
            continue;
        };
        let support = match row
            .get("_kScriptLogic")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
        {
            "BoLiPaoPaoTower"
            | "manzushouhu"
            | "PhantomHeal"
            | "YaoXianNv_PaTa"
            | "PetSkill_1_QiaoKeHou"
            | "MiYaBi_PaTa"
            | "BaXiLiSiKe_PaTa" => Some(SupportKind::Buff),
            "HarvestSickle" => Some(SupportKind::Buff),
            "YaoGunPT" | "SenLinYaoJingPaTa" => Some(SupportKind::AttributeHeal),
            "ChaoXiSongGe" | "Alice_Huzhu" => Some(SupportKind::MagicHeal),
            _ => None,
        };
        if support.is_none() && !matches!(int(row, "_iRelease"), 1 | 2 | 6) {
            continue;
        }
        if support.is_none() && !matches!(int(row, "_iRangeType"), 1 | 2) {
            continue;
        }
        if support.is_none()
            && row
                .get("_kDamageParam1")
                .and_then(serde_json::Value::as_array)
                .and_then(|values| values.first())
                .and_then(serde_json::Value::as_f64)
                .is_none_or(|value| value <= 0.0)
        {
            continue;
        }
        skills.push(AttackSkill {
            id,
            cooldown_ms: int(row, "_iCD").max(500) as u64,
            action_ms: int(row, "_iActionTime").max(200) as u64,
            range: (int(row, "_iDistanceMax") as f32 / 100.0).max(1.0),
            support,
            attack_speed_influenced: int(row, "_iActionTimeInfluence") != 0,
        });
    }
    skills
}

#[allow(clippy::too_many_arguments)]
pub fn spawn(
    data: &GameData,
    owner: &RoleInWorld,
    session_id: u64,
    uid: i64,
    id: i32,
    pet: &TowerPetState,
    attempt: &TowerAttempt,
    slot: usize,
) -> Option<TowerPetUnit> {
    let base = data.row("PetBaseConfig", i64::from(id))?;
    let npc = data.row("NPCConfig", int(base, "_iMonster"))?;
    let stats = stats(data, id, pet)?;
    let base_stats = stats.clone();
    let max_hp = stats
        .get(&super::attr::MAX_HP)
        .copied()
        .unwrap_or(1.0)
        .max(1.0) as i64;
    Some(TowerPetUnit {
        uid,
        owner_role: owner.row.id,
        owner_session: session_id,
        pet_id: id,
        npc_id: int(base, "_iMonster") as i32,
        instance_id: attempt.instance_id,
        scene: attempt.scene,
        pos: [
            owner.pos[0] + if slot == 0 { -2.0 } else { 2.0 },
            owner.pos[1],
            owner.pos[2] + 1.0,
        ],
        face: owner.face,
        level: pet.level.max(1),
        element: int(npc, "_iElement") as i32,
        camp: int(npc, "_iCamp") as i32,
        speed_cm: int(npc, "_iSpeed") as i32,
        hp: max_hp,
        max_hp,
        stats,
        base_stats,
        skills: attack_skills(data, id, pet),
        buffs: Vec::new(),
        next_attack_ms: 0,
        skill_ready_ms: BTreeMap::new(),
        next_search_ms: 0,
        next_move_ms: 0,
        target: None,
        dead: false,
        removed: false,
    })
}

pub fn candidates(
    pets: &std::collections::HashMap<i64, TowerPetUnit>,
    scene: i64,
    instance_id: i64,
) -> Vec<aoi::Candidate> {
    pets.values()
        .filter(|pet| !pet.removed && pet.scene == scene && pet.instance_id == instance_id)
        .map(|pet| aoi::Candidate {
            entity: aoi::Entity::Npc(pet.uid),
            pos: pet.pos,
        })
        .collect()
}

pub fn action_ms(configured: u64, attack_speed: i64, influenced: bool) -> u64 {
    if !influenced {
        return configured.max(200);
    }
    if configured == 0 {
        return 200;
    }
    ((configured as f64 * 100.0) / (attack_speed.max(1) as f64))
        .ceil()
        .max(200.0) as u64
}

pub fn sarah_fire_hit(row: &serde_json::Value) -> Option<crate::HitSkill> {
    if row.get("_kScriptLogic").and_then(serde_json::Value::as_str) != Some("Pet_MmSarah_23344")
        || ro3_data::numbers(row, "_kDamageParam1")
            .get(1)
            .is_none_or(|ratio| *ratio <= 0.0)
    {
        return None;
    }
    let chance = ro3_data::numbers(row, "_kDescData")
        .get(4)
        .copied()
        .unwrap_or(0.0);
    if !rand::thread_rng().gen_bool((chance / 100.0).clamp(0.0, 1.0)) {
        return None;
    }
    let mut fire = row.clone();
    if let Some(params) = fire
        .get_mut("_kDamageParam1")
        .and_then(serde_json::Value::as_array_mut)
    {
        let ratio = params
            .get(1)
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(0.0);
        params[0] = serde_json::json!(ratio);
        params.truncate(1);
    }
    if let Some(element) = fire.get_mut("_iEleType") {
        *element = serde_json::json!(4);
    }
    Some(crate::HitSkill::from_row(
        &fire,
        1,
        0,
        &std::collections::HashMap::new(),
    ))
}

pub fn surgery_heal(row: &serde_json::Value, attack: i64) -> Option<i64> {
    if row.get("_kScriptLogic").and_then(serde_json::Value::as_str) != Some("QunTiShouShu") {
        return None;
    }
    let ratio = ro3_data::numbers(row, "_kDamageParam1")
        .get(1)
        .copied()
        .filter(|ratio| *ratio > 0.0)?;
    Some((attack.max(0) as f64 * ratio / 10_000.0).floor().max(0.0) as i64)
}

pub fn magic_heal(row: &serde_json::Value, magic_attack: i64) -> i64 {
    let coefficient = ro3_data::numbers(row, "_kDamageParam1")
        .first()
        .copied()
        .unwrap_or(0.0);
    let flat = ro3_data::numbers(row, "_kDamageParam2")
        .first()
        .copied()
        .unwrap_or(0.0);
    (magic_attack.max(0) as f64 * coefficient / 10_000.0 + flat)
        .floor()
        .max(0.0) as i64
}

pub fn rectangle_contains(
    row: &serde_json::Value,
    origin: [f32; 3],
    face: f32,
    pos: [f32; 3],
) -> bool {
    let range = ro3_data::numbers(row, "_kRange");
    let length = range.first().copied().unwrap_or(0.0) as f32 / 100.0;
    let width = range.get(1).copied().unwrap_or(0.0) as f32 / 100.0;
    let (forward, side) = facing_offset(pos[0] - origin[0], pos[2] - origin[2], face);
    {
        forward >= 0.0 && forward <= length && side.abs() <= width * 0.5
    }
}

pub fn entity(
    pets: &std::collections::HashMap<i64, TowerPetUnit>,
    entity: aoi::Entity,
    now: u64,
) -> Option<EntityBase> {
    let aoi::Entity::Npc(uid) = entity else {
        return None;
    };
    pets.get(&uid)
        .filter(|pet| !pet.removed)
        .map(|pet| pet.entity(now))
}
