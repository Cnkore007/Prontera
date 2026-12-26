//! Bag sorting, item use, NPC interaction, travel, crafting, cards, and equipment upgrades.

use super::*;

impl LoopState {
    /// 31301 `ArrangeItemReq`: sorts one bag pack by `ItemConfig._iSort`, then entry, then
    /// stack size (`CharacterInventoryService.SortAsync`), commits and syncs 5009.
    pub(crate) async fn sort_bag(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let req = match ArrangeItemReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad ArrangeItemReq".into()),
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        let data = self.world_data.data().clone();
        let role_id = role.row.id;
        let mut items = role.items.clone();
        let currency = role.currency.clone();
        let changed = sort_pack(&data, &mut items, req.pack_type);
        let mut result = 0;
        if changed > 0 {
            if let Err(error) = self.roles.save_bag(role_id, items.clone(), currency).await {
                warn!(role = role_id, %error, "bag sort save failed");
                result = ERROR_PARAMETER;
            }
        }
        if result == 0 {
            if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                role.items = items;
            }
        }
        self.send_game(
            session_id,
            msg_id::SORT_BAG,
            &ArrangeItemRes {
                result,
                req: Some(req),
            },
        );
        if result == 0 {
            self.send_items_sync(session_id).await;
        }
        Ok(())
    }

    /// 31323 `ItemUseReq`: uses one item from a stack
    /// (`CharacterInventoryService.UseItemCoreAsync`). Server actions 100 (RecoverFixed HP/SP),
    /// 203 (GivePlayerBuff), 101 (JumpSameMap) and 102 (JumpOtherMap) run around the reply;
    /// unsupported actions are refused whole with `FeatureUnavailable`.
    pub(crate) async fn use_item(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let req = match ItemUseReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad ItemUseReq".into()),
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        let data = self.world_data.data().clone();
        let role_id = role.row.id;
        let now = self.clock.now_ms();
        let now_secs_value = self.clock.now_secs() as i64;
        let mut reply = ItemUseResp {
            item_guid: req.item_guid,
            ..Default::default()
        };
        let mut result = item_use_check(&data, &role, &req, now);
        let max_hp = property_value(&role.properties, attr::MAX_HP).max(1);
        let max_sp = property_value(&role.properties, attr::MAX_SP).max(1);
        let mut recovery = (0, 0);
        let mut item_buffs = Vec::new();
        let mut jump_same_map = false;
        let mut jump_other_map = None;
        let mut box_grants = None;
        let mut box_notice = None;
        let mut box_progress = None;
        let mut box_base_exp = 0;
        let mut box_levelled = false;
        let mut life_state = None;
        let mut next_job = None;
        let mut used_life_item = false;
        let mut used_life_food = false;
        let mut cooldowns: (i64, i64) = (0, 0);
        if result == 0 {
            let item = role
                .items
                .iter()
                .find(|item| item.guid == req.item_guid)
                .cloned()
                .expect("item_use_check found the item");
            let row = data
                .row("ItemConfig", i64::from(item.entry))
                .expect("item_use_check found the row");
            result = item_use::check(
                &data,
                &role.item_use_times,
                row,
                item.entry,
                req.item_count,
                now_secs_value,
                self.config.utc_offset_seconds,
            );
            let count = i64::from(req.item_count);
            let life_effect = life_forge::life_item_effect(row);
            if result == 0 && life_effect.is_some() {
                used_life_item = true;
                let prepared = self
                    .life_forge
                    .get(&role.row.id)
                    .zip(self.life_jobs.get(&role.row.id))
                    .ok_or(ERROR_FEATURE_UNAVAILABLE)
                    .and_then(|(job, life)| match life_effect.expect("checked above") {
                        life_forge::LifeItemEffect::Vigor(base) => {
                            life_forge::prepare_vigor_potion(
                                &data,
                                &role,
                                &job.job,
                                &life.state,
                                row,
                                base,
                                count,
                                now_secs_value,
                                self.config.utc_offset_seconds,
                                self.config.server_open_time_secs,
                            )
                            .map(|next| (next, None))
                        }
                        life_forge::LifeItemEffect::Food(effect_entry) => {
                            life_forge::prepare_life_food(
                                &data,
                                &role,
                                &job.job,
                                &life.state,
                                row,
                                i64::from(item.entry),
                                effect_entry,
                                count,
                                now_secs_value,
                                self.config.utc_offset_seconds,
                                self.config.server_open_time_secs,
                            )
                            .map(|(job, life)| (life, Some(job)))
                        }
                    });
                match prepared {
                    Ok((next_life, next_food_job)) => {
                        life_state = Some(next_life);
                        if let Some(job) = next_food_job {
                            next_job = Some(job);
                            used_life_food = true;
                        }
                    }
                    Err(code) => result = code,
                }
            } else if result == 0 && awards::is_award_box(&data, row) {
                match item_box_grants(
                    &data,
                    row,
                    &req,
                    &role,
                    self.config.server_open_time_secs,
                    now,
                ) {
                    Ok(grants) => box_grants = Some(grants),
                    Err(code) => result = code,
                }
            } else if result == 0 {
                match item_effects(&data, row, count, max_hp, max_sp, role.hp, role.sp) {
                    Ok(effects) => {
                        recovery = (effects.hp, effects.sp);
                        item_buffs = effects.buffs;
                        jump_same_map = effects.jump_same_map;
                        jump_other_map = effects.jump_other_map.then_some(0);
                    }
                    Err(code) => result = code,
                }
            }
            if result == 0 && (jump_same_map || jump_other_map.is_some()) && role.scene_loading {
                result = ERROR_FEATURE_UNAVAILABLE;
            }
            if result == 0
                && jump_same_map
                && data
                    .row("MapConfig", role.scene)
                    .is_none_or(|map| ro3_data::int(map, "_iFly") != 1)
            {
                result = ERROR_FEATURE_UNAVAILABLE;
            }
            if result == 0 && jump_other_map.is_some() {
                let destination = match req.item_param.as_slice() {
                    [param] => match param.var {
                        Some(ItemUseParam::ButterflyWings(wings)) => Some(i64::from(wings.map_id)),
                        _ => None,
                    },
                    _ => None,
                };
                if destination.is_none_or(|scene| {
                    data.row("MapConfig", scene)
                        .is_none_or(|map| ro3_data::int(map, "_iFly") != 1)
                }) {
                    result = ERROR_PARAMETER;
                } else {
                    jump_other_map = destination;
                }
            }
            if result == 0 {
                let group = item_cd_group(row);
                cooldowns = item_cooldowns(row, group, now);
                let mut items = role.items.clone();
                if let Some(index) = items.iter().position(|item| item.guid == req.item_guid) {
                    items[index].stack -= req.item_count;
                    if items[index].stack <= 0 {
                        items.remove(index);
                    }
                }
                let mut currency = role.currency.clone();
                if let Some(grants) = &box_grants {
                    box_base_exp = match grants
                        .iter()
                        .filter(|grant| grant.entry == 100)
                        .try_fold(0i64, |total, grant| total.checked_add(grant.count))
                    {
                        Some(total) => total,
                        None => {
                            result = ERROR_PARAMETER;
                            0
                        }
                    };
                    if result == 0 && box_base_exp > 0 {
                        match award_box_progress(
                            &data,
                            &role,
                            box_base_exp,
                            self.config.server_open_time_secs,
                        ) {
                            Ok(progress) => box_progress = Some(progress),
                            Err(error) => result = error,
                        }
                    }
                    let goods: Vec<(i64, i64)> = grants
                        .iter()
                        .filter(|grant| grant.entry != 100)
                        .map(|grant| (i64::from(grant.entry), grant.count))
                        .collect();
                    grant_items(&data, &mut items, &mut currency, &goods);
                    if result == 0 && !progression::capacity_ok(&data, &items) {
                        result = ERROR_BAG_FULL;
                        box_progress = None;
                    }
                    let mut notice = GetRewardNotify {
                        target_uid: role.row.id,
                        ..Default::default()
                    };
                    let manifest = row
                        .get("_kAwardperformance")
                        .and_then(serde_json::Value::as_array)
                        .and_then(|shown| shown.first())
                        .and_then(ro3_data::int_value)
                        .filter(|manifest| *manifest > 0)
                        .map_or(2, |manifest| manifest as i32);
                    notice.reward_type.push(manifest);
                    for grant in grants {
                        let item = items.iter().find(|item| item.entry == grant.entry);
                        notice.rewards.push(item.map_or_else(
                            || ItemBaseInfo {
                                item_entry: grant.entry,
                                stack: grant.count.min(i64::from(i32::MAX)) as i32,
                                ..Default::default()
                            },
                            |item| item_base_info(&data, item),
                        ));
                    }
                    box_notice = Some(notice);
                }
                if result == 0 {
                    let mut next_use_times = role.item_use_times.clone();
                    item_use::stage(
                        &data,
                        &mut next_use_times,
                        row,
                        item.entry,
                        req.item_count,
                        now_secs_value,
                        self.config.utc_offset_seconds,
                    );
                    if cooldowns.0 > 0 {
                        next_use_times
                            .item_cds
                            .get_or_insert_with(Default::default)
                            .data
                            .insert(i64::from(item.entry), cooldowns.0);
                    }
                    if cooldowns.1 > 0 {
                        next_use_times
                            .share_cds
                            .get_or_insert_with(Default::default)
                            .data
                            .insert(i64::from(group), cooldowns.1);
                    }
                    let task_state = self.task_entry(session_id).and_then(|(mut book, raw)| {
                        let changed = tasks::advance_use_targets(
                            &mut book,
                            &self.task_index.defs,
                            item.entry,
                            req.item_count,
                        );
                        (!changed.is_empty()).then_some((book, raw, changed))
                    });
                    let task_update = task_state
                        .as_ref()
                        .map(|(book, raw, _)| (raw.clone(), book.encode_to_vec()));
                    let task_infos = task_state
                        .as_ref()
                        .map(|(_, _, infos)| infos.clone())
                        .unwrap_or_default();
                    let progress = box_progress.as_ref().map(|progress| {
                        (
                            progress.level,
                            progress.exp,
                            progress.job_level,
                            progress.job_exp,
                        )
                    });
                    let life_bytes = life_state.as_ref().map(life_forge::next_life_bytes);
                    let job_bytes = next_job.as_ref().map(|job| job.encode_to_vec());
                    let saved = if let (Some(bytes), Some(job_bytes)) = (&life_bytes, &job_bytes) {
                        self.roles
                            .save_item_use_with_life_job(
                                role.row.id,
                                items.clone(),
                                currency.clone(),
                                next_use_times.encode_to_vec(),
                                progress,
                                task_update,
                                ro3_db::LifeStateUpdate {
                                    expected: self.life_jobs[&role.row.id].persisted.clone(),
                                    restrict: bytes.0.clone(),
                                    runtime: bytes.1.clone(),
                                },
                                ro3_db::LifeJobUpdate {
                                    expected: self.life_forge[&role.row.id].persisted.clone(),
                                    next: job_bytes.clone(),
                                },
                            )
                            .await
                    } else if let Some(bytes) = &life_bytes {
                        self.roles
                            .save_item_use_with_life(
                                role.row.id,
                                items.clone(),
                                currency.clone(),
                                next_use_times.encode_to_vec(),
                                progress,
                                task_update,
                                ro3_db::LifeStateUpdate {
                                    expected: self.life_jobs[&role.row.id].persisted.clone(),
                                    restrict: bytes.0.clone(),
                                    runtime: bytes.1.clone(),
                                },
                            )
                            .await
                    } else {
                        self.roles
                            .save_item_use(
                                role.row.id,
                                items.clone(),
                                currency.clone(),
                                next_use_times.encode_to_vec(),
                                progress,
                                task_update,
                            )
                            .await
                    };
                    if let Err(error) = saved {
                        warn!(role = role.row.id, %error, "item use save failed");
                        result = ERROR_PARAMETER;
                    } else {
                        let (hp_end, share_end) = cooldowns;
                        let levelled =
                            box_progress.is_some_and(|progress| progress.level > role.row.level);
                        box_levelled = levelled;
                        if let Some(role) = self
                            .sessions
                            .get_mut(&session_id)
                            .and_then(|session| session.role.as_mut())
                        {
                            role.items = items;
                            role.currency = currency;
                            role.item_use_times = next_use_times;
                            if let Some((book, raw, _)) = task_state {
                                role.task_book = Some((book, raw));
                            }
                            if let Some(progress) = box_progress {
                                role.row.level = progress.level;
                                role.row.exp = progress.exp;
                                role.row.job_level = progress.job_level;
                                role.row.job_exp = progress.job_exp;
                            }
                            role.hp = (role.hp + recovery.0).min(max_hp);
                            role.sp = (role.sp + recovery.1).min(max_sp);
                            set_property(&mut role.properties, attr::HP, role.hp);
                            set_property(&mut role.properties, attr::SP, role.sp);
                            if hp_end > 0 {
                                role.item_cds.insert(item.entry, hp_end as u64);
                            }
                            if share_end > 0 {
                                role.item_group_cds.insert(group, share_end as u64);
                            }
                        }
                        if let (Some(next), Some(bytes)) = (life_state, life_bytes) {
                            if let Some(runtime) = self.life_jobs.get_mut(&role_id) {
                                runtime.state = next;
                                runtime.persisted = Some(bytes);
                            }
                        }
                        if let (Some(job), Some(bytes)) = (next_job, job_bytes) {
                            if let Some(runtime) = self.life_forge.get_mut(&role_id) {
                                runtime.job = job;
                                runtime.persisted = Some(bytes);
                            }
                        }
                        if !task_infos.is_empty() {
                            self.send_task_increment(session_id, task_infos, Vec::new());
                        }
                        self.request_task_settle(session_id);
                        reply.item_count = req.item_count;
                        reply.item_id = item.entry;
                        reply.item_cd = cooldowns.0;
                        reply.share_cd = cooldowns.1;
                    }
                }
            }
        }
        reply.result = result;
        self.send_game(session_id, msg_id::USE_ITEM, &reply);
        if result != 0 {
            return Ok(());
        }
        self.send_items_sync(session_id).await;
        if used_life_item {
            self.send_life_sync(session_id);
        }
        if used_life_food {
            self.send_life_job_sync(session_id);
            self.refresh_life_food_stats(session_id).await;
        }
        if let Some(notice) = box_notice {
            self.send_game(session_id, msg_id::GET_REWARD, &notice);
        }
        if box_base_exp > 0 {
            self.send_base_info_sync(session_id);
            self.publish_power(session_id, false).await;
            if box_levelled {
                self.publish_level_up(session_id);
            }
        }
        if cooldowns.0 > 0 || cooldowns.1 > 0 {
            let notify = ItemsCdNotify {
                items: vec![ItemCdInfo {
                    item_id: reply.item_id,
                    item_cd: cooldowns.0,
                    share_cd: cooldowns.1,
                }],
            };
            self.send_game(session_id, msg_id::ITEMS_CD_NOTIFY, &notify);
        }
        if recovery.0 > 0 || recovery.1 > 0 {
            self.publish_hp_sp(session_id);
        }
        self.apply_item_buffs(session_id, &item_buffs, now);
        if jump_same_map {
            self.fly_wing_jump(session_id);
        }
        if let Some(scene) = jump_other_map {
            self.butterfly_wing_jump(session_id, scene);
        }
        Ok(())
    }

    /// 32700: always echo the exact request before applying a portal/Kafra travel.
    pub(crate) fn npc_interact(&mut self, session_id: u64, body: &[u8]) {
        let Ok(req) = NpcInteractionReq::decode(body) else {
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
        if role.instance_id != 0 {
            if let Some(response) = self.guild_challenge_kafra_interaction(session_id, &req) {
                self.send_game(session_id, msg_id::NPC_INTERACTION, &response);
                return;
            }
            if let Some(response) = self.guild_challenge_actor_interaction(session_id, &req) {
                self.send_game(session_id, msg_id::NPC_INTERACTION, &response);
                return;
            }
            if let Some(response) = self.scripted_cannon_interaction(session_id, &req) {
                self.send_game(session_id, msg_id::NPC_INTERACTION, &response);
                if response.result == 0 {
                    self.board_scripted_cannon(
                        session_id,
                        role.instance_id,
                        req.npc_uid,
                        req.interaction_id,
                    );
                }
                return;
            }
            if let Some(response) = self.raid_trial_interaction(session_id, &req) {
                self.send_game(session_id, msg_id::NPC_INTERACTION, &response);
                return;
            }
            let interaction = self
                .instance_scripts
                .get(&role.instance_id)
                .and_then(|script| {
                    let mut result = script.actors.handle_interaction(
                        &req,
                        self.world_data.data(),
                        self.clock.now_ms(),
                    )?;
                    if result.active.is_some() {
                        if role.scene_loading {
                            result.response.result = npc::ERROR_SWITCHING_SCENES;
                        } else if role.dead {
                            result.response.result = ERROR_USE_WHILE_DEAD;
                        } else if let Some(actor) = result.active.as_ref() {
                            if let Some(placement) = script.actors.placement(actor.uid) {
                                let dx = role.pos[0] - placement.pos[0];
                                let dz = role.pos[2] - placement.pos[2];
                                if dx * dx + dz * dz > npc::INTERACT_REACH * npc::INTERACT_REACH {
                                    result.response.result = npc::ERROR_NPC_TOO_FAR;
                                }
                            }
                        }
                    }
                    Some(result)
                });
            if let Some(result) = interaction {
                self.send_game(session_id, msg_id::NPC_INTERACTION, &result.response);
                if result.response.result == 0 {
                    if result.active.is_some() {
                        self.board_scripted_ride(
                            session_id,
                            role.instance_id,
                            req.npc_uid as u64,
                            req.interaction_id,
                        );
                        let reaction = self
                            .instance_scripts
                            .get(&role.instance_id)
                            .and_then(|script| script.scene.steps.get(script.step).cloned());
                        if let Some(step) = reaction {
                            let mut actors = self
                                .instance_scripts
                                .get_mut(&role.instance_id)
                                .map(|script| std::mem::take(&mut script.actors))
                                .unwrap_or_default();
                            let _ = self.commit_scripted_reaction(
                                role.scene,
                                role.instance_id,
                                &step,
                                &req,
                                &mut actors,
                            );
                            if let Some(script) = self.instance_scripts.get_mut(&role.instance_id) {
                                script.actors = actors;
                            }
                        }
                    }
                    self.complete_scripted_interaction(
                        role.instance_id,
                        req.interaction_id,
                        Some(req.npc_uid as u64),
                    );
                    if let Some(message) = result.message {
                        self.script_trigger(
                            role.instance_id,
                            scripted::TriggerKind::Message,
                            message,
                            role.pos,
                        );
                    }
                }
                return;
            }
        }
        let current = self.world_data.map(role.scene);
        let npc = current.npcs.iter().find(|npc| npc.uid == req.npc_uid);
        let mut code = npc::ERROR_NPC_MISSING;
        let mut travel = None;
        if let Some(npc) = npc {
            code = npc::validate_interaction(
                npc::InteractionState {
                    npc,
                    npc_row: self
                        .world_data
                        .data()
                        .row("NPCConfig", i64::from(npc.npc_id)),
                    scene: role.scene,
                    pos: role.pos,
                    scene_loading: role.scene_loading,
                    dead: role.dead,
                    kafra_destination: self.world_data.is_kafra_destination(req.target_scene_entry),
                },
                &req,
            );
            if code == 0 {
                let target_scene = npc
                    .target()
                    .map(|(scene, _)| scene)
                    .unwrap_or(req.target_scene_entry);
                if !self.world_data.map_is_valid(target_scene) {
                    code = npc::ERROR_NPC_PARAMETER;
                }
                travel = npc::travel_arrival(
                    &req,
                    npc,
                    &current,
                    Some(&self.world_data.map(target_scene)),
                );
            }
        }
        self.send_game(
            session_id,
            msg_id::NPC_INTERACTION,
            &NpcInteractionRsp {
                result: code,
                req: Some(req),
            },
        );
        if code != 0 {
            return;
        }
        if role.instance_id != 0 {
            self.complete_scripted_interaction(role.instance_id, req.interaction_id, None);
        }
        let Some((scene, point)) = travel else {
            return;
        };
        let Some((old_scene, fallback_pos)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                (
                    role.scene,
                    ro3_data::MapPoint {
                        x: role.pos[0],
                        y: role.pos[1],
                        z: role.pos[2],
                        face: role.face,
                    },
                )
            })
        else {
            return;
        };
        if let Some(point) = point {
            if scene == old_scene {
                self.teleport_in_map(session_id, point);
            } else {
                self.cross_map_travel(session_id, scene, point, 0);
            }
        } else if scene != old_scene && self.world_data.data().map_row(scene).is_some() {
            let fallback = self.world_data.map(scene).arrival().unwrap_or(fallback_pos);
            self.cross_map_travel(session_id, scene, fallback, 0);
        }
    }

    /// 31047: report only editor ids backed by a live scene NPC or monster home point.
    pub(crate) fn query_current_npc(&mut self, session_id: u64, body: &[u8]) {
        let Ok(req) = QueryCurrentNpcReq::decode(body) else {
            return;
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let map = self.world_data.map(role.scene);
        let npc_matches = |point| {
            map.npcs.iter().any(|npc| {
                i64::from(npc.npc_id) == req.npc_config_id && npc.has_editor_point(point)
            })
        };
        let monster_matches = |point| {
            self.monsters.values().any(|monster| {
                monster.scene == role.scene
                    && monster.instance_id == role.instance_id
                    && monster.life == MonsterLife::Alive
                    && monster.home_point_id == point
                    && i64::from(monster.template.npc_id) == req.npc_config_id
            })
        };
        let points = npc::query_points(&req, npc_matches, monster_matches);
        self.send_game(
            session_id,
            msg_id::QUERY_CURRENT_NPC,
            &QueryCurrentNpcResp { point_i_ds: points },
        );
    }

    pub(crate) fn teleport_in_map(&mut self, session_id: u64, point: ro3_data::MapPoint) {
        let pos = [point.x, point.y, point.z];
        let (role_id, scene) = {
            let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            else {
                return;
            };
            role.pos = pos;
            role.face = point.face;
            role.allowance.carry = None;
            mark_checkpoint_dirty(role);
            (role.row.id, role.scene)
        };
        self.gathering_player_moved(session_id);
        self.send_game(
            session_id,
            msg_id::MOVEMENT_CHANGE,
            &movement_at(
                role_id,
                pos,
                point.face,
                MovementTransitionType::MoveTransForceTeleport,
            ),
        );
        self.broadcast_scene_at(
            scene,
            pos,
            session_id,
            msg_id::MOVEMENT_CHANGE,
            &movement_at(
                role_id,
                pos,
                point.face,
                MovementTransitionType::MoveTransNormal,
            ),
        );
    }

    /// Action 102 JumpOtherMap and NPC travel: leave old AOI, stage the destination,
    /// and let the normal 30005 flow populate it and commit the checkpoint atomically.
    pub(crate) fn cross_map_travel(
        &mut self,
        session_id: u64,
        scene: i64,
        point: ro3_data::MapPoint,
        instance_id: i64,
    ) {
        if !self.world_data.map_is_valid(scene) {
            warn!(scene, error = ?self.world_data.map_error(scene), "refusing invalid scene travel");
            return;
        }
        self.end_cast_walk_hold(session_id);
        self.cancel_session_dungeon_match(session_id, false);
        let old_scene = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                (
                    role.scene,
                    role.scene_generation,
                    role.instance_id,
                    role.row.id,
                )
            });
        let Some((old_scene, old_generation, old_instance_id, role_id)) = old_scene else {
            return;
        };
        if let Some(state) = self.wild_afk.get_mut(&role_id) {
            state.suspend_at_transition(self.clock.now_ms());
        }
        self.cancel_role_hymns(role_id);
        let preserve_guild_challenge = instance_id != 0
            && old_instance_id == instance_id
            && self.guild_challenge.runs_by_session.get(&session_id) == Some(&instance_id)
            && self
                .guild_challenge
                .runs
                .get(&instance_id)
                .is_some_and(|run| run.lobby || run.whale.is_some_and(|whale| whale.moving));
        self.leave_scene_inner(
            session_id,
            old_scene,
            old_generation,
            old_instance_id,
            preserve_guild_challenge,
        );
        let scene_generation = if instance_id == 0 {
            self.scene_generation(scene)
        } else {
            self.scene_rt.next_scene_generation += 1;
            self.scene_rt.next_scene_generation
        };
        let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        else {
            return;
        };
        role.row.scene_entry = scene;
        role.scene = scene;
        role.scene_generation = scene_generation;
        role.instance_id = instance_id;
        role.pos = [point.x, point.y, point.z];
        role.face = point.face;
        role.scene_loading = true;
        role.scene_loading_deadline_ms = self.clock.now_ms() + 90_000;
        role.scene_recovery_required = false;
        role.dirty = true;
        if instance_id == 0 {
            self.ensure_monsters_spawned(scene);
        }
        self.send_game(
            session_id,
            msg_id::SWITCH_SCENE_LINE,
            &SwitchSceneLineResp {
                result: 0,
                scene_entry: scene,
                scene_id: scene,
                linenum: 1,
                reason: SwitchSceneReasonType::SwitchSceneReasonNormal as i32,
                e_source: SwitchSceneSourceType::SwitchSceneSourceManual as i32,
            },
        );
    }

    pub(crate) fn butterfly_wing_jump(&mut self, session_id: u64, scene: i64) {
        if let Some(point) = self.world_data.map(scene).kafra_arrival() {
            self.cross_map_travel(session_id, scene, point, 0);
        }
    }

    /// Action 101 JumpSameMap (`WorldCoreService.WingJumpAsync`): pick an authored/spawn spot,
    /// ground it through the nav grid, then send the mover a ForceTeleport and watchers a stop.
    pub(crate) fn fly_wing_jump(&mut self, session_id: u64) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let spots = self.world_data.map(role.scene).wing_spots();
        if spots.is_empty() {
            return;
        }
        let spot = spots[rand::thread_rng().gen_range(0..spots.len())];
        self.teleport_in_map(session_id, spot);
    }

    /// 31326 `ItemCombineReq`: pays `ItemConfig._kCombine` per output and grants the requested
    /// item count (`EquipmentService.CombineAsync`). The client's non-empty cost map must match
    /// the authoritative recipe. Bag and currency changes commit together before 5009/31326.
    pub(crate) async fn combine_item(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = match ItemCombineReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad ItemCombineReq".into()),
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let data = self.world_data.data().clone();
        let supplied: Vec<(i32, i32)> = req
            .cost_item
            .iter()
            .map(|(&entry, &count)| (entry, count))
            .collect();
        let (items, currency) = match combine_exchange(
            &data,
            &role.items,
            &role.currency,
            req.item_id,
            req.item_count,
            &supplied,
        ) {
            Ok(exchange) => exchange,
            Err(result) => {
                self.send_game(
                    session_id,
                    msg_id::COMBINE_ITEM,
                    &ItemCombineResp { result },
                );
                return Ok(());
            }
        };
        let role_id = role.row.id;
        if let Err(error) = self
            .roles
            .save_bag(role_id, items.clone(), currency.clone())
            .await
        {
            warn!(role = role_id, %error, "item combine save failed");
            self.send_game(
                session_id,
                msg_id::COMBINE_ITEM,
                &ItemCombineResp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(());
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.items = items;
            role.currency = currency;
        }
        self.send_items_sync(session_id).await;
        self.send_game(
            session_id,
            msg_id::COMBINE_ITEM,
            &ItemCombineResp { result: 0 },
        );
        Ok(())
    }

    /// 31327 `ItemDecomposeReq`: dismantles validated bag instances into configured returns.
    /// Gear matches EquipReturnConfig by rank/quality and stored entry/special counts, with
    /// the ordinary ItemConfig yield as fallback when no equipment row matches.
    pub(crate) async fn decompose_item(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = match ItemDecomposeReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad ItemDecomposeReq".into()),
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let data = self.world_data.data().clone();
        if req.is_lapse_decompose {
            self.send_game(
                session_id,
                msg_id::DECOMPOSE_ITEM,
                &ItemDecomposeResp {
                    result: ERROR_FEATURE_UNAVAILABLE,
                },
            );
            return Ok(());
        }
        if !self.role_function_open(role, 2602) {
            self.send_game(
                session_id,
                msg_id::DECOMPOSE_ITEM,
                &ItemDecomposeResp {
                    result: ERROR_FEATURE_UNAVAILABLE,
                },
            );
            return Ok(());
        }
        let requested: Vec<(i64, i32)> = req.decompose_item.into_iter().collect();
        let (items, currency) =
            match decompose_exchange(&data, &role.items, &role.currency, &requested) {
                Ok(exchange) => exchange,
                Err(result) => {
                    self.send_game(
                        session_id,
                        msg_id::DECOMPOSE_ITEM,
                        &ItemDecomposeResp { result },
                    );
                    return Ok(());
                }
            };
        let role_id = role.row.id;
        if let Err(error) = self
            .roles
            .save_bag(role_id, items.clone(), currency.clone())
            .await
        {
            warn!(role = role_id, %error, "item decompose save failed");
            self.send_game(
                session_id,
                msg_id::DECOMPOSE_ITEM,
                &ItemDecomposeResp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(());
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.items = items;
            role.currency = currency;
        }
        self.send_items_sync(session_id).await;
        self.send_game(
            session_id,
            msg_id::DECOMPOSE_ITEM,
            &ItemDecomposeResp { result: 0 },
        );
        Ok(())
    }

    /// 31328 `ItemAutoDecomposeSettingReq`: validate and replace one tab's saved filters.
    /// Automatic dismantling is not applied by this handler; it only persists the setting,
    /// publishes it in 5009 field 80 and then replies (`EquipmentService.AutoDecomposeSettingAsync`).
    pub(crate) async fn auto_decompose_setting(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = match ItemAutoDecomposeSettingReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad ItemAutoDecomposeSettingReq".into()),
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let data = self.world_data.data().clone();
        let mut next = role.auto_decompose.clone();
        let validation = validate_auto_decompose_setting(&data, &req);
        let result = match validation {
            Ok(()) if !self.role_function_open(role, 2602) => ERROR_FEATURE_UNAVAILABLE,
            Ok(()) => {
                next.tab_option_setting.insert(req.tab_id, req.clone());
                let blob = next.encode_to_vec();
                if let Err(error) = self.roles.save_auto_decompose(role.row.id, blob).await {
                    warn!(role = role.row.id, %error, "auto-decompose setting save failed");
                    ERROR_PARAMETER
                } else {
                    if let Some(role) = self
                        .sessions
                        .get_mut(&session_id)
                        .and_then(|session| session.role.as_mut())
                    {
                        role.auto_decompose = next;
                    }
                    0
                }
            }
            Err(result) => result,
        };
        if result == 0 {
            self.send_items_sync(session_id).await;
        }
        self.send_game(
            session_id,
            msg_id::AUTO_DECOMPOSE_SETTING,
            &ItemAutoDecomposeSettingResp { result },
        );
        Ok(())
    }

    /// 31329 `ItemLockDecomposeReq`: set (never toggle) protection on an owned instance.
    /// The commit precedes the owning dataset sync and then the reply. Missing instances
    /// return 150 without changing either live or persisted state.
    pub(crate) async fn lock_decompose_item(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = match ItemLockDecomposeReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad ItemLockDecomposeReq".into()),
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let mut result = 0;
        let (items, grid) =
            match lock_decompose_protection(&role.items, req.item_guid, req.is_locked) {
                Ok(staged) => staged,
                Err(result) => {
                    self.send_game(
                        session_id,
                        msg_id::ITEM_LOCK_DECOMPOSE,
                        &ItemLockDecomposeResp {
                            result,
                            item_guid: req.item_guid,
                            is_locked: false,
                        },
                    );
                    return Ok(());
                }
            };
        if let Err(error) = self
            .roles
            .save_bag(role.row.id, items.clone(), role.currency.clone())
            .await
        {
            warn!(role = role.row.id, %error, "item decompose lock save failed");
            result = ERROR_PARAMETER;
        } else if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.items = items;
        }
        if result == 0 {
            if grid > 0 {
                self.send_equip_sync(session_id);
            } else {
                self.send_items_sync(session_id).await;
            }
        }
        self.send_game(
            session_id,
            msg_id::ITEM_LOCK_DECOMPOSE,
            &ItemLockDecomposeResp {
                result,
                item_guid: req.item_guid,
                is_locked: result == 0 && req.is_locked,
            },
        );
        Ok(())
    }

    /// Item action 203 (`ApplyUseEffectsAsync`): the same placement/publication path as
    /// skill buffs, with the item user as source and once per use regardless of itemCount.
    pub(crate) fn apply_item_buffs(&mut self, session_id: u64, buffs: &[i32], now: u64) {
        if buffs.is_empty() {
            return;
        }
        let source = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                let id = role.row.id;
                (id, player_periodic_source(role))
            });
        let Some((source_id, periodic_source)) = source else {
            return;
        };
        let data = self.world_data.data().clone();
        let mut changes = Vec::new();
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            for &config_id in buffs {
                changes.push(add_buff(
                    &mut role.buffs,
                    &data,
                    BuffPlacement {
                        config_id,
                        duration_ms: 0,
                        source_id,
                        shield_per_pile: 0,
                        periodic_source: Some(periodic_source),
                    },
                    &mut self.buff_serial,
                    now,
                ));
            }
        }
        let removed: Vec<i64> = changes
            .iter()
            .flat_map(|change| change.removed.iter().copied())
            .collect();
        self.publish_buff_removed(session_id, &removed);
        for change in &changes {
            if let Some(buff) = &change.added {
                self.publish_buff_added(session_id, buff);
            }
        }
        if changes.iter().any(|change| change.added.is_some()) {
            self.rebuild_player_properties(session_id);
            self.publish_player_stats(session_id, false);
        }
    }

    /// 31401 `EquipAppraiseReq`: validates the whole batch, preserves existing base rolls,
    /// adds entries/specials and commits before publishing 5009 and the full item replies.
    pub(crate) async fn appraise_equip(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = match EquipAppraiseReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad EquipAppraiseReq".into()),
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let data = self.world_data.data().clone();
        if !self.role_function_open(role, 7) {
            self.send_game(
                session_id,
                msg_id::APPRAISE_EQUIP,
                &EquipAppraiseResp {
                    result: ERROR_FEATURE_UNAVAILABLE,
                    appraise_result: Vec::new(),
                },
            );
            return Ok(());
        }
        let (items, appraised) =
            match appraise_equipment(&data, &role.items, &req.item_guids, |max| {
                if max == 0 {
                    0
                } else {
                    rand::thread_rng().gen_range(0..max)
                }
            }) {
                Ok(staged) => staged,
                Err(result) => {
                    self.send_game(
                        session_id,
                        msg_id::APPRAISE_EQUIP,
                        &EquipAppraiseResp {
                            result,
                            appraise_result: Vec::new(),
                        },
                    );
                    return Ok(());
                }
            };
        let role_id = role.row.id;
        if let Err(error) = self
            .roles
            .save_bag(role_id, items.clone(), role.currency.clone())
            .await
        {
            warn!(role = role_id, %error, "equipment appraisal save failed");
            self.send_game(
                session_id,
                msg_id::APPRAISE_EQUIP,
                &EquipAppraiseResp {
                    result: ERROR_PARAMETER,
                    appraise_result: Vec::new(),
                },
            );
            return Ok(());
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.items = items;
        }
        self.send_items_sync(session_id).await;
        self.send_game(
            session_id,
            msg_id::APPRAISE_EQUIP,
            &EquipAppraiseResp {
                result: 0,
                appraise_result: appraised,
            },
        );
        Ok(())
    }

    /// 31400 `EquipItemOprReq`: wears a bag item in an equipment grid or takes a worn one
    /// back (`CharacterInventoryService.EquipAsync`). The grid is kept on the item row, so a
    /// relog restores the worn set; the 5007 sync and the bag's 5009 precede the reply.
    /// The active saved plan follows every equip/unequip; the 31049 model publication is not ported.
    pub(crate) async fn equip_item(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let req = match EquipItemOprReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad EquipItemOprReq".into()),
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let data = self.world_data.data().clone();
        let mut items = role.items.clone();
        let mut result = 0;
        let mut pos = req.pos;
        let Some(index) = items.iter().position(|item| item.guid == req.item_guid) else {
            result = ERROR_ITEM_MISSING;
            let reply = EquipItemOprResp {
                result,
                opr: req.opr,
                pos,
                item_guid: req.item_guid,
                ..Default::default()
            };
            self.send_game(session_id, msg_id::EQUIP_OPR, &reply);
            return Ok(());
        };
        let equip = req.opr == 0;
        let entry = items[index].entry;
        if equip {
            let Some(row) = data.row("ItemConfig", i64::from(entry)) else {
                result = ERROR_ITEM_NO_CONFIG;
                let reply = EquipItemOprResp {
                    result,
                    opr: req.opr,
                    pos,
                    item_guid: req.item_guid,
                    ..Default::default()
                };
                self.send_game(session_id, msg_id::EQUIP_OPR, &reply);
                return Ok(());
            };
            if items[index].grid != 0 {
                result = ERROR_EQUIP_NOT_IN_BAG;
            } else if ro3_data::int(row, "_iType") != 5 {
                result = ERROR_NOT_EQUIPMENT;
            } else if items[index].attrs.get(&3) != Some(&1) {
                result = ERROR_EQUIP_NOT_APPRAISED;
            } else {
                let part = ro3_data::int(row, "_iEquipPart") as i32;
                let grids = equip_grids(part, dual_wields(&data, role.row.career));
                if grids.is_empty() {
                    result = ERROR_EQUIP_SLOT;
                } else if !grids.contains(&pos) {
                    pos = grids
                        .iter()
                        .copied()
                        .find(|grid| {
                            !items
                                .iter()
                                .any(|item| item.grid == *grid && item.pack == 2)
                        })
                        .unwrap_or(grids[0]);
                }
                if result == 0 {
                    result = equip_wear_error(role, row);
                }
                if result == 0 {
                    let leaving: Vec<i64> = items
                        .iter()
                        .filter(|item| {
                            item.grid > 0
                                && (item.grid == pos
                                    || part == 1 && item.grid == 2
                                    || pos == 2
                                        && item.grid == 1
                                        && item_part(&data, item.entry) == 1)
                        })
                        .map(|item| item.guid)
                        .collect();
                    let mut next_sorts: HashMap<i32, i64> = (1..=5)
                        .map(|pack| (pack, next_bag_sort(&items, pack)))
                        .collect();
                    for item in items.iter_mut() {
                        if leaving.contains(&item.guid) {
                            item.grid = 0;
                            if let Some(sort) = next_sorts.get_mut(&item.pack) {
                                item.sort = *sort;
                                *sort += 1;
                            }
                        }
                    }
                    items[index].grid = pos;
                    items[index].pack = 2;
                    for pack in 1..=5 {
                        let capacity = data
                            .row("BackpackConfig", pack)
                            .map_or(0, |row| ro3_data::int(row, "_iTabCapacity") as i32);
                        let occupied = |bag: &[ItemRow]| {
                            bag.iter()
                                .filter(|item| item.grid == 0 && item.pack == pack as i32)
                                .count() as i32
                        };
                        let before = occupied(&role.items);
                        let after = occupied(&items);
                        if (capacity <= 0 || after > capacity) && after > before {
                            result = ERROR_BAG_FULL;
                            break;
                        }
                    }
                }
            }
        } else if items[index].grid > 0 {
            pos = items[index].grid;
            let bag_pack = data
                .row("ItemConfig", i64::from(entry))
                .map_or(1, |row| config_pack(&data, row));
            let bag_count = items
                .iter()
                .filter(|item| item.grid == 0 && item.pack == bag_pack)
                .count() as i32;
            let capacity = data
                .row("BackpackConfig", i64::from(bag_pack))
                .map_or(0, |row| ro3_data::int(row, "_iTabCapacity") as i32);
            if bag_count >= capacity {
                result = ERROR_BAG_FULL;
            } else {
                items[index].grid = 0;
                items[index].pack = bag_pack;
                items[index].sort = next_bag_sort(&items, bag_pack);
                result = 0;
            }
        }
        if result == 0 {
            let mut next_levels = role.equip_levels.clone();
            let current = next_levels.current_equip_plan;
            record_worn(&data, &mut next_levels, current, &items);
            let blob = serde_json::to_vec(&next_levels).expect("equipment plans serialize");
            if let Err(error) = self
                .roles
                .save_equip_upgrade(role.row.id, items.clone(), role.currency.clone(), blob)
                .await
            {
                warn!(role = role.row.id, %error, "equip save failed");
                result = ERROR_PARAMETER;
            } else if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                role.items = items.clone();
                role.equip_levels = next_levels;
            }
        }
        let item = items.iter().find(|item| item.guid == req.item_guid);
        let (strengthen_effect_lv, refine_effect_lv) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                (
                    resonance_row(
                        &data,
                        "StrengthenEffectTable",
                        &role.items,
                        &role.equip_levels,
                    )
                    .map_or(0, |(_, effect)| effect),
                    resonance_row(
                        &data,
                        "RefiningEffectTable",
                        &role.items,
                        &role.equip_levels,
                    )
                    .map_or(0, |(_, effect)| effect),
                )
            })
            .unwrap_or_default();
        let reply = EquipItemOprResp {
            result,
            opr: req.opr,
            pos,
            item_guid: req.item_guid,
            strengthen_effect_lv,
            refine_effect_lv,
            item: (result == 0)
                .then(|| item.map(|item| item_base_info(self.world_data.data(), item)))
                .flatten(),
        };
        if result == 0 {
            self.send_items_sync(session_id).await;
            self.send_equip_sync(session_id);
            self.request_task_settle(session_id);
        }
        self.send_game(session_id, msg_id::EQUIP_OPR, &reply);
        if result == 0 {
            self.send_skill_sync(session_id);
            self.rebuild_player_properties(session_id);
            self.publish_player_stats(session_id, true);
            self.publish_power(session_id, false).await;
        }
        Ok(())
    }

    /// 31406: validate the whole insert before atomically moving one card into its socket.
    pub(crate) async fn insert_card(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let req = match EquipmentCardInsertReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad EquipmentCardInsertReq".into()),
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let data = self.world_data.data().clone();
        let staged = cards::plan_insert(
            &data,
            role,
            req.card_guid,
            req.equip_pos,
            req.slot_index,
            self.config.server_open_time_secs,
        );
        let items = match staged {
            Ok(items) => items,
            Err(result) => {
                self.send_game(
                    session_id,
                    msg_id::INSERT_CARD,
                    &EquipmentCardInsertResp {
                        result,
                        equip_pos: req.equip_pos,
                        card_guid: req.card_guid,
                        slot_index: req.slot_index,
                        card_info: None,
                    },
                );
                return Ok(());
            }
        };
        let role_id = role.row.id;
        let currency = role.currency.clone();
        if let Err(error) = self.roles.save_bag(role_id, items.clone(), currency).await {
            warn!(role = role_id, %error, "card insert save failed");
            self.send_game(
                session_id,
                msg_id::INSERT_CARD,
                &EquipmentCardInsertResp {
                    result: ERROR_UNKNOWN,
                    equip_pos: req.equip_pos,
                    card_guid: req.card_guid,
                    slot_index: req.slot_index,
                    card_info: None,
                },
            );
            return Ok(());
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.items = items;
        }
        self.send_items_sync(session_id).await;
        self.send_skill_sync(session_id);
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, true);
        self.publish_power(session_id, false).await;
        let committed = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .and_then(|role| {
                role.items
                    .iter()
                    .find(|item| item.grid == cards::socket_grid(req.equip_pos, req.slot_index))
            });
        let committed_guid = committed.map_or(req.card_guid, |item| item.guid);
        let info = committed.map(|item| item_base_info(&data, item));
        self.send_game(
            session_id,
            msg_id::INSERT_CARD,
            &EquipmentCardInsertResp {
                result: 0,
                equip_pos: req.equip_pos,
                card_guid: committed_guid,
                slot_index: req.slot_index,
                card_info: info,
            },
        );
        Ok(())
    }

    /// 31407: return a socketed card to its bag pack, merging an identical unlocked stack.
    pub(crate) async fn remove_card(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let req = match EquipmentCardRemoveReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad EquipmentCardRemoveReq".into()),
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let data = self.world_data.data().clone();
        let staged = cards::plan_remove(&data, role, req.equip_pos, req.slot_index);
        let (items, back) = match staged {
            Ok(result) => result,
            Err(result) => {
                self.send_game(
                    session_id,
                    msg_id::REMOVE_CARD,
                    &EquipmentCardRemoveResp {
                        result,
                        equip_pos: req.equip_pos,
                        slot_index: req.slot_index,
                        card_guid: 0,
                    },
                );
                return Ok(());
            }
        };
        let role_id = role.row.id;
        if let Err(error) = self
            .roles
            .save_bag(role_id, items.clone(), role.currency.clone())
            .await
        {
            warn!(role = role_id, %error, "card remove save failed");
            self.send_game(
                session_id,
                msg_id::REMOVE_CARD,
                &EquipmentCardRemoveResp {
                    result: ERROR_UNKNOWN,
                    equip_pos: req.equip_pos,
                    slot_index: req.slot_index,
                    card_guid: 0,
                },
            );
            return Ok(());
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.items = items;
        }
        self.send_items_sync(session_id).await;
        self.send_skill_sync(session_id);
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, true);
        self.publish_power(session_id, false).await;
        self.send_game(
            session_id,
            msg_id::REMOVE_CARD,
            &EquipmentCardRemoveResp {
                result: 0,
                equip_pos: req.equip_pos,
                slot_index: req.slot_index,
                card_guid: back,
            },
        );
        Ok(())
    }

    /// 31408: atomically move or swap a card, publishing full inventory/stats/power before reply.
    pub(crate) async fn transfer_card(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = match EquipmentCardTransferReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad EquipmentCardTransferReq".into()),
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let data = self.world_data.data().clone();
        let src = (req.src_equip_pos, req.src_equip_slot);
        let dst = (req.dest_equip_pos, req.dest_equip_slot);
        let reply = EquipmentCardTransferResp {
            result: 0,
            src_equip_pos: src.0,
            src_equip_slot: src.1,
            dest_equip_pos: dst.0,
            dest_equip_slot: dst.1,
            ..Default::default()
        };
        let items =
            match cards::plan_transfer(&data, role, src, dst, self.config.server_open_time_secs) {
                Ok(items) => items,
                Err(result) => {
                    self.send_game(
                        session_id,
                        msg_id::TRANSFER_CARD,
                        &EquipmentCardTransferResp { result, ..reply },
                    );
                    return Ok(());
                }
            };
        let source_guid = role
            .items
            .iter()
            .find(|item| item.grid == cards::socket_grid(src.0, src.1))
            .expect("validated source")
            .guid;
        let destination_guid = role
            .items
            .iter()
            .find(|item| item.grid == cards::socket_grid(dst.0, dst.1))
            .map(|item| item.guid);
        let role_id = role.row.id;
        if let Err(error) = self
            .roles
            .save_bag(role_id, items.clone(), role.currency.clone())
            .await
        {
            warn!(role = role_id, %error, "card transfer save failed");
            self.send_game(
                session_id,
                msg_id::TRANSFER_CARD,
                &EquipmentCardTransferResp {
                    result: ERROR_UNKNOWN,
                    ..reply
                },
            );
            return Ok(());
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.items = items;
        }
        self.send_items_sync(session_id).await;
        self.send_skill_sync(session_id);
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, true);
        self.publish_power(session_id, false).await;
        let src_card_info = destination_guid.and_then(|guid| {
            self.sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .and_then(|role| role.items.iter().find(|item| item.guid == guid))
                .map(|item| item_base_info(&data, item))
        });
        let dest_card_info = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .and_then(|role| role.items.iter().find(|item| item.guid == source_guid))
            .map(|item| item_base_info(&data, item));
        self.send_game(
            session_id,
            msg_id::TRANSFER_CARD,
            &EquipmentCardTransferResp {
                src_card_info,
                dest_card_info,
                ..reply
            },
        );
        Ok(())
    }

    /// 31411: validate every target socket, then return all socketed cards to the bag and
    /// place the first exact saved instances. Items and the plan blob commit together.
    pub(crate) async fn switch_card_plan(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = match CardSwitchPlanReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad CardSwitchPlanReq".into()),
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let data = self.world_data.data().clone();
        let mut current = role.card_plans.current_plan;
        let mut result = 0;
        let mut changed = false;
        match cards::plans::switch_plan(
            &data,
            role,
            req.target_index,
            self.config.server_open_time_secs,
        ) {
            Err(error) => result = error,
            Ok((items, plans)) if req.target_index != role.card_plans.current_plan => {
                let role_id = role.row.id;
                let blob = cards::plans::storage_blob(plans.clone());
                if let Err(error) = self
                    .roles
                    .save_card_state(role_id, items.clone(), role.currency.clone(), blob)
                    .await
                {
                    warn!(role = role_id, %error, "card plan switch save failed");
                    result = ERROR_UNKNOWN;
                } else {
                    if let Some(role) = self
                        .sessions
                        .get_mut(&session_id)
                        .and_then(|session| session.role.as_mut())
                    {
                        role.items = items;
                        role.card_plans = plans;
                    }
                    current = req.target_index;
                    changed = true;
                }
            }
            Ok(_) => {}
        }
        if changed {
            self.send_items_sync(session_id).await;
            self.send_skill_sync(session_id);
            self.rebuild_player_properties(session_id);
            self.publish_player_stats(session_id, true);
            self.send_card_plan_sync(session_id);
        }
        self.send_game(
            session_id,
            msg_id::SWITCH_CARD_PLAN,
            &CardSwitchPlanResp {
                result,
                current_plan: current,
            },
        );
        if result == 0 && changed {
            self.publish_power(session_id, false).await;
        }
        Ok(())
    }

    /// 31412: validate a Unicode plan name, persist it, then publish 5026 before the reply.
    pub(crate) async fn rename_card_plan(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = match StorageholeChangeNameReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad StorageholeChangeNameReq".into()),
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let (_, name_max) = cards::plans::limits(self.world_data.data());
        let valid = role
            .card_plans
            .storage_plans
            .contains_key(&req.target_index)
            && !req.name.trim().is_empty()
            && req.name.chars().count() <= name_max;
        let mut result = 0;
        if valid {
            let mut plans = role.card_plans.clone();
            if let Some(plan) = plans.storage_plans.get_mut(&req.target_index) {
                plan.plan_name = req.name.clone();
            }
            let role_id = role.row.id;
            if let Err(error) = self
                .roles
                .save_card_plans(role_id, cards::plans::storage_blob(plans.clone()))
                .await
            {
                warn!(role = role_id, %error, "card plan rename save failed");
                result = ERROR_UNKNOWN;
            } else {
                if let Some(role) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    role.card_plans = plans;
                }
                self.send_card_plan_sync(session_id);
            }
        } else {
            result = ERROR_PARAMETER;
        }
        self.send_game(
            session_id,
            msg_id::CHANGE_CARD_PLAN_NAME,
            &StorageholeChangeNameResp { result },
        );
        Ok(())
    }

    /// 31404: strengthen a grid by up to five levels, paying every intermediate row's
    /// `_kDeplete`. The level belongs to the grid and may be raised while it is empty.
    pub(crate) async fn strengthen_equipment(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = match StrengthenEquipmentReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad StrengthenEquipmentReq".into()),
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let data = self.world_data.data().clone();
        let grid = req.equip_pos;
        let before = role.equip_levels.strength.get(&grid).copied().unwrap_or(0);
        let mut result = 0;
        let mut next_levels = role.equip_levels.clone();
        let mut costs = Vec::new();
        match strengthen_plan(
            &data,
            &role.equip_levels,
            grid,
            req.strengthen_num,
            role.row.level,
        ) {
            Ok((levels, planned)) => {
                next_levels = levels;
                costs = planned;
            }
            Err(error) => result = error,
        }
        let mut exchange = None;
        if result == 0 {
            match pay_exchange_costs(&data, &role.items, &role.currency, &costs) {
                Ok(paid) => exchange = Some(paid),
                Err(_) => result = ERROR_STRENGTHEN_MATERIALS,
            }
        }
        if result == 0 {
            let (items, currency) = exchange.expect("paid exchange");
            let role_id = role.row.id;
            let blob = serde_json::to_vec(&next_levels).expect("equipment levels serialize");
            if let Err(error) = self
                .roles
                .save_equip_upgrade(role_id, items.clone(), currency.clone(), blob)
                .await
            {
                warn!(role = role_id, %error, "equipment strengthen save failed");
                result = ERROR_STRENGTHEN_MATERIALS;
            } else if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                role.items = items;
                role.currency = currency;
                role.equip_levels = next_levels.clone();
            }
        }
        let level = if result == 0 {
            next_levels.strength.get(&grid).copied().unwrap_or(before)
        } else {
            before
        };
        let effect = resonance_row(
            &data,
            "StrengthenEffectTable",
            self.sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .map(|role| role.items.as_slice())
                .unwrap_or_default(),
            &self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .map(|role| role.equip_levels.clone())
                .unwrap_or_default(),
        )
        .map_or(0, |(_, effect)| effect);
        // Reply before 5007: the client judges the success animation against the old level.
        self.send_game(
            session_id,
            msg_id::STRENGTHEN_EQUIP,
            &StrengthenEquipmentRsp {
                result,
                equip_pos: req.equip_pos,
                strengthen_lv: level,
                strengthen_effect_lv: effect,
            },
        );
        if result == 0 {
            self.publish_equipment_upgrade(session_id).await;
        }
        Ok(())
    }

    /// 31405: one refine attempt. A paid failure leaves `refine_lv` unset and publishes the
    /// real grid levels before the bag redraw, matching `EquipmentService.RefineAsync`.
    pub(crate) async fn refine_equipment(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = match RefineEquipmentReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad RefineEquipmentReq".into()),
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let data = self.world_data.data().clone();
        let grid = req.equip_pos;
        let before = role.equip_levels.refine.get(&grid).copied().unwrap_or(0);
        let mut rng = rand::thread_rng();
        let mut result = 0;
        let mut plan = None;
        match refine_plan(
            &data,
            &role.equip_levels,
            grid,
            role.row.level,
            &req.extra_items,
            rng.gen_range(0..10_000),
            rng.gen_range(0..10_000),
        ) {
            Ok(planned) => plan = Some(planned),
            Err(error) => result = error,
        }
        let mut exchange = None;
        if let Some(plan) = &plan {
            match pay_exchange_costs(&data, &role.items, &role.currency, &plan.costs) {
                Ok(paid) => exchange = Some(paid),
                Err(_) => result = ERROR_REFINE_MATERIALS,
            }
        }
        let mut paid_failure = false;
        if result == 0 {
            let plan = plan.expect("planned refine");
            let (items, currency) = exchange.expect("paid refine");
            let role_id = role.row.id;
            let blob = serde_json::to_vec(&plan.levels).expect("equipment levels serialize");
            if let Err(error) = self
                .roles
                .save_equip_upgrade(role_id, items.clone(), currency.clone(), blob)
                .await
            {
                warn!(role = role_id, %error, "equipment refine save failed");
                result = ERROR_REFINE_MATERIALS;
            } else if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                role.items = items;
                role.currency = currency;
                role.equip_levels = plan.levels.clone();
                paid_failure = !plan.success;
            }
            if result == 0 {
                info!(
                    role = role_id,
                    grid,
                    before,
                    success = plan.success,
                    protect = plan.protect,
                    bonus = plan.bonus,
                    "equipment refined"
                );
            }
        }
        let Some(current) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let level = current
            .equip_levels
            .refine
            .get(&grid)
            .copied()
            .unwrap_or(before);
        let luck = current.equip_levels.luck.get(&grid).copied().unwrap_or(0);
        let effect = resonance_row(
            &data,
            "RefiningEffectTable",
            &current.items,
            &current.equip_levels,
        )
        .map_or(0, |(_, effect)| effect);
        self.send_game(
            session_id,
            msg_id::REFINE_EQUIP,
            &RefineEquipmentRsp {
                result,
                equip_pos: req.equip_pos,
                refine_lv: if result == 0 && paid_failure {
                    0
                } else {
                    level
                },
                refine_effect_lv: effect,
                refine_lucky_add: luck,
            },
        );
        if result == 0 {
            if paid_failure {
                self.send_equip_sync(session_id);
            }
            self.publish_equipment_upgrade(session_id).await;
        }
        Ok(())
    }

    /// 31413: validate the whole target set, then swap worn/bag instances and the selected
    /// plan in one commit. The 5009/5007 datasets precede the reply; stats/power follow it.
    pub(crate) async fn switch_equipment_plan(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = match EquipSwitchPlanReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad EquipSwitchPlanReq".into()),
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let data = self.world_data.data().clone();
        let mut result = 0;
        let mut current = role.equip_levels.current_equip_plan;
        let mut changed = false;
        if let Some(target) = role.equip_levels.equip_plans.get(&req.target_index) {
            if let Err(error) = equipment_plan_placements(&data, target, &role.items, role) {
                result = error;
            }
        }
        if !role
            .equip_levels
            .equip_plans
            .contains_key(&req.target_index)
        {
            result = ERROR_PARAMETER;
        } else if result == 0 && req.target_index != current {
            let target = &role.equip_levels.equip_plans[&req.target_index];
            match equipment_plan_placements(&data, target, &role.items, role) {
                Err(error) => result = error,
                Ok(incoming) => {
                    let outgoing: Vec<i64> = role
                        .items
                        .iter()
                        .filter(|item| {
                            item.pack == 2
                                && item.grid > 0
                                && item.grid <= 8
                                && !incoming.contains_key(&item.guid)
                        })
                        .map(|item| item.guid)
                        .collect();
                    let bag = role
                        .items
                        .iter()
                        .filter(|item| item.grid == 0 && item.pack == 2)
                        .count() as i32;
                    let leaving_bag = incoming
                        .keys()
                        .filter(|guid| {
                            role.items
                                .iter()
                                .find(|item| item.guid == **guid)
                                .is_some_and(|item| item.grid == 0)
                        })
                        .count() as i32;
                    let projected = bag + outgoing.len() as i32 - leaving_bag;
                    let capacity = data
                        .row("BackpackConfig", 2)
                        .map_or(0, |row| ro3_data::int(row, "_iTabCapacity") as i32);
                    if projected > capacity && projected > bag {
                        result = ERROR_BAG_FULL;
                    } else {
                        let mut items = role.items.clone();
                        let mut levels = role.equip_levels.clone();
                        record_worn(&data, &mut levels, current, &items);
                        for guid in outgoing {
                            let pack = items
                                .iter()
                                .find(|item| item.guid == guid)
                                .expect("worn item")
                                .pack;
                            let sort = next_bag_sort(&items, pack);
                            let item = items
                                .iter_mut()
                                .find(|item| item.guid == guid)
                                .expect("worn item");
                            item.grid = 0;
                            item.sort = sort;
                        }
                        for (guid, grid) in incoming {
                            items
                                .iter_mut()
                                .find(|item| item.guid == guid)
                                .expect("planned item")
                                .grid = grid;
                        }
                        levels.current_equip_plan = req.target_index;
                        record_worn(&data, &mut levels, req.target_index, &items);
                        let blob = serde_json::to_vec(&levels).expect("equipment plans serialize");
                        match self
                            .roles
                            .save_equip_upgrade(
                                role.row.id,
                                items.clone(),
                                role.currency.clone(),
                                blob,
                            )
                            .await
                        {
                            Ok(()) => {
                                if let Some(role) = self
                                    .sessions
                                    .get_mut(&session_id)
                                    .and_then(|session| session.role.as_mut())
                                {
                                    role.items = items;
                                    role.equip_levels = levels;
                                }
                                current = req.target_index;
                                changed = true;
                            }
                            Err(error) => {
                                warn!(role = role.row.id, %error, "equipment plan switch save failed");
                                result = ERROR_UNKNOWN;
                            }
                        }
                    }
                }
            }
        }
        if changed {
            self.send_items_sync(session_id).await;
            self.send_equip_sync(session_id);
            self.request_task_settle(session_id);
        }
        self.send_game(
            session_id,
            msg_id::SWITCH_EQUIP_PLAN,
            &EquipSwitchPlanResp {
                result,
                current_plan: current,
            },
        );
        if result == 0 {
            self.send_skill_sync(session_id);
            self.rebuild_player_properties(session_id);
            self.publish_player_stats(session_id, false);
            self.publish_power(session_id, false).await;
        }
        Ok(())
    }

    /// 31414: persist a plan's validated Unicode name and publish 5007 before the reply.
    pub(crate) async fn rename_equipment_plan(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = match EquipChangePlanNameReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad EquipChangePlanNameReq".into()),
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let valid = role
            .equip_levels
            .equip_plans
            .contains_key(&req.target_index)
            && !req.name.trim().is_empty()
            && !req.name.chars().any(char::is_control)
            && req.name.chars().count() <= EQUIP_PLAN_NAME_LIMIT;
        let mut result = if valid { 0 } else { ERROR_PARAMETER };
        if valid {
            let mut levels = role.equip_levels.clone();
            levels
                .equip_plans
                .get_mut(&req.target_index)
                .expect("validated plan")
                .plan_name = req.name;
            let blob = serde_json::to_vec(&levels).expect("equipment plans serialize");
            match self
                .roles
                .save_equip_upgrade(role.row.id, role.items.clone(), role.currency.clone(), blob)
                .await
            {
                Ok(()) => {
                    if let Some(role) = self
                        .sessions
                        .get_mut(&session_id)
                        .and_then(|session| session.role.as_mut())
                    {
                        role.equip_levels = levels;
                    }
                    self.send_equip_sync(session_id);
                }
                Err(error) => {
                    warn!(role = role.row.id, %error, "equipment plan rename save failed");
                    result = ERROR_UNKNOWN;
                }
            }
        }
        self.send_game(
            session_id,
            msg_id::CHANGE_EQUIP_PLAN_NAME,
            &EquipChangePlanNameResp { result },
        );
        Ok(())
    }

    /// 31409: pay one rank/subtype recipe and create unappraised gear. The weighted
    /// quality draw and pity counters commit atomically with the material exchange.
    pub(crate) async fn craft_equipment(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = match EquipCraftReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad EquipCraftReq".into()),
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let data = self.world_data.data().clone();
        let mut result = if craft::recipe(&data, req.rank, req.subtype).is_none() {
            craft::ERROR_PARAMETER
        } else {
            let context = FunctionContext {
                data: &data,
                role: &role.row,
                items: &role.items,
                currency: &role.currency,
                task_book: role.task_book.as_ref().map(|(book, _)| book),
                server_start_secs: self.config.server_open_time_secs,
                now_secs: self.clock.now_secs(),
            };
            if function_open(&context, 43, 0) {
                0
            } else {
                ERROR_FEATURE_UNAVAILABLE
            }
        };
        let mut made = None;
        let mut next_levels = role.equip_levels.clone();
        if result == 0 {
            let recipe_id = i32::try_from(ro3_data::int(
                craft::recipe(&data, req.rank, req.subtype).expect("validated recipe"),
                "_iID",
            ))
            .unwrap_or(0);
            let counter = next_levels.craft_info.get(&recipe_id);
            match craft::plan(
                &data,
                req.rank,
                req.subtype,
                counter,
                next_levels
                    .craft_rank_count
                    .get(&req.rank)
                    .copied()
                    .unwrap_or(0),
                &mut rand::thread_rng(),
            ) {
                Ok(plan) => {
                    match pay_exchange_costs(&data, &role.items, &role.currency, &plan.cost) {
                        Ok((mut items, mut currency)) => {
                            if grant_items(
                                &data,
                                &mut items,
                                &mut currency,
                                &[(i64::from(plan.entry), 1)],
                            ) == 0
                            {
                                result = craft::ERROR_MATERIALS;
                            } else {
                                made = items
                                    .iter()
                                    .rev()
                                    .find(|item| item.entry == plan.entry)
                                    .cloned();
                                next_levels.craft_info.insert(plan.recipe_id, plan.counter);
                                next_levels
                                    .craft_rank_count
                                    .insert(plan.rank, plan.rank_count);
                                let role_id = role.row.id;
                                let blob = serde_json::to_vec(&next_levels)
                                    .expect("equipment levels serialize");
                                match self
                                    .roles
                                    .save_equip_upgrade(
                                        role_id,
                                        items.clone(),
                                        currency.clone(),
                                        blob,
                                    )
                                    .await
                                {
                                    Ok(()) => {
                                        if let Some(role) = self
                                            .sessions
                                            .get_mut(&session_id)
                                            .and_then(|session| session.role.as_mut())
                                        {
                                            role.items = items;
                                            role.currency = currency;
                                            role.equip_levels = next_levels;
                                        }
                                    }
                                    Err(error) => {
                                        warn!(role = role_id, %error, "equipment craft save failed");
                                        result = ERROR_UNKNOWN;
                                    }
                                }
                            }
                        }
                        Err(_) => result = craft::ERROR_MATERIALS,
                    }
                }
                Err(error) => result = error,
            }
        }
        let item = made
            .as_ref()
            .filter(|_| result == 0)
            .map(|item| item_base_info(&data, item));
        if result == 0 {
            self.send_items_sync(session_id).await;
        }
        self.send_game(
            session_id,
            msg_id::CRAFT_EQUIP,
            &EquipCraftResp { result, item },
        );
        if result == 0 {
            self.send_equip_sync(session_id);
        }
        Ok(())
    }

    /// 31415: consume one exact scroll guid and its configured cost, installing a rolled
    /// enchant. Both bag and worn gear are valid; only worn gear changes stats and power.
    pub(crate) async fn enchant_equipment(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = match EnchantReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad EnchantReq".into()),
        };
        if self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_none()
        {
            return Ok(());
        }
        let data = self.world_data.data().clone();
        let mut rng = rand::thread_rng();
        let mut result = 0;
        let mut installed = 0;
        let mut worn = false;
        if let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        {
            let context = FunctionContext {
                data: &data,
                role: &role.row,
                items: &role.items,
                currency: &role.currency,
                task_book: role.task_book.as_ref().map(|(book, _)| book),
                server_start_secs: self.config.server_open_time_secs,
                now_secs: self.clock.now_secs(),
            };
            if !function_open(&context, 7, 0) || !function_open(&context, 83, 0) {
                result = ERROR_FEATURE_UNAVAILABLE;
            } else {
                match enchant::plan(
                    &data,
                    &role.items,
                    req.equip_guid,
                    req.item_guid,
                    self.clock.now_secs(),
                    &mut rng,
                ) {
                    Ok(plan) => {
                        let mut items = role.items.clone();
                        let scroll = items.iter().position(|item| item.guid == req.item_guid);
                        if let Some(index) = scroll {
                            items[index].stack -= 1;
                            if items[index].stack == 0 {
                                items.remove(index);
                            }
                        }
                        match pay_exchange_costs(&data, &items, &role.currency, &plan.cost) {
                            Ok((mut paid, currency)) => {
                                let mut enchanted = role
                                    .items
                                    .iter()
                                    .find(|item| item.guid == plan.equip_guid)
                                    .expect("validated equipment")
                                    .clone();
                                if plan.replacement != 0 {
                                    enchanted.enchantments.remove(&plan.replacement);
                                }
                                enchanted
                                    .enchantments
                                    .insert(plan.installed, plan.enchantment);
                                worn = enchanted.grid > 0;
                                paid.retain(|item| item.guid != plan.equip_guid);
                                paid.push(enchanted);
                                let role_id = role.row.id;
                                match self
                                    .roles
                                    .save_bag(role_id, paid.clone(), currency.clone())
                                    .await
                                {
                                    Ok(()) => {
                                        if let Some(role) = self
                                            .sessions
                                            .get_mut(&session_id)
                                            .and_then(|session| session.role.as_mut())
                                        {
                                            role.items = paid;
                                            role.currency = currency;
                                        }
                                        installed = plan.installed;
                                    }
                                    Err(error) => {
                                        warn!(role = role_id, %error, "equipment enchant save failed");
                                        result = ERROR_UNKNOWN;
                                    }
                                }
                            }
                            Err(_) => result = enchant::ERROR_MATERIALS,
                        }
                    }
                    Err(error) => result = error,
                }
            }
        }
        if result == 0 {
            self.send_items_sync(session_id).await;
            if worn {
                self.send_equip_sync(session_id);
            }
        }
        self.send_game(
            session_id,
            msg_id::ENCHANT_EQUIP,
            &EnchantResp {
                result,
                enchant_id: installed,
                r#type: i32::from(result == 0),
            },
        );
        if result == 0 && worn {
            self.rebuild_player_properties(session_id);
            self.publish_player_stats(session_id, false);
            self.publish_power(session_id, false).await;
        }
        Ok(())
    }

    /// Paid upgrade follow-ups: 5009, full 5007, properties and power (`AfterUpgradeAsync`).
    pub(crate) async fn publish_equipment_upgrade(&mut self, session_id: u64) {
        self.send_items_sync(session_id).await;
        self.send_equip_sync(session_id);
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, true);
        self.publish_power(session_id, false).await;
    }
}
