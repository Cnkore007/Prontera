//! Kill reward settlement, dungeon completion/recovery, matchmaking, entry, leave, and sync.

use super::*;

impl LoopState {
    /// Rolls the EXP of the kills this tick landed, commits it, then syncs the client
    /// (`RewardService.CommitKillAsync`/`AddExpAsync`).
    pub(crate) async fn settle_kill_rewards(&mut self) {
        let kills = std::mem::take(&mut self.pending_kill_rewards);
        for kill in kills {
            self.settle_kill_reward(kill).await;
        }
        let completions = std::mem::take(&mut self.pending_dungeon_completions);
        for instance_id in completions {
            self.complete_dungeon_instance(instance_id).await;
        }
        let failures = std::mem::take(&mut self.dungeon_rt.pending_dungeon_failures);
        for instance_id in failures {
            self.fail_dungeon_instance(instance_id);
        }
    }

    pub(crate) fn fail_dungeon_instance(&mut self, instance_id: i64) {
        if !self.completed_instances.insert(instance_id) {
            return;
        }
        let members: Vec<(u64, i64)> = self
            .sessions
            .iter()
            .filter_map(|(session_id, session)| {
                let role = session.role.as_ref()?;
                (role.instance_id == instance_id).then_some((*session_id, role.row.id))
            })
            .collect();
        let scene = members
            .first()
            .and_then(|(session, _)| self.sessions.get(session))
            .and_then(|session| session.role.as_ref())
            .map(|role| role.scene)
            .unwrap_or(0);
        self.clear_instance_actors(instance_id);
        for (session, _) in members {
            self.send_game(
                session,
                msg_id::DUNGEON_RESULT,
                &DungeonResNotify {
                    dungeon_entry: scene,
                    res: ro3_proto::romsg::DungeonRes::Fail as i32,
                    ..Default::default()
                },
            );
        }
    }

