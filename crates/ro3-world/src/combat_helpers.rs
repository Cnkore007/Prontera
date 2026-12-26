//! Pure movement, monster AI, combat calculation, buff, and protocol helpers.

use super::*;

/// `WalkReq` of the mover to the `MovementChangeNtf` watchers receive
/// (`GameAoiSink.Movement`): a jump over 10 m is a teleport, a stop has no movement.
pub(crate) fn movement_change(
    role_id: i64,
    previous: [f32; 3],
    new_pos: [f32; 3],
    walk: &WalkReq,
    speed_cm: i64,
) -> MovementChangeNtf {
    let mut info = MovementInfo {
        pos: Some(Vec3 {
            x: new_pos[0],
            y: new_pos[1],
            z: new_pos[2],
        }),
        server_time: now_ms() as i64,
        face: walk.face,
        ..Default::default()
    };
    let mut transition = MovementTransitionType::MoveTransNormal as i32;
    let speed = speed_cm as f32 / 100.0 * walk.speed_rate.clamp(0.0, 1.0);
    let dx = previous[0] - new_pos[0];
    let dz = previous[2] - new_pos[2];
    if (dx * dx + dz * dz).sqrt() > 10.0 {
        transition = MovementTransitionType::MoveTransForceTeleport as i32;
        info.move_type = MovementType::MoveTypeNone as i32;
    } else if walk.b_stop || speed <= 0.0 {
        info.move_type = MovementType::MoveTypeNone as i32;
    } else {
        info.move_type = MovementType::MoveTypeWalk as i32;
        info.move_duration = 1000;
        info.movement_walk = Some(MovementWalk {
            dir: walk.dir,
            speed,
            acc: 0.0,
            end_height: new_pos[1],
        });
    }
    MovementChangeNtf {
        uid: role_id,
        trans_type: transition,
        movement_info: Some(info),
    }
}

/// A 31081 that only states where a unit is: no walk, no duration
/// (`SceneService.TeleportInMapAsync`). The player's own copy of a refused walk goes as
/// `MoveTransForceTeleport`, which the client applies to its controlled unit.
pub(crate) fn movement_at(
    role_id: i64,
    pos: [f32; 3],
    face: f32,
    transition: MovementTransitionType,
) -> MovementChangeNtf {
    MovementChangeNtf {
        uid: role_id,
        trans_type: transition as i32,
        movement_info: Some(MovementInfo {
            pos: Some(Vec3 {
                x: pos[0],
                y: pos[1],
                z: pos[2],
            }),
            server_time: now_ms() as i64,
            face,
            move_type: MovementType::MoveTypeNone as i32,
            ..Default::default()
        }),
    }
}

/// EntityBase of a server NPC: entity type 2 (`UT_Npc`), NPCConfig id as template,
/// scene-editor position (`SceneService.NpcEntity`).
pub(crate) fn npc_entity(npc: &ro3_data::WorldNpc) -> EntityBase {
    EntityBase {
        uuid: npc.uid as u64,
        entity_template_id: npc.npc_id as u64,
        entity_type: 2,
        name: npc.name.clone(),
        entity_camp: npc.camp as i64,
        face: npc.face,
        movement_info: Some(MovementInfo {
            pos: Some(Vec3 {
                x: npc.x,
                y: npc.y,
                z: npc.z,
            }),
            server_time: now_ms() as i64,
            face: npc.face,
            ..Default::default()
        }),
        notify_type: entity_base::NotifyType::All as i32,
        ..Default::default()
    }
}

/// A random point within the monster's roam distance of home, walked to at full speed
/// (`MonsterService.Roam`).
pub(crate) fn roam(
    unit: &mut MonsterUnit,
    nav: Option<&NavGrid>,
    now: u64,
) -> Option<MovementChangeNtf> {
    let mut rng = rand::thread_rng();
    let angle = rng.gen::<f64>() * std::f64::consts::TAU;
    let radius = rng.gen::<f64>() * f64::from(unit.template.roam_distance);
    let x = unit.home[0] + (angle.cos() as f32) * radius as f32;
    let z = unit.home[2] + (angle.sin() as f32) * radius as f32;
    walk_to(unit, nav, [x, unit.pos[1], z], 1.0, now)
}

/// Starts one straight walk segment (`MonsterService.WalkTo`). With a nav grid the end
/// height comes from the walkable layer nearest the monster and the leg must cross walkable
/// cells; without one the walk is allowed. Ends with a stop notification when the segment's
/// time is up.
pub(crate) fn walk_to(
    unit: &mut MonsterUnit,
    nav: Option<&NavGrid>,
    to: [f32; 3],
    speed_factor: f32,
    now: u64,
) -> Option<MovementChangeNtf> {
    if unit.combat.speed_cm <= 0 {
        return None;
    }
    let to = match nav {
        Some(nav) => [to[0], nav.walk_height(to[0], to[2], unit.pos[1])?, to[2]],
        None => to,
    };
    if nav.is_some_and(|nav| !nav.can_walk(unit.pos[0], unit.pos[1], unit.pos[2], to[0], to[2])) {
        return None;
    }
    let dx = to[0] - unit.pos[0];
    let dz = to[2] - unit.pos[2];
    let length = (dx * dx + dz * dz).sqrt();
    if length < 0.1 {
        return None;
    }
    let speed = unit.combat.speed_cm as f32 / 100.0 * speed_factor;
    if speed <= 0.0 {
        return None;
    }
    let end_ms = now + (length / speed * 1000.0).max(1.0) as u64;
    let face = facing_angle(unit.pos[0], unit.pos[2], to[0], to[2]);
    let from = unit.pos;
    unit.face = face;
    unit.moving = Some(WalkSegment {
        from,
        to,
        start_ms: now,
        end_ms,
        speed,
    });
    Some(MovementChangeNtf {
        uid: unit.uid,
        trans_type: MovementTransitionType::MoveTransNormal as i32,
        movement_info: Some(MovementInfo {
            pos: Some(Vec3 {
                x: from[0],
                y: from[1],
                z: from[2],
            }),
            server_time: now as i64,
            move_duration: (end_ms - now) as i32,
            face,
            move_type: MovementType::MoveTypeWalk as i32,
            movement_walk: Some(MovementWalk {
                dir: face,
                speed,
                acc: 0.0,
                end_height: to[1],
            }),
            ..Default::default()
        }),
    })
}

/// A chase leg is at most this long, so a wall met mid-leg is noticed (`MaxSegment`).
pub(crate) const MAX_SEGMENT: f32 = 12.0;
/// How often a chase re-paths while the target moves (`ChaseRepathMs`).
pub(crate) const CHASE_REPATH_MS: u64 = 400;
/// A chase step shorter than this stands still instead (`MinChaseStep`).
pub(crate) const MIN_CHASE_STEP: f32 = 0.2;
/// A chase leg stops this fraction of the attack range short of the target (`ApproachShare`).
pub(crate) const APPROACH_SHARE: f32 = 0.8;
/// Reach slack given to a target in range (`ReachSlack`).
pub(crate) const REACH_SLACK: f32 = 0.5;
/// The line of fire stops short of the target's own cell, which may be a blocked edge cell.
pub(crate) const TARGET_CELL_SLACK: f32 = 0.5;
/// A failed straight walk waits this long before it searches a way round (`PathBackoffMs`).
pub(crate) const PATH_BACKOFF_MS: u64 = 1000;
/// Cells a way-round search may expand, inside the monster tick (`DetourNodes`).
pub(crate) const DETOUR_NODES: usize = 4000;
/// How far the target may drift from where a way round was found (`DetourDrift`).
pub(crate) const DETOUR_DRIFT: f32 = 2.0;
/// Aggressive monsters look for a player on every fourth 50 ms tick, staggered by uid
/// (`LookEveryTicks`).
pub(crate) const LOOK_EVERY_TICKS: u64 = 4;
/// A monster that just engaged swings after this delay (`MonsterService.Engage`).
pub(crate) const ENGAGE_SWING_DELAY_MS: u64 = 300;

/// What one monster tick produces: a movement to broadcast, or a swing that starts the
/// attack timeline and schedules its hit.
#[derive(Debug, Clone)]
pub(crate) enum MonsterAction {
    Movement(Box<MovementChangeNtf>),
    Swing(SwingAction),
}

/// A started swing (`CombatService.MonsterAttackAsync`): the hit lands `hit_point_ms` later.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SwingAction {
    pub(crate) target: i64,
    pub(crate) skill: i32,
    pub(crate) target_pos: [f32; 3],
    pub(crate) face: f32,
    pub(crate) skill_ms: u32,
    pub(crate) hit_point_ms: u32,
}

/// One monster's tick (`MonsterService.Tick`, without pets, marches, skills, slow effects
/// and death): walk in progress, fight, return, then roam. `viewers` are the roles that can
/// see it and `players` resolves the role it fights.
#[cfg(test)]
pub(crate) fn tick_monster(
    unit: &mut MonsterUnit,
    viewers: &[i64],
    players: &HashMap<i64, PlayerView>,
    nav: Option<&NavGrid>,
    now: u64,
) -> Vec<MonsterAction> {
    tick_monster_inner(unit, viewers, players, nav, now, None)
}

pub(crate) fn tick_monster_with_companion(
    unit: &mut MonsterUnit,
    viewers: &[i64],
    players: &HashMap<i64, PlayerView>,
    nav: Option<&NavGrid>,
    now: u64,
    companion_target: Option<[f32; 3]>,
) -> Vec<MonsterAction> {
    tick_monster_inner(unit, viewers, players, nav, now, companion_target)
}

pub(crate) fn tick_monster_inner(
    unit: &mut MonsterUnit,
    viewers: &[i64],
    players: &HashMap<i64, PlayerView>,
    nav: Option<&NavGrid>,
    now: u64,
    companion_target: Option<[f32; 3]>,
) -> Vec<MonsterAction> {
    let mut out = Vec::new();
    // A corpse fights no more, roams no more and waits for its scheduled replacement.
    if unit.life != MonsterLife::Alive {
        return out;
    }
    if unit.companion_target.is_some() && companion_target.is_none() {
        unit.companion_target = None;
        if unit.target.is_none() {
            if let Some(message) = disengage(unit, nav, now) {
                out.push(MonsterAction::Movement(Box::new(message)));
            }
            return out;
        }
    }
    if now < unit.busy_until_ms {
        advance_walk(unit, now);
        if unit.moving.take().is_some() {
            out.push(MonsterAction::Movement(Box::new(monster_stop(unit, now))));
        }
        return out;
    }
    if unit.control.forbid_move {
        advance_walk(unit, now);
        if unit.moving.take().is_some() {
            out.push(MonsterAction::Movement(Box::new(monster_stop(unit, now))));
        }
        return out;
    }
    // A monster nobody sees, with nothing in progress, only moves its roam clock on.
    if viewers.is_empty()
        && unit.moving.is_none()
        && unit.target.is_none()
        && unit.companion_target.is_none()
        && !unit.returning
    {
        if now >= unit.next_roam_ms && unit.template.roam_distance > 0.0 {
            schedule_roam(unit, now);
        }
        return out;
    }
    if advance_walk(unit, now) {
        unit.moving = None;
        // A chase leg's end is not a stop: the fight starts its next move below.
        if unit.target.is_none() {
            out.push(MonsterAction::Movement(Box::new(monster_stop(unit, now))));
        }
    }
    if let Some(target_id) = unit.target {
        update_hatred(unit, players, now);
        let target = players.get(&target_id).copied();
        let lost = target.is_none_or(|target| {
            target.loading
                || target.dead
                || target.scene != unit.scene
                || target.instance_id != unit.instance_id
                || out_of_leash(unit, target.pos)
        });
        if lost {
            if let Some(next) = next_hated(unit, players, target_id) {
                set_target(unit, Some(next));
                unit.returning = false;
                return out;
            }
            if let Some(message) = disengage(unit, nav, now) {
                out.push(MonsterAction::Movement(Box::new(message)));
            }
            return out;
        }
        let target = target.expect("checked just above").pos;
        out.extend(fight(unit, nav, target_id, target, now));
        return out;
    }
    if unit.companion_target.is_some() {
        let target = companion_target.expect("companion target checked above");
        if out_of_leash(unit, target) {
            unit.companion_target = None;
            if let Some(message) = disengage(unit, nav, now) {
                out.push(MonsterAction::Movement(Box::new(message)));
            }
            return out;
        }
        if !unit.returning
            && !viewers.is_empty()
            && looks_around(now, unit.uid)
            && unit.template.aggressive
            && (unit.combat.speed_cm != 0 || unit.template.attack_range > 0.0)
        {
            if let Some(target_id) = nearest_target(unit, viewers, players) {
                engage(unit, target_id, now);
                return out;
            }
        }
        unit.returning = false;
        let distance = distance_xz(unit.pos, target);
        if distance <= unit.template.attack_range + REACH_SLACK {
            if unit.moving.is_some() {
                unit.moving = None;
                out.push(MonsterAction::Movement(Box::new(monster_stop(unit, now))));
            }
            if !unit.control.forbid_attack && now >= unit.next_swing_ms {
                let aspd = (unit.combat.base_aspd as f64 / 100.0).clamp(0.1, 5.0);
                let interval = ((f64::from(unit.template.swing_interval_ms)) / aspd)
                    .round()
                    .max(1.0) as u64;
                unit.next_swing_ms = now + interval;
                unit.face = facing_angle(unit.pos[0], unit.pos[2], target[0], target[2]);
                out.push(MonsterAction::Swing(SwingAction {
                    target: unit
                        .companion_target
                        .expect("companion target checked above")
                        as i64,
                    skill: unit.template.normal_attack,
                    target_pos: target,
                    face: unit.face,
                    skill_ms: unit.template.skill_ms,
                    hit_point_ms: unit.template.hit_point_ms,
                }));
            }
            return out;
        }
        if unit.combat.speed_cm <= 0 {
            unit.companion_target = None;
        } else {
            if unit.moving.is_none() || now >= unit.next_chase_ms {
                if let Some(message) = next_detour_leg(unit, nav, target[0], target[2], now) {
                    return vec![MonsterAction::Movement(Box::new(message))];
                }
                unit.next_chase_ms = now + CHASE_REPATH_MS;
                let go = MAX_SEGMENT.min(distance - unit.template.attack_range * APPROACH_SHARE);
                if go > MIN_CHASE_STEP {
                    let to = [
                        unit.pos[0] + (target[0] - unit.pos[0]) / distance * go,
                        unit.pos[1],
                        unit.pos[2] + (target[2] - unit.pos[2]) / distance * go,
                    ];
                    if let Some(message) = walk_to(unit, nav, to, 1.0, now) {
                        return vec![MonsterAction::Movement(Box::new(message))];
                    }
                    return walk_around(unit, nav, target[0], target[2], now)
                        .map(|message| MonsterAction::Movement(Box::new(message)))
                        .into_iter()
                        .collect();
                }
            }
            return out;
        }
    }
    // Aggressive monsters look for a player on every fourth 50 ms tick, staggered by uid.
    if !viewers.is_empty()
        && !unit.returning
        && looks_around(now, unit.uid)
        && unit.template.aggressive
        && (unit.combat.speed_cm != 0 || unit.template.attack_range > 0.0)
    {
        if let Some(target) = nearest_target(unit, viewers, players) {
            engage(unit, target, now);
            return out;
        }
    }
    // Back home: a lost fight's damage would be healed here when its AI lists the reset buff
    // (`MonsterService.Disengage`/`Tick`); no damage exists yet.
    if unit.returning && unit.moving.is_none() {
        unit.returning = false;
    }
    // Roam only where somebody can see it.
    if unit.moving.is_none()
        && unit.template.roam_distance > 0.0
        && schedule_roam(unit, now)
        && !viewers.is_empty()
    {
        if let Some(message) = roam(unit, nav, now) {
            out.push(MonsterAction::Movement(Box::new(message)));
        }
    }
    out
}

