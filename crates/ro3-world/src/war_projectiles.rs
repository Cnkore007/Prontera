//! Territory-war cannon runtime: 32700 man/leave, 32703 button/volley, projectile flight and
//! landing hits, AOI projection and machinery statistics.
//!
//! Upstream evidence followed here is the existing pure model in [`crate::war_machines`]
//! (`WarMachineService.CannonFire.cs` / `CannonShots.cs`): enter/exit interaction checks,
//! button/quit/fire validation, cooldown `max(_iCD, _iReloadTime)`, one bullet per volley
//! bounded by `_iSingleShotNum`, `_iBulletNumLimit` ammo, and `damage_cannon` /
//! `damage_vehicle` hostility (different guild in a territory battle) with destruction.
//! Landing selection reuses the server's `SkillConfig` area rule (`_kRange`, `_iRelease`,
//! `_iAreaHeightRange`, with the existing 3 m fallback when `_kRange` is absent) and the
//! existing combat damage pipeline (`HitSkill`, `strike_damage`), reading the shooter's live
//! property list. Territory statistics are kept per room/role: `1021002` DestroyMachinery is
//! incremented for each destroyed machine and `1021003` MachineryDamage accumulates the
//! damage that actually reached opposing machines.
//!
//! Deliberate fail-closed subset (reported to the caller):
//! - Full client ballistics are not reproduced. Only flat-ground (`gravity == 0`), positive
//!   `speed` (cm/s, matching the server's attribute convention) straight-line flight to the
//!   client's finite `useSkillParam.targetPos` is accepted; non-zero gravity, non-positive
//!   speed and non-finite points fail closed with `ErrorCodes.NpcParameter` without spending
//!   ammo or cooldown. `_kFireOffset` is not applied (its local-axis/unit convention is not
//!   established) and `face_vector3_d` is only checked for finiteness.
//! - Landing hits opposing players (different guild), monsters and machinery. Player and
//!   monster hits reuse the live defender state, shield/control handling, territory combat
//!   statistics and the existing monster death/reward path. Machine corpses remain in the
//!   persisted room model until the NPC's `_iBodyRemainTime` (minimum 500 ms) elapses, then
//!   are removed; repair interactions, `InteractSubState`/3C camera and vehicle runtime remain
//!   outside this slice.
//! - Projectile flight and wreck deadlines are in-memory for the battle room and are not
//!   persisted across a process restart; the cannon's bullets/cooldown/operator are persisted
//!   with the existing opaque room BLOB. A landing whose room save fails rolls the whole room
//!   batch back and keeps the projectiles pending for the next tick.
//!
//! `LoopState` wiring (reported, not edited here because this slice may only add this file):
//! add `pub mod war_projectiles;`, a `war_projectiles: war_projectiles::WarProjectileRuntime`
//! field initialised to `Default::default()`, route `32703` to
//! `self.use_interact_action(session_id, &body).await?`, call
//! `if !self.npc_interact_with_war_machines(session_id, &body).await? { self.npc_interact(session_id, &body) }`
//! for `32700`, call `self.tick_war_projectiles().await` from `LoopState::tick`, merge the AOI
//! candidates/entity helper into `sync_aoi`, merge `machinery_statistics_extra` into the 83015
//! role `extraData`, map `32703` in `router.rs` (`guilds/war-machines`, `Role` admission), and
//! call `remove_room` from instance cleanup.

use std::collections::BTreeMap;
use std::sync::Arc;

use prost::Message;
use ro3_data::{int, numbers};
use ro3_db::WarMachineStore;
use ro3_proto::romsg::{
    entity_base, interact_info::EState as InteractState, AoIProperty, AoiAttrChange,
    DamageHitResult, DamageInfo, EnterCannonState, EntityBase, EntityState, InteractChangeNtf,
    InteractInfo, MovementInfo, NpcInteractionReq, NpcInteractionRsp, SkillHitInfo,
    UpdateCannonNotify, UseInteractActionReq, UseInteractActionRes, Vec3,
};
use serde_json::Value;

use crate::aoi;
use crate::war_machines::{
    ActorState, CannonChange, CannonUnit, DamageOutcome, GuildWarState, MachineKind, MachineSite,
    VehicleUnit, WarConfig, WarRoomContext, ERROR_FEATURE_UNAVAILABLE, ERROR_NPC_MISSING,
    ERROR_NPC_PARAMETER, ERROR_TERRITORY_GUILD,
};
use crate::{msg_id, LoopState, RoleInWorld};

/// `MG_Define.proto`: `TT_NPC_UPDATE_CANNON` (32701).
pub const MSG_NPC_UPDATE_CANNON: u32 = 32701;
/// `MG_Define.proto`: `TT_INTERACT_CHANGE_NTF` (32702).
pub const MSG_INTERACT_CHANGE_NTF: u32 = 32702;
/// `MG_Define.proto`: `TT_USE_INTERACT_ACTION` (32703).
pub const MSG_USE_INTERACT_ACTION: u32 = 32703;

/// `EStatisticsModuleEnum.DestroyMachinery`.
pub const STAT_DESTROY_MACHINERY: i32 = 1021002;
/// `EStatisticsModuleEnum.MachineryDamage`.
pub const STAT_MACHINERY_DAMAGE: i32 = 1021003;

/// Entity property index used for current HP in AOI snapshots.
const AOI_PROPERTY_HP: i64 = 2000;
/// Entity property index used for max HP in AOI snapshots.
const AOI_PROPERTY_MAX_HP: i64 = 101;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct MachineryStats {
    pub damage: i64,
    pub destroyed: i64,
}

impl MachineryStats {
    fn add(&mut self, damage: i64, destroyed: i64) {
        self.damage = self.damage.saturating_add(damage);
        self.destroyed = self.destroyed.saturating_add(destroyed);
    }
}

