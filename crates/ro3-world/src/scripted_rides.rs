use prost::Message;
use ro3_data::{int, int_value, GameData, MapRegion, MapWorld};
use ro3_proto::romsg::{
    AoICarry, AoICarryInfo, AoIInfoSingle, AoIInfoTotal, AoIProperty, AoiAttrChange, Change3CNtf,
    ChangeVehicleSeatReq, ChangeVehicleSeatRes, EntityFaceToAll, InteractChangeNtf, InteractInfo,
    MovementChangeNtf, MovementInfo, MovementTransitionType, MovementType, MovementWalk,
    SyncVehicleReq, UseInteractActionReq, UseInteractActionRes, Vec3, WalkReq,
};

use super::{aoi, msg_id, scripted, war_projectiles, war_vehicles};
use crate::{distance_xz, facing_angle, LoopState};

const RIDE_TICK_MS: u64 = 100;
const RIDE_START_DELAY_MS: u64 = 1_500;
const RIDE_ALONE_DELAY_MS: u64 = 2_400;
const RIDE_EXIT_DELAY_MS: u64 = 2_500;
const DRIVE_LEG_SAMPLES: i32 = 100;
const SYNC_AOI_INFO: u32 = 31036;
const QUIT_STATUS_ACTION: i64 = 5004;

#[derive(Debug, Clone, Copy, PartialEq)]
struct RoutePosition {
    pos: [f32; 3],
    face: f32,
}

#[derive(Debug, Clone)]
struct RideRoute {
    points: Vec<[f32; 3]>,
    cumulative: Vec<f32>,
    length: f32,
}

impl RideRoute {
    fn new(points: &[[f32; 3]]) -> Option<Self> {
        if points.len() < 2
            || !points
                .iter()
                .flatten()
                .all(|coordinate| coordinate.is_finite())
        {
            return None;
        }
        let mut cumulative = Vec::with_capacity(points.len());
        let mut length = 0.0;
        cumulative.push(0.0);
        for pair in points.windows(2) {
            length += distance_xz(pair[0], pair[1]);
            cumulative.push(length);
        }
        if !length.is_finite() || length <= 0.0 {
            return None;
        }
        Some(Self {
            points: points.to_vec(),
            cumulative,
            length,
        })
    }

    fn at(&self, metres: f32) -> RoutePosition {
        let left = if metres.is_finite() {
            metres.max(0.0)
        } else {
            0.0
        };
        for index in 1..self.points.len() {
            let from = self.points[index - 1];
            let to = self.points[index];
            let segment = self.cumulative[index] - self.cumulative[index - 1];
            let face = facing_angle(from[0], from[2], to[0], to[2]);
            if left <= segment || index + 1 == self.points.len() {
                let ratio = if segment <= 0.0 {
                    1.0
                } else {
                    (left / segment).min(1.0)
                };
                return RoutePosition {
                    pos: [
                        from[0] + (to[0] - from[0]) * ratio,
                        from[1] + (to[1] - from[1]) * ratio,
                        from[2] + (to[2] - from[2]) * ratio,
                    ],
                    face,
                };
            }
        }
        RoutePosition {
            pos: self.points[0],
            face: 0.0,
        }
    }

    fn leg(&self, metres: f32) -> (usize, [f32; 3], [f32; 3]) {
        let mut left = if metres.is_finite() {
            metres.max(0.0)
        } else {
            0.0
        };
        for index in 1..self.points.len() {
            let segment = self.cumulative[index] - self.cumulative[index - 1];
            if left < segment || index + 1 == self.points.len() {
                return (index - 1, self.points[index - 1], self.points[index]);
            }
            left -= segment;
        }
        (0, self.points[0], self.points[0])
    }