/// Moves the roam clock on when it is due; true when the monster may roam now
/// (`MonsterService.ScheduleRoam`).
pub(crate) fn schedule_roam(unit: &mut MonsterUnit, now: u64) -> bool {
    if now < unit.next_roam_ms {
        return false;
    }
    let roam_time = i64::from(unit.template.roam_time_ms.max(2000));
    let jitter = rand::thread_rng().gen_range(-roam_time / 4..roam_time / 4);
    unit.next_roam_ms = now.saturating_add_signed(roam_time + jitter);
    true
}

/// `(_tickNowMs / 50 + uid) % LookEveryTicks == 0` (`MonsterService.LooksAround`): a quarter
/// of the monsters look each tick, so a player is noticed within 200 ms.
pub(crate) fn looks_around(now: u64, uid: i64) -> bool {
    (now / 50 + uid as u64).is_multiple_of(LOOK_EVERY_TICKS)
}

/// The nearest player in view (`MonsterService.NearestTarget`); a loading client is skipped
/// (upstream engages it and loses it again in the first Fight tick).
pub(crate) fn nearest_target(
    unit: &MonsterUnit,
    viewers: &[i64],
    players: &HashMap<i64, PlayerView>,
) -> Option<i64> {
    let mut nearest = None;
    let mut best = f32::MAX;
    for id in viewers {
        let Some(player) = players.get(id) else {
            continue;
        };
        if player.loading
            || player.dead
            || player.scene != unit.scene
            || player.instance_id != unit.instance_id
        {
            continue;
        }
        let distance = distance_xz(unit.pos, player.pos);
        let visible = !unit.control.blind || distance <= 5.0;
        if visible && distance <= unit.template.view_range && distance < best {
            best = distance;
            nearest = Some(*id);
        }
    }
    nearest
}

/// Starts a fight (`MonsterService.Engage`): the first swing is 300 ms out, and a fresh
/// target ends any way round found for the old one.
pub(crate) fn engage(unit: &mut MonsterUnit, target: i64, now: u64) {
    unit.threat.entry(target).or_insert(Threat {
        value: 0,
        last_hit_ms: now,
        declined_at_ms: now,
    });
    if unit.target.is_none() {
        unit.next_swing_ms = now + ENGAGE_SWING_DELAY_MS;
    }
    set_target(unit, Some(target));
    unit.returning = false;
}

pub(crate) fn set_target(unit: &mut MonsterUnit, target: Option<i64>) {
    if unit.target == target {
        return;
    }
    unit.target = target;
    end_detour(unit);
}

/// Gives up the fight (`MonsterService.Disengage`) and walks home at twice its speed (buff
/// 901501 upstream).
pub(crate) fn disengage(
    unit: &mut MonsterUnit,
    nav: Option<&NavGrid>,
    now: u64,
) -> Option<MovementChangeNtf> {
    unit.threat.clear();
    set_target(unit, None);
    end_detour(unit);
    unit.returning = true;
    if unit.combat.speed_cm > 0 {
        walk_to(unit, nav, unit.home, 2.0, now)
    } else {
        None
    }
}

/// The fight is lost when the target leaves the leash circle around home; a monster that can
/// walk is given its reach slack (`MonsterService.OutOfLeash`).
pub(crate) fn out_of_leash(unit: &MonsterUnit, target: [f32; 3]) -> bool {
    let slack = if unit.combat.speed_cm > 0 {
        unit.template.attack_range + REACH_SLACK
    } else {
        0.0
    };
    distance_xz(unit.home, target) > unit.template.leash_distance + slack
}

/// One tick of a fight (`MonsterService.Fight`): in reach it stops and swings, otherwise it
/// chases in short legs, walking round an obstacle the straight leg crosses.
pub(crate) fn fight(
    unit: &mut MonsterUnit,
    nav: Option<&NavGrid>,
    target_id: i64,
    target: [f32; 3],
    now: u64,
) -> Vec<MonsterAction> {
    let mut out = Vec::new();
    let len = distance_xz(unit.pos, target);
    let in_reach = len <= unit.template.attack_range + REACH_SLACK
        && line_of_fire(unit, nav, target[0], target[2]);
    if in_reach {
        end_detour(unit);
        if unit.moving.is_some() {
            unit.moving = None;
            out.push(MonsterAction::Movement(Box::new(monster_stop(unit, now))));
        }
        if in_reach && !unit.control.forbid_attack && now >= unit.next_swing_ms {
            let aspd = (unit.combat.base_aspd as f64 / 100.0).clamp(0.1, 5.0);
            let interval = ((f64::from(unit.template.swing_interval_ms)) / aspd)
                .round()
                .max(1.0) as u64;
            unit.next_swing_ms = now + interval;
            unit.face = facing_angle(unit.pos[0], unit.pos[2], target[0], target[2]);
            out.push(MonsterAction::Swing(SwingAction {
                target: target_id,
                skill: unit.template.normal_attack,
                target_pos: target,
                face: unit.face,
                skill_ms: unit.template.skill_ms,
                hit_point_ms: unit.template.hit_point_ms,
            }));
        }
        return out;
    }
    if unit.combat.speed_cm <= 0 {
        return out;
    }
    // Re-path every 400 ms or when the segment ended; a way round runs to its end, or the
    // straight walk would pull the monster back into the wall it was going round.
    if unit.moving.is_none() || (now >= unit.next_chase_ms && !unit.detour.active) {
        if let Some(message) = next_detour_leg(unit, nav, target[0], target[2], now) {
            return vec![MonsterAction::Movement(Box::new(message))];
        }
        unit.next_chase_ms = now + CHASE_REPATH_MS;
        let dx = target[0] - unit.pos[0];
        let dz = target[2] - unit.pos[2];
        let go = MAX_SEGMENT.min(len - unit.template.attack_range * APPROACH_SHARE);
        if go > MIN_CHASE_STEP {
            let to = [
                unit.pos[0] + dx / len * go,
                unit.pos[1],
                unit.pos[2] + dz / len * go,
            ];
            if let Some(message) = walk_to(unit, nav, to, 1.0, now) {
                return vec![MonsterAction::Movement(Box::new(message))];
            }
            return walk_around(unit, nav, target[0], target[2], now)
                .map(|message| MonsterAction::Movement(Box::new(message)))
                .into_iter()
                .collect();
        }
        if len <= unit.template.attack_range + REACH_SLACK {
            return walk_around(unit, nav, target[0], target[2], now)
                .map(|message| MonsterAction::Movement(Box::new(message)))
                .into_iter()
                .collect();
        }
    }
    out
}

/// A monster swings or shoots only along a line the nav grid lets it walk; one that cannot
/// walk has no way round a wall either and hits as before (`MonsterService.LineOfFire`).
pub(crate) fn line_of_fire(unit: &MonsterUnit, nav: Option<&NavGrid>, x: f32, z: f32) -> bool {
    if unit.combat.speed_cm <= 0 {
        return true;
    }
    let Some(nav) = nav else {
        return true;
    };
    // A player at the edge of a wall may stand in a blocked cell: the line runs to the
    // walkable cell beside it and stops short of the target's own cell.
    let (x, z) = nav
        .nearest_walkable(x, z, unit.pos[1], 1)
        .map_or((x, z), |end| (end[0], end[2]));
    let dx = x - unit.pos[0];
    let dz = z - unit.pos[2];
    let len = (dx * dx + dz * dz).sqrt();
    if len <= TARGET_CELL_SLACK {
        return true;
    }
    let t = (len - TARGET_CELL_SLACK) / len;
    nav.can_walk(
        unit.pos[0],
        unit.pos[1],
        unit.pos[2],
        unit.pos[0] + dx * t,
        unit.pos[2] + dz * t,
    )
}

/// A swing's damage reads its `SkillConfig` row (`CombatService.BaseDamage` fields for a
/// monster attacker).
#[derive(Debug, Clone, Copy)]
pub(crate) struct HitSkill {
    pub(crate) magic: bool,
    /// Selected `_kDamageParam1` entry (10000 when absent).
    pub(crate) ratio: f64,
    /// Selected `_kDamageParam2` entry (0 when absent).
    pub(crate) flat: f64,
    /// `_iSkillHit` 10000 or more never misses.
    pub(crate) never_miss: bool,
    /// `_iSkillCri` / 10000.
    pub(crate) crit_rate: f64,
    /// `_iEleType` when above Neutral, else the monster's own element.
    pub(crate) element: i32,
    /// `_kDamageFormulaExtra` factor evaluated against the attacker's final attributes.
    pub(crate) formula_factor: f64,
    pub(crate) skill_hit: bool,
    pub(crate) ranged: bool,
    pub(crate) skill_id: i32,
}

/// The per-target damage-parameter branch (`CombatService.DamageBranch`). Only a row with
/// two ratio entries opts in; the flat array independently defaults to zero when shorter.
pub(crate) fn damage_branch(
    row: &serde_json::Value,
    target: Option<&ro3_data::MonsterTemplate>,
    holy_cross_weapon: bool,
    stealthed: bool,
) -> usize {
    if ro3_data::numbers(row, "_kDamageParam1").len() < 2 {
        return 0;
    }
    let script = row.get("_kScriptLogic").and_then(serde_json::Value::as_str);
    let selected = match script {
        Some(
            "ShieldPress" | "ShieldPresss1" | "ShieldSpell" | "EarthDrive" | "Smite3" | "Smite2"
            | "ProtectionAttack" | "ProtectionAttack2",
        ) => target.is_some(),
        Some("Soul_Strike") => {
            target.is_some_and(|target| target.race == 5 || target.element == 10)
        }
        Some("Magnus_Exorcismus" | "Magnus_ExorcismusBD") => target
            .is_some_and(|target| matches!(target.race, 3 | 5) || matches!(target.element, 8 | 10)),
        Some("HolyCross") => holy_cross_weapon,
        Some("Ambush") => stealthed,
        _ => false,
    };
    usize::from(selected)
}

impl HitSkill {
    pub(crate) fn from_row(
        row: &serde_json::Value,
        monster_element: i32,
        branch: usize,
        attributes: &HashMap<i32, i64>,
    ) -> Self {
        let magic = ro3_data::int(row, "_iDmgType") == 2;
        let ratio = ro3_data::numbers(row, "_kDamageParam1")
            .get(branch)
            .copied()
            .unwrap_or(10_000.0);
        let mut flat = ro3_data::numbers(row, "_kDamageParam2")
            .get(branch)
            .copied()
            .unwrap_or(0.0);
        let formula_index = if row
            .get("_kDamageFormulaExtra")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|names| names.len() > 1 && branch < names.len())
        {
            branch
        } else {
            0
        };
        let formula_name = row
            .get("_kDamageFormulaExtra")
            .and_then(serde_json::Value::as_array)
            .and_then(|names| names.get(formula_index))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let formula_params = row
            .get("_kDamageParamExtra")
            .and_then(serde_json::Value::as_array)
            .and_then(|tuples| tuples.get(formula_index))
            .and_then(serde_json::Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(ro3_data::number)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let stat = |id: i64| -> f64 {
            let id = if id == 114 { 115 } else { id as i32 };
            attributes.get(&id).copied().unwrap_or(0).max(0) as f64
        };
        let formula_factor = match formula_name {
            "AXaddBplus1" if formula_params.len() >= 3 && formula_params[2] > 0.0 => {
                1.0 + formula_params[0] * stat(formula_params[1] as i64) / formula_params[2]
            }
            "AXaddBplus1_withlimit" if formula_params.len() >= 4 && formula_params[2] > 0.0 => {
                1.0 + formula_params[0] * stat(formula_params[1] as i64).min(formula_params[3])
                    / formula_params[2]
            }
            "T_AXadd0_etc" if formula_params.len() >= 4 => {
                1.0 + formula_params[1] * stat(formula_params[2] as i64) / 10_000.0
            }
            "T_AXadd0_etc_withlimit" if formula_params.len() >= 5 => {
                1.0 + formula_params[1] * stat(formula_params[2] as i64).min(formula_params[4])
                    / 10_000.0
            }
            "T_AXadd0_etc_withlimit" if formula_params.len() >= 4 => {
                1.0 + formula_params[1] * stat(formula_params[2] as i64).min(formula_params[3])
                    / 10_000.0
            }
            _ => 1.0,
        };
        if formula_name == "T_AXaddBadd3_etc"
            && formula_params.len() >= 4
            && formula_params[1] == 0.0
        {
            flat += formula_params[3];
        }
        let never_miss = ro3_data::int(row, "_iSkillHit") >= 10_000;
        let crit_rate = ro3_data::int(row, "_iSkillCri") as f64 / 10_000.0;
        let dealt = ro3_data::int(row, "_iEleType") as i32;
        let element = if dealt > 1 { dealt } else { monster_element };
        Self {
            magic,
            ratio,
            flat,
            never_miss,
            crit_rate,
            element,
            formula_factor,
            skill_hit: ro3_data::int(row, "_iIsNormalAtk") != 1,
            ranged: ro3_data::int(row, "_iDistanceType") == 2,
            skill_id: Self::skill_id(row),
        }
    }

    pub(crate) fn skill_id(row: &serde_json::Value) -> i32 {
        let group = ro3_data::int(row, "_iSkillID") as i32;
        if group > 0 {
            group
        } else {
            ro3_data::int(row, "_iID") as i32
        }
    }
}

