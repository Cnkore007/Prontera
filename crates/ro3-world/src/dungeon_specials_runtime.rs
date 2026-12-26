//! Special dungeon runtimes: climb tower, training ground, Valhalla, and realm challenges.

use super::*;

impl LoopState {
    pub(crate) async fn training_enter(
        &mut self,
        session_id: u64,
        scene: i64,
    ) -> Result<(), String> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        let gate = dungeon_specials::training_gate(
            self.world_data.data(),
            self.config.server_open_time_secs,
            self.clock.now_secs() as i64,
            |condition| {
                condition == 0
                    || function_condition(
                        &FunctionContext {
                            data: self.world_data.data(),
                            role: &role.row,
                            items: &role.items,
                            currency: &role.currency,
                            task_book: role.task_book.as_ref().map(|(book, _)| book),
                            server_start_secs: self.config.server_open_time_secs,
                            now_secs: self.clock.now_secs(),
                        },
                        condition,
                        0,
                    )
            },
        );
        let result = if gate != 0 {
            gate
        } else if role.scene_loading || role.dead {
            ERROR_SCENE_MISSING
        } else if role.instance_id != 0 && !self.training_attempts.contains_key(&session_id) {
            ERROR_FEATURE_UNAVAILABLE
        } else {
            0
        };
        self.send_game(
            session_id,
            msg_id::DUNGEON_ENTER,
            &EnterDungeonRsp { result },
        );
        if result != 0 {
            return Ok(());
        }
        let instance_id = self
            .roles
            .allocate_instance_id()
            .await
            .map_err(|error| error.to_string())?;
        self.next_instance_id = self.next_instance_id.max(instance_id);
        let attempt = dungeon_specials::TrainingAttempt {
            instance_id,
            dummy_uid: 0,
            challenge: scene == 2100011,
            race: self
                .training_attempts
                .get(&session_id)
                .map_or(2, |attempt| attempt.race),
            element: self
                .training_attempts
                .get(&session_id)
                .map_or(1, |attempt| attempt.element),
            size: self
                .training_attempts
                .get(&session_id)
                .map_or(2, |attempt| attempt.size),
            running: false,
            begin_ms: 0,
            end_ms: 0,
            damage: 0,
            settled: false,
            finishing: false,
        };
        self.training_attempts.insert(session_id, attempt);
        if let Some(point) = self.world_data.map(scene).born {
            self.cross_map_travel(session_id, scene, point, instance_id);
        }
        Ok(())
    }

    pub(crate) async fn special_dungeon_state(
        &self,
        session_id: u64,
    ) -> Option<dungeons::DungeonState> {
        let role_id = self.sessions.get(&session_id)?.role.as_ref()?.row.id;
        let raw = self.roles.load_dungeon_state(role_id).await.ok()??;
        dungeons::DungeonState::decode(&raw).ok()
    }

    pub(crate) async fn stage_special_dungeon_tasks(
        &self,
        session_id: u64,
        state: &dungeons::DungeonState,
        tower_settlement: Option<bool>,
    ) -> Result<Option<(Option<Vec<u8>>, ro3_proto::romsg::DbTaskInfo, Vec<u8>)>, String> {
        if !self.world_data.data().has_table("TaskConfig") {
            return Ok(None);
        }
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .ok_or("role is gone")?
            .row
            .id;
        let (mut book, expected) = crate::tasks::load_task_book(self, role_id)
            .await
            .map_err(|error| error.to_string())?;
        if crate::tasks::advance_special_dungeon_tasks(
            self.world_data.data(),
            &self.task_index.defs,
            &mut book,
            state,
            tower_settlement,
        )
        .is_empty()
        {
            return Ok(None);
        }
        let bytes = book.encode_to_vec();
        Ok(Some((expected, book, bytes)))
    }

    pub(crate) fn apply_special_dungeon_task_update(
        &mut self,
        session_id: u64,
        update: Option<(Option<Vec<u8>>, ro3_proto::romsg::DbTaskInfo, Vec<u8>)>,
    ) {
        let Some((_, book, bytes)) = update else {
            return;
        };
        self.store_task(session_id, book, Some(bytes));
        self.request_task_settle(session_id);
    }

    pub(crate) async fn save_special_dungeon_state(
        &self,
        session_id: u64,
        expected: Option<&[u8]>,
        state: &dungeons::DungeonState,
    ) -> Result<(), String> {
        let role = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .ok_or("role is gone")?;
        let encoded = state.encode().map_err(|error| error.to_string())?;
        self.roles
            .save_dungeon_state(role.row.id, expected.map(<[u8]>::to_vec), encoded)
            .await
            .map_err(|error| error.to_string())
    }

    pub(crate) async fn tower_info(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let _ = ClimTowerInfoReq::decode(body).map_err(|_| "bad ClimTowerInfoReq")?;
        let state = self
            .special_dungeon_state(session_id)
            .await
            .unwrap_or_default();
        let open = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_some_and(|role| self.role_function_open(role, 89));
        self.send_game(
            session_id,
            dungeon_specials::TOWER_INFO,
            &dungeon_specials::tower_info(self.world_data.data(), &state.tower, open),
        );
        self.send_special_dungeon_syncs(session_id, &state).await;
        Ok(())
    }

    pub(crate) fn tower_base_info(
        &self,
        scene: i64,
        instance_id: i64,
    ) -> Option<DungeonBaseInfoNotify> {
        let attempt = self.tower_attempts.get(&instance_id)?;
        (attempt.scene == scene).then(|| dungeon_specials::tower_snapshot(attempt))
    }

    pub(crate) fn training_base_info(
        &self,
        scene: i64,
        instance_id: i64,
    ) -> Option<DungeonBaseInfoNotify> {
        let attempt = self
            .training_attempts
            .values()
            .find(|attempt| attempt.instance_id == instance_id)?;
        let role = self.sessions.values().find_map(|session| {
            session
                .role
                .as_ref()
                .filter(|role| role.instance_id == instance_id)
        })?;
        (role.scene == scene).then(|| {
            let now = self.clock.now_ms();
            let mut vars = vec![DungeonVar {
                var_id: dungeon_specials::TRAINING_FINISH_VAR,
                vi64: vec![if attempt.running {
                    attempt.end_ms as i64
                } else {
                    0
                }],
                ..Default::default()
            }];
            if attempt.running && attempt.begin_ms > now {
                vars.push(DungeonVar {
                    var_id: dungeon_specials::TRAINING_COUNTDOWN_PARAMS_VAR,
                    vi64: vec![
                        i64::try_from(dungeon_specials::TRAINING_COUNTDOWN_MS).unwrap_or(3000),
                        dungeon_specials::TRAINING_START_WAR_WORD,
                    ],
                    ..Default::default()
                });
                vars.push(DungeonVar {
                    var_id: dungeon_specials::TRAINING_COUNTDOWN_TIME_VAR,
                    vi64: vec![attempt.begin_ms as i64],
                    ..Default::default()
                });
            }
            DungeonBaseInfoNotify {
                dungeon_entry: scene,
                dungeon_id: instance_id,
                stage: if attempt.running { 105 } else { 104 },
                level: 1,
                vars,
                change_type: 2,
                ..Default::default()
            }
        })
    }

    pub(crate) async fn initialize_special_dungeon_instance(&mut self, instance_id: i64) {
        if let Some(attempt) = self.tower_attempts.get(&instance_id) {
            if attempt.loaded {
                return;
            }
            let now = self.clock.now_ms();
            let session_id = attempt.session_id;
            let scene = attempt.scene;
            let started_at_ms = now;
            let ends_at_ms = now.saturating_add(
                ro3_data::int(&attempt.floor_json, "_iTimeLimit").max(1) as u64 * 1000,
            );
            if let Some(attempt) = self.tower_attempts.get_mut(&instance_id) {
                attempt.loaded = true;
                attempt.started_at_ms = started_at_ms;
                attempt.ends_at_ms = ends_at_ms;
            }
            self.instance_started_ms.insert(instance_id, now);
            self.instance_deadlines.insert(instance_id, ends_at_ms);
            self.send_game(
                session_id,
                msg_id::DUNGEON_EVENT,
                &ro3_proto::romsg::DungeonEventNotify {
                    dungeon_entry: scene,
                    event_type: ro3_proto::romsg::DungeonEventType::DungeonEventInvokeClientFunc
                        as i32,
                    stage_num: 1,
                    level_num: 1,
                    cli_funcname: "SetCountDown".into(),
                    params: vec![ro3_proto::romsg::EventParams {
                        int_params: vec![(ends_at_ms / 1000) as i64],
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            );
            self.send_game(
                session_id,
                dungeon_specials::TOWER_PET_DEAD,
                &ro3_proto::romsg::ClimbTowerSyncPetDeadStateRes::default(),
            );
            self.tower_spawn_pets(instance_id);
            let tower_version = self.next_sync_version(session_id, dungeon_specials::TOWER_SYNC);
            self.send_game(
                session_id,
                dungeon_specials::TOWER_SYNC,
                &ro3_proto::romsg::DbClimTowerIncrement {
                    version: tower_version,
                    sync_all_mark: true,
                    ..Default::default()
                },
            );
        }
        let training_session = self
            .training_attempts
            .iter()
            .find_map(|(session_id, attempt)| {
                (attempt.instance_id == instance_id && attempt.dummy_uid == 0)
                    .then_some(*session_id)
            });
        if let Some(session_id) = training_session {
            let scene = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .map(|role| role.scene)
                .unwrap_or(0);
            let map = self.world_data.map(scene);
            let point = map
                .scene_groups
                .get(&16)
                .or_else(|| map.scene_groups.get(&25))
                .and_then(|points| points.first())
                .and_then(|point| map.points.get(point))
                .copied()
                .or(map.born);
            let Some(point) = point else { return };
            let (npc, challenge, race, element, size) = {
                let attempt = &self.training_attempts[&session_id];
                (
                    if attempt.challenge { 3500001 } else { 3500000 },
                    attempt.challenge,
                    attempt.race,
                    attempt.element,
                    attempt.size,
                )
            };
            let Some(mut template) = self.monster_template(npc) else {
                return;
            };
            template.speed_cm = 0;
            template.attack_range = 0.0;
            template.aggressive = false;
            template.roam_distance = 0.0;
            if !challenge {
                template.race = race;
                template.element = element;
                template.size = size;
            }
            let monster = self.spawn_monster(
                scene,
                instance_id,
                template,
                ro3_data::SpawnPoint {
                    id: 0,
                    x: point.x,
                    y: point.y,
                    z: point.z,
                    face: point.face,
                    config_id: npc,
                },
                -1,
                0,
            );
            let uid = monster.uid;
            if let Some(unit) = self.monsters.get_mut(&uid) {
                unit.scripted_idle = true;
                unit.training_dummy = true;
            }
            if let Some(attempt) = self.training_attempts.get_mut(&session_id) {
                attempt.dummy_uid = uid;
            }
            self.sync_all_aoi();
        }
    }

    pub(crate) fn tower_spawn_due(&mut self, instance_id: i64, now: u64) {
        let Some(attempt) = self.tower_attempts.get(&instance_id) else {
            return;
        };
        if !attempt.loaded
            || attempt.settled
            || now < attempt.next_spawn_ms
            || now >= attempt.ends_at_ms
        {
            return;
        }
        let due = attempt
            .spawns
            .iter()
            .enumerate()
            .filter_map(|(index, (npc, point, delay))| {
                (index >= attempt.spawned && now >= attempt.started_at_ms.saturating_add(*delay))
                    .then_some((*npc, *point))
            })
            .collect::<Vec<_>>();
        if due.is_empty() {
            return;
        }
        let scene = attempt.scene;
        let hp_ratio = attempt.hp_ratio;
        let suppression_buff = attempt.suppression_buff;
        let suppression_taken = attempt.suppression_taken;
        let suppression_dealt = attempt.suppression_dealt;
        let role_id = self
            .sessions
            .get(&attempt.session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id);
        let Some(attempt) = self.tower_attempts.get_mut(&instance_id) else {
            return;
        };
        attempt.next_spawn_ms = now.saturating_add(500);
        let damage_ratio = attempt.damage_ratio;
        for (npc, point) in due {
            let Some(mut template) = self.monster_template(npc) else {
                continue;
            };
            template.max_hp = (template.max_hp * hp_ratio.max(1) / 10_000).max(1);
            let monster = self.spawn_monster(
                scene,
                instance_id,
                template,
                ro3_data::SpawnPoint {
                    id: 0,
                    x: point.x,
                    y: point.y,
                    z: point.z,
                    face: point.face,
                    config_id: npc,
                },
                -1,
                0,
            );
            let uid = monster.uid;
            if suppression_buff > 0 {
                let data = self.world_data.data().clone();
                if let Some(change) = self.monsters.get_mut(&uid).map(|unit| {
                    crate::add_buff(
                        &mut unit.buffs,
                        &data,
                        BuffPlacement {
                            config_id: suppression_buff,
                            duration_ms: -1,
                            source_id: uid,
                            ..Default::default()
                        },
                        &mut self.buff_serial,
                        now,
                    )
                }) {
                    if !change.removed.is_empty() {
                        self.publish_monster_buff_removed(uid, &change.removed);
                    }
                    if let Some(buff) = &change.added {
                        self.publish_monster_buff_added(uid, buff);
                    }
                    self.refresh_monster_buffs(uid);
                }
            }
            if let Some(unit) = self.monsters.get_mut(&uid) {
                unit.tower_taken_ratio = suppression_taken;
                unit.tower_damage_ratio =
                    suppression_dealt.saturating_add(damage_ratio.saturating_sub(10_000));
            }
            if let Some(role_id) = role_id {
                if let Some(unit) = self.monsters.get_mut(&uid) {
                    unit.target = Some(role_id);
                }
                self.add_hatred(uid, role_id, 1, now);
            }
            if let Some(attempt) = self.tower_attempts.get_mut(&instance_id) {
                attempt.spawned += 1;
            }
        }
    }

    pub(crate) fn tower_spawn_pets(&mut self, instance_id: i64) {
        let Some(attempt) = self.tower_attempts.get(&instance_id).cloned() else {
            return;
        };
        let Some(role) = self
            .sessions
            .get(&attempt.session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return;
        };
        let capacity = ro3_data::int(&attempt.floor_json, "_iPetOnBattle").clamp(0, 4) as usize;
        let desired = attempt
            .pet_ids
            .iter()
            .copied()
            .filter(|id| *id != 0 && !attempt.dead_pet_ids.contains(id))
            .take(capacity)
            .collect::<Vec<_>>();
        let removed = self
            .tower_pets
            .iter()
            .filter_map(|(uid, pet)| {
                (pet.instance_id == instance_id && !desired.contains(&pet.pet_id)).then_some(*uid)
            })
            .collect::<Vec<_>>();
        for uid in removed {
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
        for (slot, id) in desired.into_iter().enumerate() {
            if self
                .tower_pets
                .values()
                .any(|pet| pet.instance_id == instance_id && pet.pet_id == id)
            {
                continue;
            }
            let Some(pet_state) = attempt.owned_pets.get(&id) else {
                continue;
            };
            self.scene_rt.monster_serial = self.scene_rt.monster_serial.saturating_add(1);
            let uid = tower_pets::UID_BASE + self.scene_rt.monster_serial;
            let Some(pet) = tower_pets::spawn(
                self.world_data.data(),
                &role,
                attempt.session_id,
                uid,
                id,
                pet_state,
                &attempt,
                slot,
            ) else {
                continue;
            };
            self.tower_pets.insert(uid, pet);
        }
        self.sync_all_aoi();
    }

    pub(crate) async fn tick_tower_attempts(&mut self, now: u64) {
        let ids = self.tower_attempts.keys().copied().collect::<Vec<_>>();
        for instance_id in ids {
            self.tower_spawn_due(instance_id, now);
            let Some(attempt) = self.tower_attempts.get(&instance_id) else {
                continue;
            };
            let dead = self
                .sessions
                .get(&attempt.session_id)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|role| role.dead);
            if now >= attempt.ends_at_ms || dead {
                self.settle_tower_attempt(instance_id, false).await;
            } else if attempt.spawned >= attempt.spawns.len()
                && attempt.killed.len() >= attempt.spawns.len()
            {
                self.settle_tower_attempt(instance_id, true).await;
            }
        }
    }

    pub(crate) fn tower_replace_dead_pet(&mut self, instance_id: i64, dead_uid: i64) {
        let Some(pet) = self.tower_pets.get(&dead_uid).cloned() else {
            return;
        };
        if let Some(units) = self.instance_monsters.get_mut(&instance_id) {
            units.remove(&dead_uid);
        }
        self.tower_pets.remove(&dead_uid);
        if let Some(attempt) = self.tower_attempts.get_mut(&instance_id) {
            attempt.dead_pet_ids.insert(pet.pet_id);
        }
        self.broadcast_entity_at_instance(
            pet.scene,
            instance_id,
            aoi::Entity::Npc(dead_uid),
            pet.pos,
            0,
            msg_id::SYNC_AOI_VIEW,
            &scripted::actor_aoi_leave_data(vec![dead_uid as u64]),
        );
        self.tower_spawn_pets(instance_id);
    }

    pub(crate) fn tick_tower_pets(&mut self, now: u64) {
        let mut moves = Vec::new();
        let mut attacks = Vec::new();
        for pet in self.tower_pets.values_mut() {
            if pet.dead || pet.removed || now < pet.next_attack_ms {
                continue;
            }
            let Some(owner) = self
                .sessions
                .get(&pet.owner_session)
                .and_then(|session| session.role.as_ref())
            else {
                continue;
            };
            if owner.dead || owner.scene_loading || owner.instance_id != pet.instance_id {
                continue;
            }
            if pet.target.is_none_or(|target| {
                self.monsters.get(&target).is_none_or(|monster| {
                    monster.life != MonsterLife::Alive
                        || monster.hp <= 0
                        || monster.instance_id != pet.instance_id
                })
            }) || now >= pet.next_search_ms
            {
                pet.next_search_ms = now.saturating_add(500);
                pet.target = self
                    .monsters
                    .values()
                    .filter(|monster| {
                        monster.life == MonsterLife::Alive
                            && monster.hp > 0
                            && monster.instance_id == pet.instance_id
                    })
                    .min_by(|a, b| {
                        distance_xz(a.pos, pet.pos)
                            .total_cmp(&distance_xz(b.pos, pet.pos))
                            .then(a.uid.cmp(&b.uid))
                    })
                    .map(|monster| monster.uid);
            }
            let support = pet.skills.iter().rev().find(|skill| {
                skill.support.is_some()
                    && now >= pet.skill_ready_ms.get(&skill.id).copied().unwrap_or(0)
            });
            if let Some(skill) = support.cloned() {
                pet.next_attack_ms = now.saturating_add(tower_pets::action_ms(
                    skill.action_ms,
                    pet.attribute(attr::BASE_ASPD),
                    skill.attack_speed_influenced,
                ));
                pet.skill_ready_ms
                    .insert(skill.id, now.saturating_add(skill.cooldown_ms));
                attacks.push((pet.uid, skill, 0));
                continue;
            }
            let Some(target_uid) = pet.target else {
                continue;
            };
            let Some(target) = self.monsters.get(&target_uid).cloned() else {
                continue;
            };
            let distance = distance_xz(pet.pos, target.pos);
            pet.face = facing_angle(pet.pos[0], pet.pos[2], target.pos[0], target.pos[2]);
            let Some(skill) = pet
                .skills
                .iter()
                .rev()
                .find(|skill| {
                    skill.support.is_none()
                        && distance <= skill.range + 0.25
                        && now >= pet.skill_ready_ms.get(&skill.id).copied().unwrap_or(0)
                })
                .cloned()
            else {
                let step =
                    (pet.speed_cm.max(0) as f32 / 100.0 * 0.2).min((distance - 1.0).max(0.0));
                if step > 0.0 {
                    pet.pos[0] += (target.pos[0] - pet.pos[0]) / distance.max(0.01) * step;
                    pet.pos[2] += (target.pos[2] - pet.pos[2]) / distance.max(0.01) * step;
                    moves.push(pet.movement(now, 200));
                    pet.next_move_ms = now.saturating_add(200);
                }
                continue;
            };
            pet.next_attack_ms = now.saturating_add(tower_pets::action_ms(
                skill.action_ms,
                pet.attribute(attr::BASE_ASPD),
                skill.attack_speed_influenced,
            ));
            pet.skill_ready_ms
                .insert(skill.id, now.saturating_add(skill.cooldown_ms));
            attacks.push((pet.uid, skill, target_uid));
        }
        for message in moves {
            let uid = message.uid;
            let Some(pet) = self.tower_pets.get(&uid) else {
                continue;
            };
            let (scene, instance_id, pos) = (pet.scene, pet.instance_id, pet.pos);
            self.broadcast_entity_at_instance(
                scene,
                instance_id,
                aoi::Entity::Npc(uid),
                pos,
                0,
                msg_id::MOVEMENT_CHANGE,
                &message,
            );
        }
        for (uid, skill, target) in attacks {
            if skill.support.is_some() {
                self.start_tower_pet_support(uid, skill, now);
            } else {
                self.start_tower_pet_skill(uid, skill, target, now);
            }
        }
    }

    pub(crate) fn live_tower_pet(&self, uid: i64, owner_role: i64, instance_id: i64) -> bool {
        let Some(pet) = self.tower_pets.get(&uid) else {
            return false;
        };
        !pet.dead
            && !pet.removed
            && pet.hp > 0
            && pet.instance_id == instance_id
            && self
                .sessions
                .get(&pet.owner_session)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|owner| {
                    owner.row.id == owner_role
                        && !owner.dead
                        && !owner.scene_loading
                        && owner.instance_id == instance_id
                        && owner.scene == pet.scene
                })
            && self
                .tower_attempts
                .get(&instance_id)
                .is_some_and(|attempt| attempt.loaded && !attempt.settled)
    }

    pub(crate) fn tick_tower_pet_casts(&mut self, now: u64) {
        self.tower_pet_casts.sort_by_key(|cast| cast.at_ms);
        let due = self
            .tower_pet_casts
            .iter()
            .filter(|cast| cast.at_ms <= now)
            .cloned()
            .collect::<Vec<_>>();
        self.tower_pet_casts.retain(|cast| cast.at_ms > now);
        for cast in due {
            if !self.live_tower_pet(cast.uid, cast.owner_role, cast.instance_id) {
                continue;
            }
            if cast.skill.support.is_some() {
                self.resolve_tower_pet_support(cast, now);
            } else {
                self.resolve_tower_pet_skill(cast, now);
            }
        }
    }

    pub(crate) fn start_tower_pet_support(
        &mut self,
        uid: i64,
        skill: tower_pets::AttackSkill,
        now: u64,
    ) {
        let Some(pet) = self.tower_pets.get(&uid).cloned() else {
            return;
        };
        self.cast_serial = self.cast_serial.saturating_add(1);
        let cast_id = self.cast_serial;
        let action_ms = tower_pets::action_ms(
            skill.action_ms,
            pet.attribute(attr::BASE_ASPD),
            skill.attack_speed_influenced,
        );
        self.broadcast_entity_at_instance(
            pet.scene,
            pet.instance_id,
            aoi::Entity::Npc(uid),
            pet.pos,
            0,
            msg_id::USE_IN_SKILL,
            &UseInSkillInfo {
                src_id: uid,
                skill_id: skill.id,
                target_id: uid,
                target_pos: Some(ro3_proto::romsg::Vec3 {
                    x: pet.pos[0],
                    y: pet.pos[1],
                    z: pet.pos[2],
                }),
                face: pet.face,
                session_id: cast_id,
                skill_ms: action_ms as i32,
                start_time: now as i64,
                ..Default::default()
            },
        );
        self.tower_pet_casts.push(TowerPetCast {
            uid,
            owner_role: pet.owner_role,
            instance_id: pet.instance_id,
            cast_id,
            at_ms: now.saturating_add(action_ms * 2 / 5),
            skill,
            target: 0,
        });
    }

    pub(crate) fn resolve_tower_pet_support(&mut self, cast: TowerPetCast, now: u64) {
        let TowerPetCast {
            uid,
            cast_id,
            skill,
            ..
        } = cast;
        let Some(pet) = self.tower_pets.get(&uid).cloned() else {
            return;
        };
        let Some(row) = self
            .world_data
            .data()
            .row("SkillConfig", i64::from(skill.id))
            .cloned()
        else {
            return;
        };
        let radius = ro3_data::numbers(&row, "_kRange")
            .first()
            .copied()
            .unwrap_or(0.0) as f32
            / 100.0;
        let self_only =
            row.get("_kScriptLogic").and_then(serde_json::Value::as_str) == Some("HarvestSickle");
        let mut maximum = ro3_data::int(&row, "_iTargetMax").max(1) as usize;
        if row.get("_kScriptLogic").and_then(serde_json::Value::as_str)
            == Some("PetSkill_1_QiaoKeHou")
        {
            maximum = ro3_data::numbers(&row, "_kDescData")
                .get(1)
                .copied()
                .unwrap_or(maximum as f64)
                .max(1.0) as usize;
        }
        let kind = skill.support.expect("support skill checked by caller");
        let mut recipients = self
            .tower_pets
            .values()
            .filter(|ally| {
                !ally.dead
                    && !ally.removed
                    && ally.instance_id == pet.instance_id
                    && ally.scene == pet.scene
                    && (ally.uid == uid || (!self_only && distance_xz(ally.pos, pet.pos) <= radius))
            })
            .map(|ally| {
                (
                    ally.uid,
                    distance_xz(ally.pos, pet.pos),
                    true,
                    ally.hp,
                    ally.max_hp,
                )
            })
            .collect::<Vec<_>>();
        if !self_only {
            if let Some(owner) = self
                .sessions
                .get(&pet.owner_session)
                .and_then(|session| session.role.as_ref())
                .filter(|owner| {
                    !owner.dead
                        && !owner.scene_loading
                        && owner.instance_id == pet.instance_id
                        && owner.scene == pet.scene
                        && distance_xz(owner.pos, pet.pos) <= radius
                })
            {
                recipients.push((
                    owner.row.id,
                    distance_xz(owner.pos, pet.pos),
                    false,
                    owner.hp,
                    property_value(&owner.properties, attr::MAX_HP),
                ));
            }
        }
        recipients.sort_by(|a, b| {
            (a.0 != uid, a.1.total_cmp(&b.1), a.0).cmp(&(b.0 != uid, b.1.total_cmp(&a.1), b.0))
        });
        recipients.truncate(maximum);
        let mut destinations = Vec::new();
        for (target, _, is_pet, hp, max_hp) in recipients {
            let recipient_sheet = self.recipient_stat_sheet(target, is_pet);
            let mut heal = match kind {
                tower_pets::SupportKind::Buff => 0,
                tower_pets::SupportKind::MagicHeal => {
                    tower_pets::magic_heal(&row, self.pet_stat_sheet(&pet).value(attr::MATK))
                }
                tower_pets::SupportKind::AttributeHeal => {
                    shield_attribute_amount(&row, &self.pet_stat_sheet(&pet), &recipient_sheet)
                }
            };
            for (buff_id, chance, duration) in buff_tuples(&row) {
                if rand::random::<f64>() >= chance / 10_000.0 {
                    continue;
                }
                let Some(buff_row) = self
                    .world_data
                    .data()
                    .row("BuffConfig", i64::from(buff_id))
                else {
                    continue;
                };
                let shield =
                    shield_attribute_amount(buff_row, &self.pet_stat_sheet(&pet), &recipient_sheet);
                let duration = duration.max(0).min(u32::MAX as i64) as u32;
                if is_pet {
                    if let Some(ally) = self.tower_pets.get_mut(&target) {
                        let change = {
                            let data = self.world_data.data().clone();
                            crate::add_buff(
                                &mut ally.buffs,
                                &data,
                                BuffPlacement {
                                    config_id: buff_id,
                                    duration_ms: i64::from(duration),
                                    source_id: uid,
                                    shield_per_pile: shield,
                                    ..Default::default()
                                },
                                &mut self.buff_serial,
                                now,
                            )
                        };
                        if !change.removed.is_empty() {
                            self.publish_tower_pet_buff_removed(target, &change.removed);
                        }
                        if let Some(buff) = &change.added {
                            self.publish_tower_pet_buff_added(target, buff);
                        }
                        self.refresh_tower_pet_stats(target);
                    }
                } else {
                    self.add_raid_trial_buff_with_shield(
                        pet.owner_session,
                        buff_id,
                        duration,
                        uid,
                        now,
                        shield,
                    );
                }
            }
            if kind == tower_pets::SupportKind::Buff {
                continue;
            }
            heal = heal.min(max_hp.saturating_sub(hp)).max(0);
            if heal == 0 {
                continue;
            }
            if is_pet {
                if let Some(ally) = self.tower_pets.get_mut(&target) {
                    ally.hp = ally.hp.saturating_add(heal);
                    self.refresh_tower_pet_stats(target);
                }
            } else if let Some(owner) = self
                .sessions
                .get_mut(&pet.owner_session)
                .and_then(|session| session.role.as_mut())
            {
                owner.hp = owner.hp.saturating_add(heal);
                set_property(&mut owner.properties, attr::HP, owner.hp);
            }
            if !is_pet {
                self.publish_player_stats(pet.owner_session, false);
            }
            let healed_hp = if is_pet {
                self.tower_pets
                    .get(&target)
                    .map_or(hp.saturating_add(heal), |pet| pet.hp)
            } else {
                hp.saturating_add(heal)
            };
            let recipient_pos = if is_pet {
                self.tower_pets.get(&target).map_or(pet.pos, |pet| pet.pos)
            } else {
                self.sessions
                    .get(&pet.owner_session)
                    .and_then(|session| session.role.as_ref())
                    .map_or(pet.pos, |owner| owner.pos)
            };
            let entity = aoi::Entity::Npc(target);
            let target_session = if is_pet {
                None
            } else {
                Some(pet.owner_session)
            };
            if is_pet {
                self.broadcast_entity_at_instance(
                    pet.scene,
                    pet.instance_id,
                    entity,
                    recipient_pos,
                    0,
                    msg_id::AOI_ATTR_CHANGE,
                    &AoiAttrChange {
                        entity_uuid: target as u64,
                        property: vec![AoIProperty {
                            idx: i64::from(attr::HP),
                            data: healed_hp,
                            base_data: healed_hp,
                        }],
                        ..Default::default()
                    },
                );
            } else if let Some(session_id) = target_session {
                self.send_game(
                    session_id,
                    msg_id::AOI_ATTR_CHANGE,
                    &AoiAttrChange {
                        entity_uuid: target as u64,
                        property: vec![AoIProperty {
                            idx: i64::from(attr::HP),
                            data: healed_hp,
                            base_data: healed_hp,
                        }],
                        ..Default::default()
                    },
                );
            }
            destinations.push(DamageInfo {
                dst_id: target,
                damage: heal,
                damage_type: ro3_proto::romsg::DamageType::Heal as i32,
                hit_result: crate::DamageHitResult::Normal as i32,
                ..Default::default()
            });
        }
        if !destinations.is_empty() {
            self.broadcast_entity_at_instance(
                pet.scene,
                pet.instance_id,
                aoi::Entity::Npc(uid),
                pet.pos,
                0,
                msg_id::SKILL_HIT,
                &SkillHitInfo {
                    src_id: uid,
                    skill_id: skill.id,
                    session_id: cast_id,
                    src_element: pet.element,
                    dsts: destinations,
                    ..Default::default()
                },
            );
        }
    }

    pub(crate) fn tower_pet_targets(
        &self,
        pet: &tower_pets::TowerPetUnit,
        target: &MonsterUnit,
        row: &serde_json::Value,
        attack_range: f32,
    ) -> Vec<MonsterUnit> {
        let reach = ro3_data::numbers(row, "_kRange")
            .first()
            .copied()
            .unwrap_or(0.0) as f32
            / 100.0;
        if ro3_data::int(row, "_iRangeType") != 2 || reach <= 0.0 {
            if distance_xz(pet.pos, target.pos) <= attack_range + 2.0 {
                return vec![target.clone()];
            }
            return Vec::new();
        }
        let face = facing_angle(pet.pos[0], pet.pos[2], target.pos[0], target.pos[2]);
        let maximum = ro3_data::int(row, "_iTargetMax").max(1) as usize;
        let mut targets = self
            .monsters
            .values()
            .filter(|monster| {
                monster.life == MonsterLife::Alive
                    && monster.hp > 0
                    && monster.instance_id == pet.instance_id
                    && monster.scene == pet.scene
                    && distance_xz(pet.pos, monster.pos) <= reach + 1.0
            })
            .cloned()
            .collect::<Vec<_>>();
        targets.retain(|monster| {
            ro3_data::int(row, "_iRelease") == 6 || distance_xz(pet.pos, monster.pos) <= reach + 0.5
        });
        targets.retain(|monster| {
            ro3_data::int(row, "_iRelease") != 6
                || tower_pets::rectangle_contains(row, pet.pos, face, monster.pos)
        });
        targets.sort_by(|a, b| {
            distance_xz(pet.pos, a.pos)
                .total_cmp(&distance_xz(pet.pos, b.pos))
                .then(a.uid.cmp(&b.uid))
        });
        targets.truncate(maximum);
        targets
    }

    pub(crate) fn start_tower_pet_skill(
        &mut self,
        uid: i64,
        skill: tower_pets::AttackSkill,
        target: i64,
        now: u64,
    ) {
        let Some(pet) = self.tower_pets.get(&uid).cloned() else {
            return;
        };
        let Some(monster) = self.monsters.get(&target).cloned() else {
            return;
        };
        if self
            .world_data
            .data()
            .row("SkillConfig", i64::from(skill.id))
            .is_none()
        {
            return;
        }
        self.cast_serial = self.cast_serial.saturating_add(1);
        let cast_id = self.cast_serial;
        let action_ms = tower_pets::action_ms(
            skill.action_ms,
            pet.attribute(attr::BASE_ASPD),
            skill.attack_speed_influenced,
        );
        self.broadcast_entity_at_instance(
            pet.scene,
            pet.instance_id,
            aoi::Entity::Npc(uid),
            pet.pos,
            0,
            msg_id::USE_IN_SKILL,
            &UseInSkillInfo {
                src_id: uid,
                skill_id: skill.id,
                target_id: target,
                target_pos: Some(ro3_proto::romsg::Vec3 {
                    x: monster.pos[0],
                    y: monster.pos[1],
                    z: monster.pos[2],
                }),
                face: pet.face,
                session_id: cast_id,
                skill_ms: action_ms as i32,
                start_time: now as i64,
                ..Default::default()
            },
        );
        self.tower_pet_casts.push(TowerPetCast {
            uid,
            owner_role: pet.owner_role,
            instance_id: pet.instance_id,
            cast_id,
            at_ms: now.saturating_add(action_ms * 2 / 5),
            skill,
            target,
        });
    }

    pub(crate) fn resolve_tower_pet_skill(&mut self, cast: TowerPetCast, now: u64) {
        let TowerPetCast {
            uid,
            cast_id,
            skill,
            target,
            ..
        } = cast;
        let Some(pet) = self.tower_pets.get(&uid).cloned() else {
            return;
        };
        let Some(original_target) = self.monsters.get(&target).cloned() else {
            return;
        };
        if original_target.life != MonsterLife::Alive || original_target.hp <= 0 {
            return;
        }
        let Some(row) = self
            .world_data
            .data()
            .row("SkillConfig", i64::from(skill.id))
            .cloned()
        else {
            return;
        };
        let data = self.world_data.data();
        let hit_skill = HitSkill::from_row(&row, 1, 0, &HashMap::new());
        let attacker = AttackerStats {
            atk: pet.attribute(attr::ATK),
            matk: pet.attribute(attr::MATK),
            hit: pet.attribute(attr::HIT),
            cri: pet.attribute(attr::CRI),
            level: pet.level,
            attributes: pet
                .stats
                .iter()
                .map(|(id, value)| (*id, *value as i64))
                .collect(),
            race: ro3_data::MonsterTemplate::resolve(self.world_data.data(), pet.npc_id)
                .map_or(0, |template| template.race),
            element: pet.element,
            size: ro3_data::MonsterTemplate::resolve(self.world_data.data(), pet.npc_id)
                .map_or(1, |template| template.size),
            kind: UnitKind::Normal,
        };
        let targets = self.tower_pet_targets(&pet, &original_target, &row, skill.range);
        let mut destinations = Vec::new();
        for monster in targets {
            let defender = DefenderStats {
                def: monster.combat.def,
                mdef: monster.combat.mdef,
                flee: monster.combat.flee,
                res_cri: monster.combat.res_cri,
                attributes: Default::default(),
                race: monster.template.race,
                element: monster.template.element,
                size: monster.template.size,
                kind: if monster.template.max_hp >= 100_000 {
                    UnitKind::Boss
                } else {
                    UnitKind::Normal
                },
            };
            let (mut damage, result) = strike_damage(
                &attacker,
                hit_skill,
                &defender,
                HitRolls::roll(),
                element_factor(data, hit_skill.element, monster.template.element),
            );
            if let Some(fire) = tower_pets::sarah_fire_hit(&row) {
                damage = damage.saturating_add(
                    strike_damage(
                        &attacker,
                        fire,
                        &defender,
                        HitRolls::roll(),
                        element_factor(data, fire.element, monster.template.element),
                    )
                    .0,
                );
            }
            let damage = if monster.invulnerable {
                0
            } else {
                (damage * (10_000 - monster.tower_taken_ratio) / 10_000).max(0)
            };
            let hp = monster.hp.saturating_sub(damage).max(0);
            if let Some(monster) = self.monsters.get_mut(&monster.uid) {
                monster.hp = hp;
            }
            destinations.push(DamageInfo {
                dst_id: monster.uid,
                damage,
                hit_result: result as i32,
                is_dead: hp == 0,
                ..Default::default()
            });
        }
        self.broadcast_entity_at_instance(
            pet.scene,
            pet.instance_id,
            aoi::Entity::Npc(uid),
            pet.pos,
            0,
            msg_id::SKILL_HIT,
            &SkillHitInfo {
                src_id: uid,
                skill_id: skill.id,
                session_id: cast_id,
                src_element: pet.element,
                dsts: destinations.clone(),
                ..Default::default()
            },
        );
        for destination in &destinations {
            if destination.is_dead {
                self.tower_pet_kill(destination.dst_id, pet.owner_role);
            } else {
                self.add_hatred(destination.dst_id, pet.owner_role, destination.damage, now);
            }
        }
        self.tower_pet_surgery_heal(uid, &row);
    }

    pub(crate) fn pet_stat_sheet(&self, pet: &tower_pets::TowerPetUnit) -> StatSheet {
        let raw = pet.stats.iter().map(|(id, value)| (*id, *value)).collect();
        self.world_data.data().compute_stats(&raw)
    }

    pub(crate) fn recipient_stat_sheet(&self, target: i64, is_pet: bool) -> StatSheet {
        if is_pet {
            self.tower_pets
                .get(&target)
                .map(|pet| self.pet_stat_sheet(pet))
                .unwrap_or_default()
        } else {
            self.sessions
                .values()
                .find_map(|session| {
                    session
                        .role
                        .as_ref()
                        .filter(|role| role.row.id == target)
                        .and_then(|role| self.role_owner.get(&role.row.id))
                        .and_then(|session_id| self.role_sheet(*session_id))
                })
                .unwrap_or_default()
        }
    }

    pub(crate) fn tower_pet_surgery_heal(&mut self, uid: i64, row: &serde_json::Value) {
        let Some(amount) = tower_pets::surgery_heal(
            row,
            self.tower_pets
                .get(&uid)
                .map(|pet| pet.attribute(attr::ATK))
                .unwrap_or(0),
        ) else {
            return;
        };
        let Some(pet) = self.tower_pets.get_mut(&uid) else {
            return;
        };
        let heal = amount.min(pet.max_hp.saturating_sub(pet.hp)).max(0);
        if heal == 0 {
            return;
        }
        pet.hp += heal;
        let scene = pet.scene;
        let instance_id = pet.instance_id;
        let pos = pet.pos;
        let hp = pet.hp;
        self.broadcast_entity_at_instance(
            scene,
            instance_id,
            aoi::Entity::Npc(uid),
            pos,
            0,
            msg_id::AOI_ATTR_CHANGE,
            &AoiAttrChange {
                entity_uuid: uid as u64,
                property: vec![AoIProperty {
                    idx: i64::from(attr::HP),
                    data: hp,
                    base_data: hp,
                }],
                ..Default::default()
            },
        );
    }

    pub(crate) fn tower_pet_kill(&mut self, uid: i64, role_id: i64) {
        let Some(unit) = self.monsters.get(&uid).cloned() else {
            return;
        };
        let instance_id = unit.instance_id;
        if self.raid_trial_unit(instance_id, uid) {
            self.raid_trial_object_killed(instance_id, uid);
        }
        self.pending_kill_rewards.push(PendingKill {
            role: role_id,
            monster_uid: uid,
            npc_id: unit.template.npc_id,
            monster_level: unit.template.level,
            scene_entry: unit.scene,
            mvp: unit.mvp,
        });
        self.kill_monster(uid, self.clock.now_ms());
    }

    pub(crate) fn refresh_tower_pet_stats(&mut self, uid: i64) {
        let data = self.world_data.data().clone();
        let Some(pet) = self.tower_pets.get_mut(&uid) else {
            return;
        };
        let extras = crate::buff_attributes(&data, &pet.buffs);
        let mut stats = pet.base_stats.clone();
        for (id, value) in extras {
            *stats.entry(id as i32).or_default() += value;
        }
        pet.stats = stats;
        pet.max_hp = pet.attribute(attr::MAX_HP).max(1);
        pet.hp = pet.hp.min(pet.max_hp);
        pet.speed_cm = pet.attribute(attr::SPEED).min(i32::MAX as i64) as i32;
    }

    pub(crate) fn publish_tower_pet_buff_added(&self, uid: i64, buff: &ActiveBuff) {
        let Some(pet) = self.tower_pets.get(&uid) else {
            return;
        };
        let info = wire_buff(buff);
        self.broadcast_entity_at_instance(
            pet.scene,
            pet.instance_id,
            aoi::Entity::Npc(uid),
            pet.pos,
            0,
            msg_id::BUFF_UPDATE,
            &BuffUpdateNotify {
                unit_id: uid,
                buffs: vec![info],
                is_view_sync: false,
            },
        );
        self.broadcast_entity_at_instance(
            pet.scene,
            pet.instance_id,
            aoi::Entity::Npc(uid),
            pet.pos,
            0,
            msg_id::AOI_ATTR_CHANGE,
            &AoiAttrChange {
                entity_uuid: uid as u64,
                buff_info: Some(AoIBuffInfo {
                    add_buffs: vec![info],
                    remove_buffs: Vec::new(),
                }),
                ..Default::default()
            },
        );
    }

    pub(crate) fn publish_tower_pet_buff_removed(&self, uid: i64, guids: &[i64]) {
        if guids.is_empty() {
            return;
        }
        let Some(pet) = self.tower_pets.get(&uid) else {
            return;
        };
        self.broadcast_entity_at_instance(
            pet.scene,
            pet.instance_id,
            aoi::Entity::Npc(uid),
            pet.pos,
            0,
            msg_id::BUFF_REMOVE,
            &BuffRemoveNotify {
                unit_id: uid,
                buff_guids: guids.to_vec(),
            },
        );
        self.broadcast_entity_at_instance(
            pet.scene,
            pet.instance_id,
            aoi::Entity::Npc(uid),
            pet.pos,
            0,
            msg_id::AOI_ATTR_CHANGE,
            &AoiAttrChange {
                entity_uuid: uid as u64,
                buff_info: Some(AoIBuffInfo {
                    add_buffs: Vec::new(),
                    remove_buffs: guids.to_vec(),
                }),
                ..Default::default()
            },
        );
    }

    pub(crate) async fn settle_tower_attempt(&mut self, instance_id: i64, won: bool) {
        let Some(attempt) = self.tower_attempts.get(&instance_id).cloned() else {
            return;
        };
        if attempt.settled {
            return;
        }
        let session_id = attempt.session_id;
        if let Some(current) = self.tower_attempts.get_mut(&instance_id) {
            current.settled = true;
        }
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return;
        };
        let raw = self
            .roles
            .load_dungeon_state(role.row.id)
            .await
            .unwrap_or(None);
        let mut state = raw
            .as_deref()
            .map(dungeons::DungeonState::decode)
            .transpose()
            .unwrap_or(None)
            .unwrap_or_default();
        let now = self.clock.now_ms();
        let mut first_pass = None;
        let previous_layer_config_id = state.tower.layer_config_id;
        let mut items = role.items.clone();
        let mut currency = role.currency.clone();
        if won {
            let floor = attempt.floor;
            if !state
                .tower
                .reward_record
                .get(&attempt.layer_config_id)
                .copied()
                .unwrap_or(false)
            {
                if let Some(grants) = dungeon_specials::fixed_award(
                    self.world_data.data(),
                    attempt.first_reward,
                    i64::from(state.play_book.max(101)),
                ) {
                    grant_items(
                        self.world_data.data(),
                        &mut items,
                        &mut currency,
                        &grants
                            .iter()
                            .map(|(entry, count)| (i64::from(*entry), *count))
                            .collect::<Vec<_>>(),
                    );
                    state
                        .tower
                        .reward_record
                        .insert(attempt.layer_config_id, true);
                }
            }
            if floor > state.tower.cleared_floor {
                state.tower.cleared_floor = floor;
                state.tower.last_layer_config_id = state.tower.layer_config_id;
                state.tower.layer_config_id = attempt.layer_config_id;
                state.tower.challenge_time_ms = now as i64;
                state.tower.remain_duration =
                    (attempt.ends_at_ms.saturating_sub(now) / 1000).min(i32::MAX as u64) as i32;
                let first = ClimbTowerFirstPassData {
                    layer: floor,
                    has_first_pass: true,
                    player_id: role.row.id,
                    player_name: role.row.name.clone(),
                    pass_time: now as i64,
                    job: role.row.career,
                    gender: role.row.sex,
                    ..Default::default()
                };
                first_pass = Some((format!("tower-first-pass-{floor}"), first.encode_to_vec()));
            }
        }
        let task_update = match self
            .stage_special_dungeon_tasks(session_id, &state, Some(won))
            .await
        {
            Ok(update) => update,
            Err(error) => {
                warn!(session_id, %error, "tower task staging failed");
                return;
            }
        };
        let encoded = match state.encode() {
            Ok(encoded) => encoded,
            Err(error) => {
                warn!(session_id, %error, "tower state encode failed");
                return;
            }
        };
        if let Err(error) = self
            .roles
            .save_special_dungeon_settlement(
                role.row.id,
                raw,
                encoded,
                task_update
                    .as_ref()
                    .and_then(|(expected, _, _)| expected.clone()),
                task_update.as_ref().map(|(_, _, bytes)| bytes.clone()),
                items.clone(),
                currency.clone(),
                first_pass,
                None,
            )
            .await
        {
            warn!(session_id, %error, "tower settlement save failed");
            return;
        }
        self.apply_special_dungeon_task_update(session_id, task_update);
        if let Some(current) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            current.items = items;
            current.currency = currency;
        }
        let snapshot = state.clone();
        let result = dungeon_specials::tower_end(
            won,
            &attempt,
            &snapshot.tower,
            now as i64,
            previous_layer_config_id,
        );
        self.instance_deadlines.remove(&instance_id);
        self.completed_instances.insert(instance_id);
        self.clear_instance_actors(instance_id);
        self.send_game(session_id, dungeon_specials::TOWER_END, &result);
        self.send_game(
            session_id,
            msg_id::DUNGEON_EVENT,
            &ro3_proto::romsg::DungeonEventNotify {
                dungeon_entry: attempt.scene,
                event_type: ro3_proto::romsg::DungeonEventType::DungeonEventInvokeClientFunc as i32,
                stage_num: 1,
                level_num: 1,
                cli_funcname: "SetCountDown".into(),
                params: vec![ro3_proto::romsg::EventParams {
                    int_params: vec![0],
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        self.send_special_dungeon_syncs(session_id, &snapshot).await;
        self.send_items_sync(session_id).await;
        self.send_base_info_sync(session_id);
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, false);
        self.publish_power(session_id, false).await;
    }

    pub(crate) async fn complete_valhalla_attempt(&mut self, instance_id: i64) {
        let Some(attempt) = self.valhalla_attempts.get(&instance_id).cloned() else {
            return;
        };
        if attempt.settled {
            return;
        }
        let Some(session_id) = self.sessions.iter().find_map(|(session_id, session)| {
            session
                .role
                .as_ref()
                .filter(|role| role.instance_id == instance_id)
                .map(|_| *session_id)
        }) else {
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
        let raw = self
            .roles
            .load_dungeon_state(role.row.id)
            .await
            .unwrap_or(None);
        let mut state = raw
            .as_deref()
            .map(dungeons::DungeonState::decode)
            .transpose()
            .unwrap_or(None)
            .unwrap_or_default();
        let mut items = role.items.clone();
        let mut currency = role.currency.clone();
        if let Some(grants) = dungeon_specials::fixed_award(
            self.world_data.data(),
            attempt.reward_group,
            i64::from(state.play_book.max(101)),
        ) {
            grant_items(
                self.world_data.data(),
                &mut items,
                &mut currency,
                &grants
                    .iter()
                    .map(|(entry, count)| (i64::from(*entry), *count))
                    .collect::<Vec<_>>(),
            );
        }
        state
            .valhalla
            .finished_challenges
            .insert(attempt.challenge_id);
        state.valhalla.latest_challenge_id = attempt.challenge_id;
        state.valhalla.statue_initialized = true;
        let task_update = match self
            .stage_special_dungeon_tasks(session_id, &state, None)
            .await
        {
            Ok(update) => update,
            Err(error) => {
                warn!(session_id, %error, "valhalla task staging failed");
                return;
            }
        };
        let encoded = match state.encode() {
            Ok(encoded) => encoded,
            Err(error) => {
                warn!(session_id, %error, "valhalla state encode failed");
                return;
            }
        };
        if let Err(error) = self
            .roles
            .save_special_dungeon_settlement(
                role.row.id,
                raw,
                encoded,
                task_update
                    .as_ref()
                    .and_then(|(expected, _, _)| expected.clone()),
                task_update.as_ref().map(|(_, _, bytes)| bytes.clone()),
                items.clone(),
                currency.clone(),
                None,
                None,
            )
            .await
        {
            warn!(session_id, %error, "valhalla clear save failed");
            return;
        }
        self.apply_special_dungeon_task_update(session_id, task_update);
        if let Some(current) = self.valhalla_attempts.get_mut(&instance_id) {
            current.settled = true;
        }
        if let Some(current) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            current.items = items;
            current.currency = currency;
        }
        self.completed_instances.insert(instance_id);
        self.clear_instance_actors(instance_id);
        self.send_game(
            session_id,
            msg_id::DUNGEON_RESULT,
            &DungeonResNotify {
                dungeon_entry: attempt.scene,
                res: ro3_proto::romsg::DungeonRes::Success as i32,
                ..Default::default()
            },
        );
        self.send_special_dungeon_syncs(session_id, &state).await;
        self.send_items_sync(session_id).await;
        self.send_base_info_sync(session_id);
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, false);
        self.publish_power(session_id, false).await;
    }

    pub(crate) async fn send_special_dungeon_syncs(
        &mut self,
        session_id: u64,
        state: &dungeons::DungeonState,
    ) {
        let tower_version = self.next_sync_version(session_id, dungeon_specials::TOWER_SYNC);
        let tower = dungeon_specials::tower_proto(&state.tower);
        let tower_pet_ids = ro3_proto::romsg::db_clim_tower_increment::PetIdsFieldIncrement {
            value: Some(
                ro3_proto::romsg::db_clim_tower_increment::pet_ids_field_increment::Value::All(
                    ro3_proto::romsg::db_clim_tower_increment::PetIdsRepeatedOrigin {
                        value: tower.pet_ids.clone(),
                    },
                ),
            ),
        };
        self.send_game(
            session_id,
            dungeon_specials::TOWER_SYNC,
            &ro3_proto::romsg::DbClimTowerIncrement {
                version: tower_version,
                sync_all_mark: true,
                complete_time: Some(tower.complete_time),
                remain_duration: Some(tower.remain_duration),
                is_can_sweep: Some(tower.is_can_sweep),
                pet_ids: Some(tower_pet_ids),
                cur_day: Some(tower.cur_day),
                challenge_time: Some(tower.challenge_time),
                layer_conf_id: Some(tower.layer_conf_id),
                last_layer_conf_id: Some(tower.last_layer_conf_id),
                is_newbee_init: Some(tower.is_newbee_init),
                reward_record: tower.reward_record.into_iter().map(|(id, paid)| (id, ro3_proto::romsg::db_clim_tower_increment::RewardRecordFieldIncrement { value: Some(ro3_proto::romsg::db_clim_tower_increment::reward_record_field_increment::Value::All(paid)) })).collect(),
                server_first_pass_claimed_layer: Some(tower.server_first_pass_claimed_layer),
            },
        );
        let valhalla_version = self.next_sync_version(session_id, dungeon_specials::VALHALLA_SYNC);
        let valhalla = dungeon_specials::valhalla_proto(&state.valhalla);
        self.send_game(
            session_id,
            dungeon_specials::VALHALLA_SYNC,
            &ro3_proto::romsg::DbHeroicSpiritInfoIncrement {
                version: valhalla_version,
                sync_all_mark: true,
                finished_challenge: valhalla.finished_challenge.into_iter().map(|(id, paid)| (id, ro3_proto::romsg::db_heroic_spirit_info_increment::FinishedChallengeFieldIncrement { value: Some(ro3_proto::romsg::db_heroic_spirit_info_increment::finished_challenge_field_increment::Value::All(paid)) })).collect(),
                odin_statue: Some(ro3_proto::romsg::db_heroic_spirit_info_increment::OdinStatueFieldIncrement { value: Some(ro3_proto::romsg::db_heroic_spirit_info_increment::odin_statue_field_increment::Value::All(valhalla.odin_statue.unwrap_or_default())) }),
                latest_challenge_id: Some(valhalla.latest_challenge_id),
            },
        );
        let training_version = self.next_sync_version(session_id, dungeon_specials::TRAINING_SYNC);
        self.send_game(session_id, dungeon_specials::TRAINING_SYNC, &ro3_proto::romsg::DbTrainingGroundInfoIncrement { version: training_version, sync_all_mark: true, max_dps: Some(state.training.max_dps), claimed_award_ids: Some(ro3_proto::romsg::db_training_ground_info_increment::ClaimedAwardIdsFieldIncrement { value: Some(ro3_proto::romsg::db_training_ground_info_increment::claimed_award_ids_field_increment::Value::All(ro3_proto::romsg::db_training_ground_info_increment::ClaimedAwardIdsRepeatedOrigin { value: state.training.claimed_award_ids.iter().copied().collect() })) }), ..Default::default() });
    }

    pub(crate) async fn tower_set_pets(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = SetClimTowerPetsReq::decode(body).map_err(|_| "bad SetClimTowerPetsReq")?;
        let role = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned();
        let Some(role) = role else {
            return Ok(());
        };
        let role_id = role.row.id;
        let raw = self
            .roles
            .load_dungeon_state(role_id)
            .await
            .map_err(|error| error.to_string())?;
        let mut state = raw
            .as_deref()
            .map(dungeons::DungeonState::decode)
            .transpose()
            .map_err(|_| "corrupt dungeon state")?
            .unwrap_or_default();
        let owned = self
            .roles
            .load_pets(role_id)
            .await
            .map_err(|error| error.to_string())?;
        let owned = tower_pets::owned_pets(owned.as_deref());
        let valid = self
            .tower_attempts
            .values()
            .all(|attempt| attempt.session_id != session_id || attempt.settled)
            && tower_pets::formation_code(
                self.world_data.data(),
                &role,
                &owned,
                &req.pets,
                |condition| {
                    condition == 0
                        || function_condition(
                            &FunctionContext {
                                data: self.world_data.data(),
                                role: &role.row,
                                items: &role.items,
                                currency: &role.currency,
                                task_book: role.task_book.as_ref().map(|(book, _)| book),
                                server_start_secs: self.config.server_open_time_secs,
                                now_secs: self.clock.now_secs(),
                            },
                            condition,
                            0,
                        )
                },
            ) == 0;
        if valid {
            state.tower.pet_ids = req.pets.clone();
            self.save_special_dungeon_state(session_id, raw.as_deref(), &state)
                .await?;
        }
        self.send_game(
            session_id,
            dungeon_specials::TOWER_SET_PETS,
            &SetClimTowerPetsRes {
                result: if valid { 0 } else { ERROR_PARAMETER },
                pets: state.tower.pet_ids,
            },
        );
        Ok(())
    }

    pub(crate) async fn tower_start(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let req = ClimTowerStartReq::decode(body).map_err(|_| "bad ClimTowerStartReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        let raw = self
            .roles
            .load_dungeon_state(role.row.id)
            .await
            .map_err(|error| error.to_string())?;
        let mut state = raw
            .as_deref()
            .map(dungeons::DungeonState::decode)
            .transpose()
            .map_err(|_| "corrupt dungeon state")?
            .unwrap_or_default();
        let owned = self
            .roles
            .load_pets(role.row.id)
            .await
            .map_err(|error| error.to_string())?;
        let owned = tower_pets::owned_pets(owned.as_deref());
        let Some(floor) = self
            .world_data
            .data()
            .row("PetFloorConfig", i64::from(req.layer))
            .cloned()
        else {
            self.send_game(
                session_id,
                dungeon_specials::TOWER_START,
                &ClimTowerStartRes {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(());
        };
        let active_attempt = self.tower_attempts.get(&role.instance_id).cloned();
        let current_scene = if active_attempt.is_some() {
            role.scene
        } else {
            0
        };
        let dead_retry = role.dead
            && active_attempt
                .as_ref()
                .is_some_and(|attempt| attempt.settled);
        let continuation = req.is_in_clim_tower
            && active_attempt.as_ref().is_some_and(|attempt| {
                attempt.settled
                    && attempt.session_id == session_id
                    && role.instance_id == attempt.instance_id
                    && current_scene == attempt.scene
            });
        let continuation = continuation
            && active_attempt
                .as_ref()
                .is_some_and(|attempt| attempt.scene == ro3_data::int(&floor, "_iMapID"));
        let busy = self.tower_attempts.values().any(|attempt| {
            attempt.session_id == session_id
                && attempt.instance_id != role.instance_id
                && !attempt.settled
        });
        let play_book = state.play_book.max(101) as i64;
        let books = floor
            .get("_kMultiverseArray")
            .and_then(serde_json::Value::as_array)
            .map(|books| {
                books
                    .iter()
                    .filter_map(serde_json::Value::as_i64)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if !dungeon_specials::fits_play_book(&books, play_book) {
            self.send_game(
                session_id,
                dungeon_specials::TOWER_START,
                &ClimTowerStartRes {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(());
        }
        let scene = ro3_data::int(&floor, "_iMapID");
        let floor_number = ro3_data::int(&floor, "_iFloor");
        let level_ok = i64::from(role.row.level) >= ro3_data::int(&floor, "_iLevelLimit");
        let next_ok = floor_number <= state.tower.cleared_floor + 1;
        let open = self.role_function_open(&role, 89) && self.role_function_open(&role, 5001);
        let map = self.world_data.map(scene);
        let spawns = dungeon_specials::tower_start_plan(self.world_data.data(), &map, &floor);
        let first_reward = dungeon_specials::fixed_award(
            self.world_data.data(),
            ro3_data::int(&floor, "_iFirstReward"),
            play_book,
        );
        let formation = tower_pets::formation_code(
            self.world_data.data(),
            &role,
            &owned,
            &state.tower.pet_ids,
            |condition| {
                condition == 0
                    || function_condition(
                        &FunctionContext {
                            data: self.world_data.data(),
                            role: &role.row,
                            items: &role.items,
                            currency: &role.currency,
                            task_book: role.task_book.as_ref().map(|(book, _)| book),
                            server_start_secs: self.config.server_open_time_secs,
                            now_secs: self.clock.now_secs(),
                        },
                        condition,
                        0,
                    )
            },
        );
        let valid = open
            && level_ok
            && next_ok
            && map.born.is_some()
            && spawns.is_some()
            && first_reward.is_some()
            && formation == 0
            && !busy
            && (!role.dead || dead_retry)
            && (req.is_in_clim_tower == active_attempt.is_some())
            && active_attempt
                .as_ref()
                .is_none_or(|attempt| attempt.settled);
        let valid = valid && (!continuation || ro3_data::int(&floor, "_iMapID") == current_scene);
        self.send_game(
            session_id,
            dungeon_specials::TOWER_START,
            &ClimTowerStartRes {
                result: if valid { 0 } else { ERROR_PARAMETER },
            },
        );
        if !valid {
            return Ok(());
        }
        if dead_retry {
            self.revive_role_in_place(session_id);
        }
        let instance_id = if continuation {
            role.instance_id
        } else {
            let instance_id = self
                .roles
                .allocate_instance_id()
                .await
                .map_err(|error| error.to_string())?;
            self.next_instance_id = self.next_instance_id.max(instance_id);
            instance_id
        };
        let now = self.clock.now_ms();
        let limit = ro3_data::int(&floor, "_iTimeLimit").clamp(1, i64::from(i32::MAX)) as u64;
        let (hp_ratio, damage_ratio) = dungeon_specials::tower_difficulty(
            &floor,
            if continuation {
                0
            } else {
                state.tower.challenge_time_ms
            },
            now,
        );
        let power = role
            .power
            .current
            .normal_power
            .saturating_add(role.power.current.season_power);
        let (suppression_buff, suppression_dealt, suppression_taken) =
            dungeon_specials::tower_suppression(self.world_data.data(), &floor, power, hp_ratio);
        let (Some(spawns), Some(position)) = (spawns, map.born) else {
            return Ok(());
        };
        let attempt = dungeon_specials::TowerAttempt {
            instance_id,
            layer_config_id: i64::from(req.layer),
            floor: floor_number,
            scene,
            started_at_ms: now,
            ends_at_ms: now.saturating_add(limit * 1000),
            spawned: 0,
            killed: BTreeSet::new(),
            settled: false,
            session_id,
            loaded: false,
            spawns,
            hp_ratio,
            damage_ratio,
            suppression_taken,
            suppression_dealt,
            suppression_buff,
            first_reward: ro3_data::int(&floor, "_iFirstReward"),
            next_spawn_ms: now,
            floor_json: floor,
            dead_pet_ids: BTreeSet::new(),
            pet_ids: state.tower.pet_ids.clone(),
            owned_pets: owned,
        };
        self.instance_started_ms.insert(instance_id, now);
        self.instance_deadlines
            .insert(instance_id, attempt.ends_at_ms);
        self.instance_init.insert(
            instance_id,
            ro3_proto::romsg::MultiDungeonInitData {
                multi_dungeon_id: 0,
                mark_id: 0,
                dungeon_id: instance_id,
                ..Default::default()
            },
        );
        self.tower_attempts.insert(instance_id, attempt);
        if continuation {
            self.clear_instance_actors(instance_id);
            self.send_game(
                session_id,
                msg_id::DUNGEON_RESET,
                &ro3_proto::romsg::DungeonResetNtf::default(),
            );
            self.teleport_in_map(session_id, position);
            self.initialize_special_dungeon_instance(instance_id).await;
        } else {
            self.cross_map_travel(session_id, scene, position, instance_id);
        }
        if let Some(return_position) =
            state
                .return_position
                .clone()
                .or(Some(dungeons::DungeonReturnPosition {
                    scene: role.row.scene_entry,
                    x: role.pos[0],
                    y: role.pos[1],
                    z: role.pos[2],
                    face: role.face,
                }))
        {
            state.return_position = Some(return_position);
            if state.tower.challenge_time_ms == 0 {
                state.tower.challenge_time_ms = now as i64;
            }
            let encoded = state.encode().map_err(|error| error.to_string())?;
            if let Err(error) = self
                .roles
                .save_dungeon_state(role.row.id, raw, encoded)
                .await
            {
                warn!(session_id, %error, "tower return position save failed");
            }
        }
        Ok(())
    }

    pub(crate) async fn tower_first_pass(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = QueryClimbTowerFirstPassRangeReq::decode(body)
            .map_err(|_| "bad QueryClimbTowerFirstPassRangeReq")?;
        let saved = self
            .roles
            .db()
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT key, value FROM server_state WHERE key LIKE 'tower-first-pass-%'",
                )?;
                let rows = statement.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                Ok(rows.collect::<Result<Vec<_>, _>>()?)
            })
            .await
            .map_err(|error| error.to_string())?;
        let mut response = QueryClimbTowerFirstPassRangeResp {
            result: 0,
            ..Default::default()
        };
        for floor in self
            .world_data
            .data()
            .table("PetFloorConfig")
            .values()
            .filter(|row| {
                let floor = ro3_data::int(row, "_iFloor");
                floor >= req.min_layer && floor <= req.max_layer
            })
        {
            let number = ro3_data::int(floor, "_iFloor");
            let key = format!("tower-first-pass-{number}");
            let record = saved
                .iter()
                .find(|(saved, _)| saved == &key)
                .and_then(|(_, bytes)| {
                    use prost::Message;
                    ClimbTowerFirstPassData::decode(bytes.as_bytes()).ok()
                });
            response
                .results
                .push(record.unwrap_or(ClimbTowerFirstPassData {
                    layer: number,
                    has_first_pass: false,
                    ..Default::default()
                }));
        }
        self.send_game(session_id, dungeon_specials::TOWER_FIRST_PASS, &response);
        Ok(())
    }

    pub(crate) async fn tower_claim_first_pass(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let _ = ClimbTowerClaimFirstPassRewardReq::decode(body)
            .map_err(|_| "bad ClimbTowerClaimFirstPassRewardReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let raw = self
            .roles
            .load_dungeon_state(role.row.id)
            .await
            .map_err(|error| error.to_string())?;
        let mut state = raw
            .as_deref()
            .map(dungeons::DungeonState::decode)
            .transpose()
            .map_err(|_| "corrupt dungeon state")?
            .unwrap_or_default();
        let records = self
            .roles
            .db()
            .read(move |conn| {
                let mut statement = conn
                    .prepare("SELECT key FROM server_state WHERE key LIKE 'tower-first-pass-%'")?;
                let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
                Ok(rows.collect::<Result<Vec<_>, _>>()?)
            })
            .await
            .map_err(|error| error.to_string())?;
        let mut claimed = state.tower.first_pass_claimed_floor;
        let mut floors = self
            .world_data
            .data()
            .table("PetFloorConfig")
            .values()
            .collect::<Vec<_>>();
        floors.sort_by_key(|floor| ro3_data::int(floor, "_iFloor"));
        let mut grants = Vec::new();
        for floor in floors {
            let number = ro3_data::int(floor, "_iFloor");
            if number <= claimed {
                continue;
            }
            if !records.contains(&format!("tower-first-pass-{number}")) {
                break;
            }
            claimed = number;
            let Some(rows) = dungeon_specials::fixed_award(
                self.world_data.data(),
                ro3_data::int(floor, "_iServerFirstReward"),
                i64::from(state.play_book.max(101)),
            ) else {
                continue;
            };
            grants.extend(rows);
        }
        let changed = claimed != state.tower.first_pass_claimed_floor;
        if changed {
            let role = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .cloned();
            let Some(role) = role else { return Ok(()) };
            let mut items = role.items.clone();
            let mut currency = role.currency.clone();
            grant_items(
                self.world_data.data(),
                &mut items,
                &mut currency,
                &grants
                    .iter()
                    .map(|(entry, count)| (i64::from(*entry), *count))
                    .collect::<Vec<_>>(),
            );
            state.tower.first_pass_claimed_floor = claimed;
            let encoded = match state.encode() {
                Ok(encoded) => encoded,
                Err(error) => {
                    warn!(session_id, %error, "tower first pass encode failed");
                    return Ok(());
                }
            };
            if let Err(error) = self
                .roles
                .save_special_dungeon_settlement(
                    role.row.id,
                    raw,
                    encoded,
                    None,
                    None,
                    items.clone(),
                    currency.clone(),
                    None,
                    None,
                )
                .await
            {
                warn!(session_id, %error, "tower first pass claim save failed");
                return Ok(());
            }
            if let Some(current) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                current.items = items;
                current.currency = currency;
            }
            self.send_items_sync(session_id).await;
        }
        self.send_game(
            session_id,
            dungeon_specials::TOWER_CLAIM_FIRST_PASS,
            &ClimbTowerClaimFirstPassRewardRes {
                result: if changed { 0 } else { ERROR_PARAMETER },
                claimed_up_to_layer: claimed,
            },
        );
        Ok(())
    }

    pub(crate) async fn valhalla_challenge(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = ro3_proto::romsg::HeroicSpiritChallengeReq::decode(body)
            .map_err(|_| "bad HeroicSpiritChallengeReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let raw = self
            .roles
            .load_dungeon_state(role.row.id)
            .await
            .map_err(|error| error.to_string())?;
        let mut state = raw
            .as_deref()
            .map(dungeons::DungeonState::decode)
            .transpose()
            .map_err(|_| "corrupt dungeon state")?
            .unwrap_or_default();
        let data = self.world_data.data();
        let layer = data.row("HeroicSpiritLayerConfig", req.challenge_id);
        let previous = layer.map_or(0, |row| ro3_data::int(row, "_iPreLayer"));
        let level_ok = layer
            .is_some_and(|row| i64::from(role.row.level) >= ro3_data::int(row, "_iLevelLimit"));
        let valid = self.role_function_open(role, 96)
            && level_ok
            && !state
                .valhalla
                .finished_challenges
                .contains(&req.challenge_id)
            && (previous == 0 || state.valhalla.finished_challenges.contains(&previous));
        self.send_game(
            session_id,
            dungeon_specials::VALHALLA_CHALLENGE,
            &ro3_proto::romsg::HeroicSpiritChallengeRes {
                err: i64::from(if valid { 0 } else { ERROR_PARAMETER }),
            },
        );
        if !valid {
            return Ok(());
        }
        let Some(layer) = layer else {
            return Ok(());
        };
        let scene = dungeon_specials::valhalla_scene(layer);
        let config = data.row("DungeonConfig", scene);
        if config.is_none_or(|row| ro3_data::int(row, "_iGamePlayType") != 23) {
            self.send_game(
                session_id,
                dungeon_specials::VALHALLA_CHALLENGE,
                &ro3_proto::romsg::HeroicSpiritChallengeRes {
                    err: i64::from(ERROR_PARAMETER),
                },
            );
            return Ok(());
        }
        let instance_id = self
            .roles
            .allocate_instance_id()
            .await
            .map_err(|error| error.to_string())?;
        self.next_instance_id = self.next_instance_id.max(instance_id);
        let now = self.clock.now_ms();
        self.instance_started_ms.insert(instance_id, now);
        let Some(point) = self.world_data.map(scene).born else {
            self.send_game(
                session_id,
                dungeon_specials::VALHALLA_CHALLENGE,
                &ro3_proto::romsg::HeroicSpiritChallengeRes {
                    err: i64::from(ERROR_PARAMETER),
                },
            );
            return Ok(());
        };
        let boss_id = layer
            .get("_kMonsterPreview")
            .and_then(serde_json::Value::as_array)
            .and_then(|npcs| npcs.first())
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        let map = self.world_data.map(scene);
        let spawns = dungeon_specials::valhalla_boss_point(&map)
            .into_iter()
            .collect::<Vec<_>>();
        let valid_boss = boss_id > 0
            && ro3_data::MonsterTemplate::resolve(self.world_data.data(), boss_id as i32).is_some()
            && !spawns.is_empty();
        if !valid_boss {
            self.send_game(
                session_id,
                dungeon_specials::VALHALLA_CHALLENGE,
                &ro3_proto::romsg::HeroicSpiritChallengeRes {
                    err: i64::from(ERROR_PARAMETER),
                },
            );
            return Ok(());
        }
        let limit = config
            .map(|config| ro3_data::int(config, "_iLimitTime"))
            .unwrap_or(3_600)
            .max(1);
        self.instance_deadlines
            .insert(instance_id, now.saturating_add(limit as u64 * 1000));
        state.valhalla.latest_challenge_id = req.challenge_id;
        self.save_special_dungeon_state(session_id, raw.as_deref(), &state)
            .await?;
        self.valhalla_attempts.insert(
            instance_id,
            dungeon_specials::ValhallaAttempt {
                challenge_id: req.challenge_id,
                scene,
                boss_id: boss_id as i32,
                point: spawns[0],
                reward_group: ro3_data::int(layer, "_iPassReward"),
                settled: false,
            },
        );
        self.instance_init.insert(
            instance_id,
            ro3_proto::romsg::MultiDungeonInitData {
                multi_dungeon_id: 0,
                mark_id: 0,
                dungeon_id: instance_id,
                ..Default::default()
            },
        );
        self.cross_map_travel(session_id, scene, point, instance_id);
        Ok(())
    }

    pub(crate) async fn valhalla_pray(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = ro3_proto::romsg::HeroicSpiritPrayReq::decode(body)
            .map_err(|_| "bad HeroicSpiritPrayReq")?;
        let req_count = req.count;
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id);
        let Some(role_id) = role_id else {
            return Ok(());
        };
        let raw = self
            .roles
            .load_dungeon_state(role_id)
            .await
            .map_err(|error| error.to_string())?;
        let mut state = raw
            .as_deref()
            .map(dungeons::DungeonState::decode)
            .transpose()
            .map_err(|_| "corrupt dungeon state")?
            .unwrap_or_default();
        let Some((coin, required)) =
            dungeon_specials::prayer_cost(self.world_data.data(), &state.valhalla)
        else {
            self.send_game(
                session_id,
                dungeon_specials::VALHALLA_PRAY,
                &ro3_proto::romsg::HeroicSpiritPrayRes {
                    err: i64::from(ERROR_PARAMETER),
                },
            );
            return Ok(());
        };
        let coins = if req_count == 0 { required } else { req_count };
        if coins <= 0 {
            self.send_game(
                session_id,
                dungeon_specials::VALHALLA_PRAY,
                &ro3_proto::romsg::HeroicSpiritPrayRes {
                    err: i64::from(ERROR_PARAMETER),
                },
            );
            return Ok(());
        }
        let Some(mut next) =
            dungeon_specials::prayer(&state.valhalla, self.world_data.data(), coins)
        else {
            self.send_game(
                session_id,
                dungeon_specials::VALHALLA_PRAY,
                &ro3_proto::romsg::HeroicSpiritPrayRes {
                    err: i64::from(ERROR_PARAMETER),
                },
            );
            return Ok(());
        };
        let balance = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .and_then(|role| role.currency.iter().find(|(entry, _)| *entry == coin))
            .map_or(0, |(_, amount)| *amount);
        if balance < coins {
            self.send_game(
                session_id,
                dungeon_specials::VALHALLA_PRAY,
                &ro3_proto::romsg::HeroicSpiritPrayRes {
                    err: i64::from(ERROR_ITEMS_SHORT),
                },
            );
            return Ok(());
        }
        next.statue_initialized = true;
        state.valhalla = next;
        let currency = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                let mut currency = role.currency.clone();
                if let Some((_, amount)) = currency.iter_mut().find(|(entry, _)| *entry == coin) {
                    *amount = amount.saturating_sub(coins);
                }
                currency
            })
            .unwrap_or_default();
        let items = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.items.clone())
            .unwrap_or_default();
        let encoded = match state.encode() {
            Ok(encoded) => encoded,
            Err(error) => {
                warn!(session_id, %error, "valhalla prayer encode failed");
                return Ok(());
            }
        };
        if let Err(error) = self
            .roles
            .save_special_dungeon_settlement(
                role_id,
                raw,
                encoded,
                None,
                None,
                items,
                currency.clone(),
                None,
                None,
            )
            .await
        {
            warn!(session_id, %error, "valhalla prayer save failed");
            return Ok(());
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.currency = currency;
        }
        self.send_game(
            session_id,
            dungeon_specials::VALHALLA_PRAY,
            &ro3_proto::romsg::HeroicSpiritPrayRes { err: 0 },
        );
        self.send_special_dungeon_syncs(session_id, &state).await;
        Ok(())
    }

    pub(crate) async fn training_mode(
        &mut self,
        session_id: u64,
        body: &[u8],
        challenge: bool,
    ) -> Result<(), String> {
        let _ = body;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        let gate = dungeon_specials::training_gate(
            self.world_data.data(),
            self.config.server_open_time_secs,
            self.clock.now_secs() as i64,
            |condition| {
                condition == 0
                    || function_condition(
                        &FunctionContext {
                            data: self.world_data.data(),
                            role: &role.row,
                            items: &role.items,
                            currency: &role.currency,
                            task_book: role.task_book.as_ref().map(|(book, _)| book),
                            server_start_secs: self.config.server_open_time_secs,
                            now_secs: self.clock.now_secs(),
                        },
                        condition,
                        0,
                    )
            },
        );
        let mut result = gate;
        if result == 0
            && (!self.training_attempts.contains_key(&session_id)
                || role.scene_loading
                || role.dead)
        {
            result = ERROR_SCENE_MISSING;
        }
        if result == 0
            && (role.dead
                || role.scene_loading
                || (role.instance_id != 0 && !self.training_attempts.contains_key(&session_id)))
        {
            result = ERROR_SCENE_MISSING;
        }
        if result != 0 {
            let result = i64::from(result);
            if challenge {
                self.send_game(
                    session_id,
                    dungeon_specials::TRAINING_MODE,
                    &ro3_proto::romsg::TrainingChallengeModeResp { result },
                );
            } else {
                self.send_game(
                    session_id,
                    dungeon_specials::TRAINING_EXIT,
                    &ro3_proto::romsg::TrainingExitChallengeModeResp { result },
                );
            }
            return Ok(());
        }
        let scene = if challenge { 2100011 } else { 2100009 };
        let instance_id = self
            .roles
            .allocate_instance_id()
            .await
            .map_err(|error| error.to_string())?;
        self.next_instance_id = self.next_instance_id.max(instance_id);
        let attempt = dungeon_specials::TrainingAttempt {
            instance_id,
            dummy_uid: 0,
            challenge,
            race: 2,
            element: 1,
            size: 2,
            running: false,
            begin_ms: 0,
            end_ms: 0,
            damage: 0,
            settled: false,
            finishing: false,
        };
        self.training_attempts.insert(session_id, attempt);
        let Some(point) = self.world_data.map(scene).born else {
            return Ok(());
        };
        self.cross_map_travel(session_id, scene, point, instance_id);
        if challenge {
            self.send_game(
                session_id,
                dungeon_specials::TRAINING_MODE,
                &ro3_proto::romsg::TrainingChallengeModeResp { result: 0 },
            );
        } else {
            self.send_game(
                session_id,
                dungeon_specials::TRAINING_EXIT,
                &ro3_proto::romsg::TrainingExitChallengeModeResp { result: 0 },
            );
        }
        Ok(())
    }

    pub(crate) async fn training_update(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = ro3_proto::romsg::TrainingUpdateWoodNpcAttrReq::decode(body)
            .map_err(|_| "bad TrainingUpdateWoodNpcAttrReq")?;
        let role = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned();
        let gate = role
            .as_ref()
            .map_or(crate::activities::ERROR_UNAVAILABLE, |role| {
                dungeon_specials::training_gate(
                    self.world_data.data(),
                    self.config.server_open_time_secs,
                    self.clock.now_secs() as i64,
                    |condition| {
                        condition == 0
                            || function_condition(
                                &FunctionContext {
                                    data: self.world_data.data(),
                                    role: &role.row,
                                    items: &role.items,
                                    currency: &role.currency,
                                    task_book: role.task_book.as_ref().map(|(book, _)| book),
                                    server_start_secs: self.config.server_open_time_secs,
                                    now_secs: self.clock.now_secs(),
                                },
                                condition,
                                0,
                            )
                    },
                )
            });
        let active = role.as_ref().is_some_and(|role| {
            matches!(role.scene, 2100009..=2100011)
                && !role.scene_loading
                && !role.dead
                && self
                    .training_attempts
                    .get(&session_id)
                    .is_some_and(|attempt| {
                        !attempt.challenge && attempt.instance_id == role.instance_id
                    })
        });
        let valid = (1..=12).contains(&req.race)
            && (1..=10).contains(&req.element)
            && (1..=3).contains(&req.body_type)
            && gate == 0
            && active;
        if valid {
            let attempt = self.training_attempts.get(&session_id).cloned();
            if let Some(attempt) = attempt {
                let session = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                    .map(|role| role.scene)
                    .unwrap_or(0);
                let map = self.world_data.map(session);
                let point = map
                    .scene_groups
                    .get(&16)
                    .or_else(|| map.scene_groups.get(&25))
                    .and_then(|points| points.first())
                    .and_then(|point| map.points.get(point))
                    .copied()
                    .or(map.born);
                let Some(point) = point else {
                    self.send_game(
                        session_id,
                        dungeon_specials::TRAINING_UPDATE,
                        &ro3_proto::romsg::TrainingUpdateWoodNpcAttrResp {
                            result: i64::from(ERROR_SCENE_MISSING),
                        },
                    );
                    return Ok(());
                };
                let npc = 3500000;
                let Some(mut template) = self.monster_template(npc) else {
                    self.send_game(
                        session_id,
                        dungeon_specials::TRAINING_UPDATE,
                        &ro3_proto::romsg::TrainingUpdateWoodNpcAttrResp {
                            result: i64::from(ERROR_SCENE_MISSING),
                        },
                    );
                    return Ok(());
                };
                template.speed_cm = 0;
                template.attack_range = 0.0;
                template.aggressive = false;
                template.roam_distance = 0.0;
                template.race = req.race;
                template.element = req.element;
                template.size = req.body_type;
                if attempt.dummy_uid != 0 {
                    let uid = attempt.dummy_uid;
                    let unit = self.monsters.get(&uid).cloned();
                    if let Some(unit) = unit {
                        self.broadcast_entity_at_instance(
                            unit.scene,
                            unit.instance_id,
                            aoi::Entity::Monster(uid),
                            unit.pos,
                            0,
                            msg_id::SYNC_AOI_VIEW,
                            &scripted::actor_aoi_leave_data(vec![uid as u64]),
                        );
                    }
                    if let Some(unit) = self.monsters.remove(&uid) {
                        if let Some(units) = self.instance_monsters.get_mut(&unit.instance_id) {
                            units.remove(&uid);
                        }
                    }
                }
                let monster = self.spawn_monster(
                    session,
                    attempt.instance_id,
                    template,
                    ro3_data::SpawnPoint {
                        id: 0,
                        x: point.x,
                        y: point.y,
                        z: point.z,
                        face: point.face,
                        config_id: npc,
                    },
                    -1,
                    0,
                );
                let uid = monster.uid;
                if let Some(unit) = self.monsters.get_mut(&uid) {
                    unit.scripted_idle = true;
                    unit.training_dummy = true;
                }
                if let Some(next) = self.training_attempts.get_mut(&session_id) {
                    next.dummy_uid = uid;
                    next.race = req.race;
                    next.element = req.element;
                    next.size = req.body_type;
                }
                self.sync_all_aoi();
            }
        }
        self.send_game(
            session_id,
            dungeon_specials::TRAINING_UPDATE,
            &ro3_proto::romsg::TrainingUpdateWoodNpcAttrResp {
                result: i64::from(if valid { 0 } else { ERROR_PARAMETER }),
            },
        );
        Ok(())
    }

    pub(crate) async fn training_reconnect(
        &mut self,
        session_id: u64,
        challenge: bool,
    ) -> Result<(), String> {
        let attempt = self.training_attempts.get(&session_id);
        if challenge {
            self.send_game(
                session_id,
                dungeon_specials::TRAINING_CHALLENGE_RECONNECT,
                &ro3_proto::romsg::TrainingChallengeReconnectRes {
                    end_time: attempt
                        .filter(|attempt| attempt.running)
                        .map_or(0, |attempt| attempt.end_ms as i64),
                    total_damage: attempt.map_or(0, |attempt| attempt.damage),
                },
            );
        } else {
            self.send_game(
                session_id,
                dungeon_specials::TRAINING_RECONNECT,
                &ro3_proto::romsg::TrainingReconnectRes {
                    race: attempt.map_or(2, |attempt| attempt.race as i64),
                    ele: attempt.map_or(1, |attempt| attempt.element as i64),
                    body: attempt.map_or(2, |attempt| attempt.size as i64),
                    is_challenge: i64::from(attempt.is_some_and(|attempt| attempt.challenge)),
                },
            );
        }
        Ok(())
    }

    pub(crate) async fn training_client_event(&mut self, session_id: u64, body: &[u8]) -> bool {
        let Ok(req) = ro3_proto::romsg::ClientDungeonEvent::decode(body) else {
            return false;
        };
        if !matches!(
            req.str_cmd.as_str(),
            "OnPileChallengeStart" | "OnPileChallengeReset" | "OnPileChallengeEnterOrExit"
        ) {
            return false;
        }
        let role = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned();
        let allowed = role.as_ref().is_some_and(|role| {
            !role.dead
                && !role.scene_loading
                && self
                    .training_attempts
                    .get(&session_id)
                    .is_some_and(|attempt| {
                        attempt.challenge && attempt.instance_id == role.instance_id
                    })
                && dungeon_specials::training_gate(
                    self.world_data.data(),
                    self.config.server_open_time_secs,
                    self.clock.now_secs() as i64,
                    |condition| {
                        condition == 0
                            || function_condition(
                                &FunctionContext {
                                    data: self.world_data.data(),
                                    role: &role.row,
                                    items: &role.items,
                                    currency: &role.currency,
                                    task_book: role.task_book.as_ref().map(|(book, _)| book),
                                    server_start_secs: self.config.server_open_time_secs,
                                    now_secs: self.clock.now_secs(),
                                },
                                condition,
                                0,
                            )
                    },
                ) == 0
        });
        if allowed && req.str_cmd == "OnPileChallengeStart" {
            let now = self.clock.now_ms();
            let scene = role.as_ref().map(|role| role.scene);
            let started = if let Some(attempt) = self.training_attempts.get_mut(&session_id) {
                if attempt.challenge && !attempt.running {
                    let duration = dungeon_specials::training_duration(self.world_data.data());
                    attempt.running = true;
                    attempt.damage = 0;
                    attempt.begin_ms = now.saturating_add(dungeon_specials::TRAINING_COUNTDOWN_MS);
                    attempt.end_ms = attempt.begin_ms.saturating_add(duration as u64 * 1000);
                    attempt.settled = false;
                    Some(attempt.instance_id)
                } else {
                    None
                }
            } else {
                None
            };
            if let (Some(scene), Some(instance_id)) = (scene, started) {
                if let Some(base) = self.training_base_info(scene, instance_id) {
                    self.send_game(session_id, msg_id::DUNGEON_BASE_INFO, &base);
                }
            }
        } else if allowed && req.str_cmd == "OnPileChallengeReset" {
            if let Some(role) = role {
                self.reset_training_attempt(session_id, role.scene, role.instance_id)
                    .await;
            }
        }
        self.send_game(
            session_id,
            msg_id::DUNGEON_CLIENT_EVENT,
            &ro3_proto::romsg::NullArg::default(),
        );
        true
    }

    pub(crate) async fn tick_training_attempts(&mut self, now: u64) {
        let session_ids = self
            .training_attempts
            .iter()
            .filter_map(|(session_id, attempt)| {
                (attempt.running && !attempt.settled).then_some(*session_id)
            })
            .collect::<Vec<_>>();
        for session_id in session_ids {
            let Some(attempt) = self
                .training_attempts
                .get(&session_id)
                .filter(|attempt| attempt.running && now >= attempt.end_ms)
                .cloned()
            else {
                continue;
            };
            let scene = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .map(|role| role.scene)
                .unwrap_or(0);
            let duration = dungeon_specials::training_duration(self.world_data.data());
            let dps = dungeon_specials::training_dps(attempt.damage, duration);
            self.finish_training(session_id, scene, dps, attempt.damage)
                .await;
        }
    }

    pub(crate) async fn finish_training(
        &mut self,
        session_id: u64,
        scene: i64,
        dps: i64,
        damage: i64,
    ) {
        let Some(attempt) = self.training_attempts.get(&session_id).cloned() else {
            return;
        };
        if !attempt.running
            || attempt.settled
            || attempt.finishing
            || self.clock.now_ms() < attempt.end_ms
        {
            return;
        }
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return;
        };
        if role.scene_loading
            || role.dead
            || role.instance_id != attempt.instance_id
            || !matches!(scene, 2100009..=2100011)
        {
            return;
        }
        let (raw, training_raw) = tokio::join!(
            self.roles.load_dungeon_state(role.row.id),
            self.roles.load_training_state(role.row.id)
        );
        let raw = match raw {
            Ok(raw) => raw,
            Err(error) => {
                warn!(session_id, role = role.row.id, %error, "training dungeon state load failed");
                return;
            }
        };
        let training_raw = match training_raw {
            Ok(raw) => raw,
            Err(error) => {
                warn!(session_id, role = role.row.id, %error, "training result load failed");
                return;
            }
        };
        let challenge_mode = attempt.challenge;
        let challenge = challenge_mode && !attempt.settled;
        let mut state = raw
            .as_deref()
            .map(dungeons::DungeonState::decode)
            .transpose()
            .unwrap_or(None)
            .unwrap_or_default();
        state.training.max_dps = state.training.max_dps.max(dps);
        state.training.claimed_award_ids = training_raw
            .as_deref()
            .map(ro3_proto::romsg::DbTrainingGroundInfo::decode)
            .transpose()
            .unwrap_or(None)
            .map(|saved| saved.claimed_award_ids.into_iter().collect::<BTreeSet<_>>())
            .unwrap_or_default()
            .union(&state.training.claimed_award_ids)
            .copied()
            .collect();
        let encoded = match state.encode() {
            Ok(encoded) => encoded,
            Err(error) => {
                warn!(session_id, role = role.row.id, %error, "training state encode failed");
                return;
            }
        };
        let training = ro3_proto::romsg::DbTrainingGroundInfo {
            max_dps: state.training.max_dps,
            claimed_award_ids: state.training.claimed_award_ids.iter().copied().collect(),
            ..Default::default()
        };
        let (mut task_book, expected_task_book) =
            if challenge && self.world_data.data().has_table("TaskConfig") {
                match crate::tasks::load_task_book(self, role.row.id).await {
                    Ok((book, expected)) => (Some(book), expected),
                    Err(error) => {
                        warn!(session_id, role = role.row.id, %error, "training task load failed");
                        return;
                    }
                }
            } else {
                (None, None)
            };
        let mut task_update = None;
        if let Some(book) = task_book.as_mut() {
            if !crate::tasks::advance_training_challenge(book, &self.task_index.defs).is_empty() {
                task_update = Some((expected_task_book, book.clone(), book.encode_to_vec()));
            }
        }
        if let Some(attempt) = self.training_attempts.get_mut(&session_id) {
            if challenge {
                attempt.settled = true;
            }
            attempt.finishing = true;
        }
        if let Err(error) = self
            .roles
            .save_special_dungeon_settlement(
                role.row.id,
                raw,
                encoded,
                task_update
                    .as_ref()
                    .and_then(|(expected, _, _)| expected.clone()),
                task_update.as_ref().map(|(_, _, bytes)| bytes.clone()),
                role.items.clone(),
                role.currency.clone(),
                None,
                challenge_mode.then(|| (training_raw, training.encode_to_vec())),
            )
            .await
        {
            warn!(session_id, role = role.row.id, %error, "training result save failed");
            if let Some(attempt) = self.training_attempts.get_mut(&session_id) {
                if challenge {
                    attempt.settled = false;
                }
                attempt.finishing = false;
            }
            return;
        }
        if let Some(attempt) = self.training_attempts.get_mut(&session_id) {
            attempt.finishing = false;
            attempt.running = false;
        }
        if let Some((_, book, bytes)) = task_update {
            self.store_task(session_id, book, Some(bytes));
            self.request_task_settle(session_id);
        }
        self.send_game(
            session_id,
            msg_id::DUNGEON_RESULT,
            &DungeonResNotify {
                dungeon_entry: scene,
                res: ro3_proto::romsg::DungeonRes::Success as i32,
                data: Some(ro3_proto::romsg::DungeonResData {
                    data: Some(
                        ro3_proto::romsg::dungeon_res_data::Data::TrainingGroundData(
                            ro3_proto::romsg::TrainingGroundResData {
                                max_dps: dps,
                                sum_damage: damage,
                            },
                        ),
                    ),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        self.send_special_dungeon_syncs(session_id, &state).await;
        if let Some(base) = self.training_base_info(scene, role.instance_id) {
            self.send_game(session_id, msg_id::DUNGEON_BASE_INFO, &base);
        }
    }

    pub(crate) async fn training_reset(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let _ = body;
        let role = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned();
        let valid = role.as_ref().is_some_and(|role| {
            !role.scene_loading
                && self
                    .training_attempts
                    .get(&session_id)
                    .is_some_and(|attempt| {
                        attempt.challenge && attempt.instance_id == role.instance_id
                    })
        });
        if valid {
            let (scene, instance_id) = role.map_or((0, 0), |role| (role.scene, role.instance_id));
            self.reset_training_attempt(session_id, scene, instance_id)
                .await;
        }
        self.send_game(
            session_id,
            dungeon_specials::TRAINING_RESET,
            &ro3_proto::romsg::TrainingChallengeResetRes {
                result: i64::from(if valid { 0 } else { ERROR_SCENE_MISSING }),
            },
        );
        Ok(())
    }

    pub(crate) async fn reset_training_attempt(
        &mut self,
        session_id: u64,
        scene: i64,
        instance_id: i64,
    ) {
        if let Some(attempt) = self.training_attempts.get_mut(&session_id) {
            attempt.running = false;
            attempt.damage = 0;
            attempt.begin_ms = 0;
            attempt.end_ms = 0;
            attempt.settled = false;
            attempt.finishing = false;
        }
        let monster_ids = self
            .instance_monsters
            .get(&instance_id)
            .map(|units| units.iter().copied().collect::<Vec<_>>())
            .unwrap_or_default();
        for uid in monster_ids {
            self.monsters.remove(&uid);
        }
        self.instance_monsters.remove(&instance_id);
        if let Some(attempt) = self.training_attempts.get_mut(&session_id) {
            attempt.dummy_uid = 0;
        }
        self.initialize_special_dungeon_instance(instance_id).await;
        if let Some(base) = self.training_base_info(scene, instance_id) {
            self.send_game(session_id, msg_id::DUNGEON_BASE_INFO, &base);
        }
    }

    pub(crate) fn record_training_damage(&mut self, instance_id: i64, dummy_uid: i64, damage: i64) {
        let now = self.clock.now_ms();
        for attempt in self.training_attempts.values_mut() {
            if attempt.instance_id == instance_id
                && attempt.dummy_uid == dummy_uid
                && attempt.running
                && now >= attempt.begin_ms
                && now < attempt.end_ms
            {
                attempt.damage = attempt.damage.saturating_add(damage);
            }
        }
    }

    pub(crate) async fn training_aim_award(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = ro3_proto::romsg::TrainingAimAwardReq::decode(body)
            .map_err(|_| "bad TrainingAimAwardReq")?;
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id);
        let Some(role_id) = role_id else {
            return Ok(());
        };
        let (raw, training_raw) = tokio::join!(
            self.roles.load_dungeon_state(role_id),
            self.roles.load_training_state(role_id)
        );
        let raw = raw.map_err(|error| error.to_string())?;
        let training_raw = training_raw.map_err(|error| error.to_string())?;
        let mut state = raw
            .as_deref()
            .map(dungeons::DungeonState::decode)
            .transpose()
            .map_err(|_| "corrupt dungeon state")?
            .unwrap_or_default();
        if let Some(bytes) = training_raw.as_deref() {
            let saved = ro3_proto::romsg::DbTrainingGroundInfo::decode(bytes)
                .map_err(|_| "corrupt training state")?;
            state.training.max_dps = state.training.max_dps.max(saved.max_dps);
            state
                .training
                .claimed_award_ids
                .extend(saved.claimed_award_ids);
        }
        let valid = !req.aim_award_ids.is_empty()
            && req
                .aim_award_ids
                .iter()
                .copied()
                .collect::<std::collections::HashSet<_>>()
                .len()
                == req.aim_award_ids.len()
            && req.aim_award_ids.iter().all(|id| {
                self.world_data
                    .data()
                    .row("TrainingAimAwardConfig", *id)
                    .is_some_and(|row| {
                        let root = dungeon_specials::root_job(
                            self.world_data.data(),
                            self.sessions
                                .get(&session_id)
                                .and_then(|session| session.role.as_ref())
                                .map_or(0, |role| i64::from(role.row.career)),
                        );
                        ro3_data::int(row, "_iRootJob") == root
                    })
            })
            && req.aim_award_ids.iter().all(|id| {
                !state.training.claimed_award_ids.contains(id)
                    && self
                        .world_data
                        .data()
                        .row("TrainingAimAwardConfig", *id)
                        .is_some_and(|row| state.training.max_dps >= ro3_data::int(row, "_iDps"))
            });
        if valid {
            let mut grants = Vec::new();
            for id in &req.aim_award_ids {
                let Some(row) = self
                    .world_data
                    .data()
                    .row("TrainingAimAwardConfig", *id)
                else {
                    self.send_game(
                        session_id,
                        dungeon_specials::TRAINING_AIM_AWARD,
                        &ro3_proto::romsg::TrainingAimAwardResp {
                            result: i64::from(ERROR_PARAMETER),
                        },
                    );
                    return Ok(());
                };
                let award = ro3_data::int(row, "_iAward");
                let Some(rows) = dungeon_specials::fixed_award(
                    self.world_data.data(),
                    award,
                    i64::from(state.play_book.max(101)),
                ) else {
                    self.send_game(
                        session_id,
                        dungeon_specials::TRAINING_AIM_AWARD,
                        &ro3_proto::romsg::TrainingAimAwardResp {
                            result: i64::from(ERROR_PARAMETER),
                        },
                    );
                    return Ok(());
                };
                grants.extend(rows);
            }
            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .cloned()
            else {
                return Ok(());
            };
            let mut items = role.items.clone();
            let mut currency = role.currency.clone();
            grant_items(
                self.world_data.data(),
                &mut items,
                &mut currency,
                &grants
                    .iter()
                    .map(|(entry, count)| (i64::from(*entry), *count))
                    .collect::<Vec<_>>(),
            );
            for id in &req.aim_award_ids {
                state.training.claimed_award_ids.insert(*id);
            }
            let training = ro3_proto::romsg::DbTrainingGroundInfo {
                max_dps: state.training.max_dps,
                claimed_award_ids: state.training.claimed_award_ids.iter().copied().collect(),
                ..Default::default()
            }
            .encode_to_vec();
            let encoded = match state.encode() {
                Ok(encoded) => encoded,
                Err(error) => {
                    warn!(session_id, %error, "training award encode failed");
                    return Ok(());
                }
            };
            if let Err(error) = self
                .roles
                .save_special_dungeon_settlement(
                    role.row.id,
                    raw,
                    encoded,
                    None,
                    None,
                    items.clone(),
                    currency.clone(),
                    None,
                    Some((training_raw, training)),
                )
                .await
            {
                warn!(session_id, %error, "training award save failed");
                return Ok(());
            }
            if let Some(current) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                current.items = items;
                current.currency = currency;
            }
            self.send_items_sync(session_id).await;
        }
        self.send_game(
            session_id,
            dungeon_specials::TRAINING_AIM_AWARD,
            &ro3_proto::romsg::TrainingAimAwardResp {
                result: i64::from(if valid { 0 } else { ERROR_PARAMETER }),
            },
        );
        Ok(())
    }

    pub(crate) async fn realm_hall_of_fame(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = ro3_proto::romsg::QueryHallOfFameInfoReq::decode(body)
            .map_err(|_| "bad QueryHallOfFameInfoReq")?;
        let saved = self
            .roles
            .db()
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT value FROM server_state WHERE key = ?1",
                        [format!("realm-hall-{}", req.multi_dungeon_boss_id)],
                        |row| row.get::<_, String>(0),
                    )
                    .ok())
            })
            .await
            .map_err(|error| error.to_string())?;
        let record = saved.and_then(|bytes| {
            use prost::Message;
            ro3_proto::romsg::DbMultiDungeonHallOfFame::decode(bytes.as_bytes()).ok()
        });
        self.send_game(
            session_id,
            dungeon_specials::REALM_HALL_OF_FAME,
            &ro3_proto::romsg::QueryHallOfFameInfoResp {
                result: 0,
                multi_dungeon_boss_id: req.multi_dungeon_boss_id,
                hall_of_fame_info: record,
            },
        );
        Ok(())
    }

    pub(crate) async fn realm_first_pass(
        &mut self,
        instance_id: i64,
        boss: &serde_json::Value,
        members: &[(u64, i64)],
        duration_ms: i64,
    ) -> Option<(String, Vec<u8>)> {
        let boss_id = ro3_data::int(boss, "_iBoss") as i32;
        if members.is_empty() {
            return None;
        }
        let existing = self
            .roles
            .db()
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT value FROM server_state WHERE key = ?1",
                        [format!("realm-hall-{boss_id}")],
                        |row| row.get::<_, String>(0),
                    )
                    .ok())
            })
            .await
            .unwrap_or(None);
        if existing.is_some() {
            return None;
        }
        let leader_id = self
            .realm_attempts
            .get(&instance_id)
            .map(|attempt| attempt.leader_role_id)
            .filter(|leader_id| members.iter().any(|(_, role_id)| role_id == leader_id));
        let leader = members
            .iter()
            .find(|(_, role_id)| Some(*role_id) == leader_id)
            .unwrap_or(&members[0]);
        let role = self
            .sessions
            .get(&leader.0)
            .and_then(|session| session.role.as_ref())
            .cloned()?;
        let record = ro3_proto::romsg::DbMultiDungeonHallOfFame {
            multi_dungeon_boss_id: boss_id,
            pass_time: (duration_ms / 1000).max(0).min(i32::MAX as i64) as i32,
            pass_timestamp: self.clock.now_ms() as i64,
            team_leader_id: role.row.id,
            team_leader_name: role.row.name.clone(),
            role_info: std::iter::once(leader)
                .chain(members.iter().filter(|(session, _)| *session != leader.0))
                .take(10)
                .filter_map(|(session_id, _)| {
                    self.sessions
                        .get(session_id)
                        .and_then(|session| session.role.as_ref())
                        .map(|role| ro3_proto::romsg::RoleDetailInfo {
                            rolebase: Some(ro3_proto::romsg::RolePublicBaseInfo {
                                roleid: role.row.id,
                                name: role.row.name.clone(),
                                career: role.row.career,
                                base_level: role.row.level,
                                job_level: role.row.job_level,
                                gender: role.row.sex,
                                power: Some(role.power.current),
                                ..Default::default()
                            }),
                            selfproperty: Some(ro3_proto::romsg::AllProperty {
                                entity_id: role.row.id,
                                propertys: role
                                    .properties
                                    .iter()
                                    .map(|property| ro3_proto::romsg::Property {
                                        property_id: property.idx as i32,
                                        data: property.data,
                                        base_data: property.base_data,
                                        val: Some(ro3_proto::romsg::property::Val::Vd64(
                                            property.data as f64,
                                        )),
                                        ..Default::default()
                                    })
                                    .collect(),
                            }),
                            ..Default::default()
                        })
                })
                .collect(),
        };
        Some((format!("realm-hall-{boss_id}"), record.encode_to_vec()))
    }

    pub(crate) async fn realm_mark_blessings(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = ro3_proto::romsg::MultiDungeonMarkSacredBlessingsReq::decode(body)
            .map_err(|_| "bad MultiDungeonMarkSacredBlessingsReq")?;
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id);
        let Some(role_id) = role_id else {
            return Ok(());
        };
        let raw = self
            .roles
            .load_dungeon_state(role_id)
            .await
            .map_err(|error| error.to_string())?;
        let mut state = raw
            .as_deref()
            .map(dungeons::DungeonState::decode)
            .transpose()
            .map_err(|_| "corrupt dungeon state")?
            .unwrap_or_default();
        let multi = self
            .world_data
            .data()
            .row("TenGameplayConfig", i64::from(req.multi_dungeon_id));
        let boss = multi
            .and_then(|multi| multi.get("_kBoss"))
            .and_then(serde_json::Value::as_array)
            .and_then(|marks| marks.get(req.mark_id.saturating_sub(1) as usize))
            .and_then(|mark| mark.get(1))
            .and_then(serde_json::Value::as_i64)
            .and_then(|boss| self.world_data.data().row("TenGameplayBossConfig", boss));
        let Some(boss) = boss else {
            self.send_game(
                session_id,
                dungeon_specials::REALM_MARK_BLESSINGS,
                &ro3_proto::romsg::MultiDungeonMarkSacredBlessingsResp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(());
        };
        let boss_id = ro3_data::int(boss, "_iBoss") as i32;
        let saved = self
            .roles
            .db()
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT value FROM server_state WHERE key = ?1",
                        [format!("realm-hall-{boss_id}")],
                        |row| row.get::<_, String>(0),
                    )
                    .ok())
            })
            .await
            .unwrap_or(None);
        let hall = saved.and_then(|bytes| {
            ro3_proto::romsg::DbMultiDungeonHallOfFame::decode(bytes.as_bytes()).ok()
        });
        let Some(blessing) = dungeon_specials::realm_blessing(
            self.world_data.data(),
            hall.as_ref(),
            boss,
            self.clock.now_secs() as i64,
        ) else {
            self.send_game(
                session_id,
                dungeon_specials::REALM_MARK_BLESSINGS,
                &ro3_proto::romsg::MultiDungeonMarkSacredBlessingsResp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(());
        };
        state
            .realm
            .blessings_seen
            .insert(boss_id as i64, blessing.unlock_sacred_blessing_id);
        self.save_special_dungeon_state(session_id, raw.as_deref(), &state)
            .await?;
        self.send_game(
            session_id,
            dungeon_specials::REALM_MARK_BLESSINGS,
            &ro3_proto::romsg::MultiDungeonMarkSacredBlessingsResp { result: 0 },
        );
        Ok(())
    }

    pub(crate) async fn realm_claim_honor(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = ro3_proto::romsg::MultiDungeonClaimHonorAwardReq::decode(body)
            .map_err(|_| "bad MultiDungeonClaimHonorAwardReq")?;
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id);
        let Some(role_id) = role_id else {
            return Ok(());
        };
        let raw = self
            .roles
            .load_dungeon_state(role_id)
            .await
            .map_err(|error| error.to_string())?;
        let mut state = raw
            .as_deref()
            .map(dungeons::DungeonState::decode)
            .transpose()
            .map_err(|_| "corrupt dungeon state")?
            .unwrap_or_default();
        let key = format!("{}:{}", req.multi_dungeon_id, req.mark_id);
        let valid = !req.honor_ids.is_empty()
            && req
                .honor_ids
                .iter()
                .copied()
                .collect::<std::collections::HashSet<_>>()
                .len()
                == req.honor_ids.len()
            && req.honor_ids.iter().all(|id| {
                state
                    .realm
                    .honors
                    .get(&key)
                    .and_then(|honors| honors.get(id))
                    .is_some_and(|value| *value == 1)
            });
        if valid {
            let mut grants = Vec::new();
            for id in &req.honor_ids {
                let Some(goal) = self
                    .world_data
                    .data()
                    .row("TenGameplayFinalTrialConfig", *id)
                else {
                    grants.clear();
                    break;
                };
                let award = ro3_data::int(goal, "_iPersonAward");
                let Some(rows) = dungeon_specials::fixed_award(
                    self.world_data.data(),
                    award,
                    i64::from(state.play_book.max(101)),
                ) else {
                    grants.clear();
                    break;
                };
                grants.extend(rows);
            }
            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .cloned()
            else {
                return Ok(());
            };
            let mut items = role.items.clone();
            let mut currency = role.currency.clone();
            grant_items(
                self.world_data.data(),
                &mut items,
                &mut currency,
                &grants
                    .iter()
                    .map(|(entry, count)| (i64::from(*entry), *count))
                    .collect::<Vec<_>>(),
            );
            let honors = state.realm.honors.entry(key).or_default();
            for id in &req.honor_ids {
                honors.insert(*id, 2);
            }
            let encoded = match state.encode() {
                Ok(encoded) => encoded,
                Err(error) => {
                    warn!(session_id, %error, "realm honor claim encode failed");
                    return Ok(());
                }
            };
            if let Err(error) = self
                .roles
                .save_special_dungeon_settlement(
                    role.row.id,
                    raw,
                    encoded,
                    None,
                    None,
                    items.clone(),
                    currency.clone(),
                    None,
                    None,
                )
                .await
            {
                warn!(session_id, %error, "realm honor claim save failed");
                return Ok(());
            }
            if let Some(current) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                current.items = items;
                current.currency = currency;
            }
            self.send_items_sync(session_id).await;
        }
        self.send_game(
            session_id,
            dungeon_specials::REALM_CLAIM_HONOR,
            &ro3_proto::romsg::MultiDungeonClaimHonorAwardResp {
                result: if valid { 0 } else { ERROR_PARAMETER },
            },
        );
        Ok(())
    }

    pub(crate) async fn realm_start_battle(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = ro3_proto::romsg::DungeonModuleButtonReq::decode(body)
            .map_err(|_| "bad DungeonModuleButtonReq")?;
        let role = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref());
        let valid = role.is_some_and(|role| {
            self.realm_attempts
                .get(&role.instance_id)
                .is_some_and(|attempt| attempt.preparing && attempt.leader_role_id == role.row.id)
        });
        let instance_id = role.map(|role| role.instance_id);
        self.send_game(
            session_id,
            dungeon_specials::REALM_START_BATTLE,
            &ro3_proto::romsg::DungeonModuleButtonResp {
                result: if !valid {
                    ERROR_NO_PERMISSION
                } else if req.button_id == 1 {
                    0
                } else {
                    ERROR_PARAMETER
                },
            },
        );
        if valid && req.button_id == 1 {
            if let Some(instance_id) = instance_id {
                self.begin_realm_battle(instance_id);
            }
        }
        Ok(())
    }

    pub(crate) async fn initialize_realm_attempt(
        &mut self,
        instance_id: i64,
        scene: i64,
        init: ro3_proto::romsg::MultiDungeonInitData,
    ) {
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
        let Some(boss) = mark
            .get(1)
            .and_then(serde_json::Value::as_i64)
            .and_then(|boss_id| data.row("TenGameplayBossConfig", boss_id))
        else {
            return;
        };
        let blessing = self
            .realm_blessing_for_boss(boss)
            .await
            .unwrap_or_else(|| serde_json::json!({}));
        let revive_limit = ro3_data::int(boss, "_iOriginalReviveNum")
            .max(0)
            .clamp(0, i32::MAX as i64) as i32
            + dungeon_specials::realm_blessing_revives(Some(&blessing));
        let now = self.clock.now_ms();
        let duration = data
            .row("DungeonConfig", scene)
            .map(|row| ro3_data::int(row, "_iLimitTime"))
            .unwrap_or(1_000)
            .clamp(1_000, i64::from(i32::MAX)) as u64;
        let ends_at_ms = now.saturating_add(duration);
        self.realm_attempts.insert(
            instance_id,
            dungeon_specials::RealmAttempt {
                instance_id,
                scene,
                leader_role_id: self
                    .instance_leaders
                    .get(&instance_id)
                    .copied()
                    .unwrap_or(0),
                preparing: true,
                started_at_ms: now,
                ends_at_ms,
                preparation_ends_at_ms: now.saturating_add(dungeon_specials::REALM_PREPARATION_MS),
                boss_uid: 0,
                blessing,
                revive_limit,
                revives_used: 0,
            },
        );
        self.instance_deadlines.insert(instance_id, ends_at_ms);
        self.send_realm_snapshot(instance_id);
    }

    pub(crate) async fn realm_blessing_for_boss(
        &self,
        boss: &serde_json::Value,
    ) -> Option<serde_json::Value> {
        let data = self.world_data.data();
        let condition_id = ro3_data::int(boss, "_kBlessingBuffUnlock");
        let condition = data.row("LC_ConditionList", condition_id)?;
        let mut unlock_boss = None;
        for sub in condition.get("m_kSubConditionList")?.as_array()? {
            let args = sub.get("m_kData")?.as_array()?;
            if args.first().and_then(serde_json::Value::as_i64) == Some(3034) {
                unlock_boss = Some(i32::try_from(args.get(1)?.as_i64()?).ok()?);
                break;
            }
        }
        let unlock_boss = unlock_boss?;
        let saved = self
            .roles
            .db()
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT value FROM server_state WHERE key = ?1",
                        [format!("realm-hall-{unlock_boss}")],
                        |row| row.get::<_, String>(0),
                    )
                    .ok())
            })
            .await
            .ok()??;
        let hall = ro3_proto::romsg::DbMultiDungeonHallOfFame::decode(saved.as_bytes()).ok()?;
        let info = dungeon_specials::realm_blessing(
            data,
            Some(&hall),
            boss,
            self.clock.now_secs() as i64,
        )?;
        let id = info.unlock_sacred_blessing_id;
        data.row("TenGameplayBuffConfig", id).cloned()
    }

    pub(crate) async fn realm_hall_for_boss(
        &self,
        boss_id: i32,
    ) -> Option<ro3_proto::romsg::DbMultiDungeonHallOfFame> {
        let saved = self
            .roles
            .db()
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT value FROM server_state WHERE key = ?1",
                        [format!("realm-hall-{boss_id}")],
                        |row| row.get::<_, String>(0),
                    )
                    .ok())
            })
            .await
            .ok()??;
        ro3_proto::romsg::DbMultiDungeonHallOfFame::decode(saved.as_bytes()).ok()
    }

    pub(crate) fn begin_realm_battle(&mut self, instance_id: i64) {
        let Some(attempt) = self.realm_attempts.get(&instance_id) else {
            return;
        };
        if !attempt.preparing {
            return;
        }
        let scene = attempt.scene;
        let blessing_roles = self.realm_blessing_roles(instance_id);
        let now = self.clock.now_ms();
        let end = now.saturating_add(
            self.world_data
                .data()
                .row("DungeonConfig", scene)
                .map(|row| ro3_data::int(row, "_iLimitTime"))
                .unwrap_or(1_000)
                .clamp(1_000, i64::from(i32::MAX)) as u64,
        );
        let boss_uid = attempt.boss_uid;
        if let Some(current) = self.realm_attempts.get_mut(&instance_id) {
            current.preparing = false;
            current.started_at_ms = now;
            current.ends_at_ms = end;
        }
        self.instance_started_ms.insert(instance_id, now);
        self.instance_deadlines.insert(instance_id, end);
        if boss_uid != 0 {
            self.spawn_instance_boss(scene, instance_id);
        }
        for (buff_id, role_id) in blessing_roles {
            let Some(session_id) = self.role_owner.get(&role_id).copied() else {
                continue;
            };
            self.add_raid_trial_buff(
                session_id,
                buff_id,
                u32::try_from(end.saturating_sub(now)).unwrap_or(u32::MAX),
                boss_uid,
                now,
            );
        }
        self.send_realm_snapshot(instance_id);
    }

    pub(crate) fn realm_blessing_roles(&self, instance_id: i64) -> Vec<(i32, i64)> {
        let Some(attempt) = self.realm_attempts.get(&instance_id) else {
            return Vec::new();
        };
        let buffs = dungeon_specials::realm_blessing_buffs(Some(&attempt.blessing));
        let mut roles = Vec::new();
        for session in self.sessions.values() {
            if let Some(role) = session.role.as_ref() {
                if role.instance_id == instance_id && !role.scene_loading {
                    for buff in &buffs {
                        roles.push((*buff, role.row.id));
                    }
                }
            }
        }
        roles
    }

    pub(crate) fn send_realm_snapshot(&mut self, instance_id: i64) {
        let Some(attempt) = self.realm_attempts.get(&instance_id).cloned() else {
            return;
        };
        let sessions = self
            .sessions
            .iter()
            .filter_map(|(session_id, session)| {
                session
                    .role
                    .as_ref()
                    .filter(|role| role.instance_id == instance_id)
                    .map(|_| *session_id)
            })
            .collect::<Vec<_>>();
        for session_id in sessions {
            debug_assert_eq!(attempt.instance_id, instance_id);
            self.send_game(
                session_id,
                msg_id::DUNGEON_BASE_INFO,
                &DungeonBaseInfoNotify {
                    dungeon_entry: attempt.scene,
                    dungeon_id: instance_id,
                    stage: 1,
                    level: 1,
                    vars: vec![
                        DungeonVar {
                            var_id: 1001,
                            vi64: if attempt.preparing {
                                vec![1]
                            } else {
                                Vec::new()
                            },
                            ..Default::default()
                        },
                        DungeonVar {
                            var_id: 140,
                            vi64: vec![i64::from(attempt.revives_left())],
                            ..Default::default()
                        },
                    ],
                    change_type: 2,
                    stage_module_data: Some(ro3_proto::romsg::DungeonStageModuleData {
                        map_state: if attempt.preparing { 0 } else { 1 },
                        stage: 1,
                        map_state_start_time: attempt.started_at_ms as i64,
                        map_state_end_time: if attempt.preparing {
                            attempt.preparation_ends_at_ms as i64
                        } else {
                            attempt.ends_at_ms as i64
                        },
                        stage_start_time: attempt.started_at_ms as i64,
                        stage_end_time: if attempt.preparing {
                            attempt.preparation_ends_at_ms as i64
                        } else {
                            attempt.ends_at_ms as i64
                        },
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            );
        }
    }

    pub(crate) fn tick_realm_attempts(&mut self, now: u64) {
        let due = self
            .realm_attempts
            .iter()
            .filter_map(|(instance_id, attempt)| {
                (attempt.preparing && now >= attempt.preparation_ends_at_ms).then_some(*instance_id)
            })
            .collect::<Vec<_>>();
        for instance_id in due {
            self.begin_realm_battle(instance_id);
        }
    }
}