    fn corners(&self, from: f32, to: f32) -> Vec<RoutePosition> {
        let mut corners = Vec::new();
        for (index, &reached) in self.cumulative.iter().enumerate() {
            if index > 0 && reached > from && reached < to {
                corners.push(self.at(reached));
            }
        }
        corners
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RidePhase {
    Route,
    Driving,
    ExitHold,
}

#[derive(Debug, Clone)]
pub(super) struct RideRun {
    instance_id: i64,
    scene: i64,
    generation: u64,
    carrier_uid: u64,
    spec: scripted::Ride,
    route: Option<RideRoute>,
    pub(super) phase: RidePhase,
    pub(super) start_at_ms: u64,
    pub(super) duration_ms: u64,
    walked: f32,
    leg: usize,
    speed_cm: i32,
    speed_sent: bool,
    pub(super) due_at_ms: u64,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct RideSeat {
    pub(super) instance_id: i64,
    pub(super) actor_uid: u64,
    actor_npc: i32,
    interaction: i64,
    status: i32,
    seat_index: i32,
    seat_type: i64,
    change_3c: i64,
    previous_pos: [f32; 3],
}

pub(super) fn vehicle_seat_rows(data: &GameData, npc_id: i32) -> Option<Vec<i64>> {
    let npc = data.row("NPCConfig", i64::from(npc_id))?;
    if int(npc, "_iNPCSubType") != 103 {
        return None;
    }
    let vehicle = data.row("VehicleConfig", int(npc, "_iSubTypeValue"))?;
    let seats = vehicle.get("_kSeats")?.as_array()?;
    Some(seats.iter().filter_map(int_value).collect())
}

fn carrier_speed_cm(data: &GameData, npc_id: i32, percent: i32) -> Option<i32> {
    if percent <= 0 {
        return None;
    }
    let npc = data.row("NPCConfig", i64::from(npc_id))?;
    let unit = data.row("UnitConfig", int(npc, "_iUnitID"))?;
    let speed = unit.get("_fSpeed").and_then(ro3_data::number)?;
    let speed = speed * f64::from(percent) / 100.0;
    if !speed.is_finite() || speed <= 0.0 || speed > f64::from(i32::MAX) {
        return None;
    }
    Some(speed.round_ties_even() as i32)
}

fn ride_interaction(
    data: &GameData,
    npc_id: i32,
    interaction_id: i64,
) -> Option<(i32, i32, i64, i64)> {
    let interaction = data.row("NPCInteractConfig", interaction_id)?;
    let status_id = int(interaction, "_iStatusID");
    let status = data.row("GameplayStatusConfig", status_id)?;
    if int(status, "_iStatusType") != 3 {
        return None;
    }
    let seat_index = i32::try_from(int(interaction, "_iStatusLocation") - 1).ok()?;
    let seat_rows = vehicle_seat_rows(data, npc_id)?;
    let seat_id = *seat_rows.get(usize::try_from(seat_index).ok()?)?;
    let seat = data.row("VehicleSeatConfig", seat_id)?;
    Some((
        i32::try_from(status_id).ok()?,
        seat_index,
        int(seat, "_iType"),
        int(seat, "_iChange3C"),
    ))
}

fn actor_has_ride_interaction(data: &GameData, npc_id: i32) -> bool {
    data.row("NPCConfig", i64::from(npc_id))
        .and_then(|row| row.get("_iInteractID"))
        .and_then(serde_json::Value::as_array)
        .is_some_and(|interactions| {
            interactions
                .iter()
                .filter_map(int_value)
                .any(|interaction| ride_interaction(data, npc_id, interaction).is_some())
        })
}

pub(super) fn validate_scripted_ride(
    data: &GameData,
    map: &MapWorld,
    actors: &[scripted::SceneActor],
    ride: scripted::Ride,
) -> bool {
    if ride.speed_percent <= 0
        || ride.route == 0 && ride.drive_to == 0
        || ride.alone && ride.route == 0
    {
        return false;
    }
    if ride.route > 0
        && map
            .guide_paths
            .get(&ride.route)
            .and_then(|points| RideRoute::new(points))
            .is_none()
    {
        return false;
    }
    if ride.drive_to > 0 && !map.regions.contains_key(&ride.drive_to) {
        return false;
    }
    let has_carrier = actors
        .iter()
        .any(|actor| carrier_speed_cm(data, actor.npc, ride.speed_percent).is_some());
    has_carrier
        && (ride.drive_to == 0
            || actors.iter().any(|actor| {
                vehicle_seat_rows(data, actor.npc).is_some_and(|seats| !seats.is_empty())
                    && actor_has_ride_interaction(data, actor.npc)
            }))
}

fn contains_action(value: &serde_json::Value, action: i64) -> bool {
    match value {
        serde_json::Value::Array(values) => {
            values.iter().any(|value| contains_action(value, action))
        }
        _ => int_value(value) == Some(action),
    }
}

fn is_quit_button(data: &GameData, seat: RideSeat, button_id: i64) -> bool {
    let Some(npc) = data.row("NPCConfig", i64::from(seat.actor_npc)) else {
        return false;
    };
    let Some(vehicle) = data.row("VehicleConfig", int(npc, "_iSubTypeValue")) else {
        return false;
    };
    let Some(seat_id) = vehicle
        .get("_kSeats")
        .and_then(serde_json::Value::as_array)
        .and_then(|seats| seats.get(usize::try_from(seat.seat_index).ok()?))
        .and_then(int_value)
    else {
        return false;
    };
    let Some(seat_row) = data.row("VehicleSeatConfig", seat_id) else {
        return false;
    };
    let allowed = seat_row
        .get("_kGameplayBtnId")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|buttons| {
            buttons
                .iter()
                .any(|button| int_value(button) == Some(button_id))
        });
    allowed
        && data
            .row("GameplayStatusButtonConfig", button_id)
            .is_some_and(|button| {
                int(button, "_iButtonFuncType") == 0
                    && button
                        .get("_kAction")
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|actions| {
                            actions
                                .iter()
                                .any(|action| contains_action(action, QUIT_STATUS_ACTION))
                        })
                    && data
                        .row("ActionConfig", QUIT_STATUS_ACTION)
                        .is_some_and(|action| {
                            action
                                .get("_iFunctionName")
                                .and_then(serde_json::Value::as_str)
                                == Some("QuitStatus")
                        })
            })
}

fn reached_along(region: &MapRegion, from: [f32; 3], to: [f32; 3], sample: bool) -> bool {
    if region.contains(to) {
        return true;
    }
    if !sample || !from.iter().chain(&to).all(|value| value.is_finite()) {
        return false;
    }
    let dx = to[0] - from[0];
    let dz = to[2] - from[2];
    let steps = (dx * dx + dz * dz).sqrt().ceil() as i32;
    let steps = steps.min(DRIVE_LEG_SAMPLES);
    for index in 1..steps {
        let ratio = index as f32 / steps as f32;
        if region.contains([
            from[0] + dx * ratio,
            from[1] + (to[1] - from[1]) * ratio,
            from[2] + dz * ratio,
        ]) {
            return true;
        }
    }
    false
}

impl LoopState {
    pub(super) fn try_start_scripted_ride(
        &mut self,
        instance_id: i64,
        carrier_uid: Option<u64>,
    ) -> bool {
        if self.scripted_rides.contains_key(&instance_id) {
            return true;
        }
        let (scene, generation, actor, spec) = {
            let Some(script) = self.instance_scripts.get(&instance_id) else {
                return false;
            };
            let Some(step) = script.scene.steps.get(script.step).cloned() else {
                return false;
            };
            let Some(spec) = step.mechanics.ride else {
                return false;
            };
            let Some(carrier) = carrier_uid.or_else(|| {
                self.scripted_ride_seats
                    .values()
                    .filter_map(|seat| (seat.instance_id == instance_id).then_some(seat.actor_uid))
                    .min()
            }) else {
                return false;
            };
            let Some(actor) = script.actors.get(carrier).cloned() else {
                return false;
            };
            (script.scene.id, script.step_generation, actor, spec)
        };
        let carrier_uid = actor.uid;
        let data = self.world_data.data();
        let Some(speed_cm) = carrier_speed_cm(data.as_ref(), actor.npc(), spec.speed_percent)
        else {
            return false;
        };
        let route = if spec.route > 0 {
            let map = self.world_data.map(scene);
            let Some(points) = map.guide_paths.get(&spec.route) else {
                return false;
            };
            let Some(route) = RideRoute::new(points) else {
                return false;
            };
            Some(route)
        } else {
            None
        };
        if route.is_none() && spec.drive_to == 0 {
            return false;
        }
        let seated = self
            .scripted_ride_seats
            .values()
            .any(|seat| seat.instance_id == instance_id && seat.actor_uid == carrier_uid);
        if route.is_none() && !seated {
            return false;
        }
        let now = crate::now_ms();
        let delay = if route.is_some() {
            if seated {
                RIDE_START_DELAY_MS
            } else if spec.alone {
                RIDE_ALONE_DELAY_MS
            } else {
                0
            }
        } else {
            0
        };
        let duration_ms = route.as_ref().map_or(0, |route| {
            ((f64::from(route.length) / (f64::from(speed_cm) / 100.0)) * 1_000.0)
                .floor()
                .max(1.0) as u64
        });
        if spec.alone && route.is_some() {
            let mut actors = self
                .instance_scripts
                .get_mut(&instance_id)
                .map(|script| std::mem::take(&mut script.actors))
                .unwrap_or_default();
            let world_data = self.world_data.clone();
            let resolver = scripted::LoopActorResolver {
                world_data: world_data.as_ref(),
                scene,
            };
            let mut serial = self.buff_serial;
            let _ = actors.clear_runtime_buffs(
                carrier_uid,
                &resolver,
                self,
                scene,
                instance_id,
                &mut serial,
                now,
            );
            self.buff_serial = serial;
            if let Some(script) = self.instance_scripts.get_mut(&instance_id) {
                script.actors = actors;
            }
        }
        let has_route = route.is_some();
        let mut run = RideRun {
            instance_id,
            scene,
            generation,
            carrier_uid,
            spec,
            route,
            phase: if has_route {
                RidePhase::Route
            } else {
                RidePhase::Driving
            },
            start_at_ms: now.saturating_add(delay),
            duration_ms,
            walked: -1.0,
            leg: usize::MAX,
            speed_cm,
            speed_sent: false,
            due_at_ms: now.saturating_add(delay),
        };
        if !has_route {
            self.send_carrier_speed(&run);
            run.speed_sent = true;
        }
        self.scripted_rides.insert(instance_id, run);
        true
    }