/// One in-flight cannon projectile in a territory battle room.
#[derive(Debug, Clone)]
pub(crate) struct WarProjectile {
    pub uid: i64,
    pub room_id: i64,
    pub scene: i64,
    pub shooter: i64,
    pub shooter_guild: i64,
    pub skill_id: i64,
    pub cast_id: i64,
    pub target: [f32; 3],
    pub face: f32,
    pub release: i64,
    pub range: Vec<f64>,
    pub height_range_m: f32,
    pub damage: i64,
    /// Skill/attacker snapshot used by the shared per-defender combat formula.
    pub attacker: crate::AttackerStats,
    pub element: i32,
    pub scene_entry: i64,
    pub land_ms: i64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct WarProjectileRuntime {
    next_uid: i64,
    /// Battle room (`territory instance id`) -> projectiles waiting to land.
    projectiles: BTreeMap<i64, Vec<WarProjectile>>,
    /// Battle room -> role -> `1021002`/`1021003` counters.
    stats: BTreeMap<i64, BTreeMap<i64, MachineryStats>>,
    /// Battle room -> machine corpses awaiting model cleanup.
    wrecks: BTreeMap<i64, Vec<WarWreck>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WarWreck {
    uid: i64,
    kind: MachineKind,
    end_ms: i64,
}

impl WarProjectileRuntime {
    pub(crate) fn machinery_stats(&self, room_id: i64, role_id: i64) -> MachineryStats {
        self.stats
            .get(&room_id)
            .and_then(|roles| roles.get(&role_id))
            .copied()
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn pending_count(&self, room_id: i64) -> usize {
        self.projectiles.get(&room_id).map_or(0, Vec::len)
    }

    #[cfg(test)]
    fn wreck_count(&self, room_id: i64) -> usize {
        self.wrecks.get(&room_id).map_or(0, Vec::len)
    }

    fn has_wreck(&self, room_id: i64, uid: i64, kind: MachineKind) -> bool {
        self.wrecks.get(&room_id).is_some_and(|wrecks| {
            wrecks
                .iter()
                .any(|wreck| wreck.uid == uid && wreck.kind == kind)
        })
    }

    /// Battle room cleanup (mirrors `WarMachineRuntime::remove_room`).
    pub(crate) fn remove_room(&mut self, room_id: i64) {
        self.projectiles.remove(&room_id);
        self.stats.remove(&room_id);
        self.wrecks.remove(&room_id);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MachineHit {
    uid: i64,
    npc_id: i64,
    guild: i64,
    camp: i64,
    damage: i64,
    hp: i64,
    max_hp: i64,
    destroyed: bool,
}

#[derive(Debug, Clone)]
struct ActorHit {
    uid: i64,
    session_id: u64,
    damage: i64,
    shield_damage: i64,
    result: DamageHitResult,
    dst_element: i32,
    hp: i64,
    dead: bool,
}

#[derive(Default)]
struct ProjectileResolution {
    machines: Vec<MachineHit>,
    actors: Vec<ActorHit>,
    wrecks: Vec<WarWreck>,
}

#[allow(clippy::too_many_arguments)]
fn machine_entity(
    uid: i64,
    npc_id: i64,
    camp: i64,
    guild: i64,
    owner: i64,
    face: f32,
    pos: [f32; 3],
    hp: i64,
    max_hp: i64,
    now_ms: u64,
) -> EntityBase {
    EntityBase {
        uuid: uid as u64,
        entity_template_id: npc_id as u64,
        entity_type: 2,
        face,
        state: EntityState::Alive as i32,
        owner,
        entity_camp: camp,
        guild_id: guild,
        property: vec![
            AoIProperty {
                idx: AOI_PROPERTY_MAX_HP,
                data: max_hp,
                base_data: max_hp,
            },
            AoIProperty {
                idx: AOI_PROPERTY_HP,
                data: hp,
                base_data: hp,
            },
        ],
        notify_type: entity_base::NotifyType::All as i32,
        movement_info: Some(MovementInfo {
            pos: Some(Vec3 {
                x: pos[0],
                y: pos[1],
                z: pos[2],
            }),
            server_time: now_ms as i64,
            face,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn destroyed_machine_entity(hit: &MachineHit) -> EntityBase {
    EntityBase {
        uuid: hit.uid as u64,
        entity_template_id: hit.npc_id as u64,
        entity_type: 2,
        state: EntityState::Dead as i32,
        owner: 0,
        entity_camp: hit.camp,
        guild_id: hit.guild,
        notify_type: entity_base::NotifyType::Base as i32,
        ..Default::default()
    }
}

fn inside_projectile_area(projectile: &WarProjectile, pos: [f32; 3]) -> bool {
    let within_height = projectile.height_range_m <= 0.0
        || (pos[1] - projectile.target[1]).abs() <= projectile.height_range_m;
    within_height
        && crate::inside_area(
            projectile.target,
            projectile.face,
            projectile.release,
            &projectile.range,
            pos,
        )
}

impl LoopState {
    fn war_projectile_role(&self, session_id: u64) -> Option<RoleInWorld> {
        self.sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
    }

    async fn war_projectile_guild_id(&self, role_id: i64) -> Result<i64, i32> {
        match self.guild_store.for_role(role_id).await {
            Ok(Some((guild, _))) => Ok(guild.id),
            Ok(None) => Err(ERROR_TERRITORY_GUILD),
            Err(_) => Err(crate::ERROR_UNKNOWN),
        }
    }

    fn war_projectile_context(&self, role: &RoleInWorld, guild_id: i64) -> Option<WarRoomContext> {
        if role.instance_id <= 0 {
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

    fn war_projectile_hit_context(&self, projectile: &WarProjectile) -> Option<WarRoomContext> {
        let instance = self.territory_instances.get(&projectile.room_id)?;
        if instance.scene != projectile.scene || instance.settled {
            return None;
        }
        let now = crate::now_secs() as i64;
        if now < instance.start_time || now >= instance.end_time {
            return None;
        }
        if !instance.guild_ids.contains(&projectile.shooter_guild) {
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
        let ctx =
            WarRoomContext::territory(projectile.room_id, projectile.shooter_guild, gameplay_type);
        (ctx.war_side() > 0).then_some(ctx)
    }

    fn war_projectile_actor(role: &RoleInWorld, guild: &GuildWarState) -> ActorState {
        ActorState {
            role_id: role.row.id,
            pos: role.pos,
            face: role.face,
            alive: !role.dead,
            scene_loading: role.scene_loading,
            tool_type: guild.tool_of(role.row.id),
        }
    }

    async fn save_room_site(&self, room_id: i64, site: &MachineSite) -> bool {
        let Ok(bytes) = serde_json::to_vec(site) else {
            tracing::warn!(room = room_id, "war projectile room encode failed");
            return false;
        };
        match WarMachineStore::new(Arc::clone(self.roles.db()))
            .save_room(room_id, bytes)
            .await
        {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(room = room_id, %error, "war projectile room save failed");
                false
            }
        }
    }

    fn send_use_interact_action_result(&self, session_id: u64, result: i32) {
        self.send_game(
            session_id,
            MSG_USE_INTERACT_ACTION,
            &UseInteractActionRes { result },
        );
    }

    fn broadcast_cannon_change(&self, session_id: u64, role: &RoleInWorld, change: &CannonChange) {
        match change {
            CannonChange::Entered { uid, config_id, .. } => {
                let ntf = InteractChangeNtf {
                    uid: role.row.id,
                    data_info: Some(InteractInfo {
                        e_type: InteractState::GvgCannon as i32,
                        enter_cannon_info: Some(EnterCannonState {
                            gvg_cannon_config_id: *config_id,
                            cannon_u_id: *uid,
                        }),
                        ..Default::default()
                    }),
                    interrupt: false,
                };
                self.send_game(session_id, MSG_INTERACT_CHANGE_NTF, &ntf);
                self.broadcast_scene_at_instance(
                    role.scene,
                    role.instance_id,
                    role.pos,
                    session_id,
                    MSG_INTERACT_CHANGE_NTF,
                    &ntf,
                );
                let update = UpdateCannonNotify { cannon_uid: *uid };
                self.send_game(session_id, MSG_NPC_UPDATE_CANNON, &update);
                self.broadcast_scene_at_instance(
                    role.scene,
                    role.instance_id,
                    role.pos,
                    session_id,
                    MSG_NPC_UPDATE_CANNON,
                    &update,
                );
            }
            CannonChange::Left { uid } => {
                let ntf = InteractChangeNtf {
                    uid: role.row.id,
                    data_info: Some(InteractInfo {
                        e_type: InteractState::Idle as i32,
                        ..Default::default()
                    }),
                    interrupt: false,
                };
                self.send_game(session_id, MSG_INTERACT_CHANGE_NTF, &ntf);
                self.broadcast_scene_at_instance(
                    role.scene,
                    role.instance_id,
                    role.pos,
                    session_id,
                    MSG_INTERACT_CHANGE_NTF,
                    &ntf,
                );
                let update = UpdateCannonNotify { cannon_uid: *uid };
                self.send_game(session_id, MSG_NPC_UPDATE_CANNON, &update);
                self.broadcast_scene_at_instance(
                    role.scene,
                    role.instance_id,
                    role.pos,
                    session_id,
                    MSG_NPC_UPDATE_CANNON,
                    &update,
                );
            }
            CannonChange::Fired { uid, .. } => {
                let update = UpdateCannonNotify { cannon_uid: *uid };
                self.send_game(session_id, MSG_NPC_UPDATE_CANNON, &update);
                self.broadcast_scene_at_instance(
                    role.scene,
                    role.instance_id,
                    role.pos,
                    session_id,
                    MSG_NPC_UPDATE_CANNON,
                    &update,
                );
            }
        }
    }

    /// 32700 cannon dispatch for the existing `npc_interact` path. Returns `true` when the
    /// request named a standing/operated cannon in the caller's territory battle (and the
    /// exact request was echoed); `false` lets normal portal/Kafra NPC handling run.
    pub(crate) async fn npc_interact_with_war_machines(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<bool, String> {
        let Ok(req) = NpcInteractionReq::decode(body) else {
            return Ok(false);
        };
        let Some(role) = self.war_projectile_role(session_id) else {
            return Ok(false);
        };
        if role.instance_id <= 0 || !self.territory_instances.contains_key(&role.instance_id) {
            return Ok(false);
        }
        // Corrupt/unreadable room snapshots fail closed instead of falling through to a
        // normal NPC lookup in the same UID namespace.
        if !self.hydrate_war_machine_room(role.instance_id).await {
            self.send_game(
                session_id,
                msg_id::NPC_INTERACTION,
                &NpcInteractionRsp {
                    result: crate::ERROR_UNKNOWN,
                    req: Some(req),
                },
            );
            return Ok(true);
        }
        let targets_cannon = self
            .war_machines
            .site(role.instance_id)
            .is_some_and(|site| {
                site.cannons.contains_key(&req.npc_uid)
                    || site.cannon_operated_by(role.row.id).is_some()
            });
        if !targets_cannon {
            return Ok(false);
        }
        let result = self
            .war_machine_cannon_interact(session_id, &role, &req)
            .await;
        self.send_game(
            session_id,
            msg_id::NPC_INTERACTION,
            &NpcInteractionRsp {
                result,
                req: Some(req),
            },
        );
        Ok(true)
    }

    async fn war_machine_cannon_interact(
        &mut self,
        session_id: u64,
        role: &RoleInWorld,
        req: &NpcInteractionReq,
    ) -> i32 {
        let guild_id = match self.war_projectile_guild_id(role.row.id).await {
            Ok(guild_id) => guild_id,
            Err(result) => return result,
        };
        let Some(ctx) = self.war_projectile_context(role, guild_id) else {
            return ERROR_FEATURE_UNAVAILABLE;
        };
        let Some(guild) = self.war_machines.guild_state(guild_id).cloned() else {
            return ERROR_FEATURE_UNAVAILABLE;
        };
        let config = WarConfig::from_data(self.world_data.data());
        let actor = Self::war_projectile_actor(role, &guild);
        let Some(current_site) = self.war_machines.site(ctx.room_id).cloned() else {
            return ERROR_NPC_MISSING;
        };
        let mut site = current_site.clone();
        let outcome = site.cannon_interact(
            &config,
            &ctx,
            actor,
            req.npc_uid,
            i64::from(req.interaction_id),
        );
        if outcome.result != 0 {
            return outcome.result;
        }
        if site != current_site {
            if !self.save_room_site(ctx.room_id, &site).await {
                return crate::ERROR_UNKNOWN;
            }
            match self.war_machines.site_mut(ctx.room_id) {
                Some(slot) => *slot = site,
                None => return crate::ERROR_UNKNOWN,
            }
        }
        if let Some(change) = outcome.change {
            self.broadcast_cannon_change(session_id, role, &change);
        }
        0
    }

    /// 32703 `UseInteractActionReq`: cannon quit button or skill volley.
    pub(crate) async fn use_interact_action(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let now = i64::try_from(crate::now_ms()).unwrap_or(i64::MAX);
        self.use_interact_action_at(session_id, body, now).await
    }

    /// Clock-injected form of [`Self::use_interact_action`] for tests.
    pub(crate) async fn use_interact_action_at(
        &mut self,
        session_id: u64,
        body: &[u8],
        now_ms: i64,
    ) -> Result<(), String> {
        let req = UseInteractActionReq::decode(body).map_err(|_| "bad UseInteractActionReq")?;
        let Some(role) = self.war_projectile_role(session_id) else {
            return Ok(());
        };
        let guild_id = match self.war_projectile_guild_id(role.row.id).await {
            Ok(guild_id) => guild_id,
            Err(result) => {
                self.send_use_interact_action_result(session_id, result);
                return Ok(());
            }
        };
        let Some(ctx) = self.war_projectile_context(&role, guild_id) else {
            self.send_use_interact_action_result(session_id, ERROR_FEATURE_UNAVAILABLE);
            return Ok(());
        };
        if !self.hydrate_war_machine_room(ctx.room_id).await {
            self.send_use_interact_action_result(session_id, crate::ERROR_UNKNOWN);
            return Ok(());
        }
        let Some(guild) = self.war_machines.guild_state(guild_id).cloned() else {
            self.send_use_interact_action_result(session_id, ERROR_FEATURE_UNAVAILABLE);
            return Ok(());
        };
        let config = WarConfig::from_data(self.world_data.data());
        let actor = Self::war_projectile_actor(&role, &guild);
        let Some(current_site) = self.war_machines.site(ctx.room_id).cloned() else {
            self.send_use_interact_action_result(session_id, ERROR_NPC_PARAMETER);
            return Ok(());
        };
        let mut site = current_site.clone();
        let skill_id = req
            .cannon_use_skill
            .as_ref()
            .and_then(|cannon| cannon.use_skill_param.as_ref())
            .map(|cast| i64::from(cast.skill_id));
        let bullet_count = req
            .cannon_use_skill
            .as_ref()
            .map_or(0, |cannon| cannon.bullet_extra_param.len());
        let outcome = site.cannon_action(
            &config,
            actor,
            req.button_id,
            skill_id,
            bullet_count,
            now_ms,
        );
        if outcome.result != 0 {
            self.send_use_interact_action_result(session_id, outcome.result);
            return Ok(());
        }
        let change = outcome.change.clone();
        match change {
            Some(CannonChange::Left { .. }) => {
                if site != current_site {
                    if !self.save_room_site(ctx.room_id, &site).await {
                        self.send_use_interact_action_result(session_id, crate::ERROR_UNKNOWN);
                        return Ok(());
                    }
                    match self.war_machines.site_mut(ctx.room_id) {
                        Some(slot) => *slot = site,
                        None => {
                            self.send_use_interact_action_result(session_id, crate::ERROR_UNKNOWN);
                            return Ok(());
                        }
                    }
                }
                if let Some(change) = change.as_ref() {
                    self.broadcast_cannon_change(session_id, &role, change);
                }
                self.send_use_interact_action_result(session_id, 0);
            }
            Some(CannonChange::Fired {
                uid,
                skill_id: fired_skill,
                ..
            }) => {
                let shots = self.build_cannon_shots(
                    &role,
                    guild_id,
                    &ctx,
                    &site,
                    uid,
                    fired_skill,
                    &req,
                    now_ms,
                );
                let shots = match shots {
                    Ok(shots) => shots,
                    Err(result) => {
                        self.send_use_interact_action_result(session_id, result);
                        return Ok(());
                    }
                };
                if site != current_site {
                    if !self.save_room_site(ctx.room_id, &site).await {
                        self.send_use_interact_action_result(session_id, crate::ERROR_UNKNOWN);
                        return Ok(());
                    }
                    match self.war_machines.site_mut(ctx.room_id) {
                        Some(slot) => *slot = site,
                        None => {
                            self.send_use_interact_action_result(session_id, crate::ERROR_UNKNOWN);
                            return Ok(());
                        }
                    }
                }
                let cast_id = self.cast_serial.saturating_add(1);
                let first_uid = self.war_projectiles.next_uid.saturating_add(1);
                let mut projectiles = Vec::with_capacity(shots.len());
                for (index, mut shot) in shots.into_iter().enumerate() {
                    shot.uid = first_uid.saturating_add(index as i64);
                    shot.cast_id = cast_id;
                    projectiles.push(shot);
                }
                self.cast_serial = cast_id;
                self.war_projectiles.next_uid = first_uid
                    .saturating_add(projectiles.len() as i64)
                    .saturating_sub(1);
                self.war_projectiles
                    .projectiles
                    .entry(ctx.room_id)
                    .or_default()
                    .extend(projectiles);
                if let Some(change) = change.as_ref() {
                    self.broadcast_cannon_change(session_id, &role, change);
                }
                self.send_use_interact_action_result(session_id, 0);
            }
            _ => {
                self.send_use_interact_action_result(session_id, ERROR_NPC_PARAMETER);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn build_cannon_shots(
        &self,
        role: &RoleInWorld,
        guild_id: i64,
        ctx: &WarRoomContext,
        site: &MachineSite,
        cannon_uid: i64,
        skill_id: i64,
        req: &UseInteractActionReq,
        now_ms: i64,
    ) -> Result<Vec<WarProjectile>, i32> {
        let Some(cannon) = site.cannons.get(&cannon_uid) else {
            return Err(ERROR_NPC_PARAMETER);
        };
        let Some(cannon_use) = req.cannon_use_skill.as_ref() else {
            return Err(ERROR_NPC_PARAMETER);
        };
        let Some(cast) = cannon_use.use_skill_param.as_ref() else {
            return Err(ERROR_NPC_PARAMETER);
        };
        if i64::from(cast.skill_id) != skill_id {
            return Err(ERROR_NPC_PARAMETER);
        }
        let Some(point) = cast.target_pos.as_ref() else {
            return Err(ERROR_NPC_PARAMETER);
        };
        let target = [point.x, point.y, point.z];
        if target.iter().any(|value| !value.is_finite()) {
            return Err(ERROR_NPC_PARAMETER);
        }
        let origin = [cannon.x, cannon.y, cannon.z];
        let face = if cast.face.is_finite() && cast.face != 0.0 {
            cast.face
        } else {
            crate::facing_angle(origin[0], origin[2], target[0], target[2])
        };
        let data = self.world_data.data();
        let Some(row) = data.row("SkillConfig", skill_id).cloned() else {
            return Err(ERROR_NPC_PARAMETER);
        };
        let skill = crate::HitSkill::from_row(&row, 1, 0, &std::collections::HashMap::new());
        let attacker = crate::attacker_stats(&role.properties, role.row.level);
        let range = numbers(&row, "_kRange");
        let release = int(&row, "_iRelease");
        let height_range_m = int(&row, "_iAreaHeightRange") as f32 / 100.0;
        let damage = cannon_shot_damage(self, role, &row);
        let distance = crate::distance_xz(origin, target);
        let mut shots = Vec::with_capacity(cannon_use.bullet_extra_param.len());
        for bullet in &cannon_use.bullet_extra_param {
            if !bullet.gravity.is_finite() || bullet.gravity != 0.0 {
                // Parabolic flight cannot be proven from the client's parameter set here.
                return Err(ERROR_NPC_PARAMETER);
            }
            if bullet.speed <= 0 {
                return Err(ERROR_NPC_PARAMETER);
            }
            if let Some(vector) = bullet.face_vector3_d.as_ref() {
                if ![vector.x, vector.y, vector.z]
                    .iter()
                    .all(|value| value.is_finite())
                {
                    return Err(ERROR_NPC_PARAMETER);
                }
            }
            let speed_mps = bullet.speed as f32 / 100.0;
            if !speed_mps.is_finite() || speed_mps <= 0.0 {
                return Err(ERROR_NPC_PARAMETER);
            }
            let flight_ms = ((f64::from(distance) / f64::from(speed_mps)) * 1000.0)
                .round()
                .clamp(0.0, i64::MAX as f64) as i64;
            shots.push(WarProjectile {
                uid: 0,
                room_id: ctx.room_id,
                scene: role.scene,
                shooter: role.row.id,
                shooter_guild: guild_id,
                skill_id,
                cast_id: 0,
                target,
                face,
                release,
                range: range.clone(),
                height_range_m,
                damage,
                attacker: attacker.clone(),
                element: skill.element,
                scene_entry: role.row.scene_entry,
                land_ms: now_ms.saturating_add(flight_ms),
            });
        }
        Ok(shots)
    }

    /// Wire into `LoopState::tick`: advances projectile flight and resolves due landings.
    pub(crate) async fn tick_war_projectiles(&mut self) {
        let now = i64::try_from(crate::now_ms()).unwrap_or(i64::MAX);
        self.tick_war_projectiles_at(now).await;
    }

    /// Clock-injected form of [`Self::tick_war_projectiles`] for tests.
    pub(crate) async fn tick_war_projectiles_at(&mut self, now_ms: i64) {
        let rooms = self
            .war_projectiles
            .projectiles
            .keys()
            .chain(self.war_projectiles.wrecks.keys())
            .copied()
            .collect::<std::collections::BTreeSet<_>>();
        for room_id in rooms {
            self.tick_room_projectiles(room_id, now_ms).await;
        }
    }

    async fn tick_room_projectiles(&mut self, room_id: i64, now_ms: i64) {
        let has_due = self
            .war_projectiles
            .projectiles
            .get(&room_id)
            .is_some_and(|list| list.iter().any(|projectile| projectile.land_ms <= now_ms));
        let has_expired_wreck = self
            .war_projectiles
            .wrecks
            .get(&room_id)
            .is_some_and(|list| list.iter().any(|wreck| wreck.end_ms <= now_ms));
        if !has_due && !has_expired_wreck {
            return;
        }
        if !self.territory_instances.contains_key(&room_id) {
            self.war_projectiles.projectiles.remove(&room_id);
            self.war_projectiles.wrecks.remove(&room_id);
            return;
        }
        if has_due && !self.hydrate_war_machine_room(room_id).await {
            return;
        }
        let Some(current_site) = self.war_machines.site(room_id).cloned() else {
            self.war_projectiles.projectiles.remove(&room_id);
            self.war_projectiles.wrecks.remove(&room_id);
            return;
        };
        let all = self
            .war_projectiles
            .projectiles
            .get(&room_id)
            .cloned()
            .unwrap_or_default();
        let mut due = Vec::new();
        let mut remaining = Vec::new();
        for projectile in all {
            if projectile.land_ms <= now_ms {
                due.push(projectile);
            } else {
                remaining.push(projectile);
            }
        }
        let mut site = current_site.clone();
        let mut stats_delta: BTreeMap<i64, MachineryStats> = BTreeMap::new();
        let mut resolutions = Vec::new();
        for projectile in due {
            let mut resolution = ProjectileResolution::default();
            let Some(ctx) = self.war_projectile_hit_context(&projectile) else {
                resolutions.push((projectile, resolution));
                continue;
            };
            let mut cannon_uids = site
                .cannons
                .values()
                .filter(|cannon| {
                    !cannon.removed
                        && cannon.room_id == room_id
                        && inside_projectile_area(&projectile, [cannon.x, cannon.y, cannon.z])
                })
                .map(|cannon| cannon.uid)
                .collect::<Vec<_>>();
            cannon_uids.sort_unstable();
            for uid in cannon_uids {
                let Some(cannon) = site.cannons.get(&uid).cloned() else {
                    continue;
                };
                if let DamageOutcome::Damaged {
                    hp,
                    max_hp,
                    destroyed,
                } = site.damage_cannon(&ctx, uid, projectile.damage)
                {
                    let is_destroyed = destroyed.is_some();
                    let actual_damage = max_hp.saturating_sub(hp);
                    let entry = stats_delta.entry(projectile.shooter).or_default();
                    entry.add(actual_damage, i64::from(is_destroyed));
                    resolution.machines.push(MachineHit {
                        uid,
                        npc_id: cannon.npc_id,
                        guild: cannon.guild,
                        camp: cannon.camp,
                        damage: actual_damage,
                        hp,
                        max_hp,
                        destroyed: is_destroyed,
                    });
                    if is_destroyed {
                        resolution.wrecks.push(WarWreck {
                            uid,
                            kind: MachineKind::Cannon,
                            end_ms: self.machine_wreck_end_ms(cannon.npc_id, now_ms),
                        });
                    }
                }
            }
            let mut vehicle_uids = site
                .vehicles
                .values()
                .filter(|vehicle| {
                    !vehicle.removed
                        && vehicle.room_id == room_id
                        && inside_projectile_area(&projectile, [vehicle.x, vehicle.y, vehicle.z])
                })
                .map(|vehicle| vehicle.uid)
                .collect::<Vec<_>>();
            vehicle_uids.sort_unstable();
            for uid in vehicle_uids {
                let Some(vehicle) = site.vehicles.get(&uid).cloned() else {
                    continue;
                };
                if let DamageOutcome::Damaged {
                    hp,
                    max_hp,
                    destroyed,
                } = site.damage_vehicle(&ctx, uid, projectile.damage)
                {
                    let is_destroyed = destroyed.is_some();
                    let actual_damage = max_hp.saturating_sub(hp);
                    let entry = stats_delta.entry(projectile.shooter).or_default();
                    entry.add(actual_damage, i64::from(is_destroyed));
                    resolution.machines.push(MachineHit {
                        uid,
                        npc_id: vehicle.npc_id,
                        guild: vehicle.guild,
                        camp: vehicle.camp,
                        damage: actual_damage,
                        hp,
                        max_hp,
                        destroyed: is_destroyed,
                    });
                    if is_destroyed {
                        resolution.wrecks.push(WarWreck {
                            uid,
                            kind: MachineKind::Vehicle,
                            end_ms: self.machine_wreck_end_ms(vehicle.npc_id, now_ms),
                        });
                    }
                }
            }
            resolution.actors = self.plan_projectile_actor_hits(&projectile).await;
            resolutions.push((projectile, resolution));
        }

        // Corpse models use the same configured body-remain rule as monsters; the machine
        // itself is already non-targetable/non-AOI as soon as `removed` is set.
        let mut expired_wrecks = Vec::new();
        let mut retained_wrecks = Vec::new();
        for wreck in self
            .war_projectiles
            .wrecks
            .remove(&room_id)
            .unwrap_or_default()
        {
            if wreck.end_ms <= now_ms {
                expired_wrecks.push(wreck);
            } else {
                retained_wrecks.push(wreck);
            }
        }
        for wreck in &expired_wrecks {
            match wreck.kind {
                MachineKind::Cannon => {
                    site.cannons.remove(&wreck.uid);
                }
                MachineKind::Vehicle => {
                    site.vehicles.remove(&wreck.uid);
                }
            }
        }
        let site_changed = site != current_site;
        if site_changed && !self.save_room_site(room_id, &site).await {
            // No actor, projectile, wreck or statistics mutation has committed yet.
            return;
        }
        if site_changed {
            match self.war_machines.site_mut(room_id) {
                Some(slot) => *slot = site,
                None => return,
            }
        }
        if remaining.is_empty() {
            self.war_projectiles.projectiles.remove(&room_id);
        } else {
            self.war_projectiles.projectiles.insert(room_id, remaining);
        }
        if !retained_wrecks.is_empty() {
            self.war_projectiles.wrecks.insert(room_id, retained_wrecks);
        }
        for (_, resolution) in &resolutions {
            for wreck in &resolution.wrecks {
                self.war_projectiles
                    .wrecks
                    .entry(room_id)
                    .or_default()
                    .push(wreck.clone());
            }
        }
        for (shooter, delta) in stats_delta {
            self.war_projectiles
                .stats
                .entry(room_id)
                .or_default()
                .entry(shooter)
                .or_default()
                .add(delta.damage, delta.destroyed);
        }
        for (projectile, resolution) in resolutions {
            self.broadcast_projectile_machine_hits(&projectile, &resolution.machines);
            self.apply_projectile_actor_hits(&projectile, resolution.actors, now_ms)
                .await;
        }
    }

    fn machine_wreck_end_ms(&self, npc_id: i64, now_ms: i64) -> i64 {
        let remain = self
            .world_data
            .data()
            .row("NPCConfig", npc_id)
            .map_or(500, |row| int(row, "_iBodyRemainTime").max(500) as u32);
        now_ms.saturating_add(i64::from(remain))
    }

    async fn plan_projectile_actor_hits(&self, projectile: &WarProjectile) -> Vec<ActorHit> {
        #[derive(Clone)]
        struct Candidate {
            uid: i64,
            session_id: u64,
            distance: f32,
            defender: crate::DefenderStats,
            dst_element: i32,
            template: Option<ro3_data::MonsterTemplate>,
            hp: i64,
        }
        let data = self.world_data.data();
        let now = crate::now_ms();
        let (holy_cross_weapon, stealthed) = self
            .role_owner
            .get(&projectile.shooter)
            .and_then(|session| self.sessions.get(session))
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                (
                    role.items.iter().any(|item| {
                        matches!(item.grid, 1 | 2)
                            && data
                                .row("ItemConfig", i64::from(item.entry))
                                .is_some_and(|row| ro3_data::int(row, "_iSubType") == 5)
                    }),
                    role.buffs.iter().any(|buff| {
                        buff.expire_ms > now
                            && data
                                .row("BuffConfig", i64::from(buff.config_id))
                                .is_some_and(|row| {
                                    ro3_data::numbers(row, "_kBuffCategory").contains(&31.0)
                                })
                    }),
                )
            })
            .unwrap_or((false, false));
        let mut candidates = Vec::new();
        for (session_id, session) in &self.sessions {
            let Some(role) = session.role.as_ref() else {
                continue;
            };
            if role.row.id == projectile.shooter
                || role.dead
                || role.scene_loading
                || role.scene != projectile.scene
                || role.instance_id != projectile.room_id
                || !inside_projectile_area(projectile, role.pos)
            {
                continue;
            }
            let Ok(guild_id) = self.war_projectile_guild_id(role.row.id).await else {
                continue;
            };
            if guild_id == projectile.shooter_guild {
                continue;
            }
            candidates.push(Candidate {
                uid: role.row.id,
                session_id: *session_id,
                distance: crate::distance_xz(projectile.target, role.pos),
                defender: crate::defender_stats(&role.properties),
                dst_element: 1,
                template: None,
                hp: role.hp,
            });
        }
        for unit in self.monsters.values() {
            if unit.life != crate::MonsterLife::Alive
                || unit.scene != projectile.scene
                || unit.instance_id != projectile.room_id
                || !inside_projectile_area(projectile, unit.pos)
            {
                continue;
            }
            candidates.push(Candidate {
                uid: unit.uid,
                session_id: 0,
                distance: crate::distance_xz(projectile.target, unit.pos),
                defender: crate::DefenderStats {
                    def: unit.combat.def,
                    mdef: unit.combat.mdef,
                    flee: unit.combat.flee,
                    res_cri: unit.combat.res_cri,
                    attributes: Default::default(),
                    race: 0,
                    element: 0,
                    size: 0,
                    kind: Default::default(),
                },
                dst_element: unit.template.element,
                template: Some(unit.template.clone()),
                hp: unit.hp,
            });
        }
        candidates.sort_by(|a, b| a.distance.total_cmp(&b.distance).then(a.uid.cmp(&b.uid)));
        let max = self
            .world_data
            .data()
            .row("SkillConfig", projectile.skill_id)
            .map_or(1, |row| int(row, "_iTargetMax").max(1) as usize);
        candidates.truncate(max);
        let Some(row) = data.row("SkillConfig", projectile.skill_id) else {
            return Vec::new();
        };
        candidates
            .into_iter()
            .map(|candidate| {
                let skill = crate::HitSkill::from_row(
                    row,
                    projectile.element,
                    crate::damage_branch(
                        row,
                        candidate.template.as_ref(),
                        holy_cross_weapon,
                        stealthed,
                    ),
                    &std::collections::HashMap::new(),
                );
                let correction = crate::element_factor(data, skill.element, candidate.dst_element);
                let (damage, result) = crate::strike_damage(
                    &projectile.attacker,
                    skill,
                    &candidate.defender,
                    crate::HitRolls::roll(),
                    correction,
                );
                let hp = candidate.hp.saturating_sub(damage).max(0);
                ActorHit {
                    uid: candidate.uid,
                    session_id: candidate.session_id,
                    damage,
                    shield_damage: 0,
                    result,
                    dst_element: candidate.dst_element,
                    hp,
                    dead: hp == 0,
                }
            })
            .collect()
    }

    fn broadcast_projectile_machine_hits(&self, projectile: &WarProjectile, hits: &[MachineHit]) {
        if hits.is_empty() {
            return;
        }
        let hit_info = SkillHitInfo {
            src_id: projectile.shooter,
            skill_id: projectile.skill_id as i32,
            show_point: 1000002,
            session_id: projectile.cast_id,
            src_element: projectile.element,
            dsts: hits
                .iter()
                .map(|hit| DamageInfo {
                    dst_id: hit.uid,
                    damage: hit.damage,
                    hit_result: DamageHitResult::Normal as i32,
                    dst_element: 1,
                    is_dead: hit.destroyed,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        self.broadcast_scene_at_instance(
            projectile.scene,
            projectile.room_id,
            projectile.target,
            0,
            msg_id::SKILL_HIT,
            &hit_info,
        );
        for hit in hits {
            let attr = AoiAttrChange {
                entity_uuid: hit.uid as u64,
                property: vec![AoIProperty {
                    idx: AOI_PROPERTY_HP,
                    data: hit.hp,
                    base_data: 0,
                }],
                ..Default::default()
            };
            self.broadcast_scene_at_instance(
                projectile.scene,
                projectile.room_id,
                projectile.target,
                0,
                msg_id::AOI_ATTR_CHANGE,
                &attr,
            );
            if hit.destroyed {
                let base = destroyed_machine_entity(hit);
                self.broadcast_scene_at_instance(
                    projectile.scene,
                    projectile.room_id,
                    projectile.target,
                    0,
                    msg_id::ENTITY_BASE_CHANGE,
                    &base,
                );
            }
        }
    }

    async fn apply_projectile_actor_hits(
        &mut self,
        projectile: &WarProjectile,
        hits: Vec<ActorHit>,
        now_ms: i64,
    ) {
        if hits.is_empty() {
            return;
        }
        let data = self.world_data.data();
        let skill = data.row("SkillConfig", projectile.skill_id).map(|row| {
            crate::HitSkill::from_row(
                row,
                projectile.element,
                0,
                &std::collections::HashMap::new(),
            )
        });
        let magic = skill.is_some_and(|skill| skill.magic);
        let mut applied = Vec::new();
        for hit in hits {
            if hit.session_id == 0 {
                let Some(unit) = self.monsters.get(&hit.uid) else {
                    continue;
                };
                if unit.life != crate::MonsterLife::Alive
                    || unit.scene != projectile.scene
                    || unit.instance_id != projectile.room_id
                {
                    continue;
                }
                let template = unit.template.clone();
                if hit.damage > 0 {
                    self.record_territory_stat(
                        projectile.room_id,
                        projectile.shooter,
                        0,
                        hit.damage,
                    );
                }
                if hit.dead {
                    if !self.melody_script_unit(projectile.room_id, hit.uid)
                        && !self.guild_challenge_chaos_script_unit(projectile.room_id, hit.uid)
                    {
                        self.pending_kill_rewards.push(crate::PendingKill {
                            role: projectile.shooter,
                            monster_uid: hit.uid,
                            npc_id: template.npc_id,
                            monster_level: template.level,
                            scene_entry: projectile.scene_entry,
                            mvp: self.monsters.get(&hit.uid).and_then(|unit| unit.mvp),
                        });
                    }
                    self.kill_monster(hit.uid, now_ms.max(0) as u64);
                } else {
                    if let Some(unit) = self.monsters.get_mut(&hit.uid) {
                        unit.hp = hit.hp;
                    }
                    self.broadcast_monster(
                        projectile.scene,
                        hit.uid,
                        0,
                        msg_id::AOI_ATTR_CHANGE,
                        &crate::monster_hp_change(hit.uid, hit.hp),
                    );
                    self.add_hatred(
                        hit.uid,
                        projectile.shooter,
                        hit.damage,
                        now_ms.max(0) as u64,
                    );
                    if hit.damage > 0 {
                        self.break_monster_hit_controls(hit.uid);
                    }
                }
                applied.push(hit);
                continue;
            }
            let Some(role) = self
                .sessions
                .get(&hit.session_id)
                .and_then(|session| session.role.as_ref())
            else {
                continue;
            };
            if role.dead
                || role.scene_loading
                || role.scene != projectile.scene
                || role.instance_id != projectile.room_id
            {
                continue;
            }
            let before_shield = hit.damage;
            let damage = self.absorb_player_shield(hit.session_id, hit.damage, magic);
            let shield_damage = before_shield - damage;
            if damage > 0 {
                self.record_territory_stat(projectile.room_id, projectile.shooter, 0, damage);
                self.record_territory_stat(projectile.room_id, hit.uid, 1, damage);
            }
            let (dead, hp_after) = {
                let Some(role) = self
                    .sessions
                    .get_mut(&hit.session_id)
                    .and_then(|session| session.role.as_mut())
                else {
                    continue;
                };
                role.hp = role.hp.saturating_sub(damage).max(0);
                role.dead = role.hp == 0;
                if role.dead {
                    role.revive_deadline_ms = now_ms.max(0) as u64 + 30_000;
                }
                crate::set_property(&mut role.properties, crate::attr::HP, role.hp);
                (role.dead, role.hp)
            };
            if dead {
                self.record_territory_stat(projectile.room_id, hit.uid, 4, 1);
                self.clear_player_death_buffs(hit.session_id);
                let event_id = projectile
                    .uid
                    .saturating_mul(1_000_000_000)
                    .saturating_add(hit.uid);
                if let Err(error) = self
                    .award_role_glory_event(
                        event_id,
                        projectile.scene_entry,
                        projectile.shooter,
                        hit.uid,
                        crate::territory_season::GloryKind::Kill,
                        None,
                    )
                    .await
                {
                    tracing::warn!(%error, "Battle Merit kill award failed closed");
                }
                if let Err(error) = self
                    .award_role_glory_event(
                        event_id,
                        projectile.scene_entry,
                        hit.uid,
                        projectile.shooter,
                        crate::territory_season::GloryKind::Death,
                        None,
                    )
                    .await
                {
                    tracing::warn!(%error, "Battle Merit death award failed closed");
                }
            } else if damage > 0 {
                self.break_player_hit_controls(hit.session_id);
                self.refresh_player_control(hit.session_id);
            }
            applied.push(ActorHit {
                damage,
                shield_damage,
                dead,
                hp: hp_after,
                ..hit
            });
        }
        if applied.is_empty() {
            return;
        }
        let hit_info = SkillHitInfo {
            src_id: projectile.shooter,
            skill_id: projectile.skill_id as i32,
            show_point: 1000002,
            session_id: projectile.cast_id,
            src_element: projectile.element,
            dsts: applied
                .iter()
                .map(|hit| DamageInfo {
                    dst_id: hit.uid,
                    damage: hit.damage,
                    sheild_damage: hit.shield_damage,
                    hit_result: hit.result as i32,
                    dst_element: hit.dst_element,
                    is_dead: hit.dead,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        self.broadcast_scene_at_instance(
            projectile.scene,
            projectile.room_id,
            projectile.target,
            0,
            msg_id::SKILL_HIT,
            &hit_info,
        );
        for hit in &applied {
            if hit.session_id != 0 {
                self.publish_hp_sp(hit.session_id);
                if hit.dead {
                    self.publish_life_state(hit.session_id, true);
                    self.send_revive_info(hit.session_id, true);
                }
            }
        }
    }

    /// AOI candidate helper for `sync_aoi`: standing machines and timed wrecks in the room.
    pub(crate) fn war_machine_aoi_candidates(&self, role: &RoleInWorld) -> Vec<aoi::Candidate> {
        if role.instance_id <= 0 {
            return Vec::new();
        }
        let Some(site) = self.war_machines.site(role.instance_id) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for cannon in site.cannons.values() {
            if cannon.removed
                && !self.war_projectiles.has_wreck(
                    role.instance_id,
                    cannon.uid,
                    MachineKind::Cannon,
                )
            {
                continue;
            }
            out.push(aoi::Candidate {
                entity: aoi::Entity::Npc(cannon.uid),
                pos: [cannon.x, cannon.y, cannon.z],
            });
        }
        for vehicle in site.vehicles.values() {
            if vehicle.removed
                && !self.war_projectiles.has_wreck(
                    role.instance_id,
                    vehicle.uid,
                    MachineKind::Vehicle,
                )
            {
                continue;
            }
            out.push(aoi::Candidate {
                entity: aoi::Entity::Npc(vehicle.uid),
                pos: [vehicle.x, vehicle.y, vehicle.z],
            });
        }
        out
    }

    /// AOI entity snapshot helper for `sync_aoi` / machine appearance and updates.
    pub(crate) fn war_machine_aoi_entity(
        &self,
        room_id: i64,
        uid: i64,
        now_ms: u64,
    ) -> Option<EntityBase> {
        let site = self.war_machines.site(room_id)?;
        if let Some(cannon) = site.cannons.get(&uid) {
            if !cannon.removed {
                return Some(cannon_entity(cannon, now_ms));
            }
            if self
                .war_projectiles
                .has_wreck(room_id, uid, MachineKind::Cannon)
            {
                return Some(destroyed_machine_entity(&MachineHit {
                    uid,
                    npc_id: cannon.npc_id,
                    guild: cannon.guild,
                    camp: cannon.camp,
                    damage: 0,
                    hp: 0,
                    max_hp: cannon.max_hp,
                    destroyed: true,
                }));
            }
        }
        if let Some(vehicle) = site.vehicles.get(&uid) {
            if !vehicle.removed {
                return Some(vehicle_entity(vehicle, now_ms));
            }
            if self
                .war_projectiles
                .has_wreck(room_id, uid, MachineKind::Vehicle)
            {
                return Some(destroyed_machine_entity(&MachineHit {
                    uid,
                    npc_id: vehicle.npc_id,
                    guild: vehicle.guild,
                    camp: vehicle.camp,
                    damage: 0,
                    hp: 0,
                    max_hp: vehicle.max_hp,
                    destroyed: true,
                }));
            }
        }
        None
    }

    /// `1021002`/`1021003` extra values for the territory result statistics adapter.
    pub(crate) fn machinery_statistics_extra(
        &self,
        room_id: i64,
        role_id: i64,
    ) -> BTreeMap<i32, i64> {
        let stats = self.war_projectiles.machinery_stats(room_id, role_id);
        BTreeMap::from([
            (STAT_DESTROY_MACHINERY, stats.destroyed),
            (STAT_MACHINERY_DAMAGE, stats.damage),
        ])
    }
}

fn cannon_entity(cannon: &CannonUnit, now_ms: u64) -> EntityBase {
    machine_entity(
        cannon.uid,
        cannon.npc_id,
        cannon.camp,
        cannon.guild,
        cannon.builder,
        cannon.face,
        [cannon.x, cannon.y, cannon.z],
        cannon.hp,
        cannon.max_hp,
        now_ms,
    )
}

fn vehicle_entity(vehicle: &VehicleUnit, now_ms: u64) -> EntityBase {
    machine_entity(
        vehicle.uid,
        vehicle.npc_id,
        vehicle.camp,
        vehicle.guild,
        vehicle.owner,
        vehicle.face,
        [vehicle.x, vehicle.y, vehicle.z],
        vehicle.hp,
        vehicle.max_hp,
        now_ms,
    )
}

fn cannon_shot_damage(state: &LoopState, role: &RoleInWorld, row: &Value) -> i64 {
    let data = state.world_data.data();
    let skill = crate::HitSkill::from_row(row, 1, 0, &std::collections::HashMap::new());
    let attacker = crate::attacker_stats(&role.properties, role.row.level);
    let defender = crate::DefenderStats {
        def: 0,
        mdef: 0,
        flee: 0,
        res_cri: 0,
        attributes: Default::default(),
        race: 0,
        element: 0,
        size: 0,
        kind: Default::default(),
    };
    let correction = crate::element_factor(data, skill.element, 1);
    let (damage, _) = crate::strike_damage(
        &attacker,
        skill,
        &defender,
        crate::HitRolls::roll(),
        correction,
    );
    damage
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    use ro3_data::{GameData, WorldData};
    use ro3_db::{Db, DbConfig, NewRole, RoleRow, RoleStore, Spawn};
    use ro3_micro::GateAuthRegistry;
    use ro3_net::{ChannelHandle, Outbound};
    use ro3_proto::phonest::EntityMessage;
    use ro3_proto::romsg::{
        BulletExtraParam, CannonUseSkill, CastSkillReq, NpcInteractionReq, UseInteractActionReq,
        Vec3,
    };
    use tokio::sync::mpsc;

    use crate::war_machines::{
        WartimeToolType, ERROR_NPC_TOO_FAR, ERROR_SKILL_COOLDOWN, ERROR_SKILL_COST_SHORT,
    };
    use crate::{
        power_unit, reconnect, Checkpoint, DeferredGame, PowerSnapshot, RoleInWorld, Session,
        Stage, WorldConfig, WorldMetrics,
    };

    const WAR_SCENE: i64 = 900_001;
    const WAR_INSTANCE: i64 = 77;
    const CANNON_ITEM: i64 = 1_006_001;
    const CANNON_NPC: i64 = 490_0013;
    const CANNON_SKILL: i64 = 490_0701;
    const ENTER_INTERACT: i64 = 490_0005;
    const EXIT_INTERACT: i64 = 490_0002;
    const FIRE_BUTTON: i64 = 2;
    const QUIT_BUTTON: i64 = 3;
    const ENEMY_ROLE: i64 = 201;
    const ENEMY_GUILD: i64 = 888;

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

    fn configs(
        damage_flat: i64,
        npc_hp: i64,
        single_shot_num: i64,
        bullet_num_limit: i64,
    ) -> Value {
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
                    "_iBulletNumLimit": bullet_num_limit,
                    "_iSingleShotNum": single_shot_num,
                    "_iReloadTime": 5000,
                    "_iExitInteractID": EXIT_INTERACT,
                    "_kButtonActionIDs": [FIRE_BUTTON, QUIT_BUTTON],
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
                    "_iBodyRemainTime": 500,
                    "_kAttriScale": []
                },
                "4900014": {
                    "_iID": 4900014,
                    "_iNPCType": 1,
                    "_iLevel": 10,
                    "_iAttribute": 1,
                    "_iBodyRemainTime": 500,
                    "_iElement": 1,
                    "_iCamp": 2,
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
                }
            },
            "GameplayStatusConfig": {
                "2": {"_iStatusType": 2}
            },
            "GameplayStatusButtonConfig": {
                "2": {"_iButtonFuncType": 2, "_iSkill": CANNON_SKILL, "_kAction": []},
                "3": {"_iButtonFuncType": 0, "_kAction": [5004]}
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
                }
            },
            "SkillConfig": {
                "4900701": {
                    "_iID": CANNON_SKILL,
                    "_iCD": 4000,
                    "_iDmgType": 1,
                    "_iSkillHit": 10000,
                    "_kDamageParam1": [10000],
                    "_kDamageParam2": [damage_flat],
                    "_kRange": [500],
                    "_iRelease": 0,
                    "_iAreaHeightRange": 0,
                    "_iTargetMax": 10,
                    "_kLogicData": [0, 0, 4900101, 0, 500],
                    "_kScriptLogic": ""
                }
            },
            "ItemConfig": {
                "1006001": {"_iID": CANNON_ITEM, "_iSubType": 0}
            },
            "AttriMonsterConfig": {
                "1": {"_kAttri": [[101, npc_hp], [102, 500]]}
            },
            "DungeonConfig": {
                "900001": {"_iID": WAR_SCENE, "_iGamePlayType": 18}
            },
            "PublicParamConfig": {
                "SiegeInitItemList": [[CANNON_ITEM, 2]]
            }
        })
    }

    fn write_configs(root: &Path, configs: &Value) {
        let dir = root.join("data/config");
        std::fs::create_dir_all(&dir).unwrap();
        for (name, value) in configs.as_object().unwrap() {
            std::fs::write(
                dir.join(format!("{name}.json")),
                serde_json::to_vec(value).unwrap(),
            )
            .unwrap();
        }
    }

    fn role_world(row: RoleRow, pos: [f32; 3]) -> RoleInWorld {
        let id = row.id;
        RoleInWorld {
            row,
            scene: WAR_SCENE,
            scene_generation: 1,
            instance_id: WAR_INSTANCE,
            pos,
            face: 0.0,
            scene_loading: false,
            scene_loading_deadline_ms: 0,
            scene_recovery_required: false,
            checkpoint: Checkpoint {
                id,
                revision: 0,
                scene: WAR_SCENE,
                pos,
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
            appearance: Default::default(),
            growth: Default::default(),
            task_book: None,
            item_cds: HashMap::new(),
            item_group_cds: HashMap::new(),
            buffs: Vec::new(),
            control: Default::default(),
        }
    }

    fn insert_session(
        state: &mut LoopState,
        session_id: u64,
        row: RoleRow,
        pos: [f32; 3],
    ) -> mpsc::Receiver<Outbound> {
        let (tx, rx) = mpsc::channel(256);
        let channel = ChannelHandle::test_channel(tx);
        let account = row.account.clone();
        let role_id = row.id;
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
                role: Some(role_world(row, pos)),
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
        state
            .scenes
            .entry(WAR_SCENE)
            .or_default()
            .insert(session_id);
        state.aoi.entry(session_id).or_default();
        rx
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
        decode_frame(&frames, msg_id)
    }

    fn decode_frame<T: prost::Message + Default>(frames: &[(u32, Vec<u8>)], msg_id: u32) -> T {
        let (_, body) = frames
            .iter()
            .rev()
            .find(|(id, _)| *id == msg_id)
            .expect("expected response frame");
        T::decode(body.as_slice()).unwrap()
    }

    fn build_local_cannon(
        config: &WarConfig,
        site: &mut MachineSite,
        ctx: &WarRoomContext,
        builder: i64,
        guild_id: i64,
        pos: [f32; 3],
    ) -> i64 {
        let mut guild = GuildWarState::new([builder], [builder]);
        guild.stocked = true;
        guild.stock.insert(CANNON_ITEM, 1);
        assert_eq!(
            guild
                .assign_tool(builder, WartimeToolType::Firearm, 1, builder)
                .result,
            0
        );
        assert_eq!(guild.prepay(config, ctx, builder, CANNON_ITEM).result, 0);
        let actor = ActorState::alive(builder, pos).with_tool(WartimeToolType::Firearm);
        let begin = site.begin_build_cannon(
            config,
            &mut guild,
            ctx,
            actor,
            Some(pos),
            0.0,
            1_000,
            Some(true),
        );
        assert_eq!(begin.result, 0);
        let finish = site.finish_build_cannon(
            config,
            &mut guild,
            ctx,
            Some(actor),
            builder,
            begin.token.unwrap(),
        );
        let uid = finish.raised_uid.unwrap();
        let cannon = site.cannons.get_mut(&uid).unwrap();
        assert_eq!(cannon.guild, guild_id);
        uid
    }

    struct Fixture {
        state: LoopState,
        _root: TestRoot,
        alice_id: i64,
        rxs: [mpsc::Receiver<Outbound>; 4],
        alice_cannon: i64,
        friendly_cannon: i64,
        enemy_cannon: i64,
    }

    async fn fixture(
        damage_flat: i64,
        npc_hp: i64,
        single_shot_num: i64,
        bullet_num_limit: i64,
    ) -> Fixture {
        let root = temp_root("ro3-war-projectiles");
        let configs = configs(damage_flat, npc_hp, single_shot_num, bullet_num_limit);
        write_configs(&root.0, &configs);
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
                account: "war-projectile-alice",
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
                account: "war-projectile-bob",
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
                account: "war-projectile-outsider",
                area: 1,
                name: "Outsider",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn,
            })
            .await
            .unwrap();
        let far = roles
            .create(NewRole {
                account: "war-projectile-far",
                area: 1,
                name: "Far",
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
            data.clone(),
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
        let rxs = [
            insert_session(&mut state, 1, alice.clone(), [0.0, 0.0, 0.0]),
            insert_session(&mut state, 2, bob.clone(), [2.0, 0.0, 0.0]),
            insert_session(&mut state, 3, outsider.clone(), [0.0, 0.0, 0.0]),
            insert_session(&mut state, 4, far.clone(), [500.0, 0.0, 0.0]),
        ];
        state.guild_wartime_store_status(1, &[]).await.unwrap();
        let assigned = state
            .war_machines
            .guild_state_mut(guild_id)
            .unwrap()
            .assign_tool(alice.id, WartimeToolType::Firearm, 1, alice.id);
        assert_eq!(assigned.result, 0);
        let config = WarConfig::from_data(data.data());
        let ctx = WarRoomContext::territory(WAR_INSTANCE, guild_id, 18);
        let enemy_ctx = WarRoomContext::territory(WAR_INSTANCE, ENEMY_GUILD, 18);
        let mut local_site = MachineSite::default();
        let alice_cannon = build_local_cannon(
            &config,
            &mut local_site,
            &ctx,
            alice.id,
            guild_id,
            [0.0, 0.0, 0.0],
        );
        let friendly_cannon = build_local_cannon(
            &config,
            &mut local_site,
            &ctx,
            bob.id,
            guild_id,
            [10.0, 0.0, 4.5],
        );
        let enemy_cannon = build_local_cannon(
            &config,
            &mut local_site,
            &enemy_ctx,
            ENEMY_ROLE,
            ENEMY_GUILD,
            [10.0, 0.0, 0.0],
        );
        let bytes = serde_json::to_vec(&local_site).unwrap();
        WarMachineStore::new(Arc::clone(state.roles.db()))
            .save_room(WAR_INSTANCE, bytes)
            .await
            .unwrap();
        assert!(state.hydrate_war_machine_room(WAR_INSTANCE).await);
        let mut rxs = rxs;
        for rx in &mut rxs {
            let _ = drain_frames(rx);
        }
        Fixture {
            state,
            _root: root,
            alice_id: alice.id,
            rxs,
            alice_cannon,
            friendly_cannon,
            enemy_cannon,
        }
    }

    fn interact_body(cannon_uid: i64, interaction_id: i64) -> Vec<u8> {
        NpcInteractionReq {
            npc_uid: cannon_uid,
            interaction_id: interaction_id as i32,
            ..Default::default()
        }
        .encode_to_vec()
    }

    fn action_body(
        button_id: i64,
        skill_id: Option<i32>,
        bullets: Vec<BulletExtraParam>,
    ) -> Vec<u8> {
        UseInteractActionReq {
            button_id,
            action_params: Default::default(),
            cannon_use_skill: skill_id.map(|skill_id| CannonUseSkill {
                use_skill_param: Some(CastSkillReq {
                    skill_id,
                    target_pos: Some(Vec3 {
                        x: 10.0,
                        y: 0.0,
                        z: 0.0,
                    }),
                    ..Default::default()
                }),
                bullet_extra_param: bullets,
            }),
        }
        .encode_to_vec()
    }

    fn bullet(speed: i32, gravity: f32) -> BulletExtraParam {
        BulletExtraParam {
            gravity,
            speed,
            face_vector3_d: None,
        }
    }

    fn set_player_combat(state: &mut LoopState, session_id: u64, pos: [f32; 3], hp: i64) {
        let role = state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.pos = pos;
        role.hp = hp;
        role.properties = vec![
            crate::AoIProperty {
                idx: i64::from(crate::attr::MAX_HP),
                data: 5_000,
                base_data: 5_000,
            },
            crate::AoIProperty {
                idx: i64::from(crate::attr::HP),
                data: hp,
                base_data: hp,
            },
        ];
    }

    async fn prepare_actor_battle(f: &mut Fixture) -> i64 {
        let outsider_id = f.state.war_projectile_role(3).unwrap().row.id;
        let guild_id = f
            .state
            .guild_store
            .create(
                outsider_id,
                "Enemies".into(),
                1000,
                40,
                0,
                String::new(),
                Vec::new(),
                1_000,
            )
            .await
            .unwrap();
        f.state
            .territory_instances
            .get_mut(&WAR_INSTANCE)
            .unwrap()
            .guild_ids
            .push(guild_id);
        set_player_combat(&mut f.state, 1, [0.0, 0.0, 0.0], 5_000);
        set_player_combat(&mut f.state, 2, [10.0, 0.0, 1.0], 5_000);
        set_player_combat(&mut f.state, 3, [10.0, 0.0, 2.0], 5_000);
        outsider_id
    }

    fn spawn_actor_target(state: &mut LoopState, pos: [f32; 3]) -> i64 {
        let template = ro3_data::MonsterTemplate::resolve(state.world_data.data(), 490_0014)
            .expect("monster template");
        let unit = state.spawn_monster(
            WAR_SCENE,
            WAR_INSTANCE,
            template,
            ro3_data::SpawnPoint {
                id: 1,
                config_id: 490_0014,
                x: pos[0],
                y: pos[1],
                z: pos[2],
                face: 0.0,
            },
            -1,
            0,
        );
        unit.uid
    }

    async fn fire_one(f: &mut Fixture) {
        assert!(f
            .state
            .npc_interact_with_war_machines(1, &interact_body(f.alice_cannon, ENTER_INTERACT))
            .await
            .unwrap());
        let rsp: NpcInteractionRsp = response(&mut f.rxs[0], msg_id::NPC_INTERACTION);
        assert_eq!(rsp.result, 0);
        for rx in &mut f.rxs {
            let _ = drain_frames(rx);
        }
        f.state
            .use_interact_action_at(
                1,
                &action_body(
                    FIRE_BUTTON,
                    Some(CANNON_SKILL as i32),
                    vec![bullet(1000, 0.0)],
                ),
                1_000,
            )
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(&mut f.rxs[0], MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, 0);
        for rx in &mut f.rxs {
            let _ = drain_frames(rx);
        }
    }

    async fn drop_room_table(state: &LoopState) {
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch("DROP TABLE war_machine_room;")?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn restore_room_table(state: &LoopState) {
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS war_machine_room(
                        room_id INTEGER PRIMARY KEY,
                        state BLOB NOT NULL
                    );",
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn cannon_interact_permissions_echo_aoi_and_save_rollback() {
        let mut f = fixture(500, 5000, 2, 2).await;
        let uid = f.alice_cannon;

        // Outsider (no guild) fails closed 6001; the exact 32700 request is echoed.
        assert!(f
            .state
            .npc_interact_with_war_machines(3, &interact_body(uid, ENTER_INTERACT))
            .await
            .unwrap());
        let rsp: NpcInteractionRsp = response(&mut f.rxs[2], msg_id::NPC_INTERACTION);
        assert_eq!(rsp.result, ERROR_TERRITORY_GUILD);
        assert_eq!(rsp.req.unwrap().npc_uid, uid);

        // Guild member who is not the builder fails the pure condition with 806.
        assert!(f
            .state
            .npc_interact_with_war_machines(2, &interact_body(uid, ENTER_INTERACT))
            .await
            .unwrap());
        let rsp: NpcInteractionRsp = response(&mut f.rxs[1], msg_id::NPC_INTERACTION);
        assert_eq!(rsp.result, ERROR_NPC_PARAMETER);
        assert!(
            f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&uid]
                .operator
                .is_none()
        );

        // Too far -> 804.
        f.state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [10.0, 0.0, 0.0];
        assert!(f
            .state
            .npc_interact_with_war_machines(1, &interact_body(uid, ENTER_INTERACT))
            .await
            .unwrap());
        let rsp: NpcInteractionRsp = response(&mut f.rxs[0], msg_id::NPC_INTERACTION);
        assert_eq!(rsp.result, ERROR_NPC_TOO_FAR);
        f.state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [0.0, 0.0, 0.0];

        // Builder enters: 32702 GVGCannon + 32701 to self and nearby AOI, not to far viewer.
        assert!(f
            .state
            .npc_interact_with_war_machines(1, &interact_body(uid, ENTER_INTERACT))
            .await
            .unwrap());
        let alice_frames = drain_frames(&mut f.rxs[0]);
        let rsp: NpcInteractionRsp = decode_frame(&alice_frames, msg_id::NPC_INTERACTION);
        assert_eq!(rsp.result, 0);
        assert_eq!(
            f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&uid].operator,
            Some(f.alice_id)
        );
        let (_, ntf_body) = alice_frames
            .iter()
            .find(|(id, _)| *id == MSG_INTERACT_CHANGE_NTF)
            .expect("32702 interact change");
        let ntf = InteractChangeNtf::decode(ntf_body.as_slice()).unwrap();
        assert_eq!(ntf.uid, f.alice_id);
        let info = ntf.data_info.unwrap();
        assert_eq!(info.e_type, InteractState::GvgCannon as i32);
        assert_eq!(info.enter_cannon_info.unwrap().cannon_u_id, uid);
        let bob_frames = drain_frames(&mut f.rxs[1]);
        assert!(bob_frames
            .iter()
            .any(|(id, _)| *id == MSG_INTERACT_CHANGE_NTF));
        assert!(drain_frames(&mut f.rxs[3])
            .iter()
            .all(|(id, _)| *id != MSG_INTERACT_CHANGE_NTF));
        let stored = WarMachineStore::new(Arc::clone(f.state.roles.db()))
            .load_room(WAR_INSTANCE)
            .await
            .unwrap()
            .unwrap();
        let persisted: Value = serde_json::from_slice(&stored).unwrap();
        assert_eq!(
            persisted["cannons"][uid.to_string()]["operator"].as_i64(),
            Some(f.alice_id)
        );

        // Repeating enter while operating is refused 806.
        assert!(f
            .state
            .npc_interact_with_war_machines(1, &interact_body(uid, ENTER_INTERACT))
            .await
            .unwrap());
        let rsp: NpcInteractionRsp = response(&mut f.rxs[0], msg_id::NPC_INTERACTION);
        assert_eq!(rsp.result, ERROR_NPC_PARAMETER);

        // Wrong exit id refused; correct exit frees the cannon and persists.
        assert!(f
            .state
            .npc_interact_with_war_machines(1, &interact_body(uid, 12345))
            .await
            .unwrap());
        let rsp: NpcInteractionRsp = response(&mut f.rxs[0], msg_id::NPC_INTERACTION);
        assert_eq!(rsp.result, ERROR_NPC_PARAMETER);
        assert!(f
            .state
            .npc_interact_with_war_machines(1, &interact_body(uid, EXIT_INTERACT))
            .await
            .unwrap());
        let rsp: NpcInteractionRsp = response(&mut f.rxs[0], msg_id::NPC_INTERACTION);
        assert_eq!(rsp.result, 0);
        assert!(
            f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&uid]
                .operator
                .is_none()
        );
        let _ = drain_frames(&mut f.rxs[0]);
        let _ = drain_frames(&mut f.rxs[1]);

        // Save failure rolls the operator change back and answers ERROR_UNKNOWN.
        drop_room_table(&f.state).await;
        assert!(f
            .state
            .npc_interact_with_war_machines(1, &interact_body(uid, ENTER_INTERACT))
            .await
            .unwrap());
        let rsp: NpcInteractionRsp = response(&mut f.rxs[0], msg_id::NPC_INTERACTION);
        assert_eq!(rsp.result, crate::ERROR_UNKNOWN);
        assert!(
            f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&uid]
                .operator
                .is_none()
        );
        assert!(drain_frames(&mut f.rxs[0])
            .iter()
            .all(|(id, _)| *id != MSG_INTERACT_CHANGE_NTF));
    }

    #[tokio::test]
    async fn cannon_action_permissions_cooldown_ammo_and_save_rollback() {
        let mut f = fixture(500, 5000, 2, 2).await;
        let uid = f.alice_cannon;
        assert!(f
            .state
            .npc_interact_with_war_machines(1, &interact_body(uid, ENTER_INTERACT))
            .await
            .unwrap());
        let rsp: NpcInteractionRsp = response(&mut f.rxs[0], msg_id::NPC_INTERACTION);
        assert_eq!(rsp.result, 0);
        for rx in &mut f.rxs {
            let _ = drain_frames(rx);
        }

        // Non-operator member -> 806; outsider -> 6001.
        f.state
            .use_interact_action_at(
                2,
                &action_body(
                    FIRE_BUTTON,
                    Some(CANNON_SKILL as i32),
                    vec![bullet(1000, 0.0)],
                ),
                1_000,
            )
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(&mut f.rxs[1], MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, ERROR_NPC_PARAMETER);
        f.state
            .use_interact_action_at(
                3,
                &action_body(
                    FIRE_BUTTON,
                    Some(CANNON_SKILL as i32),
                    vec![bullet(1000, 0.0)],
                ),
                1_000,
            )
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(&mut f.rxs[2], MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, ERROR_TERRITORY_GUILD);

        // Wrong button/skill/volley sizes are rejected without cost.
        for body in [
            action_body(FIRE_BUTTON, None, Vec::new()),
            action_body(FIRE_BUTTON, Some(123), vec![bullet(1000, 0.0)]),
            action_body(FIRE_BUTTON, Some(CANNON_SKILL as i32), Vec::new()),
            action_body(
                FIRE_BUTTON,
                Some(CANNON_SKILL as i32),
                vec![bullet(1000, 0.0), bullet(1000, 0.0), bullet(1000, 0.0)],
            ),
        ] {
            f.state
                .use_interact_action_at(1, &body, 1_000)
                .await
                .unwrap();
            let rsp: UseInteractActionRes = response(&mut f.rxs[0], MSG_USE_INTERACT_ACTION);
            assert_eq!(rsp.result, ERROR_NPC_PARAMETER);
        }
        // Non-zero gravity is the closed full-ballistics branch: 806, no ammo/cd spent.
        f.state
            .use_interact_action_at(
                1,
                &action_body(
                    FIRE_BUTTON,
                    Some(CANNON_SKILL as i32),
                    vec![bullet(1000, 9.8)],
                ),
                1_000,
            )
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(&mut f.rxs[0], MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, ERROR_NPC_PARAMETER);
        {
            let cannon = &f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&uid];
            assert_eq!((cannon.bullets, cannon.ready_ms), (2, 0));
        }
        assert_eq!(f.state.war_projectiles.pending_count(WAR_INSTANCE), 0);

        // Valid 2-bullet volley: one ammo spent, cd max(4000, 5000)=5000, two projectiles.
        f.state
            .use_interact_action_at(
                1,
                &action_body(
                    FIRE_BUTTON,
                    Some(CANNON_SKILL as i32),
                    vec![bullet(1000, 0.0), bullet(1000, 0.0)],
                ),
                1_000,
            )
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(&mut f.rxs[0], MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, 0);
        {
            let cannon = &f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&uid];
            assert_eq!(cannon.bullets, 1);
            assert_eq!(cannon.cd_start_ms, 1_000);
            assert_eq!(cannon.ready_ms, 6_000);
        }
        assert_eq!(f.state.war_projectiles.pending_count(WAR_INSTANCE), 2);
        let stored = WarMachineStore::new(Arc::clone(f.state.roles.db()))
            .load_room(WAR_INSTANCE)
            .await
            .unwrap()
            .unwrap();
        let persisted: Value = serde_json::from_slice(&stored).unwrap();
        assert_eq!(
            persisted["cannons"][uid.to_string()]["bullets"].as_i64(),
            Some(1)
        );
        assert_eq!(
            persisted["cannons"][uid.to_string()]["ready_ms"].as_i64(),
            Some(6_000)
        );

        // Cooldown boundary and last bullet.
        f.state
            .use_interact_action_at(
                1,
                &action_body(
                    FIRE_BUTTON,
                    Some(CANNON_SKILL as i32),
                    vec![bullet(1000, 0.0)],
                ),
                5_999,
            )
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(&mut f.rxs[0], MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, ERROR_SKILL_COOLDOWN);
        assert_eq!(f.state.war_projectiles.pending_count(WAR_INSTANCE), 2);
        f.state
            .use_interact_action_at(
                1,
                &action_body(
                    FIRE_BUTTON,
                    Some(CANNON_SKILL as i32),
                    vec![bullet(1000, 0.0)],
                ),
                6_000,
            )
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(&mut f.rxs[0], MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, 0);
        assert_eq!(f.state.war_projectiles.pending_count(WAR_INSTANCE), 3);
        f.state
            .use_interact_action_at(
                1,
                &action_body(
                    FIRE_BUTTON,
                    Some(CANNON_SKILL as i32),
                    vec![bullet(1000, 0.0)],
                ),
                11_000,
            )
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(&mut f.rxs[0], MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, ERROR_SKILL_COST_SHORT);
        assert_eq!(f.state.war_projectiles.pending_count(WAR_INSTANCE), 3);

        // Settled territory instance fails closed before touching the cannon.
        f.state
            .territory_instances
            .get_mut(&WAR_INSTANCE)
            .unwrap()
            .settled = true;
        f.state
            .use_interact_action_at(
                1,
                &action_body(
                    FIRE_BUTTON,
                    Some(CANNON_SKILL as i32),
                    vec![bullet(1000, 0.0)],
                ),
                20_000,
            )
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(&mut f.rxs[0], MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, ERROR_FEATURE_UNAVAILABLE);
        f.state
            .territory_instances
            .get_mut(&WAR_INSTANCE)
            .unwrap()
            .settled = false;

        // Quit button leaves without a skill payload.
        f.state
            .use_interact_action_at(1, &action_body(QUIT_BUTTON, None, Vec::new()), 12_000)
            .await
            .unwrap();
        let frames = drain_frames(&mut f.rxs[0]);
        let rsp: UseInteractActionRes = decode_frame(&frames, MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, 0);
        assert!(
            f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&uid]
                .operator
                .is_none()
        );
        let (_, left_body) = frames
            .iter()
            .rev()
            .find(|(id, _)| *id == MSG_INTERACT_CHANGE_NTF)
            .unwrap();
        let left = InteractChangeNtf::decode(left_body.as_slice()).unwrap();
        assert_eq!(left.data_info.unwrap().e_type, InteractState::Idle as i32);

        // Save failure rolls the action back: ammo/cd unchanged, no projectiles added.
        assert!(f
            .state
            .npc_interact_with_war_machines(1, &interact_body(uid, ENTER_INTERACT))
            .await
            .unwrap());
        let rsp: NpcInteractionRsp = response(&mut f.rxs[0], msg_id::NPC_INTERACTION);
        assert_eq!(rsp.result, 0);
        {
            let site = f.state.war_machines.site_mut(WAR_INSTANCE).unwrap();
            let cannon = site.cannons.get_mut(&uid).unwrap();
            cannon.bullets = 2;
            cannon.ready_ms = 0;
            cannon.cd_start_ms = 0;
        }
        for rx in &mut f.rxs {
            let _ = drain_frames(rx);
        }
        let pending_before = f.state.war_projectiles.pending_count(WAR_INSTANCE);
        drop_room_table(&f.state).await;
        f.state
            .use_interact_action_at(
                1,
                &action_body(
                    FIRE_BUTTON,
                    Some(CANNON_SKILL as i32),
                    vec![bullet(1000, 0.0)],
                ),
                20_000,
            )
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(&mut f.rxs[0], MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, crate::ERROR_UNKNOWN);
        {
            let cannon = &f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&uid];
            assert_eq!(
                (cannon.bullets, cannon.ready_ms, cannon.cd_start_ms),
                (2, 0, 0)
            );
        }
        assert_eq!(
            f.state.war_projectiles.pending_count(WAR_INSTANCE),
            pending_before
        );
    }

    #[tokio::test]
    async fn projectile_flight_hit_friendly_fire_stats_and_aoi() {
        let mut f = fixture(3000, 5000, 2, 2).await;
        let uid = f.alice_cannon;
        let enemy = f.enemy_cannon;
        let friendly = f.friendly_cannon;
        assert!(f
            .state
            .npc_interact_with_war_machines(1, &interact_body(uid, ENTER_INTERACT))
            .await
            .unwrap());
        let rsp: NpcInteractionRsp = response(&mut f.rxs[0], msg_id::NPC_INTERACTION);
        assert_eq!(rsp.result, 0);
        for rx in &mut f.rxs {
            let _ = drain_frames(rx);
        }

        // AOI helpers expose the standing machines and a machine entity snapshot.
        let alice_role = f.state.war_projectile_role(1).unwrap();
        let candidates = f.state.war_machine_aoi_candidates(&alice_role);
        assert_eq!(candidates.len(), 3);
        assert!(candidates
            .iter()
            .any(|candidate| candidate.entity == aoi::Entity::Npc(enemy)));
        let entity = f
            .state
            .war_machine_aoi_entity(WAR_INSTANCE, enemy, 1_000)
            .unwrap();
        assert_eq!(entity.uuid, enemy as u64);
        assert_eq!(entity.entity_template_id, CANNON_NPC as u64);
        assert_eq!(entity.entity_camp, 1);

        // Fire one bullet at the shared landing point (enemy + friendly inside 5 m).
        f.state
            .use_interact_action_at(
                1,
                &action_body(
                    FIRE_BUTTON,
                    Some(CANNON_SKILL as i32),
                    vec![bullet(1000, 0.0)],
                ),
                1_000,
            )
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(&mut f.rxs[0], MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, 0);
        assert_eq!(f.state.war_projectiles.pending_count(WAR_INSTANCE), 1);
        for rx in &mut f.rxs {
            let _ = drain_frames(rx);
        }

        // Before landing time: no damage, stats, or AOI packet.
        f.state.tick_war_projectiles_at(1_999).await;
        assert_eq!(f.state.war_projectiles.pending_count(WAR_INSTANCE), 1);
        assert_eq!(
            f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&enemy].hp,
            5000
        );
        assert_eq!(
            f.state
                .war_projectiles
                .machinery_stats(WAR_INSTANCE, f.alice_id),
            MachineryStats::default()
        );
        for rx in &mut f.rxs {
            assert!(drain_frames(rx).is_empty());
        }

        // Landing: enemy is damaged, friendly cannon is untouched, stats + AOI emitted.
        f.state.tick_war_projectiles_at(2_000).await;
        assert_eq!(f.state.war_projectiles.pending_count(WAR_INSTANCE), 0);
        let enemy_hp = f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&enemy].hp;
        let friendly_hp = f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&friendly].hp;
        assert!(enemy_hp > 0 && enemy_hp < 5000, "enemy hp {enemy_hp}");
        assert_eq!(
            friendly_hp, 5000,
            "same-guild cannon must not take friendly fire"
        );
        let first_damage = 5000 - enemy_hp;
        let stats = f
            .state
            .war_projectiles
            .machinery_stats(WAR_INSTANCE, f.alice_id);
        assert_eq!(stats.damage, first_damage);
        assert_eq!(stats.destroyed, 0);
        let extra = f.state.machinery_statistics_extra(WAR_INSTANCE, f.alice_id);
        assert_eq!(extra.get(&STAT_MACHINERY_DAMAGE), Some(&first_damage));
        assert_eq!(extra.get(&STAT_DESTROY_MACHINERY), Some(&0));

        let alice_frames = drain_frames(&mut f.rxs[0]);
        let (_, hit_body) = alice_frames
            .iter()
            .find(|(id, _)| *id == msg_id::SKILL_HIT)
            .expect("SKILL_HIT broadcast to AOI viewer");
        let hit = SkillHitInfo::decode(hit_body.as_slice()).unwrap();
        assert_eq!(
            hit.dsts.iter().map(|hit| hit.dst_id).collect::<Vec<_>>(),
            vec![enemy]
        );
        assert!(alice_frames
            .iter()
            .any(|(id, body)| *id == msg_id::AOI_ATTR_CHANGE
                && AoiAttrChange::decode(body.as_slice()).unwrap().entity_uuid == enemy as u64));
        let bob_frames = drain_frames(&mut f.rxs[1]);
        assert!(bob_frames.iter().any(|(id, _)| *id == msg_id::SKILL_HIT));
        assert!(
            drain_frames(&mut f.rxs[3]).is_empty(),
            "far viewer outside AOI"
        );

        // Second shot destroys the enemy; DestroyMachinery 1021002 increments once.
        f.state
            .use_interact_action_at(
                1,
                &action_body(
                    FIRE_BUTTON,
                    Some(CANNON_SKILL as i32),
                    vec![bullet(1000, 0.0)],
                ),
                6_000,
            )
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(&mut f.rxs[0], MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, 0);
        f.state.tick_war_projectiles_at(6_999).await;
        assert!(!f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&enemy].removed);
        f.state.tick_war_projectiles_at(7_000).await;
        let enemy_after = &f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&enemy];
        assert_eq!(enemy_after.hp, 0);
        assert!(enemy_after.removed);
        assert_eq!(
            f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&friendly].hp,
            5000
        );
        let stats = f
            .state
            .war_projectiles
            .machinery_stats(WAR_INSTANCE, f.alice_id);
        assert_eq!(stats.destroyed, 1);
        assert!(stats.damage > first_damage);
        assert_eq!(
            f.state
                .machinery_statistics_extra(WAR_INSTANCE, f.alice_id)
                .get(&STAT_DESTROY_MACHINERY),
            Some(&1)
        );
        let frames = drain_frames(&mut f.rxs[0]);
        assert!(frames.iter().any(|(id, _)| *id == msg_id::SKILL_HIT));
        assert!(frames.iter().any(|(id, body)| {
            *id == msg_id::ENTITY_BASE_CHANGE
                && EntityBase::decode(body.as_slice()).unwrap().uuid == enemy as u64
        }));
        let wreck = f
            .state
            .war_machine_aoi_entity(WAR_INSTANCE, enemy, 7_000)
            .expect("destroyed machine remains as a corpse until its timer expires");
        assert_eq!(wreck.state, EntityState::Dead as i32);
        assert!(drain_frames(&mut f.rxs[3]).is_empty());
    }

    #[tokio::test]
    async fn projectile_landing_save_failure_rolls_back_and_context_fails_closed() {
        let mut f = fixture(3000, 5000, 2, 2).await;
        let uid = f.alice_cannon;
        let enemy = f.enemy_cannon;
        assert!(f
            .state
            .npc_interact_with_war_machines(1, &interact_body(uid, ENTER_INTERACT))
            .await
            .unwrap());
        let rsp: NpcInteractionRsp = response(&mut f.rxs[0], msg_id::NPC_INTERACTION);
        assert_eq!(rsp.result, 0);
        for rx in &mut f.rxs {
            let _ = drain_frames(rx);
        }
        f.state
            .use_interact_action_at(
                1,
                &action_body(
                    FIRE_BUTTON,
                    Some(CANNON_SKILL as i32),
                    vec![bullet(1000, 0.0)],
                ),
                1_000,
            )
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(&mut f.rxs[0], MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, 0);
        for rx in &mut f.rxs {
            let _ = drain_frames(rx);
        }

        // Room save failure at landing rolls back HP/stats and keeps the projectile pending.
        drop_room_table(&f.state).await;
        f.state.tick_war_projectiles_at(2_000).await;
        assert_eq!(f.state.war_projectiles.pending_count(WAR_INSTANCE), 1);
        assert_eq!(
            f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&enemy].hp,
            5000
        );
        assert_eq!(
            f.state
                .war_projectiles
                .machinery_stats(WAR_INSTANCE, f.alice_id),
            MachineryStats::default()
        );
        assert!(drain_frames(&mut f.rxs[0]).is_empty());

        // Restoring persistence lets the retried landing commit normally.
        restore_room_table(&f.state).await;
        f.state.tick_war_projectiles_at(2_000).await;
        assert_eq!(f.state.war_projectiles.pending_count(WAR_INSTANCE), 0);
        let hp = f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&enemy].hp;
        assert!(hp > 0 && hp < 5000);
        assert_eq!(
            f.state
                .war_projectiles
                .machinery_stats(WAR_INSTANCE, f.alice_id)
                .damage,
            5000 - hp
        );
        let _ = drain_frames(&mut f.rxs[0]);

        // A second shot landing after the battle settled is dropped without damage/stats.
        f.state
            .use_interact_action_at(
                1,
                &action_body(
                    FIRE_BUTTON,
                    Some(CANNON_SKILL as i32),
                    vec![bullet(1000, 0.0)],
                ),
                6_000,
            )
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(&mut f.rxs[0], MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, 0);
        for rx in &mut f.rxs {
            let _ = drain_frames(rx);
        }
        let stats_before = f
            .state
            .war_projectiles
            .machinery_stats(WAR_INSTANCE, f.alice_id);
        f.state
            .territory_instances
            .get_mut(&WAR_INSTANCE)
            .unwrap()
            .settled = true;
        f.state.tick_war_projectiles_at(7_000).await;
        assert_eq!(f.state.war_projectiles.pending_count(WAR_INSTANCE), 0);
        assert_eq!(
            f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&enemy].hp,
            hp
        );
        assert_eq!(
            f.state
                .war_projectiles
                .machinery_stats(WAR_INSTANCE, f.alice_id),
            stats_before
        );
        assert!(drain_frames(&mut f.rxs[0]).is_empty());

        // Room cleanup drops pending projectiles and room stats.
        f.state.war_projectiles.remove_room(WAR_INSTANCE);
        assert_eq!(f.state.war_projectiles.pending_count(WAR_INSTANCE), 0);
        assert_eq!(
            f.state
                .war_projectiles
                .machinery_stats(WAR_INSTANCE, f.alice_id),
            MachineryStats::default()
        );
    }

