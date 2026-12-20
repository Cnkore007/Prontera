//! Portal/Kafra interaction and live point query (`SceneService.InteractAsync`).

use ro3_data::{int_value, MapPoint, WorldNpc, WorldNpcKind};
use ro3_proto::romsg::{NpcInteractionReq, QueryCurrentNpcReq, Vec3};
use std::collections::HashSet;

pub const INTERACTION: u32 = 32700;
pub const QUERY_CURRENT_NPC: u32 = 31047;
pub const INTERACT_PORTAL: i32 = 8;
pub const INTERACT_KAFRA_TELEPORT: i32 = 9;
pub const ERROR_NPC_MISSING: i32 = 801;
pub const ERROR_NPC_TOO_FAR: i32 = 804;
pub const ERROR_NPC_PARAMETER: i32 = 806;
pub const ERROR_SWITCHING_SCENES: i32 = 284;
pub const ERROR_TELEPORT_DEAD: i32 = 828;

/// Upstream `SceneService.Near`: horizontal distance, 4 m plus 8 m client-lag slack.
pub const INTERACT_REACH: f32 = 12.0;

#[derive(Clone, Copy)]
pub struct InteractionState<'a> {
    pub npc: &'a WorldNpc,
    pub npc_row: Option<&'a serde_json::Value>,
    pub scene: i64,
    pub pos: [f32; 3],
    pub scene_loading: bool,
    pub dead: bool,
    pub kafra_destination: bool,
}

pub fn finite(pos: &Option<Vec3>) -> bool {
    pos.as_ref()
        .is_none_or(|pos| [pos.x, pos.y, pos.z].into_iter().all(f32::is_finite))
}

pub fn has_interaction(
    row: Option<&serde_json::Value>,
    interaction: i32,
    kind: WorldNpcKind,
) -> bool {
    interaction == INTERACT_KAFRA_TELEPORT && kind == WorldNpcKind::Kafra
        || row
            .and_then(|row| row.get("_iInteractID"))
            .and_then(serde_json::Value::as_array)
            .is_some_and(|ids| {
                ids.iter()
                    .any(|id| int_value(id) == Some(i64::from(interaction)))
            })
}

/// The exact upstream validation order; the caller always echoes the request, even on refusal.
pub fn validate_interaction(state: InteractionState<'_>, req: &NpcInteractionReq) -> i32 {
    if state.npc.scene != state.scene {
        ERROR_NPC_MISSING
    } else if state.scene_loading {
        ERROR_SWITCHING_SCENES
    } else if state.dead
        && matches!(
            req.interaction_id,
            INTERACT_PORTAL | INTERACT_KAFRA_TELEPORT
        )
    {
        ERROR_TELEPORT_DEAD
    } else if (req.scene_config_id != 0 && req.scene_config_id != state.scene) || !finite(&req.pos)
    {
        ERROR_NPC_PARAMETER
    } else if !near(state.pos, state.npc) {
        ERROR_NPC_TOO_FAR
    } else if !has_interaction(state.npc_row, req.interaction_id, state.npc.kind)
        || (req.interaction_id == INTERACT_KAFRA_TELEPORT && !state.kafra_destination)
    {
        ERROR_NPC_PARAMETER
    } else if !matches!(
        req.interaction_id,
        INTERACT_PORTAL | INTERACT_KAFRA_TELEPORT
    ) {
        ERROR_FEATURE_UNAVAILABLE
    } else {
        0
    }
}

fn near(pos: [f32; 3], npc: &WorldNpc) -> bool {
    let dx = pos[0] - npc.x;
    let dz = pos[2] - npc.z;
    dx * dx + dz * dz <= INTERACT_REACH * INTERACT_REACH
}

/// 31047 keeps request order, deduplicates before the upstream 256-id cap, and never
/// returns a monster spawn point unless a matching living monster still owns it.
pub fn query_points(
    req: &QueryCurrentNpcReq,
    npc_matches: impl Fn(i32) -> bool,
    monster_matches: impl Fn(i32) -> bool,
) -> Vec<i32> {
    let mut seen = HashSet::new();
    req.point_i_ds
        .iter()
        .copied()
        .filter(|point| seen.insert(*point))
        .take(256)
        .filter(|point| npc_matches(*point) || monster_matches(*point))
        .collect()
}

