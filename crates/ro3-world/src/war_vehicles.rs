//! Territory-war vehicle runtime adapters (`GuildWartimeService.WarVehicles.cs` and
//! `WarMachineService.VehicleSeats.cs`).
//!
//! This module only translates wire messages into the existing `MachineSite` /
//! `GuildWarState` pure model in [`crate::war_machines`] and persists/rolls back the
//! existing war-machine runtime. It does not change the pure rules and does not invent
//! extra commands:
//!
//! - 32281 `GuildVehicleUseReq`: consume one vehicle/repair item from the guild warehouse.
//! - 32700 `NpcInteractionReq`: board/leave a standing vehicle through its seat/exit action.
//! - 32708 `ChangeVehicleSeatReq`: move the rider to another free 0-based seat.
//! - 32703 `UseInteractActionReq`: vehicle QuitStatus button.
//! - 31074 `SyncVehicleReq`: driver vehicle face / gunner seat `fire_dir`.
//!
//! Missing guild/territory/room/config context fails closed. Every mutation writes the
//! existing `WarMachineStore` rows atomically and leaves both memory and SQLite untouched
//! when validation, encoding or the store write fails. Vehicle/repair state stays in the
//! existing `war_machines::WarMachineRuntime`; cleanup keeps using `remove_room` /
//! `delete_guild_war_machines`.
//!
//! Not modeled here: AOI spawn/turn broadcasts, projectile/hit statistics, wrecks, and the
//! client-side grounding of the raised vehicle point.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock, Weak};

use prost::Message;
use ro3_data::int;
use ro3_db::{Db, WarMachineStore};
use ro3_proto::romsg::{
    Change3CNtf, ChangeVehicleSeatReq, ChangeVehicleSeatRes, GuildVehicleUseReq,
    GuildVehicleUseRsp, NpcInteractionReq, NpcInteractionRsp, SyncVehicleReq, UseInteractActionReq,
    UseInteractActionRes,
};
use serde::{Deserialize, Serialize};

use crate::war_machines::{
    ActorState, BuildJob, GuildWarState, MachineSite, VehicleChange, VehicleFaceSync, WarConfig,
    WarRoomContext, ERROR_FEATURE_UNAVAILABLE, ERROR_PARAMETER, ERROR_TERRITORY_GUILD,
};
use crate::LoopState;

/// `MG_Define.proto`: TT_GUILD_VEHICLE_USE (32281).
pub const MSG_GUILD_VEHICLE_USE: u32 = 32281;
/// `MG_Define.proto`: TT_USE_INTERACT_ACTION (32703).
pub const MSG_USE_INTERACT_ACTION: u32 = 32703;
/// `MG_Define.proto`: TT_CHANGE_3C_NTF (32704).
pub const MSG_CHANGE_3C_NTF: u32 = 32704;
/// `MG_Define.proto`: TT_CHANGE_VEHICLE_SEAT (32708).
pub const MSG_CHANGE_VEHICLE_SEAT: u32 = 32708;
/// `MG_Define.proto`: TT_SYNC_VEHICLE_REQ (31074).
pub const MSG_SYNC_VEHICLE_REQ: u32 = 31074;

const VEHICLE_TICK_MS: u64 = 1_000;

type VehicleOrientationKey = (usize, i64);
type VehicleOrientationDirty = parking_lot::Mutex<HashMap<VehicleOrientationKey, Weak<Db>>>;

/// Orientation packets update memory immediately and are coalesced into the once-per-second
/// vehicle tick. Keying by DB identity keeps independent LoopState fixtures isolated.
static VEHICLE_ORIENTATION_DIRTY: OnceLock<VehicleOrientationDirty> = OnceLock::new();

fn vehicle_orientation_key(db: &Arc<Db>, room_id: i64) -> VehicleOrientationKey {
    (Arc::as_ptr(db) as usize, room_id)
}

fn mark_vehicle_orientation_dirty(db: &Arc<Db>, room_id: i64) {
    let mut dirty = VEHICLE_ORIENTATION_DIRTY
        .get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
        .lock();
    dirty.retain(|_, owner| owner.strong_count() > 0);
    dirty.insert(vehicle_orientation_key(db, room_id), Arc::downgrade(db));
}

fn clear_vehicle_orientation_dirty(db: &Arc<Db>, room_id: i64) {
    VEHICLE_ORIENTATION_DIRTY
        .get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
        .lock()
        .remove(&vehicle_orientation_key(db, room_id));
}

fn vehicle_orientation_dirty(db: &Arc<Db>, room_id: i64) -> bool {
    let mut dirty = VEHICLE_ORIENTATION_DIRTY
        .get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
        .lock();
    let key = vehicle_orientation_key(db, room_id);
    let current = Arc::downgrade(db);
    match dirty.get(&key) {
        Some(owner) if owner.ptr_eq(&current) => true,
        Some(_) => {
            dirty.remove(&key);
            false
        }
        None => false,
    }
}

fn prune_vehicle_orientation_dirty() {
    if let Some(dirty) = VEHICLE_ORIENTATION_DIRTY.get() {
        dirty.lock().retain(|_, owner| owner.strong_count() > 0);
    }
}

/// Existing local persisted guild layout (`PersistedGuildWarState` in `war_machines.rs`).
/// Only used to preserve fields that the pure `GuildWarState` model keeps private
/// (`next_build_token` / `build_rooms`) when saving a vehicle mutation.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedVehicleGuild {
    members: std::collections::BTreeSet<i64>,
    managers: std::collections::BTreeSet<i64>,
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

impl LoopState {
    fn vehicle_session_role(&self, session_id: u64) -> Option<crate::RoleInWorld> {
        self.sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
    }

    /// Guild id for a role that is a persisted member, or the same refusal codes as the
    /// existing war-machine adapter (`6001` non-member / no guild, `24` store failure).
    async fn vehicle_member_guild(&self, role_id: i64) -> Result<i64, i32> {
        let (guild, _member) = match self.guild_store.for_role(role_id).await {
            Ok(Some(found)) => found,
            Ok(None) => return Err(ERROR_TERRITORY_GUILD),
            Err(_) => return Err(crate::ERROR_UNKNOWN),
        };
        let members = self
            .guild_store
            .members(guild.id)
            .await
            .map_err(|_| crate::ERROR_UNKNOWN)?;
        if !members.iter().any(|member| member.role_id == role_id) {
            return Err(ERROR_TERRITORY_GUILD);
        }
        Ok(guild.id)
    }

    /// Sync the guild roster/slots through the existing war-machine adapter path without
    /// emitting the extra 32273 status snapshot. Used when vehicle rules need the live
    /// `GuildWarState` (tool slot permission and `vehicle_of`).
    async fn sync_vehicle_guild(&mut self, session_id: u64, role_id: i64) -> Result<i64, i32> {
        let guild_id = self.vehicle_member_guild(role_id).await?;
        self.guild_store
            .rights(guild_id)
            .await
            .map_err(|_| crate::ERROR_UNKNOWN)?;
        let was_live = self.live_transports.remove(&session_id);
        let _ = self.guild_wartime_store_status(session_id, &[]).await;
        if was_live {
            self.live_transports.insert(session_id);
        }
        if self.war_machines.guild_state(guild_id).is_none() {
            return Err(crate::ERROR_UNKNOWN);
        }
        Ok(guild_id)
    }