    #[tokio::test]
    async fn projectile_hits_enemy_players_and_monsters_but_not_friendly_players() {
        let mut f = fixture(3_000, 5_000, 2, 2).await;
        let enemy_id = prepare_actor_battle(&mut f).await;
        let monster = spawn_actor_target(&mut f.state, [11.0, 0.0, 0.0]);
        fire_one(&mut f).await;
        f.state.tick_war_projectiles_at(2_000).await;

        let bob = f.state.war_projectile_role(2).unwrap();
        let enemy = f.state.war_projectile_role(3).unwrap();
        assert_eq!(
            bob.hp, 5_000,
            "same-guild player must not take friendly fire"
        );
        assert!(enemy.hp > 0 && enemy.hp < 5_000, "enemy hp {}", enemy.hp);
        let monster_hp = f.state.monsters[&monster].hp;
        assert!(
            monster_hp > 0 && monster_hp < 5_000,
            "monster hp {monster_hp}"
        );
        assert_eq!(f.state.war_projectile_role(1).unwrap().hp, 5_000);
        let territory = &f.state.territory_instances[&WAR_INSTANCE];
        assert_eq!(territory.role_stats[&enemy_id].taken, 5_000 - enemy.hp);
        assert_eq!(
            territory.role_stats[&f.alice_id].damage,
            (5_000 - enemy.hp) + (5_000 - monster_hp)
        );
        assert!(!territory.role_stats.contains_key(&bob.row.id));

        // 1021003 counts only opposing machinery, never player/monster damage.
        let stats = f
            .state
            .war_projectiles
            .machinery_stats(WAR_INSTANCE, f.alice_id);
        assert_eq!(stats.destroyed, 0);
        assert!(stats.damage > 0);
        assert_eq!(
            f.state.machinery_statistics_extra(WAR_INSTANCE, f.alice_id)[&STAT_DESTROY_MACHINERY],
            0
        );
        let frames = drain_frames(&mut f.rxs[0]);
        let hit = decode_frame::<SkillHitInfo>(&frames, msg_id::SKILL_HIT);
        let targets = hit.dsts.iter().map(|hit| hit.dst_id).collect::<Vec<_>>();
        assert!(targets.contains(&enemy_id));
        assert!(targets.contains(&monster));
        assert!(!targets.contains(&bob.row.id));
    }