/// Resolve portal/Kafra travel to a concrete arrival, refusing unknown scenes and air portals.
pub fn travel_arrival(
    req: &NpcInteractionReq,
    npc: &WorldNpc,
    _current_map: &ro3_data::MapWorld,
    destination: Option<&ro3_data::MapWorld>,
) -> Option<(i64, Option<MapPoint>)> {
    let (scene, point) = match req.interaction_id {
        INTERACT_PORTAL => npc.target()?,
        INTERACT_KAFRA_TELEPORT => (req.target_scene_entry, 0),
        _ => return None,
    };
    if scene == 0 {
        return None;
    }
    let arrival = if let Some(target) = destination {
        if target.scene != scene {
            return None;
        }
        if req.interaction_id == INTERACT_PORTAL {
            target.portal(point).map(WorldNpc::arrival)
        } else {
            target.kafra_teleport_arrival()
        }
    } else {
        None
    };
    let target = destination?;
    let arrival = arrival.map(|arrival| {
        let grounded = ground(arrival, target);
        if req.interaction_id != INTERACT_PORTAL {
            return grounded;
        }
        let Some(nav) = &target.nav else {
            return grounded;
        };
        if nav.is_walkable(grounded.x, grounded.y, grounded.z) {
            return grounded;
        }
        if let Some([x, y, z]) = nav.walkable_near(grounded.x, grounded.y, grounded.z) {
            MapPoint {
                x,
                y,
                z,
                face: grounded.face,
            }
        } else {
            grounded
        }
    });
    Some((scene, arrival))
}

fn ground(point: MapPoint, map: &ro3_data::MapWorld) -> MapPoint {
    let Some(nav) = &map.nav else {
        return point;
    };
    let mut point = point;
    if let Some(y) = nav.walk_height(point.x, point.z, point.y) {
        point.y = y;
    }
    point
}

/// Inferred refusal for a valid interaction whose dialogue/script branch is not ported.
const ERROR_FEATURE_UNAVAILABLE: i32 = 28;

#[cfg(test)]
mod tests {
    use super::*;
    use ro3_data::WorldNpc;
    use serde_json::json;
    use std::sync::Arc;

    fn npc() -> WorldNpc {
        WorldNpc {
            uid: 1,
            scene: 10,
            kind: WorldNpcKind::Portal,
            npc_id: 7,
            name: "Portal".into(),
            camp: 1,
            x: 0.0,
            y: 0.0,
            z: 0.0,
            face: 0.0,
            is_kapula_arrival: false,
            entry: json!({"TravelPointID": 4, "TravelTargetInfoArray": [
                {"MapID": 20, "TravelPointID": 4}, {"MapID": 30, "TravelPointID": 5}
            ], "FootholdPos_x": 1, "FootholdPos_z": 2, "FootholdPosRot": 90}),
        }
    }

