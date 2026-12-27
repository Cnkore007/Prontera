//! Scene entry/exit, movement, monster/scripted spawning, escort sync, and AOI broadcasts.

use super::*;

struct SceneAoiContext {
    grid: aoi::SpatialGrid,
    forced: HashSet<aoi::Entity>,
    extra: Vec<aoi::Candidate>,
    now_secs: i64,
}

impl SceneAoiContext {
    fn new(now_secs: i64) -> Self {
        Self {
            grid: aoi::SpatialGrid::for_leave_radius(),
            forced: HashSet::new(),
            extra: Vec::new(),
            now_secs,
        }
    }
}

fn encode_entity_envelope<M: Message>(msg_id: u32, message: &M) -> Bytes {
    let body = message.encode_to_vec();
    let mut parameters = Vec::with_capacity(4 + body.len());
    parameters.extend_from_slice(&msg_id.to_le_bytes());
    parameters.extend_from_slice(&body);
    let envelope = EntityMessage {
        parameters,
        ..Default::default()
    }
    .encode_to_vec();
    Bytes::from(envelope)
}

impl LoopState {
    /// A new role starts at the spawn scene's scene-editor born point (upstream
    /// `SceneService.BornPoint`), else at the client's default spawn constants.
    pub(crate) fn spawn_point(&self) -> Spawn {
        let scene_entry = ro3_db::SPAWN_SCENE_ENTRY;
        match self.world_data.map(scene_entry).arrival() {
            Some(point) => Spawn {
                scene_entry,
                x: point.x,
                y: point.y,
                z: point.z,
                face: point.face,
            },
            None => Spawn::default(),
        }
    }