    pub(crate) async fn recover_dungeon_settlements(&mut self, session_id: u64) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        let journals = match self.roles.pending_dungeon_journal(role_id).await {
            Ok(journals) => journals,
            Err(error) => {
                warn!(session_id, %error, "dungeon settlement journal load failed");
                return;
            }
        };
        for journal in journals {
            let payload = match serde_json::from_slice::<DungeonSettlementPayload>(&journal.payload)
            {
                Ok(payload) => payload,
                Err(error) => {
                    warn!(session_id, %journal.run_key, %error, "dungeon settlement journal is corrupt");
                    continue;
                }
            };
            let settled = match self
                .roles
                .has_dungeon_entitlement(&journal.run_key, role_id)
                .await
            {
                Ok(settled) => settled,
                Err(error) => {
                    warn!(session_id, %error, "dungeon entitlement lookup failed during recovery");
                    continue;
                }
            };
            let Some(current) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .cloned()
            else {
                continue;
            };
            let (next_level, next_exp, next_job_level, next_job_exp, next_items, next_currency) =
                if payload.delta_version >= 1 {
                    let mut items = current.items.clone();
                    let mut currency = current.currency.clone();
                    let grants = payload
                        .rewards
                        .iter()
                        .map(|(entry, count)| (i64::from(*entry), *count))
                        .collect::<Vec<_>>();
                    grant_items(self.world_data.data(), &mut items, &mut currency, &grants);
                    let progress = self.world_data.data().apply_exp_on_day(
                        current.row.career,
                        ro3_data::progress::Progress {
                            level: current.row.level,
                            exp: current.row.exp,
                            job_level: current.row.job_level,
                            job_exp: current.row.job_exp,
                        },
                        payload.granted_exp,
                        payload.granted_job_exp,
                        ro3_data::GameData::server_day(
                            self.config.server_open_time_secs,
                            self.clock.now_secs(),
                        ),
                    );
                    (
                        progress.level,
                        progress.exp,
                        progress.job_level,
                        progress.job_exp,
                        items,
                        currency,
                    )
                } else {
                    (
                        payload.level,
                        payload.exp,
                        payload.job_level,
                        payload.job_exp,
                        payload.items.clone(),
                        payload.currency.clone(),
                    )
                };
            if !settled {
                if let Err(error) = self
                    .roles
                    .save_dungeon_settlement_with_auction(
                        role_id,
                        journal.run_key.clone(),
                        self.clock.now_secs() as i64,
                        payload.expected_state.clone(),
                        payload.state.clone(),
                        next_level,
                        next_exp,
                        next_job_level,
                        next_job_exp,
                        next_items.clone(),
                        next_currency.clone(),
                        payload.auction_clear.clone(),
                        payload.realm_first_pass.clone(),
                    )
                    .await
                {
                    warn!(session_id, %error, "dungeon settlement recovery commit failed");
                    continue;
                }
            }
            if let Err(error) = self
                .roles
                .clear_dungeon_journal(&journal.run_key, role_id)
                .await
            {
                warn!(session_id, %error, "dungeon settlement journal clear failed");
            }
            if !settled {
                if let Some(live) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    live.row.level = next_level;
                    live.row.exp = next_exp;
                    live.row.job_level = next_job_level;
                    live.row.job_exp = next_job_exp;
                    live.items = next_items;
                    live.currency = next_currency;
                }
            }
            self.send_game(
                session_id,
                msg_id::DUNGEON_RESULT,
                &DungeonResNotify {
                    dungeon_entry: payload.scene,
                    res: ro3_proto::romsg::DungeonRes::Success as i32,
                    rewards: payload.rewards,
                    ..Default::default()
                },
            );
            self.send_items_sync(session_id).await;
            self.send_base_info_sync(session_id);
            self.rebuild_player_properties(session_id);
            self.publish_player_stats(session_id, false);
            self.publish_power(session_id, false).await;
        }
    }

    /// Upstream `ScriptedDungeonService.PlaneExit` returns solo story planes
    /// five seconds after 30403. The delay is explicitly inferred upstream; the
    /// existing ejection loop supplies loading/refusal retries and stale-room
    /// cleanup without inventing a second leave path.
    pub(crate) fn schedule_scripted_leave_after_clear(&mut self, instance_id: i64) -> bool {
        if !self
            .instance_scripts
            .get(&instance_id)
            .is_some_and(|script| script.scene.leaves_after_clear())
        {
            return false;
        }
        self.dungeon_rt
            .pending_ejections
            .insert(instance_id, self.clock.now_ms().saturating_add(5_000));
        self.dungeon_rt.ejection_attempts.insert(instance_id, 0);
        true
    }

    pub(crate) async fn complete_dungeon_instance(&mut self, instance_id: i64) {
        if self.completed_instances.contains(&instance_id) {
            return;
        }
        let members: Vec<(u64, i64)> = self
            .sessions
            .iter()
            .filter_map(|(session_id, session)| {
                let role = session.role.as_ref()?;
                (role.instance_id == instance_id).then_some((*session_id, role.row.id))
            })
            .collect();
        let scene = members
            .first()
            .and_then(|(session, _)| self.sessions.get(session))
            .and_then(|session| session.role.as_ref())
            .map(|role| role.scene)
            .unwrap_or(0);
        if self.valhalla_attempts.contains_key(&instance_id) {
            self.complete_valhalla_attempt(instance_id).await;
            return;
        }
        let Some(_init) = self.instance_init.get(&instance_id).copied() else {
            let runs = self
                .roles
                .dungeon_auction_runs(true)
                .await
                .unwrap_or_default();
            if runs.iter().any(|run| run.run_id == instance_id) {
                self.mark_dungeon_auction_ready(instance_id).await;
                self.next_activity_auction_tick_ms = 0;
                let _ = self.tick_activity_auction_publications().await;
                if self
                    .roles
                    .dungeon_auction_runs(true)
                    .await
                    .map(|runs| runs.iter().all(|run| run.run_id != instance_id))
                    .unwrap_or(false)
                {
                    self.completed_instances.insert(instance_id);
                    return;
                }
            }
            for (session, _) in members {
                self.send_game(
                    session,
                    msg_id::DUNGEON_RESULT,
                    &DungeonResNotify {
                        dungeon_entry: scene,
                        res: ro3_proto::romsg::DungeonRes::Success as i32,
                        ..Default::default()
                    },
                );
            }
            self.completed_instances.insert(instance_id);
            self.schedule_scripted_leave_after_clear(instance_id);
            return;
        };
        let started_ms = self
            .instance_started_ms
            .get(&instance_id)
            .copied()
            .unwrap_or(0);
        let run_key = format!("{started_ms}:{instance_id}");
        self.complete_dungeon_run(instance_id, instance_id, run_key)
            .await;
    }

    pub(crate) async fn complete_dungeon_run(
        &mut self,
        instance_id: i64,
        run_id: i64,
        run_key: String,
    ) {
        let members: Vec<(u64, i64)> = self
            .sessions
            .iter()
            .filter_map(|(session_id, session)| {
                let role = session.role.as_ref()?;
                (role.instance_id == instance_id).then_some((*session_id, role.row.id))
            })
            .collect();
        let scene = members
            .first()
            .and_then(|(session, _)| self.sessions.get(session))
            .and_then(|session| session.role.as_ref())
            .map(|role| role.scene)
            .unwrap_or(0);
        let Some(init) = self.instance_init.get(&instance_id).copied() else {
            if let Ok(runs) = self.roles.dungeon_auction_runs(false).await {
                if runs.iter().any(|run| run.run_id == run_id) {
                    self.mark_dungeon_auction_ready(run_id).await;
                    self.next_activity_auction_tick_ms = 0;
                    let _ = self.tick_activity_auction_publications().await;
                }
            }
            for (session, _) in members {
                self.send_game(
                    session,
                    msg_id::DUNGEON_RESULT,
                    &DungeonResNotify {
                        dungeon_entry: scene,
                        res: ro3_proto::romsg::DungeonRes::Success as i32,
                        ..Default::default()
                    },
                );
            }
            self.completed_instances.insert(instance_id);
            return;
        };
        let participants = members
            .iter()
            .map(|(_, role_id)| *role_id)
            .collect::<Vec<_>>();
        let present = participants
            .iter()
            .copied()
            .filter(|role_id| {
                self.role_owner
                    .get(role_id)
                    .and_then(|session| self.sessions.get(session))
                    .and_then(|session| session.role.as_ref())
                    .is_some_and(|role| role.instance_id == instance_id && !role.dead)
            })
            .collect::<std::collections::HashSet<_>>();
        let mut settlement_members = members.clone();
        settlement_members.retain(|(_, role_id)| present.contains(role_id));
        let member_count = settlement_members.len();
        let duration = i64::try_from(
            self.clock.now_ms().saturating_sub(
                self.instance_started_ms
                    .get(&instance_id)
                    .copied()
                    .unwrap_or(0),
            ),
        )
        .unwrap_or(i64::MAX);
        let key = format!("{}:{}", init.multi_dungeon_id, init.mark_id);
        let data = self.world_data.data().clone();
        let Some(multi) = data.row("TenGameplayConfig", i64::from(init.multi_dungeon_id)) else {
            self.pending_dungeon_completions.push(instance_id);
            return;
        };
        let Some(boss_mark) = multi
            .get("_kBoss")
            .and_then(serde_json::Value::as_array)
            .and_then(|marks| marks.get(init.mark_id.saturating_sub(1) as usize))
        else {
            self.pending_dungeon_completions.push(instance_id);
            return;
        };
        let Some(boss) = boss_mark
            .get(1)
            .and_then(serde_json::Value::as_i64)
            .and_then(|boss_id| data.row("TenGameplayBossConfig", boss_id))
        else {
            self.pending_dungeon_completions.push(instance_id);
            return;
        };
        let award_id = ro3_data::int(boss, "_iPersonAward");
        let refresh = dungeons::refresh_row(&data, ro3_data::int(multi, "_iGroup"));
        let open_day = ro3_data::GameData::server_day(
            self.config.server_open_time_secs,
            self.clock.now_secs(),
        )
        .min(i32::MAX as i64) as i32;
        let mut auction_tiers = Vec::new();
        if let Some(tiers) = boss
            .get("_iGuildAward")
            .and_then(serde_json::Value::as_array)
        {
            for tier in tiers {
                let Some(tier) = tier.as_array().filter(|tier| tier.len() >= 2) else {
                    continue;
                };
                let minimum = ro3_data::int_value(&tier[0]).unwrap_or(0);
                let group = ro3_data::int_value(&tier[1]).unwrap_or(0);
                if minimum > 0 && minimum <= i32::MAX as i64 && group > 0 {
                    auction_tiers.push((minimum as i32, group));
                }
            }
            auction_tiers.sort_unstable();
            auction_tiers.dedup();
        }
        let auction_source = if auction_tiers.is_empty() {
            0
        } else {
            guild_challenge_auction::dungeon_auction_source(
                self.world_data.data(),
                ro3_data::int(multi, "_iDifficulty"),
            )
            .unwrap_or(0)
        };
        let realm_first_pass = if dungeon_specials::REALM_SCENES.contains(&scene) {
            self.realm_first_pass(instance_id, boss, &settlement_members, duration)
                .await
        } else {
            None
        };
        let mut results = Vec::with_capacity(members.len());
        for (session, role_id) in &settlement_members {
            let raw = match self.roles.load_dungeon_state(*role_id).await {
                Ok(raw) => raw,
                Err(error) => {
                    warn!(role_id, %error, "dungeon result state load failed");
                    continue;
                }
            };
            let mut state = match raw.as_deref() {
                Some(bytes) => match dungeons::DungeonState::decode(bytes) {
                    Ok(state) => state,
                    Err(error) => {
                        warn!(role_id, %error, "dungeon result state is corrupt");
                        continue;
                    }
                },
                None => dungeons::DungeonState::default(),
            };
            let Some(role) = self
                .sessions
                .get(session)
                .and_then(|session| session.role.as_ref())
                .cloned()
            else {
                continue;
            };
            let already_settled = match self.roles.has_dungeon_entitlement(&run_key, *role_id).await
            {
                Ok(settled) => settled,
                Err(error) => {
                    warn!(role_id, %error, "dungeon entitlement lookup failed");
                    continue;
                }
            };
            let mut reward_allowed = false;
            let encoded = if already_settled {
                raw.clone().unwrap_or_default()
            } else {
                reward_allowed = award_id > 0
                    && dungeons::spend_personal_reward(
                        &mut state,
                        multi,
                        boss_mark,
                        refresh,
                        &key,
                        self.clock.now_secs() as i64,
                        self.config.utc_offset_seconds,
                    );
                let record = state.records.entry(key.clone()).or_default();
                record.passed = true;
                if record.fastest_ms == 0 || duration < record.fastest_ms {
                    record.fastest_ms = duration;
                }
                if !already_settled {
                    let trial_ids = boss
                        .get("_kFinalTrialID")
                        .and_then(serde_json::Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    if !trial_ids.is_empty() {
                        let revives_left = self
                            .realm_attempts
                            .get(&instance_id)
                            .map(dungeon_specials::RealmAttempt::revives_left)
                            .unwrap_or_else(|| {
                                ro3_data::int(boss, "_iOriginalReviveNum")
                                    .max(0)
                                    .clamp(0, i32::MAX as i64)
                                    as i32
                            });
                        let honors = dungeon_specials::realm_honors(
                            &data,
                            &state.realm,
                            &key,
                            boss,
                            duration,
                            revives_left,
                            dungeon_specials::REALM_ENRAGE_SECONDS,
                        );
                        state.realm.honors.insert(key.clone(), honors);
                    }
                }
                match state.encode() {
                    Ok(encoded) => encoded,
                    Err(error) => {
                        warn!(role_id, %error, "dungeon result state encode failed");
                        continue;
                    }
                }
            };
            let reward = if already_settled || !reward_allowed {
                progression::Reward {
                    level: role.row.level,
                    exp: role.row.exp,
                    job_level: role.row.job_level,
                    job_exp: role.row.job_exp,
                    items: role.items.clone(),
                    currency: role.currency.clone(),
                    granted_exp: 0,
                    granted_job_exp: 0,
                }
            } else {
                match progression::reward(&data, &role, award_id, i64::from(open_day)) {
                    Ok(reward) => reward,
                    Err(error) => {
                        warn!(role_id, award_id, error, "dungeon reward resolution failed");
                        continue;
                    }
                }
            };
            let mut before = std::collections::BTreeMap::<i32, i64>::new();
            for item in &role.items {
                *before.entry(item.entry).or_default() += i64::from(item.stack);
            }
            for (entry, amount) in &role.currency {
                *before.entry(*entry).or_default() += *amount;
            }
            let mut after = std::collections::BTreeMap::<i32, i64>::new();
            for item in &reward.items {
                *after.entry(item.entry).or_default() += i64::from(item.stack);
            }
            for (entry, amount) in &reward.currency {
                *after.entry(*entry).or_default() += *amount;
            }
            let rewards = after
                .into_iter()
                .filter_map(|(entry, amount)| {
                    let delta = amount.saturating_sub(before.get(&entry).copied().unwrap_or(0));
                    (delta > 0).then_some((entry, delta))
                })
                .collect::<std::collections::HashMap<_, _>>();
            let mut auction_clear = None;
            if !already_settled && reward_allowed && auction_source > 0 {
                let guild_id = self
                    .guild_store
                    .for_role(*role_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|(guild, _)| guild.id)
                    .unwrap_or(0);
                if guild_id > 0 {
                    auction_clear = Some(ro3_db::dungeon_auction::DungeonAuctionClear {
                        run_id,
                        guild_id,
                        src_type: auction_source,
                        play_book: state.play_book.max(101),
                        difficulty: ro3_data::int(multi, "_iDifficulty"),
                        tiers: auction_tiers.clone(),
                        open_day,
                    });
                }
            }
            let mut payload = DungeonSettlementPayload {
                auction_clear: auction_clear.clone(),
                realm_first_pass: if already_settled {
                    None
                } else {
                    realm_first_pass.clone()
                },
                delta_version: 1,
                granted_exp: reward.granted_exp,
                granted_job_exp: reward.granted_job_exp,
                expected_state: raw,
                state: encoded,
                level: reward.level,
                exp: reward.exp,
                job_level: reward.job_level,
                job_exp: reward.job_exp,
                items: reward.items,
                currency: reward.currency,
                rewards,
                scene,
                dungeon_id: instance_id,
            };
            if !already_settled {
                match self
                    .roles
                    .stage_dungeon_settlement(
                        run_key.clone(),
                        *role_id,
                        &payload,
                        self.clock.now_secs() as i64,
                    )
                    .await
                {
                    Ok(Some(existing)) => {
                        match serde_json::from_slice::<DungeonSettlementPayload>(&existing) {
                            Ok(staged) => payload = staged,
                            Err(error) => {
                                warn!(role_id, %error, "staged dungeon settlement is corrupt");
                                continue;
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        warn!(role_id, %error, "dungeon settlement journal write failed");
                        continue;
                    }
                }
                if let Err(error) = self
                    .roles
                    .save_dungeon_settlement_with_auction(
                        *role_id,
                        run_key.clone(),
                        self.clock.now_secs() as i64,
                        payload.expected_state.clone(),
                        payload.state.clone(),
                        payload.level,
                        payload.exp,
                        payload.job_level,
                        payload.job_exp,
                        payload.items.clone(),
                        payload.currency.clone(),
                        auction_clear.clone(),
                        payload.realm_first_pass.clone(),
                    )
                    .await
                {
                    warn!(role_id, %error, "dungeon reward settlement failed");
                    continue;
                }
                if let Err(error) = self.roles.clear_dungeon_journal(&run_key, *role_id).await {
                    warn!(role_id, %error, "dungeon settlement journal clear failed");
                }
            }
            if let Some(current) = self
                .sessions
                .get_mut(session)
                .and_then(|session| session.role.as_mut())
            {
                current.row.level = payload.level;
                current.row.exp = payload.exp;
                current.row.job_level = payload.job_level;
                current.row.job_exp = payload.job_exp;
                current.items = payload.items;
                current.currency = payload.currency;
            }
            results.push((*session, payload.rewards));
        }
        if results.len() != member_count {
            self.pending_dungeon_completions.push(instance_id);
            return;
        }
        self.completed_instances.insert(instance_id);
        if self.instance_init.contains_key(&instance_id) {
            self.mark_dungeon_auction_ready(instance_id).await;
            self.next_activity_auction_tick_ms = 0;
        }
        for (session, rewards) in results {
            self.send_game(
                session,
                msg_id::DUNGEON_RESULT,
                &DungeonResNotify {
                    dungeon_entry: scene,
                    res: ro3_proto::romsg::DungeonRes::Success as i32,
                    rewards,
                    ..Default::default()
                },
            );
            self.send_dungeon_sync(session).await;
            self.send_items_sync(session).await;
            self.send_base_info_sync(session);
            self.rebuild_player_properties(session);
            self.publish_player_stats(session, false);
            self.publish_power(session, false).await;
        }
        if !self.schedule_scripted_leave_after_clear(instance_id) {
            let delay = if self.valhalla_attempts.contains_key(&instance_id) {
                5_000
            } else {
                60_000
            };
            self.dungeon_rt
                .pending_ejections
                .insert(instance_id, self.clock.now_ms().saturating_add(delay));
            self.dungeon_rt.ejection_attempts.insert(instance_id, 0);
        }
    }

    pub(crate) async fn mark_dungeon_auction_ready(&mut self, instance_id: i64) {
        if let Err(error) = self.roles.mark_dungeon_auction_run_ready(instance_id).await {
            warn!(instance_id, %error, "dungeon auction ready marker deferred");
            if !self.pending_dungeon_completions.contains(&instance_id) {
                self.pending_dungeon_completions.push(instance_id);
            }
        }
    }

    pub(crate) fn kill_receipt(
        role: &ro3_db::RoleRow,
        kill: &PendingKill,
        base_exp: i64,
        job_exp: i64,
        items: &[(i64, i64)],
        now: u64,
    ) -> ro3_db::EconomyCommit {
        use sha2::{Digest, Sha256};
        let source_key = format!("kill:{}:{}:{now}", role.id, kill.monster_uid);
        let intent = serde_json::json!({
            "monster_uid": kill.monster_uid,
            "npc_id": kill.npc_id,
            "base_exp": base_exp,
            "job_exp": job_exp,
            "items": items,
            "mvp": kill.mvp.is_some(),
        });
        let outcome = serde_json::json!({"result": 0, "monster_uid": kill.monster_uid});
        ro3_db::EconomyCommit {
            operation_id: source_key.clone(),
            actor_account: role.account.clone(),
            actor_role: role.id,
            command_kind: "cd13a/kill-reward".into(),
            request_fingerprint: hex::encode(Sha256::digest(
                format!("{}:{}", role.id, kill.monster_uid).as_bytes(),
            )),
            source_key,
            intent_hash: hex::encode(Sha256::digest(
                serde_json::to_vec(&intent).unwrap_or_default(),
            )),
            intent_payload: serde_json::to_vec(&intent).unwrap_or_default(),
            outcome: serde_json::to_vec(&outcome).unwrap_or_default(),
            child_receipts: Vec::new(),
            before_revisions: serde_json::json!(["progress", "bag", "currency"]).to_string(),
            after_revisions: serde_json::json!(["progress", "bag", "currency"]).to_string(),
            leg_count: 3,
            effective_utc_ms: now as i64,
        }
    }

    /// Valid same-room, online, living and loaded party members (`TeamService.ExpShare`).
    pub(crate) fn party_reward_count(&self, role_id: i64, scene: i64, instance_id: i64) -> usize {
        let Some(party) = self.parties.team_of(role_id) else {
            return 1;
        };
        let Some(killer_index) = party
            .members
            .iter()
            .position(|member| member.guid == role_id)
        else {
            return 1;
        };
        // Forty-person parties are split into ordered five-person reward groups. The
        // current party lifecycle caps at five, but the counting rule already matches upstream.
        let group_start = killer_index / 5 * 5;
        let mut count = 0;
        for member in party.members.iter().skip(group_start).take(5) {
            let Some(member_session) = self.role_owner.get(&member.guid).copied() else {
                continue;
            };
            if !self.live_transports.contains(&member_session) {
                continue;
            }
            let Some(session) = self.sessions.get(&member_session) else {
                continue;
            };
            if session.self_pending {
                continue;
            }
            let Some(role) = session.role.as_ref() else {
                continue;
            };
            if role.scene == scene
                && role.instance_id == instance_id
                && !role.dead
                && !role.scene_loading
            {
                count += 1;
            }
        }
        count.clamp(1, 5)
    }

    pub(crate) async fn settle_kill_reward(&mut self, kill: PendingKill) {
        let Some(session_id) = self.role_owner.get(&kill.role).copied() else {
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
        let level = role.row.level;
        let career = role.row.career;
        let role_id = role.row.id;
        let scene = role.scene;
        let instance_id = role.instance_id;
        let role_pos = role.pos;
        self.record_league_kill(instance_id, role_id, kill.npc_id);
        if self
            .guild_campfire_monster_killed_at(
                session_id,
                kill.monster_uid,
                self.clock.now_secs() as i64,
            )
            .await
        {
            return;
        }
        if self
            .handle_territory_objective_kill(role_id, kill.monster_uid)
            .await
        {
            return;
        }
        let data = self.world_data.data().clone();
        let (record_afk_kill, bonus_time) =
            match Box::pin(self.prepare_wild_afk_kill(session_id, kill.npc_id)).await {
                Ok(result) => result,
                Err(error) => {
                    warn!(role = role_id, %error, "WildAFK kill preparation failed");
                    (false, false)
                }
            };
        let mut rng = rand::thread_rng();
        let context = rewards::KillContext {
            level,
            monster_level: kill.monster_level,
            career,
            scene_entry: kill.scene_entry,
        };
        let party_count = self.party_reward_count(role_id, scene, instance_id);
        let rolled = rewards::roll_with_rates_and_bonus(
            &data,
            i64::from(kill.npc_id),
            context,
            rewards::team_drop_rate(&data, party_count),
            rewards::team_exp_rate(party_count),
            bonus_time,
            &mut rng,
        );
        let mut mvp_awards = Vec::new();
        let mut mvp_exp = 0_i64;
        let mut mvp_job_exp = 0_i64;
        let mut mvp_items = Vec::new();
        let stored_mvp = if kill.mvp.is_some() {
            match self.roles.load_mvp_info(role_id).await {
                Ok(stored) => Some(stored),
                Err(error) => {
                    warn!(role = role_id, %error, "MVP counter load failed");
                    return;
                }
            }
        } else {
            None
        };
        let mut mvp_info = stored_mvp.map(mvp::from_stored).unwrap_or(role.mvp_info);
        let mut mvp_update = None;
        if let Some(marker) = kill.mvp {
            let now = self.clock.now_ms();
            let config = mvp::BankConfig::from_data(&data);
            let changed = mvp::project_counters(
                &mut mvp_info,
                now,
                self.config.utc_offset_seconds,
                config,
                stored_mvp.and_then(mvp::stored_bank),
            );
            let spent = mvp::spend_end(&mut mvp_info);
            if changed || spent {
                mvp_update = Some(ro3_db::MvpInfoUpdate {
                    expected: stored_mvp.unwrap_or_default(),
                    next: mvp::to_stored(mvp_info),
                });
            }
            if spent {
                let open_day = i32::try_from(ro3_data::GameData::server_day(
                    self.config.server_open_time_secs,
                    self.clock.now_secs(),
                ))
                .unwrap_or(i32::MAX);
                match mvp::last_awards(&data, marker, level, career, open_day, &mut rng) {
                    Some(grants) => {
                        for grant in grants {
                            mvp_awards.push((i64::from(grant.entry), grant.count));
                            if grant.entry == 100 {
                                mvp_exp = mvp_exp.saturating_add(grant.count);
                            } else if grant.entry == 101 {
                                mvp_job_exp = mvp_job_exp.saturating_add(grant.count);
                            } else {
                                mvp_items.push((i64::from(grant.entry), grant.count));
                            }
                        }
                    }
                    None => warn!(npc = kill.npc_id, "MVP award is unsupported or unresolved"),
                }
            }
        }
        let base = rewards::corrected_exp(&data, level, kill.monster_level, rolled.exp);
        let server = rewards::server_level(
            &data,
            self.config.server_open_time_secs,
            self.clock.now_secs(),
        );
        let base = rewards::with_pursue_bonus(&data, level, server, base);
        let base = if record_afk_kill {
            let raw = self.roles.load_dungeon_state(role_id).await.ok().flatten();
            let statue_level = raw
                .as_deref()
                .and_then(|bytes| dungeons::DungeonState::decode(bytes).ok())
                .map_or(0, |state| state.valhalla.statue_level);
            let bonus = dungeon_specials::valhalla_field_exp_bonus(&data, statue_level);
            if bonus > 0 {
                base.saturating_add(base.saturating_mul(bonus) / 10_000)
            } else {
                base
            }
        } else {
            base
        };
        let job = rewards::job_exp(&data, base);
        // Grant the drops on a copy of the bag; the commit replaces the stored bag.
        let mut items = role.items.clone();
        let mut currency = role.currency.clone();
        let before: HashMap<i64, i32> = items.iter().map(|item| (item.guid, item.stack)).collect();
        // Grant ordinary drops first, then auto-decompose only those drops. MVP awards use
        // a separate grant path and must never enter the ordinary auto-decompose filter.
        let mut granted = grant_items(&data, &mut items, &mut currency, &rolled.items);
        let auto_decomposed = auto_decompose_award(
            &data,
            &role.auto_decompose,
            &before,
            &mut items,
            &mut currency,
        );
        granted += grant_items(&data, &mut items, &mut currency, &mvp_items);
        let total_base = base.saturating_add(mvp_exp);
        let total_job = job.saturating_add(mvp_job_exp);
        let open_day = ro3_data::GameData::server_day(
            self.config.server_open_time_secs,
            self.clock.now_secs(),
        );
        let paragon_exp = if self.role_function_open(&role, 71) {
            character_growth::paragon_base_overflow(
                &data,
                career,
                level,
                role.row.exp,
                total_base,
                open_day,
            )
        } else {
            0
        };
        if total_base <= 0
            && total_job <= 0
            && granted == 0
            && kill.mvp.is_none()
            && !record_afk_kill
        {
            return;
        }
        let progress = if total_base > 0 || total_job > 0 {
            data.apply_exp_on_day(
                career,
                Progress {
                    level,
                    exp: role.row.exp,
                    job_level: role.row.job_level,
                    job_exp: role.row.job_exp,
                },
                total_base,
                total_job,
                open_day,
            )
        } else {
            Progress {
                level,
                exp: role.row.exp,
                job_level: role.row.job_level,
                job_exp: role.row.job_exp,
            }
        };
        // Commit before any packet shows the new level or the new items
        // (`CharacterService.AddExpAsync`).
        let boss = data
            .row("NPCConfig", i64::from(kill.npc_id))
            .is_some_and(|row| {
                ro3_data::int(row, "_iNPCSubType") == 3
                    || ro3_data::int(row, "_iNPCSubType") == 4
                    || ro3_data::int(row, "_iNPCSubType") == 6
            });
        let core_drop = if self.role_function_open(&role, 71) {
            character_growth::paragon_kill_drop(&data, &role.growth, kill.npc_id, boss)
        } else {
            None
        };
        let mut receipt_items = rolled.items.clone();
        receipt_items.extend(mvp_items.iter().copied());
        receipt_items.extend(core_drop.map(|entry| (i64::from(entry), 1)));
        if let Some(core_drop) = core_drop {
            mvp_items.push((i64::from(core_drop), 1));
        }
        let mut growth_update = None;
        let mut paragon_changed = false;
        if paragon_exp > 0 {
            let mut next = role.growth.clone();
            character_growth::apply_paragon_exp(
                &data,
                &mut next,
                paragon_exp,
                self.config.server_open_time_secs,
            );
            next.revision += 1;
            paragon_changed = next.paragon_level != role.growth.paragon_level
                || next.paragon_exp != role.growth.paragon_exp;
            growth_update = Some(ro3_db::CharacterGrowthCommit {
                expected_revision: role.growth.revision,
                state: next,
                costs: Vec::new(),
                grants: Vec::new(),
                stackable_grants: Vec::new(),
                reward_items: Default::default(),
                stack_limit: 99,
                item_updates: Vec::new(),
                grant_items: Vec::new(),
                receipt: None,
            });
        }
        let receipt = Self::kill_receipt(
            &role.row,
            &kill,
            total_base,
            total_job,
            &receipt_items,
            self.clock.now_ms(),
        );
        let wild_afk_stage = if record_afk_kill {
            match self.stage_wild_afk_kill(
                role_id,
                kill.npc_id,
                &rolled.items,
                total_base,
                total_job,
            ) {
                Ok(stage) => Some(stage),
                Err(error) => {
                    warn!(role = role_id, %error, "WildAFK kill staging failed");
                    return;
                }
            }
        } else {
            None
        };
        let wild_afk_update = wild_afk_stage.as_ref().map(|(update, _)| update.clone());
        let afk_seconds = wild_afk_stage
            .as_ref()
            .map(|(_, next)| next.consumed_today_seconds)
            .or_else(|| {
                self.wild_afk
                    .get(&role_id)
                    .map(|state| state.consumed_today_seconds)
            });
        let lifetime_afk_seconds = wild_afk_stage
            .as_ref()
            .map(|(_, next)| next.info.sum_high_multiplier_time)
            .or_else(|| {
                self.wild_afk
                    .get(&role_id)
                    .map(|state| state.info.sum_high_multiplier_time)
            });
        let mut task_state = self.task_entry(session_id).and_then(|(mut book, raw)| {
            let mut changed = HashMap::new();
            for info in tasks::advance_kill_targets(
                &mut book,
                &self.task_index.defs,
                kill.npc_id,
                kill.scene_entry,
            ) {
                changed.insert(info.task_id, info);
            }
            for info in tasks::evaluate_day_counter_tasks(
                &self.task_index.defs,
                &mut book,
                afk_seconds,
                lifetime_afk_seconds,
                None,
            ) {
                changed.insert(info.task_id, info);
            }
            if changed.is_empty() {
                None
            } else {
                let mut infos = changed.into_values().collect::<Vec<_>>();
                infos.sort_by_key(|info| info.task_id);
                Some((book, raw, infos))
            }
        });
        let task_update = task_state
            .as_ref()
            .map(|(book, raw, _)| (raw.clone(), book.encode_to_vec()));
        let task_infos = task_state
            .as_ref()
            .map(|(_, _, infos)| infos.clone())
            .unwrap_or_default();
        let committed_growth = growth_update.as_ref().map(|update| update.state.clone());
        if let Err(error) = self
            .roles
            .save_kill_with_growth_progress(
                role_id,
                progress.level,
                progress.exp,
                progress.job_level,
                progress.job_exp,
                items.clone(),
                currency.clone(),
                receipt,
                task_update,
                mvp_update,
                wild_afk_update,
                growth_update,
            )
            .await
        {
            warn!(role = role_id, %error, "kill reward save failed");
            return;
        }
        if let Some((book, raw, _)) = task_state.as_mut() {
            *raw = Some(book.encode_to_vec());
        }
        if let Some((_, next)) = wild_afk_stage {
            self.apply_wild_afk_kill(role_id, next);
            self.send_wild_afk_sync(session_id, true);
        }
        let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        else {
            return;
        };
        let levelled = progress.level > role.row.level;
        role.row.level = progress.level;
        role.row.exp = progress.exp;
        role.row.job_level = progress.job_level;
        role.row.job_exp = progress.job_exp;
        role.items = items;
        role.currency = currency;
        role.mvp_info = mvp_info;
        let mvp_player_info = role.mvp_info;
        if let Some((book, raw, _)) = task_state {
            role.task_book = Some((book, raw));
        }
        if let Some(next) = committed_growth {
            role.growth = next;
        }
        if paragon_changed {
            character_growth::sync_paragon(self, session_id).await;
        }
        if !task_infos.is_empty() {
            self.send_task_increment(session_id, task_infos, Vec::new());
        }
        self.request_task_settle(session_id);
        if total_base > 0 {
            info!(
                role = role_id,
                npc = kill.npc_id,
                exp = total_base,
                job_exp = total_job,
                level = progress.level,
                "kill reward"
            );
            self.send_base_info_sync(session_id);
            self.publish_power(session_id, false).await;
        }
        if granted > 0 {
            info!(
                role = role_id,
                npc = kill.npc_id,
                items = granted,
                "kill drops"
            );
            self.send_items_sync(session_id).await;
            if !auto_decomposed.decompose_item_info.is_empty() {
                self.send_game(session_id, msg_id::AUTO_DECOMPOSE_NOTICE, &auto_decomposed);
            }
            // 31322 with ManifestType Drop: the loot animation from the corpse.
            let mut drops = GetRewardNotify {
                target_uid: role_id,
                ..Default::default()
            };
            drops.reward_type.push(8);
            for &(entry, count) in &rolled.items {
                drops.rewards.push(ItemBaseInfo {
                    item_entry: entry.clamp(0, i64::from(i32::MAX)) as i32,
                    stack: count.min(i64::from(i32::MAX)) as i32,
                    ..Default::default()
                });
            }
            self.send_game(session_id, msg_id::GET_REWARD, &drops);
        }
        if total_base > 0 {
            // 31322 with ManifestType Float: the "+N EXP" float over the corpse.
            let mut notify = GetRewardNotify {
                target_uid: role_id,
                ..Default::default()
            };
            notify.reward_type.push(1);
            notify.rewards.push(ItemBaseInfo {
                item_entry: rewards::BASE_EXP_ITEM as i32,
                stack: total_base.min(i64::from(i32::MAX)) as i32,
                ..Default::default()
            });
            if total_job > 0 {
                notify.rewards.push(ItemBaseInfo {
                    item_entry: rewards::JOB_EXP_ITEM as i32,
                    stack: total_job.min(i64::from(i32::MAX)) as i32,
                    ..Default::default()
                });
            }
            self.send_game(session_id, msg_id::GET_REWARD, &notify);
        }
        if levelled {
            self.publish_level_up(session_id);
        }
        if let Some(marker) = kill.mvp {
            self.broadcast_entity_at_instance(
                scene,
                instance_id,
                aoi::Entity::Monster(kill.monster_uid),
                role_pos,
                0,
                msg_id::MVP_DEAD_NOTIFY,
                &MvpDeadNotify {
                    cfg_id: marker.cfg_id,
                },
            );
            let awards = mvp_awards
                .into_iter()
                .map(|(entry, count)| MvpPlayerAwardItem {
                    item_id: entry,
                    count,
                    tp: ro3_proto::romsg::MvpAwardType::End as i32,
                })
                .collect();
            self.send_game(
                session_id,
                msg_id::MVP_RESULT_NOTIFY,
                &MvpResultNtf {
                    cfg_id: marker.cfg_id,
                    awards,
                    player_info: Some(mvp_player_info),
                },
            );
        }
    }

    pub(crate) fn dungeon_role_snapshot(&self, session_id: u64) -> Option<DungeonRoleSnapshot> {
        let role = self.sessions.get(&session_id)?.role.as_ref()?;
        Some(DungeonRoleSnapshot {
            id: role.row.id,
            row: role.row.clone(),
            items: role.items.clone(),
            currency: role.currency.clone(),
            task_book: role.task_book.as_ref().map(|(book, _)| book.clone()),
            dead: role.dead,
            scene_loading: role.scene_loading,
            instance_id: role.instance_id,
        })
    }

    pub(crate) async fn clear_dungeon_return(&self, role_id: i64) {
        let Ok(Some(raw)) = self.roles.load_dungeon_state(role_id).await else {
            return;
        };
        let Ok(mut state) = dungeons::DungeonState::decode(&raw) else {
            return;
        };
        if state.return_position.take().is_some() {
            if let Ok(encoded) = state.encode() {
                if let Err(error) = self
                    .roles
                    .save_dungeon_state(role_id, Some(raw), encoded)
                    .await
                {
                    warn!(role_id, %error, "dungeon return clear failed");
                }
            }
        }
    }

    pub(crate) fn broadcast_dungeon_ready(&self, match_id: i64) {
        let Some(match_state) = self.dungeon_matches.get(&match_id) else {
            return;
        };
        let mut notify = MatchReadyNotify {
            match_entry_id: match_state.entry,
            end_time: (match_state.deadline_ms / 1000) as i64,
            dungeon_id: match_state.scene,
            multi_dungeon_id: match_state.multi,
            mark_id: match_state.mark,
            ..Default::default()
        };
        for (session, role) in &match_state.members {
            notify.ready_infos.push(MatchRoleReadyInfo {
                player_id: *role,
                status: if match_state.ready.contains(session) {
                    MatchReadyStatus::Ready as i32
                } else {
                    MatchReadyStatus::None as i32
                },
            });
        }
        for (session, _) in &match_state.members {
            self.send_game(*session, msg_id::DUNGEON_MATCH_READY_NOTIFY, &notify);
        }
    }

    pub(crate) fn fail_dungeon_match(&mut self, match_id: i64, failed_session: u64) {
        let Some(match_state) = self.dungeon_matches.remove(&match_id) else {
            return;
        };
        self.dungeon_rt
            .dungeon_reminders
            .retain(|(id, _, _), _| *id != match_id);
        for (session, _) in &match_state.members {
            self.dungeon_match_by_session.remove(session);
        }
        let failed_role = match_state
            .members
            .iter()
            .find(|(session, _)| *session == failed_session)
            .map(|(_, role)| *role)
            .unwrap_or(0);
        let notify = FailMatchNtf {
            result: ERROR_PARAMETER,
            match_entry_id: match_state.entry,
            penalty_member_guid: failed_role,
            fail_player: failed_role,
            match_data: Some(match_state.data),
            match_start_time: match_state.start_time,
            ..Default::default()
        };
        for (session, _) in &match_state.members {
            self.send_game(*session, msg_id::DUNGEON_MATCH_FAIL_NOTIFY, &notify);
        }
    }

    pub(crate) fn cancel_session_dungeon_match(&mut self, session_id: u64, manual: bool) {
        let Some(match_id) = self.dungeon_match_by_session.get(&session_id).copied() else {
            return;
        };
        let Some(match_state) = self.dungeon_matches.remove(&match_id) else {
            self.dungeon_match_by_session.remove(&session_id);
            return;
        };
        for (session, _) in &match_state.members {
            self.dungeon_match_by_session.remove(session);
        }
        let notify = CancelMatchNotify {
            match_entry_id: match_state.entry,
            manual_cancel: manual,
        };
        for (session, _) in &match_state.members {
            if *session != session_id {
                self.send_game(*session, msg_id::DUNGEON_MATCH_CANCEL_NOTIFY, &notify);
            }
        }
    }

    pub(crate) fn cancel_queued_dungeon_group(&mut self, session_id: u64, manual: bool) -> bool {
        let Some(group_id) = self.dungeon_queue_by_session.get(&session_id).copied() else {
            return false;
        };
        let mut removed = None;
        self.dungeon_rt.dungeon_match_queue.retain(|_, groups| {
            if let Some(index) = groups.iter().position(|group| group.id == group_id) {
                removed = Some(groups.remove(index));
            }
            !groups.is_empty()
        });
        let Some(group) = removed else {
            self.dungeon_queue_by_session.remove(&session_id);
            return false;
        };
        for (session, _) in &group.members {
            self.dungeon_queue_by_session.remove(session);
        }
        let notify = CancelMatchNotify {
            match_entry_id: group.entry,
            manual_cancel: manual,
        };
        for (session, _) in &group.members {
            if *session != session_id {
                self.send_game(*session, msg_id::DUNGEON_MATCH_CANCEL_NOTIFY, &notify);
            }
        }
        true
    }

    pub(crate) fn tick_dungeon_matches(&mut self) {
        let now = self.clock.now_ms();
        let queued = self
            .dungeon_rt
            .dungeon_match_queue
            .values()
            .flatten()
            .map(|group| (group.id, group.members[0].0))
            .collect::<Vec<_>>();
        for (group_id, session_id) in queued {
            let invalid = self
                .dungeon_rt
                .dungeon_match_queue
                .values()
                .flatten()
                .find(|group| group.id == group_id)
                .is_some_and(|group| {
                    group.members.iter().any(|(session, role_id)| {
                        self.sessions
                            .get(session)
                            .and_then(|session| session.role.as_ref())
                            .is_none_or(|role| {
                                role.row.id != *role_id
                                    || role.dead
                                    || role.scene_loading
                                    || role.instance_id != 0
                                    || role.scene != group.source_scene
                            })
                    })
                });
            if invalid {
                self.cancel_queued_dungeon_group(session_id, false);
            }
        }
        let ids: Vec<i64> = self.dungeon_matches.keys().copied().collect();
        for id in ids {
            let Some(match_state) = self.dungeon_matches.get(&id) else {
                continue;
            };
            let invalid = match_state.members.iter().any(|(session, role_id)| {
                self.sessions
                    .get(session)
                    .and_then(|session| session.role.as_ref())
                    .is_none_or(|role| {
                        role.row.id != *role_id
                            || role.dead
                            || role.scene_loading
                            || role.instance_id != 0
                            || role.scene != match_state.source_scene
                    })
            });
            if invalid {
                self.cancel_session_dungeon_match(match_state.members[0].0, false);
            } else if now >= match_state.deadline_ms {
                let failed = match_state
                    .members
                    .iter()
                    .find(|(session, _)| !match_state.ready.contains(session))
                    .map(|(session, _)| *session)
                    .unwrap_or(match_state.members[0].0);
                self.fail_dungeon_match(id, failed);
            }
        }
    }

    pub(crate) async fn start_dungeon_match(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = StartMatchReq::decode(body).map_err(|_| "bad StartMatchReq")?;
        if req.match_entry_id == survivor::ENTRY {
            return self.start_survivor_match(session_id, req).await;
        }
        let Some(snapshot) = self.dungeon_role_snapshot(session_id) else {
            return Ok(());
        };
        let selected = req
            .match_data
            .as_ref()
            .and_then(|data| data.multi_dungeon.as_ref());
        let data = self.world_data.data().clone();
        let match_row = data.row("MatchConfig", i64::from(req.match_entry_id));
        let mut valid = !snapshot.dead
            && !snapshot.scene_loading
            && snapshot.instance_id == 0
            && req.operate_id == 0
            && selected.is_some()
            && req
                .match_data
                .as_ref()
                .is_some_and(|data| data.chicken.is_none())
            && req.match_data.as_ref().is_some_and(|data| {
                data.match_entry_id == 0 || data.match_entry_id == i64::from(req.match_entry_id)
            });
        let mut scene = 0;
        let mut multi = 0;
        let mut mark = 0;
        let mut quantity = 0;
        if let (Some(match_row), Some(selected)) = (match_row, selected) {
            scene = selected.dungeon_id;
            multi = selected.multi_dungeon_id;
            mark = selected.mark_id;
            quantity = ro3_data::int(match_row, "_iStartQuantity") as i32;
            valid &= ro3_data::int(match_row, "_iMatchType") == 2
                && (1..=5).contains(&quantity)
                && scene > 0
                && multi > 0
                && multi <= i64::from(i32::MAX)
                && mark > 0
                && mark <= i64::from(i32::MAX);
            if let Some(multi_row) = data.row("TenGameplayConfig", multi) {
                if let Some(boss_id) = multi_row
                    .get("_kBoss")
                    .and_then(serde_json::Value::as_array)
                    .and_then(|marks| marks.get(mark.saturating_sub(1) as usize))
                    .and_then(|mark| mark.get(1))
                    .and_then(serde_json::Value::as_i64)
                {
                    if let Some(boss) = data.row("TenGameplayBossConfig", boss_id) {
                        valid &= ro3_data::int(boss, "_iDungeon") == scene
                            && ro3_data::int(boss, "_iMatchID") == i64::from(req.match_entry_id);
                    } else {
                        valid = false;
                    }
                } else {
                    valid = false;
                }
            } else {
                valid = false;
            }
        } else {
            valid = false;
        }
        let Some(leader_scene) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.scene)
        else {
            return Ok(());
        };
        let mut members = Vec::new();
        if let Some(party) = self.parties.team_of(snapshot.id) {
            valid &= party.leader == snapshot.id;
            for member in &party.members {
                let Some(member_session) = self.role_owner.get(&member.guid).copied() else {
                    continue;
                };
                let Some(role) = self
                    .sessions
                    .get(&member_session)
                    .and_then(|session| session.role.as_ref())
                else {
                    continue;
                };
                if role.scene == leader_scene
                    && !role.scene_loading
                    && !role.dead
                    && role.instance_id == 0
                {
                    members.push((member_session, role.row.id));
                }
            }
            valid &= !members.is_empty() && members.len() as i32 <= quantity;
        } else {
            members.push((session_id, snapshot.id));
        }
        valid &= members.iter().all(|(session, _)| {
            !self.dungeon_match_by_session.contains_key(session)
                && !self.dungeon_queue_by_session.contains_key(session)
        });
        if !valid {
            self.send_game(
                session_id,
                msg_id::DUNGEON_MATCH_START,
                &StartMatchResp {
                    result: ERROR_PARAMETER,
                    match_entry_id: req.match_entry_id,
                    match_data: req.match_data,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        let Some(match_data) = req.match_data.clone() else {
            return Ok(());
        };
        self.dungeon_rt.next_dungeon_group_id =
            self.dungeon_rt.next_dungeon_group_id.saturating_add(1);
        let start_time = self.clock.now_secs() as i64;
        let group = DungeonMatchGroup {
            id: self.dungeon_rt.next_dungeon_group_id,
            entry: req.match_entry_id,
            scene,
            source_scene: leader_scene,
            multi,
            mark,
            data: match_data.clone(),
            members: members.clone(),
            start_time,
        };
        for (session, _) in &members {
            self.dungeon_queue_by_session.insert(*session, group.id);
        }
        self.dungeon_rt
            .dungeon_match_queue
            .entry(req.match_entry_id)
            .or_default()
            .push(group);
        for (session, _) in members {
            self.send_game(
                session,
                msg_id::DUNGEON_MATCH_START,
                &StartMatchResp {
                    result: 0,
                    match_entry_id: req.match_entry_id,
                    match_data: Some(match_data.clone()),
                    match_start_time: start_time,
                },
            );
        }
        self.try_form_dungeon_match(req.match_entry_id).await;
        Ok(())
    }

    pub(crate) async fn try_form_dungeon_match(&mut self, entry: i32) {
        let Some(queued) = self.dungeon_rt.dungeon_match_queue.get(&entry) else {
            return;
        };
        let sizes = queued
            .iter()
            .map(|group| group.members.len())
            .collect::<Vec<_>>();
        let quantity = self
            .world_data
            .data()
            .row("MatchConfig", i64::from(entry))
            .map(|row| ro3_data::int(row, "_iStartQuantity") as usize)
            .unwrap_or(0);
        let Some(selected) = pick_dungeon_groups(&sizes, quantity) else {
            return;
        };
        let groups = self
            .dungeon_rt
            .dungeon_match_queue
            .remove(&entry)
            .unwrap_or_default();
        let mut picked = Vec::new();
        let mut remaining = Vec::new();
        for (index, group) in groups.into_iter().enumerate() {
            if selected.contains(&index) {
                picked.push(group);
            } else {
                remaining.push(group);
            }
        }
        if !remaining.is_empty() {
            self.dungeon_rt.dungeon_match_queue.insert(entry, remaining);
        }
        for group in &picked {
            for (session, _) in &group.members {
                self.dungeon_queue_by_session.remove(session);
            }
        }
        let members = picked
            .iter()
            .flat_map(|group| group.members.iter().copied())
            .collect::<Vec<_>>();
        let first = &picked[0];
        self.next_dungeon_match_id = self.next_dungeon_match_id.saturating_add(1);
        let match_id = self.next_dungeon_match_id;
        let match_state = DungeonMatch {
            entry,
            scene: first.scene,
            source_scene: first.source_scene,
            multi: first.multi,
            mark: first.mark,
            data: first.data.clone(),
            members: members.clone(),
            ready: HashSet::new(),
            deadline_ms: self.clock.now_ms().saturating_add(30_000),
            start_time: picked
                .iter()
                .map(|group| group.start_time)
                .min()
                .unwrap_or(0),
        };
        for (session, _) in &members {
            self.dungeon_match_by_session.insert(*session, match_id);
        }
        self.dungeon_matches.insert(match_id, match_state);
        self.broadcast_dungeon_ready(match_id);
    }

    pub(crate) async fn remind_dungeon_match(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = MatchReadyReminderReq::decode(body).map_err(|_| "bad MatchReadyReminderReq")?;
        let Some(match_id) = self.dungeon_match_by_session.get(&session_id).copied() else {
            self.send_game(
                session_id,
                msg_id::DUNGEON_MATCH_REMINDER,
                &MatchReadyReminderResp {
                    result: ERROR_PARAMETER,
                    match_entry_id: req.match_entry_id,
                    player_id: req.player_id,
                    reminded_player_id: req.reminded_player_id,
                },
            );
            return Ok(());
        };
        let Some(actor_role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        let now = self.clock.now_ms();
        let valid = self.dungeon_matches.get(&match_id).is_some_and(|state| {
            state.entry == req.match_entry_id
                && req.player_id == actor_role
                && req.reminded_player_id != actor_role
                && state
                    .members
                    .iter()
                    .any(|(_, role)| *role == req.reminded_player_id)
                && !state.ready.contains(
                    &state
                        .members
                        .iter()
                        .find(|(_, role)| *role == req.reminded_player_id)
                        .map(|(session, _)| *session)
                        .unwrap_or(session_id),
                )
                && self
                    .dungeon_rt
                    .dungeon_reminders
                    .get(&(match_id, actor_role, req.reminded_player_id))
                    .is_none_or(|last| now.saturating_sub(*last) >= 5_000)
        });
        self.send_game(
            session_id,
            msg_id::DUNGEON_MATCH_REMINDER,
            &MatchReadyReminderResp {
                result: if valid { 0 } else { ERROR_PARAMETER },
                match_entry_id: req.match_entry_id,
                player_id: actor_role,
                reminded_player_id: req.reminded_player_id,
            },
        );
        if valid {
            self.dungeon_rt
                .dungeon_reminders
                .insert((match_id, actor_role, req.reminded_player_id), now);
            if let Some((target_session, _)) =
                self.dungeon_matches.get(&match_id).and_then(|state| {
                    state
                        .members
                        .iter()
                        .find(|(_, role)| *role == req.reminded_player_id)
                })
            {
                self.send_game(
                    *target_session,
                    msg_id::DUNGEON_MATCH_REMINDER_NOTIFY,
                    &MatchReadyReminderNotify {
                        match_entry_id: req.match_entry_id,
                        reminder_player_id: actor_role,
                    },
                );
            }
        }
        Ok(())
    }

    pub(crate) async fn ready_dungeon_match(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = MatchReadyReq::decode(body).map_err(|_| "bad MatchReadyReq")?;
        if req.match_entry_id == survivor::ENTRY {
            self.ready_survivor_match(session_id, req).await;
            return Ok(());
        }
        let Some(match_id) = self.dungeon_match_by_session.get(&session_id).copied() else {
            self.send_game(
                session_id,
                msg_id::DUNGEON_MATCH_READY,
                &MatchReadyResp {
                    result: ERROR_PARAMETER,
                    match_entry_id: req.match_entry_id,
                    player_id: req.player_id,
                    is_ready: req.is_ready,
                },
            );
            return Ok(());
        };
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        let valid = self.dungeon_matches.get(&match_id).is_some_and(|state| {
            state.entry == req.match_entry_id
                && req.player_id == role_id
                && self.clock.now_ms() < state.deadline_ms
        });
        self.send_game(
            session_id,
            msg_id::DUNGEON_MATCH_READY,
            &MatchReadyResp {
                result: if valid { 0 } else { ERROR_PARAMETER },
                match_entry_id: req.match_entry_id,
                player_id: role_id,
                is_ready: req.is_ready,
            },
        );
        if !valid {
            return Ok(());
        }
        if !req.is_ready {
            self.fail_dungeon_match(match_id, session_id);
            return Ok(());
        }
        if let Some(state) = self.dungeon_matches.get_mut(&match_id) {
            state.ready.insert(session_id);
        }
        self.broadcast_dungeon_ready(match_id);
        let all_ready = self
            .dungeon_matches
            .get(&match_id)
            .is_some_and(|state| state.ready.len() == state.members.len());
        if !all_ready {
            return Ok(());
        }
        let Some(state) = self.dungeon_matches.remove(&match_id) else {
            return Ok(());
        };
        for (session, _) in &state.members {
            self.dungeon_match_by_session.remove(session);
        }
        let team_id =
            self.parties
                .team_of(state.members[0].1)
                .filter(|party| {
                    party.members.len() == state.members.len()
                        && state.members.iter().all(|(_, role)| {
                            party.members.iter().any(|member| member.guid == *role)
                        })
                })
                .map(|party| party.team_id)
                .unwrap_or(0);
        let request = EnterDungeonReq {
            scene_entry: state.scene,
            init_data: Some(ro3_proto::romsg::DungeonInitData {
                multi_dungeon_init_data: Some(ro3_proto::romsg::MultiDungeonInitData {
                    multi_dungeon_id: state.multi as i32,
                    mark_id: state.mark as i32,
                    team_id,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        let entered = self
            .enter_dungeon_inner(
                state.members[0].0,
                &request.encode_to_vec(),
                Some(state.members.clone()),
            )
            .await
            .is_ok()
            && self
                .sessions
                .get(&state.members[0].0)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|role| role.instance_id != 0);
        if entered {
            let notify = StartMatchNotify {
                match_entry_id: state.entry,
                match_data: Some(state.data),
                ..Default::default()
            };
            for (session, _) in &state.members {
                self.send_game(*session, msg_id::DUNGEON_MATCH_START_NOTIFY, &notify);
            }
        } else {
            let notify = CancelMatchNotify {
                match_entry_id: state.entry,
                manual_cancel: false,
            };
            for (session, _) in &state.members {
                self.send_game(*session, msg_id::DUNGEON_MATCH_CANCEL_NOTIFY, &notify);
            }
        }
        Ok(())
    }

    pub(crate) async fn cancel_dungeon_match(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = CancelMatchReq::decode(body).map_err(|_| "bad CancelMatchReq")?;
        if self.survivor_cancel(session_id, &req).await {
            return Ok(());
        }
        if req.match_entry_id == casual_battle::ACTIVITY_ID {
            return self.cancel_casual_signup(session_id, &req).await;
        }
        let valid = req.operate_id == 0
            && (self
                .dungeon_match_by_session
                .get(&session_id)
                .is_some_and(|id| {
                    self.dungeon_matches
                        .get(id)
                        .is_some_and(|state| state.entry == req.match_entry_id)
                })
                || self
                    .dungeon_queue_by_session
                    .get(&session_id)
                    .is_some_and(|id| {
                        self.dungeon_rt
                            .dungeon_match_queue
                            .values()
                            .flatten()
                            .any(|group| group.id == *id && group.entry == req.match_entry_id)
                    }));
        self.send_game(
            session_id,
            msg_id::DUNGEON_MATCH_CANCEL,
            &CancelMatchResp {
                result: if valid { 0 } else { ERROR_PARAMETER },
                match_entry_id: req.match_entry_id,
                ..Default::default()
            },
        );
        if valid && !self.cancel_queued_dungeon_group(session_id, true) {
            self.cancel_session_dungeon_match(session_id, true);
        }
        Ok(())
    }

    pub(crate) async fn enter_dungeon(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        Box::pin(self.enter_dungeon_inner(session_id, body, None)).await
    }

    /// `DungeonCatalog.Resolve`: ordinary kind 1/2 accepts mode 6/24, plus reconstructed
    /// scripted mode-26 scenes such as 1010601 DanceParty.
    pub(crate) fn ordinary_dungeon_mode(
        catalog: &scripted::ScriptedCatalog,
        scene_entry: i64,
        config: &serde_json::Value,
    ) -> bool {
        matches!(ro3_data::int(config, "_iDungeonType"), 1 | 2)
            && (matches!(ro3_data::int(config, "_iGamePlayType"), 6 | 24)
                || (ro3_data::int(config, "_iGamePlayType") == 26
                    && catalog.get(scene_entry).is_some()))
    }

    /// `DungeonService.Admission`: every direct and matched entry shares state, condition
    /// and Journey checks before any return point is persisted.
    pub(crate) fn dungeon_admission(
        &self,
        role: &RoleInWorld,
        config: &serde_json::Value,
        scene_entry: i64,
    ) -> i32 {
        if role.scene_loading {
            return npc::ERROR_SWITCHING_SCENES;
        }
        if role.dead {
            return 28;
        }
        if role.instance_id != 0 {
            return 7107;
        }
        let data = self.world_data.data();
        let context = FunctionContext {
            data,
            role: &role.row,
            items: &role.items,
            currency: &role.currency,
            task_book: role.task_book.as_ref().map(|(book, _)| book),
            server_start_secs: self.config.server_open_time_secs,
            now_secs: self.clock.now_secs(),
        };
        if !function_condition(&context, ro3_data::int(config, "_iDungoenLockCondition"), 0)
            || !function_condition(
                &context,
                ro3_data::int(config, "_iDungeonConditionConfig"),
                0,
            )
        {
            return 28;
        }
        if ro3_data::int(config, "_iGamePlayType") == 24
            && !self.journey_can_enter(role, scene_entry)
        {
            return 105;
        }
        0
    }

    pub(crate) fn journey_can_enter(&self, role: &RoleInWorld, scene_entry: i64) -> bool {
        let Some(activity) = role.new_activity.activity_info.get(&112) else {
            return false;
        };
        if activity.is_shielded || activity.state == "_close" {
            return false;
        }
        let now = self.clock.now_secs() as i64;
        if now < activity.cur_start_time || now >= activity.cur_end_time {
            return false;
        }
        let Some(ro3_proto::romsg::player_activity_param::Val::Journey(journey)) = activity
            .activity_param
            .as_ref()
            .and_then(|param| param.val.as_ref())
        else {
            return false;
        };
        let data = self.world_data.data();
        journey.cur_act_ids.keys().copied().any(|act_id| {
            let Some(actions) = data
                .row("JourneyActConfig", act_id)
                .and_then(|row| row.get("_iAction"))
                .and_then(serde_json::Value::as_array)
            else {
                return false;
            };
            let Some(first) = actions.first().and_then(serde_json::Value::as_array) else {
                return false;
            };
            if first.len() < 3
                || ro3_data::number(&first[0]).unwrap_or(0.0) != 407.0
                || ro3_data::number(&first[1]).unwrap_or(0.0) != scene_entry as f64
            {
                return false;
            }
            let npc = ro3_data::number(&first[2]).unwrap_or(0.0) as i64;
            data.table("NpcLevelPointRespawnConfig")
                .values()
                .any(|row| {
                    ro3_data::int(row, "_iMapid") == scene_entry
                        && ro3_data::int(row, "_iNpcid") == npc
                })
        })
    }

    pub(crate) async fn enter_dungeon_inner(
        &mut self,
        session_id: u64,
        body: &[u8],
        forced_members: Option<Vec<(u64, i64)>>,
    ) -> Result<(), String> {
        let req = EnterDungeonReq::decode(body).map_err(|_| "bad EnterDungeonReq")?;
        if forced_members.is_none() && (2100009..=2100011).contains(&req.scene_entry) {
            return self.training_enter(session_id, req.scene_entry).await;
        }
        if Box::pin(self.try_enter_guild_challenge(session_id, &req)).await? {
            return Ok(());
        }
        if forced_members.is_none() && Box::pin(self.try_enter_onepiece(session_id, &req)).await? {
            return Ok(());
        }
        let Some(snapshot) = self.dungeon_role_snapshot(session_id) else {
            return Ok(());
        };
        if forced_members.is_none() && req.scene_entry == self.guild_home_scene() {
            self.enter_guild_home(session_id, true).await?;
            return Ok(());
        }
        if forced_members.is_none() {
            if let Ok(Some(())) = self.try_enter_league(session_id, req.scene_entry).await {
                return Ok(());
            }
        }
        let role = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref());
        if forced_members.is_none() {
            let territory_zone = self
                .world_data
                .data()
                .table("GVGWarZoneConfig")
                .values()
                .find(|row| ro3_data::int(row, "_iDungeonID") == req.scene_entry)
                .map(|row| ro3_data::int(row, "_iID") as i32);
            if let Some(zone_id) = territory_zone {
                let role_id = role.map(|role| role.row.id);
                self.territory_enqueue(session_id, zone_id).await?;
                if let Some(role_id) = role_id {
                    if self
                        .territory_store
                        .territory_queue(role_id)
                        .await
                        .map_err(|error| error.to_string())?
                        .is_some()
                    {
                        self.send_game(
                            session_id,
                            msg_id::DUNGEON_ENTER,
                            &EnterDungeonRsp { result: 0 },
                        );
                    }
                }
                return Ok(());
            }
        }
        let data = self.world_data.data().clone();
        let config = data.row("DungeonConfig", req.scene_entry);
        if let Some(role) = role.as_ref() {
            if let Some(config) = config {
                let admission = self.dungeon_admission(role, config, req.scene_entry);
                if admission != 0 {
                    self.send_game(
                        session_id,
                        msg_id::DUNGEON_ENTER,
                        &EnterDungeonRsp { result: admission },
                    );
                    return Ok(());
                }
            }
        }
        let valid_role = role.is_some()
            && req.scene_entry > 0
            && req
                .param
                .as_ref()
                .is_none_or(|param| param == &Default::default());
        let multi_init = req
            .init_data
            .as_ref()
            .and_then(|init| init.multi_dungeon_init_data);
        let ordinary = config.is_some_and(|row| {
            Self::ordinary_dungeon_mode(&self.dungeon_rt.scripted_catalog, req.scene_entry, row)
        });
        let multi_boss = data
            .table("TenGameplayBossConfig")
            .values()
            .any(|row| ro3_data::int(row, "_iDungeon") == req.scene_entry);
        let mut valid_init = req
            .init_data
            .as_ref()
            .is_none_or(|init| init == &Default::default());
        let mut min_players = 1;
        let mut max_players = 1;
        if let Some(init) = multi_init.as_ref() {
            let mut rest = req.init_data.clone().unwrap_or_default();
            rest.multi_dungeon_init_data = None;
            valid_init = rest == Default::default()
                && init.multi_dungeon_id > 0
                && init.mark_id > 0
                && init.dungeon_id == 0
                && init.team_id >= 0
                && !init.is_match
                && !init.need_create_team
                && init.origin.is_none();
            if let Some(multi) = data.row("TenGameplayConfig", i64::from(init.multi_dungeon_id)) {
                let marks = multi.get("_kBoss").and_then(serde_json::Value::as_array);
                let mark =
                    marks.and_then(|marks| marks.get(init.mark_id.saturating_sub(1) as usize));
                if let Some(mark) = mark {
                    if let Some(boss_id) = mark.get(1).and_then(serde_json::Value::as_i64) {
                        if let Some(boss) = data.row("TenGameplayBossConfig", boss_id) {
                            let role_limit = config
                                .map(|row| ro3_data::int(row, "_iRoleCntLimit"))
                                .unwrap_or(0);
                            let limits = multi.get("_kLimit").and_then(serde_json::Value::as_array);
                            let min = limits
                                .and_then(|values| values.first())
                                .and_then(serde_json::Value::as_i64)
                                .unwrap_or(1);
                            let max = limits
                                .and_then(|values| values.get(1))
                                .and_then(serde_json::Value::as_i64)
                                .unwrap_or(role_limit)
                                .min(role_limit);
                            min_players = min;
                            max_players = max;
                            let now = self.clock.now_secs();
                            let context = FunctionContext {
                                data: &data,
                                role: &snapshot.row,
                                items: &snapshot.items,
                                currency: &snapshot.currency,
                                task_book: snapshot.task_book.as_ref(),
                                server_start_secs: self.config.server_open_time_secs,
                                now_secs: now,
                            };
                            let unlock = |condition| {
                                condition == 0 || function_condition(&context, condition, 0)
                            };
                            valid_init &= role_limit >= 1
                                && self.role_function_open(
                                    self.sessions[&session_id].role.as_ref().expect("live role"),
                                    if ro3_data::int(multi, "_iDungeonType") == 10 {
                                        61
                                    } else {
                                        62
                                    },
                                )
                                && (init.team_id > 0
                                    || forced_members.is_some()
                                    || (min <= 1 && max >= 1))
                                && ro3_data::int(boss, "_iDungeon") == req.scene_entry
                                && ro3_data::int(boss, "_iBoss") > 0
                                && unlock(ro3_data::int(multi, "_kUnlock"))
                                && unlock(ro3_data::int(multi, "_kPersonalUnlock"))
                                && unlock(ro3_data::int(boss, "_kUnlock"))
                                && unlock(ro3_data::int(boss, "_kPersonalUnlock"));
                        } else {
                            valid_init = false;
                        }
                    } else {
                        valid_init = false;
                    }
                } else {
                    valid_init = false;
                }
            } else {
                valid_init = false;
            }
        }
        let point = self.world_data.map(req.scene_entry).arrival();
        let mode_valid = if multi_init.is_some() {
            config.is_some() && valid_init
        } else if (2100009..=2100011).contains(&req.scene_entry) {
            true
        } else {
            valid_init && ordinary && !multi_boss
        };
        let scripted_scene = if multi_init.is_none() {
            self.dungeon_rt
                .scripted_catalog
                .get(req.scene_entry)
                .cloned()
        } else {
            None
        };
        if self
            .dungeon_rt
            .scripted_catalog
            .is_rejected(req.scene_entry)
            || scripted_scene
                .as_ref()
                .is_some_and(|scene| !self.validate_scripted_scene(scene))
        {
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &EnterDungeonRsp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(());
        }
        if !valid_role || !mode_valid || point.is_none() {
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &EnterDungeonRsp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(());
        }
        let Some(leader_scene) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.scene)
        else {
            return Ok(());
        };
        let mut participants = Vec::new();
        let mut party_valid = true;
        if let Some(forced_members) = forced_members {
            let mut seen_sessions = HashSet::new();
            let mut seen_roles = HashSet::new();
            for (member_session, role_id) in forced_members {
                if !seen_sessions.insert(member_session) || !seen_roles.insert(role_id) {
                    party_valid = false;
                    continue;
                }
                let Some(role) = self
                    .sessions
                    .get(&member_session)
                    .and_then(|session| session.role.as_ref())
                else {
                    party_valid = false;
                    continue;
                };
                if role.row.id != role_id
                    || role.scene != leader_scene
                    || role.scene_loading
                    || role.instance_id != 0
                    || config.is_some_and(|config| {
                        self.dungeon_admission(role, config, req.scene_entry) != 0
                    })
                {
                    party_valid = false;
                    continue;
                }
                participants.push((member_session, role.row.id, role.scene, role.pos, role.face));
            }
            let count = participants.len() as i64;
            party_valid &= count >= min_players.max(1) && count <= max_players.max(1);
        } else if let Some(init) = multi_init.as_ref().filter(|init| init.team_id > 0) {
            if let Some(party) = self.parties.team_of(snapshot.id) {
                party_valid = party.team_id == init.team_id && party.leader == snapshot.id;
                for member in &party.members {
                    let Some(member_session) = self.role_owner.get(&member.guid).copied() else {
                        continue;
                    };
                    let Some(role) = self
                        .sessions
                        .get(&member_session)
                        .and_then(|session| session.role.as_ref())
                    else {
                        continue;
                    };
                    if role.scene == leader_scene
                        && !role.scene_loading
                        && !role.dead
                        && role.instance_id == 0
                    {
                        participants.push((
                            member_session,
                            role.row.id,
                            role.scene,
                            role.pos,
                            role.face,
                        ));
                    }
                }
                let count = participants.len() as i64;
                party_valid &= count >= min_players.max(1) && count <= max_players.max(1);
            } else {
                party_valid = false;
            }
        } else {
            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
            else {
                return Ok(());
            };
            participants.push((session_id, role.row.id, role.scene, role.pos, role.face));
        }
        if !party_valid || participants.is_empty() {
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &EnterDungeonRsp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(());
        }
        let mut updates = Vec::with_capacity(participants.len());
        for (_, role_id, scene, pos, face) in &participants {
            let raw = self
                .roles
                .load_dungeon_state(*role_id)
                .await
                .map_err(|error| format!("dungeon state load: {error}"))?;
            let mut state = match raw.as_deref() {
                Some(bytes) => dungeons::DungeonState::decode(bytes)
                    .map_err(|_| "corrupt dungeon state".to_string())?,
                None => dungeons::DungeonState::default(),
            };
            state.return_position = Some(dungeons::DungeonReturnPosition {
                scene: *scene,
                x: pos[0],
                y: pos[1],
                z: pos[2],
                face: *face,
            });
            let encoded = state
                .encode()
                .map_err(|error| format!("dungeon state encode: {error}"))?;
            updates.push((*role_id, raw, encoded));
        }
        if let Err(error) = self.roles.save_dungeon_states(updates).await {
            warn!(session_id, %error, "dungeon return position batch save failed");
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &EnterDungeonRsp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(());
        }
        let instance_id = match self.roles.allocate_instance_id().await {
            Ok(instance_id) => instance_id,
            Err(error) => {
                warn!(session_id, %error, "dungeon instance allocation failed");
                self.send_game(
                    session_id,
                    msg_id::DUNGEON_ENTER,
                    &EnterDungeonRsp {
                        result: ERROR_UNKNOWN,
                    },
                );
                return Ok(());
            }
        };
        self.next_instance_id = self.next_instance_id.max(instance_id);
        let started_at = self.clock.now_ms();
        let duration_ms = self
            .world_data
            .data()
            .row("DungeonConfig", req.scene_entry)
            .map(|row| ro3_data::int(row, "_iLimitTime"))
            .unwrap_or(1000)
            .clamp(1000, i64::from(i32::MAX)) as u64;
        self.instance_started_ms.insert(instance_id, started_at);
        self.instance_deadlines
            .insert(instance_id, started_at.saturating_add(duration_ms));
        if let Some(init) = multi_init {
            self.instance_init.insert(instance_id, init);
            self.instance_leaders.insert(instance_id, snapshot.id);
        }
        if let Some(scene) = scripted_scene {
            self.instance_scripts.insert(
                instance_id,
                InstanceScript {
                    scene,
                    step: 0,
                    seen: HashSet::new(),
                    hold_until: None,
                    step_generation: 0,
                    step_started: false,
                    actors: scripted::SceneActors::new(),
                },
            );
        }
        let Some(point) = point else {
            return Ok(());
        };
        for (member_session, _, _, _, _) in participants {
            self.send_game(
                member_session,
                msg_id::DUNGEON_ENTER,
                &EnterDungeonRsp { result: 0 },
            );
            self.cross_map_travel(member_session, req.scene_entry, point, instance_id);
        }
        Ok(())
    }

    pub(crate) async fn leave_dungeon(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let _ = LeaveDungeonReq::decode(body).map_err(|_| "bad LeaveDungeonReq")?;
        let Some(snapshot) = self.dungeon_role_snapshot(session_id) else {
            return Ok(());
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        if role.instance_id == 0 || role.scene_loading {
            self.send_game(
                session_id,
                msg_id::DUNGEON_LEAVE,
                &LeaveDungeonRsp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(());
        }
        let raw = self
            .roles
            .load_dungeon_state(snapshot.id)
            .await
            .map_err(|error| format!("dungeon state load: {error}"))?;
        let state = match raw.as_deref() {
            Some(bytes) => dungeons::DungeonState::decode(bytes)
                .map_err(|_| "corrupt dungeon state".to_string())?,
            None => dungeons::DungeonState::default(),
        };
        let Some(position) = state.return_position else {
            self.send_game(
                session_id,
                msg_id::DUNGEON_LEAVE,
                &LeaveDungeonRsp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(());
        };
        self.send_game(
            session_id,
            msg_id::DUNGEON_LEAVE,
            &LeaveDungeonRsp { result: 0 },
        );
        self.cross_map_travel(
            session_id,
            position.scene,
            ro3_data::MapPoint {
                x: position.x,
                y: position.y,
                z: position.z,
                face: position.face,
            },
            0,
        );
        Ok(())
    }

    pub(crate) async fn send_dungeon_sync(&mut self, session_id: u64) {
        let Some(snapshot) = self.dungeon_role_snapshot(session_id) else {
            return;
        };
        let raw = match self.roles.load_dungeon_state(snapshot.id).await {
            Ok(raw) => raw,
            Err(error) => {
                warn!(session_id, %error, "dungeon state load failed");
                return;
            }
        };
        let mut valid = true;
        let mut state = match raw.as_deref() {
            Some(bytes) => match dungeons::DungeonState::decode(bytes) {
                Ok(state) => state,
                Err(error) => {
                    warn!(session_id, %error, "dungeon state is corrupt; preserving stored bytes");
                    valid = false;
                    dungeons::DungeonState::default()
                }
            },
            None => dungeons::DungeonState::default(),
        };
        let data = self.world_data.data().clone();
        let now = self.clock.now_secs();
        let context = FunctionContext {
            data: &data,
            role: &snapshot.row,
            items: &snapshot.items,
            currency: &snapshot.currency,
            task_book: snapshot.task_book.as_ref(),
            server_start_secs: self.config.server_open_time_secs,
            now_secs: now,
        };
        let mut info = dungeons::build(
            &data,
            &mut state,
            snapshot.row.career,
            i64::try_from(now).unwrap_or(i64::MAX),
            self.config.utc_offset_seconds,
            |condition| condition == 0 || function_condition(&context, condition, 0),
        );
        for dungeon in info.dungeon_info.values_mut() {
            let multi = data.row("TenGameplayConfig", i64::from(dungeon.multi_dungeon_id));
            let Some(marks) = multi
                .and_then(|multi| multi.get("_kBoss"))
                .and_then(serde_json::Value::as_array)
            else {
                continue;
            };
            for (index, award) in dungeon.award_info.iter_mut().enumerate() {
                let Some(boss) = marks
                    .get(index)
                    .and_then(|mark| mark.get(1))
                    .and_then(serde_json::Value::as_i64)
                    .and_then(|boss| data.row("TenGameplayBossConfig", boss))
                else {
                    continue;
                };
                let hall = self
                    .realm_hall_for_boss(ro3_data::int(boss, "_iBoss") as i32)
                    .await;
                let (blessing, honor) = dungeon_specials::realm_award_view(
                    &data,
                    &state.realm,
                    &format!("{}:{}", dungeon.multi_dungeon_id, index + 1),
                    boss,
                    hall.as_ref(),
                    i64::try_from(now).unwrap_or(i64::MAX),
                );
                dungeon_specials::apply_realm_award_view(award, blessing, honor);
            }
        }
        if valid {
            match state.encode() {
                Ok(encoded) if encoded != raw.clone().unwrap_or_default() => {
                    if let Err(error) = self
                        .roles
                        .save_dungeon_state(snapshot.id, raw, encoded)
                        .await
                    {
                        warn!(session_id, %error, "dungeon state save failed");
                    }
                }
                Ok(_) => {}
                Err(error) => warn!(session_id, %error, "dungeon state encode failed"),
            }
        }
        let version = self.next_sync_version(session_id, msg_id::DUNGEON_SYNC);
        self.send_game(
            session_id,
            msg_id::DUNGEON_SYNC,
            &dungeons::full_increment(info, version),
        );
        if self
            .realm_attempts
            .get(&snapshot.instance_id)
            .is_some_and(|attempt| attempt.preparing)
        {
            self.send_realm_snapshot(snapshot.instance_id);
        }
    }

    pub(crate) async fn claim_dungeon_first_pass(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req =
            ClaimFirstPassAwardReq::decode(body).map_err(|_| "bad first-pass claim".to_string())?;
        let Some(snapshot) = self.dungeon_role_snapshot(session_id) else {
            return Ok(());
        };
        let data = self.world_data.data().clone();
        let Some(multi) = data.row("TenGameplayConfig", i64::from(req.multi_dungeon_id)) else {
            self.send_game(
                session_id,
                msg_id::DUNGEON_CLAIM_FIRST_PASS,
                &ClaimFirstPassAwardResp {
                    result: ERROR_PARAMETER,
                    multi_dungeon_id: req.multi_dungeon_id,
                    mark_id: req.mark_id,
                },
            );
            return Ok(());
        };
        let Some(boss_mark) = multi
            .get("_kBoss")
            .and_then(serde_json::Value::as_array)
            .and_then(|marks| marks.get(req.mark_id.saturating_sub(1) as usize))
        else {
            self.send_game(
                session_id,
                msg_id::DUNGEON_CLAIM_FIRST_PASS,
                &ClaimFirstPassAwardResp {
                    result: ERROR_PARAMETER,
                    multi_dungeon_id: req.multi_dungeon_id,
                    mark_id: req.mark_id,
                },
            );
            return Ok(());
        };
        let Some(boss) = boss_mark
            .get(1)
            .and_then(serde_json::Value::as_i64)
            .and_then(|boss_id| data.row("TenGameplayBossConfig", boss_id))
        else {
            self.send_game(
                session_id,
                msg_id::DUNGEON_CLAIM_FIRST_PASS,
                &ClaimFirstPassAwardResp {
                    result: ERROR_PARAMETER,
                    multi_dungeon_id: req.multi_dungeon_id,
                    mark_id: req.mark_id,
                },
            );
            return Ok(());
        };
        let now = self.clock.now_secs();
        let context = FunctionContext {
            data: &data,
            role: &snapshot.row,
            items: &snapshot.items,
            currency: &snapshot.currency,
            task_book: snapshot.task_book.as_ref(),
            server_start_secs: self.config.server_open_time_secs,
            now_secs: now,
        };
        let unlock = |condition| condition == 0 || function_condition(&context, condition, 0);
        if !unlock(ro3_data::int(multi, "_kUnlock"))
            || !unlock(ro3_data::int(multi, "_kPersonalUnlock"))
            || !unlock(ro3_data::int(boss, "_kUnlock"))
            || !unlock(ro3_data::int(boss, "_kPersonalUnlock"))
        {
            self.send_game(
                session_id,
                msg_id::DUNGEON_CLAIM_FIRST_PASS,
                &ClaimFirstPassAwardResp {
                    result: ERROR_PARAMETER,
                    multi_dungeon_id: req.multi_dungeon_id,
                    mark_id: req.mark_id,
                },
            );
            return Ok(());
        }
        let raw = self
            .roles
            .load_dungeon_state(snapshot.id)
            .await
            .map_err(|error| format!("dungeon state load: {error}"))?;
        let mut state = match raw.as_deref() {
            Some(bytes) => dungeons::DungeonState::decode(bytes)
                .map_err(|_| "corrupt dungeon state".to_string())?,
            None => dungeons::DungeonState::default(),
        };
        let key = format!("{}:{}", req.multi_dungeon_id, req.mark_id);
        let passed = state.records.get(&key).is_some_and(|record| record.passed);
        let result = if state.first_pass_paid.contains(&key) {
            ERROR_REWARD_CLAIMED
        } else if !passed || ro3_data::int(boss, "_iPartAward") <= 0 {
            ERROR_PARAMETER
        } else {
            0
        };
        if result != 0 {
            self.send_dungeon_sync(session_id).await;
            self.send_game(
                session_id,
                msg_id::DUNGEON_CLAIM_FIRST_PASS,
                &ClaimFirstPassAwardResp {
                    result,
                    multi_dungeon_id: req.multi_dungeon_id,
                    mark_id: req.mark_id,
                },
            );
            return Ok(());
        }
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        let open_day = ro3_data::GameData::server_day(self.config.server_open_time_secs, now)
            .min(i32::MAX as i64) as i32;
        let reward = match progression::reward(
            &data,
            &role,
            ro3_data::int(boss, "_iPartAward"),
            i64::from(open_day),
        ) {
            Ok(reward) => reward,
            Err(error) => {
                self.send_game(
                    session_id,
                    msg_id::DUNGEON_CLAIM_FIRST_PASS,
                    &ClaimFirstPassAwardResp {
                        result: error,
                        multi_dungeon_id: req.multi_dungeon_id,
                        mark_id: req.mark_id,
                    },
                );
                return Ok(());
            }
        };
        state.first_pass_paid.insert(key);
        let encoded = state
            .encode()
            .map_err(|error| format!("dungeon state encode: {error}"))?;
        let run_key = format!(
            "first-pass:{}:{}:{}",
            req.multi_dungeon_id, req.mark_id, state.season_start
        );
        if let Err(error) = self
            .roles
            .save_dungeon_settlement(
                role.row.id,
                run_key,
                now as i64,
                raw,
                encoded,
                reward.level,
                reward.exp,
                reward.job_level,
                reward.job_exp,
                reward.items.clone(),
                reward.currency.clone(),
            )
            .await
        {
            warn!(session_id, %error, "dungeon first-pass claim save failed");
            self.send_game(
                session_id,
                msg_id::DUNGEON_CLAIM_FIRST_PASS,
                &ClaimFirstPassAwardResp {
                    result: ERROR_UNKNOWN,
                    multi_dungeon_id: req.multi_dungeon_id,
                    mark_id: req.mark_id,
                },
            );
            return Ok(());
        }
        if let Some(current) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            current.row.level = reward.level;
            current.row.exp = reward.exp;
            current.row.job_level = reward.job_level;
            current.row.job_exp = reward.job_exp;
            current.items = reward.items;
            current.currency = reward.currency;
        }
        self.send_items_sync(session_id).await;
        self.send_base_info_sync(session_id);
        self.send_dungeon_sync(session_id).await;
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, false);
        self.publish_power(session_id, false).await;
        self.send_game(
            session_id,
            msg_id::DUNGEON_CLAIM_FIRST_PASS,
            &ClaimFirstPassAwardResp {
                result: 0,
                multi_dungeon_id: req.multi_dungeon_id,
                mark_id: req.mark_id,
            },
        );
        Ok(())
    }

    pub(crate) async fn dungeon_set_job_position(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req =
            MultiDungeonSetJobPositionReq::decode(body).map_err(|_| "bad dungeon position")?;
        let Some(snapshot) = self.dungeon_role_snapshot(session_id) else {
            return Ok(());
        };
        let raw = self
            .roles
            .load_dungeon_state(snapshot.id)
            .await
            .map_err(|error| format!("dungeon state load: {error}"))?;
        let mut state = match raw.as_deref() {
            Some(bytes) => dungeons::DungeonState::decode(bytes)
                .map_err(|_| "corrupt dungeon state".to_string())?,
            None => dungeons::DungeonState::default(),
        };
        let positions = dungeons::valid_positions(self.world_data.data(), snapshot.row.career);
        let result = if positions.contains(&req.job_position) {
            state.job_position = req.job_position;
            let encoded = state
                .encode()
                .map_err(|error| format!("dungeon state encode: {error}"))?;
            match self
                .roles
                .save_dungeon_state(snapshot.id, raw, encoded)
                .await
            {
                Ok(()) => 0,
                Err(error) => {
                    warn!(session_id, %error, "dungeon position save failed");
                    ERROR_PARAMETER
                }
            }
        } else {
            ERROR_PARAMETER
        };
        self.send_game(
            session_id,
            msg_id::DUNGEON_SET_JOB_POSITION,
            &MultiDungeonSetJobPositionResp { result },
        );
        if result == 0 {
            self.send_dungeon_sync(session_id).await;
        }
        Ok(())
    }

    pub(crate) async fn dungeon_set_guide(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = MultiDungeonSetJobPositionGuideFlagReq::decode(body)
            .map_err(|_| "bad dungeon guide flag")?;
        let Some(snapshot) = self.dungeon_role_snapshot(session_id) else {
            return Ok(());
        };
        let raw = self
            .roles
            .load_dungeon_state(snapshot.id)
            .await
            .map_err(|error| format!("dungeon state load: {error}"))?;
        let mut state = match raw.as_deref() {
            Some(bytes) => dungeons::DungeonState::decode(bytes)
                .map_err(|_| "corrupt dungeon state".to_string())?,
            None => dungeons::DungeonState::default(),
        };
        let previous_guide = state.first_setted;
        state.first_setted = req.guide_flag;
        let encoded = state
            .encode()
            .map_err(|error| format!("dungeon state encode: {error}"))?;
        let result = match self
            .roles
            .save_dungeon_state(snapshot.id, raw, encoded)
            .await
        {
            Ok(()) => 0,
            Err(error) => {
                warn!(session_id, %error, "dungeon guide save failed");
                ERROR_PARAMETER
            }
        };
        self.send_game(
            session_id,
            msg_id::DUNGEON_SET_GUIDE,
            &MultiDungeonSetJobPositionGuideFlagResp {
                result,
                guide_flag: if result == 0 {
                    req.guide_flag
                } else {
                    previous_guide
                },
            },
        );
        if result == 0 {
            self.send_dungeon_sync(session_id).await;
        }
        Ok(())
    }
}