    fn req() -> NpcInteractionReq {
        NpcInteractionReq {
            npc_uid: 1,
            interaction_id: INTERACT_PORTAL,
            pos: Some(Vec3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            }),
            ..Default::default()
        }
    }

    fn state<'a>(npc: &'a WorldNpc) -> InteractionState<'a> {
        InteractionState {
            npc,
            npc_row: Some(&npc.entry),
            scene: 10,
            pos: [0.0, 0.0, 0.0],
            scene_loading: false,
            dead: false,
            kafra_destination: true,
        }
    }

    fn nav_destination(blocked: &[(i32, i32)]) -> ro3_data::MapWorld {
        let nav = Arc::new(
            ro3_data::nav::NavGrid::from_bytes(&ro3_data::nav::synthetic_grid(
                8,
                8,
                blocked,
                &[],
                0,
                &[],
            ))
            .unwrap(),
        );
        ro3_data::MapWorld {
            scene: 20,
            nav: Some(nav),
            ..Default::default()
        }
    }

    fn landing_portal(x: f32, y: f32, z: f32, face: f32) -> WorldNpc {
        let mut portal = npc();
        portal.scene = 20;
        portal.x = x;
        portal.y = y;
        portal.z = z;
        portal.entry["FootholdPos_x"] = json!(0);
        portal.entry["FootholdPos_y"] = json!(0);
        portal.entry["FootholdPos_z"] = json!(0);
        portal.entry["FootholdPosRot"] = json!(face);
        portal
    }

    #[test]
    fn validates_upstream_refusal_order_and_reach() {
        let mut npc = npc();
        assert_eq!(
            validate_interaction(state(&npc), &req()),
            ERROR_NPC_PARAMETER
        );
        let mut request = req();
        npc.entry
            .as_object_mut()
            .unwrap()
            .insert("_iInteractID".into(), json!([8]));
        let npc = WorldNpc {
            entry: npc.entry.clone(),
            ..npc
        };
        assert_eq!(validate_interaction(state(&npc), &request), 0);
        request.pos = Some(Vec3 {
            x: 0.0,
            y: 0.0,
            z: 12.0,
        });
        assert_eq!(validate_interaction(state(&npc), &request), 0);
        request.pos = Some(Vec3 {
            x: 0.0,
            y: 0.0,
            z: 12.1,
        });
        let mut far = state(&npc);
        far.pos = [0.0, 0.0, 12.1];
        assert!(!near(far.pos, &npc));
        assert_eq!(validate_interaction(far, &request), ERROR_NPC_TOO_FAR);
        request.pos = Some(Vec3 {
            x: f32::NAN,
            y: 0.0,
            z: 0.0,
        });
        assert_eq!(
            validate_interaction(state(&npc), &request),
            ERROR_NPC_PARAMETER
        );
        request.pos = None;
        let mut loading = state(&npc);
        loading.scene_loading = true;
        assert_eq!(
            validate_interaction(loading, &request),
            ERROR_SWITCHING_SCENES
        );
        let mut dead = state(&npc);
        dead.dead = true;
        assert_eq!(validate_interaction(dead, &request), ERROR_TELEPORT_DEAD);
        let mut foreign = state(&npc);
        foreign.scene = 11;
        assert_eq!(validate_interaction(foreign, &request), ERROR_NPC_MISSING);
        request.scene_config_id = 11;
        assert_eq!(
            validate_interaction(state(&npc), &request),
            ERROR_NPC_PARAMETER
        );
    }

    #[test]
    fn dialogue_is_not_acknowledged_and_kafra_allowlist_fails_closed() {
        let mut npc = npc();
        npc.entry
            .as_object_mut()
            .unwrap()
            .insert("_iInteractID".into(), json!([1, 8, 9]));
        let mut request = req();
        request.interaction_id = 1;
        assert_eq!(
            validate_interaction(state(&npc), &request),
            ERROR_FEATURE_UNAVAILABLE
        );
        request.interaction_id = INTERACT_KAFRA_TELEPORT;
        request.target_scene_entry = 20;
        let mut denied = state(&npc);
        denied.kafra_destination = false;
        assert_eq!(validate_interaction(denied, &request), ERROR_NPC_PARAMETER);
        assert!(has_interaction(
            None,
            INTERACT_KAFRA_TELEPORT,
            WorldNpcKind::Kafra
        ));
    }

    #[test]
    fn query_deduplicates_before_cap_and_matches_only_live_points() {
        let request = QueryCurrentNpcReq {
            point_i_ds: (0..300).chain([4, 4]).collect(),
            npc_config_id: 7,
        };
        let points = query_points(&request, |point| point == 4, |_| false);
        assert_eq!(points, vec![4]);
        let points = query_points(&request, |_| false, |point| point == 2);
        assert_eq!(points, vec![2]);
        assert_eq!(query_points(&request, |_| false, |_| false).len(), 0);
        assert!(query_points(&request, |point| point == 299, |_| false).is_empty());
    }

    #[test]
    fn same_map_portal_and_kafra_arrivals_ground_on_nav() {
        let nav_path =
            std::env::temp_dir().join(format!("ro3-npc-nav-{}.bytes", std::process::id()));
        std::fs::write(
            &nav_path,
            ro3_data::nav::synthetic_grid(8, 8, &[], &[((2, 2), 250)], 0, &[]),
        )
        .unwrap();
        let nav = Arc::new(ro3_data::nav::NavGrid::load(&nav_path).unwrap());
        let _ = std::fs::remove_file(nav_path);
        let current = ro3_data::MapWorld {
            scene: 20,
            nav: Some(nav.clone()),
            ..Default::default()
        };
        let mut portal = npc();
        portal.scene = 20;
        portal.x = 2.5;
        portal.z = 2.5;
        portal.entry["FootholdPos_x"] = json!(0);
        portal.entry["FootholdPos_z"] = json!(0);
        portal.entry["TravelTargetInfoArray"][0]["MapID"] = json!(20);
        let request = req();
        let mut map = current.clone();
        map.npcs.push(portal.clone());
        let (scene, arrival) = travel_arrival(&request, &map.npcs[0], &map, Some(&map)).unwrap();
        assert_eq!(scene, 20);
        assert_eq!(arrival.unwrap().y, 2.5);

        let mut kafra = portal;
        kafra.kind = WorldNpcKind::Kafra;
        kafra.is_kapula_arrival = true;
        kafra.x = 2.5;
        kafra.y = -2.0;
        kafra.z = 2.5;
        let mut map = current.clone();
        map.npcs.push(kafra);
        let mut request = request;
        request.interaction_id = INTERACT_KAFRA_TELEPORT;
        request.target_scene_entry = 20;
        let (scene, arrival) = travel_arrival(&request, &map.npcs[0], &map, Some(&map)).unwrap();
        assert_eq!(scene, 20);
        assert_eq!(arrival.unwrap().y, 2.5);
    }

    #[test]
    fn blocked_portal_arrival_uses_nearby_walkable_layer() {
        let mut destination = nav_destination(&[(2, 2)]);
        destination.npcs.push(landing_portal(2.5, 0.0, 2.5, 90.0));
        let current = ro3_data::MapWorld {
            scene: 10,
            ..Default::default()
        };
        let (scene, arrival) =
            travel_arrival(&req(), &npc(), &current, Some(&destination)).unwrap();
        assert_eq!(scene, 20);
        assert_eq!(
            arrival,
            Some(MapPoint {
                x: 1.5,
                y: 0.0,
                z: 2.5,
                face: 90.0,
            })
        );
    }

    #[test]
    fn blocked_portal_arrival_does_not_jump_to_another_floor() {
        let blocked: Vec<_> = (0..8).flat_map(|z| (0..8).map(move |x| (x, z))).collect();
        let nav = Arc::new(
            ro3_data::nav::NavGrid::from_bytes(&ro3_data::nav::synthetic_grid(
                8,
                8,
                &blocked,
                &[],
                0,
                &[(1, 2, true, 300)],
            ))
            .unwrap(),
        );
        let mut destination = ro3_data::MapWorld {
            scene: 20,
            nav: Some(nav),
            ..Default::default()
        };
        destination.npcs.push(landing_portal(2.5, 0.0, 2.5, 90.0));
        let current = ro3_data::MapWorld {
            scene: 10,
            ..Default::default()
        };
        let (scene, arrival) =
            travel_arrival(&req(), &npc(), &current, Some(&destination)).unwrap();
        assert_eq!(scene, 20);
        assert_eq!(
            arrival,
            Some(MapPoint {
                x: 2.5,
                y: 0.0,
                z: 2.5,
                face: 90.0,
            })
        );
    }

    #[test]
    fn walkable_portal_arrival_keeps_authored_grounded_position() {
        let mut destination = nav_destination(&[]);
        destination.npcs.push(landing_portal(2.25, 1.0, 3.75, 90.0));
        let current = ro3_data::MapWorld {
            scene: 10,
            ..Default::default()
        };
        let (scene, arrival) =
            travel_arrival(&req(), &npc(), &current, Some(&destination)).unwrap();
        assert_eq!(scene, 20);
        assert_eq!(
            arrival,
            Some(MapPoint {
                x: 2.25,
                y: 0.0,
                z: 3.75,
                face: 90.0,
            })
        );
    }

    #[test]
    fn missing_arrivals_do_not_fabricate_a_refusal_or_a_destination() {
        let npc = npc();
        let current = ro3_data::MapWorld {
            scene: 10,
            ..Default::default()
        };
        let destination = ro3_data::MapWorld {
            scene: 20,
            ..Default::default()
        };
        assert_eq!(
            travel_arrival(&req(), &npc, &current, Some(&destination)),
            Some((20, None))
        );
        let malformed = WorldNpc {
            entry: json!({"TravelTargetInfoArray": []}),
            ..npc
        };
        assert_eq!(travel_arrival(&req(), &malformed, &current, None), None);
    }
}