/// The dice one hit rolls, in the order the formula reads them (hit, damage float, crit).
/// Play draws them from `thread_rng`; tests swap in fixed values (`CombatService.Rolls`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct HitRolls {
    pub(crate) hit: f64,
    pub(crate) damage_float: f64,
    pub(crate) crit: f64,
}

impl HitRolls {
    pub(crate) fn roll() -> Self {
        let mut rng = rand::thread_rng();
        Self {
            hit: rng.gen(),
            damage_float: rng.gen(),
            crit: rng.gen(),
        }
    }
}

/// One monster swing's damage (`CombatService.Damage` with a monster attacker). The live
/// combat overlay is used at hit time, not the template captured when the swing started.
pub(crate) fn monster_combat_hit_damage(
    combat: &MonsterCombat,
    template: &MonsterTemplate,
    skill: Option<HitSkill>,
    defender: &DefenderStats,
    rolls: HitRolls,
    element_correction: f64,
) -> (i64, DamageHitResult) {
    let Some(skill) = skill else {
        return (combat.atk.max(1), DamageHitResult::Normal);
    };
    let attacker = AttackerStats {
        atk: combat.atk,
        matk: combat.matk,
        hit: combat.hit,
        cri: combat.cri,
        level: template.level,
        attributes: HashMap::new(),
        race: template.race,
        element: template.element,
        size: template.size,
        kind: if template.max_hp >= 100_000 {
            UnitKind::Boss
        } else {
            UnitKind::Normal
        },
    };
    strike_damage(&attacker, skill, defender, rolls, element_correction)
}

/// Template-only form used by formula tests; production reads `MonsterUnit.combat`.
#[cfg(test)]
pub(crate) fn monster_hit_damage(
    template: &MonsterTemplate,
    skill: Option<HitSkill>,
    defender: &DefenderStats,
    rolls: HitRolls,
    element_correction: f64,
) -> (i64, DamageHitResult) {
    monster_combat_hit_damage(
        &MonsterCombat::from_template(template),
        template,
        skill,
        defender,
        rolls,
        element_correction,
    )
}

/// The attribute multiplier from `DamageAttributes.Factor`; groups add internally and
/// multiply externally, clamped to the upstream 0.1..10 range.
pub(crate) fn damage_attribute_factor(
    attacker: &AttackerStats,
    defender: &DefenderStats,
    magic: bool,
    ranged: bool,
    skill_hit: bool,
    dealt_element: i32,
) -> f64 {
    let a = |id: i32| attacker.attributes.get(&id).copied().unwrap_or(0) as f64;
    let b = |id: i32| defender.attributes.get(&id).copied().unwrap_or(0) as f64;
    let group = |shift: i32| {
        let typed = if magic {
            if ranged {
                (252, 253)
            } else {
                (250, 251)
            }
        } else if ranged {
            (229, 230)
        } else {
            (227, 228)
        };
        (a(215 + shift) - b(216 + shift)
            + if magic {
                a(213 + shift) - b(214 + shift)
            } else {
                a(211 + shift) - b(212 + shift)
            }
            + a(typed.0 + shift)
            - b(typed.1 + shift))
            / 10_000.0
    };
    let mut factor = 1.0 + group(0);
    factor *= 1.0 + group(1000);
    if skill_hit {
        factor *= 1.0 + (a(225) - b(226)) / 10_000.0;
    }
    let mut typed = if (1..=10).contains(&defender.race) {
        a(400 + defender.race)
    } else {
        0.0
    };
    if (1..=10).contains(&attacker.race) {
        typed -= b(410 + attacker.race);
    }
    if (1..=10).contains(&dealt_element) {
        typed += a(300 + dealt_element) - b(310 + dealt_element);
    }
    if (1..=10).contains(&defender.element) {
        typed += a(320 + defender.element);
    }
    if (1..=10).contains(&attacker.element) {
        typed -= b(330 + attacker.element);
    }
    if (1..=3).contains(&defender.size) {
        typed += a(499 + 2 * defender.size);
    }
    if (1..=3).contains(&attacker.size) {
        typed -= b(499 + 2 * attacker.size + 1);
    }
    typed += match defender.kind {
        UnitKind::Boss => a(601),
        UnitKind::Normal => a(603),
        UnitKind::Player => 0.0,
    };
    typed -= match attacker.kind {
        UnitKind::Boss => b(602),
        UnitKind::Normal => b(604),
        UnitKind::Player => 0.0,
    };
    factor *= 1.0 + typed / 10_000.0;
    if defender.kind != UnitKind::Player {
        let mastery = a(231).max(0.0);
        factor *= 1.0 + mastery / (mastery + 10_000.0);
    }
    if attacker.kind != UnitKind::Player {
        let protection = b(232).max(0.0);
        factor *= 1.0 - protection / (protection + 10_000.0);
    }
    factor.clamp(0.1, 10.0)
}

/// The shared hit formula (`CombatService.Damage`): hit rate, skill ratio and flat, the
/// defense factor, the `EleConfig` element correction, the damage float and a crit.
pub(crate) fn strike_damage(
    attacker: &AttackerStats,
    skill: HitSkill,
    defender: &DefenderStats,
    rolls: HitRolls,
    element_correction: f64,
) -> (i64, DamageHitResult) {
    // Hit: dodge = FLEE/(FLEE + 600), the attacker's HIT adds back; clamped to [0.3, 1].
    if !skill.never_miss {
        let hit_rate = (1.0 - defender.flee as f64 / (defender.flee as f64 + 600.0)
            + attacker.hit as f64 / (attacker.hit as f64 + 600.0) * 0.5)
            .clamp(0.3, 1.0);
        if rolls.hit >= hit_rate {
            return (0, DamageHitResult::Miss);
        }
    }
    let source = match skill.skill_id {
        12201 | 14316 => attacker.matk,
        15210 | 15240 => attacker.atk.saturating_add(attacker.matk),
        _ if skill.magic => attacker.matk,
        _ => attacker.atk,
    } as f64;
    // DamageFormulaExtra raises the ratio, not the flat component.
    let mut damage = source * skill.ratio * skill.formula_factor / 10_000.0 + skill.flat;
    let defense = if skill.magic {
        let flat = attacker.attributes.get(&219).copied().unwrap_or(0);
        let percent = attacker.attributes.get(&220).copied().unwrap_or(0);
        (defender.mdef as f64 - flat as f64).max(0.0) * (1.0 - percent as f64 / 10_000.0).max(0.0)
    } else {
        let flat = attacker.attributes.get(&217).copied().unwrap_or(0);
        let percent = attacker.attributes.get(&218).copied().unwrap_or(0);
        (defender.def as f64 - flat as f64).max(0.0) * (1.0 - percent as f64 / 10_000.0).max(0.0)
    };
    let k = 20.0 * f64::from(attacker.level.max(1));
    damage *= k / (k + defense);
    // Bonus ATK/MATK ignores defense; Bonus DEF/MDEF subtracts from it.
    let bonus = if skill.magic {
        attacker.attributes.get(&222).copied().unwrap_or(0)
            - defender.attributes.get(&224).copied().unwrap_or(0)
    } else {
        attacker.attributes.get(&221).copied().unwrap_or(0)
            - defender.attributes.get(&223).copied().unwrap_or(0)
    };
    damage = (damage + bonus as f64).max(0.0);
    // EleConfig supplies the advantage; the defender's 236 reduces only that advantage.
    let counter_resistance = defender.attributes.get(&236).copied().unwrap_or(0);
    let advantage = if element_correction > 0.0 {
        element_correction * (1.0 - counter_resistance as f64 / 10_000.0).clamp(0.0, 1.0)
    } else {
        element_correction
    };
    damage *= (1.0 + advantage / 10_000.0).clamp(0.1, 10.0);
    damage *= damage_attribute_factor(
        attacker,
        defender,
        skill.magic,
        skill.ranged,
        skill.skill_hit,
        skill.element,
    );
    damage *= 0.97 + rolls.damage_float * 0.06;
    let mut result = DamageHitResult::Normal;
    let crit_chance = attacker.attributes.get(&237).copied().unwrap_or(0)
        - defender.attributes.get(&238).copied().unwrap_or(0);
    let crit_rate =
        (attacker.cri - defender.res_cri + crit_chance).max(0) as f64 / 10_000.0 * skill.crit_rate;
    if rolls.crit < crit_rate {
        let crit_damage = attacker.attributes.get(&209).copied().unwrap_or(0)
            - defender.attributes.get(&210).copied().unwrap_or(0);
        damage *= (1.5 + crit_damage as f64 / 10_000.0).max(1.0);
        result = DamageHitResult::Critical;
    }
    (damage.round().max(1.0) as i64, result)
}

/// `EleConfig` row of the defender's element, column of the attacker's (/10000); 0 when the
/// table or the column is missing (`CombatService.ElementFactor`).
pub(crate) fn element_factor(data: &ro3_data::GameData, attacker: i32, defender: i32) -> f64 {
    const COLUMNS: [&str; 10] = [
        "_iNone", "_iWind", "_iEarth", "_iFire", "_iWater", "_iPoison", "_iHoly", "_iShadow",
        "_iGhost", "_iUndead",
    ];
    if !(1..=10).contains(&attacker) {
        return 0.0;
    }
    let Some(row) = data.row("EleConfig", i64::from(defender)) else {
        return 0.0;
    };
    ro3_data::int(row, COLUMNS[(attacker - 1) as usize]) as f64
}

/// A straight chase step failed: walks the first leg of a route round the obstacle, at most
/// once per [`PATH_BACKOFF_MS`] (`MonsterService.WalkAround`).
pub(crate) fn walk_around(
    unit: &mut MonsterUnit,
    nav: Option<&NavGrid>,
    x: f32,
    z: f32,
    now: u64,
) -> Option<MovementChangeNtf> {
    let nav = nav?;
    if now < unit.next_path_ms {
        return None;
    }
    unit.next_path_ms = now + PATH_BACKOFF_MS;
    let goal = [x, z];
    // A target in a blocked edge cell is reached at the walkable cell beside it; FindPath
    // refuses a blocked goal.
    let (x, z) = nav
        .nearest_walkable(x, z, unit.pos[1], 1)
        .map_or((x, z), |end| (end[0], end[2]));
    let route = nav.find_path(
        unit.pos[0],
        unit.pos[1],
        unit.pos[2],
        x,
        z,
        MAX_SEGMENT,
        DETOUR_NODES,
    )?;
    let from = [unit.pos[0], unit.pos[2]];
    let mut legs: VecDeque<[f32; 2]> = route
        .iter()
        .map(|point| [point[0], point[2]])
        .filter(|point| distance_2d(from, *point) > 0.2)
        .collect();
    let first = *legs.front()?;
    let message = walk_to(unit, Some(nav), [first[0], unit.pos[1], first[1]], 1.0, now)?;
    legs.pop_front();
    unit.detour = Detour {
        legs,
        goal,
        active: true,
    };
    Some(message)
}

/// A leg of the way round ended: walks the next one, while the target stays within
/// [`DETOUR_DRIFT`] of where the route was found (`MonsterService.NextDetourLeg`).
pub(crate) fn next_detour_leg(
    unit: &mut MonsterUnit,
    nav: Option<&NavGrid>,
    target_x: f32,
    target_z: f32,
    now: u64,
) -> Option<MovementChangeNtf> {
    if unit.moving.is_some()
        || unit.detour.legs.is_empty()
        || distance_2d(unit.detour.goal, [target_x, target_z]) > DETOUR_DRIFT
    {
        if unit.moving.is_none() {
            end_detour(unit);
        }
        return None;
    }
    let next = *unit.detour.legs.front()?;
    let goal = unit.detour.goal;
    let Some(message) = walk_to(unit, nav, [next[0], unit.pos[1], next[1]], 1.0, now) else {
        end_detour(unit);
        return None;
    };
    unit.detour.legs.pop_front();
    unit.detour.goal = goal;
    unit.detour.active = true;
    Some(message)
}

pub(crate) fn end_detour(unit: &mut MonsterUnit) {
    unit.detour.active = false;
    unit.detour.legs.clear();
}

/// Moves the monster along its walk segment to `now` (`MonsterUnit.Advance`); true when
/// the segment has ended.
pub(crate) fn advance_walk(unit: &mut MonsterUnit, now: u64) -> bool {
    let Some(segment) = unit.moving else {
        return false;
    };
    let elapsed = now.saturating_sub(segment.start_ms) as f32;
    let length = segment.end_ms.saturating_sub(segment.start_ms) as f32;
    let t = if length <= 0.0 {
        1.0
    } else {
        (elapsed / length).clamp(0.0, 1.0)
    };
    unit.pos = [
        segment.from[0] + (segment.to[0] - segment.from[0]) * t,
        segment.from[1] + (segment.to[1] - segment.from[1]) * t,
        segment.from[2] + (segment.to[2] - segment.from[2]) * t,
    ];
    now >= segment.end_ms
}

pub(crate) fn distance_xz(a: [f32; 3], b: [f32; 3]) -> f32 {
    distance_2d([a[0], a[2]], [b[0], b[2]])
}

pub(crate) fn distance_2d(a: [f32; 2], b: [f32; 2]) -> f32 {
    let dx = a[0] - b[0];
    let dz = a[1] - b[1];
    (dx * dx + dz * dz).sqrt()
}

/// The 31081 stop of a monster that reached its segment's end (`MonsterService.Stop`).
pub(crate) fn monster_stop(unit: &MonsterUnit, now: u64) -> MovementChangeNtf {
    MovementChangeNtf {
        uid: unit.uid,
        trans_type: MovementTransitionType::MoveTransNormal as i32,
        movement_info: Some(MovementInfo {
            pos: Some(Vec3 {
                x: unit.pos[0],
                y: unit.pos[1],
                z: unit.pos[2],
            }),
            server_time: now as i64,
            face: unit.face,
            move_type: MovementType::MoveTypeNone as i32,
            ..Default::default()
        }),
    }
}

/// Facing in degrees as `WalkReq.dir` (0 = +z, clockwise toward +x).
pub(crate) fn facing_angle(from_x: f32, from_z: f32, to_x: f32, to_z: f32) -> f32 {
    let degrees = (to_x - from_x).atan2(to_z - from_z).to_degrees();
    if degrees < 0.0 {
        degrees + 360.0
    } else {
        degrees
    }
}

/// `CombatService.FacingOffset`: an offset from a point as (forward, side) against a facing
/// in degrees (0 = +z, clockwise toward +x).
pub(crate) fn facing_offset(dx: f32, dz: f32, face: f32) -> (f32, f32) {
    let angle = face.to_radians();
    let (sin, cos) = angle.sin_cos();
    (dx * sin + dz * cos, dx * cos - dz * sin)
}