    #[tokio::test]
    async fn projectile_actor_deaths_update_combat_and_territory_state() {
        let mut f = fixture(3_000, 5_000, 2, 2).await;
        let enemy_id = prepare_actor_battle(&mut f).await;
        set_player_combat(&mut f.state, 3, [10.0, 0.0, 2.0], 1);
        let monster = spawn_actor_target(&mut f.state, [11.0, 0.0, 0.0]);
        f.state.monsters.get_mut(&monster).unwrap().hp = 1;
        fire_one(&mut f).await;
        f.state.tick_war_projectiles_at(2_000).await;

        let enemy = f.state.war_projectile_role(3).unwrap();
        assert_eq!(enemy.hp, 0);
        assert!(enemy.dead);
        assert_eq!(enemy.revive_deadline_ms, 32_000);
        assert_eq!(
            f.state.territory_instances[&WAR_INSTANCE].role_stats[&enemy_id].deaths,
            1
        );
        assert!(matches!(
            f.state.monsters[&monster].life,
            crate::MonsterLife::Dead { .. }
        ));
        assert_eq!(f.state.pending_kill_rewards.len(), 1);
        assert_eq!(f.state.pending_kill_rewards[0].monster_uid, monster);
        let frames = drain_frames(&mut f.rxs[2]);
        let hit = decode_frame::<SkillHitInfo>(&frames, msg_id::SKILL_HIT);
        assert!(hit
            .dsts
            .iter()
            .any(|hit| hit.dst_id == enemy_id && hit.is_dead));
    }