    /// Same territory context rule as `war_machines::war_machine_context`.
    fn vehicle_context(&self, role: &crate::RoleInWorld, guild_id: i64) -> Option<WarRoomContext> {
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

    fn vehicle_actor(role: &crate::RoleInWorld, guild_state: &GuildWarState) -> ActorState {
        ActorState {
            role_id: role.row.id,
            pos: role.pos,
            face: role.face,
            alive: !role.dead,
            scene_loading: role.scene_loading,
            tool_type: guild_state.tool_of(role.row.id),
        }
    }

    /// Load a room snapshot into `war_machines::WarMachineRuntime` when it is not cached.
    /// `Ok(None)` means the room has no persisted row yet (empty site); `Err` means the
    /// stored row is corrupt or unreadable and the caller must fail closed.
    async fn load_vehicle_site(&mut self, room_id: i64) -> Result<Option<MachineSite>, ()> {
        if self.war_machines.site(room_id).is_none()
            && !self.hydrate_war_machine_room(room_id).await
        {
            return Err(());
        }
        Ok(self.war_machines.site(room_id).cloned())
    }

    async fn save_vehicle_room(&self, room_id: i64, site: &MachineSite) -> Result<(), ()> {
        let blob = serde_json::to_vec(site).map_err(|_| ())?;
        WarMachineStore::new(Arc::clone(self.roles.db()))
            .save_room(room_id, blob)
            .await
            .map_err(|_| ())?;
        clear_vehicle_orientation_dirty(self.roles.db(), room_id);
        Ok(())
    }

    /// Rebuild the existing guild blob with the pure state's public fields while preserving
    /// the private build token and build-room links from the validated stored snapshot.
    async fn save_vehicle_guild_and_room(
        &self,
        guild_id: i64,
        guild_state: &GuildWarState,
        room: Option<(i64, &MachineSite)>,
    ) -> Result<(), ()> {
        let store = WarMachineStore::new(Arc::clone(self.roles.db()));
        let Some(existing) = store.load_guild(guild_id).await.map_err(|_| ())? else {
            return Err(());
        };
        let mut snapshot: PersistedVehicleGuild =
            serde_json::from_slice(&existing).map_err(|_| ())?;
        snapshot.members = guild_state.members.clone();
        snapshot.managers = guild_state.managers.clone();
        snapshot.slots = guild_state
            .slots
            .iter()
            .map(|(tool_type, slots)| (tool_type.as_i32(), slots.clone()))
            .collect();
        snapshot.stocked = guild_state.stocked;
        snapshot.stock = guild_state.stock.clone();
        snapshot.prepay = guild_state.prepay.clone();
        snapshot.building = guild_state.building.clone();
        snapshot.cannon_of = guild_state.cannon_of.clone();
        snapshot.vehicle_of = guild_state.vehicle_of.clone();
        let guild_blob = serde_json::to_vec(&snapshot).map_err(|_| ())?;
        let mut rooms = Vec::new();
        if let Some((room_id, site)) = room {
            let room_blob = serde_json::to_vec(site).map_err(|_| ())?;
            rooms.push((room_id, room_blob));
        }
        let saved = store
            .save_guild_with_rooms(guild_id, guild_blob, rooms)
            .await;
        if saved.is_ok() {
            if let Some((room_id, _)) = room {
                clear_vehicle_orientation_dirty(self.roles.db(), room_id);
            }
        }
        saved.map_err(|_| ())
    }

    /// Install a saved site into the existing runtime cache. A room that had no cached
    /// snapshot is re-hydrated from the row that was just written.
    async fn install_vehicle_site(
        &mut self,
        room_id: i64,
        had_site: bool,
        next_site: MachineSite,
    ) -> bool {
        if had_site {
            match self.war_machines.site_mut(room_id) {
                Some(site) => {
                    *site = next_site;
                    true
                }
                None => false,
            }
        } else {
            self.hydrate_war_machine_room(room_id).await
                && self.war_machines.site(room_id).is_some()
        }
    }

    /// 32281 `GuildVehicleUseReq`: use one vehicle or repair item from the guild warehouse.
    pub(crate) async fn guild_vehicle_use(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let now = i64::try_from(crate::now_ms()).unwrap_or(i64::MAX);
        self.guild_vehicle_use_at(session_id, body, now).await
    }

    /// Clock-injected form of [`Self::guild_vehicle_use`] for tests.
    pub(crate) async fn guild_vehicle_use_at(
        &mut self,
        session_id: u64,
        body: &[u8],
        now_ms: i64,
    ) -> Result<(), String> {
        let req = GuildVehicleUseReq::decode(body).map_err(|_| "bad GuildVehicleUseReq")?;
        let Some(role) = self.vehicle_session_role(session_id) else {
            return Ok(());
        };
        let refused = |result: i32| GuildVehicleUseRsp { result };
        let Some(item) = req
            .vehicle_item
            .filter(|item| item.item_id > 0 && (0..=1).contains(&item.item_count))
        else {
            self.send_game(session_id, MSG_GUILD_VEHICLE_USE, &refused(ERROR_PARAMETER));
            return Ok(());
        };
        let guild_id = match self.sync_vehicle_guild(session_id, role.row.id).await {
            Ok(guild_id) => guild_id,
            Err(result) => {
                self.send_game(session_id, MSG_GUILD_VEHICLE_USE, &refused(result));
                return Ok(());
            }
        };
        let Some(ctx) = self.vehicle_context(&role, guild_id) else {
            self.send_game(
                session_id,
                MSG_GUILD_VEHICLE_USE,
                &refused(ERROR_FEATURE_UNAVAILABLE),
            );
            return Ok(());
        };
        let old_site = match self.load_vehicle_site(ctx.room_id).await {
            Ok(site) => site,
            Err(()) => {
                self.send_game(
                    session_id,
                    MSG_GUILD_VEHICLE_USE,
                    &refused(crate::ERROR_UNKNOWN),
                );
                return Ok(());
            }
        };
        let config = WarConfig::from_data(self.world_data.data());
        let Some(current_guild) = self.war_machines.guild_state(guild_id).cloned() else {
            self.send_game(
                session_id,
                MSG_GUILD_VEHICLE_USE,
                &refused(crate::ERROR_UNKNOWN),
            );
            return Ok(());
        };
        let actor = Self::vehicle_actor(&role, &current_guild);
        let had_site = self.war_machines.site(ctx.room_id).is_some();
        let mut next_guild = current_guild.clone();
        let mut next_site = old_site.clone().unwrap_or_default();
        let outcome = next_site.use_vehicle_item(
            &config,
            &mut next_guild,
            &ctx,
            actor,
            i64::from(item.item_id),
            now_ms,
        );
        if outcome.result != 0 {
            self.send_game(session_id, MSG_GUILD_VEHICLE_USE, &refused(outcome.result));
            return Ok(());
        }
        let guild_changed = next_guild != current_guild;
        let site_changed = old_site.as_ref() != Some(&next_site);
        if guild_changed || site_changed {
            let room = site_changed.then_some((ctx.room_id, &next_site));
            if self
                .save_vehicle_guild_and_room(guild_id, &next_guild, room)
                .await
                .is_err()
            {
                tracing::warn!(
                    guild = guild_id,
                    room = ctx.room_id,
                    "vehicle use save failed"
                );
                self.send_game(
                    session_id,
                    MSG_GUILD_VEHICLE_USE,
                    &refused(crate::ERROR_UNKNOWN),
                );
                return Ok(());
            }
            if site_changed
                && !self
                    .install_vehicle_site(ctx.room_id, had_site, next_site)
                    .await
            {
                self.send_game(
                    session_id,
                    MSG_GUILD_VEHICLE_USE,
                    &refused(crate::ERROR_UNKNOWN),
                );
                return Ok(());
            }
            if let Some(state) = self.war_machines.guild_state_mut(guild_id) {
                *state = next_guild;
            } else {
                self.send_game(
                    session_id,
                    MSG_GUILD_VEHICLE_USE,
                    &refused(crate::ERROR_UNKNOWN),
                );
                return Ok(());
            }
        }
        self.send_game(session_id, MSG_GUILD_VEHICLE_USE, &refused(0));
        Ok(())
    }

    /// 32700 hook for standing vehicles. Returns `true` when the request targeted a
    /// vehicle in the role's territory room (response already sent), `false` when the
    /// caller should continue with the normal NPC/scripted handling.
    pub(crate) async fn npc_interact_vehicle(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<bool, String> {
        let Ok(req) = NpcInteractionReq::decode(body) else {
            return Ok(false);
        };
        let Some(role) = self.vehicle_session_role(session_id) else {
            return Ok(false);
        };
        if role.instance_id <= 0 || !self.territory_instances.contains_key(&role.instance_id) {
            return Ok(false);
        }
        let room_id = role.instance_id;
        if self.war_machines.site(room_id).is_none()
            && !self.hydrate_war_machine_room(room_id).await
        {
            let response = NpcInteractionRsp {
                result: crate::ERROR_UNKNOWN,
                req: Some(req),
            };
            self.send_game(session_id, crate::npc::INTERACTION, &response);
            return Ok(true);
        }
        let Some(site) = self.war_machines.site(room_id) else {
            return Ok(false);
        };
        if !site.vehicles.contains_key(&req.npc_uid) {
            return Ok(false);
        }
        let echo = |result: i32| NpcInteractionRsp {
            result,
            req: Some(req),
        };
        let guild_id = match self.sync_vehicle_guild(session_id, role.row.id).await {
            Ok(guild_id) => guild_id,
            Err(result) => {
                self.send_game(session_id, crate::npc::INTERACTION, &echo(result));
                return Ok(true);
            }
        };
        let Some(ctx) = self.vehicle_context(&role, guild_id) else {
            self.send_game(
                session_id,
                crate::npc::INTERACTION,
                &echo(ERROR_FEATURE_UNAVAILABLE),
            );
            return Ok(true);
        };
        if self.war_machines.site(ctx.room_id).is_none()
            && !self.hydrate_war_machine_room(ctx.room_id).await
        {
            self.send_game(
                session_id,
                crate::npc::INTERACTION,
                &echo(crate::ERROR_UNKNOWN),
            );
            return Ok(true);
        }
        let Some(current_guild) = self.war_machines.guild_state(guild_id).cloned() else {
            self.send_game(
                session_id,
                crate::npc::INTERACTION,
                &echo(crate::ERROR_UNKNOWN),
            );
            return Ok(true);
        };
        let config = WarConfig::from_data(self.world_data.data());
        let actor = Self::vehicle_actor(&role, &current_guild);
        let had_site = self.war_machines.site(ctx.room_id).is_some();
        let old_site = self
            .war_machines
            .site(ctx.room_id)
            .cloned()
            .unwrap_or_default();
        let mut next_site = old_site.clone();
        let outcome = next_site.vehicle_interact(
            &config,
            &ctx,
            actor,
            req.npc_uid,
            i64::from(req.interaction_id),
        );
        if outcome.result != 0 {
            if outcome.result == crate::npc::ERROR_NPC_TOO_FAR {
                self.metrics
                    .vehicle_out_of_range_refused
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            self.send_game(session_id, crate::npc::INTERACTION, &echo(outcome.result));
            return Ok(true);
        }
        if next_site != old_site
            && (self
                .save_vehicle_room(ctx.room_id, &next_site)
                .await
                .is_err()
                || !self
                    .install_vehicle_site(ctx.room_id, had_site, next_site)
                    .await)
        {
            self.send_game(
                session_id,
                crate::npc::INTERACTION,
                &echo(crate::ERROR_UNKNOWN),
            );
            return Ok(true);
        }
        self.send_game(session_id, crate::npc::INTERACTION, &echo(0));
        if let Some(VehicleChange::Boarded {
            change_3c: Some(change_3c),
            ..
        }) = outcome.change
        {
            self.send_game(
                session_id,
                MSG_CHANGE_3C_NTF,
                &Change3CNtf {
                    cfg_id: change_3c as i32,
                },
            );
        }
        Ok(true)
    }

    /// 32708 `ChangeVehicleSeatReq`: change to another free 0-based seat.
    pub(crate) async fn change_vehicle_seat(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = ChangeVehicleSeatReq::decode(body).map_err(|_| "bad ChangeVehicleSeatReq")?;
        let Some(role) = self.vehicle_session_role(session_id) else {
            return Ok(());
        };
        let respond = |seat_idx: i32, result: i32| ChangeVehicleSeatRes { seat_idx, result };
        let guild_id = match self.vehicle_member_guild(role.row.id).await {
            Ok(guild_id) => guild_id,
            Err(result) => {
                self.send_game(
                    session_id,
                    MSG_CHANGE_VEHICLE_SEAT,
                    &respond(req.seat_idx, result),
                );
                return Ok(());
            }
        };
        let Some(ctx) = self.vehicle_context(&role, guild_id) else {
            self.send_game(
                session_id,
                MSG_CHANGE_VEHICLE_SEAT,
                &respond(req.seat_idx, ERROR_FEATURE_UNAVAILABLE),
            );
            return Ok(());
        };
        let old_site = match self.load_vehicle_site(ctx.room_id).await {
            Ok(site) => site.unwrap_or_default(),
            Err(()) => {
                self.send_game(
                    session_id,
                    MSG_CHANGE_VEHICLE_SEAT,
                    &respond(req.seat_idx, crate::ERROR_UNKNOWN),
                );
                return Ok(());
            }
        };
        let had_site = self.war_machines.site(ctx.room_id).is_some();
        let config = WarConfig::from_data(self.world_data.data());
        let mut next_site = old_site.clone();
        let outcome = next_site.vehicle_change_seat(&config, role.row.id, req.seat_idx);
        if outcome.result != 0 {
            self.send_game(
                session_id,
                MSG_CHANGE_VEHICLE_SEAT,
                &respond(outcome.seat_idx, outcome.result),
            );
            return Ok(());
        }
        if next_site != old_site
            && (self
                .save_vehicle_room(ctx.room_id, &next_site)
                .await
                .is_err()
                || !self
                    .install_vehicle_site(ctx.room_id, had_site, next_site)
                    .await)
        {
            self.send_game(
                session_id,
                MSG_CHANGE_VEHICLE_SEAT,
                &respond(outcome.seat_idx, crate::ERROR_UNKNOWN),
            );
            return Ok(());
        }
        self.send_game(
            session_id,
            MSG_CHANGE_VEHICLE_SEAT,
            &respond(outcome.seat_idx, 0),
        );
        if let Some(change_3c) = outcome.change_3c {
            self.send_game(
                session_id,
                MSG_CHANGE_3C_NTF,
                &Change3CNtf {
                    cfg_id: change_3c as i32,
                },
            );
        }
        Ok(())
    }

    /// Returns true when 32703 belongs to a vehicle rider. Cannon actions fall through
    /// to the war-projectile handler.
    pub(crate) async fn vehicle_action_applies(&mut self, session_id: u64) -> Result<bool, String> {
        let Some(role) = self.vehicle_session_role(session_id) else {
            return Ok(false);
        };
        let Ok(guild_id) = self.vehicle_member_guild(role.row.id).await else {
            return Ok(false);
        };
        let Some(ctx) = self.vehicle_context(&role, guild_id) else {
            return Ok(false);
        };
        let Ok(Some(site)) = self.load_vehicle_site(ctx.room_id).await else {
            return Ok(false);
        };
        Ok(site.vehicles.values().any(|vehicle| {
            !vehicle.removed
                && vehicle
                    .seats
                    .iter()
                    .flatten()
                    .any(|seat_role| *seat_role == role.row.id)
        }))
    }

    /// 32703 `UseInteractActionReq` for a vehicle rider: only the seat's QuitStatus button
    /// is accepted by the pure model.
    pub(crate) async fn use_vehicle_interact_action(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = UseInteractActionReq::decode(body).map_err(|_| "bad UseInteractActionReq")?;
        let Some(role) = self.vehicle_session_role(session_id) else {
            return Ok(());
        };
        let respond = |result: i32| UseInteractActionRes { result };
        let guild_id = match self.vehicle_member_guild(role.row.id).await {
            Ok(guild_id) => guild_id,
            Err(result) => {
                self.send_game(session_id, MSG_USE_INTERACT_ACTION, &respond(result));
                return Ok(());
            }
        };
        let Some(ctx) = self.vehicle_context(&role, guild_id) else {
            self.send_game(
                session_id,
                MSG_USE_INTERACT_ACTION,
                &respond(ERROR_FEATURE_UNAVAILABLE),
            );
            return Ok(());
        };
        let old_site = match self.load_vehicle_site(ctx.room_id).await {
            Ok(site) => site.unwrap_or_default(),
            Err(()) => {
                self.send_game(
                    session_id,
                    MSG_USE_INTERACT_ACTION,
                    &respond(crate::ERROR_UNKNOWN),
                );
                return Ok(());
            }
        };
        let had_site = self.war_machines.site(ctx.room_id).is_some();
        let config = WarConfig::from_data(self.world_data.data());
        let mut next_site = old_site.clone();
        let outcome = next_site.vehicle_button(&config, role.row.id, req.button_id);
        if outcome.result != 0 {
            self.send_game(
                session_id,
                MSG_USE_INTERACT_ACTION,
                &respond(outcome.result),
            );
            return Ok(());
        }
        if next_site != old_site
            && (self
                .save_vehicle_room(ctx.room_id, &next_site)
                .await
                .is_err()
                || !self
                    .install_vehicle_site(ctx.room_id, had_site, next_site)
                    .await)
        {
            self.send_game(
                session_id,
                MSG_USE_INTERACT_ACTION,
                &respond(crate::ERROR_UNKNOWN),
            );
            return Ok(());
        }
        self.send_game(session_id, MSG_USE_INTERACT_ACTION, &respond(0));
        Ok(())
    }

    /// 31074 `SyncVehicleReq`: driver face turns the vehicle; gunner face updates the
    /// seat's `fire_dir`. No response message exists for this request.
    pub(crate) async fn sync_vehicle_face(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = SyncVehicleReq::decode(body).map_err(|_| "bad SyncVehicleReq")?;
        let Some(role) = self.vehicle_session_role(session_id) else {
            return Ok(());
        };
        let Ok(guild_id) = self.vehicle_member_guild(role.row.id).await else {
            return Ok(());
        };
        let Some(ctx) = self.vehicle_context(&role, guild_id) else {
            return Ok(());
        };
        let old_site = match self.load_vehicle_site(ctx.room_id).await {
            Ok(Some(site)) => site,
            _ => return Ok(()),
        };
        let mut next_site = old_site.clone();
        match next_site.vehicle_sync_face(role.row.id, req.face) {
            VehicleFaceSync::Ignored => return Ok(()),
            VehicleFaceSync::Driver { .. } | VehicleFaceSync::Gunner { .. } => {}
        }
        if next_site == old_site {
            return Ok(());
        }
        if !self
            .install_vehicle_site(ctx.room_id, true, next_site)
            .await
        {
            tracing::warn!(room = ctx.room_id, "vehicle face sync install failed");
            return Ok(());
        }
        mark_vehicle_orientation_dirty(self.roles.db(), ctx.room_id);
        Ok(())
    }

    /// Wire into `LoopState::tick`: ticks repair zones once per second.
    pub(crate) async fn tick_war_vehicles(&mut self) {
        let now = i64::try_from(crate::now_ms()).unwrap_or(i64::MAX);
        if (now.max(0) as u64) < self.next_war_vehicle_tick_ms {
            return;
        }
        self.next_war_vehicle_tick_ms = (now.max(0) as u64).saturating_add(VEHICLE_TICK_MS);
        self.tick_war_vehicles_at(now).await;
    }

    /// Clock-injected form of [`Self::tick_war_vehicles`] for tests.
    pub(crate) async fn tick_war_vehicles_at(&mut self, now_ms: i64) {
        prune_vehicle_orientation_dirty();
        let rooms = self.territory_instances.keys().copied().collect::<Vec<_>>();
        let mut config: Option<WarConfig> = None;
        for room_id in rooms {
            let orientation_dirty = vehicle_orientation_dirty(self.roles.db(), room_id);
            if self.war_machines.site(room_id).is_none()
                && !self.hydrate_war_machine_room(room_id).await
            {
                continue;
            }
            let Some(old_site) = self.war_machines.site(room_id).cloned() else {
                continue;
            };
            let mut next_site = old_site.clone();
            if !next_site.repair_zones.is_empty() {
                let config =
                    config.get_or_insert_with(|| WarConfig::from_data(self.world_data.data()));
                let zone_uids = next_site.repair_zones.keys().copied().collect::<Vec<_>>();
                for zone_uid in zone_uids {
                    let _ = next_site.repair_tick(config, zone_uid, false, now_ms);
                }
            }
            if next_site == old_site && !orientation_dirty {
                continue;
            }
            if self.save_vehicle_room(room_id, &next_site).await.is_err() {
                tracing::warn!(room = room_id, "vehicle tick save failed");
                continue;
            }
            if let Some(site) = self.war_machines.site_mut(room_id) {
                *site = next_site;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::war_machines::{
        WarMachineRuntime, WartimeToolType, ERROR_GUILD_PERMISSION, ERROR_GUILD_SUPPLIES,
        ERROR_NPC_PARAMETER, ERROR_NPC_TOO_FAR,
    };
    use crate::{
        power_unit, reconnect, Checkpoint, DeferredGame, PowerSnapshot, RoleInWorld, Session,
        Stage, WorldConfig, WorldMetrics,
    };
    use ro3_data::{GameData, WorldData};
    use ro3_db::{Db, DbConfig, NewRole, RoleRow, RoleStore, Spawn};
    use ro3_micro::GateAuthRegistry;
    use ro3_net::{ChannelHandle, Outbound};
    use ro3_proto::phonest::EntityMessage;
    use ro3_proto::romsg::GuildWartimeItem;
    use serde_json::Value;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use tokio::sync::mpsc;

    const TANK_ITEM: i64 = 1_006_008;
    const REPAIR_ITEM: i64 = 1_006_010;
    const CANNON_ITEM: i64 = 1_006_001;
    const TANK_NPC: i64 = 490_0301;
    const SEAT_ACTION_DRIVER: i64 = 490_0022;
    const SEAT_ACTION_GUNNER: i64 = 490_0023;
    const EXIT_ACTION: i64 = 490_0025;
    const QUIT_BUTTON: i64 = 4;
    const WAR_SCENE: i64 = 900_001;
    const WAR_INSTANCE: i64 = 77;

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

    fn vehicle_configs() -> Value {
        serde_json::json!({
            "NPCConfig": {
                "4900301": {
                    "_iID": TANK_NPC,
                    "_iNPCType": 2,
                    "_iNPCSubType": 103,
                    "_iSubTypeValue": TANK_NPC,
                    "_iInteractID": [SEAT_ACTION_DRIVER, SEAT_ACTION_GUNNER, EXIT_ACTION],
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
                "3": {"_iStatusType": 3}
            },
            "GameplayStatusButtonConfig": {
                "4": {"_iButtonFuncType": 0, "_kAction": [5004]}
            },
            "ActionConfig": {
                "5004": {"_iFunctionName": "QuitStatus"}
            },
            "LC_ConditionList": {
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
                    "_iExitNpcAction": EXIT_ACTION,
                    "_iChange3C": 9,
                    "_kGameplayBtnId": [QUIT_BUTTON],
                    "_kMainSkills": [4906601],
                    "_kSkills": []
                },
                "4900303": {
                    "_iType": 1,
                    "_iExitNpcAction": EXIT_ACTION,
                    "_iChange3C": 10,
                    "_kGameplayBtnId": [],
                    "_kMainSkills": [],
                    "_kSkills": [4906602]
                }
            },
            "SkillConfig": {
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
                "SiegeInitItemList": [[TANK_ITEM, 3], [REPAIR_ITEM, 1], [CANNON_ITEM, 1]]
            },
            "DungeonConfig": {
                "900001": {"_iID": WAR_SCENE, "_iGamePlayType": 18}
            }
        })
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
            appearance: Default::default(),
            growth: Default::default(),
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

    type Fixture = (
        LoopState,
        TestRoot,
        i64,
        [RoleRow; 3],
        [mpsc::Receiver<Outbound>; 3],
    );

    async fn adapter_state_with(configs: Value) -> Fixture {
        let root = temp_root("ro3-war-vehicles");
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
                account: "vehicle-alice",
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
                account: "vehicle-bob",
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
                account: "vehicle-outsider",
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
                "Vehicles".into(),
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

    async fn adapter_state() -> Fixture {
        adapter_state_with(vehicle_configs()).await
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

    fn vehicle_use_req(item: i64, count: i32) -> Vec<u8> {
        GuildVehicleUseReq {
            vehicle_item: Some(GuildWartimeItem {
                item_id: item as i32,
                item_count: count,
            }),
        }
        .encode_to_vec()
    }

    fn interaction_req(uid: i64, interaction: i64) -> NpcInteractionReq {
        NpcInteractionReq {
            npc_uid: uid,
            interaction_id: interaction as i32,
            pos: None,
            timestamp: 0,
            scene_config_id: 0,
            target_scene_entry: 0,
            target_scene_pos: None,
        }
    }

    fn seat_req(seat: i32) -> Vec<u8> {
        ChangeVehicleSeatReq { seat_idx: seat }.encode_to_vec()
    }

    fn action_req(button: i64) -> Vec<u8> {
        UseInteractActionReq {
            button_id: button,
            action_params: Default::default(),
            cannon_use_skill: None,
        }
        .encode_to_vec()
    }

    fn face_req(face: f32) -> Vec<u8> {
        SyncVehicleReq { face }.encode_to_vec()
    }

    async fn hydrate_guild(state: &mut LoopState, rx: &mut mpsc::Receiver<Outbound>) {
        state.guild_wartime_store_status(1, &[]).await.unwrap();
        let _ = drain_frames(rx);
    }

    fn assign_slot(state: &mut LoopState, guild_id: i64, actor: i64, slot: i32, target: i64) {
        let outcome = state
            .war_machines
            .guild_state_mut(guild_id)
            .unwrap()
            .assign_tool(actor, WartimeToolType::Vehicle, slot, target);
        assert_eq!(outcome.result, 0);
    }

    fn set_role_pos(state: &mut LoopState, session_id: u64, pos: [f32; 3]) {
        state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = pos;
    }

    fn room_vehicles(state: &LoopState) -> Vec<(i64, bool)> {
        state
            .war_machines
            .site(WAR_INSTANCE)
            .map(|site| {
                site.vehicles
                    .iter()
                    .map(|(uid, vehicle)| (*uid, !vehicle.removed))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn store(state: &LoopState) -> WarMachineStore {
        WarMachineStore::new(Arc::clone(state.roles.db()))
    }

    async fn vehicle_room_write_count(state: &LoopState) -> i64 {
        state
            .roles
            .db()
            .read(|conn| {
                conn.query_row("SELECT COUNT(*) FROM vehicle_room_writes", [], |row| {
                    row.get(0)
                })
                .map_err(Into::into)
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn vehicle_use_permissions_stock_single_member_and_replacement() {
        let (mut state, _root, guild_id, roles, mut rxs) = adapter_state().await;
        let [alice, bob, _outsider] = roles;
        let [alice_rx, bob_rx, outsider_rx] = &mut rxs;
        hydrate_guild(&mut state, alice_rx).await;

        // Non-member -> 6001; member without Vehicle slot -> 466; invalid item/count -> 82.
        state
            .guild_vehicle_use(3, &vehicle_use_req(TANK_ITEM, 1))
            .await
            .unwrap();
        let rsp: GuildVehicleUseRsp = response(outsider_rx, MSG_GUILD_VEHICLE_USE);
        assert_eq!(rsp.result, ERROR_TERRITORY_GUILD);

        state
            .guild_vehicle_use(2, &vehicle_use_req(TANK_ITEM, 1))
            .await
            .unwrap();
        let rsp: GuildVehicleUseRsp = response(bob_rx, MSG_GUILD_VEHICLE_USE);
        assert_eq!(rsp.result, ERROR_GUILD_PERMISSION);

        state
            .guild_vehicle_use(2, &vehicle_use_req(0, 1))
            .await
            .unwrap();
        let rsp: GuildVehicleUseRsp = response(bob_rx, MSG_GUILD_VEHICLE_USE);
        assert_eq!(rsp.result, ERROR_PARAMETER);

        state
            .guild_vehicle_use(2, &vehicle_use_req(TANK_ITEM, 2))
            .await
            .unwrap();
        let rsp: GuildVehicleUseRsp = response(bob_rx, MSG_GUILD_VEHICLE_USE);
        assert_eq!(rsp.result, ERROR_PARAMETER);

        assign_slot(&mut state, guild_id, alice.id, 1, alice.id);
        assign_slot(&mut state, guild_id, alice.id, 2, bob.id);

        state
            .guild_vehicle_use(1, &vehicle_use_req(CANNON_ITEM, 1))
            .await
            .unwrap();
        let rsp: GuildVehicleUseRsp = response(alice_rx, MSG_GUILD_VEHICLE_USE);
        assert_eq!(rsp.result, ERROR_PARAMETER);
        assert_eq!(
            state.war_machines.guild_state(guild_id).unwrap().stock[&CANNON_ITEM],
            1
        );

        // Single-member / single-vehicle: Alice's second use replaces her first; Bob's
        // vehicle is a separate owner and stays standing.
        state
            .guild_vehicle_use(1, &vehicle_use_req(TANK_ITEM, 1))
            .await
            .unwrap();
        let rsp: GuildVehicleUseRsp = response(alice_rx, MSG_GUILD_VEHICLE_USE);
        assert_eq!(rsp.result, 0);
        let first_uid = state.war_machines.guild_state(guild_id).unwrap().vehicle_of[&alice.id];
        assert_eq!(
            state.war_machines.guild_state(guild_id).unwrap().stock[&TANK_ITEM],
            2
        );
        let first = &state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&first_uid];
        assert_eq!((first.owner, first.guild), (alice.id, guild_id));
        assert_eq!(first.seats.len(), 2);
        assert_eq!(first.seat_types, vec![0, 1]);

        state
            .guild_vehicle_use(2, &vehicle_use_req(TANK_ITEM, 1))
            .await
            .unwrap();
        let rsp: GuildVehicleUseRsp = response(bob_rx, MSG_GUILD_VEHICLE_USE);
        assert_eq!(rsp.result, 0);
        let bob_uid = state.war_machines.guild_state(guild_id).unwrap().vehicle_of[&bob.id];
        assert_ne!(bob_uid, first_uid);
        assert!(state
            .war_machines
            .site(WAR_INSTANCE)
            .unwrap()
            .standing(first_uid));
        assert!(state
            .war_machines
            .site(WAR_INSTANCE)
            .unwrap()
            .standing(bob_uid));

        state
            .guild_vehicle_use(1, &vehicle_use_req(TANK_ITEM, 1))
            .await
            .unwrap();
        let rsp: GuildVehicleUseRsp = response(alice_rx, MSG_GUILD_VEHICLE_USE);
        assert_eq!(rsp.result, 0);
        let second_uid = state.war_machines.guild_state(guild_id).unwrap().vehicle_of[&alice.id];
        assert_ne!(second_uid, first_uid);
        assert!(!state
            .war_machines
            .site(WAR_INSTANCE)
            .unwrap()
            .standing(first_uid));
        assert!(state
            .war_machines
            .site(WAR_INSTANCE)
            .unwrap()
            .standing(second_uid));
        assert!(state
            .war_machines
            .site(WAR_INSTANCE)
            .unwrap()
            .standing(bob_uid));
        assert_eq!(
            state.war_machines.guild_state(guild_id).unwrap().stock[&TANK_ITEM],
            0
        );

        state
            .guild_vehicle_use(1, &vehicle_use_req(TANK_ITEM, 1))
            .await
            .unwrap();
        let rsp: GuildVehicleUseRsp = response(alice_rx, MSG_GUILD_VEHICLE_USE);
        assert_eq!(rsp.result, ERROR_GUILD_SUPPLIES);
        assert_eq!(
            state.war_machines.guild_state(guild_id).unwrap().vehicle_of[&alice.id],
            second_uid
        );
        assert!(state
            .war_machines
            .site(WAR_INSTANCE)
            .unwrap()
            .standing(second_uid));

        // Persisted blob and reopen keep slots, stock and vehicle ownership.
        state.war_machines = WarMachineRuntime::default();
        state.guild_wartime_store_status(1, &[]).await.unwrap();
        let _ = drain_frames(alice_rx);
        let reopened = state.war_machines.guild_state(guild_id).unwrap();
        assert_eq!(reopened.tool_of(alice.id), WartimeToolType::Vehicle);
        assert_eq!(reopened.vehicle_of.get(&alice.id), Some(&second_uid));
        assert_eq!(reopened.stock.get(&TANK_ITEM), Some(&0));
        assert!(state.hydrate_war_machine_room(WAR_INSTANCE).await);
        assert!(state
            .war_machines
            .site(WAR_INSTANCE)
            .unwrap()
            .standing(second_uid));
        let _ = room_vehicles(&state);
    }

    #[tokio::test]
    async fn vehicle_board_seat_quit_face_and_context_checks() {
        let (mut state, _root, guild_id, roles, mut rxs) = adapter_state().await;
        let [alice, bob, _outsider] = roles;
        let [alice_rx, bob_rx, outsider_rx] = &mut rxs;
        hydrate_guild(&mut state, alice_rx).await;
        assign_slot(&mut state, guild_id, alice.id, 1, alice.id);
        state
            .guild_vehicle_use(1, &vehicle_use_req(TANK_ITEM, 1))
            .await
            .unwrap();
        let rsp: GuildVehicleUseRsp = response(alice_rx, MSG_GUILD_VEHICLE_USE);
        assert_eq!(rsp.result, 0);
        let uid = state.war_machines.guild_state(guild_id).unwrap().vehicle_of[&alice.id];
        let vehicle = state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&uid].clone();
        let pos = [vehicle.x, vehicle.y, vehicle.z];

        // Non-member fails closed; same-side member without Vehicle permission -> 806;
        // too far -> 804; wrong exit action while not riding -> 806.
        let board = interaction_req(uid, SEAT_ACTION_DRIVER).encode_to_vec();
        assert!(state.npc_interact_vehicle(3, &board).await.unwrap());
        let rsp: NpcInteractionRsp = response(outsider_rx, crate::npc::INTERACTION);
        assert_eq!(rsp.result, ERROR_TERRITORY_GUILD);

        set_role_pos(&mut state, 2, pos);
        assert!(state.npc_interact_vehicle(2, &board).await.unwrap());
        let rsp: NpcInteractionRsp = response(bob_rx, crate::npc::INTERACTION);
        assert_eq!(rsp.result, ERROR_NPC_PARAMETER);

        let far = [pos[0] + 5.0, pos[1], pos[2]];
        set_role_pos(&mut state, 2, far);
        assert!(state.npc_interact_vehicle(2, &board).await.unwrap());
        let rsp: NpcInteractionRsp = response(bob_rx, crate::npc::INTERACTION);
        assert_eq!(rsp.result, ERROR_NPC_TOO_FAR);

        set_role_pos(&mut state, 2, pos);
        assign_slot(&mut state, guild_id, alice.id, 2, bob.id);

        // Alice boards the driver seat: response echoes the request, then Change3CNtf 9.
        set_role_pos(&mut state, 1, pos);
        let board_alice = interaction_req(uid, SEAT_ACTION_DRIVER);
        assert!(state
            .npc_interact_vehicle(1, &board_alice.encode_to_vec())
            .await
            .unwrap());
        let frames = drain_frames(alice_rx);
        assert_eq!(frames[0].0, crate::npc::INTERACTION);
        let rsp: NpcInteractionRsp = NpcInteractionRsp::decode(frames[0].1.as_slice()).unwrap();
        assert_eq!(rsp.result, 0);
        assert_eq!(rsp.req, Some(board_alice));
        let ntf = frames
            .iter()
            .find(|(id, _)| *id == MSG_CHANGE_3C_NTF)
            .expect("boarding change 3c");
        let ntf = Change3CNtf::decode(ntf.1.as_slice()).unwrap();
        assert_eq!(ntf.cfg_id, 9);
        assert_eq!(
            state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&uid].seats[0],
            Some(alice.id)
        );

        // Repeated driver board while riding -> 806.
        assert!(state
            .npc_interact_vehicle(1, &interaction_req(uid, SEAT_ACTION_DRIVER).encode_to_vec())
            .await
            .unwrap());
        let rsp: NpcInteractionRsp = response(alice_rx, crate::npc::INTERACTION);
        assert_eq!(rsp.result, ERROR_NPC_PARAMETER);

        // Bob boards the free gunner seat.
        assert!(state
            .npc_interact_vehicle(2, &interaction_req(uid, SEAT_ACTION_GUNNER).encode_to_vec())
            .await
            .unwrap());
        let frames = drain_frames(bob_rx);
        let rsp: NpcInteractionRsp = NpcInteractionRsp::decode(frames[0].1.as_slice()).unwrap();
        assert_eq!(rsp.result, 0);
        let ntf = frames
            .iter()
            .find(|(id, _)| *id == MSG_CHANGE_3C_NTF)
            .expect("gunner change 3c");
        assert_eq!(Change3CNtf::decode(ntf.1.as_slice()).unwrap().cfg_id, 10);

        // 32708 refusals: occupied seat, same seat, out-of-range seat.
        state.change_vehicle_seat(1, &seat_req(1)).await.unwrap();
        let rsp: ChangeVehicleSeatRes = response(alice_rx, MSG_CHANGE_VEHICLE_SEAT);
        assert_eq!((rsp.seat_idx, rsp.result), (1, ERROR_NPC_PARAMETER));
        state.change_vehicle_seat(1, &seat_req(0)).await.unwrap();
        let rsp: ChangeVehicleSeatRes = response(alice_rx, MSG_CHANGE_VEHICLE_SEAT);
        assert_eq!(rsp.result, ERROR_NPC_PARAMETER);
        state.change_vehicle_seat(1, &seat_req(9)).await.unwrap();
        let rsp: ChangeVehicleSeatRes = response(alice_rx, MSG_CHANGE_VEHICLE_SEAT);
        assert_eq!(rsp.result, ERROR_NPC_PARAMETER);

        // Bob leaves through the seat's exit action; repeated leave is refused.
        assert!(state
            .npc_interact_vehicle(2, &interaction_req(uid, EXIT_ACTION).encode_to_vec())
            .await
            .unwrap());
        let rsp: NpcInteractionRsp = response(bob_rx, crate::npc::INTERACTION);
        assert_eq!(rsp.result, 0);
        assert_eq!(
            state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&uid].seats[1],
            None
        );
        assert!(state
            .npc_interact_vehicle(2, &interaction_req(uid, EXIT_ACTION).encode_to_vec())
            .await
            .unwrap());
        let rsp: NpcInteractionRsp = response(bob_rx, crate::npc::INTERACTION);
        assert_eq!(rsp.result, ERROR_NPC_PARAMETER);

        // Driver moves to the free gunner seat; response + Change3CNtf 10.
        state.change_vehicle_seat(1, &seat_req(1)).await.unwrap();
        let frames = drain_frames(alice_rx);
        let rsp: ChangeVehicleSeatRes =
            ChangeVehicleSeatRes::decode(frames[0].1.as_slice()).unwrap();
        assert_eq!((rsp.seat_idx, rsp.result), (1, 0));
        assert_eq!(
            Change3CNtf::decode(
                frames
                    .iter()
                    .find(|(id, _)| *id == MSG_CHANGE_3C_NTF)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .cfg_id,
            10
        );

        // Gunner face sync sets the seat fire_dir; out-of-range is ignored.
        state.sync_vehicle_face(1, &face_req(45.0)).await.unwrap();
        assert_eq!(
            state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&uid]
                .fire_dirs
                .get(&1),
            Some(&45.0)
        );
        state.sync_vehicle_face(1, &face_req(721.0)).await.unwrap();
        assert_eq!(
            state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&uid]
                .fire_dirs
                .get(&1),
            Some(&45.0)
        );

        // QuitStatus on the gunner seat (no gameplay button) -> 806.
        state
            .use_vehicle_interact_action(1, &action_req(QUIT_BUTTON))
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(alice_rx, MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, ERROR_NPC_PARAMETER);

        // Back to driver seat; driver face sync turns the vehicle face.
        state.change_vehicle_seat(1, &seat_req(0)).await.unwrap();
        let _ = drain_frames(alice_rx);
        state.sync_vehicle_face(1, &face_req(30.0)).await.unwrap();
        assert_eq!(
            state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&uid].face,
            30.0
        );

        // Context missing fails closed for seat/quit too.
        state
            .territory_instances
            .get_mut(&WAR_INSTANCE)
            .unwrap()
            .settled = true;
        state.change_vehicle_seat(1, &seat_req(1)).await.unwrap();
        let rsp: ChangeVehicleSeatRes = response(alice_rx, MSG_CHANGE_VEHICLE_SEAT);
        assert_eq!(rsp.result, ERROR_FEATURE_UNAVAILABLE);
        state
            .use_vehicle_interact_action(1, &action_req(QUIT_BUTTON))
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(alice_rx, MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, ERROR_FEATURE_UNAVAILABLE);
        assert_eq!(
            state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&uid].seats[0],
            Some(alice.id)
        );
        state
            .territory_instances
            .get_mut(&WAR_INSTANCE)
            .unwrap()
            .settled = false;

        // QuitStatus succeeds on the driver seat; repeating fails.
        state
            .use_vehicle_interact_action(1, &action_req(QUIT_BUTTON))
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(alice_rx, MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, 0);
        assert_eq!(
            state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&uid].seats,
            vec![None, None]
        );
        state
            .use_vehicle_interact_action(1, &action_req(QUIT_BUTTON))
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(alice_rx, MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, ERROR_NPC_PARAMETER);
    }

    #[tokio::test]
    async fn vehicle_face_packets_coalesce_into_one_tick_write() {
        let (mut state, _root, guild_id, roles, mut rxs) = adapter_state().await;
        let [alice, _bob, _outsider] = roles;
        let [alice_rx, _bob_rx, _outsider_rx] = &mut rxs;
        hydrate_guild(&mut state, alice_rx).await;
        assign_slot(&mut state, guild_id, alice.id, 1, alice.id);
        state
            .guild_vehicle_use(1, &vehicle_use_req(TANK_ITEM, 1))
            .await
            .unwrap();
        assert_eq!(
            response::<GuildVehicleUseRsp>(alice_rx, MSG_GUILD_VEHICLE_USE).result,
            0
        );
        let uid = state.war_machines.guild_state(guild_id).unwrap().vehicle_of[&alice.id];
        let vehicle = state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&uid].clone();
        set_role_pos(&mut state, 1, [vehicle.x, vehicle.y, vehicle.z]);
        assert!(state
            .npc_interact_vehicle(1, &interaction_req(uid, SEAT_ACTION_DRIVER).encode_to_vec())
            .await
            .unwrap());
        let _ = drain_frames(alice_rx);

        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TABLE vehicle_room_writes(room_id INTEGER NOT NULL);
                     CREATE TRIGGER count_vehicle_room_update AFTER UPDATE ON war_machine_room
                     BEGIN INSERT INTO vehicle_room_writes(room_id) VALUES(NEW.room_id); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        for face in 1..=25 {
            state
                .sync_vehicle_face(1, &face_req(face as f32))
                .await
                .unwrap();
        }
        assert_eq!(vehicle_room_write_count(&state).await, 0);
        assert_eq!(
            state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&uid].face,
            25.0
        );

        state.tick_war_vehicles_at(2_000_000).await;
        assert_eq!(vehicle_room_write_count(&state).await, 1);
        let persisted: MachineSite = serde_json::from_slice(
            &store(&state)
                .load_room(WAR_INSTANCE)
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(persisted.vehicles[&uid].face, 25.0);

        state.tick_war_vehicles_at(2_001_000).await;
        assert_eq!(vehicle_room_write_count(&state).await, 1);
    }

    #[tokio::test]
    async fn vehicle_mutations_roll_back_on_store_failure_and_retry() {
        let (mut state, _root, guild_id, roles, mut rxs) = adapter_state().await;
        let [alice, bob, _outsider] = roles;
        let [alice_rx, bob_rx, _outsider_rx] = &mut rxs;
        hydrate_guild(&mut state, alice_rx).await;
        assign_slot(&mut state, guild_id, alice.id, 1, alice.id);
        assign_slot(&mut state, guild_id, alice.id, 2, bob.id);

        // First-use insert failure: neither the room row nor the guild stock decrement
        // commits.
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER fail_vehicle_insert BEFORE INSERT ON war_machine_room
                     BEGIN SELECT RAISE(FAIL, 'blocked insert'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .guild_vehicle_use(1, &vehicle_use_req(TANK_ITEM, 1))
            .await
            .unwrap();
        let rsp: GuildVehicleUseRsp = response(alice_rx, MSG_GUILD_VEHICLE_USE);
        assert_eq!(rsp.result, crate::ERROR_UNKNOWN);
        assert_eq!(
            state.war_machines.guild_state(guild_id).unwrap().stock[&TANK_ITEM],
            3
        );
        assert!(state
            .war_machines
            .guild_state(guild_id)
            .unwrap()
            .vehicle_of
            .is_empty());
        assert!(state.war_machines.site(WAR_INSTANCE).is_none());
        let blob = store(&state).load_guild(guild_id).await.unwrap().unwrap();
        let snapshot: PersistedVehicleGuild = serde_json::from_slice(&blob).unwrap();
        assert_eq!(snapshot.stock[&TANK_ITEM], 3);
        assert!(snapshot.vehicle_of.is_empty());
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch("DROP TRIGGER fail_vehicle_insert;")?;
                Ok(())
            })
            .await
            .unwrap();

        state
            .guild_vehicle_use(1, &vehicle_use_req(TANK_ITEM, 1))
            .await
            .unwrap();
        let rsp: GuildVehicleUseRsp = response(alice_rx, MSG_GUILD_VEHICLE_USE);
        assert_eq!(rsp.result, 0);
        let uid = state.war_machines.guild_state(guild_id).unwrap().vehicle_of[&alice.id];

        // Replacement update failure rolls back both rows and memory.
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER fail_vehicle_update BEFORE UPDATE ON war_machine_room
                     BEGIN SELECT RAISE(FAIL, 'blocked update'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .guild_vehicle_use(1, &vehicle_use_req(TANK_ITEM, 1))
            .await
            .unwrap();
        let rsp: GuildVehicleUseRsp = response(alice_rx, MSG_GUILD_VEHICLE_USE);
        assert_eq!(rsp.result, crate::ERROR_UNKNOWN);
        assert_eq!(
            state.war_machines.guild_state(guild_id).unwrap().stock[&TANK_ITEM],
            2
        );
        assert_eq!(
            state.war_machines.guild_state(guild_id).unwrap().vehicle_of[&alice.id],
            uid
        );
        let site = state.war_machines.site(WAR_INSTANCE).unwrap();
        assert_eq!(site.vehicles.len(), 1);
        assert!(site.standing(uid));
        let blob = store(&state).load_guild(guild_id).await.unwrap().unwrap();
        let snapshot: PersistedVehicleGuild = serde_json::from_slice(&blob).unwrap();
        assert_eq!(snapshot.stock[&TANK_ITEM], 2);
        assert_eq!(snapshot.vehicle_of[&alice.id], uid);

        // Board failure rolls back, then retry succeeds.
        let vehicle = state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&uid].clone();
        let pos = [vehicle.x, vehicle.y, vehicle.z];
        set_role_pos(&mut state, 1, pos);
        assert!(state
            .npc_interact_vehicle(1, &interaction_req(uid, SEAT_ACTION_DRIVER).encode_to_vec())
            .await
            .unwrap());
        let rsp: NpcInteractionRsp = response(alice_rx, crate::npc::INTERACTION);
        assert_eq!(rsp.result, crate::ERROR_UNKNOWN);
        assert_eq!(
            state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&uid].seats[0],
            None
        );
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch("DROP TRIGGER fail_vehicle_update;")?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(state
            .npc_interact_vehicle(1, &interaction_req(uid, SEAT_ACTION_DRIVER).encode_to_vec())
            .await
            .unwrap());
        let frames = drain_frames(alice_rx);
        let rsp: NpcInteractionRsp = NpcInteractionRsp::decode(frames[0].1.as_slice()).unwrap();
        assert_eq!(rsp.result, 0);

        // Seat change failure rolls back; retry succeeds.
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER fail_vehicle_update BEFORE UPDATE ON war_machine_room
                     BEGIN SELECT RAISE(FAIL, 'blocked update'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state.change_vehicle_seat(1, &seat_req(1)).await.unwrap();
        let rsp: ChangeVehicleSeatRes = response(alice_rx, MSG_CHANGE_VEHICLE_SEAT);
        assert_eq!((rsp.seat_idx, rsp.result), (1, crate::ERROR_UNKNOWN));
        assert_eq!(
            state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&uid].seats,
            vec![Some(alice.id), None]
        );

        // Face sync updates memory immediately but defers the SQLite write to the tick.
        state.sync_vehicle_face(1, &face_req(60.0)).await.unwrap();
        assert_eq!(
            state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&uid].face,
            60.0
        );
        let persisted: MachineSite = serde_json::from_slice(
            &store(&state)
                .load_room(WAR_INSTANCE)
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(persisted.vehicles[&uid].face, vehicle.face);
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch("DROP TRIGGER fail_vehicle_update;")?;
                Ok(())
            })
            .await
            .unwrap();
        state.tick_war_vehicles_at(2_000_000).await;
        let persisted: MachineSite = serde_json::from_slice(
            &store(&state)
                .load_room(WAR_INSTANCE)
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(persisted.vehicles[&uid].face, 60.0);
        state.change_vehicle_seat(1, &seat_req(1)).await.unwrap();
        let _ = drain_frames(alice_rx);
        assert_eq!(
            state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&uid].seats,
            vec![None, Some(alice.id)]
        );
        // The gunner seat has no QuitStatus button; move back to driver before the quit
        // rollback check.
        state.change_vehicle_seat(1, &seat_req(0)).await.unwrap();
        let _ = drain_frames(alice_rx);

        // Quit failure rolls back while still seated; retry leaves.
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER fail_vehicle_update BEFORE UPDATE ON war_machine_room
                     BEGIN SELECT RAISE(FAIL, 'blocked update'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .use_vehicle_interact_action(1, &action_req(QUIT_BUTTON))
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(alice_rx, MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, crate::ERROR_UNKNOWN);
        assert_eq!(
            state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&uid].seats,
            vec![Some(alice.id), None]
        );
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch("DROP TRIGGER fail_vehicle_update;")?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .use_vehicle_interact_action(1, &action_req(QUIT_BUTTON))
            .await
            .unwrap();
        let rsp: UseInteractActionRes = response(alice_rx, MSG_USE_INTERACT_ACTION);
        assert_eq!(rsp.result, 0);
        assert_eq!(
            state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&uid].seats,
            vec![None, None]
        );
        let _ = bob_rx;
    }

    #[tokio::test]
    async fn repair_item_creates_zone_and_tick_heals_then_ends() {
        let (mut state, _root, guild_id, roles, mut rxs) = adapter_state().await;
        let [alice, _bob, _outsider] = roles;
        let [alice_rx, _bob_rx, _outsider_rx] = &mut rxs;
        hydrate_guild(&mut state, alice_rx).await;
        assign_slot(&mut state, guild_id, alice.id, 1, alice.id);
        set_role_pos(&mut state, 1, [0.0, 0.0, 0.0]);

        state
            .guild_vehicle_use_at(1, &vehicle_use_req(TANK_ITEM, 1), 1_000_000)
            .await
            .unwrap();
        let rsp: GuildVehicleUseRsp = response(alice_rx, MSG_GUILD_VEHICLE_USE);
        assert_eq!(rsp.result, 0);
        let vehicle_uid = state.war_machines.guild_state(guild_id).unwrap().vehicle_of[&alice.id];
        state
            .war_machines
            .site_mut(WAR_INSTANCE)
            .unwrap()
            .vehicles
            .get_mut(&vehicle_uid)
            .unwrap()
            .hp = 1000;

        state
            .guild_vehicle_use_at(1, &vehicle_use_req(REPAIR_ITEM, 1), 1_000_000)
            .await
            .unwrap();
        let rsp: GuildVehicleUseRsp = response(alice_rx, MSG_GUILD_VEHICLE_USE);
        assert_eq!(rsp.result, 0);
        assert_eq!(
            state.war_machines.guild_state(guild_id).unwrap().stock[&REPAIR_ITEM],
            0
        );
        let zone_uid = *state
            .war_machines
            .site(WAR_INSTANCE)
            .unwrap()
            .repair_zones
            .keys()
            .next()
            .unwrap();
        let zone = state.war_machines.site(WAR_INSTANCE).unwrap().repair_zones[&zone_uid].clone();
        assert_eq!(zone.end_ms, 1_030_000);

        state.tick_war_vehicles_at(1_001_000).await;
        let site = state.war_machines.site(WAR_INSTANCE).unwrap();
        assert_eq!(site.vehicles[&vehicle_uid].hp, 1020);
        assert_eq!(site.repairing.get(&vehicle_uid), Some(&zone_uid));

        state
            .war_machines
            .site_mut(WAR_INSTANCE)
            .unwrap()
            .vehicles
            .get_mut(&vehicle_uid)
            .unwrap()
            .hp = 1995;
        state.tick_war_vehicles_at(1_002_000).await;
        assert_eq!(
            state.war_machines.site(WAR_INSTANCE).unwrap().vehicles[&vehicle_uid].hp,
            2000
        );

        state.tick_war_vehicles_at(1_030_000).await;
        let site = state.war_machines.site(WAR_INSTANCE).unwrap();
        assert!(site.repair_zones[&zone_uid].removed);
        assert_eq!(site.repairing.get(&vehicle_uid), None);
        let room_blob = store(&state)
            .load_room(WAR_INSTANCE)
            .await
            .unwrap()
            .unwrap();
        let persisted: MachineSite = serde_json::from_slice(&room_blob).unwrap();
        assert!(persisted.repair_zones[&zone_uid].removed);
        assert_eq!(persisted.vehicles[&vehicle_uid].hp, 2000);
    }

    #[tokio::test]
    async fn missing_context_and_corrupt_room_fail_closed() {
        let (mut state, _root, guild_id, roles, mut rxs) = adapter_state().await;
        let [alice, _bob, _outsider] = roles;
        let [alice_rx, _bob_rx, _outsider_rx] = &mut rxs;
        hydrate_guild(&mut state, alice_rx).await;
        assign_slot(&mut state, guild_id, alice.id, 1, alice.id);

        state
            .territory_instances
            .get_mut(&WAR_INSTANCE)
            .unwrap()
            .settled = true;
        state
            .guild_vehicle_use(1, &vehicle_use_req(TANK_ITEM, 1))
            .await
            .unwrap();
        let rsp: GuildVehicleUseRsp = response(alice_rx, MSG_GUILD_VEHICLE_USE);
        assert_eq!(rsp.result, ERROR_FEATURE_UNAVAILABLE);
        assert_eq!(
            state.war_machines.guild_state(guild_id).unwrap().stock[&TANK_ITEM],
            3
        );
        assert!(state.war_machines.site(WAR_INSTANCE).is_none());
        state
            .territory_instances
            .get_mut(&WAR_INSTANCE)
            .unwrap()
            .settled = false;

        // Corrupt room row fails closed and is never overwritten.
        let corrupt = b"{\"vehicles\":".to_vec();
        store(&state)
            .save_room(WAR_INSTANCE, corrupt.clone())
            .await
            .unwrap();
        state.war_machines = WarMachineRuntime::default();
        state
            .guild_vehicle_use(1, &vehicle_use_req(TANK_ITEM, 1))
            .await
            .unwrap();
        let rsp: GuildVehicleUseRsp = response(alice_rx, MSG_GUILD_VEHICLE_USE);
        assert_eq!(rsp.result, crate::ERROR_UNKNOWN);
        assert_eq!(
            store(&state).load_room(WAR_INSTANCE).await.unwrap(),
            Some(corrupt.clone())
        );
        state.change_vehicle_seat(1, &seat_req(1)).await.unwrap();
        let rsp: ChangeVehicleSeatRes = response(alice_rx, MSG_CHANGE_VEHICLE_SEAT);
        assert_eq!(rsp.result, crate::ERROR_UNKNOWN);
        assert_eq!(
            store(&state).load_room(WAR_INSTANCE).await.unwrap(),
            Some(corrupt.clone())
        );
        assert!(state
            .npc_interact_vehicle(1, &interaction_req(1, SEAT_ACTION_DRIVER).encode_to_vec())
            .await
            .unwrap());
        let rsp: NpcInteractionRsp = response(alice_rx, crate::npc::INTERACTION);
        assert_eq!(rsp.result, crate::ERROR_UNKNOWN);
        assert_eq!(
            store(&state).load_room(WAR_INSTANCE).await.unwrap(),
            Some(corrupt)
        );
    }
}