/// `SkillAreaContains` for the ported shapes: a circle (any release without a rectangle
/// shape), a fan (release 4, `_kRange[1]` degrees) and a FixCircle's `_kRange[3]` forward
/// offset. A missing `_kRange` is 3 m; `_iAreaHeightRange` limits the height difference.
pub(crate) fn inside_area(
    center: [f32; 3],
    face: f32,
    release: i64,
    range: &[f64],
    pos: [f32; 3],
) -> bool {
    let radius = range.first().copied().unwrap_or(300.0) as f32 / 100.0;
    let dx = pos[0] - center[0];
    let dz = pos[2] - center[2];
    let (forward, side) = facing_offset(dx, dz, face);
    if release == 2 && range.get(3).copied().unwrap_or(0.0) > 0.0 {
        let offset = range[3] as f32 / 100.0;
        return ((forward - offset).powi(2) + side * side).sqrt() <= radius + 0.1;
    }
    if (dx * dx + dz * dz).sqrt() > radius + 0.1 {
        return false;
    }
    release != 4
        || side.abs().atan2(forward).to_degrees()
            <= range.get(1).copied().unwrap_or(90.0) as f32 / 2.0
}

/// The monster's effective stat sheet (`CombatService.MonsterStats`): template values plus
/// the live hostile buffs' `_kChangeAttri` × piles, through the client's attribute pipeline.
pub(crate) fn monster_stat_sheet(
    data: &ro3_data::GameData,
    unit: &MonsterUnit,
    now: u64,
) -> StatSheet {
    let template = &unit.template;
    let mut raw: HashMap<i32, f64> = [
        (attr::MAX_HP, template.max_hp as f64),
        (attr::ATK, template.atk as f64),
        (attr::MATK, template.matk as f64),
        (attr::DEF, template.def as f64),
        (attr::MDEF, template.mdef as f64),
        (attr::HIT, template.hit as f64),
        (attr::FLEE, template.flee as f64),
        (attr::CRI, template.cri as f64),
        (attr::RES_CRI, template.res_cri as f64),
        (attr::SPEED, template.speed_cm as f64),
        (attr::BASE_ASPD, 100.0),
        (attr::CAST_SPEED, template.cast_speed as f64),
    ]
    .into_iter()
    .collect();
    for buff in unit.buffs.iter().filter(|buff| buff.expire_ms > now) {
        let Some(row) = data.row("BuffConfig", i64::from(buff.config_id)) else {
            continue;
        };
        for (id, value) in ro3_data::pairs(row, "_kChangeAttri") {
            *raw.entry(id as i32).or_default() += value * f64::from(buff.pile);
        }
    }
    data.compute_stats(&raw)
}

pub(crate) fn monster_combat(sheet: &StatSheet) -> MonsterCombat {
    MonsterCombat {
        atk: sheet.value(attr::ATK),
        matk: sheet.value(attr::MATK),
        def: sheet.value(attr::DEF),
        mdef: sheet.value(attr::MDEF),
        hit: sheet.value(attr::HIT),
        flee: sheet.value(attr::FLEE),
        cri: sheet.value(attr::CRI),
        res_cri: sheet.value(attr::RES_CRI),
        speed_cm: sheet.value(attr::SPEED).clamp(0, i64::from(i32::MAX)) as i32,
        cast_speed: sheet.value(attr::CAST_SPEED),
        base_aspd: sheet.value(attr::BASE_ASPD),
    }
}

/// EntityBase of a monster: entity type 1 (`UT_Monster`), NPCConfig id as template,
/// empty name (the client shows NPCConfig's), element and camp, HP in properties
/// (`MonsterUnit.Entity`).
pub(crate) fn monster_entity(unit: &MonsterUnit, now: u64) -> EntityBase {
    let template = &unit.template;
    let properties = vec![
        AoIProperty {
            idx: 101,
            data: template.max_hp,
            base_data: template.max_hp,
        },
        AoIProperty {
            idx: 2000,
            data: unit.hp,
            base_data: unit.hp,
        },
        AoIProperty {
            idx: 2002,
            data: template.level as i64,
            base_data: template.level as i64,
        },
        AoIProperty {
            idx: 113,
            data: unit.combat.speed_cm as i64,
            base_data: unit.combat.speed_cm as i64,
        },
        AoIProperty {
            idx: 102,
            data: template.max_sp,
            base_data: template.max_sp,
        },
        AoIProperty {
            idx: 2001,
            data: template.max_sp,
            base_data: template.max_sp,
        },
    ];
    let mut movement = MovementInfo {
        pos: Some(Vec3 {
            x: unit.pos[0],
            y: unit.pos[1],
            z: unit.pos[2],
        }),
        server_time: now as i64,
        face: unit.face,
        ..Default::default()
    };
    // A monster seen mid-walk continues it on the client (`MonsterUnit.CurrentMovement`).
    if let Some(segment) = unit.moving {
        if segment.end_ms > now {
            movement.move_type = MovementType::MoveTypeWalk as i32;
            movement.move_duration = segment.end_ms.saturating_sub(now) as i32;
            movement.movement_walk = Some(MovementWalk {
                dir: unit.face,
                speed: segment.speed,
                acc: 0.0,
                end_height: segment.to[1],
            });
        }
    }
    let mut entity = EntityBase {
        uuid: unit.uid as u64,
        entity_template_id: template.npc_id as u64,
        entity_type: 1,
        name: String::new(),
        entity_camp: template.camp as i64,
        element_type: template.element,
        // A corpse stays in the scene as a Dead entity until its body time is up
        // (`MonsterUnit.Entity`).
        state: if unit.life == MonsterLife::Alive {
            EntityState::Alive as i32
        } else {
            EntityState::Dead as i32
        },
        born_time_ms: unit.born_time_ms as i64,
        face: unit.face,
        property: properties,
        notify_type: entity_base::NotifyType::All as i32,
        movement_info: Some(movement),
        ..Default::default()
    };
    let live: Vec<BuffInfo> = unit
        .buffs
        .iter()
        .filter(|buff| buff.expire_ms > now)
        .map(wire_buff)
        .collect();
    if !live.is_empty() {
        entity.buff_data = Some(AoIBuffInfo {
            add_buffs: live,
            remove_buffs: Vec::new(),
        });
    }
    if unit.control.status != 0 {
        entity.obj_state = Some(AoiObjStateInfo {
            data: Some(CommonBigMask {
                values: vec![unit.control.status],
            }),
        });
    }
    if unit.control.forbidden != 0 {
        entity.obj_forbid = Some(AoiObjForbidInfo {
            data: Some(CommonBigMask {
                values: vec![unit.control.forbidden],
            }),
        });
    }
    if unit.control.stagger != 0 {
        entity.obj_stagger = Some(AoiObjStaggerInfo {
            stagger_mask: unit.control.stagger,
        });
    }
    entity.custom_datas = unit.custom_data.clone();
    entity
}

/// 31048 carrying a monster's current HP (`MonsterService.Hp`).
pub(crate) fn monster_hp_change(uid: i64, hp: i64) -> AoiAttrChange {
    AoiAttrChange {
        entity_uuid: uid as u64,
        property: vec![AoIProperty {
            idx: 2000,
            data: hp,
            base_data: 0,
        }],
        ..Default::default()
    }
}

/// 31049 with a monster's Dead/Alive state and its identity (`MonsterUnit.StateChange`).
pub(crate) fn monster_state_change(uid: i64, template: &MonsterTemplate, dead: bool) -> EntityBase {
    EntityBase {
        uuid: uid as u64,
        notify_type: entity_base::NotifyType::Base as i32,
        state: if dead {
            EntityState::Dead
        } else {
            EntityState::Alive
        } as i32,
        entity_template_id: template.npc_id as u64,
        entity_camp: template.camp as i64,
        element_type: template.element,
        ..Default::default()
    }
}

/// A row's `_kBuff1` tuples: `(config id, chance per 10000, duration ms)`. A tuple with fewer
/// than three numbers or without an id is skipped (`CombatEffectsService.RollBuff`).
pub(crate) fn buff_tuples(row: &serde_json::Value) -> Vec<(i32, f64, i64)> {
    buff_tuples_for(row, "_kBuff1")
}

/// `_kBuff2` uses the same `[buffConfigId, chance per 10000, durationMs]` shape as `_kBuff1`.
pub(crate) fn hostile_tuples(row: &serde_json::Value) -> Vec<(i32, f64, i64)> {
    buff_tuples_for(row, "_kBuff2")
}

pub(crate) fn buff_tuples_for(row: &serde_json::Value, field: &str) -> Vec<(i32, f64, i64)> {
    let Some(serde_json::Value::Array(items)) = row.get(field) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let serde_json::Value::Array(tuple) = item else {
                return None;
            };
            if tuple.len() < 3 {
                return None;
            }
            let id = tuple.first().and_then(ro3_data::number)? as i32;
            if id <= 0 {
                return None;
            }
            let chance = tuple.get(1).and_then(ro3_data::number).unwrap_or(0.0);
            let duration = tuple.get(2).and_then(ro3_data::number).unwrap_or(0.0) as i64;
            Some((id, chance, duration))
        })
        .collect()
}

/// `SpecialStatusConfig` ordinal for a buff (`BuffService.StateFor`): the named control
/// groups first, then the client's control categories. Beneficial rows do not become controls
/// merely because they carry a category.
pub(crate) fn buff_state(row: &serde_json::Value) -> i32 {
    let group = ro3_data::int(row, "_iBuffID");
    let known = match group {
        9_016 => 18, // Stun
        9_022 => 19, // Sleep
        9_023 => 20, // Silence
        9_020 => 11, // Frozen
        9_021 => 12, // Petrify
        9_024 => 21, // Immobilize
        9_018 => 3,  // Knock-Up
        9_034 => 25,
        49_090 => 66,
        _ => 0,
    };
    if known != 0 || ro3_data::int(row, "_iType") == 1 {
        return known;
    }
    row.get("_kBuffCategory")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|value| match ro3_data::int_value(value) {
            Some(13) => Some(18),
            Some(12) => Some(19),
            Some(6) => Some(20),
            Some(9) => Some(11),
            Some(10) => Some(12),
            Some(8) => Some(21),
            Some(16) => Some(3),
            _ => None,
        })
        .unwrap_or(0)
}

/// `BuffConfig._iSceneClear`: the row is removed when its bearer leaves the scene.
pub(crate) fn row_clears_on_scene(row: &serde_json::Value) -> bool {
    ro3_data::int(row, "_iSceneClear") == 1
}

/// `BuffService.BreaksOnDamage`: the named Freeze/Petrify/Sleep/Lex Aeterna rows and
/// any row carrying those control states lose the effect on positive HP damage.
pub(crate) fn buff_breaks_on_damage(buff: &ActiveBuff) -> bool {
    matches!(buff.config_id / 100, 9_020 | 9_021 | 9_022 | 14_102)
        || matches!(buff.state, 11 | 12 | 19)
}

/// `Lua_GameDefine.enum_ForbiddenState` masks; the ordinal is the 1-based list position.
pub(crate) fn forbidden_mask(ordinal: i64) -> u64 {
    match ordinal {
        1 => 1,
        2 => 2,
        3 => 4,
        4 => 8,
        5 => 16,
        6 => 32,
        7 => 64,
        8 => 128,
        9 => 256,
        10 => 512,
        11 => 1_024,
        12 => 2_048,
        13 => 4_096,
        14 => 8_192,
        15 => 16_384,
        16 => 65_536,
        23 => 4_194_304,
        24 => 8_388_608,
        25 => 16_777_216,
        27 => 67_108_864,
        _ => 0,
    }
}

/// `BuffService.HoldsDisplacementImmunity`: Endure (19), control immunity
/// (20), all-negative immunity (22), Eddga's card group and King's Grace shares.
pub(crate) fn resists_displacement(
    data: &ro3_data::GameData,
    buffs: &[ActiveBuff],
    now: u64,
) -> bool {
    buffs
        .iter()
        .filter(|buff| buff.expire_ms > now)
        .any(|buff| {
            matches!(
                buff.config_id / 100,
                20_523 | 11_614 | 111_614 | 11_615 | 111_615
            ) || data
                .row("BuffConfig", i64::from(buff.config_id))
                .is_some_and(|row| {
                    ro3_data::numbers(row, "_kBuffCategory")
                        .iter()
                        .any(|category| matches!(*category, 19.0 | 20.0 | 22.0))
                })
        })
}

/// The status, forbidden-action and stagger masks of live unit buffs, plus the AI flags.
pub(crate) fn unit_control(
    data: &ro3_data::GameData,
    buffs: &[ActiveBuff],
    now: u64,
) -> UnitControl {
    let mut control = UnitControl::default();
    for buff in buffs.iter().filter(|buff| buff.expire_ms > now) {
        if (1..32).contains(&buff.state) {
            control.status |= 1u64 << (buff.state - 1);
        }
        if let Some(row) = data.row("SpecialStatusConfig", i64::from(buff.state)) {
            if let Some(actions) = row.get("_kForbidden").and_then(serde_json::Value::as_array) {
                for action in actions {
                    if let Some(ordinal) = ro3_data::int_value(action) {
                        control.forbidden |= forbidden_mask(ordinal);
                        control.forbid_move |= ordinal == 3;
                        control.forbid_attack |= ordinal == 5;
                    }
                }
            }
            let stagger_type = ro3_data::int(row, "_iStaggerType");
            if (1..64).contains(&stagger_type) {
                control.stagger |= 1u64 << stagger_type;
            }
        }
        control.blind |= data
            .row("BuffConfig", i64::from(buff.config_id))
            .is_some_and(|row| ro3_data::int(row, "_iBuffID") == 9_025);
    }
    control
}

/// Units only inherit control immunity (category 20); other immunity groups keep their
/// guardian/player scope (`BuffService.UnitResistsControl`). Chimera's charge is not immunity.
pub(crate) fn unit_resists_control(
    data: &ro3_data::GameData,
    buffs: &[ActiveBuff],
    incoming: &serde_json::Value,
    now: u64,
) -> bool {
    if ro3_data::int(incoming, "_iType") != 2
        || !ro3_data::numbers(incoming, "_kBuffCategory").contains(&37.0)
    {
        return false;
    }
    buffs
        .iter()
        .filter(|buff| buff.expire_ms > now)
        .any(|buff| {
            data.row("BuffConfig", i64::from(buff.config_id))
                .is_some_and(|row| {
                    ro3_data::int(row, "_iBuffID") != 9_101
                        && ro3_data::numbers(row, "_kBuffCategory").contains(&20.0)
                })
        })
}