    /// A client walk (31082) is checked as upstream does (`SceneService.AcceptWalkAsync`): the
    /// nav grid, then the distance the speed attribute allows. A refused walk snaps the
    /// player back to where the server has it instead of moving it.
    pub(crate) fn walk(&mut self, session_id: u64, body: &[u8]) {
        let Ok(req) = WalkReq::decode(body) else {
            return;
        };
        let Some(pos) = req.pos.as_ref() else {
            return;
        };
        let new_pos = [pos.x, pos.y, pos.z];
        if !new_pos.iter().all(|value| value.is_finite()) {
            self.metrics
                .record_walk_refusal(walk::WalkRefusal::NotANumber, true);
            return;
        }
        let now = self.clock.now_instant();
        let mode = self.config.walk_check;
        let ride_driver = self.scripted_ride_controls_walk(session_id);
        let madogear_driver = self.casual_madogear_driver(session_id);
        let madogear_speed_cm = self
            .casual_madogear_rider(session_id)
            .and_then(|rider| {
                self.casual_battle
                    .matches
                    .values()
                    .find_map(|match_state| match_state.arena.madogears.get(&rider.uid))
            })
            .map(|unit| i64::from(unit.template.speed_cm));
        let prepare_return = (!madogear_driver
            && self.casual_prepare_wall_crossed(session_id, new_pos))
        .then(|| {
            let role = self.sessions.get(&session_id)?.role.as_ref()?;
            let camp = self.casual_role_camp(role.row.id)?;
            let point = self
                .world_data
                .map(role.scene)
                .points
                .get(&if camp == 1 { 23 } else { 34 })
                .copied()
                .or_else(|| self.world_data.map(role.scene).arrival())?;
            Some((
                role.row.id,
                role.scene,
                role.instance_id,
                role.pos,
                role.face,
                point,
            ))
        })
        .flatten();
        if let Some((role_id, scene, instance_id, previous, face, point)) = prepare_return {
            self.metrics
                .record_walk_refusal(walk::WalkRefusal::Blocked, true);
            if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                role.pos = [point.x, point.y, point.z];
                role.face = point.face;
                mark_checkpoint_dirty(role);
            }
            let movement = movement_at(
                role_id,
                [point.x, point.y, point.z],
                point.face,
                MovementTransitionType::MoveTransForceTeleport,
            );
            self.send_game(session_id, msg_id::MOVEMENT_CHANGE, &movement);
            self.broadcast_scene_at(
                scene,
                [point.x, point.y, point.z],
                session_id,
                msg_id::MOVEMENT_CHANGE,
                &movement_at(
                    role_id,
                    previous,
                    face,
                    MovementTransitionType::MoveTransNormal,
                ),
            );
            self.sync_aoi(session_id, true);
            let _ = instance_id;
            return;
        }
        let outcome = {
            let nav = {
                let Some(session) = self.sessions.get_mut(&session_id) else {
                    return;
                };
                let Some(role) = session.role.as_mut() else {
                    return;
                };
                // Walks reported while the client is still loading refer to the previous map.
                if role.scene_loading {
                    return;
                }
                // A dead role does not move (`WorldCoreService`'s `Ready` check).
                if role.dead || role.control.forbid_move {
                    self.metrics
                        .walk_dropped_dead_or_frozen
                        .fetch_add(1, Ordering::Relaxed);
                    return;
                }
                if mode == WalkCheck::Off || ride_driver {
                    None
                } else {
                    self.world_data.map(role.scene).nav.clone()
                }
            };
            let sliding = self.guild_challenge_sliding(session_id);
            let Some(session) = self.sessions.get_mut(&session_id) else {
                return;
            };
            let Some(role) = session.role.as_mut() else {
                return;
            };
            if let Some(carry) = role.allowance.carry {
                let now_ms = self.clock.now_ms();
                if carry.predates(new_pos, now_ms) {
                    self.metrics
                        .walk_dropped_carry_predated
                        .fetch_add(1, Ordering::Relaxed);
                    return;
                }
                if carry.expired(now_ms) {
                    role.allowance.carry = None;
                }
            }
            let previous = role.pos;
            let speed_cm = if let Some(speed) = madogear_speed_cm {
                speed
            } else if sliding {
                role.speed_cm.max(1_200)
            } else {
                role.speed_cm
            };
            let checked = if mode == WalkCheck::Off || ride_driver {
                Ok(0.0)
            } else {
                walk::check_walk(
                    nav.as_deref(),
                    speed_cm,
                    &mut role.allowance,
                    previous,
                    new_pos,
                    now,
                )
            };
            let accepted = match checked {
                Ok(_) => true,
                Err((refusal, spend)) => {
                    let enforced =
                        !(mode == WalkCheck::Log && new_pos.iter().all(|value| value.is_finite()));
                    self.metrics.record_walk_refusal(refusal, enforced);
                    debug!(
                        role = role.row.id,
                        ?refusal,
                        enforced,
                        from = ?previous,
                        to = ?new_pos,
                        "walk refused"
                    );
                    // Report-only mode lets the walk through but spends what it would cost.
                    if !enforced {
                        role.allowance
                            .drain(now, walk::walk_speed(speed_cm), f64::from(spend));
                        true
                    } else {
                        false
                    }
                }
            };
            if accepted {
                role.pos = new_pos;
                role.face = req.face;
                mark_checkpoint_dirty(role);
            }
            (
                role.row.id,
                role.scene,
                previous,
                accepted,
                role.face,
                role.speed_cm,
            )
        };
        let (role_id, scene, previous, accepted, face, speed_cm) = outcome;
        if accepted {
            if self.casual_madogear_moved(session_id, &req) {
                return;
            }
        } else if madogear_driver {
            self.send_game(
                session_id,
                msg_id::MOVEMENT_CHANGE,
                &movement_at(
                    role_id,
                    previous,
                    face,
                    MovementTransitionType::MoveTransForceTeleport,
                ),
            );
            return;
        }
        if accepted {
            // Watchers extrapolate the walk from the accepted end point (`GameAoiSink.Movement`).
            let movement = movement_change(role_id, previous, new_pos, &req, speed_cm);
            self.broadcast_scene_at(
                scene,
                new_pos,
                session_id,
                msg_id::MOVEMENT_CHANGE,
                &movement,
            );
        } else {
            // The mover is put back where the server has it (`SceneService.TeleportInMapAsync`);
            // watchers see a normal stop at that point. Upstream sends `MoveTransResetPos`
            // instead of ForceTeleport in the novice reverse-dungeon scene, where the client
            // ignores ForceTeleport on its own unit (`SceneService.MovesOnSurface`,
            // PublicParamConfig `NoviceDungeonReverseDungeonID`); that table is not read yet
            // and the scene cannot be entered until dungeons are ported.
            self.send_game(
                session_id,
                msg_id::MOVEMENT_CHANGE,
                &movement_at(
                    role_id,
                    previous,
                    face,
                    MovementTransitionType::MoveTransForceTeleport,
                ),
            );
            self.broadcast_scene_at(
                scene,
                previous,
                session_id,
                msg_id::MOVEMENT_CHANGE,
                &movement_at(
                    role_id,
                    previous,
                    face,
                    MovementTransitionType::MoveTransNormal,
                ),
            );
        }
        if accepted {
            self.script_player_moved(session_id);
            self.gathering_player_moved(session_id);
        }
    }

    pub(crate) fn change_face(&mut self, session_id: u64, body: &[u8]) {
        let Ok(req) = ChangeFaceReq::decode(body) else {
            return;
        };
        let updated = {
            let Some(session) = self.sessions.get_mut(&session_id) else {
                return;
            };
            let Some(role) = session.role.as_mut() else {
                return;
            };
            role.face = req.angle;
            mark_checkpoint_dirty(role);
            (role.row.id, role.scene, req.angle, role.pos)
        };
        let (role_id, scene, face, pos) = updated;
        self.broadcast_scene_at(
            scene,
            pos,
            session_id,
            msg_id::ENTITY_FACE_TO_ALL,
            &EntityFaceToAll {
                entity_id: role_id as u64,
                face,
                force: false,
            },
        );
    }

    /// 30007 `ChangeViewCfgReq`: echo the graphics request, then apply the player cap and
    /// immediately rebalance this viewer's AOI (`World.SetViewLimitAsync`).
    pub(crate) fn change_view_cfg(&mut self, session_id: u64, body: &[u8]) {
        let Ok(req) = ChangeViewCfgReq::decode(body) else {
            return;
        };
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return;
        };
        if req.view_max_count > 0 {
            session.view_limit = (req.view_max_count as usize).min(aoi::MAX_VIEW);
        }
        session.name_board_limit = (req.name_board_max_count as usize).min(1000);
        self.send_game(
            session_id,
            msg_id::CHANGE_VIEW_CFG,
            &ChangeViewCfgResp {
                result: 0,
                view_max_count: req.view_max_count,
                name_board_max_count: req.name_board_max_count,
                lod_high_count: req.lod_high_count,
            },
        );
        self.sync_aoi(session_id, false);
        self.send_name_boards(session_id);
    }

    pub(crate) async fn scene_loaded(&mut self, session_id: u64, body: &[u8]) {
        let Ok(req) = SceneLoadedReq::decode(body) else {
            return;
        };
        if self.sessions.get(&session_id).is_some_and(|session| {
            session
                .role
                .as_ref()
                .is_some_and(|role| role.scene_recovery_required)
                || (session.self_pending
                    && session.role.as_ref().is_some_and(|role| role.scene_loading))
        }) {
            // The loading reconnect baseline has not announced the destination yet. The
            // client repeats 30005 after 1011/70010; accepting it now would publish twice.
            return;
        }
        if let Some(session) = self.sessions.get_mut(&session_id) {
            session.name_board_limit = (req.name_board_max_count as usize).min(1000);
        }
        let snapshot = self.sessions.get_mut(&session_id).and_then(|session| {
            let role = session.role.as_mut()?;
            let scene_matches = req.scene_id == role.row.scene_entry;
            let repeat = scene_matches
                && !role.scene_loading
                && session.reload_generation == Some(role.scene_generation);
            let valid = scene_matches && (role.scene_loading || repeat);
            if valid {
                if role.scene_loading {
                    role.scene_loading_deadline_ms = 0;
                    role.scene_recovery_required = false;
                    session.name_board_snapshot.borrow_mut().clear();
                    if req.view_max_count > 0 {
                        session.view_limit = (req.view_max_count as usize).min(aoi::MAX_VIEW);
                    }
                    role.scene_loading = false;
                    role.checkpoint = live_checkpoint(role);
                    role.dirty = true;
                }
                // Claim the repeated form before the first await, so concurrent duplicates
                // cannot replay the scene publication twice. A reconnect's first ACK leaves
                // the marker armed for the one repeat the client was told to expect.
                if repeat {
                    session.reload_generation = None;
                }
            }
            Some((
                valid,
                repeat,
                role.row.clone(),
                role.pos,
                role.face,
                role.instance_id,
                role.properties.clone(),
                role.buffs.clone(),
                role.control,
                role.dead,
            ))
        });
        let Some((valid, repeat, row, pos, face, instance_id, properties, buffs, control, dead)) =
            snapshot
        else {
            return;
        };
        self.send_game(
            session_id,
            msg_id::SCENE_LOADED,
            &SceneLoadedResp {
                scene_id: req.scene_id,
                view_max_count: req.view_max_count,
                name_board_max_count: req.name_board_max_count,
                lod_high_count: req.lod_high_count,
                result: if valid { 0 } else { ERROR_SCENE_MISSING },
            },
        );
        if !valid {
            return;
        }
        if !repeat {
            adventure_group::scene_loaded(self, session_id).await;
        }
        if repeat {
            // A reconnect-announced second load is presentation-only: no checkpoint write,
            // login datasets, power publication or scene spawn/reset.
            self.send_game(
                session_id,
                msg_id::ENTITY_SELF,
                &EntitySelf {
                    base: Some(self_entity(
                        &row,
                        &properties,
                        pos,
                        face,
                        &buffs,
                        control,
                        dead,
                        self.casual_role_camp(row.id)
                            .map(i64::from)
                            .unwrap_or_else(|| self.parties.team_id_of(row.id)),
                    )),
                },
            );
            self.send_game(
                session_id,
                msg_id::SELF_INFO_END_FRAME_NOTIFY,
                &SelfInfoEndFrameNotify::default(),
            );
            let now = self.clock.now_ms();
            let visible: Vec<BuffInfo> = buffs
                .iter()
                .filter(|buff| buff.expire_ms > now)
                .filter(|buff| {
                    self.world_data
                        .data()
                        .row("BuffConfig", i64::from(buff.config_id))
                        .is_none_or(|row| ro3_data::int(row, "_iShowIcon") != 0)
                })
                .map(wire_buff)
                .collect();
            self.send_game(
                session_id,
                msg_id::BUFF_UPDATE,
                &BuffUpdateNotify {
                    unit_id: row.id,
                    buffs: visible,
                    is_view_sync: true,
                },
            );
            self.sync_aoi(session_id, true);
            self.send_one_piece_map(session_id);
            if let Err(error) = Box::pin(self.deliver_timed_battle_obligations(session_id)).await {
                warn!(session_id, %error, "timed-battle result replay failed");
            }
            return;
        }
        // The client's ShowBattleUI listener lives in the freshly loaded scene, so the
        // self entity must follow 30005.
        self.send_game(
            session_id,
            msg_id::ENTITY_SELF,
            &EntitySelf {
                base: Some(self_entity(
                    &row,
                    &properties,
                    pos,
                    face,
                    &buffs,
                    control,
                    dead,
                    self.casual_role_camp(row.id)
                        .map(i64::from)
                        .unwrap_or_else(|| self.parties.team_id_of(row.id)),
                )),
            },
        );
        self.send_game(
            session_id,
            msg_id::SELF_INFO_END_FRAME_NOTIFY,
            &SelfInfoEndFrameNotify::default(),
        );
        if instance_id != 0 {
            if self.guild_challenge_run_id(session_id).is_some() {
                self.on_guild_challenge_scene_loaded(session_id);
            } else if self.rift_run_id(session_id).is_some() {
                self.on_rift_scene_loaded(session_id);
            } else {
                let base = if let Some(base) = self.casual_base_info(row.scene_entry, instance_id) {
                    base
                } else if let Some(base) = self.tower_base_info(row.scene_entry, instance_id) {
                    base
                } else if let Some(base) = self.training_base_info(row.scene_entry, instance_id) {
                    base
                } else if let Some(base) = self.scripted_base_info(row.scene_entry, instance_id) {
                    base
                } else if let Some(base) = self.guild_home_base_info(row.scene_entry, instance_id) {
                    base
                } else if let Some(base) = self.league_base_info(row.scene_entry, instance_id).await
                {
                    base
                } else if let Some(base) =
                    self.territory_base_info(row.scene_entry, instance_id).await
                {
                    base
                } else {
                    let init_data = self.instance_init.get(&instance_id).cloned().map(|multi| {
                        ro3_proto::romsg::DungeonInitData {
                            multi_dungeon_init_data: Some(multi),
                            ..Default::default()
                        }
                    });
                    DungeonBaseInfoNotify {
                        dungeon_entry: row.scene_entry,
                        dungeon_id: instance_id,
                        stage: 1,
                        level: 1,
                        init_data,
                        change_type: ro3_proto::romsg::dungeon_base_info_notify::EChangeType::All
                            as i32,
                        ..Default::default()
                    }
                };
                self.send_game(session_id, msg_id::DUNGEON_BASE_INFO, &base);
            }
        }
        if let Some(party) = self.parties.team_of(row.id).cloned() {
            self.send_party_all(session_id, &party);
        }
        self.sync_party_identity(row.id);
        // Role datasets after the self frame, as the login syncs do upstream
        // (`CharacterService.SendLoginSyncAsync`): 5066 precedes 5067.
        Box::pin(self.send_login_sync(session_id)).await;
        self.publish_player_stats(session_id, false);
        self.publish_power(session_id, true).await;
        // Private instances do not share the public scene's authored monster groups.
        if instance_id == 0 {
            self.ensure_monsters_spawned(row.scene_entry);
            self.ensure_gathering_scene(row.scene_entry);
            self.clear_dungeon_return(row.id).await;
        } else if self.guild_challenge_run_id(session_id).is_some() {
            // Guild Challenge owns its preparation, authored monsters and settlement.
        } else if self.rift_run_id(session_id).is_some() {
            // Rift owns its boss, timer and settlement.
        } else if self.tower_attempts.contains_key(&instance_id)
            || self
                .training_attempts
                .values()
                .any(|attempt| attempt.instance_id == instance_id)
        {
            Box::pin(self.initialize_special_dungeon_instance(instance_id)).await;
        } else if self.survivor.matches.contains_key(&instance_id) {
            self.survivor_scene_loaded(session_id);
        } else if self.casual_battle.matches.contains_key(&instance_id) {
            self.on_casual_scene_loaded(session_id);
        } else if self.valhalla_attempts.contains_key(&instance_id) {
            let Some(attempt) = self.valhalla_attempts.get(&instance_id).cloned() else {
                return;
            };
            let Some(template) = self.monster_template(attempt.boss_id) else {
                return;
            };
            let boss = self.spawn_monster(
                row.scene_entry,
                instance_id,
                template,
                SpawnPoint {
                    id: 0,
                    x: attempt.point.x,
                    y: attempt.point.y,
                    z: attempt.point.z,
                    face: attempt.point.face,
                    config_id: attempt.boss_id,
                },
                -1,
                0,
            );
            self.dungeon_rt
                .instance_waves
                .insert(instance_id, usize::MAX);
            self.dungeon_rt
                .valhalla_bosses
                .insert(instance_id, boss.uid);
        } else if self.instance_init.contains_key(&instance_id) {
            if let Some(attempt) = self.realm_attempts.get(&instance_id) {
                if attempt.preparing {
                    self.send_realm_snapshot(instance_id);
                } else {
                    self.spawn_instance_boss(row.scene_entry, instance_id);
                    self.send_realm_snapshot(instance_id);
                }
            } else {
                if dungeon_specials::REALM_SCENES.contains(&row.scene_entry) {
                    if let Some(init) = self.instance_init.get(&instance_id).copied() {
                        Box::pin(self.initialize_realm_attempt(instance_id, row.scene_entry, init))
                            .await;
                    }
                } else {
                    self.spawn_instance_boss(row.scene_entry, instance_id);
                }
            }
        } else if self.instance_scripts.contains_key(&instance_id) {
            if self.script_step_ready_to_start(instance_id) {
                self.start_script_step(instance_id);
            }
        } else if self.guild_home_data.contains_key(&instance_id) {
            // Guild-home event content is owned by the home services.
        } else if self.league_instance_data.contains_key(&instance_id) {
            // League objectives and scoring are spawned by the match system.
        } else if self.territory_instances.contains_key(&instance_id) {
            self.ensure_territory_objective(instance_id);
        } else {
            self.spawn_instance_waves(row.scene_entry, instance_id);
        }
        self.join_scene(session_id);
        if self
            .realm_attempts
            .get(&instance_id)
            .is_some_and(|attempt| !attempt.preparing)
        {
            let blessing_roles = self.realm_blessing_roles(instance_id);
            for (buff, role_id) in blessing_roles {
                if role_id != row.id {
                    continue;
                }
                let Some(attempt) = self.realm_attempts.get(&instance_id).cloned() else {
                    continue;
                };
                let now = self.clock.now_ms();
                self.add_raid_trial_buff(
                    session_id,
                    buff,
                    u32::try_from(attempt.ends_at_ms.saturating_sub(now)).unwrap_or(u32::MAX),
                    attempt.boss_uid,
                    now,
                );
            }
        }
        if let Err(error) = Box::pin(self.deliver_timed_battle_obligations(session_id)).await {
            warn!(session_id, %error, "timed-battle result replay failed");
        }
        if let Err(error) = self
            .guild_campfire_resync_session_at(session_id, self.clock.now_secs() as i64)
            .await
        {
            warn!(session_id, %error, "guild campfire reconnect resync failed");
        }
    }

    /// The monster template for an NPCConfig id, resolved once and cached (including `None`).
    pub(crate) fn monster_template(&mut self, npc_id: i32) -> Option<MonsterTemplate> {
        if let Some(template) = self.monster_templates.get(&npc_id) {
            return template.clone();
        }
        let template = MonsterTemplate::resolve(self.world_data.data(), npc_id);
        self.monster_templates.insert(npc_id, template.clone());
        template
    }

    /// Deploys the scene's spawn groups once (`MonsterService.EnsureSpawnedAsync`): a pool
    /// group rolls each limit's count, a fixed group spawns `Total` of its points at random.
    pub(crate) fn ensure_monsters_spawned(&mut self, scene: i64) {
        if !self.scene_rt.spawned_scenes.insert(scene) {
            return;
        }
        let spawned = self.deploy_spawn_groups(scene, 0, None);
        if spawned.is_empty() {
            return;
        }
        info!(
            scene,
            monsters = spawned.len(),
            "monster spawn groups deployed"
        );
        let now = self.clock.now_ms();
        let bases: Vec<EntityBase> = spawned
            .iter()
            .map(|unit| monster_entity(unit, now))
            .collect();
        let view = AoIViewChangeData {
            bases,
            ..Default::default()
        };
        let encoded = view.encode_to_vec();
        // The newcomer is not in `scenes` yet; existing viewers see the new monsters now.
        if let Some(peers) = self.scenes.get(&scene) {
            for &peer in peers {
                self.send_game_encoded(peer, msg_id::SYNC_AOI_VIEW, &encoded);
            }
        }
    }

    /// Deploys one wave set for a public scene or a private dungeon instance.
    pub(crate) fn deploy_spawn_groups(
        &mut self,
        scene: i64,
        instance_id: i64,
        only_group: Option<i32>,
    ) -> Vec<MonsterUnit> {
        let map = self.world_data.map(scene);
        let mut spawned = Vec::new();
        for group in &map.spawn_groups {
            if only_group.is_some_and(|only| only != group.id) {
                continue;
            }
            if group.points.is_empty() {
                continue;
            }
            let respawn = if instance_id == 0 {
                group.respawn_seconds.max(1) as u32
            } else {
                0
            };
            let spawn_group = if instance_id == 0 { group.id } else { -1 };
            if group.pool {
                for &(npc_id, min, max) in &group.limits {
                    let Some(template) = self.monster_template(npc_id) else {
                        continue;
                    };
                    let count = if max >= min {
                        rand::thread_rng().gen_range(min..=max)
                    } else {
                        min
                    };
                    for _ in 0..count {
                        let point = {
                            let used_points = self
                                .scene_rt
                                .spawn_used
                                .entry((scene, instance_id, group.id))
                                .or_default();
                            let candidates: Vec<SpawnPoint> = group
                                .points
                                .iter()
                                .filter(|point| !used_points.contains(&point.id))
                                .copied()
                                .collect();
                            let Some(point) = candidates.choose(&mut rand::thread_rng()).copied()
                            else {
                                break;
                            };
                            used_points.insert(point.id);
                            point
                        };
                        spawned.push(self.spawn_monster(
                            scene,
                            instance_id,
                            template.clone(),
                            point,
                            spawn_group,
                            respawn,
                        ));
                    }
                }
            } else {
                let alive = group.total.max(1).min(group.points.len() as i32) as usize;
                let mut points = group.points.clone();
                points.shuffle(&mut rand::thread_rng());
                for point in points.into_iter().take(alive) {
                    let Some(template) = self.monster_template(point.config_id) else {
                        continue;
                    };
                    self.scene_rt
                        .spawn_used
                        .entry((scene, instance_id, group.id))
                        .or_default()
                        .insert(point.id);
                    spawned.push(self.spawn_monster(
                        scene,
                        instance_id,
                        template,
                        point,
                        spawn_group,
                        respawn,
                    ));
                }
            }
        }
        spawned
    }

    pub(crate) fn spawn_instance_boss(&mut self, scene: i64, instance_id: i64) {
        if self.dungeon_rt.instance_waves.contains_key(&instance_id) {
            return;
        }
        let Some(init) = self.instance_init.get(&instance_id).cloned() else {
            return;
        };
        let data = self.world_data.data().clone();
        let Some(multi) = data.row("TenGameplayConfig", i64::from(init.multi_dungeon_id)) else {
            return;
        };
        let Some(mark) = multi
            .get("_kBoss")
            .and_then(serde_json::Value::as_array)
            .and_then(|marks| marks.get(init.mark_id.saturating_sub(1) as usize))
        else {
            return;
        };
        let Some(boss_id) = mark.get(1).and_then(serde_json::Value::as_i64) else {
            return;
        };
        let Some(boss) = data.row("TenGameplayBossConfig", boss_id) else {
            return;
        };
        let npc_id = ro3_data::int(boss, "_iBoss") as i32;
        let Some(template) = self.monster_template(npc_id) else {
            return;
        };
        let point = if dungeon_specials::REALM_SCENES.contains(&scene) {
            dungeon_specials::valhalla_boss_point(&self.world_data.map(scene))
        } else {
            self.world_data.map(scene).arrival()
        };
        let Some(point) = point else {
            return;
        };
        let unit = self.spawn_monster(
            scene,
            instance_id,
            template,
            SpawnPoint {
                id: 0,
                x: point.x,
                y: point.y,
                z: point.z,
                face: point.face,
                config_id: npc_id,
            },
            -1,
            0,
        );
        self.start_raid_trials_for_boss(instance_id, scene, unit.uid, npc_id);
        if let Some(attempt) = self.realm_attempts.get_mut(&instance_id) {
            attempt.boss_uid = unit.uid;
        }
        self.dungeon_rt
            .instance_waves
            .insert(instance_id, usize::MAX);
        info!(
            scene,
            instance_id,
            monster = unit.uid,
            npc = npc_id,
            "private multi-dungeon boss spawned"
        );
    }

    pub(crate) fn scripted_guide_ways(
        &self,
        scene: &scripted::ScriptedScene,
        step: usize,
        settled: bool,
    ) -> Option<Vec<i64>> {
        let routes = self.world_data.map(scene.id).guide_routes.clone();
        if routes.is_empty()
            || self
                .world_data
                .data()
                .row("DungeonConfig", scene.id)
                .is_none_or(|row| ro3_data::int(row, "_iRoleCntLimit") != 1)
        {
            return None;
        }
        let selected = if scene.has_step_guides() {
            scene.guide_routes(step, settled)?
        } else if settled {
            Vec::new()
        } else {
            routes.clone()
        };
        Some(
            selected
                .into_iter()
                .filter(|route| routes.contains(route))
                .collect(),
        )
    }

    pub(crate) fn scripted_base_info(
        &self,
        scene: i64,
        instance_id: i64,
    ) -> Option<DungeonBaseInfoNotify> {
        let script = self.instance_scripts.get(&instance_id)?;
        let stage = script
            .step
            .saturating_add(1)
            .min(script.scene.steps.len())
            .max(1) as i32;
        let guides = self.scripted_guide_ways(
            &script.scene,
            script.step,
            self.completed_instances.contains(&instance_id),
        );
        Some(DungeonBaseInfoNotify {
            dungeon_entry: scene,
            dungeon_id: instance_id,
            stage,
            level: 1,
            vars: guides
                .map(|routes| DungeonVar {
                    var_id: scripted::GUIDE_WAY_VAR,
                    vi64: routes,
                    ..Default::default()
                })
                .into_iter()
                .collect(),
            change_type: ro3_proto::romsg::dungeon_base_info_notify::EChangeType::All as i32,
            ..Default::default()
        })
    }

    pub(crate) fn send_scripted_guide_event(
        &self,
        instance_id: i64,
        scene: i64,
        stage: i32,
        routes: Option<Vec<i64>>,
    ) {
        let Some(routes) = routes else {
            return;
        };
        let notify = DungeonEventNotify {
            dungeon_entry: scene,
            event_type: ro3_proto::romsg::DungeonEventType::DungeonEventDungeonVarChange as i32,
            stage_num: stage,
            level_num: 1,
            vars: vec![DungeonVar {
                var_id: scripted::GUIDE_WAY_VAR,
                vi64: routes,
                ..Default::default()
            }],
            ..Default::default()
        };
        for (session_id, session) in &self.sessions {
            if session
                .role
                .as_ref()
                .is_some_and(|role| role.instance_id == instance_id)
            {
                self.send_game(*session_id, msg_id::DUNGEON_EVENT, &notify);
            }
        }
    }

    pub(crate) fn validate_scripted_scene(&self, scene: &scripted::ScriptedScene) -> bool {
        let data = self.world_data.data();
        let map = self.world_data.map(scene.id);
        if scene.continues_to > 0
            && (scene.continues_to == scene.id || !self.world_data.map_is_valid(scene.continues_to))
        {
            return false;
        }
        for step in &scene.steps {
            if !data.table("DungeonQuestConfig").values().any(|row| {
                ro3_data::int(row, "_iDungeonID") == scene.id
                    && ro3_data::int(row, "_iID") == step.quest
            }) {
                return false;
            }
            if step.story > 0 && data.row("PlotInterpretation", step.story).is_none() {
                return false;
            }
            if step.teleport_after > 0 && !map.points.contains_key(&step.teleport_after) {
                return false;
            }
            for trigger in step.complete.iter().chain(&step.ignore) {
                match trigger.kind {
                    scripted::TriggerKind::Region => {
                        if !map.regions.contains_key(&trigger.id) {
                            return false;
                        }
                    }
                    scripted::TriggerKind::Point => {
                        if !map.points.contains_key(&trigger.id) {
                            return false;
                        }
                    }
                    scripted::TriggerKind::Plot => {
                        if data.row("PlotInterpretation", trigger.id).is_none() {
                            return false;
                        }
                    }
                    scripted::TriggerKind::Message => {
                        if trigger.is_interaction()
                            && data.row("NPCInteractConfig", trigger.id).is_none()
                        {
                            return false;
                        }
                    }
                }
            }
            for spawn in &step.fight {
                if let Some(route) = spawn.route {
                    if route <= 0
                        || map
                            .patrol_paths
                            .get(&route)
                            .is_none_or(|path| path.len() < 2)
                    {
                        return false;
                    }
                } else if !map.points.contains_key(&spawn.point) {
                    return false;
                }
                if ro3_data::MonsterTemplate::resolve(data, spawn.npc).is_none() {
                    return false;
                }
            }
            if let Some(cannon) = step.mechanics.cannon {
                let status = data
                    .row("NPCInteractConfig", cannon.interaction)
                    .map(|row| ro3_data::int(row, "_iStatusID"))
                    .unwrap_or(0);
                if step.fight.is_empty()
                    || status <= 0
                    || !data
                        .row("GameplayStatusConfig", status)
                        .is_some_and(|row| ro3_data::int(row, "_iStatusType") == 10)
                    || !step.actors.iter().any(|actor| {
                        data.row("NPCConfig", i64::from(actor.npc))
                            .and_then(|row| row.get("_iInteractID"))
                            .and_then(serde_json::Value::as_array)
                            .is_some_and(|ids| {
                                ids.iter()
                                    .any(|id| ro3_data::int_value(id) == Some(cannon.interaction))
                            })
                    })
                {
                    return false;
                }
            }
            if let Some(ride) = step.mechanics.ride {
                if !scripted_rides::validate_scripted_ride(data.as_ref(), &map, &step.actors, ride)
                {
                    return false;
                }
            }
            let resolver = scripted::LoopActorResolver {
                world_data: self.world_data.as_ref(),
                scene: scene.id,
            };
            if !scripted::validate_step_mechanics(&step.actors, &step.mechanics, &resolver)
                || !scripted::validate_step_seek_triggers(step, &resolver)
            {
                return false;
            }
            if !step.actors.is_empty() {
                let Some(resolved) = scripted::validate_actors(&step.actors, &resolver) else {
                    return false;
                };
                if resolved.iter().any(|actor| {
                    scripted::ActorResolver::placement(&resolver, actor.id.point, actor.offset)
                        .is_none()
                }) {
                    return false;
                }
            }
            for companion in &step.companions {
                if scripted_companions::companion_spawn(data.as_ref(), &map, companion).is_none() {
                    return false;
                }
            }
        }
        true
    }

    /// The first scripted step waits for every active instance member to finish
    /// loading, matching upstream `DungeonService.ReadyToStart`. Later scene-loaded
    /// frames only resync the already-running step.
    pub(crate) fn script_step_ready_to_start(&self, instance_id: i64) -> bool {
        let Some(script) = self.instance_scripts.get(&instance_id) else {
            return false;
        };
        if script.step_started || script.step_generation != 0 {
            return true;
        }
        let mut found = false;
        for session in self.sessions.values() {
            let Some(role) = session.role.as_ref() else {
                continue;
            };
            if role.instance_id != instance_id {
                continue;
            }
            found = true;
            if role.scene_loading {
                return false;
            }
        }
        found
    }

    pub(crate) fn start_script_step(&mut self, instance_id: i64) {
        if self
            .instance_scripts
            .get(&instance_id)
            .is_some_and(|script| script.step_started)
        {
            return;
        }
        self.exit_scripted_rides_for_instance(instance_id);
        let Some(script) = self.instance_scripts.get(&instance_id) else {
            return;
        };
        let Some(step) = script.scene.steps.get(script.step).cloned() else {
            return;
        };
        let scene_script = script.scene.clone();
        let scene = scene_script.id;
        let stage_num = (script.step + 1) as i32;
        let guides = self
            .scripted_guide_ways(&scene_script, script.step, false)
            .filter(|_| scene_script.has_step_guides());
        let map = self.world_data.map(scene);
        for spawn in &step.fight {
            let Some(template) =
                ro3_data::MonsterTemplate::resolve(self.world_data.data(), spawn.npc)
            else {
                continue;
            };
            let Some(point) = scripted_cannons::fight_point(&map, spawn) else {
                continue;
            };
            let unit = self.spawn_monster(scene, instance_id, template, point, -1, 0);
            if let Some(route) = spawn.route {
                self.start_scripted_flight(unit.uid, route, self.clock.now_ms());
            }
        }
        let mut actors = self
            .instance_scripts
            .get_mut(&instance_id)
            .map(|script| std::mem::take(&mut script.actors))
            .unwrap_or_default();
        let synced = self.sync_scripted_actors(scene, instance_id, &mut actors, &step.actors);
        if let Some(script) = self.instance_scripts.get_mut(&instance_id) {
            script.actors = actors;
        }
        if synced.is_none() {
            tracing::error!(
                scene,
                instance_id,
                "scripted actor sync failed; step refused"
            );
            self.clear_scripted_companions_for_instance(instance_id);
            return;
        }
        if !self.sync_scripted_companions(instance_id, scene, &step.companions) {
            tracing::error!(
                scene,
                instance_id,
                "scripted companion sync failed; step refused"
            );
            self.clear_scripted_companions_for_instance(instance_id);
            return;
        }
        let Some(script) = self.instance_scripts.get_mut(&instance_id) else {
            return;
        };
        script.step_started = true;
        let members = self
            .sessions
            .iter()
            .filter_map(|(session_id, session)| {
                let role = session.role.as_ref()?;
                (role.instance_id == instance_id).then_some(*session_id)
            })
            .collect::<Vec<_>>();
        let mut notify = DungeonEventNotify {
            dungeon_entry: scene,
            event_type: if step.story > 0 || guides.is_some() {
                ro3_proto::romsg::DungeonEventType::DungeonEventDungeonVarChange as i32
            } else {
                ro3_proto::romsg::DungeonEventType::DungeonEventLevelChange as i32
            },
            stage_num,
            level_num: 1,
            ..Default::default()
        };
        if step.story > 0 {
            notify.vars.push(DungeonVar {
                var_id: 100_020_016,
                vi64: vec![step.story],
                ..Default::default()
            });
        }
        if let Some(routes) = guides {
            notify.vars.push(DungeonVar {
                var_id: scripted::GUIDE_WAY_VAR,
                vi64: routes,
                ..Default::default()
            });
        }
        let world_data = self.world_data.clone();
        let resolver = scripted::LoopActorResolver {
            world_data: world_data.as_ref(),
            scene,
        };
        let mut mechanics = std::mem::take(&mut self.dungeon_rt.scripted_mechanics);
        let generation = {
            let Some(script) = self.instance_scripts.get_mut(&instance_id) else {
                self.dungeon_rt.scripted_mechanics = mechanics;
                return;
            };
            script.step_generation = script.step_generation.wrapping_add(1);
            script.step_generation
        };
        if let Some(seek) = &step.mechanics.seek {
            mechanics.start_seek(
                instance_id,
                scene,
                generation,
                seek,
                &step.complete,
                self.clock.now_ms(),
            );
        }
        if let Some(slide) = step.mechanics.slide {
            let players = members
                .iter()
                .filter_map(|session_id| {
                    self.sessions
                        .get(session_id)
                        .and_then(|session| session.role.as_ref())
                        .map(|role| role.row.id)
                })
                .collect::<Vec<_>>();
            if mechanics
                .start_slides(&players, &slide, &resolver, self, scene)
                .is_none()
            {
                tracing::error!(scene, instance_id, "scripted slide start failed");
            }
        }
        if let Some(shuffle) = &step.mechanics.shuffle {
            let mut actors = self
                .instance_scripts
                .get_mut(&instance_id)
                .map(|script| std::mem::take(&mut script.actors))
                .unwrap_or_default();
            if mechanics
                .start_shuffle(
                    instance_id,
                    scene,
                    &step.actors,
                    shuffle,
                    &resolver,
                    self.clock.now_ms(),
                    &mut actors,
                    self,
                )
                .is_some()
            {
                mechanics.start_shuffle_reaction(
                    instance_id,
                    &step.actors,
                    &step.mechanics,
                    &resolver,
                    &mut actors,
                    self,
                );
            } else {
                tracing::error!(scene, instance_id, "scripted shuffle start failed");
            }
            if let Some(script) = self.instance_scripts.get_mut(&instance_id) {
                script.actors = actors;
            }
        }
        if let Some(shelter) = step.mechanics.shelter {
            if mechanics
                .start_shelter(
                    instance_id,
                    scene,
                    shelter,
                    &step.actors,
                    &step.fight,
                    &resolver,
                    self.clock.now_ms(),
                )
                .is_none()
            {
                tracing::error!(scene, instance_id, "scripted shelter start failed");
            }
        }
        self.dungeon_rt.scripted_mechanics = mechanics;
        for session_id in members {
            self.send_game(session_id, msg_id::DUNGEON_EVENT, &notify);
        }
        self.send_scripted_cannon_progress(instance_id);
    }

    pub(crate) fn clear_scripted_mechanics_instance(&mut self, instance_id: i64, scene: i64) {
        let players = self
            .sessions
            .values()
            .filter_map(|session| {
                let role = session.role.as_ref()?;
                (role.instance_id == instance_id).then_some(role.row.id)
            })
            .collect::<Vec<_>>();
        let mut mechanics = std::mem::take(&mut self.dungeon_rt.scripted_mechanics);
        mechanics.clear_instance(instance_id);
        for player in players {
            mechanics.clear_player(player, self, scene);
        }
        self.dungeon_rt.scripted_mechanics = mechanics;
    }

    pub(crate) async fn ensure_territory_escort_hydrated(&mut self) -> Result<(), String> {
        let store = ro3_db::territory_escort::EscortStore::new(Arc::clone(self.roles.db()));
        let mut runtime = std::mem::take(&mut self.territory_escort);
        let result = self
            .territory_escort_hydrate(&mut runtime, move || {
                let store = store.clone();
                Box::pin(async move {
                    let (ledger, roles) = store
                        .load_snapshot()
                        .await
                        .map_err(|error| format!("escort snapshot load failed: {error}"))?;
                    let Some(ledger) = ledger else {
                        return Ok(None);
                    };
                    let ledger = territory_escort::EscortLedger::from_json(&ledger)
                        .map_err(|error| format!("escort ledger is corrupt: {error}"))?;
                    let mut runtime = territory_escort::EscortRuntime::from_ledger(ledger)
                        .map_err(|error| format!("escort ledger is invalid: {error}"))?;
                    for (role_id, bytes) in roles {
                        let state = territory_escort::EscortRoleState::from_json(&bytes).map_err(
                            |error| format!("escort role {role_id} is corrupt: {error}"),
                        )?;
                        runtime.insert_role_state(role_id, state).map_err(|error| {
                            format!("escort role {role_id} is invalid: {error}")
                        })?;
                    }
                    Ok(Some(runtime))
                })
            })
            .await;
        self.territory_escort = runtime;
        result
    }

    pub(crate) async fn save_territory_escort_snapshot(
        store: ro3_db::territory_escort::EscortStore,
        runtime: territory_escort::EscortRuntime,
    ) -> Result<(), String> {
        let ledger = runtime
            .ledger()
            .to_json()
            .map_err(|error| format!("escort ledger encode failed: {error}"))?;
        let mut roles = Vec::with_capacity(runtime.snapshot().roles.len());
        for (role_id, state) in runtime.snapshot().roles {
            roles.push((
                role_id,
                state
                    .to_json()
                    .map_err(|error| format!("escort role {role_id} encode failed: {error}"))?,
            ));
        }
        store
            .save_snapshot(ledger, roles, Vec::new())
            .await
            .map_err(|error| format!("escort snapshot save failed: {error}"))
    }

    pub(crate) async fn handle_territory_escort_message(
        &mut self,
        session_id: u64,
        msg_id: u32,
        body: &[u8],
    ) -> Result<(), String> {
        self.ensure_territory_escort_hydrated().await?;
        let store = ro3_db::territory_escort::EscortStore::new(Arc::clone(self.roles.db()));
        let mut runtime = std::mem::take(&mut self.territory_escort);
        let result = self
            .territory_escort_message_committed(session_id, &mut runtime, msg_id, body, |runtime| {
                let store = store.clone();
                let runtime = runtime.clone();
                async move { Self::save_territory_escort_snapshot(store, runtime).await }
            })
            .await;
        self.territory_escort = runtime;
        let handled = result?;
        if handled {
            self.sync_territory_escort_cart_actors();
            Ok(())
        } else {
            Err(format!("unsupported escort message {msg_id}"))
        }
    }

    pub(crate) async fn try_territory_escort_cargo_interact(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<bool, String> {
        let request = ro3_proto::romsg::NpcInteractionReq::decode(body)
            .map_err(|_| "bad NpcInteractionReq")?;
        if !territory_escort::is_cargo_uid(request.npc_uid) {
            return Ok(false);
        }
        self.handle_territory_escort_message(session_id, crate::npc::INTERACTION, body)
            .await?;
        Ok(true)
    }

    pub(crate) fn territory_escort_cart_specs(&self) -> Vec<territory_escort::EscortCartActorSpec> {
        let data = self.world_data.data();
        self.territory_escort
            .ledger()
            .carts
            .values()
            .filter_map(|cart| {
                let session_id = self.role_owner.get(&cart.owner)?;
                let role = self.sessions.get(session_id)?.role.as_ref()?;
                if role.scene_loading || role.instance_id != 0 || role.scene != cart.scene {
                    return None;
                }
                let npc_id: i32 = if cart.cart_type == territory_escort::ESCORT_CART_NORMAL {
                    4_910_001
                } else {
                    4_910_002
                };
                let template = ro3_data::MonsterTemplate::resolve(data, npc_id)?;
                let hp = if cart.current_hp > 0 {
                    cart.current_hp.min(template.max_hp)
                } else {
                    template.max_hp
                };
                Some(territory_escort::EscortCartActorSpec {
                    cart_id: cart.id,
                    entity_template_id: i64::from(npc_id),
                    position: [role.pos[0] - 3.0, role.pos[1], role.pos[2]],
                    max_hp: template.max_hp,
                    hp,
                })
            })
            .collect()
    }

    pub(crate) fn sync_territory_escort_cart_actors(&mut self) {
        let previous_carts = self.dungeon_rt.territory_escort_carts.actors().clone();
        let specs = self.territory_escort_cart_specs();
        let wanted = specs
            .iter()
            .map(|spec| spec.cart_id)
            .collect::<std::collections::BTreeSet<_>>();
        let mut ledger = self.territory_escort.ledger().clone();
        ledger.carts.retain(|cart_id, _| wanted.contains(cart_id));
        let monster_uids = self
            .monsters
            .keys()
            .copied()
            .collect::<std::collections::HashSet<_>>();
        let report = {
            let runtime = self.territory_escort.clone();
            let mut carts = std::mem::take(&mut self.dungeon_rt.territory_escort_carts);
            let report =
                self.territory_escort_sync_cart_actors(&runtime, &mut carts, &specs, |cart_id| {
                    let uid = (1_i64 << 43) | cart_id;
                    (!monster_uids.contains(&uid)).then_some(uid)
                });
            self.dungeon_rt.territory_escort_carts = carts;
            report
        };
        let Ok(report) = report else {
            return;
        };
        for update in &report.updated {
            if update.hp_changed {
                self.broadcast_entity_at_instance(
                    update.actor.scene,
                    0,
                    aoi::Entity::Monster(update.actor.uid),
                    update.actor.position,
                    0,
                    msg_id::AOI_ATTR_CHANGE,
                    &update.actor.hp_change(),
                );
            }
            if update.position_changed {
                if let Some(previous) = previous_carts.get(&update.actor.uid) {
                    if previous.scene == update.actor.scene
                        && distance_xz(previous.position, update.actor.position) > 3.5
                    {
                        let face = self
                            .territory_escort
                            .cart(update.actor.cart_id)
                            .and_then(|cart| self.role_owner.get(&cart.owner))
                            .and_then(|session_id| self.sessions.get(session_id))
                            .and_then(|session| session.role.as_ref())
                            .map_or(0.0, |role| role.face);
                        let notify = movement_at(
                            update.actor.uid,
                            update.actor.position,
                            face,
                            MovementTransitionType::MoveTransNormal,
                        );
                        self.broadcast_entity_at_instance(
                            update.actor.scene,
                            0,
                            aoi::Entity::Monster(update.actor.uid),
                            update.actor.position,
                            0,
                            msg_id::MOVEMENT_CHANGE,
                            &notify,
                        );
                    }
                }
            }
        }
        self.sync_all_aoi();
    }

    pub(crate) async fn tick_territory_escort_runtime(&mut self) -> Result<(), String> {
        if self.timers.last_escort_tick.elapsed() < Duration::from_secs(1) {
            return Ok(());
        }
        self.ensure_territory_escort_hydrated().await?;
        self.timers.last_escort_tick = self.clock.now_instant();
        let store = ro3_db::territory_escort::EscortStore::new(Arc::clone(self.roles.db()));
        let mut runtime = std::mem::take(&mut self.territory_escort);
        let result = self
            .territory_escort_tick(&mut runtime, |runtime| {
                let store = store.clone();
                let runtime = runtime.clone();
                async move { Self::save_territory_escort_snapshot(store, runtime).await }
            })
            .await;
        self.territory_escort = runtime;
        result?;
        self.sync_territory_escort_cart_actors();
        Ok(())
    }

    pub(crate) fn territory_escort_cargo_entity(
        &self,
        scene: i64,
        uid: i64,
        now_ms: u64,
    ) -> Option<ro3_proto::romsg::EntityBase> {
        let cargo_id = territory_escort::cargo_id_from_uid(uid)?;
        let cargo = self.territory_escort.ledger().cargo.get(&cargo_id)?;
        (cargo.scene == scene && !cargo.picked && cargo.expires > self.clock.now_secs() as i64)
            .then(|| territory_escort::cargo_entity(cargo, now_ms))
    }

    pub(crate) fn advance_script_instance(&mut self, instance_id: i64) {
        self.advance_script_instance_with_carrier(instance_id, None, false);
    }

    pub(crate) fn advance_script_instance_with_carrier(
        &mut self,
        instance_id: i64,
        carrier_uid: Option<u64>,
        ride_complete: bool,
    ) {
        if self.scripted_rides.contains_key(&instance_id) {
            return;
        }
        let Some(script) = self.instance_scripts.get(&instance_id) else {
            return;
        };
        if self
            .monsters
            .values()
            .any(|unit| unit.instance_id == instance_id && unit.life == MonsterLife::Alive)
        {
            return;
        }
        let Some(step) = script.scene.steps.get(script.step).cloned() else {
            return;
        };
        let scene_script = script.scene.clone();
        let done = if step.complete.is_empty() {
            true
        } else if step.all {
            script.seen.len() == step.complete.len()
        } else {
            !script.seen.is_empty()
        };
        if !done {
            return;
        }
        let hold_until = script.hold_until;
        let next = script.step + 1;
        let scene = script.scene.id;
        let scene_len = script.scene.steps.len();
        let continue_after_ms = script.scene.continue_after_ms();
        let generation = script.step_generation.wrapping_add(1);
        if !ride_complete && step.mechanics.ride.is_some() {
            let carrier_uid = carrier_uid.or_else(|| {
                self.scripted_ride_seats
                    .values()
                    .filter_map(|seat| (seat.instance_id == instance_id).then_some(seat.actor_uid))
                    .min()
            });
            if self.try_start_scripted_ride(instance_id, carrier_uid) {
                return;
            }
        }
        if step.hold_after_ms > 0 {
            if hold_until.is_none() {
                if let Some(script) = self.instance_scripts.get_mut(&instance_id) {
                    script.hold_until =
                        Some(self.clock.now_ms().saturating_add(step.hold_after_ms));
                }
                return;
            }
            if self.clock.now_ms() < hold_until.unwrap_or(0) {
                return;
            }
        }
        if let Some(script) = self.instance_scripts.get_mut(&instance_id) {
            script.step_generation = generation;
        }
        let continuation_target = if scene_script.continues_to > 0 {
            Some(scene_script.continues_to)
        } else {
            Self::scripted_continuation_target(scene)
        };
        self.exit_scripted_cannons_for_instance(instance_id);
        self.clear_scripted_flights(instance_id);
        self.clear_scripted_mechanics_instance(instance_id, scene);
        if step.teleport_after > 0 {
            if let Some(point) = self
                .world_data
                .map(scene)
                .points
                .get(&step.teleport_after)
                .copied()
            {
                let members = self
                    .sessions
                    .iter()
                    .filter_map(|(session_id, session)| {
                        let role = session.role.as_ref()?;
                        (role.instance_id == instance_id).then_some(*session_id)
                    })
                    .collect::<Vec<_>>();
                for session_id in members {
                    self.teleport_in_map(session_id, point);
                }
            }
        }
        if next >= scene_len {
            self.clear_scripted_companions_for_instance(instance_id);
            self.send_scripted_guide_event(
                instance_id,
                scene,
                next.max(1) as i32,
                self.scripted_guide_ways(&scene_script, next, true),
            );
            if continue_after_ms > 0 {
                if let Some(target) = continuation_target {
                    let mut mechanics = std::mem::take(&mut self.dungeon_rt.scripted_mechanics);
                    let _ = mechanics.schedule_continuation(
                        instance_id,
                        scene,
                        target,
                        continue_after_ms,
                        self.clock.now_ms(),
                    );
                    self.dungeon_rt.scripted_mechanics = mechanics;
                    if let Some(script) = self.instance_scripts.get_mut(&instance_id) {
                        script.step = next;
                    }
                    return;
                }
            }
            let mut actors = self
                .instance_scripts
                .get_mut(&instance_id)
                .map(|script| std::mem::take(&mut script.actors))
                .unwrap_or_default();
            self.destroy_scripted_actors(scene, instance_id, &mut actors);
            if let Some(script) = self.instance_scripts.get_mut(&instance_id) {
                script.actors = actors;
                script.step = next;
            }
            if !self.pending_dungeon_completions.contains(&instance_id) {
                self.pending_dungeon_completions.push(instance_id);
            }
            return;
        }
        let Some(script) = self.instance_scripts.get_mut(&instance_id) else {
            return;
        };
        script.step = next;
        script.seen.clear();
        script.hold_until = None;
        script.step_started = false;
        self.start_script_step(instance_id);
    }

    pub(crate) fn script_trigger_reached(
        &self,
        scene: i64,
        trigger: &scripted::Trigger,
        pos: [f32; 3],
    ) -> bool {
        match trigger.kind {
            scripted::TriggerKind::Point => self
                .world_data
                .map(scene)
                .points
                .get(&trigger.id)
                .is_some_and(|point| {
                    let dx = pos[0] - point.x;
                    let dz = pos[2] - point.z;
                    dx * dx + dz * dz <= trigger.radius * trigger.radius
                }),
            scripted::TriggerKind::Region => self
                .world_data
                .map(scene)
                .regions
                .get(&trigger.id)
                .is_some_and(|region| region.contains(pos)),
            scripted::TriggerKind::Plot | scripted::TriggerKind::Message => true,
        }
    }

    pub(crate) fn script_trigger(
        &mut self,
        instance_id: i64,
        kind: scripted::TriggerKind,
        trigger_id: i64,
        pos: [f32; 3],
    ) {
        if self.scripted_rides.contains_key(&instance_id) {
            return;
        }
        let Some(script) = self.instance_scripts.get(&instance_id) else {
            return;
        };
        let Some(step) = script.scene.steps.get(script.step) else {
            return;
        };
        // Seek points are hiding places inspected only by the scheduled lookup.
        if step.mechanics.seek.is_some() {
            return;
        }
        let Some(index) = step.complete.iter().position(|trigger| {
            !trigger.is_interaction()
                && trigger.kind == kind
                && trigger.id == trigger_id
                && self.script_trigger_reached(script.scene.id, trigger, pos)
        }) else {
            return;
        };
        if let Some(script) = self.instance_scripts.get_mut(&instance_id) {
            script.seen.insert(index);
        }
        self.advance_script_instance(instance_id);
    }

    pub(crate) fn script_player_moved(&mut self, session_id: u64) {
        self.scripted_ride_player_moved(session_id);
        self.guild_challenge_player_moved(session_id);
        let Some((instance_id, role_id, pos)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| (role.instance_id, role.row.id, role.pos))
        else {
            return;
        };
        let Some((scene, slide, triggers)) =
            self.instance_scripts.get(&instance_id).map(|script| {
                let step = script.scene.steps.get(script.step);
                (
                    script.scene.id,
                    step.and_then(|step| step.mechanics.slide),
                    step.map(|step| step.complete.clone()).unwrap_or_default(),
                )
            })
        else {
            return;
        };
        let sliding = self
            .dungeon_rt
            .scripted_mechanics
            .players
            .get(&role_id)
            .is_some_and(|player| player.slide.is_sliding());
        for trigger in triggers {
            if matches!(
                trigger.kind,
                scripted::TriggerKind::Region | scripted::TriggerKind::Point
            ) {
                if let Some(slide) =
                    slide.filter(|_| sliding && self.script_trigger_reached(scene, &trigger, pos))
                {
                    let world_data = self.world_data.clone();
                    let resolver = scripted::LoopActorResolver {
                        world_data: world_data.as_ref(),
                        scene,
                    };
                    let mut mechanics = std::mem::take(&mut self.dungeon_rt.scripted_mechanics);
                    let _ = mechanics.end_slides(&[role_id], &slide, &resolver, self, scene);
                    self.dungeon_rt.scripted_mechanics = mechanics;
                }
                self.script_trigger(instance_id, trigger.kind, trigger.id, pos);
            }
        }
    }

    pub(crate) fn script_client_event(&mut self, session_id: u64, body: &[u8]) {
        let Ok(req) = ro3_proto::romsg::ClientDungeonEvent::decode(body) else {
            return;
        };
        let Ok(trigger_id) = req.str_cmd.parse::<i64>() else {
            return;
        };
        let Some((instance_id, pos)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| (role.instance_id, role.pos))
        else {
            return;
        };
        self.script_trigger(instance_id, scripted::TriggerKind::Message, trigger_id, pos);
    }

    pub(crate) fn script_plot_ended(&mut self, session_id: u64, body: &[u8]) {
        let Ok(req) = ro3_proto::romsg::PlotActingTriggerReq::decode(body) else {
            return;
        };
        let Some((instance_id, pos)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| (role.instance_id, role.pos))
        else {
            return;
        };
        self.script_trigger(instance_id, scripted::TriggerKind::Plot, req.plot_id, pos);
    }

    pub(crate) fn spawn_instance_waves(&mut self, scene: i64, instance_id: i64) {
        if self.dungeon_rt.instance_waves.contains_key(&instance_id) {
            return;
        }
        let mut groups = self.world_data.map(scene).spawn_groups.clone();
        groups.sort_by_key(|group| group.id);
        let mut next = 0;
        while next < groups.len() {
            let spawned = self.deploy_spawn_groups(scene, instance_id, Some(groups[next].id));
            next += 1;
            if !spawned.is_empty() {
                self.dungeon_rt.instance_waves.insert(instance_id, next);
                info!(
                    scene,
                    instance_id,
                    wave = next,
                    monsters = spawned.len(),
                    "private dungeon wave spawned"
                );
                return;
            }
        }
        self.dungeon_rt.instance_waves.insert(instance_id, next);
    }

    /// Advances a private instance only after every monster in its current wave is dead.
    pub(crate) fn advance_instance_wave(&mut self, instance_id: i64) {
        if self
            .monsters
            .values()
            .any(|unit| unit.instance_id == instance_id && unit.life == MonsterLife::Alive)
        {
            return;
        }
        let Some(next) = self.dungeon_rt.instance_waves.get(&instance_id).copied() else {
            return;
        };
        let Some((scene, group_id)) = self
            .monsters
            .values()
            .find(|unit| unit.instance_id == instance_id)
            .map(|unit| unit.scene)
            .and_then(|scene| {
                let mut groups = self.world_data.map(scene).spawn_groups.clone();
                groups.sort_by_key(|group| group.id);
                groups.get(next).map(|group| (scene, group.id))
            })
        else {
            if !self.completed_instances.contains(&instance_id) {
                self.pending_dungeon_completions.push(instance_id);
            }
            return;
        };
        let spawned = self.deploy_spawn_groups(scene, instance_id, Some(group_id));
        if spawned.is_empty() {
            return;
        }
        self.dungeon_rt.instance_waves.insert(instance_id, next + 1);
        info!(
            scene,
            instance_id,
            wave = next + 1,
            monsters = spawned.len(),
            "private dungeon wave advanced"
        );
    }

    pub(crate) fn spawn_monster(
        &mut self,
        scene: i64,
        instance_id: i64,
        template: MonsterTemplate,
        point: SpawnPoint,
        group_id: i32,
        respawn_seconds: u32,
    ) -> MonsterUnit {
        // Monster uids live above role and NPC uids: 1<<41 | serial (`MonsterService.UidBase`).
        self.scene_rt.monster_serial += 1;
        let now = self.clock.now_ms();
        let roam_time = u64::from(template.roam_time_ms);
        let next_roam_ms = now
            + if roam_time > 0 {
                rand::thread_rng().gen_range(0..roam_time)
            } else {
                0
            };
        // Resolve once per spawn. `None` is the cached non-Boss sentinel, so the
        // per-tick path never rebuilds BossSkillSets for ordinary monsters.
        let boss_options = ro3_data::boss_skills::BossSkillOptions::default();
        let mut boss_book =
            ro3_data::boss_skills::BossSkillSets::new(self.world_data.data(), boss_options)
                .for_npc(
                    i64::from(template.npc_id),
                    i64::from(template.normal_attack),
                );
        boss_book = boss_book
            .map(|book| raid_trials::exclude_trial_skills(book, template.npc_id))
            .filter(|book| !book.skills.is_empty());
        let boss_skills = boss_skills::phase_opener_for(boss_book.clone(), boss_options);
        let boss_rotation = boss_book.and_then(|book| {
            boss_skills::BossRotation::new(book, boss_options, self.world_data.data())
        });
        let spawn_y = self
            .world_data
            .map(scene)
            .nav
            .as_deref()
            .and_then(|nav| nav.walk_height(point.x, point.z, point.y))
            .unwrap_or(point.y);
        let unit = MonsterUnit {
            uid: (1i64 << 41) | self.scene_rt.monster_serial,
            scene,
            instance_id,
            pos: [point.x, spawn_y, point.z],
            face: point.face,
            home: [point.x, spawn_y, point.z],
            next_roam_ms,
            moving: None,
            target: None,
            companion_target: None,
            threat: HashMap::new(),
            hatred: HatredRules::read(self.world_data.data()),
            returning: false,
            boss_skills,
            boss_rotation,
            custom_data: Vec::new(),
            mvp: mvp::marker(self.world_data.data(), template.npc_id),
            next_swing_ms: 0,
            busy_until_ms: 0,
            next_chase_ms: 0,
            next_path_ms: 0,
            detour: Detour::default(),
            pending_hits: Vec::new(),
            pending_boss_hits: Vec::new(),
            pending_boss_warnings: Vec::new(),
            scripted_idle: false,
            group_id,
            home_point_id: point.id,
            respawn_seconds,
            life: MonsterLife::Alive,
            invulnerable: false,
            tower_damage_ratio: 0,
            tower_taken_ratio: 0,
            training_dummy: false,
            hp: template.max_hp,
            combat: MonsterCombat::from_template(&template),
            control: UnitControl::default(),
            buffs: Vec::new(),
            template,
            born_time_ms: now,
        };
        self.monsters.insert(unit.uid, unit.clone());
        if instance_id == 0 {
            self.scene_monsters
                .entry(scene)
                .or_default()
                .insert(unit.uid);
        } else {
            self.instance_monsters
                .entry(instance_id)
                .or_default()
                .insert(unit.uid);
        }
        unit
    }

    /// 31045: the overhead name/HP rows the client keeps separately from AOI entities
    /// (`WorldCoreService.BoardsAsync`). The self row is required even when nobody else
    /// is nearby, otherwise the client can leave its simple-unit cache empty.
    pub(crate) fn send_name_boards(&self, session_id: u64) {
        let Some(session) = self.sessions.get(&session_id) else {
            return;
        };
        let Some(viewer) = session.role.as_ref() else {
            return;
        };
        let viewer_id = viewer.row.id;
        let scene = viewer.scene;
        let instance_id = viewer.instance_id;
        let visible = self.aoi.get(&session_id);
        let mut candidates = self
            .scenes
            .get(&scene)
            .into_iter()
            .flatten()
            .filter_map(|member| self.sessions.get(member))
            .filter_map(|session| session.role.as_ref())
            .filter(|role| {
                role.instance_id == instance_id
                    && !role.scene_loading
                    && role.row.id != viewer_id
                    && visible.is_none_or(|set| !set.contains(&aoi::Entity::Role(role.row.id)))
            })
            .map(|role| {
                let dx = role.pos[0] - viewer.pos[0];
                let dy = role.pos[1] - viewer.pos[1];
                let dz = role.pos[2] - viewer.pos[2];
                let distance = dx * dx + dy * dy + dz * dz;
                (distance, role)
            })
            .collect::<Vec<_>>();
        candidates.sort_by(|(distance_a, role_a), (distance_b, role_b)| {
            distance_a
                .total_cmp(distance_b)
                .then(role_a.row.id.cmp(&role_b.row.id))
        });
        let mut boards: Vec<EntityNameBoard> = candidates
            .into_iter()
            .take(session.name_board_limit)
            .map(|(_, role)| EntityNameBoard {
                uid: role.row.id as u64,
                camp_id: 1,
                lv: role.row.level.max(0) as u64,
                guild_id: role.row.guild_id.max(0) as u64,
                hp_max: property_value(&role.properties, attr::MAX_HP).max(0) as u64,
                cur_hp: role.hp.max(0) as u64,
                pos_x: role.pos[0].floor() as i64 as u64,
                pos_y: role.pos[1].floor() as i64 as u64,
                pos_z: role.pos[2].floor() as i64 as u64,
                ..Default::default()
            })
            .collect();
        if boards.is_empty() {
            boards.push(EntityNameBoard {
                uid: viewer_id as u64,
                camp_id: 1,
                lv: viewer.row.level.max(0) as u64,
                guild_id: viewer.row.guild_id.max(0) as u64,
                hp_max: property_value(&viewer.properties, attr::MAX_HP).max(0) as u64,
                cur_hp: viewer.hp.max(0) as u64,
                pos_x: viewer.pos[0].floor() as i64 as u64,
                pos_y: viewer.pos[1].floor() as i64 as u64,
                pos_z: viewer.pos[2].floor() as i64 as u64,
                ..Default::default()
            });
        }
        let notice = NameBoardListNotify { datas: boards };
        let bytes = notice.encode_to_vec();
        if session.name_board_snapshot.borrow().as_slice() == bytes.as_slice() {
            return;
        }
        if self.send_game(session_id, msg_id::NAME_BOARDS, &notice) {
            *session.name_board_snapshot.borrow_mut() = bytes;
        }
    }

    pub(crate) fn join_scene(&mut self, session_id: u64) {
        let Some((scene, instance_id)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| (role.scene, role.instance_id))
        else {
            return;
        };
        let peers: Vec<u64> = self
            .scenes
            .get(&scene)
            .map(|members| {
                members
                    .iter()
                    .copied()
                    .filter(|member| {
                        self.sessions
                            .get(member)
                            .and_then(|session| session.role.as_ref())
                            .is_some_and(|role| role.instance_id == instance_id)
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.scenes.entry(scene).or_default().insert(session_id);
        self.aoi.remove(&session_id);
        self.sync_aoi(session_id, false);
        self.send_scripted_ride_states(session_id);
        self.send_name_boards(session_id);
        self.send_one_piece_map(session_id);
        if !peers.is_empty() {
            let mut ctx = SceneAoiContext::new(self.clock.now_secs() as i64);
            self.populate_scene_aoi(scene, instance_id, &mut ctx);
            for peer in peers {
                self.sync_aoi_with_context(peer, scene, instance_id, false, &mut ctx);
                self.send_name_boards(peer);
            }
        }
    }

    /// Removes a role from scene visibility and tells the remaining viewers.
    pub(crate) fn scene_generation(&mut self, scene: i64) -> u64 {
        if let Some(generation) = self.scene_generations.get(&scene) {
            return *generation;
        }
        self.scene_rt.next_scene_generation += 1;
        let generation = self.scene_rt.next_scene_generation;
        self.scene_generations.insert(scene, generation);
        generation
    }

    pub(crate) fn leave_scene(
        &mut self,
        session_id: u64,
        scene: i64,
        generation: u64,
        instance_id: i64,
    ) {
        self.leave_scene_inner(session_id, scene, generation, instance_id, false);
    }

    pub(crate) fn leave_scene_inner(
        &mut self,
        session_id: u64,
        scene: i64,
        generation: u64,
        instance_id: i64,
        preserve_guild_challenge: bool,
    ) {
        self.rift_leave(session_id, instance_id);
        self.casual_leave(session_id, instance_id);
        self.exit_scripted_cannon(session_id);
        self.exit_scripted_ride(session_id);
        if !preserve_guild_challenge {
            self.guild_challenge_leave(session_id, instance_id);
        }
        self.cancel_life_forge(session_id);
        self.cancel_gathering(session_id, true);
        if let Some(session) = self.sessions.get(&session_id) {
            session.name_board_snapshot.borrow_mut().clear();
        }
        let _ = self.territory_escort_cleanup_viewer_aoi(session_id);
        let escort_runtime = self.territory_escort.clone();
        let escort_carts = self.dungeon_rt.territory_escort_carts.clone();
        let _ = self.territory_escort_cleanup_cart_viewer_aoi(
            session_id,
            &escort_runtime,
            &escort_carts,
        );
        self.chat.leave_scene(session_id, scene, generation);
        let mut empty = false;
        if let Some(members) = self.scenes.get_mut(&scene) {
            members.remove(&session_id);
            empty = members.is_empty();
        }
        self.aoi.remove(&session_id);
        if empty {
            self.scenes.remove(&scene);
            self.scene_generations.remove(&scene);
        }
        let peers: Vec<u64> = self
            .scenes
            .get(&scene)
            .map(|members| {
                members
                    .iter()
                    .copied()
                    .filter(|member| {
                        self.sessions
                            .get(member)
                            .and_then(|session| session.role.as_ref())
                            .is_some_and(|role| role.instance_id == instance_id)
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !peers.is_empty() {
            let mut ctx = SceneAoiContext::new(self.clock.now_secs() as i64);
            self.populate_scene_aoi(scene, instance_id, &mut ctx);
            for peer in peers {
                self.sync_aoi_with_context(peer, scene, instance_id, false, &mut ctx);
                self.send_name_boards(peer);
            }
        }
        if instance_id != 0 && !self.instance_has_loaded_or_loading_member(scene, instance_id) {
            self.cleanup_instance_monsters(instance_id);
        }
    }

    pub(crate) fn instance_has_loaded_or_loading_member(
        &self,
        scene: i64,
        instance_id: i64,
    ) -> bool {
        self.scenes.get(&scene).is_some_and(|members| {
            members.iter().any(|member| {
                self.sessions
                    .get(member)
                    .and_then(|session| session.role.as_ref())
                    .is_some_and(|role| role.instance_id == instance_id)
            })
        }) || self.sessions.values().any(|session| {
            session.role.as_ref().is_some_and(|role| {
                role.scene == scene && role.instance_id == instance_id && role.scene_loading
            })
        })
    }

    pub(crate) fn cleanup_instance_monsters(&mut self, instance_id: i64) {
        self.cleanup_guild_challenge_melody_waves(instance_id);
        self.cleanup_guild_challenge_melody_encounter(instance_id);
        self.exit_guild_challenge_cannons_for_run(instance_id);
        self.exit_scripted_cannons_for_instance(instance_id);
        self.exit_scripted_rides_for_instance(instance_id);
        self.clear_scripted_flights(instance_id);
        self.whale_back.remove(&instance_id);
        if let Some(scene) = self
            .guild_challenge
            .runs
            .get(&instance_id)
            .map(|run| run.scene)
        {
            if let Some(mut actors) = self.guild_challenge_actors.remove(&instance_id) {
                let world_data = self.world_data.clone();
                let resolver = scripted::LoopActorResolver {
                    world_data: world_data.as_ref(),
                    scene,
                };
                actors.destroy_runtime(&resolver, self, scene, instance_id);
            }
        } else {
            self.guild_challenge_actors.remove(&instance_id);
        }
        let script_actors = self.instance_scripts.get_mut(&instance_id).map(|script| {
            let scene = script.scene.id;
            (scene, std::mem::take(&mut script.actors))
        });
        if let Some((scene, mut actors)) = script_actors {
            self.clear_scripted_mechanics_instance(instance_id, scene);
            self.destroy_scripted_actors(scene, instance_id, &mut actors);
        }
        self.clear_instance_actors(instance_id);
        self.dungeon_rt.instance_waves.remove(&instance_id);
        self.instance_init.remove(&instance_id);
        self.instance_leaders.remove(&instance_id);
        self.instance_started_ms.remove(&instance_id);
        self.instance_deadlines.remove(&instance_id);
        self.casual_battle.matches.remove(&instance_id);
        self.tower_attempts.remove(&instance_id);
        self.tower_pet_casts
            .retain(|cast| cast.instance_id != instance_id);
        self.training_attempts
            .retain(|_, attempt| attempt.instance_id != instance_id);
        self.valhalla_attempts.remove(&instance_id);
        self.dungeon_rt.valhalla_bosses.remove(&instance_id);
        self.realm_attempts.remove(&instance_id);
        self.completed_instances.remove(&instance_id);
        self.pending_dungeon_completions
            .retain(|id| *id != instance_id);
        self.dungeon_rt
            .pending_dungeon_failures
            .retain(|id| *id != instance_id);
        self.dungeon_rt.pending_ejections.remove(&instance_id);
        self.dungeon_rt.ejection_attempts.remove(&instance_id);
        self.instance_scripts.remove(&instance_id);
        self.territory_instances.remove(&instance_id);
        self.war_machines.remove_room(instance_id);
        self.war_projectiles.remove_room(instance_id);
        self.league_instances.retain(|_, id| *id != instance_id);
        self.league_instance_data.remove(&instance_id);
        self.guild_home_instances.retain(|_, id| *id != instance_id);
        self.guild_home_data.remove(&instance_id);
    }

    pub(crate) fn clear_instance_actors(&mut self, instance_id: i64) {
        let madogears = self
            .casual_battle
            .matches
            .get(&instance_id)
            .map(|match_state| {
                match_state
                    .arena
                    .madogears
                    .values()
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for unit in madogears {
            let tracked = self
                .aoi
                .iter()
                .filter(|(_, visible)| visible.contains(&crate::aoi::Entity::Npc(unit.uid)))
                .map(|(session, _)| *session)
                .collect::<Vec<_>>();
            for visible in self.aoi.values_mut() {
                visible.remove(&crate::aoi::Entity::Npc(unit.uid));
            }
            for session in tracked {
                self.send_game(
                    session,
                    crate::msg_id::SYNC_AOI_VIEW,
                    &crate::scripted::actor_aoi_leave_data(vec![unit.uid as u64]),
                );
            }
        }
        self.clear_raid_trials_for_instance(instance_id, self.clock.now_ms());
        self.clear_scripted_companions_for_instance(instance_id);
        self.instance_monsters.remove(&instance_id);
        self.monsters
            .retain(|_, unit| unit.instance_id != instance_id);
        let removed_pets = self
            .tower_pets
            .iter()
            .filter_map(|(uid, pet)| (pet.instance_id == instance_id).then_some(*uid))
            .collect::<Vec<_>>();
        for uid in removed_pets {
            if let Some(pet) = self.tower_pets.remove(&uid) {
                self.broadcast_entity_at_instance(
                    pet.scene,
                    instance_id,
                    aoi::Entity::Npc(uid),
                    pet.pos,
                    0,
                    msg_id::SYNC_AOI_VIEW,
                    &scripted::actor_aoi_leave_data(vec![uid as u64]),
                );
            }
        }
        self.boss_grounds
            .retain(|_, ground| ground.instance_id != instance_id);
        self.scene_rt
            .spawn_used
            .retain(|(_, instance, _), _| *instance != instance_id);
    }

    fn populate_scene_aoi(&self, scene: i64, instance_id: i64, ctx: &mut SceneAoiContext) {
        let grid = &mut ctx.grid;
        let forced = &mut ctx.forced;
        grid.clear();
        forced.clear();
        if let Some(members) = self.scenes.get(&scene) {
            for member in members {
                let Some(session) = self.sessions.get(member) else {
                    continue;
                };
                if session.self_pending {
                    continue;
                }
                let Some(role) = session
                    .role
                    .as_ref()
                    .filter(|role| !role.scene_loading && role.instance_id == instance_id)
                else {
                    continue;
                };
                grid.insert(aoi::Candidate {
                    entity: aoi::Entity::Role(role.row.id),
                    pos: role.pos,
                });
            }
        }
        let monster_uids = if instance_id == 0 {
            self.scene_monsters.get(&scene)
        } else {
            self.instance_monsters.get(&instance_id)
        };
        if let Some(uids) = monster_uids {
            for uid in uids {
                let Some(unit) = self
                    .monsters
                    .get(uid)
                    .filter(|unit| unit.scene == scene && unit.instance_id == instance_id)
                else {
                    continue;
                };
                grid.insert(aoi::Candidate {
                    entity: aoi::Entity::Monster(unit.uid),
                    pos: unit.pos,
                });
            }
        }
        for npc in &self.world_data.map(scene).npcs {
            grid.insert(aoi::Candidate {
                entity: aoi::Entity::Npc(npc.uid),
                pos: [npc.x, npc.y, npc.z],
            });
        }
        grid.extend(self.gathering_candidates(scene, instance_id));
        grid.extend(self.rift_candidates(scene, instance_id));
        grid.extend(self.melody_prop_candidates(scene, instance_id));
        if instance_id == 0 {
            grid.extend(
                self.stalls
                    .values()
                    .filter(|row| !row.ended && row.scene_entry == scene)
                    .map(|row| aoi::Candidate {
                        entity: aoi::Entity::Npc(self.stall_actor_uid(row)),
                        pos: [row.x, row.y, row.z],
                    }),
            );
        }
        for ground in self
            .boss_grounds
            .values()
            .filter(|ground| ground.scene == scene && ground.instance_id == instance_id)
        {
            grid.insert(aoi::Candidate {
                entity: aoi::Entity::Npc(ground.uid as i64),
                pos: ground.pos,
            });
        }
        if instance_id != 0 {
            if let Some(script) = self.instance_scripts.get(&instance_id) {
                grid.extend(self.scripted_actor_candidates(scene, &script.actors));
            }
            grid.extend(self.casual_supply_candidates(instance_id));
            grid.extend(self.survivor_candidates(instance_id));
            grid.extend(self.raid_trial_candidates(scene, instance_id));
            grid.extend(tower_pets::candidates(&self.tower_pets, scene, instance_id));
            grid.extend(self.scripted_companion_candidates(scene, instance_id));
            grid.extend(self.guild_challenge_actor_candidates(scene, instance_id));
        }
        for (uid, flight) in &self.scripted_flights {
            if flight.scene == scene && flight.instance_id == instance_id {
                forced.insert(aoi::Entity::Monster(*uid));
            }
        }
    }

    fn viewer_extra_aoi_candidates(&self, session_id: u64, ctx: &mut SceneAoiContext) {
        let extra = &mut ctx.extra;
        extra.clear();
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        extra.extend(self.war_machine_aoi_candidates(role));
        let cargo = self.territory_escort_cargo_aoi(&self.territory_escort, role, ctx.now_secs);
        extra.extend(cargo);
        let carts = self.territory_escort_cart_aoi(
            &self.territory_escort,
            &self.dungeon_rt.territory_escort_carts,
            role,
            ctx.now_secs,
        );
        extra.extend(carts);
    }

    fn sync_aoi_with_context(
        &mut self,
        session_id: u64,
        scene: i64,
        instance_id: i64,
        reset: bool,
        ctx: &mut SceneAoiContext,
    ) {
        let Some(session) = self.sessions.get(&session_id) else {
            return;
        };
        if session.self_pending {
            return;
        }
        let Some(role) = session.role.as_ref() else {
            return;
        };
        if role.scene_loading || role.scene != scene || role.instance_id != instance_id {
            return;
        }
        let role_id = role.row.id;
        let pos = role.pos;
        let view_limit = session.view_limit;
        self.viewer_extra_aoi_candidates(session_id, ctx);
        let empty = HashSet::new();
        let previous = self.aoi.get(&session_id).unwrap_or(&empty);
        let selection = ctx.grid.select_for_viewer(
            previous,
            pos,
            reset,
            view_limit,
            &ctx.forced,
            &ctx.extra,
            Some(role_id),
        );
        self.apply_aoi_selection(session_id, scene, instance_id, reset, selection);
    }

    fn apply_aoi_selection(
        &mut self,
        session_id: u64,
        scene: i64,
        instance_id: i64,
        reset: bool,
        selection: aoi::Selection,
    ) {
        if reset || !selection.entered.is_empty() || !selection.left.is_empty() {
            let now = self.clock.now_ms();
            let mut bases = Vec::with_capacity(selection.entered.len());
            for entity in &selection.entered {
                if let Some(base) = tower_pets::entity(&self.tower_pets, *entity, now) {
                    bases.push(base);
                    continue;
                }
                if let Some(base) = self.raid_trial_entity(scene, instance_id, *entity, now) {
                    bases.push(base);
                    continue;
                }
                if let Some(base) = self.casual_supply_entity(instance_id, *entity, now) {
                    bases.push(base);
                    continue;
                }
                if let Some(base) = self.survivor_entity(instance_id, *entity, now) {
                    bases.push(base);
                    continue;
                }
                if let Some(base) = self.scripted_companion_entity(scene, instance_id, *entity, now)
                {
                    bases.push(base);
                    continue;
                }
                if instance_id != 0 {
                    if let Some(actors) = self.guild_challenge_actors.get(&instance_id) {
                        if let Some(actor) = scripted::actor_for_aoi_entity(actors, *entity) {
                            if let Some(base) =
                                self.scripted_actor_entity(scene, actors, actor, now)
                            {
                                bases.push(base);
                            }
                            continue;
                        }
                    }
                    if let Some(script) = self.instance_scripts.get(&instance_id) {
                        if let Some(actor) = scripted::actor_for_aoi_entity(&script.actors, *entity)
                        {
                            if let Some(base) =
                                self.scripted_actor_entity(scene, &script.actors, actor, now)
                            {
                                bases.push(base);
                            }
                            continue;
                        }
                    }
                }
                match *entity {
                    aoi::Entity::Role(role_id) => {
                        let Some(role) = self
                            .role_owner
                            .get(&role_id)
                            .and_then(|owner| self.sessions.get(owner))
                            .and_then(|session| session.role.as_ref())
                        else {
                            continue;
                        };
                        let mut base = self_entity(
                            &role.row,
                            &role.properties,
                            role.pos,
                            role.face,
                            &role.buffs,
                            role.control,
                            role.dead,
                            self.casual_role_camp(role.row.id)
                                .map(i64::from)
                                .unwrap_or_else(|| self.parties.team_id_of(role.row.id)),
                        );
                        base.cur_use_appearances =
                            role.appearance.wardrobe.cur_use_appearances.clone();
                        base.cur_rider =
                            appearance::rider_mount(self.world_data.data(), &role.appearance);
                        bases.push(base);
                    }
                    aoi::Entity::Monster(uid) => {
                        if let Some(base) = self.territory_escort_cart_entity(
                            &self.territory_escort,
                            &self.dungeon_rt.territory_escort_carts,
                            uid,
                            now,
                        ) {
                            bases.push(base);
                            continue;
                        }
                        if let Some(unit) = self.monsters.get(&uid) {
                            bases.push(monster_entity(unit, now));
                        }
                    }
                    aoi::Entity::Npc(uid) => {
                        if instance_id == 0 {
                            if let Some(row) = self
                                .stalls
                                .values()
                                .find(|row| !row.ended && self.stall_actor_uid(row) == uid)
                            {
                                bases.push(self.stall_actor_entity(row));
                                continue;
                            }
                        }
                        if let Some(prop) = self.melody_props.get(&uid) {
                            bases.push(self.melody_prop_entity(prop, now));
                            continue;
                        }
                        if let Some(base) = self.boss_ground_entity(uid, now) {
                            bases.push(base);
                            continue;
                        }
                        if let Some(base) = self.gathering_entity(scene, uid, now) {
                            bases.push(base);
                            continue;
                        }
                        if let Some(base) = self.rift_entity(scene, uid, now) {
                            bases.push(base);
                            continue;
                        }
                        if let Some(base) = self.territory_escort_cargo_entity(scene, uid, now) {
                            bases.push(base);
                            continue;
                        }
                        if instance_id != 0 {
                            if let Some(base) = self.war_machine_aoi_entity(instance_id, uid, now) {
                                bases.push(base);
                                continue;
                            }
                        }
                        if let Some(npc) = self
                            .world_data
                            .map(scene)
                            .npcs
                            .iter()
                            .find(|npc| npc.uid == uid)
                        {
                            bases.push(npc_entity(npc));
                        }
                    }
                }
            }
            let leave_aoi: Vec<u64> = selection
                .left
                .iter()
                .map(|entity| match *entity {
                    aoi::Entity::Role(id) | aoi::Entity::Monster(id) | aoi::Entity::Npc(id) => {
                        id as u64
                    }
                })
                .collect();
            self.send_game(
                session_id,
                msg_id::SYNC_AOI_VIEW,
                &AoIViewChangeData {
                    bases,
                    leave_aoi,
                    b_reset: reset,
                    ..Default::default()
                },
            );
        }
        self.aoi.insert(session_id, selection.visible);
        self.casual_madogear_seen(session_id);
    }

    /// Visibility for a freshly loaded client. Each client keeps its own visible set so the
    /// 60 m view radius and 68 m leave radius can differ without thrashing at the boundary.
    pub(crate) fn sync_aoi(&mut self, session_id: u64, reset: bool) {
        let Some(session) = self.sessions.get(&session_id) else {
            return;
        };
        if session.self_pending {
            return;
        }
        let Some(role) = session.role.as_ref() else {
            return;
        };
        if role.scene_loading {
            return;
        }
        let scene = role.scene;
        let instance_id = role.instance_id;
        let mut ctx = SceneAoiContext::new(self.clock.now_secs() as i64);
        self.populate_scene_aoi(scene, instance_id, &mut ctx);
        self.sync_aoi_with_context(session_id, scene, instance_id, reset, &mut ctx);
    }

    pub(crate) fn sync_all_aoi(&mut self) {
        let mut groups: HashMap<(i64, i64), Vec<u64>> = HashMap::new();
        for (&session_id, session) in &self.sessions {
            if session.self_pending {
                continue;
            }
            let Some(role) = session.role.as_ref() else {
                continue;
            };
            if role.scene_loading {
                continue;
            }
            groups
                .entry((role.scene, role.instance_id))
                .or_default()
                .push(session_id);
        }
        if groups.is_empty() {
            return;
        }
        let mut ctx = SceneAoiContext::new(self.clock.now_secs() as i64);
        for ((scene, instance_id), session_ids) in groups {
            self.populate_scene_aoi(scene, instance_id, &mut ctx);
            for session_id in session_ids {
                self.sync_aoi_with_context(session_id, scene, instance_id, false, &mut ctx);
            }
        }
    }

    pub(crate) fn broadcast_scene<M: Message>(
        &self,
        scene: i64,
        except: u64,
        msg_id: u32,
        message: &M,
    ) {
        let Some(members) = self.scenes.get(&scene) else {
            return;
        };
        if members.is_empty() || (members.len() == 1 && members.contains(&except)) {
            return;
        }
        let envelope = encode_entity_envelope(msg_id, message);
        for member in members {
            if *member == except {
                continue;
            }
            if let Some(session) = self.sessions.get(member) {
                if session.self_pending
                    || session
                        .role
                        .as_ref()
                        .is_none_or(|role| role.instance_id != 0)
                {
                    continue;
                }
                session.channel.send(2, envelope.clone());
            }
        }
    }

    pub(crate) fn broadcast_scene_at<M: Message>(
        &self,
        scene: i64,
        source_pos: [f32; 3],
        except: u64,
        msg_id: u32,
        message: &M,
    ) {
        let instance_id = self
            .sessions
            .get(&except)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.instance_id)
            .unwrap_or(0);
        if let Some(role_id) = self
            .sessions
            .get(&except)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        {
            self.broadcast_entity_at_instance(
                scene,
                instance_id,
                aoi::Entity::Role(role_id),
                source_pos,
                except,
                msg_id,
                message,
            );
        }
    }

    pub(crate) fn broadcast_scene_at_instance<M: Message>(
        &self,
        scene: i64,
        instance_id: i64,
        source_pos: [f32; 3],
        except: u64,
        msg_id: u32,
        message: &M,
    ) {
        let Some(members) = self.scenes.get(&scene) else {
            return;
        };
        if members.is_empty() || (members.len() == 1 && members.contains(&except)) {
            return;
        }
        let envelope = encode_entity_envelope(msg_id, message);
        for member in members {
            if *member == except {
                continue;
            }
            let Some(session) = self.sessions.get(member) else {
                continue;
            };
            if session.self_pending {
                continue;
            }
            let visible = session.role.as_ref().is_some_and(|role| {
                role.instance_id == instance_id && aoi::within_leave(source_pos, role.pos)
            });
            if visible {
                session.channel.send(2, envelope.clone());
            }
        }
    }

    pub(crate) fn role_pos(&self, role_id: i64) -> Option<[f32; 3]> {
        self.role_owner
            .get(&role_id)
            .and_then(|session_id| self.sessions.get(session_id))
            .and_then(|session| session.role.as_ref())
            .map(|role| role.pos)
    }

    pub(crate) fn monster_pos(&self, uid: i64) -> Option<[f32; 3]> {
        self.monsters.get(&uid).map(|unit| unit.pos)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn broadcast_entity_at_instance<M: Message>(
        &self,
        scene: i64,
        instance_id: i64,
        entity: aoi::Entity,
        source_pos: [f32; 3],
        except: u64,
        msg_id: u32,
        message: &M,
    ) {
        let Some(members) = self.scenes.get(&scene) else {
            return;
        };
        if members.is_empty() || (members.len() == 1 && members.contains(&except)) {
            return;
        }
        let source_session = match entity {
            aoi::Entity::Role(id) => self.role_owner.get(&id).copied(),
            _ => None,
        };
        let envelope = encode_entity_envelope(msg_id, message);
        let always_visible = self.entity_always_visible(scene, instance_id, entity);
        for member in members {
            if *member == except {
                continue;
            }
            let Some(session) = self.sessions.get(member) else {
                continue;
            };
            if session.self_pending {
                continue;
            }
            let is_source = source_session == Some(*member);
            let visible = session.role.as_ref().is_some_and(|role| {
                role.instance_id == instance_id
                    && !role.scene_loading
                    && (always_visible || aoi::within_leave(source_pos, role.pos))
                    && (is_source || self.aoi.get(member).is_none_or(|set| set.contains(&entity)))
            });
            if visible {
                session.channel.send(2, envelope.clone());
            }
        }
    }

    pub(crate) fn broadcast_role<M: Message>(
        &self,
        scene: i64,
        role_id: i64,
        except: u64,
        msg_id: u32,
        message: &M,
    ) {
        if let Some(pos) = self.role_pos(role_id) {
            let instance_id = self
                .role_owner
                .get(&role_id)
                .and_then(|session_id| self.sessions.get(session_id))
                .and_then(|session| session.role.as_ref())
                .map(|role| role.instance_id)
                .unwrap_or(0);
            self.broadcast_entity_at_instance(
                scene,
                instance_id,
                aoi::Entity::Role(role_id),
                pos,
                except,
                msg_id,
                message,
            );
        } else {
            self.broadcast_scene(scene, except, msg_id, message);
        }
    }

    pub(crate) fn broadcast_monster<M: Message>(
        &self,
        scene: i64,
        uid: i64,
        except: u64,
        msg_id: u32,
        message: &M,
    ) {
        if let Some(pos) = self.monster_pos(uid) {
            let instance_id = self
                .monsters
                .get(&uid)
                .map(|unit| unit.instance_id)
                .unwrap_or(0);
            self.broadcast_entity_at_instance(
                scene,
                instance_id,
                aoi::Entity::Monster(uid),
                pos,
                except,
                msg_id,
                message,
            );
        } else {
            self.broadcast_scene(scene, except, msg_id, message);
        }
    }

    pub(crate) fn broadcast_unit<M: Message>(
        &self,
        scene: i64,
        unit_id: i64,
        except: u64,
        msg_id: u32,
        message: &M,
    ) {
        if self.role_pos(unit_id).is_some() {
            self.broadcast_role(scene, unit_id, except, msg_id, message);
        } else {
            self.broadcast_monster(scene, unit_id, except, msg_id, message);
        }
    }
}
