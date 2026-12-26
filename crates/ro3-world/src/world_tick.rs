//! World loop tick orchestration, monster AI ticks, scripted/party ticks, and boss mechanics.

use super::*;

impl LoopState {
    pub(crate) fn tick_scene_loading_deadlines(&mut self) {
        let now = self.clock.now_ms();
        let mut expired = Vec::new();
        for (session_id, session) in &self.sessions {
            if let Some(role) = session.role.as_ref() {
                if role.scene_loading
                    && !role.scene_recovery_required
                    && role.scene_loading_deadline_ms != 0
                    && now >= role.scene_loading_deadline_ms
                {
                    expired.push(*session_id);
                }
            }
        }
        for session_id in expired {
            if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                role.scene_recovery_required = true;
                warn!(
                    role = role.row.id,
                    scene = role.scene,
                    "scene load timed out; recovery required"
                );
            }
        }
    }

    pub(crate) fn tick_dungeon_deadlines(&mut self) {
        let now = self.clock.now_ms();
        let expired = self
            .instance_deadlines
            .iter()
            .filter(|(instance, deadline)| {
                !self.completed_instances.contains(instance)
                    && !self
                        .realm_attempts
                        .get(instance)
                        .is_some_and(|attempt| attempt.preparing)
                    && now >= **deadline
            })
            .map(|(instance, _)| *instance)
            .collect::<Vec<_>>();
        for instance_id in expired {
            if !self
                .dungeon_rt
                .pending_dungeon_failures
                .contains(&instance_id)
            {
                self.dungeon_rt.pending_dungeon_failures.push(instance_id);
            }
        }
    }

    pub(crate) async fn eject_expired_dungeons(&mut self) {
        let now = self.clock.now_ms();
        let expired = self
            .dungeon_rt
            .pending_ejections
            .iter()
            .filter(|(_, deadline)| now >= **deadline)
            .map(|(instance, _)| *instance)
            .collect::<Vec<_>>();
        for instance_id in expired {
            let sessions = self
                .sessions
                .iter()
                .filter_map(|(session_id, session)| {
                    let role = session.role.as_ref()?;
                    (role.instance_id == instance_id).then_some(*session_id)
                })
                .collect::<Vec<_>>();
            let mut all_left = true;
            for session_id in sessions {
                let _ = self.leave_dungeon(session_id, &[]).await;
                if self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                    .is_some_and(|role| role.instance_id == instance_id)
                {
                    all_left = false;
                }
            }
            if all_left {
                self.dungeon_rt.pending_ejections.remove(&instance_id);
                self.dungeon_rt.ejection_attempts.remove(&instance_id);
                continue;
            }
            let attempts = self
                .dungeon_rt
                .ejection_attempts
                .entry(instance_id)
                .or_default();
            *attempts = attempts.saturating_add(1);
            if *attempts >= 12 {
                warn!(instance_id, "dungeon settled ejection exhausted retries");
                self.dungeon_rt.pending_ejections.remove(&instance_id);
                self.dungeon_rt.ejection_attempts.remove(&instance_id);
            } else if self.dungeon_rt.pending_ejections.contains_key(&instance_id) {
                self.dungeon_rt
                    .pending_ejections
                    .insert(instance_id, now.saturating_add(5_000));
            }
        }
    }

    pub(crate) async fn tick(&mut self) {
        self.tick_tavern().await;
        self.tick_adventure_groups().await;
        self.settle_pending_tasks().await;
        self.tick_wild_afk(self.clock.now_ms()).await;
        self.tick_gathering().await;
        Box::pin(self.tick_rift()).await;
        Box::pin(self.tick_casual_battle()).await;
        self.survivor_tick().await;
        self.tick_dungeon_matches();
        self.tick_dungeon_deadlines();
        self.tick_tower_attempts(self.clock.now_ms()).await;
        self.tick_tower_pet_casts(self.clock.now_ms());
        self.tick_tower_pets(self.clock.now_ms());
        self.tick_training_attempts(self.clock.now_ms()).await;
        self.tick_realm_attempts(self.clock.now_ms());
        if self.config.guild_founding == GuildFoundingMode::Responders {
            self.expire_guild_foundings().await;
        }
        if !self.guild_building_pending.is_empty() {
            self.complete_guild_buildings().await;
        }
        self.tick_guild_campfires().await;
        if let Err(error) = Box::pin(self.tick_guild_challenge()).await {
            warn!(%error, "guild challenge tick failed");
        }
        if let Err(error) = Box::pin(self.tick_guild_challenge_runs()).await {
            warn!(%error, "guild challenge run tick failed");
        }
        if let Err(error) = self.tick_guild_challenge_auctions().await {
            warn!(%error, "guild challenge auction tick failed");
        }
        if let Err(error) = self.tick_activity_auction_publications().await {
            warn!(%error, "activity auction publication tick failed");
        }
        self.tick_guild_caravans().await;
        self.guild_market_tick(self.clock.now_ms() as i64).await;
        self.tick_market().await;
        self.tick_war_machines().await;
        self.tick_war_vehicles().await;
        self.tick_war_projectiles().await;
        if !self.territory_auction_rounds.is_empty() {
            self.process_territory_auto_bids().await;
        }
        if !self.territory_queue_roles.is_empty() {
            self.process_territory_queue().await;
        }
        if !self.territory_instances.is_empty() {
            self.process_territory_capture().await;
            self.expire_territory_instances().await;
        }
        if let Err(error) = self.tick_territory_escort_runtime().await {
            warn!(%error, "territory escort tick failed");
        }
        self.tick_territory_season().await;
        if self.league_schedule_pending || !self.league_instances.is_empty() {
            let now = self.clock.now_ms();
            if now >= self.timers.next_league_settlement_tick_ms {
                self.settle_due_league_matches().await;
                self.persist_league_scores().await;
                self.timers.next_league_settlement_tick_ms = now.saturating_add(1_000);
            }
        }
        self.tick_scripted_instances().await;
        self.expire_grace(self.clock.now_instant()).await;
        self.tick_deadlines(self.clock.now_instant());
        self.tick_scene_loading_deadlines();
        self.tick_parties();
        self.tick_monsters().await;
        self.tick_halos(self.clock.now_ms());
        self.tick_buffs();
        self.tick_hymns(self.clock.now_ms());
        self.sync_all_aoi();
        let board_now = self.clock.now_ms();
        if board_now >= self.timers.next_name_board_tick_ms {
            let viewers = self
                .sessions
                .iter()
                .filter_map(|(session_id, session)| {
                    session
                        .role
                        .as_ref()
                        .filter(|role| !role.scene_loading)
                        .map(|_| *session_id)
                })
                .collect::<Vec<_>>();
            for session_id in viewers {
                self.send_name_boards(session_id);
            }
            self.timers.next_name_board_tick_ms = board_now + 1_000;
        }
        if board_now >= self.timers.next_activity_rollover_ms {
            let viewers = self
                .sessions
                .iter()
                .filter_map(|(session_id, session)| session.role.as_ref().map(|_| *session_id))
                .collect::<Vec<_>>();
            for session_id in viewers {
                if Box::pin(self.refresh_progression_activity(session_id)).await {
                    self.send_progression_activity_sync(session_id);
                    self.tasks_reconnect_sync(session_id);
                }
                if self.refresh_new_activity(session_id).await {
                    self.send_new_activity_sync(session_id);
                }
            }
            self.timers.next_activity_rollover_ms = board_now + 1_000;
        }
        self.settle_kill_rewards().await;
        self.eject_expired_dungeons().await;
        let now = self.clock.now_instant();
        let interval = self.config.position_save_interval;
        let pending: Vec<_> = self
            .pending_final_checkpoints
            .iter()
            .filter(|(_, pending)| now >= pending.next_attempt)
            .map(|(_, pending)| pending.checkpoint)
            .collect();
        for checkpoint in pending {
            self.enqueue_checkpoint(checkpoint, persistence::CheckpointKind::Final);
        }
        self.retry_capacity_cleanups().await;
        let mut saves = Vec::new();
        for session in self.sessions.values() {
            if let Some(role) = session.role.as_ref() {
                if role.dirty
                    && !role.scene_loading
                    && !self.persist.has_pending(role.row.id)
                    && now.duration_since(role.last_save) >= interval
                    && role
                        .retry_after
                        .is_none_or(|retry_after| now >= retry_after)
                {
                    saves.push(role.checkpoint);
                }
            }
        }
        for checkpoint in saves {
            self.enqueue_checkpoint(checkpoint, persistence::CheckpointKind::Periodic);
        }
        if !self.async_persist_enabled {
            self.flush_all_checkpoints().await;
        }
    }

    pub(crate) fn scripted_continuation_target(scene: i64) -> Option<i64> {
        // ReconstructedDungeons.json records the 1000201 -> 1000301 transition in its
        // evidence/guessed notes; the JSON has no machine-readable target field.
        match scene {
            1000201 => Some(1000301),
            _ => None,
        }
    }

    pub(crate) async fn continue_scripted_instance(
        &mut self,
        continuation: scripted::SceneContinuation,
    ) {
        let members = self
            .sessions
            .iter()
            .filter_map(|(session_id, session)| {
                let role = session.role.as_ref()?;
                (role.instance_id == continuation.instance_id).then_some((*session_id, role.row.id))
            })
            .collect::<Vec<_>>();
        let Some((session_id, _)) = members.first().copied() else {
            self.cleanup_instance_monsters(continuation.instance_id);
            return;
        };
        let request = EnterDungeonReq {
            scene_entry: continuation.to_scene,
            ..Default::default()
        };
        if let Err(error) =
            Box::pin(self.enter_dungeon_inner(session_id, &request.encode_to_vec(), Some(members)))
                .await
        {
            warn!(
                instance_id = continuation.instance_id,
                from = continuation.from_scene,
                to = continuation.to_scene,
                %error,
                "scripted scene continuation failed closed"
            );
        }
    }

    pub(crate) async fn tick_scripted_instances(&mut self) {
        let now = self.clock.now_ms();
        self.advance_scripted_rides(now);
        self.advance_scripted_flights(now);
        self.tick_raid_trials(now);
        self.tick_scripted_companions(now);
        let continuations = self.dungeon_rt.scripted_mechanics.due_continuations(now);
        for continuation in continuations {
            if self
                .dungeon_rt
                .scripted_mechanics
                .take_continuation(continuation.instance_id, continuation.from_scene, now)
                .is_some()
            {
                self.continue_scripted_instance(continuation).await;
            }
        }
        let shelters = self.dungeon_rt.scripted_mechanics.due_shelters(now);
        for event in shelters {
            if self
                .dungeon_rt
                .scripted_mechanics
                .take_due_shelter(event.instance_id, now)
                .is_some()
            {
                self.run_shelter_event(event);
            }
        }
        let seeks = self.dungeon_rt.scripted_mechanics.due_seeks(now);
        for instance_id in seeks {
            let Some(generation) = self.instance_scripts.get(&instance_id).and_then(|script| {
                let step = script.scene.steps.get(script.step)?;
                let runtime = self.dungeon_rt.scripted_mechanics.seeks.get(&instance_id)?;
                (step.mechanics.seek.is_some()
                    && script.hold_until.is_none()
                    && script.step < script.scene.steps.len()
                    && self.instance_deadlines.contains_key(&instance_id)
                    && !self.completed_instances.contains(&instance_id)
                    && runtime.generation == script.step_generation)
                    .then_some(runtime.generation)
            }) else {
                // Closed/advanced/settled instances must not retain stale work.
                self.dungeon_rt
                    .scripted_mechanics
                    .seeks
                    .remove(&instance_id);
                continue;
            };
            let actor_uid = self
                .instance_scripts
                .get(&instance_id)
                .map(|script| script.actors.active().first().map_or(0, |actor| actor.uid))
                .unwrap_or(0);
            let scene = self.instance_scripts[&instance_id].scene.id;
            let members = self
                .sessions
                .values()
                .filter_map(|session| {
                    let role = session.role.as_ref()?;
                    (role.scene == scene && role.instance_id == instance_id && !role.scene_loading)
                        .then_some(scripted::SeekParticipant {
                            role: role.row.id,
                            pos: role.pos,
                        })
                })
                .collect::<Vec<_>>();
            let world_data = self.world_data.clone();
            let resolver = scripted::LoopActorResolver {
                world_data: world_data.as_ref(),
                scene,
            };
            let mut mechanics = std::mem::take(&mut self.dungeon_rt.scripted_mechanics);
            let mut actors = self
                .instance_scripts
                .get_mut(&instance_id)
                .map(|script| std::mem::take(&mut script.actors))
                .unwrap_or_default();
            let mut won = false;
            let mut completion_index = None;
            let mut invalid = false;
            if let Some(events) = mechanics.take_due_seek(
                instance_id,
                generation,
                now,
                actor_uid,
                &members,
                &resolver,
            ) {
                let effects = events
                    .iter()
                    .filter_map(|event| match event {
                        scripted::SeekEvent::Say(notify) => Some(MechanicsEffect::SeekSay {
                            instance_id,
                            notify: notify.clone(),
                        }),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                let dispatched = dispatch_atomic(self, scene, &mut actors, &effects).is_some();
                won = dispatched
                    && events.iter().any(|event| {
                        matches!(
                            event,
                            scripted::SeekEvent::Look(scripted::SeekLook::Won { .. })
                        )
                    });
                invalid = events
                    .iter()
                    .any(|event| matches!(event, scripted::SeekEvent::InvalidCountdown));
                if won {
                    completion_index = events.iter().find_map(|event| match event {
                        scripted::SeekEvent::Look(scripted::SeekLook::Won {
                            completion_index,
                            ..
                        }) => Some(*completion_index),
                        _ => None,
                    });
                }
            }
            // Restore the post-event snapshots before advancement. A terminal win
            // destroys these live actors, and a multi-step win installs the next
            // step's actors/mechanics; restoring stale pre-advance state would
            // undo both operations.
            if let Some(script) = self.instance_scripts.get_mut(&instance_id) {
                script.actors = actors;
            }
            self.dungeon_rt.scripted_mechanics = mechanics;
            if won {
                if let Some(completion_index) = completion_index {
                    if let Some(script) = self.instance_scripts.get_mut(&instance_id) {
                        script.seen.insert(completion_index);
                    }
                }
                self.advance_script_instance(instance_id);
            }
            if invalid {
                tracing::error!(
                    scene,
                    instance_id,
                    "scripted seek countdown row is malformed"
                );
            }
        }
        let due = self
            .instance_scripts
            .iter()
            .filter_map(|(instance_id, script)| {
                script
                    .hold_until
                    .filter(|hold_until| now >= *hold_until)
                    .map(|_| *instance_id)
            })
            .collect::<Vec<_>>();
        for instance_id in due {
            self.advance_script_instance(instance_id);
        }
        let shuffles = self
            .dungeon_rt
            .scripted_mechanics
            .shuffles
            .keys()
            .copied()
            .collect::<Vec<_>>();
        for instance_id in shuffles {
            let mut mechanics = std::mem::take(&mut self.dungeon_rt.scripted_mechanics);
            let mut actors = self
                .instance_scripts
                .get_mut(&instance_id)
                .map(|script| std::mem::take(&mut script.actors))
                .unwrap_or_default();
            let _ = mechanics.advance_shuffle(instance_id, now, &mut actors, self);
            if let Some(script) = self.instance_scripts.get_mut(&instance_id) {
                script.actors = actors;
            }
            self.dungeon_rt.scripted_mechanics = mechanics;
        }
    }

    pub(crate) fn run_shelter_event(&mut self, event: scripted::ShelterEvent) {
        let boss = self
            .monsters
            .values()
            .find(|unit| {
                unit.life == MonsterLife::Alive
                    && unit.scene == event.scene
                    && unit.instance_id == event.instance_id
                    && unit.template.npc_id == event.shelter.boss
            })
            .map(|unit| (unit.uid, unit.pos, unit.template.clone()));
        let Some((boss_uid, boss_pos, boss_template)) = boss else {
            // Upstream stops the recursive schedule when the authored boss is absent.
            self.dungeon_rt
                .scripted_mechanics
                .shelters
                .remove(&event.instance_id);
            return;
        };
        match event.phase {
            scripted::ShelterPhase::Warn => {
                let notify = ro3_proto::romsg::SystemBoardCastMsgNtf {
                    source: ro3_proto::romsg::MsgSource::System as i32,
                    chat_id: event.shelter.tip,
                    ..Default::default()
                };
                self.broadcast_entity_at_instance(
                    event.scene,
                    event.instance_id,
                    aoi::Entity::Monster(boss_uid),
                    boss_pos,
                    0,
                    scripted::SYSTEM_BOARD_CAST_MSG,
                    &notify,
                );
                if let Some(unit) = self.monsters.get_mut(&boss_uid) {
                    unit.busy_until_ms = unit
                        .busy_until_ms
                        .max(self.clock.now_ms().saturating_add(event.shelter.warn_ms));
                }
            }
            scripted::ShelterPhase::Strike => {
                let Ok(skill_id) = i32::try_from(event.shelter.skill) else {
                    return;
                };
                if self
                    .world_data
                    .data()
                    .row("SkillConfig", i64::from(skill_id))
                    .is_none()
                {
                    return;
                }
                let cover_pos = self
                    .instance_scripts
                    .get(&event.instance_id)
                    .and_then(|script| {
                        let actor = script
                            .actors
                            .active()
                            .iter()
                            .find(|actor| actor.npc() == event.shelter.cover)?;
                        script
                            .actors
                            .placement(actor.uid)
                            .map(|placement| placement.pos)
                    });
                let exposed = self
                    .sessions
                    .values()
                    .filter_map(|session| {
                        let role = session.role.as_ref()?;
                        if role.dead
                            || role.scene_loading
                            || role.scene != event.scene
                            || role.instance_id != event.instance_id
                        {
                            return None;
                        }
                        let sheltered = cover_pos.is_some_and(|cover| {
                            event.shelter.sheltered(
                                boss_pos[0],
                                boss_pos[2],
                                cover[0],
                                cover[2],
                                role.pos[0],
                                role.pos[2],
                            )
                        });
                        (!sheltered).then_some(role.row.id)
                    })
                    .collect::<Vec<_>>();
                self.cast_serial = self.cast_serial.saturating_add(1);
                let session_id = self.cast_serial;
                for role_id in exposed {
                    self.apply_monster_skill_hit(
                        boss_uid,
                        &boss_template,
                        skill_id,
                        role_id,
                        session_id,
                        1000002,
                        true,
                        MonsterDebuffMode::None,
                    );
                }
            }
        }
    }

    pub(crate) fn tick_parties(&mut self) {
        self.parties.expire_invites(self.clock.now_ms());
        if self.lifecycle.last_party_refresh.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.lifecycle.last_party_refresh = self.clock.now_instant();
        let parties: Vec<PartyRow> = self.parties.rows.values().cloned().collect();
        for party in parties {
            for member in &party.members {
                let Some(source) = self.role_owner.get(&member.guid).copied() else {
                    continue;
                };
                if self
                    .sessions
                    .get(&source)
                    .and_then(|session| session.role.as_ref())
                    .is_none_or(|role| role.scene_loading)
                {
                    continue;
                }
                let detail = self.party_detail(&party, member);
                let Some(battle) = detail.battle_info else {
                    continue;
                };
                let update = TeamMemberBattleInfoChangeRes {
                    guid: member.guid,
                    battle_info: Some(battle),
                };
                for other in &party.members {
                    if other.guid == member.guid {
                        continue;
                    }
                    if let Some(target) = self.role_owner.get(&other.guid) {
                        self.send_game(*target, msg_id::TEAM_MEMBER_BATTLE_UPDATE, &update);
                    }
                }
            }
        }
    }

    /// Monster AI (`MonsterService.Tick`): walks in progress, the fight (engage, chase with
    /// nav detours, leash and return), swings whose hits are due, player hits whose time has
    /// come, then roam. Corpses leave after `_iBodyRemainTime`; a spawn group refills the
    /// point after its respawn time.
    pub(crate) async fn tick_monsters(&mut self) {
        let now = self.clock.now_ms();
        let mut melody_bullet_casts = Vec::new();
        let mut role_of: HashMap<u64, i64> = HashMap::new();
        let mut players: HashMap<i64, PlayerView> = HashMap::new();
        for (session_id, session) in &self.sessions {
            if let Some(role) = &session.role {
                role_of.insert(*session_id, role.row.id);
                players.insert(
                    role.row.id,
                    PlayerView {
                        scene: role.scene,
                        instance_id: role.instance_id,
                        pos: role.pos,
                        loading: role.scene_loading,
                        dead: role.dead,
                    },
                );
            }
        }
        // Viewer candidates per scene; each monster narrows them by the spatial view radius.
        let viewers: HashMap<i64, Vec<i64>> = self
            .scenes
            .iter()
            .map(|(scene, members)| {
                (
                    *scene,
                    members
                        .iter()
                        .filter_map(|session| role_of.get(session).copied())
                        .collect(),
                )
            })
            .collect();
        // One nav lookup per scene per tick, shared by its monsters.
        let navs: HashMap<i64, Option<Arc<NavGrid>>> = self
            .monsters
            .values()
            .map(|unit| unit.scene)
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .map(|scene| (scene, self.world_data.map(scene).nav.clone()))
            .collect();
        // Boss opener state belongs to the live MonsterUnit: a spawn/respawn gets a fresh
        // runtime, while reconnect and scene resync only read the current HP snapshot.
        let mut next_cast_serial = self.cast_serial;
        let mut opener_messages: Vec<(i64, i64, i64, [f32; 3], u32, UseInSkillInfo)> = Vec::new();
        let mut boss_move_messages: Vec<(i64, i64, i64, boss_skills::BossMovePackets)> = Vec::new();
        let mut resetting_bosses = Vec::new();
        let mut due_boss_summons = Vec::new();
        let mut due_boss_warnings = Vec::new();
        let due_boss_grounds = self
            .boss_grounds
            .values()
            .filter(|ground| ground.expires_ms <= now)
            .copied()
            .collect::<Vec<_>>();
        for unit in self.monsters.values_mut() {
            due_boss_warnings.extend(
                unit.pending_boss_warnings
                    .iter()
                    .filter(|warning| warning.at_ms <= now)
                    .map(|warning| (unit.uid, *warning)),
            );
            if let Some(rotation) = unit.boss_rotation.as_ref() {
                due_boss_summons.extend(
                    rotation
                        .summons
                        .iter()
                        .filter(|summon| summon.expires_ms <= now)
                        .map(|summon| (unit.uid, *summon)),
                );
            }
            if unit.life != MonsterLife::Alive {
                continue;
            }
            let Some(target_id) = unit.target else {
                if let Some(rotation) = unit.boss_rotation.as_mut() {
                    resetting_bosses.push(unit.uid);
                    rotation.reset();
                }
                continue;
            };
            let Some(target) = players.get(&target_id).copied() else {
                if let Some(rotation) = unit.boss_rotation.as_mut() {
                    resetting_bosses.push(unit.uid);
                    rotation.reset();
                }
                continue;
            };
            if target.instance_id != unit.instance_id
                || !boss_skills::target_is_valid(
                    Some(boss_skills::OpenerTarget {
                        scene: target.scene,
                        pos: target.pos,
                        loading: target.loading,
                        dead: target.dead,
                    }),
                    unit.scene,
                )
            {
                if let Some(rotation) = unit.boss_rotation.as_mut() {
                    resetting_bosses.push(unit.uid);
                    rotation.reset();
                }
                continue;
            }
            // Target loss disengages immediately, even while a cast is still busy.
            if now < unit.busy_until_ms {
                continue;
            }
            // Upstream refuses Boss skill selection while CastSkill is forbidden;
            // pending events still age out through their own cast-serial checks.
            if unit.control.forbidden & forbidden_mask(4) != 0 {
                continue;
            }
            let dx = unit.pos[0] - target.pos[0];
            let dz = unit.pos[2] - target.pos[2];
            let distance_m = (dx * dx + dz * dz).sqrt();
            let opener_skill = unit.boss_skills.as_mut().and_then(|opener| {
                opener.poll(now as i64, unit.hp, unit.template.max_hp, distance_m)
            });
            if let Some(skill) = opener_skill {
                if skill
                    .logic
                    .to_ascii_lowercase()
                    .starts_with("s01_gve01_skill02_")
                {
                    melody_bullet_casts.push((unit.uid, skill.id));
                    continue;
                }
                let effect_level = self
                    .world_data
                    .data()
                    .row("SkillConfig", skill.id)
                    .map_or(0, |row| ro3_data::int(row, "_iSkillEffectLevel") as i32);
                let effective_chant =
                    boss_skills::effective_chant_ms(self.world_data.data(), unit, &skill, now);
                if let Some(moved) = boss_skills::charge_boss(
                    unit,
                    &skill,
                    target.pos,
                    navs.get(&unit.scene).and_then(|nav| nav.as_deref()),
                    now,
                ) {
                    boss_move_messages.push((unit.scene, unit.instance_id, unit.uid, moved));
                }
                let cast_face = boss_skills::cast_face(unit.pos, target.pos);
                let chant_shift = effective_chant - skill.chant_ms.max(0);
                unit.face = cast_face;
                next_cast_serial = next_cast_serial.saturating_add(1);
                let (message_id, info) = boss_skills::build_use_in_skill(
                    boss_skills::OpenerWireInput {
                        src_id: unit.uid,
                        skill: &skill,
                        target_id: if matches!(
                            skill.area,
                            ro3_data::boss_skills::BossSkillArea::Target
                                | ro3_data::boss_skills::BossSkillArea::AroundTarget
                        ) {
                            target_id
                        } else {
                            0
                        },
                        target_pos: target.pos,
                        face: cast_face,
                        session_id: next_cast_serial,
                        now_ms: now as i64,
                        chant_ms: effective_chant,
                    },
                    effect_level,
                );
                let busy_ms = skill.busy_ms().saturating_add(chant_shift).max(0) as u64;
                unit.busy_until_ms = unit.busy_until_ms.max(now.saturating_add(busy_ms));
                unit.next_swing_ms = unit.next_swing_ms.max(unit.busy_until_ms);
                let opener_hits = unit.boss_rotation.as_mut().and_then(|rotation| {
                    if !rotation
                        .runtime
                        .book
                        .skills
                        .iter()
                        .any(|candidate| candidate.id == skill.id)
                    {
                        return None;
                    }
                    rotation.note_opener(now as i64, unit.hp, unit.template.max_hp, skill.id);
                    rotation.block_until(now as i64, busy_ms as i64, skill.public_cd_ms);
                    Some((
                        rotation.runtime.cast_serial,
                        rotation.runtime.options.max_hits_per_cast,
                    ))
                });
                if let Some((cast_serial, max_hits)) = opener_hits {
                    Self::queue_boss_ground_warnings(
                        unit,
                        &skill,
                        cast_serial,
                        target_id,
                        target.pos,
                        cast_face,
                        now,
                        effective_chant,
                    );
                    let center = if skill.area == ro3_data::boss_skills::BossSkillArea::AroundTarget
                    {
                        target.pos
                    } else {
                        unit.pos
                    };
                    for (index, delay) in
                        boss_skills::attack_points_ms(self.world_data.data(), &skill, max_hits)
                            .into_iter()
                            .enumerate()
                    {
                        unit.pending_boss_hits.push(pending_boss_hit_at(
                            self.world_data.data(),
                            &skill,
                            next_cast_serial,
                            cast_serial,
                            now.saturating_add(delay).saturating_add_signed(chant_shift),
                            index,
                            index == 0,
                            target_id,
                            center,
                            cast_face,
                        ));
                    }
                }
                opener_messages.push((
                    unit.scene,
                    unit.instance_id,
                    unit.uid,
                    unit.pos,
                    message_id,
                    info,
                ));
                continue;
            }
            let Some(max_hits) = unit
                .boss_rotation
                .as_ref()
                .map(|rotation| rotation.runtime.options.max_hits_per_cast)
            else {
                continue;
            };
            let Some((cast, skill)) = unit.boss_rotation.as_mut().and_then(|rotation| {
                let cast = rotation.poll(now as i64, unit.hp, unit.template.max_hp, distance_m)?;
                let skill = rotation
                    .runtime
                    .book
                    .skills
                    .iter()
                    .find(|skill| skill.id == cast.skill_id)?
                    .clone();
                Some((cast, skill))
            }) else {
                continue;
            };
            if skill
                .logic
                .to_ascii_lowercase()
                .starts_with("s01_gve01_skill02_")
            {
                melody_bullet_casts.push((unit.uid, skill.id));
                continue;
            }
            let effective_chant =
                boss_skills::effective_chant_ms(self.world_data.data(), unit, &skill, now);
            if let Some(moved) = boss_skills::charge_boss(
                unit,
                &skill,
                target.pos,
                navs.get(&unit.scene).and_then(|nav| nav.as_deref()),
                now,
            ) {
                boss_move_messages.push((unit.scene, unit.instance_id, unit.uid, moved));
            }
            let chant_shift = effective_chant - skill.chant_ms.max(0);
            let busy_ms = cast.busy_ms.saturating_add(chant_shift).max(0);
            // `poll` recorded base-chant timing. Replace only the timing fields
            // affected by the effective chant; readiness/cast identity stay intact.
            if let Some(rotation) = unit.boss_rotation.as_mut() {
                rotation.runtime.busy_until_ms = (now as i64).saturating_add(busy_ms);
                rotation.runtime.next_special_ms = (now as i64).saturating_add(
                    busy_ms
                        .saturating_add(rotation.runtime.options.global_cooldown_ms)
                        .max(skill.public_cd_ms),
                );
            }
            let effect_level = self
                .world_data
                .data()
                .row("SkillConfig", skill.id)
                .map_or(0, |row| ro3_data::int(row, "_iSkillEffectLevel") as i32);
            let cast_face = boss_skills::cast_face(unit.pos, target.pos);
            unit.face = cast_face;
            next_cast_serial = next_cast_serial.saturating_add(1);
            Self::queue_boss_ground_warnings(
                unit,
                &skill,
                cast.cast_serial,
                target_id,
                target.pos,
                cast_face,
                now,
                effective_chant,
            );
            let (message_id, info) = boss_skills::build_use_in_skill(
                boss_skills::OpenerWireInput {
                    src_id: unit.uid,
                    skill: &skill,
                    target_id: if matches!(
                        skill.area,
                        ro3_data::boss_skills::BossSkillArea::Target
                            | ro3_data::boss_skills::BossSkillArea::AroundTarget
                    ) {
                        target_id
                    } else {
                        0
                    },
                    target_pos: target.pos,
                    face: cast_face,
                    session_id: next_cast_serial,
                    now_ms: now as i64,
                    chant_ms: effective_chant,
                },
                effect_level,
            );
            unit.busy_until_ms = unit.busy_until_ms.max(now.saturating_add(busy_ms as u64));
            unit.next_swing_ms = unit.next_swing_ms.max(unit.busy_until_ms);
            let center = if skill.area == ro3_data::boss_skills::BossSkillArea::AroundTarget {
                target.pos
            } else {
                unit.pos
            };
            for (index, delay) in
                boss_skills::attack_points_ms(self.world_data.data(), &skill, max_hits)
                    .into_iter()
                    .enumerate()
            {
                unit.pending_boss_hits.push(pending_boss_hit_at(
                    self.world_data.data(),
                    &skill,
                    next_cast_serial,
                    cast.cast_serial,
                    now.saturating_add(delay).saturating_add_signed(chant_shift),
                    index,
                    index == 0,
                    target_id,
                    center,
                    cast_face,
                ));
            }
            opener_messages.push((
                unit.scene,
                unit.instance_id,
                unit.uid,
                unit.pos,
                message_id,
                info,
            ));
        }
        self.cast_serial = next_cast_serial;
        for (scene, instance_id, uid, moved) in boss_move_messages {
            if let Some(stop) = moved.stop {
                self.broadcast_entity_at_instance(
                    scene,
                    instance_id,
                    aoi::Entity::Monster(uid),
                    moved.start,
                    0,
                    msg_id::MOVEMENT_CHANGE,
                    &stop,
                );
            }
            if let Some(skill_move) = moved.skill_move {
                self.broadcast_entity_at_instance(
                    scene,
                    instance_id,
                    aoi::Entity::Monster(uid),
                    moved.pos,
                    0,
                    msg_id::SKILL_START_MOVE,
                    &skill_move,
                );
            }
            if let Some(movement) = moved.movement {
                self.broadcast_entity_at_instance(
                    scene,
                    instance_id,
                    aoi::Entity::Monster(uid),
                    moved.pos,
                    0,
                    msg_id::MOVEMENT_CHANGE,
                    &movement,
                );
            }
        }
        for (scene, instance_id, uid, pos, message_id, info) in opener_messages {
            self.broadcast_entity_at_instance(
                scene,
                instance_id,
                aoi::Entity::Monster(uid),
                pos,
                0,
                message_id,
                &info,
            );
        }
        for (uid, skill_id) in melody_bullet_casts {
            self.play_melody_boss_skill(uid, skill_id, now);
        }
        for boss_uid in resetting_bosses {
            self.cleanup_boss_summons(boss_uid);
            self.cleanup_boss_grounds(boss_uid);
            if let Some(unit) = self.monsters.get_mut(&boss_uid) {
                unit.pending_boss_warnings.clear();
            }
        }

        let mut movements: Vec<(i64, i64, i64, [f32; 3], MovementChangeNtf)> = Vec::new();
        let mut swings: Vec<(i64, SwingAction)> = Vec::new();
        let mut due_hits: Vec<(i64, MonsterTemplate, PendingHit)> = Vec::new();
        let mut due_boss_hits: Vec<(i64, MonsterTemplate, PendingBossHit)> = Vec::new();
        let mut due_swings: Vec<PendingSwing> = Vec::new();
        self.pending_swings.retain(|swing| {
            if swing.at_ms <= now {
                due_swings.push(*swing);
                false
            } else {
                true
            }
        });
        for unit in self.monsters.values_mut() {
            let scene = unit.scene;
            let scene_viewers = viewers.get(&scene).map(Vec::as_slice).unwrap_or_default();
            let unit_viewers: Vec<i64> = scene_viewers
                .iter()
                .copied()
                .filter(|role_id| {
                    players.get(role_id).is_some_and(|player| {
                        player.instance_id == unit.instance_id
                            && aoi::within_view(unit.pos, player.pos)
                    })
                })
                .collect();
            let nav = navs.get(&scene).and_then(|nav| nav.as_deref());
            if !unit.scripted_idle {
                let companion_target = unit
                    .companion_target
                    .and_then(|uid| {
                        self.scripted_companions.get(uid).and_then(|companion| {
                            (companion.alive()
                                && companion.scene == unit.scene
                                && companion.instance_id == unit.instance_id)
                                .then_some(companion.pos)
                        })
                    })
                    .or_else(|| {
                        self.tower_pets
                            .values()
                            .find(|pet| {
                                pet.uid == unit.uid
                                    && !pet.dead
                                    && !pet.removed
                                    && pet.scene == scene
                                    && pet.instance_id == unit.instance_id
                            })
                            .map(|pet| pet.pos)
                    });
                for action in tick_monster_with_companion(
                    unit,
                    &unit_viewers,
                    &players,
                    nav,
                    now,
                    companion_target,
                ) {
                    match action {
                        MonsterAction::Movement(message) => {
                            movements.push((scene, unit.instance_id, unit.uid, unit.pos, *message))
                        }
                        MonsterAction::Swing(swing) => swings.push((unit.uid, swing)),
                    }
                }
            }
            // Boss area origin/center and face are captured when the cast starts,
            // matching upstream BossSkillHit; later movement does not move the area.
            if !unit.pending_hits.is_empty() {
                let template = unit.template.clone();
                unit.pending_hits.retain(|hit| {
                    if hit.at_ms <= now {
                        due_hits.push((unit.uid, template.clone(), *hit));
                        false
                    } else {
                        true
                    }
                });
            }
            if !unit.pending_boss_hits.is_empty() {
                let template = unit.template.clone();
                unit.pending_boss_hits.retain(|hit| {
                    if hit.at_ms <= now {
                        due_boss_hits.push((unit.uid, template.clone(), *hit));
                        false
                    } else {
                        true
                    }
                });
            }
        }
        for (scene, instance_id, uid, pos, message) in movements {
            self.broadcast_entity_at_instance(
                scene,
                instance_id,
                aoi::Entity::Monster(uid),
                pos,
                0,
                msg_id::MOVEMENT_CHANGE,
                &message,
            );
        }
        for (uid, swing) in swings {
            self.start_monster_swing(uid, swing, now);
        }
        // All scheduled combat work shares one chronological queue. A player kill due
        // before a ground/summon expiry therefore removes that object before its blast.
        enum DueEvent {
            Warning(i64, PendingBossWarning),
            PlayerSwing(PendingSwing),
            MonsterHit(i64, MonsterTemplate, PendingHit),
            BossHit(i64, MonsterTemplate, PendingBossHit),
            Summon(i64, boss_skills::BossSummon),
            Ground(boss_skills::BossGround),
        }
        let mut due_events = Vec::new();
        due_events.extend(
            due_boss_warnings
                .into_iter()
                .map(|(uid, warning)| (warning.at_ms, 0_u8, DueEvent::Warning(uid, warning))),
        );
        due_events.extend(
            due_swings
                .into_iter()
                .map(|swing| (swing.at_ms, 1_u8, DueEvent::PlayerSwing(swing))),
        );
        due_events.extend(due_hits.into_iter().map(|(uid, template, hit)| {
            (hit.at_ms, 2_u8, DueEvent::MonsterHit(uid, template, hit))
        }));
        due_events.extend(
            due_boss_hits.into_iter().map(|(uid, template, hit)| {
                (hit.at_ms, 3_u8, DueEvent::BossHit(uid, template, hit))
            }),
        );
        due_events.extend(
            due_boss_summons
                .into_iter()
                .map(|(uid, summon)| (summon.expires_ms, 4_u8, DueEvent::Summon(uid, summon))),
        );
        due_events.extend(
            due_boss_grounds
                .into_iter()
                .map(|ground| (ground.expires_ms, 5_u8, DueEvent::Ground(ground))),
        );
        due_events.sort_by_key(|(at_ms, priority, _)| (*at_ms, *priority));
        for (_, _, event) in due_events {
            match event {
                DueEvent::Warning(uid, warning) => self.send_boss_ground_warning(uid, warning),
                DueEvent::PlayerSwing(swing) => self.resolve_player_swing(swing, now).await,
                DueEvent::MonsterHit(uid, template, hit) => {
                    self.resolve_monster_hit(uid, &template, hit)
                }
                DueEvent::BossHit(uid, template, hit) => {
                    self.resolve_boss_area_hit(uid, &template, hit)
                }
                DueEvent::Summon(uid, summon) => self.expire_boss_summon(uid, summon, now),
                DueEvent::Ground(ground) => self.expire_boss_ground(ground),
            }
        }
        // Corpses leave and group spawn points refill (`MonsterService.KillAsync`'s
        // scheduled work).
        let mut leave = Vec::new();
        let mut respawn = Vec::new();
        for unit in self.monsters.values() {
            match unit.life {
                MonsterLife::Dead { remove_at_ms } if now >= remove_at_ms => leave.push(unit.uid),
                MonsterLife::Gone { respawn_at_ms } if now >= respawn_at_ms => {
                    respawn.push(unit.uid)
                }
                _ => {}
            }
        }
        for uid in leave {
            self.remove_corpse(uid, now);
        }
        for uid in respawn {
            self.respawn_monster(uid, now);
        }
    }

    /// Sends the swing's timeline (`MonsterAttackAsync`'s 31100/31106, only for a skill row
    /// the client knows) and schedules the hit at the template's hit point.
    pub(crate) fn start_monster_swing(&mut self, uid: i64, swing: SwingAction, now: u64) {
        let Some((scene, instance_id, pos)) = self
            .monsters
            .get(&uid)
            .map(|unit| (unit.scene, unit.instance_id, unit.pos))
        else {
            return;
        };
        self.cast_serial += 1;
        let session_id = self.cast_serial;
        if let Some(row) = self
            .world_data
            .data()
            .row("SkillConfig", i64::from(swing.skill))
        {
            // A row with a skill effect level takes the HIGH_LEVEL route (`SendMonsterTimelineAsync`).
            let high = ro3_data::int(row, "_iSkillEffectLevel") > 0;
            let info = UseInSkillInfo {
                src_id: uid,
                skill_id: swing.skill,
                target_id: swing.target,
                target_pos: Some(Vec3 {
                    x: swing.target_pos[0],
                    y: swing.target_pos[1],
                    z: swing.target_pos[2],
                }),
                face: swing.face,
                session_id,
                chant_ms: 0,
                skill_ms: swing.skill_ms as i32,
                start_time: now as i64,
                ..Default::default()
            };
            let message_id = if high {
                msg_id::USE_IN_SKILL_HIGH
            } else {
                msg_id::USE_IN_SKILL
            };
            self.broadcast_entity_at_instance(
                scene,
                instance_id,
                aoi::Entity::Monster(uid),
                pos,
                0,
                message_id,
                &info,
            );
        }
        if let Some(unit) = self.monsters.get_mut(&uid) {
            unit.pending_hits.push(PendingHit {
                target: swing.target,
                skill: swing.skill,
                session_id,
                at_ms: now + u64::from(swing.hit_point_ms),
            });
        }
    }

    /// Lands a swing's hit: skipped when the monster died first, the target went down, left
    /// the scene, lost its session or stepped out of reach (`MonsterAttackAsync`'s checks).
    /// Damage, HP publication and death follow.
    pub(crate) fn resolve_monster_hit(
        &mut self,
        uid: i64,
        template: &MonsterTemplate,
        hit: PendingHit,
    ) {
        let Some(scene) = self
            .monsters
            .get(&uid)
            .filter(|unit| unit.life == MonsterLife::Alive)
            .map(|unit| unit.scene)
        else {
            return;
        };
        if !self.role_owner.contains_key(&hit.target) {
            if let Some(pet) = self.tower_pets.get(&hit.target).cloned() {
                let instance_id = self
                    .monsters
                    .get(&uid)
                    .map(|unit| unit.instance_id)
                    .unwrap_or(0);
                if !pet.dead
                    && !pet.removed
                    && pet.scene == scene
                    && pet.instance_id == instance_id
                    && distance_xz(
                        pet.pos,
                        self.monsters.get(&uid).map_or(pet.pos, |unit| unit.pos),
                    ) <= template.attack_range + 2.0
                {
                    let outgoing = self
                        .monsters
                        .get(&uid)
                        .map_or(0, |unit| unit.tower_damage_ratio);
                    let skill_id = hit.skill;
                    let session_id = hit.session_id;
                    let row = self
                        .world_data
                        .data()
                        .row("SkillConfig", i64::from(skill_id))
                        .cloned();
                    let defender = DefenderStats {
                        def: pet.attribute(attr::DEF),
                        mdef: pet.attribute(attr::MDEF),
                        flee: pet.attribute(attr::FLEE),
                        res_cri: pet.attribute(attr::RES_CRI),
                        attributes: Default::default(),
                        race: ro3_data::MonsterTemplate::resolve(
                            self.world_data.data(),
                            pet.npc_id,
                        )
                        .map_or(0, |template| template.race),
                        element: ro3_data::MonsterTemplate::resolve(
                            self.world_data.data(),
                            pet.npc_id,
                        )
                        .map_or(1, |template| template.element),
                        size: ro3_data::MonsterTemplate::resolve(
                            self.world_data.data(),
                            pet.npc_id,
                        )
                        .map_or(1, |template| template.size),
                        kind: UnitKind::Normal,
                    };
                    let damage = row.as_ref().map_or_else(
                        || template.atk.max(1),
                        |row| {
                            let skill =
                                HitSkill::from_row(row, template.element, 0, &HashMap::new());
                            monster_combat_hit_damage(
                                &self.monsters[&uid].combat,
                                template,
                                Some(skill),
                                &defender,
                                HitRolls::roll(),
                                element_factor(
                                    self.world_data.data(),
                                    skill.element,
                                    defender.element,
                                ),
                            )
                            .0
                        },
                    );
                    let damage = if outgoing != 0 {
                        (damage * (10_000 + outgoing) / 10_000).max(0)
                    } else {
                        damage
                    };
                    let damage = self.apply_tower_pet_support_resistance_to_pet(
                        pet.uid,
                        damage,
                        row.as_ref(),
                        template.element,
                    );
                    let before_shield = damage;
                    let damage = self.absorb_tower_pet_shield(
                        pet.uid,
                        damage,
                        row.as_ref()
                            .is_some_and(|row| ro3_data::int(row, "_iDmgType") == 2),
                    );
                    let hp = pet.hp.saturating_sub(damage).max(0);
                    if let Some(pet) = self.tower_pets.get_mut(&pet.uid) {
                        pet.hp = hp;
                        pet.dead = hp == 0;
                        pet.target = None;
                    }
                    self.broadcast_entity_at_instance(
                        pet.scene,
                        pet.instance_id,
                        aoi::Entity::Monster(uid),
                        self.monsters.get(&uid).map_or(pet.pos, |unit| unit.pos),
                        0,
                        msg_id::SKILL_HIT,
                        &SkillHitInfo {
                            src_id: uid,
                            skill_id,
                            session_id,
                            src_element: template.element,
                            dsts: vec![DamageInfo {
                                dst_id: pet.uid,
                                damage,
                                sheild_damage: before_shield - damage,
                                hit_result: crate::DamageHitResult::Normal as i32,
                                is_dead: hp == 0,
                                ..Default::default()
                            }],
                            ..Default::default()
                        },
                    );
                    self.broadcast_entity_at_instance(
                        pet.scene,
                        pet.instance_id,
                        aoi::Entity::Npc(pet.uid),
                        pet.pos,
                        0,
                        msg_id::AOI_ATTR_CHANGE,
                        &AoiAttrChange {
                            entity_uuid: pet.uid as u64,
                            property: vec![AoIProperty {
                                idx: i64::from(attr::HP),
                                data: hp,
                                base_data: hp,
                            }],
                            ..Default::default()
                        },
                    );
                    if hp == 0 {
                        self.send_game(
                            pet.owner_session,
                            dungeon_specials::TOWER_PET_DEAD,
                            &ro3_proto::romsg::ClimbTowerSyncPetDeadStateRes {
                                pet_dead_state: std::collections::HashMap::from([(
                                    i64::from(pet.pet_id),
                                    1,
                                )]),
                                ..Default::default()
                            },
                        );
                    }
                    self.tower_replace_dead_pet(pet.instance_id, pet.uid);
                    return;
                }
            }
            let Some(companion) = self.scripted_companions.get(hit.target as u64) else {
                return;
            };
            let instance_id = self
                .monsters
                .get(&uid)
                .map(|unit| unit.instance_id)
                .unwrap_or(0);
            if companion.alive()
                && companion.scene == scene
                && companion.instance_id == instance_id
                && distance_xz(
                    companion.pos,
                    self.monsters
                        .get(&uid)
                        .map_or(companion.pos, |unit| unit.pos),
                ) <= template.attack_range + 2.0
            {
                self.damage_companion(
                    uid,
                    companion.uid,
                    hit.skill,
                    hit.session_id,
                    1000002,
                    true,
                    self.clock.now_ms(),
                );
            }
            return;
        }
        let Some(session_id) = self.role_owner.get(&hit.target).copied() else {
            return;
        };
        let Some(session) = self.sessions.get(&session_id) else {
            return;
        };
        let Some(role) = session.role.as_ref() else {
            return;
        };
        let instance_id = self
            .monsters
            .get(&uid)
            .map(|unit| unit.instance_id)
            .unwrap_or(0);
        if role.dead || role.scene_loading || role.scene != scene || role.instance_id != instance_id
        {
            return;
        }
        if distance_xz(
            role.pos,
            self.monsters.get(&uid).map_or(role.pos, |unit| unit.pos),
        ) > template.attack_range + 2.0
        {
            return;
        }
        self.apply_monster_skill_hit(
            uid,
            template,
            hit.skill,
            hit.target,
            hit.session_id,
            1000002,
            true,
            MonsterDebuffMode::None,
        );
    }

    /// Spawns one Boss summon wave around the caster and tracks its lifetime.
    pub(crate) fn summon_boss_minions(
        &mut self,
        uid: i64,
        skill: &ro3_data::boss_skills::BossSkill,
        target: i64,
    ) {
        if skill.summon_npc <= 0 || skill.summon_count <= 0 {
            return;
        }
        let Some(boss) = self.monsters.get(&uid).cloned() else {
            return;
        };
        let target_valid = self.role_owner.get(&target).is_some_and(|session_id| {
            self.sessions.get(session_id).is_some_and(|session| {
                session.role.as_ref().is_some_and(|role| {
                    !role.dead
                        && !role.scene_loading
                        && role.scene == boss.scene
                        && role.instance_id == boss.instance_id
                })
            })
        });
        let live = self
            .monsters
            .iter()
            .filter(|(_, unit)| unit.life == MonsterLife::Alive)
            .map(|(uid, _)| *uid)
            .collect::<std::collections::HashSet<_>>();
        let live_summons = self
            .monsters
            .get_mut(&uid)
            .and_then(|unit| unit.boss_rotation.as_mut())
            .map(|rotation| {
                rotation.summons.retain(|summon| live.contains(&summon.uid));
                rotation.summons.len()
            })
            .unwrap_or(0);
        if live_summons >= skill.summon_count.saturating_mul(3) as usize {
            return;
        }
        let world_data = self.world_data.clone();
        let data = world_data.data();
        let Some(mut template) = ro3_data::MonsterTemplate::resolve(data, skill.summon_npc) else {
            return;
        };
        if let (Some(own), Some(summoner)) = (
            data.row("NPCConfig", i64::from(template.npc_id)),
            data.row("NPCConfig", i64::from(boss.template.npc_id)),
        ) {
            let inherit = ro3_data::int(own, "_iAttriInheritID") != 0
                && ro3_data::int(own, "_iAttribute") == 0;
            let same_unvariated = ro3_data::int(summoner, "_iAttribute") == 0
                && template.level == boss.template.level
                && ro3_data::int(own, "_iAttributeVariated")
                    == ro3_data::int(summoner, "_iAttributeVariated");
            if inherit && !same_unvariated {
                template.max_hp = template.max_hp.min(boss.template.max_hp);
                template.atk = template.atk.min(boss.template.atk);
                template.matk = template.matk.min(boss.template.matk);
                template.def = template.def.min(boss.template.def);
                template.mdef = template.mdef.min(boss.template.mdef);
            }
        }
        if skill.summon_blast > 0 {
            template.speed_cm = 0;
            template.attack_range = 0.0;
            template.roam_distance = 0.0;
        }
        let now = self.clock.now_ms();
        let mut rng = rand::thread_rng();
        for _ in 0..skill.summon_count {
            let angle = rng.gen_range(0.0..std::f64::consts::TAU);
            let point = SpawnPoint {
                id: 0,
                x: boss.pos[0] + (angle.cos() * 3.0) as f32,
                y: boss.pos[1],
                z: boss.pos[2] + (angle.sin() * 3.0) as f32,
                face: boss.face,
                config_id: skill.summon_npc,
            };
            let minion =
                self.spawn_monster(boss.scene, boss.instance_id, template.clone(), point, -1, 0);
            let minion_uid = minion.uid;
            if let Some(runtime) = self.whale_back.get_mut(&minion.instance_id) {
                runtime.script_spawned.insert(minion_uid);
            }
            if let Some(unit) = self.monsters.get_mut(&minion_uid) {
                if skill.summon_blast > 0 {
                    unit.scripted_idle = true;
                    unit.target = None;
                } else if target_valid {
                    engage(unit, target, now);
                }
            }
            if skill.summon_blast > 0 {
                self.cast_serial = self.cast_serial.saturating_add(1);
                let row = data.row("SkillConfig", i64::from(skill.summon_blast));
                let action_ms = row.map_or(0, |row| ro3_data::int(row, "_iActionTime")) as i32;
                let high = row.is_some_and(|row| ro3_data::int(row, "_iSkillEffectLevel") > 0);
                let info = UseInSkillInfo {
                    src_id: minion_uid,
                    skill_id: skill.summon_blast,
                    target_pos: Some(Vec3 {
                        x: minion.pos[0],
                        y: minion.pos[1],
                        z: minion.pos[2],
                    }),
                    face: minion.face,
                    session_id: self.cast_serial,
                    skill_ms: action_ms,
                    start_time: now as i64,
                    ..Default::default()
                };
                self.broadcast_monster(
                    minion.scene,
                    minion_uid,
                    0,
                    if high {
                        msg_id::USE_IN_SKILL_HIGH
                    } else {
                        msg_id::USE_IN_SKILL
                    },
                    &info,
                );
            }
            if let Some(unit) = self.monsters.get_mut(&uid) {
                if let Some(rotation) = unit.boss_rotation.as_mut() {
                    rotation.summons.push(boss_skills::BossSummon {
                        uid: minion_uid,
                        expires_ms: now.saturating_add(skill.summon_life_ms.max(1) as u64),
                        blast: skill.summon_blast,
                    });
                }
            }
        }
    }

    /// Removes every tracked summon immediately when its boss resets or leaves.
    pub(crate) fn cleanup_boss_summons(&mut self, uid: i64) {
        let summons = self
            .monsters
            .get_mut(&uid)
            .and_then(|unit| unit.boss_rotation.as_mut())
            .map(|rotation| std::mem::take(&mut rotation.summons))
            .unwrap_or_default();
        if summons.is_empty() {
            return;
        }
        for summon in summons {
            self.remove_boss_summon(summon.uid);
        }
        self.sync_all_aoi();
    }

    pub(crate) fn remove_boss_summon(&mut self, uid: i64) {
        let Some(unit) = self.monsters.remove(&uid) else {
            return;
        };
        if let Some(runtime) = self.whale_back.get_mut(&unit.instance_id) {
            runtime.script_spawned.remove(&uid);
        }
        if unit.instance_id == 0 {
            if let Some(set) = self.scene_monsters.get_mut(&unit.scene) {
                set.remove(&uid);
            }
        } else if let Some(set) = self.instance_monsters.get_mut(&unit.instance_id) {
            set.remove(&uid);
        }
    }

    /// Places one boss-owned NPC type-4 ground object at the first hit's landing point.
    pub(crate) fn place_boss_ground(
        &mut self,
        uid: i64,
        skill: &ro3_data::boss_skills::BossSkill,
        hit: &PendingBossHit,
    ) {
        if skill.ground_npc <= 0 || skill.ground_life_ms <= 0 {
            return;
        }
        let Some(boss) = self
            .monsters
            .get(&uid)
            .filter(|unit| unit.life == MonsterLife::Alive)
            .cloned()
        else {
            return;
        };
        let on_target = matches!(
            hit.area,
            ro3_data::boss_skills::BossSkillArea::Target
                | ro3_data::boss_skills::BossSkillArea::AroundTarget
        ) && self.role_owner.get(&hit.target).is_some_and(|session_id| {
            self.sessions.get(session_id).is_some_and(|session| {
                session.role.as_ref().is_some_and(|role| {
                    !role.dead
                        && !role.scene_loading
                        && role.scene == boss.scene
                        && role.instance_id == boss.instance_id
                })
            })
        });
        let at = if on_target {
            self.role_owner
                .get(&hit.target)
                .and_then(|session_id| self.sessions.get(session_id))
                .and_then(|session| session.role.as_ref())
                .map_or(hit.center, |role| role.pos)
        } else {
            hit.center
        };
        let now = self.clock.now_ms();
        self.scene_rt.boss_ground_serial = self.scene_rt.boss_ground_serial.saturating_add(1);
        let ground_uid =
            ((1_u64 << 52) | (1_u64 << 47)).saturating_add(self.scene_rt.boss_ground_serial);
        self.boss_grounds.insert(
            ground_uid,
            boss_skills::BossGround {
                uid: ground_uid,
                boss: uid,
                scene: boss.scene,
                instance_id: boss.instance_id,
                npc: skill.ground_npc,
                camp: boss.template.camp,
                pos: at,
                face: boss.face,
                born_ms: now,
                expires_ms: now.saturating_add(skill.ground_life_ms as u64),
                blast: skill.ground_blast,
            },
        );
        self.sync_all_aoi();
    }

    /// Removes every ground object immediately when its boss resets or leaves.
    pub(crate) fn cleanup_boss_grounds(&mut self, uid: i64) {
        let grounds = self
            .boss_grounds
            .iter()
            .filter_map(|(ground_uid, ground)| (ground.boss == uid).then_some(*ground_uid))
            .collect::<Vec<_>>();
        if grounds.is_empty() {
            return;
        }
        for ground_uid in grounds {
            self.boss_grounds.remove(&ground_uid);
        }
        self.sync_all_aoi();
    }

    /// Ends one ground object's life, blasting around it first when authored.
    pub(crate) fn expire_boss_ground(&mut self, ground: boss_skills::BossGround) {
        let Some(ground) = self.boss_grounds.remove(&ground.uid) else {
            return;
        };
        let boss_alive = self.monsters.get(&ground.boss).is_some_and(|unit| {
            unit.life == MonsterLife::Alive
                && unit.scene == ground.scene
                && unit.instance_id == ground.instance_id
        });
        if ground.blast > 0 && boss_alive {
            let Some(template) = self
                .monsters
                .get(&ground.boss)
                .map(|unit| unit.template.clone())
            else {
                self.sync_all_aoi();
                return;
            };
            let radius = self
                .world_data
                .data()
                .row("SkillConfig", i64::from(ground.blast))
                .map(|row| ro3_data::numbers(row, "_kRange"))
                .and_then(|range| range.first().copied())
                .filter(|radius| *radius >= 100.0)
                .map_or(5.0, |radius| radius as f32 / 100.0);
            let mut victims = self
                .role_owner
                .iter()
                .filter_map(|(role_id, session_id)| {
                    let role = self.sessions.get(session_id)?.role.as_ref()?;
                    if role.dead
                        || role.scene_loading
                        || role.scene != ground.scene
                        || role.instance_id != ground.instance_id
                    {
                        return None;
                    }
                    let distance = distance_xz(role.pos, ground.pos);
                    (distance <= radius + 0.5).then_some((*role_id, distance))
                })
                .collect::<Vec<_>>();
            victims.sort_by(|left, right| left.1.total_cmp(&right.1));
            self.cast_serial = self.cast_serial.saturating_add(1);
            let session_id = self.cast_serial;
            for (role_id, _) in victims {
                self.apply_monster_skill_hit_routed(
                    ground.boss,
                    &template,
                    ground.blast,
                    role_id,
                    session_id,
                    1000002,
                    true,
                    MonsterDebuffMode::Row,
                    ground.uid as i64,
                    true,
                );
            }
        }
        self.sync_all_aoi();
    }

    pub(crate) fn boss_ground_entity(&self, uid: i64, now: u64) -> Option<EntityBase> {
        let ground = self.boss_grounds.get(&(uid as u64))?;
        Some(EntityBase {
            uuid: ground.uid,
            entity_template_id: ground.npc as u64,
            entity_type: 4,
            entity_camp: i64::from(ground.camp),
            state: EntityState::Alive as i32,
            born_time_ms: ground.born_ms as i64,
            face: ground.face,
            owner: ground.boss,
            ai_master_entity_id: ground.boss as u64,
            notify_type: entity_base::NotifyType::All as i32,
            movement_info: Some(MovementInfo {
                pos: Some(Vec3 {
                    x: ground.pos[0],
                    y: ground.pos[1],
                    z: ground.pos[2],
                }),
                face: ground.face,
                server_time: now as i64,
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    /// Ends one summon's life: its authored blast first, then the normal corpse path.
    pub(crate) fn expire_boss_summon(
        &mut self,
        boss_uid: i64,
        summon: boss_skills::BossSummon,
        now: u64,
    ) {
        if let Some(rotation) = self
            .monsters
            .get_mut(&boss_uid)
            .and_then(|unit| unit.boss_rotation.as_mut())
        {
            rotation.summons.retain(|tracked| tracked.uid != summon.uid);
        }
        let Some(unit) = self.monsters.get(&summon.uid) else {
            return;
        };
        if unit.life != MonsterLife::Alive {
            return;
        };
        let template = unit.template.clone();
        if summon.blast > 0 {
            let data = self.world_data.data();
            let radius = data
                .row("SkillConfig", i64::from(summon.blast))
                .map(|row| ro3_data::numbers(row, "_kRange"))
                .and_then(|range| range.first().copied())
                .filter(|radius| *radius >= 100.0)
                .map_or(5.0, |radius| radius as f32 / 100.0);
            let target_limit = data
                .row("SkillConfig", i64::from(summon.blast))
                .map(|row| ro3_data::int(row, "_iTargetMax").max(1) as usize)
                .unwrap_or(1);
            let mut victims = self
                .role_owner
                .iter()
                .filter_map(|(role_id, session_id)| {
                    let role = self.sessions.get(session_id)?.role.as_ref()?;
                    if role.dead
                        || role.scene_loading
                        || role.scene != unit.scene
                        || role.instance_id != unit.instance_id
                    {
                        return None;
                    }
                    let distance = distance_xz(role.pos, unit.pos);
                    (distance <= radius + 0.5).then_some((*role_id, distance))
                })
                .collect::<Vec<_>>();
            victims.sort_by(|left, right| left.1.total_cmp(&right.1));
            victims.truncate(target_limit);
            self.cast_serial = self.cast_serial.saturating_add(1);
            let session_id = self.cast_serial;
            for (role_id, _) in victims {
                self.apply_monster_skill_hit_routed(
                    summon.uid,
                    &template,
                    summon.blast,
                    role_id,
                    session_id,
                    1000002,
                    true,
                    MonsterDebuffMode::Row,
                    summon.uid,
                    true,
                );
            }
        }
        self.kill_monster(summon.uid, now);
    }

    /// Applies a Boss row's self buffs once, on the first scheduled hit.
    pub(crate) fn apply_boss_self_buffs(
        &mut self,
        uid: i64,
        skill: &ro3_data::boss_skills::BossSkill,
    ) {
        if skill.self_buffs.is_empty() {
            return;
        }
        let Some(unit) = self.monsters.get(&uid) else {
            return;
        };
        let data = self.world_data.data();
        let now = self.clock.now_ms();
        let periodic_source = Some(PeriodicSource {
            uid,
            atk: unit.combat.atk,
            matk: unit.combat.matk,
            level: unit.template.level,
            element: unit.template.element,
        });
        let mut changes = Vec::new();
        let mut rng = rand::thread_rng();
        let Some(unit) = self.monsters.get_mut(&uid) else {
            return;
        };
        for buff in &skill.self_buffs {
            if buff.duration_ms <= 0
                || !(0.0..=10_000.0).contains(&buff.chance)
                || !rng.gen_bool(buff.chance / 10_000.0)
            {
                continue;
            }
            changes.push(add_buff(
                &mut unit.buffs,
                data,
                BuffPlacement {
                    config_id: buff.id,
                    duration_ms: buff.duration_ms,
                    source_id: uid,
                    shield_per_pile: 0,
                    periodic_source,
                },
                &mut self.buff_serial,
                now,
            ));
        }
        let removed = changes
            .iter()
            .flat_map(|change| change.removed.iter().copied())
            .collect::<Vec<_>>();
        self.publish_monster_buff_removed(uid, &removed);
        for change in &changes {
            if let Some(buff) = &change.added {
                self.publish_monster_buff_added(uid, buff);
            }
        }
        if !changes.is_empty() {
            self.refresh_monster_buffs(uid);
        }
    }

    /// Queues the server-started warnings for one Boss cast at their show offsets.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn queue_boss_ground_warnings(
        unit: &mut MonsterUnit,
        skill: &ro3_data::boss_skills::BossSkill,
        cast_serial: i64,
        target_id: i64,
        target_pos: [f32; 3],
        face: f32,
        now: u64,
        effective_chant_ms: i64,
    ) {
        if skill.ground_warnings.is_empty() {
            return;
        }
        let chant_shift = effective_chant_ms - skill.chant_ms.max(0);
        let at = if matches!(
            skill.area,
            ro3_data::boss_skills::BossSkillArea::Target
                | ro3_data::boss_skills::BossSkillArea::AroundTarget
        ) {
            target_pos
        } else {
            unit.pos
        };
        unit.pending_boss_warnings
            .extend(
                skill
                    .ground_warnings
                    .iter()
                    .map(|warning| PendingBossWarning {
                        skill: skill.id as i32,
                        cast_serial,
                        at_ms: now.saturating_add(
                            warning.start_ms.saturating_add(chant_shift).max(0) as u64,
                        ),
                        effect: warning.effect,
                        target: target_id,
                        pos: at,
                        angle: (face + warning.yaw_deg).rem_euclid(360.0),
                    }),
            );
    }

    /// Sends one due server-started ground warning if its cast is still current.
    pub(crate) fn send_boss_ground_warning(&mut self, uid: i64, warning: PendingBossWarning) {
        let removed = self.monsters.get_mut(&uid).is_some_and(|unit| {
            unit.pending_boss_warnings
                .iter()
                .position(|pending| {
                    pending.skill == warning.skill
                        && pending.cast_serial == warning.cast_serial
                        && pending.at_ms == warning.at_ms
                        && pending.effect == warning.effect
                })
                .is_some_and(|index| {
                    unit.pending_boss_warnings.remove(index);
                    true
                })
        });
        if !removed || !self.boss_cast_current(uid, warning.cast_serial) {
            return;
        }
        let Some(unit) = self.monsters.get(&uid) else {
            return;
        };
        let info = SkillEffectDisplayNotify {
            source_id: uid,
            master_id: uid,
            target_id: warning.target,
            effect_id: warning.effect,
            target_pos: Some(Vec3 {
                x: warning.pos[0],
                y: warning.pos[1],
                z: warning.pos[2],
            }),
            effect_type: 6,
            angle: warning.angle,
            skill_id: i64::from(warning.skill),
            ..Default::default()
        };
        self.broadcast_entity_at_instance(
            unit.scene,
            unit.instance_id,
            aoi::Entity::Monster(uid),
            unit.pos,
            0,
            msg_id::SKILL_EFFECT_DISPLAY_NOTIFY,
            &info,
        );
    }

    /// A pending Boss hit still belongs to the live, unsilenced rotation.
    pub(crate) fn boss_cast_current(&self, uid: i64, cast_serial: i64) -> bool {
        self.monsters.get(&uid).is_some_and(|unit| {
            unit.life == MonsterLife::Alive
                && unit.hp > 0
                && unit.control.forbidden & forbidden_mask(4) == 0
                && unit
                    .boss_rotation
                    .as_ref()
                    .is_some_and(|rotation| rotation.runtime.cast_serial == cast_serial)
        })
    }

    /// Knock back or pull one player struck by a Boss skill, publishing the same
    /// 31112/MoveType 2 and authoritative stop used by upstream `KnockPlayerAsync`.
    pub(crate) fn push_boss_player(
        &mut self,
        boss_uid: i64,
        skill: &ro3_data::boss_skills::BossSkill,
        role_id: i64,
        now: u64,
    ) {
        if skill.push_effect == 0 {
            return;
        }
        let Some(boss) = self.monsters.get(&boss_uid) else {
            return;
        };
        let boss_pos = boss.pos;
        let scene = boss.scene;
        let instance_id = boss.instance_id;
        let Some(session_id) = self.role_owner.get(&role_id).copied() else {
            return;
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        if role.dead
            || role.scene_loading
            || role.scene != scene
            || role.instance_id != instance_id
            || resists_displacement(self.world_data.data(), &role.buffs, now)
        {
            return;
        }
        let start = role.pos;
        let face = role.face;
        let dx = start[0] - boss_pos[0];
        let dz = start[2] - boss_pos[2];
        let length = (dx * dx + dz * dz).sqrt();
        let distance = skill.push_distance;
        if length < 0.001 || distance < 0.0 && length <= -distance {
            return;
        }
        let go = if distance >= 0.0 {
            distance
        } else {
            -(length + distance)
        };
        let nav = self.world_data.map(scene).nav.clone();
        let end =
            boss_skills::walkable_end(nav.as_deref(), start, dx / length * go, dz / length * go);
        {
            let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            else {
                return;
            };
            role.pos = end;
            role.allowance.carry = Some(walk::SkillCarry::new(start, end, now, skill.push_ms));
            mark_checkpoint_dirty(role);
        }
        self.gathering_player_moved(session_id);
        let skill_move = SkillStartMoveNotify {
            entity_id: role_id as u64,
            start_pos: Some(Vec3 {
                x: start[0],
                y: start[1],
                z: start[2],
            }),
            end_pos: Some(Vec3 {
                x: end[0],
                y: end[1],
                z: end[2],
            }),
            effect_id: skill.push_effect,
            skill_config_id: skill.id as i32,
            start_timestamp_ms: now as i64,
            move_type: 2,
            face,
            move_time_ms: skill.push_ms.max(1),
        };
        self.send_game(session_id, msg_id::SKILL_START_MOVE, &skill_move);
        self.broadcast_entity_at_instance(
            scene,
            instance_id,
            aoi::Entity::Role(role_id),
            end,
            session_id,
            msg_id::SKILL_START_MOVE,
            &skill_move,
        );
        let transition = if crate::distance_xz(start, end) > 10.0 {
            MovementTransitionType::MoveTransForceTeleport
        } else {
            MovementTransitionType::MoveTransNormal
        };
        self.broadcast_entity_at_instance(
            scene,
            instance_id,
            aoi::Entity::Role(role_id),
            end,
            session_id,
            msg_id::MOVEMENT_CHANGE,
            &movement_at(role_id, end, face, transition),
        );
    }

    /// Lands a normal Boss single-target or area skill at its show's attack point.
    pub(crate) fn resolve_boss_area_hit(
        &mut self,
        uid: i64,
        template: &MonsterTemplate,
        hit: PendingBossHit,
    ) {
        if !self.boss_cast_current(uid, hit.cast_serial) {
            return;
        }
        let Some(unit) = self
            .monsters
            .get(&uid)
            .filter(|unit| unit.life == MonsterLife::Alive)
        else {
            return;
        };
        let Some(boss_skill) = unit
            .boss_rotation
            .as_ref()
            .and_then(|rotation| {
                rotation
                    .runtime
                    .book
                    .skills
                    .iter()
                    .find(|skill| skill.id == i64::from(hit.skill))
            })
            .cloned()
            .or_else(|| {
                ro3_data::boss_skills::BossSkillSets::new(
                    self.world_data.data(),
                    Default::default(),
                )
                .script_skill(i64::from(hit.skill))
            })
        else {
            return;
        };
        let scene = unit.scene;
        let instance_id = unit.instance_id;
        let boss_pos = unit.pos;
        self.raid_trial_breaker_area(uid, &hit);
        if hit.first_hit {
            self.apply_boss_self_buffs(uid, &boss_skill);
        }
        if boss_skill.summon_npc > 0 {
            if hit.first_hit {
                self.summon_boss_minions(uid, &boss_skill, hit.target);
            }
            return;
        }
        if boss_skill.ground_npc > 0 && hit.first_hit {
            self.place_boss_ground(uid, &boss_skill, &hit);
        }
        if !boss_skill.hits_players {
            return;
        }
        if hit.area == ro3_data::boss_skills::BossSkillArea::Target {
            let present = self.role_owner.get(&hit.target).is_some_and(|session_id| {
                self.sessions.get(session_id).is_some_and(|session| {
                    session.role.as_ref().is_some_and(|role| {
                        !role.dead
                            && !role.scene_loading
                            && role.scene == scene
                            && role.instance_id == instance_id
                            && crate::distance_xz(role.pos, boss_pos) <= hit.reach + 2.0
                    })
                })
            });
            if present {
                self.apply_monster_skill_hit(
                    uid,
                    template,
                    hit.skill,
                    hit.target,
                    hit.session_id,
                    1000002,
                    boss_skill.damages,
                    MonsterDebuffMode::Boss,
                );
                if self.boss_cast_current(uid, hit.cast_serial) {
                    self.push_boss_player(uid, &boss_skill, hit.target, self.clock.now_ms());
                }
            }
            return;
        }
        if !hit.radius.is_finite() || hit.radius <= 0.0 {
            return;
        }
        let target_limit = self
            .world_data
            .data()
            .row("SkillConfig", i64::from(hit.skill))
            .map(|row| ro3_data::int(row, "_iTargetMax").max(1) as usize)
            .unwrap_or(1);
        let inside = |pos: [f32; 3]| {
            let distance = crate::distance_xz(pos, hit.center);
            let (forward, side) =
                facing_offset(pos[0] - hit.center[0], pos[2] - hit.center[2], hit.face);
            match hit.area {
                ro3_data::boss_skills::BossSkillArea::AroundSelf
                | ro3_data::boss_skills::BossSkillArea::AroundTarget => {
                    if let Some(ring) = hit.ring {
                        distance >= ring.inner - 0.1 && distance <= ring.outer + 0.1
                    } else {
                        distance <= hit.radius + 0.1
                    }
                }
                ro3_data::boss_skills::BossSkillArea::Fan => {
                    distance <= hit.radius + 0.1
                        && (distance < 0.5
                            || (f64::from(side.abs())).atan2(f64::from(forward))
                                <= hit.angle.to_radians() / 2.0)
                }
                ro3_data::boss_skills::BossSkillArea::Rect => {
                    forward >= -0.5
                        && forward <= hit.radius + 0.1
                        && side.abs() <= hit.width / 2.0 + 0.1
                }
                ro3_data::boss_skills::BossSkillArea::Target => false,
            }
        };
        let mut victims = self
            .role_owner
            .iter()
            .filter_map(|(role_id, session_id)| {
                let role = self.sessions.get(session_id)?.role.as_ref()?;
                let present = !role.dead
                    && !role.scene_loading
                    && role.scene == scene
                    && role.instance_id == instance_id;
                let distance = crate::distance_xz(role.pos, hit.center);
                (present && inside(role.pos)).then_some((*role_id, distance))
            })
            .collect::<Vec<_>>();
        victims.sort_by(|left, right| left.1.total_cmp(&right.1));
        victims.truncate(target_limit);
        let player_hits = victims.len();
        for (role_id, _) in victims {
            self.apply_monster_skill_hit(
                uid,
                template,
                hit.skill,
                role_id,
                hit.session_id,
                1000002,
                boss_skill.damages,
                MonsterDebuffMode::Boss,
            );
            if !self.boss_cast_current(uid, hit.cast_serial) {
                break;
            }
            self.push_boss_player(uid, &boss_skill, role_id, self.clock.now_ms());
        }
        let mut companions = self
            .scripted_companions
            .units(instance_id)
            .filter(|companion| {
                companion.alive() && companion.scene == scene && inside(companion.pos)
            })
            .map(|companion| (crate::distance_xz(companion.pos, hit.center), companion.uid))
            .collect::<Vec<_>>();
        companions.sort_by(|left, right| left.0.total_cmp(&right.0).then(left.1.cmp(&right.1)));
        companions.truncate(target_limit.saturating_sub(player_hits));
        for (_, companion_uid) in companions {
            self.damage_companion(
                uid,
                companion_uid,
                hit.skill,
                hit.session_id,
                1000002,
                boss_skill.damages,
                self.clock.now_ms(),
            );
            if !self.boss_cast_current(uid, hit.cast_serial) {
                break;
            }
        }
    }

    /// Commits one monster-skill hit without the normal attack's range check.
    /// Scripted multi-target mechanics call this once per exposed player, matching
    /// upstream `MonsterSkillHitAsync`'s per-target 31101/HP/death publication.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_monster_skill_hit(
        &mut self,
        uid: i64,
        template: &MonsterTemplate,
        skill_id: i32,
        target_role_id: i64,
        session_id: i64,
        show_point: i32,
        damages: bool,
        debuffs: MonsterDebuffMode,
    ) {
        self.apply_monster_skill_hit_routed(
            uid,
            template,
            skill_id,
            target_role_id,
            session_id,
            show_point,
            damages,
            debuffs,
            uid,
            false,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_monster_skill_hit_with_max_hp_basis_points(
        &mut self,
        uid: i64,
        template: &MonsterTemplate,
        skill_id: i32,
        target_role_id: i64,
        session_id: i64,
        max_hp_basis_points: u32,
        debuffs: MonsterDebuffMode,
    ) {
        self.apply_monster_skill_hit_routed_with_damage(
            uid,
            template,
            skill_id,
            target_role_id,
            session_id,
            1000002,
            true,
            debuffs,
            uid,
            true,
            Some(max_hp_basis_points),
        );
    }

    /// Same hit with an explicit packet source and victim-viewer routing for ground
    /// objects, whose `31101` source is the object rather than the damaging boss.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_monster_skill_hit_routed(
        &mut self,
        uid: i64,
        template: &MonsterTemplate,
        skill_id: i32,
        target_role_id: i64,
        session_id: i64,
        show_point: i32,
        damages: bool,
        debuffs: MonsterDebuffMode,
        source_id: i64,
        target_viewers: bool,
    ) {
        self.apply_monster_skill_hit_routed_with_damage(
            uid,
            template,
            skill_id,
            target_role_id,
            session_id,
            show_point,
            damages,
            debuffs,
            source_id,
            target_viewers,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_monster_skill_hit_routed_with_damage(
        &mut self,
        uid: i64,
        template: &MonsterTemplate,
        skill_id: i32,
        target_role_id: i64,
        session_id: i64,
        show_point: i32,
        damages: bool,
        debuffs: MonsterDebuffMode,
        source_id: i64,
        target_viewers: bool,
        max_hp_basis_points: Option<u32>,
    ) {
        let Some(unit) = self.monsters.get(&uid).filter(|unit| {
            unit.life == MonsterLife::Alive
                && unit.hp > 0
                && unit.control.forbidden & forbidden_mask(4) == 0
        }) else {
            return;
        };
        let scene = unit.scene;
        let instance_id = unit.instance_id;
        let Some(target_session) = self.role_owner.get(&target_role_id).copied() else {
            return;
        };
        let Some(role) = self
            .sessions
            .get(&target_session)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let casual = self.casual_match(target_session).is_some();
        if role.dead || role.scene_loading || role.scene != scene || role.instance_id != instance_id
        {
            return;
        }
        if self.guild_challenge_melody_evades(uid, target_session, skill_id, self.clock.now_ms()) {
            return;
        }
        let data = self.world_data.data();
        let (combat, template) = match self.monsters.get(&uid) {
            Some(unit) => (unit.combat, unit.template.clone()),
            None => (MonsterCombat::from_template(template), template.clone()),
        };
        let outgoing_ratio = self
            .monsters
            .get(&uid)
            .map_or(0, |unit| unit.tower_damage_ratio);
        let skill = data
            .row("SkillConfig", i64::from(skill_id))
            .map(|row| HitSkill::from_row(row, template.element, 0, &HashMap::new()));
        let defender = defender_stats(&role.properties);
        let correction = skill.map_or(0.0, |skill| element_factor(data, skill.element, 1));
        let (damage, result) = if damages {
            if let Some(basis_points) = max_hp_basis_points {
                let max_hp = property_value(&role.properties, attr::MAX_HP).max(1);
                let damage =
                    (((i128::from(max_hp) * i128::from(basis_points.min(10_000))) / 10_000)
                        .clamp(0, i128::from(max_hp)) as i64)
                        .max(1);
                (damage, DamageHitResult::Normal)
            } else {
                monster_combat_hit_damage(
                    &combat,
                    &template,
                    skill,
                    &defender,
                    HitRolls::roll(),
                    correction,
                )
            }
        } else {
            (0, DamageHitResult::Normal)
        };
        let damage = if damage > 0 && outgoing_ratio != 0 {
            (damage * (10_000 + outgoing_ratio) / 10_000).max(0)
        } else {
            damage
        };
        let damage =
            self.apply_tower_pet_support_resistance(target_session, damage, skill.as_ref());
        let magic = skill.is_some_and(|skill| skill.magic);
        let hp_before = role.hp;
        let was_dead = role.dead;
        let before_shield = damage;
        let damage = self.absorb_player_shield(target_session, damage, magic);
        let shield_damage = before_shield - damage;
        let hp = (hp_before - damage).max(0);
        let dead = hp == 0;
        if damage > 0 {
            self.record_territory_stat(instance_id, target_role_id, 1, damage);
        }
        if dead && !was_dead {
            self.record_territory_stat(instance_id, target_role_id, 4, 1);
        }
        if let Some(role) = self
            .sessions
            .get_mut(&target_session)
            .and_then(|session| session.role.as_mut())
        {
            role.hp = hp;
            role.dead = dead;
            if dead && !was_dead {
                let casual_revive_ms = if casual {
                    if self
                        .casual_battle
                        .matches
                        .get(&instance_id)
                        .is_some_and(|match_state| match_state.stage == 2)
                    {
                        5_000
                    } else {
                        10_000
                    }
                } else {
                    30_000
                };
                role.revive_deadline_ms = self.clock.now_ms() + casual_revive_ms;
            }
            set_property(&mut role.properties, attr::HP, hp);
        }
        self.last_combat_ms
            .insert(target_role_id, self.clock.now_ms());
        if dead {
            let newly_dead = !was_dead;
            self.exit_scripted_cannon(target_session);
            self.exit_scripted_ride(target_session);
            self.cancel_gathering(target_session, true);
            if let Some(state) = self.wild_afk.get_mut(&target_role_id) {
                state.suspend_at_transition(self.clock.now_ms());
            }
            self.clear_player_death_buffs(target_session);
            if newly_dead {
                self.casual_player_died(target_session);
            }
        } else {
            if damage > 0 {
                self.break_player_hit_controls(target_session);
            }
            self.refresh_player_control(target_session);
        }
        let hit_info = SkillHitInfo {
            src_id: source_id,
            skill_id,
            show_point,
            session_id,
            src_element: template.element,
            dsts: vec![DamageInfo {
                dst_id: target_role_id,
                damage,
                sheild_damage: shield_damage,
                hit_result: result as i32,
                dst_element: 1,
                is_dead: dead,
                ..Default::default()
            }],
            ..Default::default()
        };
        if target_viewers {
            self.broadcast_role(scene, target_role_id, 0, msg_id::SKILL_HIT, &hit_info);
        } else {
            self.broadcast_monster(scene, uid, 0, msg_id::SKILL_HIT, &hit_info);
        }
        self.publish_hp_sp(target_session);
        if dead {
            self.publish_life_state(target_session, true);
            self.send_revive_info(target_session, true);
            info!(role = target_role_id, "player died");
        } else {
            match debuffs {
                MonsterDebuffMode::None => {}
                MonsterDebuffMode::Boss => {
                    self.apply_boss_hostile_buffs(target_session, uid, skill_id)
                }
                MonsterDebuffMode::Row => {
                    self.apply_monster_row_hostile_buffs(target_session, uid, skill_id)
                }
            }
        }
    }

    /// Applies a Boss row's positive-duration, non-beneficial `_kBuff2` tuples to
    /// one surviving player, including resistance and incoming control decay.
    pub(crate) fn apply_boss_hostile_buffs(
        &mut self,
        target_session: u64,
        uid: i64,
        skill_id: i32,
    ) {
        let Some(buffs) = self
            .monsters
            .get(&uid)
            .and_then(|unit| unit.boss_rotation.as_ref())
            .and_then(|rotation| {
                rotation
                    .runtime
                    .book
                    .skills
                    .iter()
                    .find(|skill| skill.id == i64::from(skill_id))
            })
            .map(|skill| skill.hostile_buffs.clone())
        else {
            return;
        };
        self.apply_monster_hostile_buffs(target_session, uid, &buffs);
    }

    pub(crate) fn apply_monster_row_hostile_buffs(
        &mut self,
        target_session: u64,
        uid: i64,
        skill_id: i32,
    ) {
        let Some(row) = self
            .world_data
            .data()
            .row("SkillConfig", i64::from(skill_id))
        else {
            return;
        };
        let buffs = hostile_tuples(row)
            .into_iter()
            .filter(|(id, _, duration)| {
                *duration > 0
                    && self
                        .world_data
                        .data()
                        .row("BuffConfig", i64::from(*id))
                        .is_some_and(|buff| ro3_data::int(buff, "_iType") != 1)
            })
            .map(
                |(id, chance, duration_ms)| ro3_data::boss_skills::BossSkillBuff {
                    id,
                    chance,
                    duration_ms,
                },
            )
            .collect::<Vec<_>>();
        self.apply_monster_hostile_buffs(target_session, uid, &buffs);
    }

    pub(crate) fn apply_monster_hostile_buffs(
        &mut self,
        target_session: u64,
        uid: i64,
        buffs: &[ro3_data::boss_skills::BossSkillBuff],
    ) {
        let Some(unit) = self.monsters.get(&uid) else {
            return;
        };
        let Some(role) = self
            .sessions
            .get(&target_session)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        if role.dead || role.scene_loading {
            return;
        }
        let data = self.world_data.data();
        let now = self.clock.now_ms();
        let caster_sheet = monster_stat_sheet(data, unit, now);
        let target_sheet = self.role_sheet(target_session);
        let Some(target_sheet) = target_sheet else {
            return;
        };
        let target_id = role.row.id;
        let scene = role.scene;
        let mut changes = Vec::new();
        for buff in buffs {
            if buff.duration_ms <= 0 {
                continue;
            }
            let Some(buff_row) = data.row("BuffConfig", i64::from(buff.id)) else {
                continue;
            };
            let Some((id, mut duration)) = hostile_buff_roll(
                data,
                buff.id,
                buff.chance,
                buff.duration_ms,
                &caster_sheet,
                &target_sheet,
            ) else {
                continue;
            };
            let Some(role) = self
                .sessions
                .get(&target_session)
                .and_then(|session| session.role.as_ref())
            else {
                break;
            };
            let Some(decayed) = incoming_player_buff_duration(
                data,
                (target_id, uid, scene),
                buff_row,
                duration,
                now,
                &role.buffs,
                &mut self.control_decay,
            ) else {
                continue;
            };
            duration = decayed;
            let Some(role) = self
                .sessions
                .get_mut(&target_session)
                .and_then(|session| session.role.as_mut())
            else {
                break;
            };
            changes.push(add_buff(
                &mut role.buffs,
                data,
                BuffPlacement {
                    config_id: id,
                    duration_ms: duration,
                    source_id: uid,
                    shield_per_pile: 0,
                    periodic_source: None,
                },
                &mut self.buff_serial,
                now,
            ));
        }
        let removed = changes
            .iter()
            .flat_map(|change| change.removed.iter().copied())
            .collect::<Vec<_>>();
        self.publish_buff_removed(target_session, &removed);
        for change in &changes {
            if let Some(buff) = &change.added {
                self.publish_buff_added(target_session, buff);
            }
        }
        if !changes.is_empty() {
            self.rebuild_player_properties(target_session);
            self.publish_player_stats(target_session, false);
        }
    }
}