/// `BuffRuleTables.TagFactor`: PublicParamConfig's state rate (10) scales chance,
/// state duration (1000) scales duration; both enhance and resistance multiply.
pub(crate) fn tag_factor(
    data: &ro3_data::GameData,
    attack: i64,
    defense: i64,
    formula: i64,
) -> f64 {
    let params = data.table("PublicParamConfig");
    let param = |key: &str, fallback: f64| {
        params
            .get(key)
            .and_then(ro3_data::number)
            .unwrap_or(fallback)
    };
    let state_rate = param("FormulaParamState1", 10.0);
    let state_duration = param("FormulaParamState2", 1_000.0);
    if formula == 1 {
        let rate = state_rate / 10_000.0;
        let min = (-0.9 * 10_000.0 / state_rate) as i64;
        (1.0 + (attack.max(min) as f64) * rate) / (1.0 + (defense.max(min) as f64) * rate)
    } else {
        let share = |value: i64| {
            let x = (value as f64).max(-0.9 * state_duration);
            x / (x + state_duration)
        };
        ((1.0 + share(attack)) * (1.0 - share(defense))).max(0.0)
    }
}

/// Player placements share monster control immunity, but only another source's control
/// consumes decay (`BuffService.AddCoreAsync` / `RejectIncomingAsync`). Self-applied rows
/// bypass both checks, as upstream does.
pub(crate) fn incoming_player_buff_duration(
    data: &ro3_data::GameData,
    (uid, source, scene): (i64, i64, i64),
    buff_row: &serde_json::Value,
    duration: i64,
    now: u64,
    buffs: &[ActiveBuff],
    tracks: &mut HashMap<(i64, i32), DecayTrack>,
) -> Option<i64> {
    if source == uid {
        return Some(duration);
    }
    if LoopState::skill_poison_buff(buff_row)
        && buffs
            .iter()
            .filter(|buff| buff.expire_ms > now)
            .any(|buff| buff.config_id / 100 == 15_011)
    {
        return None;
    }
    if unit_resists_control(data, buffs, buff_row, now) {
        return None;
    }
    control_decay_duration(data, scene, (uid, source), buff_row, duration, now, tracks)
}

/// `BuffService.ApplyDecay` / `BuffRuleTables.Land`: one incoming monster control's
/// duration under every matching `SpecialStatusDecay` row. The final application that
/// reaches the detection limit is refused and starts the immunity window.
pub(crate) fn control_decay_duration(
    data: &ro3_data::GameData,
    scene: i64,
    (uid, source): (i64, i64),
    buff_row: &serde_json::Value,
    mut duration: i64,
    now: u64,
    tracks: &mut HashMap<(i64, i32), DecayTrack>,
) -> Option<i64> {
    if source == uid {
        return Some(duration);
    }
    let decay_type = ["DungeonConfig", "WorldConfig"]
        .into_iter()
        .find_map(|table| data.row(table, scene))
        .map(|row| ro3_data::int(row, "_iDecayType"))
        .filter(|value| *value > 0)
        .unwrap_or(10_000) as i32;
    let categories = ro3_data::numbers(buff_row, "_kBuffCategory");
    let mut factor = 1.0_f64;
    for row in data.table("SpecialStatusDecay").values() {
        if ro3_data::int(row, "_iDecayType") as i32 != decay_type
            || !ro3_data::numbers(row, "_kBuffCategory")
                .iter()
                .any(|category| categories.contains(category))
        {
            continue;
        }
        let rule = ro3_data::int(row, "_iID") as i32;
        let track = tracks.entry((uid, rule)).or_default();
        if now < track.immune_until_ms {
            return None;
        }
        let window = ro3_data::int(row, "_iIntervalDetection").max(0) as u64;
        if track.immune_until_ms > 0 || now.saturating_sub(track.last_ms) > window {
            track.count = 0;
            track.immune_until_ms = 0;
        }
        track.count += 1;
        track.last_ms = now;
        let detections = ro3_data::int(row, "_iImmunodetection").max(0) as i32;
        if detections > 0 && track.count >= detections {
            track.immune_until_ms =
                now.saturating_add(ro3_data::int(row, "_iImmunityTime").max(0) as u64);
            return None;
        }
        factor = factor
            .min((ro3_data::int(row, "_iDecayRatio") as f64 / 10_000.0).powi(track.count - 1));
    }
    duration = (duration as f64 * factor).round().max(1.0) as i64;
    Some(duration)
}

/// One `_kBuff2` tuple after `BuffTagConfig` enhancement/resistance (`RollHostileBuff`).
/// Formula 1 scales chance, every other formula multiplies duration. A zero duration
/// falls back to `BuffConfig._iTime`; a resistance-scaled duration of zero does not land.
pub(crate) fn hostile_buff_roll(
    data: &ro3_data::GameData,
    id: i32,
    mut chance: f64,
    mut duration: i64,
    caster: &StatSheet,
    target: &StatSheet,
) -> Option<(i32, i64)> {
    let row = data.row("BuffConfig", i64::from(id))?;
    let mut lasting = 1.0;
    for category in ro3_data::numbers(row, "_kBuffCategory") {
        let Some(tag) = data
            .table("BuffTagConfig")
            .values()
            .find(|tag| ro3_data::numbers(tag, "_kBuffCategory").contains(&category))
        else {
            continue;
        };
        let attack = caster.value(ro3_data::int(tag, "_iAtkAttrID") as i32);
        let defense = target.value(ro3_data::int(tag, "_iDefAttrID") as i32);
        let formula = ro3_data::int(tag, "_iFormula");
        let factor = tag_factor(data, attack, defense, formula);
        if formula == 1 {
            chance *= factor;
        } else {
            lasting *= factor;
        }
    }
    if lasting != 1.0 {
        let base = if duration > 0 {
            duration
        } else {
            ro3_data::int(row, "_iTime")
        };
        if base > 0 {
            duration = (base as f64 * lasting).round() as i64;
            if duration <= 0 {
                return None;
            }
        }
    }
    if !(0.0..=10_000.0).contains(&chance)
        || !rand::thread_rng().gen_bool((chance / 10_000.0).clamp(0.0, 1.0))
    {
        return None;
    }
    Some((id, duration))
}

/// The raw attributes live buffs add (`BuffService.AddCoreAsync`): each `_kChangeAttri` pair
/// of the buff's `BuffConfig` row times its pile count, plus a cooked food's retained roll.
pub(crate) fn buff_attributes(data: &ro3_data::GameData, buffs: &[ActiveBuff]) -> Vec<(i64, f64)> {
    let mut attributes = Vec::new();
    for buff in buffs {
        let Some(row) = data.row("BuffConfig", i64::from(buff.config_id)) else {
            continue;
        };
        for (id, value) in ro3_data::pairs(row, "_kChangeAttri") {
            attributes.push((id, value * f64::from(buff.pile)));
        }
        if let Some((id, value)) = buff.cooked_food_attribute {
            attributes.push((id, value as f64));
        }
    }
    attributes
}

pub(crate) const FIRST_COOKED_FOOD_GROUP: i64 = 9_823;
pub(crate) const LAST_COOKED_FOOD_GROUP: i64 = 9_849;

pub(crate) fn cooked_food_int(value: &serde_json::Value) -> Option<i64> {
    value.as_i64()
}

/// Timed cooked-food groups describe a hidden stat row as
/// `_kLogicData [childGroup, childId, min, max]`. Validate the complete parent/child shape
/// before drawing once from the inclusive range (`BuffService.CookedFoodAttribute`).
pub(crate) fn cooked_food_attribute_with_rng(
    data: &ro3_data::GameData,
    parent: &serde_json::Value,
    rng: &mut impl Rng,
) -> Option<(i64, i64)> {
    let group = ro3_data::int(parent, "_iBuffID");
    if !(FIRST_COOKED_FOOD_GROUP..=LAST_COOKED_FOOD_GROUP).contains(&group) {
        return None;
    }
    let logic = parent.get("_kLogicData")?.as_array()?;
    if logic.len() != 4 {
        return None;
    }
    let child_group = cooked_food_int(&logic[0])?;
    let child_id = cooked_food_int(&logic[1])?;
    let min = cooked_food_int(&logic[2])?;
    let max = cooked_food_int(&logic[3])?;
    if child_group != group || child_id <= 0 || min <= 0 || max < min || max >= i64::from(i32::MAX)
    {
        return None;
    }
    let child = data.row("BuffConfig", child_id)?;
    if ro3_data::int(child, "_iBuffID") != child_group
        || ro3_data::int(child, "_iShowIcon") != 0
        || ro3_data::int(child, "_iTime") != ro3_data::int(parent, "_iTime")
        || ro3_data::int(child, "_iOffline") != ro3_data::int(parent, "_iOffline")
    {
        return None;
    }
    let changes = child.get("_kChangeAttri")?.as_array()?;
    if changes.len() != 1 {
        return None;
    }
    let change = changes[0].as_array()?;
    if change.len() != 2 || cooked_food_int(&change[1])? != 0 {
        return None;
    }
    let attribute = cooked_food_int(&change[0])?;
    if attribute <= 0 {
        return None;
    }
    Some((attribute, rng.gen_range(min..=max)))
}

pub(crate) fn cooked_food_attribute(
    data: &ro3_data::GameData,
    parent: &serde_json::Value,
) -> Option<(i64, i64)> {
    cooked_food_attribute_with_rng(data, parent, &mut rand::thread_rng())
}

/// The unspent shield the role's live buffs hold (`BuffService.LiveShield`).
pub(crate) fn live_shield(buffs: &[ActiveBuff], now: u64) -> i64 {
    buffs
        .iter()
        .filter(|buff| buff.expire_ms > now && buff.shield > 0)
        .fold(0i64, |total, buff| total.saturating_add(buff.shield))
}

/// Whether a `BuffConfig` row is a shield (`SkillShieldRules.IsShield`): `_kBuffCategory` 30,
/// or the High-Energy Impact group that carries no tag.
pub(crate) fn shield_buff(row: &serde_json::Value) -> bool {
    let tagged = row
        .get("_kBuffCategory")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|list| {
            list.iter()
                .any(|value| ro3_data::int_value(value) == Some(30))
        });
    tagged || ro3_data::int(row, "_iBuffID") == 16_346
}

/// Kyrie Eleison's shield absorbs Physical damage only (`SkillShieldRules.AbsorbsPhysicalOnly`).
pub(crate) fn shield_physical_only(data: &ro3_data::GameData, config_id: i32) -> bool {
    data.row("BuffConfig", i64::from(config_id))
        .is_some_and(|row| ro3_data::int(row, "_iBuffID") == 14_117)
}

/// `PetCombatRules.AttributeAmount`: a `T_AXadd0_etc` row's `[source, coefficient,
/// attribute, 3]` names the caster's (0/1) or the recipient's (2) attribute; the amount is
/// `floor(value × coefficient / 10000)`.
pub(crate) fn shield_attribute_amount(
    row: &serde_json::Value,
    caster: &StatSheet,
    recipient: &StatSheet,
) -> i64 {
    let names = row
        .get("_kDamageFormulaExtra")
        .and_then(serde_json::Value::as_array);
    if names.is_none_or(|names| names.len() != 1 || names[0].as_str() != Some("T_AXadd0_etc")) {
        return 0;
    }
    let Some(extra) = row
        .get("_kDamageParamExtra")
        .and_then(serde_json::Value::as_array)
    else {
        return 0;
    };
    let Some(tuple) = extra
        .first()
        .and_then(serde_json::Value::as_array)
        .filter(|tuple| tuple.len() == 4)
    else {
        return 0;
    };
    let source = tuple.first().and_then(ro3_data::number).unwrap_or(-1.0) as i32;
    let attribute = tuple.get(2).and_then(ro3_data::number).unwrap_or(0.0) as i32;
    if !(0..=2).contains(&source) || tuple.get(3).and_then(ro3_data::number) != Some(3.0) {
        return 0;
    }
    let sheet = if source == 2 { recipient } else { caster };
    let amount = sheet.value(attribute) as f64
        * tuple.get(1).and_then(ro3_data::number).unwrap_or(0.0)
        / 10_000.0;
    amount.floor().max(0.0) as i64
}

/// The shield one pile of a skill buff carries (`SkillShieldRules.Amount`): the row's
/// attribute share, else a magic-ATK ratio (`_iDmgType` 2 with `_kData1[0]` basis points),
/// scaled by the caster's shield efficiency (`_kChangeAttri` 1205 per 10000).
pub(crate) fn shield_amount(
    row: &serde_json::Value,
    caster: &StatSheet,
    recipient: &StatSheet,
) -> i64 {
    if !shield_buff(row) {
        return 0;
    }
    let share = shield_attribute_amount(row, caster, recipient);
    let base = if share > 0 {
        share
    } else if ro3_data::int(row, "_iDmgType") == 2 {
        let ratio = ro3_data::first_number(row, "_kData1").unwrap_or(0.0);
        if ratio > 0.0 {
            (caster.value(attr::MATK) as f64 * ratio / 10_000.0)
                .floor()
                .max(0.0) as i64
        } else {
            0
        }
    } else {
        0
    };
    let bonus = 1.0 + caster.value(attr::PER_SHIELD_BONUS) as f64 / 10_000.0;
    (base as f64 * bonus.max(0.0)).floor().max(0.0) as i64
}

/// `SkillShieldRules.Stacked`: each pile adds one shield to what is left, capped at one
/// shield per pile.
pub(crate) fn stacked_shield(held: i64, per_pile: i64, pile: i32) -> i64 {
    if per_pile <= 0 {
        return 0;
    }
    let pile = i128::from(pile.max(1));
    let cap = i128::from(per_pile) * pile;
    let total = i128::from(held.max(0)) + i128::from(per_pile);
    total.min(cap).clamp(0, i128::from(i64::MAX)) as i64
}

/// What one buff placement changed: a same-group buff it replaced (its GUID) and the buff it
/// placed or refreshed.
#[derive(Debug, Default)]
pub(crate) struct BuffChange {
    pub(crate) removed: Vec<i64>,
    pub(crate) added: Option<ActiveBuff>,
}

/// A direct `HaloConfig` row and the target buffs named by its carrier's `_kLogicData`.
/// King's Grace's hostile orbit stacks on every cadence instead of refreshing its Slow.
pub(crate) fn stacks_every_tick(rule: &HaloRule) -> bool {
    rule.id / 100 == 11_620
}