    #[tokio::test]
    async fn destroyed_machine_wreck_expires_and_is_cleaned_up() {
        let mut f = fixture(10_000, 5_000, 2, 2).await;
        fire_one(&mut f).await;
        f.state.tick_war_projectiles_at(2_000).await;
        assert!(f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&f.enemy_cannon].removed);
        assert_eq!(f.state.war_projectiles.wreck_count(WAR_INSTANCE), 1);
        let stats = f
            .state
            .war_projectiles
            .machinery_stats(WAR_INSTANCE, f.alice_id);
        assert_eq!(stats.damage, 5_000, "overkill is not machinery damage");
        assert_eq!(stats.destroyed, 1);
        let wreck = f
            .state
            .war_machine_aoi_entity(WAR_INSTANCE, f.enemy_cannon, 2_000)
            .unwrap();
        assert_eq!(wreck.state, EntityState::Dead as i32);
        f.state.tick_war_projectiles_at(2_499).await;
        assert!(f
            .state
            .war_machines
            .site(WAR_INSTANCE)
            .unwrap()
            .cannons
            .contains_key(&f.enemy_cannon));
        f.state.tick_war_projectiles_at(2_500).await;
        assert!(!f
            .state
            .war_machines
            .site(WAR_INSTANCE)
            .unwrap()
            .cannons
            .contains_key(&f.enemy_cannon));
        assert_eq!(f.state.war_projectiles.wreck_count(WAR_INSTANCE), 0);
        assert!(f
            .state
            .war_machine_aoi_entity(WAR_INSTANCE, f.enemy_cannon, 2_500)
            .is_none());
        assert_eq!(
            f.state
                .war_projectiles
                .machinery_stats(WAR_INSTANCE, f.alice_id)
                .destroyed,
            1
        );
    }

    #[tokio::test]
    async fn actor_and_machine_landing_batch_rolls_back_then_retries_once() {
        let mut f = fixture(3_000, 5_000, 2, 2).await;
        let enemy_id = prepare_actor_battle(&mut f).await;
        let monster = spawn_actor_target(&mut f.state, [11.0, 0.0, 0.0]);
        fire_one(&mut f).await;
        // Add a second due projectile so retry must cover the whole room batch.
        f.state
            .use_interact_action_at(
                1,
                &action_body(
                    FIRE_BUTTON,
                    Some(CANNON_SKILL as i32),
                    vec![bullet(1000, 0.0)],
                ),
                6_000,
            )
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(&mut f.rxs[0], MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, 0);
        drain_frames(&mut f.rxs[2]);
        drop_room_table(&f.state).await;
        f.state.tick_war_projectiles_at(7_000).await;
        assert_eq!(f.state.war_projectiles.pending_count(WAR_INSTANCE), 2);
        assert_eq!(f.state.war_projectile_role(3).unwrap().hp, 5_000);
        assert_eq!(f.state.monsters[&monster].hp, 5_000);
        assert_eq!(
            f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&f.enemy_cannon].hp,
            5_000
        );
        assert_eq!(f.state.war_projectiles.wreck_count(WAR_INSTANCE), 0);
        assert!(f.state.territory_instances[&WAR_INSTANCE]
            .role_stats
            .is_empty());
        assert!(f.state.pending_kill_rewards.is_empty());
        assert!(drain_frames(&mut f.rxs[0]).is_empty());
        assert!(drain_frames(&mut f.rxs[2]).is_empty());

        restore_room_table(&f.state).await;
        f.state.tick_war_projectiles_at(7_000).await;
        assert_eq!(f.state.war_projectiles.pending_count(WAR_INSTANCE), 0);
        assert!(f.state.war_projectile_role(3).unwrap().hp < 5_000);
        assert!(f.state.monsters[&monster].hp < 5_000);
        assert!(
            f.state.war_machines.site(WAR_INSTANCE).unwrap().cannons[&f.enemy_cannon].hp < 5_000
        );
        assert!(f.state.territory_instances[&WAR_INSTANCE].role_stats[&enemy_id].taken > 0);
        assert!(
            f.state
                .war_projectiles
                .machinery_stats(WAR_INSTANCE, f.alice_id)
                .damage
                > 0
        );
    }

    #[tokio::test]
    async fn corrupt_room_snapshot_fails_closed_for_32700_and_32703() {
        let mut f = fixture(500, 5000, 2, 2).await;
        let uid = f.alice_cannon;
        // Drop the in-memory site and replace the persisted room with corrupt bytes.
        f.state.war_machines = Default::default();
        WarMachineStore::new(Arc::clone(f.state.roles.db()))
            .save_room(WAR_INSTANCE, b"{broken".to_vec())
            .await
            .unwrap();
        assert!(f
            .state
            .npc_interact_with_war_machines(1, &interact_body(uid, ENTER_INTERACT))
            .await
            .unwrap());
        let rsp: NpcInteractionRsp = response(&mut f.rxs[0], msg_id::NPC_INTERACTION);
        assert_eq!(rsp.result, crate::ERROR_UNKNOWN);
        assert_eq!(rsp.req.unwrap().npc_uid, uid);

        f.state
            .use_interact_action_at(
                1,
                &action_body(
                    FIRE_BUTTON,
                    Some(CANNON_SKILL as i32),
                    vec![bullet(1000, 0.0)],
                ),
                1_000,
            )
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(&mut f.rxs[0], MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, crate::ERROR_UNKNOWN);
    }
}