    pub(super) fn board_scripted_ride(
        &mut self,
        session_id: u64,
        instance_id: i64,
        actor_uid: u64,
        interaction_id: i32,
    ) -> bool {
        if self.scripted_ride_seats.contains_key(&session_id)
            || self.scripted_cannons.contains_key(&session_id)
        {
            return false;
        }
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return false;
        };
        if role.instance_id != instance_id || role.scene_loading || role.dead {
            return false;
        }
        let data = self.world_data.data();
        let Some(script) = self.instance_scripts.get(&instance_id) else {
            return false;
        };
        let Some(step) = script.scene.steps.get(script.step) else {
            return false;
        };
        if step.mechanics.ride.is_none()
            || !step_waits_on_interaction(step, i64::from(interaction_id), data.as_ref())
            || script.actors.get(actor_uid).is_none()
        {
            return false;
        }
        let Some(actor) = script.actors.get(actor_uid) else {
            return false;
        };
        let Some(actor_row) = data.row("NPCConfig", i64::from(actor.npc())) else {
            return false;
        };
        let allowed = actor_row
            .get("_iInteractID")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|ids| {
                ids.iter()
                    .any(|id| int_value(id) == Some(i64::from(interaction_id)))
            });
        let Some((status, seat_index, seat_type, change_3c)) =
            ride_interaction(data.as_ref(), actor.npc(), i64::from(interaction_id))
        else {
            return false;
        };
        let Some(seat_rows) = vehicle_seat_rows(data.as_ref(), actor.npc()) else {
            return false;
        };
        if !allowed
            || usize::try_from(seat_index)
                .ok()
                .and_then(|index| seat_rows.get(index))
                .is_none()
            || self.scripted_ride_seats.values().any(|seat| {
                seat.instance_id == instance_id
                    && seat.actor_uid == actor_uid
                    && seat.seat_index == seat_index
            })
        {
            return false;
        }
        let seat = RideSeat {
            instance_id,
            actor_uid,
            actor_npc: actor.npc(),
            interaction: i64::from(interaction_id),
            status,
            seat_index,
            seat_type,
            change_3c,
            previous_pos: role.pos,
        };
        self.scripted_ride_seats.insert(session_id, seat);
        self.send_scripted_ride_carry(session_id, seat, true);
        self.send_scripted_ride_status(session_id, seat);
        self.send_game(
            session_id,
            war_vehicles::MSG_CHANGE_3C_NTF,
            &Change3CNtf {
                cfg_id: change_3c as i32,
            },
        );
        true
    }

    fn send_scripted_ride_status(&self, session_id: u64, seat: RideSeat) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let notify = InteractChangeNtf {
            uid: role.row.id,
            data_info: Some(InteractInfo {
                e_type: ro3_proto::romsg::interact_info::EState::Vehicle as i32,
                state_id: i64::from(seat.status),
                interact_config_id: seat.interaction as i32,
                active_obj_id: seat.actor_uid as i64,
                ..Default::default()
            }),
            ..Default::default()
        };
        self.send_game(
            session_id,
            war_projectiles::MSG_INTERACT_CHANGE_NTF,
            &notify,
        );
        self.broadcast_role(
            role.scene,
            role.row.id,
            session_id,
            war_projectiles::MSG_INTERACT_CHANGE_NTF,
            &notify,
        );
    }

    fn send_scripted_ride_carry(&self, session_id: u64, seat: RideSeat, seated: bool) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let rider = AoICarry {
            id: role.row.id as u64,
            carry_slot: seat.seat_index,
            carry_offset: Some(Vec3::default()),
            carry_type: seat.seat_type as i32,
        };
        let total = AoIInfoTotal {
            aoi_data: vec![
                AoIInfoSingle {
                    entity_uuid: role.row.id as u64,
                    carry_info: Some(AoICarryInfo {
                        be_carried: Some(AoICarry {
                            id: if seated { seat.actor_uid } else { 0 },
                            carry_slot: seat.seat_index,
                            carry_offset: Some(Vec3::default()),
                            carry_type: seat.seat_type as i32,
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                AoIInfoSingle {
                    entity_uuid: seat.actor_uid,
                    carry_info: Some(AoICarryInfo {
                        add_carries: if seated { vec![rider] } else { Vec::new() },
                        remove_carries: if seated { Vec::new() } else { vec![rider] },
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ],
            ao_i_tick_ms: 50,
            tick_now_ms: crate::now_ms(),
            ..Default::default()
        };
        self.send_game(session_id, SYNC_AOI_INFO, &total);
        if let Some(members) = self.scenes.get(&role.scene) {
            for member in members {
                if *member == session_id {
                    continue;
                }
                let visible = self
                    .sessions
                    .get(member)
                    .and_then(|session| session.role.as_ref())
                    .is_some_and(|viewer| {
                        !viewer.scene_loading
                            && viewer.instance_id == seat.instance_id
                            && aoi::within_leave(role.pos, viewer.pos)
                    });
                if visible {
                    self.send_game(*member, SYNC_AOI_INFO, &total);
                }
            }
        }
    }

    pub(super) fn exit_scripted_ride(&mut self, session_id: u64) {
        let Some(seat) = self.scripted_ride_seats.remove(&session_id) else {
            return;
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return;
        };
        let notify = InteractChangeNtf {
            uid: role.row.id,
            data_info: Some(InteractInfo {
                e_type: ro3_proto::romsg::interact_info::EState::Idle as i32,
                active_obj_id: seat.actor_uid as i64,
                ..Default::default()
            }),
            ..Default::default()
        };
        self.send_game(
            session_id,
            war_projectiles::MSG_INTERACT_CHANGE_NTF,
            &notify,
        );
        self.broadcast_role(
            role.scene,
            role.row.id,
            session_id,
            war_projectiles::MSG_INTERACT_CHANGE_NTF,
            &notify,
        );
        self.send_scripted_ride_carry(session_id, seat, false);
    }

    pub(super) fn exit_scripted_rides_for_instance(&mut self, instance_id: i64) {
        let mut sessions = self
            .scripted_ride_seats
            .iter()
            .filter_map(|(session_id, seat)| {
                (seat.instance_id == instance_id).then_some(*session_id)
            })
            .collect::<Vec<_>>();
        sessions.sort_unstable();
        for session_id in sessions {
            self.exit_scripted_ride(session_id);
        }
        self.scripted_rides.remove(&instance_id);
    }

    pub(super) fn scripted_ride_holds(&self, session_id: u64) -> bool {
        let Some(seat) = self.scripted_ride_seats.get(&session_id) else {
            return false;
        };
        self.scripted_rides
            .get(&seat.instance_id)
            .is_some_and(|run| run.spec.drive_to > 0 && run.phase != RidePhase::ExitHold)
            || self
                .instance_scripts
                .get(&seat.instance_id)
                .is_some_and(|script| {
                    script
                        .scene
                        .steps
                        .get(script.step)
                        .and_then(|step| step.mechanics.ride)
                        .is_some_and(|ride| ride.drive_to > 0)
                })
    }

    pub(super) fn scripted_ride_action(&mut self, session_id: u64, body: &[u8]) -> bool {
        let Some(seat) = self.scripted_ride_seats.get(&session_id).copied() else {
            return false;
        };
        let still_here = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_some_and(|role| role.instance_id == seat.instance_id && !role.scene_loading)
            && self
                .instance_scripts
                .get(&seat.instance_id)
                .is_some_and(|script| script.actors.get(seat.actor_uid).is_some());
        let request = UseInteractActionReq::decode(body).ok();
        let result = if !still_here || self.scripted_ride_holds(session_id) {
            crate::war_machines::ERROR_NPC_PARAMETER
        } else if request.is_some_and(|request| {
            is_quit_button(self.world_data.data().as_ref(), seat, request.button_id)
        }) {
            self.exit_scripted_ride(session_id);
            0
        } else {
            crate::war_machines::ERROR_NPC_PARAMETER
        };
        self.send_game(
            session_id,
            war_vehicles::MSG_USE_INTERACT_ACTION,
            &UseInteractActionRes { result },
        );
        true
    }

    pub(super) fn scripted_ride_change_seat(&mut self, session_id: u64, body: &[u8]) -> bool {
        let Some(current) = self.scripted_ride_seats.get(&session_id).copied() else {
            return false;
        };
        let Ok(request) = ChangeVehicleSeatReq::decode(body) else {
            self.send_game(
                session_id,
                war_vehicles::MSG_CHANGE_VEHICLE_SEAT,
                &ChangeVehicleSeatRes {
                    seat_idx: 0,
                    result: crate::war_machines::ERROR_NPC_PARAMETER,
                },
            );
            return true;
        };
        let data = self.world_data.data();
        let seat_rows = vehicle_seat_rows(data.as_ref(), current.actor_npc).unwrap_or_default();
        let target = usize::try_from(request.seat_idx)
            .ok()
            .and_then(|index| seat_rows.get(index).copied());
        let target_row = target.and_then(|seat| data.row("VehicleSeatConfig", seat));
        let allowed = target.is_some()
            && request.seat_idx != current.seat_index
            && self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|role| role.instance_id == current.instance_id && !role.scene_loading)
            && !self.scripted_ride_seats.values().any(|seat| {
                seat.instance_id == current.instance_id
                    && seat.actor_uid == current.actor_uid
                    && seat.seat_index == request.seat_idx
            })
            && self
                .instance_scripts
                .get(&current.instance_id)
                .is_some_and(|script| script.actors.get(current.actor_uid).is_some());
        let Some(target_row) = target_row.filter(|_| allowed) else {
            self.send_game(
                session_id,
                war_vehicles::MSG_CHANGE_VEHICLE_SEAT,
                &ChangeVehicleSeatRes {
                    seat_idx: request.seat_idx,
                    result: crate::war_machines::ERROR_NPC_PARAMETER,
                },
            );
            return true;
        };
        let next = RideSeat {
            seat_index: request.seat_idx,
            seat_type: int(target_row, "_iType"),
            change_3c: int(target_row, "_iChange3C"),
            ..current
        };
        self.scripted_ride_seats.insert(session_id, next);
        self.send_game(
            session_id,
            war_vehicles::MSG_CHANGE_VEHICLE_SEAT,
            &ChangeVehicleSeatRes {
                seat_idx: request.seat_idx,
                result: 0,
            },
        );
        self.send_game(
            session_id,
            war_vehicles::MSG_CHANGE_3C_NTF,
            &Change3CNtf {
                cfg_id: next.change_3c as i32,
            },
        );
        true
    }

    pub(super) fn scripted_ride_sync_face(&mut self, session_id: u64, body: &[u8]) -> bool {
        let Some(seat) = self.scripted_ride_seats.get(&session_id).copied() else {
            return false;
        };
        let Ok(request) = SyncVehicleReq::decode(body) else {
            return true;
        };
        if seat.seat_index != 0
            || self
                .scripted_rides
                .get(&seat.instance_id)
                .is_none_or(|run| run.carrier_uid != seat.actor_uid)
            || self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .is_none_or(|role| role.instance_id != seat.instance_id || role.scene_loading)
        {
            return true;
        }
        if !request.face.is_finite() || !(0.0..=360.0).contains(&request.face) {
            self.metrics
                .ride_invalid_face_refused
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return true;
        }
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return true;
        };
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.face = request.face;
            crate::mark_checkpoint_dirty(role);
        }
        let mut actors = self
            .instance_scripts
            .get_mut(&seat.instance_id)
            .map(|script| std::mem::take(&mut script.actors))
            .unwrap_or_default();
        if let Some(mut placement) = actors.placement(seat.actor_uid) {
            placement.face = request.face;
            let _ = actors.move_runtime_actor(seat.actor_uid, placement);
            if let Some(unit) = self.monsters.get_mut(&(seat.actor_uid as i64)) {
                unit.face = request.face;
            }
            let notify = EntityFaceToAll {
                entity_id: seat.actor_uid,
                face: request.face,
                force: false,
            };
            self.broadcast_scene_at_instance(
                role.scene,
                seat.instance_id,
                placement.pos,
                0,
                msg_id::ENTITY_FACE_TO_ALL,
                &notify,
            );
        }
        if let Some(script) = self.instance_scripts.get_mut(&seat.instance_id) {
            script.actors = actors;
        }
        let notify = EntityFaceToAll {
            entity_id: role.row.id as u64,
            face: request.face,
            force: false,
        };
        self.broadcast_role(
            role.scene,
            role.row.id,
            0,
            msg_id::ENTITY_FACE_TO_ALL,
            &notify,
        );
        true
    }

    pub(super) fn scripted_ride_controls_walk(&self, session_id: u64) -> bool {
        let Some(seat) = self.scripted_ride_seats.get(&session_id) else {
            return false;
        };
        seat.seat_index == 0
            && self
                .scripted_rides
                .get(&seat.instance_id)
                .is_some_and(|run| {
                    run.carrier_uid == seat.actor_uid && run.phase != RidePhase::ExitHold
                })
    }

    pub(super) fn send_scripted_ride_states(&self, viewer_id: u64) {
        let Some(viewer) = self
            .sessions
            .get(&viewer_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let mut seats = self.scripted_ride_seats.iter().collect::<Vec<_>>();
        seats.sort_by_key(|(session_id, _)| **session_id);
        for (&session_id, seat) in seats {
            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
            else {
                continue;
            };
            if role.scene != viewer.scene
                || role.instance_id != viewer.instance_id
                || role.scene_loading
            {
                continue;
            }
            let notify = InteractChangeNtf {
                uid: role.row.id,
                data_info: Some(InteractInfo {
                    e_type: ro3_proto::romsg::interact_info::EState::Vehicle as i32,
                    state_id: i64::from(seat.status),
                    interact_config_id: seat.interaction as i32,
                    active_obj_id: seat.actor_uid as i64,
                    ..Default::default()
                }),
                ..Default::default()
            };
            self.send_game(viewer_id, war_projectiles::MSG_INTERACT_CHANGE_NTF, &notify);
        }
    }

    fn carrier_placement(
        &self,
        run: &RideRun,
        at: RoutePosition,
    ) -> Option<scripted::ActorPlacement> {
        let script = self.instance_scripts.get(&run.instance_id)?;
        let mut placement = script.actors.placement(run.carrier_uid)?;
        placement.pos = at.pos;
        placement.face = at.face;
        Some(placement)
    }

    fn move_carrier(&mut self, run: &RideRun, at: RoutePosition) -> Option<[f32; 3]> {
        let placement = self.carrier_placement(run, at)?;
        let mut actors = self
            .instance_scripts
            .get_mut(&run.instance_id)?
            .actors
            .clone();
        actors.move_runtime_actor(run.carrier_uid, placement)?;
        if let Some(script) = self.instance_scripts.get_mut(&run.instance_id) {
            script.actors = actors;
        }
        if let Some(unit) = self.monsters.get_mut(&(run.carrier_uid as i64)) {
            unit.pos = placement.pos;
            unit.face = placement.face;
        }
        Some(placement.pos)
    }

    fn send_carrier_speed(&self, run: &RideRun) {
        let Some(script) = self.instance_scripts.get(&run.instance_id) else {
            return;
        };
        let Some(placement) = script.actors.placement(run.carrier_uid) else {
            return;
        };
        let notify = AoiAttrChange {
            entity_uuid: run.carrier_uid,
            property: vec![AoIProperty {
                idx: 113,
                data: i64::from(run.speed_cm),
                base_data: i64::from(run.speed_cm),
            }],
            ..Default::default()
        };
        self.broadcast_scene_at_instance(
            run.scene,
            run.instance_id,
            placement.pos,
            0,
            msg_id::AOI_ATTR_CHANGE,
            &notify,
        );
    }

    fn walk_carrier_leg(&self, run: &RideRun) {
        let Some(route) = run.route.as_ref() else {
            return;
        };
        let (_, from, to) = route.leg(run.walked);
        let speed = run.speed_cm as f32 / 100.0;
        let face = facing_angle(from[0], from[2], to[0], to[2]);
        let seated_driver = self.scripted_ride_seats.values().any(|seat| {
            seat.instance_id == run.instance_id
                && seat.actor_uid == run.carrier_uid
                && seat.seat_index == 0
        });
        let notify = if seated_driver {
            MovementChangeNtf {
                uid: run.carrier_uid as i64,
                trans_type: MovementTransitionType::MoveTransServerControl as i32,
                movement_info: Some(MovementInfo {
                    pos: Some(Vec3 {
                        x: to[0],
                        y: to[1],
                        z: to[2],
                    }),
                    server_time: crate::now_ms() as i64,
                    face,
                    ..Default::default()
                }),
            }
        } else {
            let duration = ((distance_xz(from, to) / speed) * 1_000.0).ceil().max(1.0) as i32;
            MovementChangeNtf {
                uid: run.carrier_uid as i64,
                trans_type: MovementTransitionType::MoveTransNormal as i32,
                movement_info: Some(MovementInfo {
                    pos: Some(Vec3 {
                        x: from[0],
                        y: from[1],
                        z: from[2],
                    }),
                    server_time: crate::now_ms() as i64,
                    move_duration: duration,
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
            }
        };
        self.broadcast_scene_at_instance(
            run.scene,
            run.instance_id,
            to,
            0,
            msg_id::MOVEMENT_CHANGE,
            &notify,
        );
    }

    fn move_ride_participants(&mut self, run: &RideRun, at: RoutePosition) {
        if run.spec.alone {
            return;
        }
        let mut members = self
            .sessions
            .iter()
            .filter_map(|(session_id, session)| {
                let role = session.role.as_ref()?;
                (role.instance_id == run.instance_id
                    && role.scene == run.scene
                    && !role.scene_loading
                    && !role.dead)
                    .then_some(*session_id)
            })
            .collect::<Vec<_>>();
        members.sort_unstable();
        for session_id in members {
            let seated = self
                .scripted_ride_seats
                .get(&session_id)
                .is_some_and(|seat| {
                    seat.instance_id == run.instance_id && seat.actor_uid == run.carrier_uid
                });
            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .cloned()
            else {
                continue;
            };
            let previous = role.pos;
            if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                role.pos = at.pos;
                role.face = at.face;
                crate::mark_checkpoint_dirty(role);
            }
            if let Some(seat) = self.scripted_ride_seats.get_mut(&session_id) {
                seat.previous_pos = at.pos;
            }
            if seated {
                continue;
            }
            self.send_game(
                session_id,
                msg_id::MOVEMENT_CHANGE,
                &crate::movement_at(
                    role.row.id,
                    at.pos,
                    at.face,
                    MovementTransitionType::MoveTransServerControl,
                ),
            );
            let walk = WalkReq {
                pos: Some(Vec3 {
                    x: at.pos[0],
                    y: at.pos[1],
                    z: at.pos[2],
                }),
                dir: at.face,
                face: at.face,
                speed_rate: 1.0,
                ..Default::default()
            };
            let movement =
                crate::movement_change(role.row.id, previous, at.pos, &walk, role.speed_cm);
            self.broadcast_role(
                role.scene,
                role.row.id,
                session_id,
                msg_id::MOVEMENT_CHANGE,
                &movement,
            );
        }
    }

    fn finish_scripted_ride(&mut self, instance_id: i64, now: u64) {
        let Some(mut run) = self.scripted_rides.get(&instance_id).cloned() else {
            return;
        };
        let seated = self
            .scripted_ride_seats
            .values()
            .any(|seat| seat.instance_id == instance_id);
        let mut sessions = self
            .scripted_ride_seats
            .iter()
            .filter_map(|(session_id, seat)| {
                (seat.instance_id == instance_id).then_some(*session_id)
            })
            .collect::<Vec<_>>();
        sessions.sort_unstable();
        for session_id in sessions {
            self.exit_scripted_ride(session_id);
        }
        if seated {
            run.phase = RidePhase::ExitHold;
            run.due_at_ms = now.saturating_add(RIDE_EXIT_DELAY_MS);
            self.scripted_rides.insert(instance_id, run);
        } else {
            self.scripted_rides.remove(&instance_id);
            self.advance_script_instance_with_carrier(instance_id, None, true);
        }
    }

    fn advance_scripted_ride(&mut self, instance_id: i64, now: u64) {
        let Some(mut run) = self.scripted_rides.get(&instance_id).cloned() else {
            return;
        };
        if now < run.due_at_ms {
            return;
        }
        let valid = self
            .instance_scripts
            .get(&instance_id)
            .is_some_and(|script| {
                script.scene.id == run.scene
                    && script.step_generation == run.generation
                    && script.step < script.scene.steps.len()
                    && script.actors.get(run.carrier_uid).is_some()
                    && !self.completed_instances.contains(&instance_id)
            });
        if !valid {
            self.scripted_rides.remove(&instance_id);
            return;
        }
        match run.phase {
            RidePhase::Route => {
                if !run.speed_sent {
                    self.send_carrier_speed(&run);
                    run.speed_sent = true;
                }
                let Some(route) = run.route.clone() else {
                    self.scripted_rides.remove(&instance_id);
                    return;
                };
                if now < run.start_at_ms {
                    run.due_at_ms = run.start_at_ms;
                    self.scripted_rides.insert(instance_id, run);
                    return;
                }
                let done = ((now.saturating_sub(run.start_at_ms) as f64)
                    / run.duration_ms.max(1) as f64)
                    .min(1.0);
                let walked = (done * f64::from(route.length)) as f32;
                let previous = if run.walked < 0.0 { 0.0 } else { run.walked };
                for corner in route.corners(previous, walked) {
                    let _ = self.move_carrier(&run, corner);
                    self.move_ride_participants(&run, corner);
                }
                let at = route.at(walked);
                let _ = self.move_carrier(&run, at);
                self.move_ride_participants(&run, at);
                run.walked = walked;
                let (leg, _, _) = route.leg(walked);
                if leg != run.leg {
                    run.leg = leg;
                    self.walk_carrier_leg(&run);
                }
                if done >= 1.0 {
                    if run.spec.alone {
                        let mut actors = self
                            .instance_scripts
                            .get_mut(&instance_id)
                            .map(|script| std::mem::take(&mut script.actors))
                            .unwrap_or_default();
                        if let Some(shown) = actors.res_show_runtime_actor(
                            run.carrier_uid,
                            self,
                            run.scene,
                            instance_id,
                            now,
                        ) {
                            run.carrier_uid = shown.uid;
                        }
                        if let Some(script) = self.instance_scripts.get_mut(&instance_id) {
                            script.actors = actors;
                        }
                    }
                    if run.spec.drive_to > 0
                        && self.scripted_ride_seats.values().any(|seat| {
                            seat.instance_id == instance_id && seat.actor_uid == run.carrier_uid
                        })
                    {
                        run.phase = RidePhase::Driving;
                        run.due_at_ms = u64::MAX;
                        self.scripted_rides.insert(instance_id, run);
                    } else {
                        self.finish_scripted_ride(instance_id, now);
                    }
                } else {
                    run.due_at_ms = now.saturating_add(RIDE_TICK_MS);
                    self.scripted_rides.insert(instance_id, run);
                }
            }
            RidePhase::Driving => {
                run.due_at_ms = u64::MAX;
                self.scripted_rides.insert(instance_id, run);
            }
            RidePhase::ExitHold => {
                self.scripted_rides.remove(&instance_id);
                self.advance_script_instance_with_carrier(instance_id, None, true);
            }
        }
    }

    pub(super) fn advance_scripted_rides(&mut self, now: u64) {
        let mut due = self
            .scripted_rides
            .iter()
            .filter_map(|(instance_id, run)| (run.due_at_ms <= now).then_some(*instance_id))
            .collect::<Vec<_>>();
        due.sort_unstable();
        for instance_id in due {
            self.advance_scripted_ride(instance_id, now);
        }
    }

    pub(super) fn scripted_ride_player_moved(&mut self, session_id: u64) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return;
        };
        let Some(run) = self.scripted_rides.get(&role.instance_id).cloned() else {
            return;
        };
        if run.phase != RidePhase::Driving {
            return;
        }
        let Some(seat) = self.scripted_ride_seats.get(&session_id).copied() else {
            return;
        };
        let driver = seat.actor_uid == run.carrier_uid && seat.seat_index == 0;
        let from = if driver { seat.previous_pos } else { role.pos };
        if driver {
            let at = RoutePosition {
                pos: role.pos,
                face: role.face,
            };
            let previous = self.carrier_placement(
                &run,
                RoutePosition {
                    pos: from,
                    face: role.face,
                },
            );
            let _ = self.move_carrier(&run, at);
            if let Some(previous) = previous {
                let walk = WalkReq {
                    pos: Some(Vec3 {
                        x: role.pos[0],
                        y: role.pos[1],
                        z: role.pos[2],
                    }),
                    dir: role.face,
                    face: role.face,
                    speed_rate: 1.0,
                    ..Default::default()
                };
                let movement = crate::movement_change(
                    role.row.id,
                    previous.pos,
                    role.pos,
                    &walk,
                    i64::from(run.speed_cm),
                );
                self.broadcast_role(
                    role.scene,
                    role.row.id,
                    session_id,
                    msg_id::MOVEMENT_CHANGE,
                    &movement,
                );
                let carrier = MovementChangeNtf {
                    uid: run.carrier_uid as i64,
                    trans_type: MovementTransitionType::MoveTransNormal as i32,
                    movement_info: movement.movement_info,
                };
                self.broadcast_scene_at_instance(
                    run.scene,
                    run.instance_id,
                    role.pos,
                    0,
                    msg_id::MOVEMENT_CHANGE,
                    &carrier,
                );
            }
        }
        if let Some(seat) = self.scripted_ride_seats.get_mut(&session_id) {
            seat.previous_pos = role.pos;
        }
        let reached = self
            .world_data
            .map(run.scene)
            .regions
            .get(&run.spec.drive_to)
            .is_some_and(|region| reached_along(region, from, role.pos, driver));
        if reached {
            self.finish_scripted_ride(run.instance_id, crate::now_ms());
        }
    }
}

fn step_waits_on_interaction(
    step: &scripted::ScriptedStep,
    interaction: i64,
    data: &GameData,
) -> bool {
    let message = scripted::interaction_dungeon_message(data, interaction as i32);
    step.complete.iter().any(|trigger| {
        trigger.is_interaction() && trigger.id == interaction
            || !trigger.is_interaction()
                && trigger.kind == scripted::TriggerKind::Message
                && Some(trigger.id) == message
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ride_route_interpolates_clamps_and_keeps_corners() {
        let route = RideRoute::new(&[[0.0, 0.0, 0.0], [3.0, 1.0, 4.0], [6.0, 2.0, 4.0]]).unwrap();
        assert_eq!(route.length, 8.0);
        let middle = route.at(2.5);
        assert_eq!(middle.pos, [1.5, 0.5, 2.0]);
        assert!((middle.face - 36.869_9).abs() < 0.001);
        assert_eq!(route.at(-1.0).pos, [0.0, 0.0, 0.0]);
        assert_eq!(route.at(100.0).pos, [6.0, 2.0, 4.0]);
        assert_eq!(route.leg(2.5), (0, [0.0, 0.0, 0.0], [3.0, 1.0, 4.0]));
        assert_eq!(route.leg(5.0), (1, [3.0, 1.0, 4.0], [6.0, 2.0, 4.0]));
        let corners = route.corners(1.0, 6.0);
        assert_eq!(corners.len(), 1);
        assert_eq!(corners[0].pos, [3.0, 1.0, 4.0]);
    }

    #[test]
    fn ride_route_rejects_short_non_finite_and_zero_length_paths() {
        assert!(RideRoute::new(&[[0.0, 0.0, 0.0]]).is_none());
        assert!(RideRoute::new(&[[0.0, 0.0, 0.0], [f32::NAN, 0.0, 0.0]]).is_none());
        assert!(RideRoute::new(&[[0.0, 0.0, 0.0], [0.0, 1.0, 0.0]]).is_none());
    }

    #[test]
    fn drive_region_checks_the_reported_leg_with_a_bound() {
        let region = MapRegion {
            id: 1,
            x: 5.0,
            y: 0.0,
            z: 0.0,
            width: 1.0,
            length: 1.0,
            actions: String::new(),
            shape: 1,
            direction: 0.0,
        };
        assert!(reached_along(
            &region,
            [0.0, 0.0, 0.0],
            [10.0, 0.0, 0.0],
            true
        ));
        assert!(!reached_along(
            &region,
            [0.0, 0.0, 0.0],
            [10.0, 0.0, 0.0],
            false
        ));
        assert!(!reached_along(
            &region,
            [0.0, 0.0, 0.0],
            [f32::NAN, 0.0, 0.0],
            true
        ));
    }
}