/// `BuffService.UnitPiles` for the King's Grace Slow rows (config id / 100 == 11621).
pub(crate) fn kings_grace_piles(buffs: &[ActiveBuff], now: u64) -> i32 {
    buffs
        .iter()
        .filter(|buff| buff.expire_ms > now && buff.config_id / 100 == 11_621)
        .map(|buff| buff.pile)
        .sum()
}

pub(crate) fn halo_rule_direct(data: &ro3_data::GameData, id: i32) -> Option<HaloRule> {
    let row = data.row("HaloConfig", i64::from(id))?;
    let carrier = data.row("BuffConfig", i64::from(id))?;
    let applied = halo_applied(data, carrier);
    if applied.is_empty() {
        return None;
    }
    let target_type = ro3_data::int(row, "_iTargetType");
    let hostile = matches!(target_type, 2 | 3)
        || target_type == 0
            && applied.iter().all(|&applied_id| {
                data.row("BuffConfig", i64::from(applied_id))
                    .is_some_and(|buff| ro3_data::int(buff, "_iType") == 2)
            });
    Some(HaloRule {
        id,
        radius: ro3_data::int(row, "_iRadius").max(0) as f32 / 100.0,
        tick_ms: ro3_data::int(row, "_iTickTime").max(50) as u64,
        target_max: ro3_data::int(row, "_iTargetMax").max(1) as usize,
        hostile,
        include_self: !hostile && ro3_data::numbers(row, "_iExtraTarget").contains(&1.0),
        applied,
    })
}

pub(crate) fn halo_applied(data: &ro3_data::GameData, carrier: &serde_json::Value) -> Vec<i32> {
    let carrier_id = ro3_data::int(carrier, "_iID") as i32;
    let mut applied = Vec::new();
    for value in ro3_data::numbers(carrier, "_kLogicData") {
        let id = value as i32;
        if id == 0
            || id == carrier_id
            || applied.contains(&id)
            || data.table("HaloConfig").contains_key(&id.to_string())
        {
            continue;
        }
        if data
            .row("BuffConfig", i64::from(id))
            .is_some_and(|row| ro3_data::int(row, "_iBuffID") > 0)
        {
            applied.push(id);
        }
    }
    applied
}

/// `BuffRuleTables.AddAurasOfOtherLevels`: later levels reuse their group's first
/// HaloConfig row, with their own `_kLogicData`; four inferred carrier groups borrow a
/// named aura's range and target count.
pub(crate) fn halo_rule(
    data: &ro3_data::GameData,
    carrier: &serde_json::Value,
) -> Option<HaloRule> {
    let id = ro3_data::int(carrier, "_iID") as i32;
    if let Some(rule) = halo_rule_direct(data, id) {
        return Some(rule);
    }
    let group = ro3_data::int(carrier, "_iBuffID");
    let mut rows: Vec<&serde_json::Value> = data.table("HaloConfig").values().collect();
    rows.sort_by_key(|row| ro3_data::int(row, "_iID"));
    let mut base = None;
    for row in rows {
        let base_id = ro3_data::int(row, "_iID") as i32;
        if data
            .row("BuffConfig", i64::from(base_id))
            .is_some_and(|buff| ro3_data::int(buff, "_iBuffID") == group)
        {
            base = halo_rule_direct(data, base_id);
            if base.is_some() {
                break;
            }
        }
    }
    if base.is_none() {
        for (special_group, like, allies) in [
            (11_506_i64, 1_150_501_i32, true),
            (11_546, 1_150_501, false),
            (11_547, 1_150_501, true),
            (111_614, 1_161_401, false),
        ] {
            if group == special_group {
                base = halo_rule_direct(data, like);
                if let Some(rule) = &mut base {
                    if allies {
                        rule.hostile = false;
                        rule.include_self = true;
                    }
                }
                break;
            }
        }
    }
    let mut rule = base?;
    rule.id = id;
    rule.applied = halo_applied(data, carrier);
    (!rule.applied.is_empty()).then_some(rule)
}

/// Nearest-first halo selection, with the carrier first when `_iExtraTarget` includes it.
pub(crate) fn select_halo_targets(
    carrier: i64,
    origin: [f32; 3],
    rule: &HaloRule,
    players: Vec<(u64, i64, [f32; 3])>,
    monsters: Vec<(i64, [f32; 3])>,
) -> Vec<HaloTarget> {
    let mut candidates: Vec<(f32, i64, HaloTarget)> = Vec::new();
    for (_session, id, pos) in players {
        if id == carrier {
            if rule.include_self {
                candidates.push((-1.0, id, HaloTarget::Player(id)));
            }
        } else if !rule.hostile {
            candidates.push((distance_xz(origin, pos), id, HaloTarget::Player(id)));
        }
    }
    if rule.hostile {
        for (id, pos) in monsters {
            candidates.push((distance_xz(origin, pos), id, HaloTarget::Monster(id)));
        }
    }
    candidates.retain(|(distance, _, _)| *distance <= rule.radius);
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    candidates.truncate(rule.target_max);
    candidates
        .into_iter()
        .map(|(_, _, target)| target)
        .collect()
}

/// `BuffRuleTables.PeriodicOf`: only the client's explicit periodic formulas qualify.
/// Damage debuffs read the interval from the description, or from the field-curse formula;
/// healing rows use `T_AXaddBadd3_etc [source, coefficient, attribute, flat]` every second.
pub(crate) fn periodic_rule(
    data: &ro3_data::GameData,
    row: &serde_json::Value,
) -> Option<PeriodicRule> {
    let formula = row
        .get("_kDamageFormulaExtra")
        .and_then(|value| value.as_array())
        .and_then(|values| values.first())
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let extra = row
        .get("_kDamageParamExtra")
        .and_then(|value| value.as_array())
        .and_then(|values| values.first())
        .and_then(|value| value.as_array())
        .map(|values| {
            values
                .iter()
                .map(|value| {
                    value
                        .as_f64()
                        .or_else(|| value.as_i64().map(|number| number as f64))
                        .unwrap_or(0.0)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if formula == "T_AXaddBadd3_etc" && extra.len() == 4 {
        return Some(PeriodicRule {
            kind: PeriodicKind::Heal,
            interval_ms: 1_000,
            magic: false,
            element: 1,
            ratio: 0,
            heal_attr: extra[2] as i32,
            heal_ratio: extra[1] as i64,
            heal_flat: extra[3] as i64,
        });
    }
    let dmg_type = ro3_data::int(row, "_iDmgType");
    let ratio = ro3_data::first_number(row, "_kData1").unwrap_or(0.0) as i64;
    if ro3_data::int(row, "_iType") != 2 || !matches!(dmg_type, 1 | 2) || ratio <= 0 {
        return None;
    }
    let mut interval = if formula == "T_Xplus1_Xplus2_Xisbuff" && !extra.is_empty() {
        (extra[0] * 1_000.0).round().max(0.0).min(i64::MAX as f64) as i64
    } else {
        0
    };
    if interval <= 0 {
        let description = row.get("_iDescription").and_then(|value| value.as_array());
        let text = description
            .and_then(|values| values.first())
            .and_then(ro3_data::int_value)
            .map(|id| data.text(id).to_ascii_lowercase())
            .unwrap_or_default();
        if !text.contains("hp") && !text.contains("damage") {
            return None;
        }
        if text.contains("every @{1} sec") {
            interval = description
                .and_then(|values| values.get(1))
                .and_then(|value| value.as_f64())
                .map_or(0, |seconds| (seconds * 1_000.0).round() as i64);
        } else if text.contains("periodically") || text.contains("over time") {
            interval = 1_000;
        }
    }
    if interval <= 0 {
        return None;
    }
    Some(PeriodicRule {
        kind: PeriodicKind::Damage,
        interval_ms: interval,
        magic: dmg_type == 2,
        element: ro3_data::int(row, "_iEleType").max(1) as i32,
        ratio,
        heal_attr: 0,
        heal_ratio: 0,
        heal_flat: 0,
    })
}

/// The first tick is one interval after placement, or at expiry for a shorter buff.
/// A tick due exactly at expiry still lands; late loops never burst catch-up ticks.
pub(crate) fn periodic_due(buff: &mut ActiveBuff, rule: PeriodicRule, now: u64) -> bool {
    let start = buff
        .expire_ms
        .saturating_sub(buff.duration_ms.max(0) as u64);
    let interval = rule.interval_ms.max(1) as u64;
    if buff.next_periodic_ms == 0 {
        buff.next_periodic_ms = start.saturating_add(interval.min(buff.duration_ms.max(0) as u64));
    }
    if now < buff.next_periodic_ms || now > buff.expire_ms {
        return false;
    }
    let next = buff.next_periodic_ms.saturating_add(interval);
    // A late loop does not burst through every missed interval.
    buff.next_periodic_ms = if next <= now {
        now.saturating_add(interval)
    } else {
        next
    };
    true
}

/// One `BuffConfig` placement: its row, requested duration, source and shield per pile.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct BuffPlacement {
    pub(crate) config_id: i32,
    pub(crate) duration_ms: i64,
    pub(crate) source_id: i64,
    pub(crate) shield_per_pile: i64,
    /// Snapshot used only when the row defines periodic damage.
    pub(crate) periodic_source: Option<PeriodicSource>,
}

/// Place or refresh a buff (`BuffService.AddCoreAsync`): an explicit duration, else
/// `BuffConfig._iTime`, else the 60 s fallback. A buff of the same `_iBuffID` group (and, for
/// `_iMultiSource`, the same source) refreshes its GUID; stack types 1/2/3/7 add a pile up to
/// `_iMaxStack`. A different config row under the same group replaces the old buff. A shield
/// buff stacks its unspent shield with the new pile's (`SkillShieldRules.Stacked`).
pub(crate) fn add_buff(
    buffs: &mut Vec<ActiveBuff>,
    data: &ro3_data::GameData,
    placement: BuffPlacement,
    serial: &mut i64,
    now: u64,
) -> BuffChange {
    add_buff_with_renew(buffs, data, placement, serial, now, false)
}

pub(crate) fn add_skill_buff(
    buffs: &mut Vec<ActiveBuff>,
    data: &ro3_data::GameData,
    placement: BuffPlacement,
    serial: &mut i64,
    now: u64,
) -> BuffChange {
    add_buff_with_renew(buffs, data, placement, serial, now, true)
}

pub(crate) fn add_buff_with_renew(
    buffs: &mut Vec<ActiveBuff>,
    data: &ro3_data::GameData,
    placement: BuffPlacement,
    serial: &mut i64,
    now: u64,
    renew: bool,
) -> BuffChange {
    let BuffPlacement {
        config_id,
        duration_ms,
        source_id,
        shield_per_pile,
        periodic_source,
    } = placement;
    let mut change = BuffChange::default();
    let Some(row) = data.row("BuffConfig", i64::from(config_id)) else {
        return change;
    };
    let group = ro3_data::int(row, "_iBuffID");
    if group <= 0 {
        return change;
    }
    let mut duration = duration_ms;
    if duration <= 0 {
        duration = ro3_data::int(row, "_iTime");
    }
    if duration <= 0 {
        duration = 60_000;
    }
    let multi_source = ro3_data::int(row, "_iMultiSource") != 0;
    let existing = buffs.iter().position(|buff| {
        (!multi_source || buff.source_id == source_id)
            && data
                .row("BuffConfig", i64::from(buff.config_id))
                .is_some_and(|old| ro3_data::int(old, "_iBuffID") == group)
    });
    let stack_type = ro3_data::int(row, "_iStackType");
    let max_stack = ro3_data::int(row, "_iMaxStack").max(1) as i32;
    let pile = match existing {
        Some(index) if buffs[index].expire_ms > now && matches!(stack_type, 1 | 2 | 3 | 7) => {
            (buffs[index].pile + 1).min(max_stack)
        }
        _ => 1,
    };
    let held = match existing {
        Some(index) if buffs[index].expire_ms > now => buffs[index].shield,
        _ => 0,
    };
    let held_food_attribute = match existing {
        Some(index) if buffs[index].expire_ms > now && buffs[index].config_id == config_id => {
            buffs[index].cooked_food_attribute
        }
        _ => None,
    };
    let shield = if shield_per_pile > 0 {
        stacked_shield(held, shield_per_pile, pile)
    } else {
        0
    };
    let mut guid = 0;
    if let Some(index) = existing {
        let old = buffs.remove(index);
        let covers = renew
            && old.config_id == config_id
            && stack_type == 4
            && pile == 1
            && periodic_rule(data, row).is_none()
            && halo_rule(data, row).is_none();
        if old.config_id == config_id && !covers {
            guid = old.guid;
        } else {
            change.removed.push(old.guid);
        }
    }
    if guid == 0 {
        *serial += 1;
        guid = *serial;
    }
    let buff = ActiveBuff {
        guid,
        config_id,
        expire_ms: now.saturating_add(duration as u64),
        duration_ms: duration,
        pile,
        source_id,
        shield,
        state: buff_state(row),
        periodic_source: if matches!(
            periodic_rule(data, row).map(|rule| rule.kind),
            Some(PeriodicKind::Damage)
        ) {
            periodic_source
        } else {
            None
        },
        cooked_food_attribute: held_food_attribute.or_else(|| cooked_food_attribute(data, row)),
        next_periodic_ms: 0,
    };
    change.added = Some(buff.clone());
    buffs.push(buff);
    change
}

/// `BuffInfo` on the wire (`BuffService.Wire`): the end time in ms, the full duration, the
/// pile count and the source role.
pub(crate) fn wire_buff(buff: &ActiveBuff) -> BuffInfo {
    BuffInfo {
        buff_guid: buff.guid,
        config_id: buff.config_id,
        expire_time: buff.expire_ms as i64,
        duration: buff.duration_ms as i32,
        pile_count: buff.pile,
        is_total_time: true,
        source_id: buff.source_id,
    }
}

/// The `_iEquipPart` of an item entry (0 without a row).
pub(crate) fn item_part(data: &ro3_data::GameData, entry: i32) -> i32 {
    data.row("ItemConfig", i64::from(entry))
        .map(|row| ro3_data::int(row, "_iEquipPart") as i32)
        .unwrap_or(0)
}

/// Validates a saved set exactly as 31400 would, except that a two-handed weapon repeated
/// in grid 2 is the grid-1 placement rather than a second item (`PlanPlacements`).
pub(crate) fn equipment_plan_placements(
    data: &ro3_data::GameData,
    plan: &ro3_db::EquipPlan,
    items: &[ItemRow],
    role: &RoleInWorld,
) -> Result<std::collections::BTreeMap<i64, i32>, i32> {
    let mut incoming = std::collections::BTreeMap::new();
    for (&grid, &guid) in &plan.items_equip_grid {
        let item = items
            .iter()
            .find(|item| item.guid == guid)
            .ok_or(ERROR_ITEM_MISSING)?;
        let row = data
            .row("ItemConfig", i64::from(item.entry))
            .ok_or(ERROR_NOT_EQUIPMENT)?;
        if ro3_data::int(row, "_iType") != 5 {
            return Err(ERROR_NOT_EQUIPMENT);
        }
        if item.grid < 0 || item.pack != 2 || item.stack != 1 {
            return Err(ERROR_EQUIP_NOT_IN_BAG);
        }
        let error = equip_wear_error(role, row);
        if error != 0 {
            return Err(error);
        }
        if grid == 2
            && plan.items_equip_grid.get(&1) == Some(&guid)
            && ro3_data::int(row, "_iEquipPart") == 1
        {
            continue;
        }
        let grids = equip_grids(
            ro3_data::int(row, "_iEquipPart") as i32,
            dual_wields(data, role.row.career),
        );
        if !grids.contains(&grid) || incoming.insert(guid, grid).is_some() {
            return Err(ERROR_EQUIP_SLOT);
        }
    }
    let two_handed = incoming.values().any(|&grid| {
        grid == 1
            && items
                .iter()
                .find(|item| incoming.get(&item.guid) == Some(&1))
                .is_some_and(|item| item_part(data, item.entry) == 1)
    });
    if two_handed && incoming.values().any(|&grid| grid == 2) {
        return Err(ERROR_EQUIP_SLOT);
    }
    Ok(incoming)
}

/// Whether a role may wear the piece (`WearError`): `_iLevelNeed`, `_kJobNeed` without 0 or
/// the career, `_iSexNeed` other than 0 and the role's sex.
pub(crate) fn equip_wear_error(role: &RoleInWorld, row: &serde_json::Value) -> i32 {
    if i64::from(role.row.level) < ro3_data::int(row, "_iLevelNeed") {
        return ERROR_EQUIP_LEVEL;
    }
    let jobs = ro3_data::numbers(row, "_kJobNeed");
    if !jobs.is_empty()
        && !jobs
            .iter()
            .any(|job| *job as i32 == 0 || *job as i32 == role.row.career)
    {
        return ERROR_EQUIP_JOB;
    }
    let sex = ro3_data::int(row, "_iSexNeed") as i32;
    if sex != 0 && sex != role.row.sex {
        return ERROR_EQUIP_SEX;
    }
    0
}

/// The next free sort index in a bag pack (worn items do not count).
pub(crate) fn next_bag_sort(items: &[ItemRow], pack: i32) -> i64 {
    items
        .iter()
        .filter(|item| item.grid == 0 && item.pack == pack)
        .map(|item| item.sort)
        .max()
        .unwrap_or(0)
        + 1
}

/// `ItemBaseInfo` of a row, as 5009/5007/31400 carry it. Equipment also publishes its
/// derived instance score in itemInfos[2] (`EquipmentRating.Calculate`).
pub(crate) fn item_base_info(data: &ro3_data::GameData, item: &ItemRow) -> ItemBaseInfo {
    let mut infos: std::collections::HashMap<i32, ItemAttrValue> = item
        .attrs
        .iter()
        .map(|(&id, &value)| {
            (
                id,
                ItemAttrValue {
                    val: Some(ItemAttrVal::LongVal(value)),
                },
            )
        })
        .collect();
    if let Some(row) = data.row("ItemConfig", i64::from(item.entry)) {
        if ro3_data::int(row, "_iType") == 4 && ro3_data::int(row, "_iSubType") == 400 {
            for id in [501, 502, 530] {
                infos.entry(id).or_insert(ItemAttrValue {
                    val: Some(ItemAttrVal::LongVal(0)),
                });
            }
        }
        if ro3_data::int(row, "_iType") == 5 {
            infos.insert(
                2,
                ItemAttrValue {
                    val: Some(ItemAttrVal::LongVal(equipment_rating(data, item))),
                },
            );
        }
    }
    ItemBaseInfo {
        item_guid: item.guid,
        item_entry: item.entry,
        stack: item.stack,
        expire_tm: item.expire_tm,
        is_locked: item.is_locked,
        item_infos: infos,
        item_bind_info: (item.bind_type != 0 || item.bind_expire != 0).then_some({
            ro3_proto::romsg::ItemBindInfo {
                item_bind_type: item.bind_type,
                expire_time_stamp: item.bind_expire,
            }
        }),
        enchantment: item
            .enchantments
            .iter()
            .map(|(&id, installed)| {
                (
                    id,
                    EnchantAttr {
                        attr: installed.attr.clone(),
                        get_time: installed.get_time,
                    },
                )
            })
            .collect(),
        ..Default::default()
    }
}

/// A JSON number as an exact signed coefficient and decimal scale. Ratings must keep fractional
/// `_iPower` values (AttributeConfig exports doubles), including halves rounded away from zero.
pub(crate) fn rating_decimal(row: &serde_json::Value) -> Option<(i128, u32)> {
    let number = row.get("_iPower")?.as_number()?.to_string();
    let (mantissa, exponent) = match number.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, Some(exponent.parse::<i32>().ok()?)),
        None => (number.as_str(), None),
    };
    let exponent = exponent.unwrap_or(0);
    let negative = mantissa.starts_with('-');
    let mantissa = mantissa.strip_prefix(['-', '+']).unwrap_or(mantissa);
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{fraction}");
    let coefficient = digits.parse::<i128>().ok()? * if negative { -1 } else { 1 };
    let scale = i32::try_from(fraction.len()).ok()? - exponent;
    if scale >= 0 {
        Some((coefficient, scale as u32))
    } else {
        coefficient
            .checked_mul(10_i128.checked_pow(scale.unsigned_abs())?)
            .map(|coefficient| (coefficient, 0))
    }
}

/// Weighted intrinsic score: base and entry pairs use AttributeConfig._iPower, specials use
/// SpecialEffectConfig._iPower. Unappraised or non-equipment items score zero. The weighted
/// sum, nonnegative clamp and nearest-integer rounding follow upstream's inferred formula.
pub(crate) fn equipment_rating(data: &ro3_data::GameData, item: &ItemRow) -> i64 {
    if item.attrs.get(&3) != Some(&1)
        || data
            .row("ItemConfig", i64::from(item.entry))
            .is_none_or(|row| ro3_data::int(row, "_iType") != 5)
    {
        return 0;
    }
    let score = (|| -> Option<i64> {
        let mut terms = Vec::new();
        for (keys, values) in [(30, 60), (100, 140)] {
            for slot in 0..20 {
                let (Some(id), Some(value)) = (
                    item.attrs.get(&(keys + slot)),
                    item.attrs.get(&(values + slot)),
                ) else {
                    break;
                };
                if let Some((weight, scale)) =
                    data.row("AttributeConfig", *id).and_then(rating_decimal)
                {
                    terms.push(((*value as i128).checked_mul(weight)?, scale));
                }
            }
        }
        for slot in 0..10 {
            let Some(id) = item.attrs.get(&(80 + slot)) else {
                break;
            };
            if let Some(term) = data
                .row("SpecialEffectConfig", *id)
                .and_then(rating_decimal)
            {
                terms.push(term);
            }
        }
        let scale = terms.iter().map(|(_, scale)| *scale).max().unwrap_or(0);
        let mut score = 0_i128;
        for (coefficient, term_scale) in terms {
            let coefficient = coefficient.checked_mul(10_i128.checked_pow(scale - term_scale)?)?;
            score = score.checked_add(coefficient)?;
        }
        // Upstream clamps before rounding and rounds halves away from zero. Since the clamped
        // value is nonnegative, a remainder of at least half always rounds up.
        if score <= 0 {
            return Some(0);
        }
        let divisor = 10_i128.checked_pow(scale)?;
        let quotient = score / divisor;
        if quotient >= i64::MAX as i128 {
            return Some(i64::MAX);
        }
        let rounded = quotient + i128::from(scale > 0 && score % divisor >= divisor / 2);
        Some(i64::try_from(rounded).unwrap_or(i64::MAX))
    })();
    // Arithmetic beyond the wide accumulator is treated like the upstream int64 saturation,
    // not silently discarded as a missing configuration row.
    score.unwrap_or(i64::MAX)
}

/// The HP/SP a cast charges. Item, buff and energy costs are not ported, so a row that
/// names one refuses the cast (`SkillCastingService.ResolveCosts`'s `Invalid`).
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct SkillCost {
    pub(crate) hp: i64,
    pub(crate) sp: i64,
}

/// Attributes 2000 (HP) and 2001 (SP) as `SkillConfig._kCost` names its resources.
pub(crate) const COST_HP: i64 = attr::HP as i64;
pub(crate) const COST_SP: i64 = attr::SP as i64;

/// Reads a `SkillConfig._kCost` list (`SkillCastingService.ResolveCosts`): kind 1 charges a
/// flat amount plus a percentage of HP/SP, kind 7 a percentage of another attribute; the
/// retained opaque kind 4 markers are skipped. Anything else is unsupported (`None`).
pub(crate) fn skill_cost(row: &serde_json::Value, properties: &[AoIProperty]) -> Option<SkillCost> {
    let mut cost = SkillCost::default();
    let Some(items) = row.get("_kCost").and_then(serde_json::Value::as_array) else {
        return Some(cost);
    };
    for item in items {
        let tuple = item.as_array()?;
        let numbers: Vec<i64> = tuple
            .iter()
            .map(|value| value.as_i64())
            .collect::<Option<Vec<i64>>>()?;
        // `LC_Skill_Function.CheckSkillCost` skips the two-element type-4 markers.
        if numbers.len() == 2 && numbers[0] == 4 {
            continue;
        }
        if numbers.len() < 3 {
            return None;
        }
        let key = numbers[1];
        if !matches!(key, COST_HP | COST_SP) {
            return None;
        }
        let amount = if numbers.len() > 3 {
            numbers[3]
        } else {
            numbers[2]
        };
        let total = match numbers[0] {
            // [1, resource, percent of max, flat]
            1 if numbers.len() >= 4 => {
                // The percentage reads the maxima (101/102), not the current pools.
                let max = property_value(
                    properties,
                    if key == COST_HP {
                        attr::MAX_HP
                    } else {
                        attr::MAX_SP
                    },
                );
                amount + max * numbers[2] / 10_000
            }
            // [7, resource, basis attribute, per 10000]
            7 if numbers.len() >= 4 => {
                property_value(properties, numbers[2] as i32) * numbers[3] / 10_000
            }
            _ => return None,
        };
        if key == COST_HP {
            cost.hp += total.max(0);
        } else {
            cost.sp += total.max(0);
        }
    }
    Some(cost)
}

/// `CombatService.ModifiedSpCost`: `sp_dedution` (1231) flat then `per_sp_dedution`
/// (1232) per 10000, rounded up, never below zero.
pub(crate) fn modified_sp_cost(properties: &[AoIProperty], amount: i64) -> i64 {
    if amount <= 0 {
        return 0;
    }
    let flat = property_value(properties, attr::SP_DEDUCTION);
    let per = property_value(properties, attr::PER_SP_DEDUCTION);
    let factor = (1.0 + per as f64 / 10_000.0).max(0.0);
    ((amount + flat).max(0) as f64 * factor).ceil() as i64
}

/// A cast's chant (`CombatService.ChantMilliseconds`): variable and fixed time from the row
/// and the sheet, the variable part reduced by cast speed through
/// `PublicParamConfig.VariableChantPerParamA/B/C`, with cast speed capped by
/// `FinalAtkSpdThdAndCastSpdThd[1]`.
pub(crate) fn chant_ms(
    data: &ro3_data::GameData,
    row: &serde_json::Value,
    sheet: &StatSheet,
) -> i32 {
    let param = |key: &str| -> f64 {
        data.table("PublicParamConfig")
            .get(key)
            .and_then(ro3_data::int_value)
            .unwrap_or(0) as f64
    };
    let a = param("VariableChantPerParamA");
    let b = param("VariableChantPerParamB");
    let c = param("VariableChantPerParamC");
    let mut speed = sheet.value(attr::CAST_SPEED).max(0) as f64;
    if let Some(limit) = data
        .table("PublicParamConfig")
        .get("FinalAtkSpdThdAndCastSpdThd")
        .and_then(serde_json::Value::as_array)
        .and_then(|limits| limits.get(1))
        .and_then(ro3_data::number)
    {
        speed = speed.min(limit);
    }
    let denominator = b + c * speed;
    let reduction = if denominator > 0.0 {
        a * speed / denominator
    } else {
        0.0
    };
    let variable = (ro3_data::int(row, "_iChantVar") + sheet.value(attr::VAR_CHANT)).max(0) as f64
        * (1.0
            + (sheet.value(attr::PER_VAR_CHANT) + sheet.value(attr::BUFF_PER_VAR_CHANT)) as f64
                / 10_000.0
            - reduction)
            .max(0.0);
    let fixed = (ro3_data::int(row, "_iChantFix") + sheet.value(attr::FIX_CHANT)).max(0) as f64
        * (1.0 + sheet.value(attr::PER_FIX_CHANT) as f64 / 10_000.0).max(0.0);
    (variable + fixed).floor().clamp(0.0, f64::from(i32::MAX)) as i32
}

/// `AlliesAround` for a friendly area: living candidates have already passed the row's
/// relation and script filters. The caster is always inside its own area; allies must be
/// within the radius. Nearest first (id breaks ties), capped by the row's target count.
pub(crate) fn select_friendly_recipients(
    caster: i64,
    origin: [f32; 3],
    radius: f32,
    max_targets: usize,
    mut candidates: Vec<(u64, i64, [f32; 3])>,
) -> Vec<(u64, i64, [f32; 3])> {
    candidates.retain(|(_, id, pos)| {
        *id == caster || radius > 0.0 && distance_xz(origin, *pos) <= radius
    });
    candidates.sort_by(|a, b| {
        distance_xz(origin, a.2)
            .total_cmp(&distance_xz(origin, b.2))
            .then_with(|| a.1.cmp(&b.1))
    });
    candidates.truncate(max_targets.max(1));
    candidates
}

pub(crate) fn healing_bonus(properties: &[AoIProperty], id: i32) -> i64 {
    property_value(properties, id)
}

pub(crate) fn modified_healing_amount(amount: i64, done_bp: i64, received_bp: i64) -> i64 {
    (amount as f64
        * (1.0 + done_bp as f64 / 10_000.0).max(0.0)
        * (1.0 + received_bp as f64 / 10_000.0).max(0.0))
    .floor()
    .max(0.0) as i64
}

/// A heal's amount: MATK × the row's percentage × its formula, plus the flat part, clamped
/// to the target's missing HP (`CombatEffectsService.ApplyFriendlyRecipientsAsync`).
pub(crate) fn heal_amount(matk: i64, ratio: f64, flat: f64, factor: f64, missing_hp: i64) -> i64 {
    let amount = (matk as f64 * ratio * factor / 10_000.0 + flat)
        .round()
        .max(0.0) as i64;
    amount.min(missing_hp.max(0))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn self_entity(
    role: &RoleRow,
    properties: &[AoIProperty],
    pos: [f32; 3],
    face: f32,
    buffs: &[ActiveBuff],
    control: UnitControl,
    dead: bool,
    team_id: i64,
) -> EntityBase {
    let mut appearances = HashMap::new();
    if role.hair != 0 {
        appearances.insert(HAIR_SLOT, role.hair);
    }
    // `BuffService.PopulateEntity`: the snapshot carries the live buffs only when there are some.
    let now = now_ms();
    let live: Vec<&ActiveBuff> = buffs.iter().filter(|buff| buff.expire_ms > now).collect();
    let buff_data = (!live.is_empty()).then(|| AoIBuffInfo {
        add_buffs: live.into_iter().map(wire_buff).collect(),
        remove_buffs: Vec::new(),
    });
    let mut entity = EntityBase {
        uuid: role.id as u64,
        team_id,
        entity_template_id: role.career as u64,
        face,
        state: if dead {
            EntityState::Dead as i32
        } else {
            EntityState::Alive as i32
        },
        name: role.name.clone(),
        entity_type: 3, // UT_Player
        entity_camp: team_id,
        gender: role.sex,
        property: properties.to_vec(),
        cur_use_appearances: appearances,
        buff_data,
        player_life_status: if dead {
            EPlayerLifeStatus::Dead as i32
        } else {
            EPlayerLifeStatus::Alive as i32
        },
        watch_state: WatchState::None as i32,
        notify_type: entity_base::NotifyType::All as i32,
        movement_info: Some(MovementInfo {
            pos: Some(Vec3 {
                x: pos[0],
                y: pos[1],
                z: pos[2],
            }),
            server_time: now_ms() as i64,
            face,
            ..Default::default()
        }),
        ..Default::default()
    };
    if control.status != 0 {
        entity.obj_state = Some(AoiObjStateInfo {
            data: Some(CommonBigMask {
                values: vec![control.status],
            }),
        });
    }
    if control.forbidden != 0 {
        entity.obj_forbid = Some(AoiObjForbidInfo {
            data: Some(CommonBigMask {
                values: vec![control.forbidden],
            }),
        });
    }
    if control.stagger != 0 {
        entity.obj_stagger = Some(AoiObjStaggerInfo {
            stagger_mask: control.stagger,
        });
    }
    entity
}

/// A player entity's property list (`CharacterStatsService.EntityPropertiesOf`): the fixed
/// self ids plus every member attribute the sheet carries, with HP/SP at their current
/// (full) values and the base level. Without an `AttributeConfig` export the fallback list
/// of `RoleSessionService.SelfEntity` keeps the client's HP/SP bars usable.
#[allow(clippy::too_many_arguments)]
pub(crate) fn player_properties(
    data: &ro3_data::GameData,
    role: &RoleRow,
    items: &[ItemRow],
    buffs: &[ActiveBuff],
    levels: &ro3_db::EquipLevels,
    talent_attributes: &[(i64, f64)],
    life_food_attributes: &[(i64, f64)],
    resonance_attributes: &[(i64, f64)],
    guild_tech_attributes: &[(i64, f64)],
) -> Vec<AoIProperty> {
    if !data.has_table("AttributeConfig") {
        let speed = data
            .job_attributes(role.career)
            .get(&i64::from(attr::SPEED))
            .copied()
            .unwrap_or(DEFAULT_SPEED as i64);
        return [
            (attr::MAX_HP, 100),
            (attr::HP, 100),
            (attr::MAX_SP, 50),
            (attr::SP, 50),
            (attr::SPEED, speed),
            (attr::BASE_ASPD, 100),
            (attr::SHIELD, live_shield(buffs, now_ms())),
        ]
        .into_iter()
        .map(|(idx, value)| AoIProperty {
            idx: i64::from(idx),
            data: value,
            base_data: value,
        })
        .collect();
    }
    let mut extras = equipment_and_card_attributes(data, role.career, items);
    extras.extend(talent_attributes.iter().copied());
    extras.extend(life_food_attributes.iter().copied());
    extras.extend(resonance_attributes.iter().copied());
    extras.extend(guild_tech_attributes.iter().copied());
    extras.extend(buff_attributes(data, buffs));
    let progression = equipment_progression_attributes(data, items, levels);
    let mut sheet = player_sheet_with_split(
        data,
        role.career,
        role.level,
        role.stats,
        &extras,
        &progression,
    );
    // Current HP/SP are unset (full) until combat exists; ApplyHpSp clamps them there.
    let max_hp = sheet.value(attr::MAX_HP);
    let max_sp = sheet.value(attr::MAX_SP);
    sheet.data.insert(attr::HP, max_hp);
    sheet.data.insert(attr::SP, max_sp);
    sheet.data.insert(attr::LEVEL, i64::from(role.level));
    sheet
        .data
        .insert(attr::SHIELD, live_shield(buffs, now_ms()));
    let mut ids: std::collections::BTreeSet<i32> = SELF_PROPERTIES.into_iter().collect();
    ids.extend(sheet.data.keys().copied());
    ids.into_iter()
        .map(|idx| AoIProperty {
            idx: i64::from(idx),
            data: sheet.value(idx),
            base_data: sheet.base_value(idx),
        })
        .collect()
}

/// A property's current value from an entity property list, or 0 when it is not carried.
pub(crate) fn property_value(properties: &[AoIProperty], id: i32) -> i64 {
    properties
        .iter()
        .find(|property| property.idx == i64::from(id))
        .map_or(0, |property| property.data)
}

/// Replaces one property's current value in place, keeping its base value.
pub(crate) fn set_property(properties: &mut [AoIProperty], id: i32, value: i64) {
    if let Some(property) = properties
        .iter_mut()
        .find(|property| property.idx == i64::from(id))
    {
        property.data = value;
    }
}

/// Sets one property, adding it when the list does not carry it yet (the shield 2003).
pub(crate) fn set_or_add_property(properties: &mut Vec<AoIProperty>, id: i32, value: i64) {
    if let Some(property) = properties
        .iter_mut()
        .find(|property| property.idx == i64::from(id))
    {
        property.data = value;
    } else {
        properties.push(AoIProperty {
            idx: i64::from(id),
            data: value,
            base_data: value,
        });
    }
}

/// The defender's stats from the player's property list (`CombatService.Fighter`).
pub(crate) fn defender_stats(properties: &[AoIProperty]) -> DefenderStats {
    let value = |id: i32| property_value(properties, id);
    DefenderStats {
        def: value(attr::DEF),
        mdef: value(attr::MDEF),
        flee: value(attr::FLEE),
        res_cri: value(attr::RES_CRI),
        attributes: properties
            .iter()
            .map(|property| (property.idx as i32, property.data))
            .collect(),
        race: 0,
        element: 0,
        size: 0,
        kind: UnitKind::Player,
    }
}

/// A player's periodic-damage snapshot, taken at buff placement rather than each tick.
pub(crate) fn player_periodic_source(role: &RoleInWorld) -> PeriodicSource {
    let stats = attacker_stats(&role.properties, role.row.level);
    PeriodicSource {
        uid: role.row.id,
        atk: stats.atk,
        matk: stats.matk,
        level: role.row.level,
        element: 0,
    }
}

pub(crate) fn periodic_heal_amount(base: i64, ratio: i64, flat: i64) -> i64 {
    let scaled = i128::from(base) * i128::from(ratio) / 10_000;
    (i128::from(flat).saturating_add(scaled)).clamp(0, i128::from(i64::MAX)) as i64
}

/// Fixed-share periodic damage: no hit, float or critical roll, but the normal DEF and
/// element factors apply. Piles multiply the rounded result (`PeriodicAmount`).
pub(crate) fn periodic_damage_amount(
    source: PeriodicSource,
    defender: DefenderStats,
    rule: PeriodicRule,
    pile: i32,
    data: &ro3_data::GameData,
    defender_element: i32,
) -> i64 {
    let attack = if rule.magic { source.matk } else { source.atk } as f64;
    let defense = if rule.magic {
        defender.mdef
    } else {
        defender.def
    }
    .max(0) as f64;
    let k = 20.0 * f64::from(source.level.max(1));
    let correction =
        (1.0 + element_factor(data, rule.element, defender_element) / 10_000.0).clamp(0.1, 10.0);
    let damage = attack * rule.ratio as f64 / 10_000.0 * k / (k + defense) * correction;
    (damage.round().max(1.0) as i64).saturating_mul(i64::from(pile.max(1)))
}

/// The attacker's side of a player's hit from the self property list (`_iCD`/`_iActionTime`
/// pacing and the damage formula read these).
pub(crate) fn attacker_stats(properties: &[AoIProperty], level: i32) -> AttackerStats {
    let value = |id: i32| property_value(properties, id);
    AttackerStats {
        atk: value(attr::ATK),
        matk: value(attr::MATK),
        hit: value(attr::HIT),
        cri: value(attr::CRI),
        level,
        attributes: properties
            .iter()
            .map(|property| (property.idx as i32, property.data))
            .collect(),
        race: 0,
        element: 0,
        size: 0,
        kind: UnitKind::Player,
    }
}

/// `SkillCastingService.SkillMs`: the row's action time scaled by the caster's ASPD
/// (attribute 115, clamped 0.1–5) through `_iActionTimeInfluence`.
pub(crate) fn player_skill_ms(row: &serde_json::Value, properties: &[AoIProperty]) -> u32 {
    let aspd = (property_value(properties, attr::BASE_ASPD) as f64 / 100.0).clamp(0.1, 5.0);
    let influence = ro3_data::int(row, "_iActionTimeInfluence") as f64 / 100.0;
    let action = ro3_data::int(row, "_iActionTime").max(1) as f64;
    (action / (1.0 + (aspd - 1.0) * influence).max(0.1))
        .round()
        .max(1.0) as u32
}

/// `SkillCastingService.ImpactOffset` with a normal attack's zero chant: the show's
/// `m_kAtkPoints[0]` mapped onto the action time through `m_kState.Time` (chant start and
/// action end), defaulting to a fraction of the whole action.
pub(crate) fn impact_offset(template: Option<&serde_json::Value>, action_ms: u32) -> u32 {
    let point = template
        .and_then(|template| ro3_data::first_number(template, "m_kAtkPoints"))
        .unwrap_or(0.2);
    let times = template
        .and_then(|template| template.get("m_kState"))
        .map(|state| ro3_data::numbers(state, "Time"))
        .unwrap_or_default();
    let (chant, end) = if times.len() >= 3 {
        (times[1], times[2])
    } else {
        (0.0, 1.0)
    };
    // The chant branch settles at 0: a normal attack has no chant time.
    let ms = if point < chant {
        0.0
    } else {
        ((point - chant) / (end - chant).max(0.001)).clamp(0.0, 1.0) * f64::from(action_ms)
    };
    ms.round().max(0.0) as u32
}

/// One entry of a 31008 `AllProperty` (`Property` with the same value in `data` and `vd64`).
pub(crate) fn property_change(id: i32, value: i64) -> Property {
    Property {
        property_id: id,
        data: value,
        val: Some(ro3_proto::romsg::property::Val::Vd64(value as f64)),
        ..Default::default()
    }
}

/// Full-state settings increment (`syncAllMark`): each field N of `DBSettingInfo`
/// travels as field N*10 `{ all = value }`.
pub(crate) fn settings_sync(settings: &DbSettingInfo) -> DbSettingInfoIncrement {
    use ro3_proto::romsg::db_setting_info_increment as inc;
    let mut out = DbSettingInfoIncrement {
        version: 1,
        sync_all_mark: true,
        ..Default::default()
    };
    if let Some(guild) = &settings.guild_setting_info {
        out.guild_setting_info = Some(inc::GuildSettingInfoFieldIncrement {
            value: Some(inc::guild_setting_info_field_increment::Value::All(*guild)),
        });
    }
    if let Some(detail) = &settings.show_detail_info {
        out.show_detail_info = Some(inc::ShowDetailInfoFieldIncrement {
            value: Some(inc::show_detail_info_field_increment::Value::All(*detail)),
        });
    }
    if let Some(afk) = &settings.wild_afk_info {
        out.wild_afk_info = Some(inc::WildAfkInfoFieldIncrement {
            value: Some(inc::wild_afk_info_field_increment::Value::All(*afk)),
        });
    }
    for (key, value) in &settings.client_setting {
        out.client_setting.insert(
            *key,
            inc::ClientSettingFieldIncrement {
                value: Some(inc::client_setting_field_increment::Value::All(
                    value.clone(),
                )),
            },
        );
    }
    for (key, value) in &settings.common_setting {
        out.common_setting.insert(
            *key,
            inc::CommonSettingFieldIncrement {
                value: Some(inc::common_setting_field_increment::Value::All(*value)),
            },
        );
    }
    out
}

pub(crate) fn rpc_message(method: &str, args: &[u8]) -> Vec<u8> {
    EntityMessage {
        method_name: Some(method.as_bytes().to_vec()),
        parameters: args.to_vec(),
        ..Default::default()
    }
    .encode_to_vec()
}

/// The length-delimited value of field 2 (`dbSettingInfo`) of a `SaveSettingReq`.
pub(crate) fn save_setting_payload(mut body: &[u8]) -> Option<&[u8]> {
    while !body.is_empty() {
        let key = read_varint(&mut body)?;
        let field = key >> 3;
        match key & 7 {
            0 => {
                read_varint(&mut body)?;
            }
            1 => {
                if body.len() < 8 {
                    return None;
                }
                body = &body[8..];
            }
            2 => {
                let len = read_varint(&mut body)? as usize;
                let (value, rest) = body.split_at_checked(len)?;
                if field == 2 {
                    return Some(value);
                }
                body = rest;
            }
            5 => {
                if body.len() < 4 {
                    return None;
                }
                body = &body[4..];
            }
            _ => return None,
        }
    }
    None
}

pub(crate) fn read_varint(input: &mut &[u8]) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = *input.first()?;
        *input = &input[1..];
        value |= ((byte & 0x7f) as u64) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
}

pub(crate) fn msgpack_value(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    rmpv::encode::write_value(&mut out, value).expect("MessagePack encoding cannot fail");
    out
}
