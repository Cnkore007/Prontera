//! Session attachment, role selection, checkpoints, graceful drain, reconnect, and world loop.

use super::*;

impl LoopState {
    pub(crate) fn new(
        config: WorldConfig,
        roles: Arc<RoleStore>,
        world_data: Arc<WorldData>,
        metrics: Arc<WorldMetrics>,
        gate_auths: Arc<GateAuthRegistry>,
        limiter: Arc<parking_lot::Mutex<reconnect::RefusalLimiter>>,
    ) -> Self {
        let clock = clock::SystemClock::shared();
        let now = clock.now_ms();
        let now_instant = clock.now_instant();
        let social_store = ro3_db::social_growth::SocialStore::new(Arc::clone(roles.db()));
        Self {
            config,
            clock,
            stores: WorldCoreStores {
                checkpoints: roles.clone(),
                party_store: PartyStore::new(Arc::clone(roles.db())),
            },
            lifecycle: LifecycleState {
                drain: DrainState::default(),
                pending_role_cleanups: HashSet::new(),
                pending_session_cleanups: HashSet::new(),
                parties_disabled: false,
                last_party_refresh: now_instant,
            },
            timers: WorldTimers {
                last_escort_tick: now_instant,
                next_league_settlement_tick_ms: 0,
                next_decay_sweep_ms: 0,
                next_name_board_tick_ms: 0,
                next_activity_rollover_ms: 0,
            },
            dungeon_rt: DungeonRuntimeState {
                instance_waves: HashMap::new(),
                dungeon_match_queue: HashMap::new(),
                next_dungeon_group_id: 0,
                dungeon_reminders: HashMap::new(),
                pending_dungeon_failures: Vec::new(),
                pending_ejections: HashMap::new(),
                ejection_attempts: HashMap::new(),
                scripted_catalog: scripted::ScriptedCatalog::load(),
                scripted_mechanics: scripted::MechanicsRuntime::default(),
                valhalla_bosses: HashMap::new(),
                territory_escort_carts: territory_escort::EscortCartActorSync::default(),
            },
            scene_rt: SceneCombatState {
                boss_ground_serial: 0,
                spawned_scenes: HashSet::new(),
                spawn_used: HashMap::new(),
                monster_serial: 0,
                halos: HashMap::new(),
                hymns: Vec::new(),
                next_scene_generation: 0,
            },
            guild_store: GuildStore::new(Arc::clone(roles.db())),
            guild_league_store: GuildLeagueStore::new(Arc::clone(roles.db())),
            market: ro3_db::MarketStore::new(Arc::clone(roles.db())),
            appearance_store: ro3_db::AppearanceStore::new(Arc::clone(roles.db())),
            growth_store: ro3_db::CharacterGrowthStore::new(Arc::clone(roles.db())),
            next_market_tick_ms: 0,
            stalls: HashMap::new(),
            viewed_stalls: HashMap::new(),
            stall_share_at: HashMap::new(),
            league_instances: HashMap::new(),
            league_instance_data: HashMap::new(),
            guild_home_instances: HashMap::new(),
            guild_home_data: HashMap::new(),
            guild_campfires: guild_campfire::CampfireRuntime::default(),
            guild_challenge: guild_challenge::Runtime::default(),
            guild_caravan: guild_caravan::CaravanRuntime::default(),
            war_machines: war_machines::WarMachineRuntime::default(),
            war_projectiles: war_projectiles::WarProjectileRuntime::default(),
            guild_market: guild_market::MarketRuntime::default(),
            next_guild_market_tick_ms: now.saturating_add(5_000),
            next_war_machine_tick_ms: now.saturating_add(1_000),
            next_war_vehicle_tick_ms: now.saturating_add(1_000),
            territory_store: TerritoryStore::new(Arc::clone(roles.db())),
            territory_instances: HashMap::new(),
            territory_escort: territory_escort::EscortRuntime::default(),
            glory_leaderboard: territory_season::GloryLeaderboardCache::new(
                territory_season::TerritorySeasonStore::new(Arc::clone(roles.db())),
                territory_season::glory_leaderboard_limit(world_data.data()),
            ),
            territory_auction_rounds: HashSet::new(),
            territory_queue_roles: HashSet::new(),
            guild_invites: HashMap::new(),
            helper_invites: HashMap::new(),
            next_helper_token: 0,
            guild_recruit_at: HashMap::new(),
            guild_recommend_at: HashMap::new(),
            guild_rallies: HashMap::new(),
            guild_last_rally_ms: HashMap::new(),
            next_guild_rally_token: i64::try_from(now).unwrap_or(i64::MAX),
            guild_tech_role_attrs: HashMap::new(),
            guild_building_pending: HashSet::new(),
            next_guild_invite_token: i64::try_from(now).unwrap_or(i64::MAX),
            parties: party::PartyService::default(),
            roles,
            world_data: world_data.clone(),
            sessions: HashMap::new(),
            pending_final_checkpoints: HashMap::new(),
            persist: persistence::AsyncCheckpointQueue::new(),
            async_persist_enabled: false,
            connections: HashMap::new(),
            reconnect: reconnect::ReconnectStore::default(),
            limiter,
            refused_closes: VecDeque::new(),
            live_channels: HashSet::new(),
            live_transports: HashSet::new(),
            resync_fallbacks: HashMap::new(),
            grace_expiries: BTreeSet::new(),
            gate_auths,
            role_owner: HashMap::new(),
            scenes: HashMap::new(),
            aoi: HashMap::new(),
            monsters: HashMap::new(),
            scene_monsters: HashMap::new(),
            instance_monsters: HashMap::new(),
            boss_grounds: HashMap::new(),
            instance_init: HashMap::new(),
            instance_leaders: HashMap::new(),
            dungeon_matches: HashMap::new(),
            dungeon_match_by_session: HashMap::new(),
            dungeon_queue_by_session: HashMap::new(),
            next_dungeon_match_id: 0,
            instance_started_ms: HashMap::new(),
            instance_deadlines: HashMap::new(),
            completed_instances: HashSet::new(),
            pending_dungeon_completions: Vec::new(),
            league_schedule_pending: false,
            instance_scripts: HashMap::new(),
            guild_challenge_actors: HashMap::new(),
            whale_back: HashMap::new(),
            melody_runs: HashMap::new(),
            melody_encounters: HashMap::new(),
            melody_props: HashMap::new(),
            next_guild_challenge_auction_tick_ms: now.saturating_add(1_000),
            next_activity_auction_tick_ms: now.saturating_add(1_000),
            next_world_auction_publication_secs: 0,
            melody_staff_runs: HashMap::new(),
            melody_staff_rebuilds: HashMap::new(),
            chaos_court_runs: HashMap::new(),
            melody_lope_air: HashMap::new(),
            melody_lope_form: HashSet::new(),
            raid_trials: HashMap::new(),
            tower_attempts: HashMap::new(),
            tower_pets: HashMap::new(),
            tower_pet_casts: Vec::new(),
            training_attempts: HashMap::new(),
            valhalla_attempts: HashMap::new(),
            realm_attempts: HashMap::new(),
            scripted_cannons: HashMap::new(),
            scripted_flights: HashMap::new(),
            scripted_companions: scripted_companions::CompanionRuntime::default(),
            scripted_rides: HashMap::new(),
            scripted_ride_seats: HashMap::new(),
            cast_serial: 0,
            buff_serial: 900_000,
            control_decay: HashMap::new(),
            chat: chat::ChatState::new(now),
            next_instance_id: 0,
            scene_generations: HashMap::new(),
            pending_swings: Vec::new(),
            pending_kill_rewards: Vec::new(),
            monster_templates: HashMap::new(),
            skill_index: skills::SkillIndex::new(world_data.data()),
            task_index: ro3_data::tasks::TaskIndex::new(world_data.data()),
            task_settle_pending: HashSet::new(),
            task_settling: HashSet::new(),
            task_settle_sync: HashMap::new(),
            wild_afk: HashMap::new(),
            next_wild_afk_flush_ms: now.saturating_add(30_000),
            life_jobs: HashMap::new(),
            life_forge: HashMap::new(),
            timed_battle: HashMap::new(),
            casual_battle: casual_battle::Runtime::default(),
            survivor: survivor::Runtime::default(),
            last_combat_ms: HashMap::new(),
            gathering: HashMap::new(),
            gathering_pending: HashMap::new(),
            gathering_deadlines: HashMap::new(),
            next_gathering_uid: gathering::UID_BASE,
            rift: rift::Runtime::default(),
            party_afk_seconds: HashMap::new(),
            routes: router::core_routes().expect("game message routes are unique"),
            tavern: tavern::Runtime::default(),
            social_store,
            social_role_states: HashMap::new(),
            adventure_groups: adventure_group::Runtime::default(),
            metrics,
        }
    }

    pub(crate) fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    pub(crate) fn now_secs(&self) -> u64 {
        self.clock.now_secs()
    }

    pub(crate) fn now_instant(&self) -> Instant {
        self.clock.now_instant()
    }

    pub(crate) async fn attach(&mut self, init: SessionInit) -> Result<(), String> {
        if self.lifecycle.drain.deadline.is_some() {
            return Err("server is draining".into());
        }
        if !init.channel.is_open() {
            return Err("channel is closed".into());
        }
        if self.sessions.contains_key(&init.id) || self.connections.contains_key(&init.id) {
            return Err(format!("session {} is already attached", init.id));
        }
        // One live session per account: a newer login displaces the old connection.
        let displaced: Vec<u64> = self
            .sessions
            .iter()
            .filter(|(_, session)| session.account == init.account && session.id != init.id)
            .map(|(id, _)| *id)
            .collect();
        let mut reserved = self.pending_final_checkpoints.len();
        for id in &displaced {
            if let Some(role) = self
                .sessions
                .get(id)
                .and_then(|session| session.role.as_ref())
            {
                if !self.pending_final_checkpoints.contains_key(&role.row.id) {
                    if reserved >= MAX_PENDING_FINAL_CHECKPOINTS {
                        return Err("pending final checkpoint capacity reached".into());
                    }
                    reserved += 1;
                }
            }
        }
        for id in displaced {
            if let Some(role) = self
                .sessions
                .get(&id)
                .and_then(|session| session.role.as_ref())
            {
                self.parties.clear_role_invites(role.row.id);
            }
            if let Err(error) = self.final_cleanup(id).await {
                warn!(session = id, %error, "session displacement deferred");
                return Err(error);
            }
        }
        // Displacement may have awaited durable cleanup while the fresh client left.
        // Never attach a dead transport (the gate's disconnect callback must still be
        // able to find this session and remove it).
        if !init.channel.is_open() {
            return Err("channel is closed".into());
        }
        debug!(session = init.id, account = %init.account, "session attached");
        let channel_id = init.channel.id();
        self.sessions.insert(
            init.id,
            Session {
                id: init.id,
                account: init.account,
                channel: init.channel,
                self_pending: false,
                reload_generation: None,
                deferred: RefCell::new(DeferredGame::default()),
                stage: Stage::Connected,
                role: None,
                settings: None,
                sync_versions: HashMap::new(),
                view_limit: crate::aoi::MAX_VIEW,
                name_board_limit: 1000,
                name_board_snapshot: RefCell::new(Vec::new()),
                initial_ready: false,
                interrupted_casts: Vec::new(),
                unit_team_id: 0,
            },
        );
        self.connections.insert(
            init.id,
            ConnectionBinding {
                context: reconnect::ConnectionContext {
                    connection_id: init.id,
                    generation: channel_id,
                },
                role_session_id: init.id,
                channel: self.sessions[&init.id].channel.clone(),
            },
        );
        self.live_channels.insert(channel_id);
        self.live_transports.insert(init.id);
        Ok(())
    }

    pub(crate) fn resolve_connection(&self, context: reconnect::ConnectionContext) -> Option<u64> {
        let binding = self.connections.get(&context.connection_id)?;
        if binding.context != context {
            return None;
        }
        let session = self.sessions.get(&binding.role_session_id)?;
        session
            .channel
            .same_channel(&binding.channel)
            .then_some(session.id)
    }

    pub(crate) async fn reattach_account(
        &mut self,
        context: reconnect::ConnectionContext,
        account: String,
        channel: ChannelHandle,
    ) -> Result<(), String> {
        if self.lifecycle.drain.deadline.is_some() {
            return Err("server is draining".into());
        }
        if !channel.is_open() {
            return Err("channel is closed".into());
        }
        let Some(session_id) = self.resolve_connection(context) else {
            return Err("connection is gone".into());
        };
        let session = self.sessions.get(&session_id).expect("resolved session");
        if session.account != account {
            return Err("account has a different binding".into());
        }
        if !channel.is_open() || !session.channel.is_open() {
            return Err("channel is closed".into());
        }
        let old_channel_id = session.channel.id();
        self.detach_role(session_id).await?;
        if !channel.is_open()
            || !self
                .sessions
                .get(&session_id)
                .is_some_and(|session| session.channel.is_open())
        {
            return Err("channel is closed".into());
        }
        let session = self
            .sessions
            .get_mut(&session_id)
            .expect("resolved session");
        session.channel = channel.clone();
        let binding = self
            .connections
            .get_mut(&context.connection_id)
            .expect("resolved connection");
        binding.channel = session.channel.clone();
        binding.context.generation = session.channel.id();
        self.live_channels.insert(session.channel.id());
        if !self
            .connections
            .values()
            .any(|binding| binding.channel.id() == old_channel_id)
        {
            self.live_channels.remove(&old_channel_id);
        }
        self.live_transports.insert(session_id);
        session.stage = Stage::Connected;
        session.self_pending = false;
        Ok(())
    }

    pub(crate) fn reserve_final_checkpoint(&mut self, checkpoint: Checkpoint) -> bool {
        if self.pending_final_checkpoints.len() >= MAX_PENDING_FINAL_CHECKPOINTS
            && !self.pending_final_checkpoints.contains_key(&checkpoint.id)
        {
            return false;
        }
        self.pending_final_checkpoints
            .entry(checkpoint.id)
            .or_insert(PendingFinalCheckpoint {
                checkpoint,
                next_attempt: self.clock.now_instant() + self.config.position_save_interval,
            });
        true
    }

    pub(crate) fn enqueue_checkpoint(
        &mut self,
        checkpoint: Checkpoint,
        kind: persistence::CheckpointKind,
    ) -> bool {
        self.persist
            .enqueue(&self.stores.checkpoints, checkpoint, kind, &self.metrics)
    }

    pub(crate) fn apply_checkpoint_completion(
        &mut self,
        completion: persistence::CheckpointCompletion,
    ) -> bool {
        match completion.kind {
            persistence::CheckpointKind::Periodic => {
                match completion.result {
                    Ok(()) => {
                        let now = self.clock.now_instant();
                        for session in self.sessions.values_mut() {
                            if let Some(role) = session.role.as_mut() {
                                if role.row.id == completion.role_id {
                                    role.last_save = now;
                                    role.retry_after = None;
                                    if role.checkpoint.revision == completion.checkpoint.revision {
                                        role.dirty = false;
                                    }
                                }
                            }
                        }
                    }
                    Err(error) => {
                        let retry_at =
                            self.clock.now_instant() + self.config.position_save_interval;
                        for session in self.sessions.values_mut() {
                            if let Some(role) = session.role.as_mut() {
                                if role.row.id == completion.role_id {
                                    role.dirty = true;
                                    role.retry_after = Some(retry_at);
                                }
                            }
                        }
                        warn!(
                            role = completion.role_id,
                            %error,
                            "position checkpoint failed; will retry"
                        );
                    }
                }
                false
            }
            persistence::CheckpointKind::Final => match completion.result {
                Ok(()) => self
                    .pending_final_checkpoints
                    .remove(&completion.role_id)
                    .is_some(),
                Err(error) => {
                    if let Some(pending) =
                        self.pending_final_checkpoints.get_mut(&completion.role_id)
                    {
                        pending.checkpoint = completion.checkpoint;
                        pending.next_attempt =
                            self.clock.now_instant() + self.config.position_save_interval;
                    }
                    warn!(
                        role = completion.role_id,
                        %error,
                        "final position checkpoint failed; will retry"
                    );
                    false
                }
            },
        }
    }

    pub(crate) async fn handle_checkpoint_completion(
        &mut self,
        completion: persistence::CheckpointCompletion,
    ) {
        self.persist
            .on_completion(&self.stores.checkpoints, &completion, &self.metrics);
        if self.apply_checkpoint_completion(completion) {
            self.retry_capacity_cleanups().await;
        }
    }

    pub(crate) async fn flush_role_checkpoints(&mut self, role_id: i64) {
        if !self.persist.has_pending(role_id) {
            return;
        }
        let completions = self
            .persist
            .drain_role(&self.stores.checkpoints, role_id, &self.metrics)
            .await;
        for completion in completions {
            let _ = self.apply_checkpoint_completion(completion);
        }
    }

    pub(crate) async fn flush_all_checkpoints(&mut self) {
        if self.persist.is_empty() {
            return;
        }
        let completions = self
            .persist
            .drain_all(&self.stores.checkpoints, &self.metrics)
            .await;
        let mut freed_final = false;
        for completion in completions {
            if self.apply_checkpoint_completion(completion) {
                freed_final = true;
            }
        }
        if freed_final {
            self.retry_capacity_cleanups().await;
        }
    }

    pub(crate) async fn save_final_checkpoint(&mut self, checkpoint: Checkpoint) {
        if self.persist.has_pending(checkpoint.id) {
            self.flush_role_checkpoints(checkpoint.id).await;
        }
        if let Err(error) = self.stores.checkpoints.write_checkpoint(checkpoint).await {
            if let Some(pending) = self.pending_final_checkpoints.get_mut(&checkpoint.id) {
                pending.checkpoint = checkpoint;
                pending.next_attempt =
                    self.clock.now_instant() + self.config.position_save_interval;
            }
            warn!(role = checkpoint.id, %error, "final position checkpoint failed; will retry");
        } else {
            self.pending_final_checkpoints.remove(&checkpoint.id);
        }
    }

    pub(crate) async fn retry_capacity_cleanups(&mut self) {
        let roles: Vec<_> = self.lifecycle.pending_role_cleanups.drain().collect();
        for session_id in roles {
            if let Err(error) = self.detach_role(session_id).await {
                warn!(session_id, %error, "role cleanup still waiting for checkpoint capacity");
            }
        }
        let sessions: Vec<_> = self.lifecycle.pending_session_cleanups.drain().collect();
        for session_id in sessions {
            if let Err(error) = self.final_cleanup(session_id).await {
                warn!(session_id, %error, "session cleanup still waiting for checkpoint capacity");
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn save_checkpoint(&mut self, checkpoint: Checkpoint) -> Result<(), DbError> {
        let current = self
            .sessions
            .values()
            .find_map(|session| {
                let role = session.role.as_ref()?;
                (role.row.id == checkpoint.id).then_some(role)
            })
            .map(|role| role.checkpoint.revision);
        if current.is_some_and(|revision| revision != checkpoint.revision) {
            return Ok(());
        }
        if self.persist.has_pending(checkpoint.id) {
            self.flush_role_checkpoints(checkpoint.id).await;
        }
        if let Err(error) = self.stores.checkpoints.write_checkpoint(checkpoint).await {
            for session in self.sessions.values_mut() {
                if let Some(role) = session.role.as_mut() {
                    if role.row.id == checkpoint.id {
                        role.dirty = true;
                        role.retry_after =
                            Some(self.clock.now_instant() + self.config.position_save_interval);
                    }
                }
            }
            return Err(error);
        }
        for session in self.sessions.values_mut() {
            if let Some(role) = session.role.as_mut() {
                if role.row.id == checkpoint.id {
                    role.last_save = self.clock.now_instant();
                    role.retry_after = None;
                    if role.checkpoint.revision == checkpoint.revision {
                        role.dirty = false;
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn revoke_reconnect_ticket(&mut self, session_id: u64) {
        if let Some(ticket) = self.reconnect.by_session(session_id) {
            self.gate_auths.revoke(&ticket.entity_id);
        }
        self.reconnect.revoke_session(session_id);
        self.clear_pending_resync(session_id);
        self.resync_fallbacks.remove(&session_id);
        self.grace_expiries
            .retain(|(_, session)| *session != session_id);
    }

    pub(crate) fn start_drain(
        &mut self,
        timeout: Duration,
        reply: oneshot::Sender<Result<(), String>>,
    ) {
        if self.lifecycle.drain.deadline.is_some() {
            self.lifecycle.drain.replies.push(reply);
            return;
        }
        self.lifecycle.drain.deadline = Some(self.clock.now_instant() + timeout);
        self.lifecycle.drain.replies.push(reply);
        let entities: Vec<String> = self
            .sessions
            .keys()
            .filter_map(|session| self.reconnect.by_session(*session))
            .map(|ticket| ticket.entity_id.clone())
            .collect();
        for entity in entities {
            self.gate_auths.revoke(&entity);
        }
        self.reconnect = reconnect::ReconnectStore::default();
        self.grace_expiries.clear();
        self.resync_fallbacks.clear();
        info!(timeout_ms = timeout.as_millis(), "world drain started");
    }

    pub(crate) fn is_drained(&self) -> bool {
        self.sessions.is_empty()
            && self.pending_final_checkpoints.is_empty()
            && self.persist.is_empty()
    }

    pub(crate) async fn drain_finished(&mut self, now: Instant) -> bool {
        let Some(deadline) = self.lifecycle.drain.deadline else {
            return false;
        };
        if now < deadline {
            return self.is_drained();
        }
        let sessions: Vec<u64> = self.sessions.keys().copied().collect();
        info!(
            sessions = sessions.len(),
            "shutdown drain deadline reached; force-closing transports"
        );
        for session in &sessions {
            if let Some(live) = self.sessions.get(session) {
                live.channel.close();
            }
        }
        for session in sessions {
            if let Err(error) = self.final_cleanup(session).await {
                warn!(session, %error, "shutdown cleanup deferred");
            }
        }
        self.flush_all_checkpoints().await;
        let pending: Vec<_> = self
            .pending_final_checkpoints
            .values()
            .map(|pending| pending.checkpoint)
            .collect();
        for checkpoint in pending {
            self.save_final_checkpoint(checkpoint).await;
        }
        self.flush_all_checkpoints().await;
        if !self.pending_final_checkpoints.is_empty() || !self.persist.is_empty() {
            warn!("shutdown deadline reached with failed final checkpoints");
        }
        true
    }

    pub(crate) fn complete_drain(&mut self) {
        let result = if self.pending_final_checkpoints.is_empty() && self.persist.is_empty() {
            Ok(())
        } else {
            Err("final checkpoints remain unpersisted".into())
        };
        for reply in self.lifecycle.drain.replies.drain(..) {
            let _ = reply.send(result.clone());
        }
    }

    pub(crate) fn clear_pending_resync(&mut self, session_id: u64) {
        if let Some(session) = self.sessions.get_mut(&session_id) {
            session.self_pending = false;
            session.deferred.get_mut().clear();
            session.interrupted_casts.clear();
        }
    }

    pub(crate) async fn detach_role(&mut self, session_id: u64) -> Result<(), String> {
        let checkpoint = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.checkpoint);
        let Some(checkpoint) = checkpoint else {
            self.lifecycle.pending_role_cleanups.remove(&session_id);
            return Ok(());
        };
        // Reserve before *any* destructive cleanup. On exhaustion the old role,
        // scene membership, chat binding and reconnect ticket all remain usable,
        // and the tick retries once checkpoint capacity becomes available.
        if !self.reserve_final_checkpoint(checkpoint) {
            self.lifecycle.pending_role_cleanups.insert(session_id);
            warn!(
                session = session_id,
                "pending final checkpoint capacity reached; retaining role"
            );
            return Err("pending final checkpoint capacity reached".into());
        }
        self.cancel_queued_dungeon_group(session_id, false);
        self.cancel_session_dungeon_match(session_id, false);
        self.cancel_gathering(session_id, false);
        if let Err(error) = Box::pin(self.leave_wild_afk(session_id)).await {
            self.lifecycle.pending_role_cleanups.insert(session_id);
            return Err(error);
        }
        if let Err(error) = Box::pin(self.leave_life_state(session_id)).await {
            self.lifecycle.pending_role_cleanups.insert(session_id);
            return Err(error);
        }
        self.leave_life_job(session_id);
        self.lifecycle.pending_role_cleanups.remove(&session_id);
        self.revoke_reconnect_ticket(session_id);
        self.chat.leave_session(session_id);
        self.clear_player_scene_buffs(session_id);
        if let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        {
            self.parties.clear_role_invites(role.row.id);
        }
        let taken = if let Some(session) = self.sessions.get_mut(&session_id) {
            session.interrupted_casts.clear();
            let role = session.role.take();
            if role.is_some() {
                session.stage = Stage::RoleScreen;
            }
            role
        } else {
            None
        };
        if let Some(role) = taken {
            self.leave_scene(
                session_id,
                role.scene,
                role.scene_generation,
                role.instance_id,
            );
            self.chat.unbind_role(role.row.id, session_id);
            self.role_owner.remove(&role.row.id);
            self.last_combat_ms.remove(&role.row.id);
            self.timed_battle.remove(&role.row.id);
            if self.persist.has_pending(role.row.id) {
                self.flush_role_checkpoints(role.row.id).await;
            }
            self.save_final_checkpoint(role.checkpoint).await;
            info!(role = role.row.id, name = %role.row.name, "role left the world");
        }
        Ok(())
    }

    pub(crate) async fn create_role(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let req = match AccountLoginCreateRoleReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad AccountLoginCreateRoleReq".into()),
        };
        let account = self
            .sessions
            .get(&session_id)
            .map(|session| session.account.clone())
            .ok_or("session is gone")?;
        let hair = req.appearances.get(&HAIR_SLOT).copied().unwrap_or(0);
        let sex = if req.sex == 2 { 2 } else { 1 };
        if !self.world_data.map_is_valid(ro3_db::SPAWN_SCENE_ENTRY) {
            let resp = AccountLoginCreateRoleResp {
                result: ERROR_PARAMETER,
                ..Default::default()
            };
            self.send_game(session_id, msg_id::LOGIN_ROLE_CREATE, &resp);
            return Ok(());
        }
        let spawn = self.spawn_point();
        let mut resp = AccountLoginCreateRoleResp::default();
        match self
            .roles
            .create(NewRole {
                account: &account,
                area: req.area_id,
                name: &req.role_name,
                sex,
                career: NOVICE_CAREER,
                hair,
                spawn,
            })
            .await
        {
            Ok(role) => {
                resp.result = 0;
                resp.role_base_info = Some(base_info(&role, &account, None));
                if hair != 0 {
                    resp.appearances.insert(HAIR_SLOT, hair);
                }
                self.metrics.role_creates.fetch_add(1, Ordering::Relaxed);
                info!(account = %account, role = role.id, name = %role.name, "role created");
            }
            Err(ro3_db::roles::CreateRoleError::NameTaken) => resp.result = 2,
            Err(ro3_db::roles::CreateRoleError::NameLength) => resp.result = 32,
            Err(ro3_db::roles::CreateRoleError::TooManyRoles) => resp.result = ERROR_PARAMETER,
            Err(ro3_db::roles::CreateRoleError::InvalidSex) => resp.result = ERROR_PARAMETER,
        }
        self.send_game(session_id, msg_id::LOGIN_ROLE_CREATE, &resp);
        Ok(())
    }

    pub(crate) async fn select_role(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let req = match AccountLoginSelectRoleReq::decode(body) {
            Ok(req) => req,
            Err(_) => return Err("bad AccountLoginSelectRoleReq".into()),
        };
        let account = self
            .sessions
            .get(&session_id)
            .map(|session| session.account.clone())
            .ok_or("session is gone")?;
        if !self.role_owner.contains_key(&req.id) && self.persist.has_pending(req.id) {
            self.flush_role_checkpoints(req.id).await;
        }
        if self.pending_final_checkpoints.contains_key(&req.id) {
            self.refuse_select(session_id);
            return Ok(());
        }
        let role = self
            .roles
            .get(req.id)
            .await
            .map_err(|error| error.to_string())?;
        let Some(mut role) = role.filter(|role| role.account == account) else {
            self.refuse_select(session_id);
            return Ok(());
        };
        if self.role_owner.contains_key(&role.id) {
            self.refuse_select(session_id);
            return Ok(());
        }
        // Validate the target before touching the current role. If final-checkpoint
        // capacity is exhausted, abort with the previous role and its resync queue
        // intact rather than orphaning it or partially migrating the target.
        if self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_some()
        {
            self.detach_role(session_id).await?;
        }
        self.clear_pending_resync(session_id);
        if let Ok(Some(raw)) = self.roles.load_dungeon_state(role.id).await {
            match dungeons::DungeonState::decode(&raw) {
                Ok(mut state) => {
                    if let Some(position) = state.return_position.take() {
                        role.scene_entry = position.scene;
                        role.pos_x = position.x;
                        role.pos_y = position.y;
                        role.pos_z = position.z;
                        role.face = position.face;
                        if let Ok(encoded) = state.encode() {
                            if let Err(error) = self
                                .roles
                                .save_dungeon_state(role.id, Some(raw), encoded)
                                .await
                            {
                                warn!(
                                    role = role.id,
                                    %error,
                                    "dungeon return recovery save failed"
                                );
                            }
                        }
                    }
                }
                Err(error) => {
                    warn!(role = role.id, %error, "dungeon return recovery found corrupt state")
                }
            }
        }
        if let Err(error) = self.roles.touch_login(role.id).await {
            warn!(role = role.id, %error, "touch_login failed");
        }
        let mut settings = role
            .settings
            .as_deref()
            .and_then(|bytes| DbSettingInfo::decode(bytes).ok())
            .unwrap_or_default();
        if settings.wild_afk_info.is_none() {
            settings.wild_afk_info = Some(ro3_proto::romsg::SettingWildAfkInfo::default());
            let blob = settings.encode_to_vec();
            self.roles
                .save_settings(role.id, blob)
                .await
                .map_err(|error| format!("settings initialization save failed: {error}"))?;
        }
        let items = self
            .roles
            .load_items(role.id)
            .await
            .map_err(|error| format!("bag load failed: {error}"))?;
        let granted_skills = cards::skill_grants(self.world_data.data(), role.career, &items);
        let stat_plans = load_stat_plans(self.world_data.data(), &role);
        let mut skills = match role.skill_info.as_deref() {
            Some(bytes) => match DbSkillData::decode(bytes) {
                Ok(skills) => skills,
                Err(error) => {
                    warn!(role = role.id, %error, "invalid skill plans; rebuilding from career data");
                    skills::fresh(&self.skill_index, &role)
                }
            },
            None => skills::fresh(&self.skill_index, &role),
        };
        let skills_raw =
            if skills::normalize(&self.skill_index, &role, &mut skills, &granted_skills) {
                let bytes = skills.encode_to_vec();
                if let Err(error) = self
                    .roles
                    .save_skill_info(role.id, role.skill_info.clone(), bytes.clone())
                    .await
                {
                    warn!(role = role.id, %error, "skill plan login save failed");
                }
                Some(bytes)
            } else {
                role.skill_info.clone()
            };
        let auto_decompose = role
            .auto_decompose
            .as_deref()
            .and_then(|bytes| AutoDecomposeSetting::decode(bytes).ok())
            .unwrap_or_default();
        let mut card_plans = role
            .card_plans
            .as_deref()
            .and_then(|bytes| DbStorageHoleInfo::decode(bytes).ok())
            .unwrap_or_else(|| cards::plans::new_plans(self.world_data.data(), &items));
        cards::plans::repair_current(&mut card_plans);
        if let Err(error) = self
            .roles
            .save_card_plans(role.id, cards::plans::storage_blob(card_plans.clone()))
            .await
        {
            warn!(role = role.id, %error, "card plan login save failed");
        }
        let mut equip_levels = load_equip_levels(&role);
        let plans_changed =
            initialize_equip_plans(self.world_data.data(), &mut equip_levels, &items);
        let properties = player_properties(
            self.world_data.data(),
            &role,
            &items,
            &[],
            &equip_levels,
            &[],
            &[],
            &[],
            &[],
        );
        let hp = property_value(&properties, attr::HP);
        let sp = property_value(&properties, attr::SP);
        let currency = self
            .roles
            .load_currency(role.id)
            .await
            .map_err(|error| format!("currency load failed: {error}"))?;
        let item_use_times = match self
            .roles
            .load_item_use_times(role.id)
            .await
            .map_err(|error| format!("item use times load failed: {error}"))?
        {
            Some(bytes) => DbItemsInfo::decode(bytes.as_slice())
                .map_err(|error| format!("invalid item use times: {error}"))?,
            None => DbItemsInfo::default(),
        };
        let now = self.now_ms();
        let item_cds = item_use_times
            .item_cds
            .as_ref()
            .into_iter()
            .flat_map(|cd| &cd.data)
            .filter_map(|(entry, end)| {
                let end = u64::try_from(*end).ok()?;
                (end > now).then_some((*entry as i32, end))
            })
            .collect();
        let item_group_cds = item_use_times
            .share_cds
            .as_ref()
            .into_iter()
            .flat_map(|cd| &cd.data)
            .filter_map(|(group, end)| {
                let end = u64::try_from(*end).ok()?;
                (end > now).then_some((*group as i32, end))
            })
            .collect();
        let shop = role
            .shop
            .as_deref()
            .and_then(|bytes| serde_json::from_slice(bytes).ok())
            .unwrap_or_default();
        let appearance = self
            .appearance_store
            .load(role.id)
            .await
            .map_err(|error| format!("appearance load failed: {error}"))?
            .unwrap_or_default();
        let growth = self
            .growth_store
            .load(role.id)
            .await
            .map_err(|error| format!("character growth load failed: {error}"))?
            .unwrap_or_default();
        let paragon_open = function_open(
            &FunctionContext {
                data: self.world_data.data(),
                role: &role,
                items: &items,
                currency: &currency,
                task_book: None,
                server_start_secs: self.config.server_open_time_secs,
                now_secs: self.clock.now_secs(),
            },
            71,
            0,
        );
        let power = compute_power(
            self.world_data.data(),
            &role,
            &items,
            &equip_levels,
            &growth,
            paragon_open,
        );
        if plans_changed {
            let blob = serde_json::to_vec(&equip_levels).expect("equipment plans serialize");
            if let Err(error) = self.roles.save_equip_plans(role.id, blob).await {
                warn!(role = role.id, %error, "equipment plan migration save failed");
            }
        }
        let scene_generation = self.scene_generation(role.scene_entry);
        let talents = talents::decode(role.season_talent.as_deref())?;
        let new_activity = match role.new_activity_info.as_deref() {
            Some(bytes) => DbNewActivityInfo::decode(bytes)
                .map_err(|error| format!("invalid new activity: {error}"))?,
            None => DbNewActivityInfo::default(),
        };
        let new_activity_raw = role.new_activity_info.clone();
        let daily_activity = match role.daily_activity.as_deref() {
            Some(bytes) => DbDailyActivityInfo::decode(bytes)
                .map_err(|error| format!("invalid daily activity: {error}"))?,
            None => DbDailyActivityInfo::default(),
        };
        let stored_activity_epoch = self
            .roles
            .load_activity_epoch(role.id)
            .await
            .map_err(|error| format!("activity epoch load failed: {error}"))?;
        let (daily_epoch, weekly_epoch) = stored_activity_epoch.unwrap_or_else(|| {
            progression::infer_activity_epoch(&daily_activity, self.config.utc_offset_seconds)
        });
        let mvp_info = self
            .roles
            .load_mvp_info(role.id)
            .await
            .map_err(|error| format!("MVP counter load failed: {error}"))?;
        let mvp_info = MvpPlayerInfo {
            player_id: mvp_info.player_id,
            first_num: mvp_info.first_num,
            end_num: mvp_info.end_num,
            join_num: mvp_info.join_num,
            team_num: mvp_info.team_num,
            last_time: mvp_info.last_time,
            join_remain: mvp_info.join_remain.unwrap_or(0),
            team_remain: mvp_info.team_remain.unwrap_or(0),
            first_remain: mvp_info.first_remain.unwrap_or(0),
            last_remain: mvp_info.last_remain.unwrap_or(0),
            mvp_bank_initialized: mvp_info.join_remain.is_some(),
            ..Default::default()
        };
        Box::pin(self.load_wild_afk_for_role(role.id)).await?;
        Box::pin(self.load_life_state_for_role(role.id)).await?;
        Box::pin(self.load_life_job_for_role(role.id)).await?;
        Box::pin(self.load_timed_battle_for_role(role.id)).await?;
        Box::pin(tavern::load_for_role(self, role.id)).await;
        adventure_group::load_for_role(self, role.id).await;
        let stage_rewards = match role.stage_rewards.as_deref() {
            Some(bytes) => DbStageRewardInfo::decode(bytes)
                .map_err(|error| format!("invalid stage rewards: {error}"))?,
            None => DbStageRewardInfo::default(),
        };
        let growth_class = match role.growth_class.as_deref() {
            Some(bytes) => DbGrowthClassInfo::decode(bytes)
                .map_err(|error| format!("invalid growth class: {error}"))?,
            None => DbGrowthClassInfo::default(),
        };
        let role_in_world = RoleInWorld {
            pos: [role.pos_x, role.pos_y, role.pos_z],
            face: role.face,
            scene: role.scene_entry,
            scene_generation,
            instance_id: 0,
            scene_loading: true,
            scene_loading_deadline_ms: self.clock.now_ms() + 90_000,
            scene_recovery_required: false,
            checkpoint: Checkpoint {
                id: role.id,
                revision: 0,
                scene: role.scene_entry,
                pos: [role.pos_x, role.pos_y, role.pos_z],
                face: role.face,
            },
            dirty: false,
            last_save: self.clock.now_instant(),
            retry_after: None,
            row: role.clone(),
            speed_cm: walk::property_speed(&properties),
            allowance: walk::WalkAllowance::default(),
            walk_hold_until_ms: 0,
            walk_hold_cast_id: 0,
            hp,
            sp,
            dead: false,
            revive_deadline_ms: 0,
            next_swing_ms: 0,
            skill_cds: HashMap::new(),
            skill_cd_starts: HashMap::new(),
            skill_mode_cds: HashMap::new(),
            skill_mode_cd_starts: HashMap::new(),
            skills,
            skills_raw,
            item_cds,
            item_group_cds,
            buffs: Vec::new(),
            control: UnitControl::default(),
            properties,
            stat_plans,
            auto_decompose,
            equip_levels,
            card_plans,
            talents,
            talent_attributes: Vec::new(),
            new_activity,
            new_activity_raw,
            daily_activity,
            daily_epoch,
            weekly_epoch,
            stage_rewards,
            growth_class,
            power,
            mvp_info,
            items,
            currency,
            item_use_times,
            shop,
            appearance,
            growth,
            task_book: None,
        };
        let selected_power = role_in_world.power.current;
        let previous_role = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id);
        if let Some(session) = self.sessions.get_mut(&session_id) {
            session.stage = Stage::InWorld;
            session.role = Some(role_in_world);
            session.settings = Some(settings.clone());
        }
        self.rebuild_player_properties(session_id);
        self.role_owner.insert(role.id, session_id);
        self.chat.bind_role(role.id, session_id);
        // Publish the selected role only after the world owner map accepts it.
        // The shared registry is process-local; stale-session cleanup is guarded
        // by the session token inside SocialState.
        if let Some(account) = self
            .sessions
            .get(&session_id)
            .map(|session| session.account.clone())
        {
            let social =
                ro3_micro::social::shared_state(self.roles.db().clone(), self.roles.clone());
            if let Some(previous) = previous_role {
                social.unbind_role(session_id, &account, previous).await;
            }
            social.bind_role(session_id, account, role.id).await;
        }
        self.revoke_reconnect_ticket(session_id);
        let entity_id = format!("ava-{}", role.id);
        let mut ticket = reconnect::ReconnectTicket::new(
            session_id,
            entity_id,
            self.config.cluster_id,
            ro3_micro::secret::random_secret(),
        );
        ticket.client_ready = self
            .sessions
            .get(&session_id)
            .is_some_and(|session| session.initial_ready);
        self.reconnect.issue(ticket);
        self.parties.clear_role_invites(role.id);

        let assets = RoleAssets {
            basic_info: Some(base_info(&role, &account, Some(&selected_power))),
            server_time_ms: self.now_ms(),
            server_info: Some(ServerBasicInfo {
                server_open_time: self.config.server_open_time_secs,
                server_logic_time: self.now_secs(),
            }),
            ..Default::default()
        };
        self.send_game(
            session_id,
            msg_id::LOGIN_ROLE_SELECT,
            &AccountLoginSelectRoleResp {
                result: 0,
                role_assets: Some(assets),
                ..Default::default()
            },
        );
        // The avatar entity replaces ClientAccount; its RPC auth follows the entity.
        self.create_avatar(session_id, &role);
        // Saved client settings precede the WildAFK login dataset.
        self.send_game(
            session_id,
            msg_id::AUTO_SYNC_SETTINGS,
            &settings_sync(&settings),
        );
        self.send_wild_afk_sync(session_id, true);
        self.send_wild_afk_end_notice(session_id);
        self.send_life_sync(session_id);
        self.send_game(
            session_id,
            msg_id::SWITCH_SCENE_LINE,
            &SwitchSceneLineResp {
                result: 0,
                scene_entry: role.scene_entry,
                scene_id: role.scene_entry,
                linenum: 1,
                reason: SwitchSceneReasonType::SwitchSceneReasonLogin as i32,
                e_source: SwitchSceneSourceType::SwitchSceneSourceNone as i32,
            },
        );
        self.metrics.role_selects.fetch_add(1, Ordering::Relaxed);
        info!(account = %account, role = role.id, name = %role.name, scene = role.scene_entry, "role selected");
        Ok(())
    }

    pub(crate) fn refuse_select(&self, session_id: u64) {
        self.send_game(
            session_id,
            msg_id::LOGIN_ROLE_SELECT,
            &AccountLoginSelectRoleResp {
                result: 1,
                ..Default::default()
            },
        );
    }

    pub(crate) fn create_avatar(&self, session_id: u64, _role: &RoleRow) {
        let Some(session) = self.sessions.get(&session_id) else {
            return;
        };
        let Some(ticket) = self.reconnect.by_session(session_id) else {
            return;
        };
        let entity_id = ticket.entity_id.clone();
        let mailbox = ticket.mailbox.clone();
        let auth = ticket.wire_auth();
        let gate_auth = self.gate_auths.issue(&entity_id, &session.account);
        self.send_avatar(session, entity_id, &mailbox, &auth, gate_auth, false, false);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn send_avatar(
        &self,
        session: &Session,
        entity_id: String,
        mailbox: &[Value],
        auth: &str,
        gate_auth: [u8; 16],
        relogin: bool,
        is_reconnect: bool,
    ) {
        let reconnect_info = Value::Map(vec![
            (
                Value::String("Auth".into()),
                Value::Binary(msgpack_value(&Value::String(auth.into()))),
            ),
            (
                Value::String("Mailbox".into()),
                Value::Binary(msgpack_value(&Value::Array(mailbox.to_vec()))),
            ),
        ]);
        let info = ChannelEntityInfo {
            r#type: Some(b"ClientAvatar".to_vec()),
            entity_id: Some(entity_id.as_bytes().to_vec()),
            channel_id: Some(2),
            channel_mode: Some(0),
            reconnect_info: Some(msgpack_value(&reconnect_info)),
            ..Default::default()
        };
        session.channel.send(4, info.encode_to_vec());
        let args: Vec<u8> = [
            Value::String(entity_id.into()),
            Value::Boolean(relogin),
            Value::Boolean(is_reconnect),
            Value::Binary(gate_auth.to_vec()),
        ]
        .iter()
        .flat_map(msgpack_value)
        .collect();
        session.channel.send(2, rpc_message("OnGetAuth", &args));
    }

    pub(crate) async fn save_settings(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let request = SaveSettingReq::decode(body).map_err(|_| "bad SaveSettingReq")?;
        let wild_afk_setting = request.r#type.contains(&5);
        let mut role_id = None;
        let mut blob = None;
        let mut committed_settings = None;
        let mut too_large = None;
        let mut merge_failed = false;
        if let Some(session) = self.sessions.get_mut(&session_id) {
            if let Some(id) = session.role.as_ref().map(|role| role.row.id) {
                role_id = Some(id);
                let previous = session.settings.clone().unwrap_or_default();
                let previous_len = previous.encode_to_vec().len();
                let mut merged = previous.clone();
                // `SaveSettingReq.dbSettingInfo` carries only the changed parts. Merging the
                // submessage's wire bytes preserves explicitly encoded false and leaves
                // absent siblings and map entries alone, exactly as the original does.
                if let Some(payload) = save_setting_payload(body) {
                    merge_failed = merged.merge(payload).is_err();
                }
                let encoded = merged.encode_to_vec();
                if !merge_failed {
                    if encoded.len() > MAX_SETTINGS_BYTES && encoded.len() > previous_len {
                        too_large = Some(encoded.len());
                    } else {
                        committed_settings = Some(merged.clone());
                        blob = Some(encoded);
                    }
                }
            }
        }
        let Some(role_id) = role_id else {
            self.send_game(
                session_id,
                msg_id::SAVE_SETTING,
                &SaveSettingResp { result: 0 },
            );
            return Ok(());
        };
        if merge_failed {
            self.send_game(
                session_id,
                msg_id::SAVE_SETTING,
                &SaveSettingResp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(());
        }
        if let Some(len) = too_large {
            warn!(role = role_id, len, "settings refused: over the size bound");
            self.send_game(
                session_id,
                msg_id::SAVE_SETTING,
                &SaveSettingResp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(());
        }
        if let Some(blob) = blob {
            if let Err(error) = self.roles.save_settings(role_id, blob).await {
                warn!(role = role_id, %error, "settings save failed");
                self.send_game(
                    session_id,
                    msg_id::SAVE_SETTING,
                    &SaveSettingResp { result: 1 },
                );
                return Ok(());
            }
            // Publish only after the durable commit. A failed save must leave the
            // previous in-memory merge base intact so the next request can retry it.
            if let Some(settings) = committed_settings {
                if let Some(session) = self.sessions.get_mut(&session_id) {
                    session.settings = Some(settings);
                }
            }
        }
        if wild_afk_setting {
            if let Some(setting) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.settings.as_ref())
                .and_then(|settings| settings.wild_afk_info)
            {
                if let Err(error) =
                    Box::pin(self.wild_afk_settings_changed(session_id, &setting)).await
                {
                    warn!(role = role_id, %error, "WildAFK setting save failed");
                    self.send_game(
                        session_id,
                        msg_id::SAVE_SETTING,
                        &SaveSettingResp { result: 1 },
                    );
                    return Ok(());
                }
            }
        }
        self.send_game(
            session_id,
            msg_id::SAVE_SETTING,
            &SaveSettingResp { result: 0 },
        );
        Ok(())
    }

    /// Next version of one auto-sync dataset (`CharacterService.NextVersion`).
    pub(crate) fn next_sync_version(&mut self, session_id: u64, msg_id: u32) -> i64 {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return 1;
        };
        let version = session.sync_versions.entry(msg_id).or_insert(0);
        *version += 1;
        *version
    }

    /// The role datasets after login (`CharacterService.SendLoginSyncAsync` for the ported
    /// subset): 5066, 5067, then the bag 5009, equipment 5007 and card plans 5026.
    pub(crate) async fn send_login_sync(&mut self, session_id: u64) {
        self.tasks_login_sync(session_id).await;
        self.refresh_special_dungeon_tasks(session_id).await;
        Box::pin(self.refresh_progression_activity(session_id)).await;
        self.send_life_job_sync(session_id);
        self.send_timed_battle_sync(session_id, true);
        self.send_casual_profile_sync(session_id);
        self.sync_chicken_profile(session_id, true);
        self.send_life_health(session_id, None, 0);
        self.recover_dungeon_settlements(session_id).await;
        self.recover_territory_rewards(session_id).await;
        if let Err(error) = self.deliver_guild_challenge_auction_items(session_id).await {
            warn!(session_id, %error, "guild challenge auction item delivery failed");
        }
        self.guild_caravan_login_pending(session_id).await;
        self.send_dungeon_sync(session_id).await;
        self.send_guild_sync(session_id).await;
        if let Err(error) = self.guild_challenge_login(session_id).await {
            warn!(session_id, %error, "guild challenge login sync failed");
            self.send_game(
                session_id,
                guild_challenge::SYNC,
                &guild_challenge::empty_sync(),
            );
        }
        if let Err(error) = self.sync_guild_challenge_auction(session_id).await {
            warn!(session_id, %error, "guild challenge auction login sync failed");
        }
        if let Err(error) = self
            .guild_campfire_restore_session_buffs_at(session_id, self.clock.now_secs() as i64)
            .await
        {
            warn!(session_id, %error, "guild campfire buff restore failed");
        }
        self.send_territory_sync(session_id).await;
        self.send_progression_activity_sync(session_id);
        self.refresh_new_activity(session_id).await;
        self.send_new_activity_sync(session_id);
        self.refresh_talents(session_id);
        self.send_talent_sync(session_id);
        self.send_base_info_sync(session_id);
        self.send_stat_plan_sync(session_id);
        self.send_skill_sync(session_id);
        self.send_items_sync(session_id).await;
        self.send_equip_sync(session_id);
        self.send_card_plan_sync(session_id);
        self.send_shop_sync(session_id);
        self.market_login_sync(session_id).await;
        appearance::login(self, session_id).await;
        character_growth::login(self, session_id).await;
    }

    pub(crate) async fn expire_grace(&mut self, now: Instant) {
        let expired: Vec<u64> = self
            .grace_expiries
            .iter()
            .take_while(|(until, _)| *until <= now)
            .map(|(_, session)| *session)
            .collect();
        for session in expired {
            self.grace_expiries
                .retain(|(_, pending)| *pending != session);
            if let Err(error) = self.final_cleanup(session).await {
                warn!(session, %error, "grace cleanup deferred");
            }
            if self.sessions.contains_key(&session) {
                self.grace_expiries
                    .insert((now + self.config.position_save_interval, session));
            }
        }
    }

    pub(crate) fn tick_deadlines(&mut self, now: Instant) {
        self.refused_closes.retain(|(deadline, channel)| {
            if self.live_channels.contains(&channel.id()) {
                return false;
            }
            if now >= *deadline {
                channel.retire(
                    5,
                    DisconnectClientInfo {
                        reason: 16,
                        ..Default::default()
                    }
                    .encode_to_vec(),
                );
                false
            } else {
                true
            }
        });
        let fallbacks: Vec<reconnect::ResyncToken> = self
            .resync_fallbacks
            .iter()
            .filter(|(_, deadline)| now >= **deadline)
            .filter_map(|(session, _)| self.reconnect.by_session(*session)?.resync)
            .collect();
        for token in fallbacks {
            self.claim_resync(token);
        }
    }

    pub(crate) fn eligible_for_grace(&self, session_id: u64) -> bool {
        let Some(ticket) = self.reconnect.by_session(session_id) else {
            return false;
        };
        debug!(
            session_id,
            client_ready = ticket.client_ready,
            grace = self.config.reconnect_grace_seconds,
            "reconnect eligibility"
        );
        if !ticket.client_ready || self.config.reconnect_grace_seconds == 0 {
            return false;
        }
        let Some(session) = self.sessions.get(&session_id) else {
            return false;
        };
        let Some(role) = session.role.as_ref() else {
            return false;
        };
        session.stage == Stage::InWorld
            && role.scene == role.row.scene_entry
            && self.role_owner.get(&role.row.id) == Some(&session_id)
            && if role.scene_loading {
                true
            } else {
                self.scenes
                    .get(&role.scene)
                    .is_some_and(|members| members.contains(&session_id))
            }
    }

    pub(crate) async fn disconnect(&mut self, context: reconnect::ConnectionContext) {
        let Some(session_id) = self.resolve_connection(context) else {
            return;
        };
        let eligible = self.eligible_for_grace(session_id);
        self.cancel_gathering(session_id, false);
        self.exit_scripted_cannon(session_id);
        self.exit_scripted_ride(session_id);
        if let Some(rider) = self.casual_madogear_rider(session_id) {
            self.casual_madogear_leave(session_id, rider, true, false);
        }
        if !eligible {
            let checkpoint = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .map(|role| role.checkpoint);
            if checkpoint.is_some_and(|checkpoint| !self.reserve_final_checkpoint(checkpoint)) {
                self.lifecycle.pending_session_cleanups.insert(session_id);
                warn!(
                    session = session_id,
                    "pending final checkpoint capacity reached; retaining session"
                );
                return;
            }
        }
        if let Some(binding) = self.connections.get(&context.connection_id) {
            self.live_channels.remove(&binding.channel.id());
        }
        self.connections.remove(&context.connection_id);
        if !self
            .connections
            .values()
            .any(|binding| binding.role_session_id == session_id)
        {
            self.live_transports.remove(&session_id);
        }
        if let Some(session) = self.sessions.get(&session_id) {
            session.channel.close();
        }
        if eligible {
            let (scene, role_id, instance_id) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .map(|role| (role.scene, role.row.id, role.instance_id))
                .expect("eligible role");
            self.cancel_role_casts(session_id, role_id, scene);
            self.guild_challenge_disconnect(session_id, instance_id);
            if let Some(ticket) = self.reconnect.by_session_mut(session_id) {
                ticket.resync = None;
                let until = self.clock.now_instant()
                    + Duration::from_secs(self.config.reconnect_grace_seconds);
                ticket.grace_until = Some(until);
                self.grace_expiries.insert((until, session_id));
            }
            self.resync_fallbacks.remove(&session_id);
            info!(
                session_id,
                role = role_id,
                "role entered reconnect grace (inferred)"
            );
        } else {
            if let Err(error) = self.final_cleanup(session_id).await {
                warn!(session_id, %error, "disconnect cleanup deferred");
            }
        }
    }

    pub(crate) fn cancel_role_casts(&mut self, session_id: u64, role_id: i64, scene: i64) {
        self.cancel_role_hymns(role_id);
        let cancelled: Vec<i64> = self
            .pending_swings
            .iter()
            .filter(|swing| swing.role == role_id)
            .map(|swing| swing.session_id)
            .collect();
        self.pending_swings.retain(|swing| swing.role != role_id);
        if let Some(session) = self.sessions.get_mut(&session_id) {
            session.interrupted_casts.extend(cancelled.iter().copied());
        }
        self.cancel_player_casts(role_id, scene, &cancelled);
    }

    pub(crate) async fn final_cleanup(&mut self, session_id: u64) -> Result<(), String> {
        self.final_cleanup_inner(session_id, None).await
    }

    pub(crate) async fn final_cleanup_inner(
        &mut self,
        session_id: u64,
        retire_reason: Option<i32>,
    ) -> Result<(), String> {
        self.cancel_gathering(session_id, false);
        let Some(session) = self.sessions.get(&session_id) else {
            self.lifecycle.pending_session_cleanups.remove(&session_id);
            self.lifecycle.pending_role_cleanups.remove(&session_id);
            self.grace_expiries
                .retain(|(_, pending)| *pending != session_id);
            self.resync_fallbacks.remove(&session_id);
            return Ok(());
        };
        let checkpoint = session.role.as_ref().map(|role| role.checkpoint);
        let channel = session.channel.clone();
        // Capacity must be reserved before connections, tickets or scene state are
        // destroyed. Otherwise a later checkpoint write can no longer be retried.
        if checkpoint.is_some_and(|checkpoint| !self.reserve_final_checkpoint(checkpoint)) {
            self.lifecycle.pending_session_cleanups.insert(session_id);
            warn!(
                session = session_id,
                "pending final checkpoint capacity reached; retaining session"
            );
            return Err("pending final checkpoint capacity reached".into());
        }
        if let Err(error) = Box::pin(self.leave_wild_afk(session_id)).await {
            self.lifecycle.pending_session_cleanups.insert(session_id);
            return Err(error);
        }
        if let Err(error) = Box::pin(self.leave_life_state(session_id)).await {
            self.lifecycle.pending_session_cleanups.insert(session_id);
            return Err(error);
        }
        self.leave_life_job(session_id);
        self.party_afk_seconds.remove(&session_id);
        if let Some(reason) = retire_reason {
            channel.retire(
                5,
                DisconnectClientInfo {
                    reason,
                    ..Default::default()
                }
                .encode_to_vec(),
            );
        }
        let bindings: Vec<u64> = self
            .connections
            .iter()
            .filter(|(_, binding)| binding.role_session_id == session_id)
            .map(|(id, _)| *id)
            .collect();
        for connection in bindings {
            if let Some(binding) = self.connections.get(&connection) {
                self.live_channels.remove(&binding.channel.id());
            }
            self.connections.remove(&connection);
        }
        self.live_transports.remove(&session_id);
        if let Some(ticket) = self.reconnect.by_session(session_id) {
            self.gate_auths.revoke(&ticket.entity_id);
        }
        self.reconnect.revoke_session(session_id);
        self.clear_pending_resync(session_id);
        self.resync_fallbacks.remove(&session_id);
        self.grace_expiries
            .retain(|(_, session)| *session != session_id);
        self.chat.leave_session(session_id);
        if let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        {
            self.parties.clear_role_invites(role.row.id);
        }
        self.clear_player_scene_buffs(session_id);
        if let Some(rider) = self.casual_madogear_rider(session_id) {
            self.casual_madogear_leave(session_id, rider, true, false);
        }
        let Some(session) = self.sessions.remove(&session_id) else {
            return Ok(());
        };
        self.lifecycle.pending_session_cleanups.remove(&session_id);
        self.aoi.remove(&session_id);
        let account = session.account.clone();
        let active_role = session.role.as_ref().and_then(|role| {
            self.role_owner
                .get(&role.row.id)
                .filter(|owner| **owner == session_id)
                .map(|_| role.row.id)
        });
        if let Some(role) = session.role {
            self.cancel_role_casts(session_id, role.row.id, role.scene);
            self.leave_scene(
                session_id,
                role.scene,
                role.scene_generation,
                role.instance_id,
            );
            self.chat.unbind_role(role.row.id, session_id);
            self.role_owner.remove(&role.row.id);
            self.last_combat_ms.remove(&role.row.id);
            if let Some(role_id) = active_role {
                let social =
                    ro3_micro::social::shared_state(self.roles.db().clone(), self.roles.clone());
                social.unbind_role(session_id, &account, role_id).await;
            }
            if self.persist.has_pending(role.row.id) {
                self.flush_role_checkpoints(role.row.id).await;
            }
            self.save_final_checkpoint(role.checkpoint).await;
            info!(role = role.row.id, name = %role.row.name, "role disconnected");
        }
        session.channel.close();
        Ok(())
    }

    pub(crate) async fn reconnect_transport(
        &mut self,
        incoming: reconnect::ConnectionContext,
        remote_ip: String,
        ban_status: reconnect::ReconnectBanStatus,
        channel: ChannelHandle,
        entity_info: Option<Bytes>,
        auth: Option<Bytes>,
    ) -> Result<Option<String>, String> {
        if self.lifecycle.drain.deadline.is_some() {
            self.send_refusal(channel);
            return Ok(None);
        }
        let entity = entity_info.as_deref().and_then(reconnect::parse_mailbox);
        let candidate = auth.as_deref().and_then(reconnect::parse_auth);
        let now = self.now_instant();
        if !channel.is_encrypted()
            || !channel.is_open()
            || self
                .connections
                .get(&incoming.connection_id)
                .is_some_and(|binding| {
                    binding.context != incoming || !binding.channel.same_channel(&channel)
                })
        {
            self.limiter.lock().record(&remote_ip, None, now);
            self.send_refusal(channel);
            return Ok(None);
        }
        let validated_entity = entity.as_deref().filter(|entity| {
            self.reconnect
                .by_entity(entity)
                .is_some_and(|ticket| candidate.is_some_and(|auth| ticket.valid_auth(auth)))
        });
        let limited = match validated_entity {
            Some(entity) => self.limiter.lock().limited_entity(entity, now),
            None => self.limiter.lock().limited(&remote_ip, None, now),
        };
        if limited {
            self.metrics
                .gate_reconnect_rate_limited
                .fetch_add(1, Ordering::Relaxed);
            self.send_refusal(channel);
            return Ok(None);
        }
        let session_id = match entity
            .as_deref()
            .and_then(|entity| self.reconnect.by_entity(entity))
        {
            Some(ticket) => {
                let valid = candidate.is_some_and(|candidate| ticket.valid_auth(candidate));
                let session_id = ticket.session_id;
                let eligible = valid
                    && self
                        .connections
                        .get(&incoming.connection_id)
                        .is_none_or(|binding| binding.role_session_id == session_id)
                    && self
                        .sessions
                        .get(&session_id)
                        .is_some_and(|session| session.stage == Stage::InWorld)
                    && self.eligible_for_grace(session_id)
                    && self
                        .reconnect
                        .by_session(session_id)
                        .and_then(|ticket| ticket.grace_until)
                        .map_or_else(
                            || {
                                self.connections
                                    .values()
                                    .any(|binding| binding.role_session_id == session_id)
                            },
                            |until| now < until,
                        );
                if eligible {
                    Some(session_id)
                } else {
                    None
                }
            }
            None => None,
        };
        let Some(session_id) = session_id else {
            self.limiter
                .lock()
                .record(&remote_ip, validated_entity, now);
            self.send_refusal(channel);
            return Ok(None);
        };
        let old_binding = self
            .connections
            .iter()
            .find(|(_, binding)| binding.role_session_id == session_id)
            .map(|(id, binding)| (*id, binding.clone()));
        let old_channel = old_binding
            .as_ref()
            .map(|(_, binding)| binding.channel.clone());
        if !channel.is_open() {
            self.limiter
                .lock()
                .record(&remote_ip, validated_entity, self.clock.now_instant());
            return Ok(None);
        }
        if ban_status != reconnect::ReconnectBanStatus::Clear {
            self.limiter
                .lock()
                .record(&remote_ip, validated_entity, now);
            self.send_refusal(channel);
            if ban_status == reconnect::ReconnectBanStatus::Banned {
                if let Err(error) = self.final_cleanup(session_id).await {
                    warn!(session_id, %error, "banned-session cleanup deferred");
                }
            }
            return Ok(None);
        }
        let account = self.sessions[&session_id].account.clone();
        let still_valid = candidate.is_some_and(|auth| {
            self.reconnect
                .by_entity(entity.as_deref().expect("parsed entity"))
                .is_some_and(|ticket| ticket.session_id == session_id && ticket.valid_auth(auth))
        }) && self
            .resolve_connection(incoming)
            .is_none_or(|bound| bound == session_id)
            && self.sessions.get(&session_id).is_some_and(|session| {
                session.stage == Stage::InWorld && session.account == account
            })
            && self.eligible_for_grace(session_id);
        if !still_valid || !channel.is_open() {
            self.limiter
                .lock()
                .record(&remote_ip, validated_entity, self.clock.now_instant());
            self.send_refusal(channel);
            return Ok(None);
        }
        let Some(ticket) = self
            .reconnect
            .by_entity_mut(entity.as_deref().expect("parsed entity"))
        else {
            self.limiter
                .lock()
                .record(&remote_ip, validated_entity, self.clock.now_instant());
            self.send_refusal(channel);
            return Ok(None);
        };
        if !channel.is_open() {
            self.limiter
                .lock()
                .record(&remote_ip, validated_entity, self.clock.now_instant());
            return Ok(None);
        }
        if let Some((old_id, _)) = old_binding {
            if let Some(binding) = self.connections.get(&old_id) {
                self.live_channels.remove(&binding.channel.id());
            }
            self.connections.remove(&old_id);
            self.live_transports.remove(&session_id);
        }
        self.connections.insert(
            incoming.connection_id,
            ConnectionBinding {
                context: incoming,
                role_session_id: session_id,
                channel: channel.clone(),
            },
        );
        self.live_channels.insert(channel.id());
        self.live_transports.insert(session_id);
        {
            let session = self
                .sessions
                .get_mut(&session_id)
                .expect("validated session");
            session.channel = channel.clone();
            session.self_pending = true;
        }
        ticket.rotate();
        ticket.grace_until = None;
        self.grace_expiries
            .retain(|(_, session)| *session != session_id);
        ticket.resync = Some(reconnect::ResyncToken {
            session_id,
            revision: ticket.revision,
            generation: incoming.generation,
        });
        let swapped_at = self.clock.now_instant();
        self.resync_fallbacks
            .insert(session_id, resync_fallback_deadline(swapped_at));
        let entity_id = ticket.entity_id.clone();
        let mailbox = ticket.mailbox.clone();
        let auth = ticket.wire_auth();
        self.gate_auths.revoke(&entity_id);
        let gate_auth = self.gate_auths.issue(&entity_id, &account);
        if let Some(old_channel) = old_channel.filter(|old| !old.same_channel(&channel)) {
            old_channel.retire(
                5,
                DisconnectClientInfo {
                    reason: 10,
                    ..Default::default()
                }
                .encode_to_vec(),
            );
        }
        channel.send(
            1,
            ro3_proto::phonest::ConnectServerResp {
                r#type: ro3_proto::phonest::connect_server_resp::RespType::Reconnected as i32,
                ..Default::default()
            }
            .encode_to_vec(),
        );
        let session = self.sessions.get(&session_id).expect("validated session");
        self.send_avatar(session, entity_id, &mailbox, &auth, gate_auth, true, true);
        Ok(Some(account))
    }

    pub(crate) fn send_refusal(&mut self, channel: ChannelHandle) {
        self.metrics.refused.fetch_add(1, Ordering::Relaxed);
        self.metrics
            .gate_reconnect_refused
            .fetch_add(1, Ordering::Relaxed);
        channel.send(
            1,
            ro3_proto::phonest::ConnectServerResp {
                r#type: ro3_proto::phonest::connect_server_resp::RespType::ReconnectRefused as i32,
                ..Default::default()
            }
            .encode_to_vec(),
        );
        if self
            .refused_closes
            .iter()
            .any(|(_, pending)| pending.id() == channel.id())
        {
            return;
        }
        self.refused_closes
            .push_back((self.clock.now_instant() + Duration::from_secs(1), channel));
        if self.refused_closes.len() > 4096 {
            if let Some((_, oldest)) = self.refused_closes.pop_front() {
                if !self.live_channels.contains(&oldest.id()) {
                    oldest.retire(
                        5,
                        DisconnectClientInfo {
                            reason: 16,
                            ..Default::default()
                        }
                        .encode_to_vec(),
                    );
                }
            }
        }
    }

    pub(crate) async fn client_ready(
        &mut self,
        context: reconnect::ConnectionContext,
        flags: [bool; 3],
    ) {
        let Some(session_id) = self.resolve_connection(context) else {
            return;
        };
        if flags == [false, true, true] {
            if let Err(error) = self.final_cleanup_inner(session_id, Some(16)).await {
                warn!(session_id, %error, "false-ready cleanup deferred");
            }
            return;
        }
        match flags {
            [true, false, false] => {
                if let Some(session) = self.sessions.get_mut(&session_id) {
                    session.initial_ready = true;
                }
                if let Some(ticket) = self.reconnect.by_session_mut(session_id) {
                    ticket.client_ready = true;
                }
            }
            [true, true, true] => {
                let Some(ticket) = self.reconnect.by_session(session_id) else {
                    return;
                };
                if let Some(token) = ticket.resync {
                    self.claim_resync(token);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn claim_resync(&mut self, token: reconnect::ResyncToken) {
        let valid = self
            .reconnect
            .by_session(token.session_id)
            .is_some_and(|ticket| ticket.valid_token(token))
            && self
                .sessions
                .get(&token.session_id)
                .is_some_and(|session| session.channel.is_open());
        if !valid {
            self.resync_fallbacks.remove(&token.session_id);
            if let Some(ticket) = self.reconnect.by_session_mut(token.session_id) {
                ticket.resync = None;
            }
            return;
        }
        if let Some(ticket) = self.reconnect.by_session_mut(token.session_id) {
            ticket.resync = None;
        }
        self.resync_fallbacks.remove(&token.session_id);
        self.reconnect_resync(token.session_id);
    }

    pub(crate) fn reconnect_resync(&mut self, session_id: u64) {
        let loading = if let Some(session) = self.sessions.get_mut(&session_id) {
            session.self_pending = false;
            let loading = session.role.as_ref().is_some_and(|role| role.scene_loading);
            if loading {
                session.reload_generation = session.role.as_ref().map(|role| role.scene_generation);
            }
            loading
        } else {
            false
        };
        if loading {
            let Some((row, scene, checkpoint_scene)) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .map(|role| (role.row.clone(), role.scene, role.checkpoint.scene))
            else {
                return;
            };
            let account = self.sessions[&session_id].account.clone();
            self.send_game(
                session_id,
                msg_id::LOGIN_RECONNECT,
                &UserLoginReconnectRsp {
                    result: 0,
                    role_id: row.id,
                    account,
                    new_token: String::new(),
                    area_id: row.area,
                    scene_id: scene,
                },
            );
            if scene == checkpoint_scene {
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
            return;
        }
        let now = self.clock.now_ms();
        let Some((row, scene, pos, face, properties, control, buffs, dead)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                (
                    role.row.clone(),
                    role.scene,
                    role.pos,
                    role.face,
                    role.properties.clone(),
                    role.control,
                    role.buffs.clone(),
                    role.dead,
                )
            })
        else {
            return;
        };
        let account = self.sessions[&session_id].account.clone();
        self.send_game(
            session_id,
            msg_id::LOGIN_RECONNECT,
            &UserLoginReconnectRsp {
                result: 0,
                role_id: row.id,
                account,
                new_token: String::new(),
                area_id: row.area,
                scene_id: scene,
            },
        );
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
        if let Some(party) = self.parties.team_of(row.id).cloned() {
            self.send_party_all(session_id, &party);
        }
        self.sync_party_identity(row.id);
        let (interrupted, skill_cds, skill_mode_cds, skill_mode_starts, item_cds, item_group_cds) =
            self.sessions
                .get_mut(&session_id)
                .and_then(|session| {
                    let role = session.role.as_ref()?;
                    Some((
                        std::mem::take(&mut session.interrupted_casts),
                        role.skill_cds.clone(),
                        role.skill_mode_cds.clone(),
                        role.skill_mode_cd_starts.clone(),
                        role.item_cds.clone(),
                        role.item_group_cds.clone(),
                    ))
                })
                .unwrap_or_default();
        for cast_id in interrupted {
            self.send_game(
                session_id,
                msg_id::SKILL_END,
                &SkillEndNotify {
                    src_id: row.id,
                    session_id: cast_id,
                    r#type: ro3_proto::romsg::skill_end_notify::SkillEndType::Interrupted as i32,
                    clear_effect: true,
                    interrupted_info: Some(SkillInterruptedInfo {
                        r#type: ro3_proto::romsg::skill_interrupted_info::SkillInterruptType::State
                            as i32,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            );
        }
        let skill_starts = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.skill_cd_starts.clone())
            .unwrap_or_default();
        let mut skills: Vec<SkillCdInfo> = skill_cds
            .into_iter()
            .filter(|(_, end)| *end > now)
            .filter_map(|(skill_id, end)| {
                let start = skill_starts.get(&skill_id).copied()?;
                Some(SkillCdInfo {
                    skill_id: i64::from(skill_id),
                    cd_start_timestamp_ms: i64::try_from(start).unwrap_or(i64::MAX),
                    cd_end_timestamp_ms: i64::try_from(end).unwrap_or(i64::MAX),
                    skill_mode: 0,
                })
            })
            .collect();
        skills.extend(
            skill_mode_cds
                .into_iter()
                .filter(|(_, end)| *end > now)
                .filter_map(|((group, mode), end)| {
                    let start = skill_mode_starts.get(&(group, mode)).copied()?;
                    Some(SkillCdInfo {
                        skill_id: i64::from(group),
                        skill_mode: i64::from(mode),
                        cd_start_timestamp_ms: i64::try_from(start).unwrap_or(i64::MAX),
                        cd_end_timestamp_ms: i64::try_from(end).unwrap_or(i64::MAX),
                    })
                }),
        );
        if !skills.is_empty() {
            self.send_game(
                session_id,
                msg_id::SKILL_CD_NOTIFY,
                &SkillCdNotify {
                    infos: skills,
                    uuid: row.id,
                    not_play_cd_refresh_effect: true,
                },
            );
        }
        let items: Vec<ItemCdInfo> = item_cds
            .iter()
            .filter(|(_, end)| **end > now)
            .map(|(item_id, end)| {
                let group = self
                    .world_data
                    .data()
                    .row("ItemConfig", i64::from(*item_id))
                    .map(item_cd_group)
                    .unwrap_or(0);
                let share_cd = item_group_cds.get(&group).copied().unwrap_or(0);
                ItemCdInfo {
                    item_id: *item_id,
                    item_cd: i64::try_from(*end).unwrap_or(i64::MAX),
                    share_cd: if share_cd > now {
                        i64::try_from(share_cd).unwrap_or(i64::MAX)
                    } else {
                        0
                    },
                    ..Default::default()
                }
            })
            .collect();
        if !items.is_empty() {
            self.send_game(
                session_id,
                msg_id::ITEMS_CD_NOTIFY,
                &ItemsCdNotify { items },
            );
        }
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
        if let Some(session) = self.sessions.get_mut(&session_id) {
            session
                .deferred
                .get_mut()
                .retain_only(&[msg_id::GET_REWARD, msg_id::REVIVE_INFO]);
        }
        let items_version = self.next_sync_version(session_id, msg_id::ITEMS);
        self.send_items_snapshot(session_id, items_version);
        self.send_equip_sync(session_id);
        self.send_card_plan_sync(session_id);
        self.send_shop_sync(session_id);
        self.send_base_info_sync(session_id);
        self.send_stat_plan_sync(session_id);
        self.send_skill_sync(session_id);
        if let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        {
            let power = role.power.clone();
            self.send_game(
                session_id,
                msg_id::POWER_CHANGE,
                &PlayerChangePowerNtf {
                    cur_power: Some(power.current),
                    max_history_power: Some(power.history),
                    power_package: Some(power.package),
                    ..Default::default()
                },
            );
        }
        // Settled reconnect republishes the committed quest snapshot with the post-reconnect
        // snapshots, after LOGIN_RECONNECT / ENTITY_SELF / SELF_INFO_END_FRAME_NOTIFY.
        // Missing TaskConfig remains a silent no-op in the task owner.
        self.tasks_reconnect_sync(session_id);
        let deferred_revive = self.sessions[&session_id]
            .deferred
            .borrow()
            .contains(msg_id::REVIVE_INFO);
        if dead && !deferred_revive {
            self.send_revive_info(session_id, true);
        }
        if let Some(session) = self.sessions.get_mut(&session_id) {
            session.self_pending = false;
            if session.channel.is_open() {
                session.deferred.get_mut().flush(&session.channel);
            } else {
                session.deferred.get_mut().clear();
            }
        }
    }
}

pub(crate) fn resync_fallback_deadline(swapped_at: Instant) -> Instant {
    swapped_at + Duration::from_secs(3)
}

pub(crate) async fn run_loop(
    mut rx: mpsc::Receiver<Command>,
    mut state: LoopState,
    online: Arc<AtomicU64>,
    limiter: Arc<parking_lot::Mutex<reconnect::RefusalLimiter>>,
) {
    let default_rights = guilds::default_guild_rights(state.world_data.data());
    if let Err(error) = state.guild_store.set_default_rights(default_rights).await {
        warn!(%error, "guild default-right template load failed");
    } else if let Err(error) = state.guild_store.initialize_permissions().await {
        warn!(%error, "guild permission migration failed");
    }
    if let Err(error) = state.recover_guild_challenge_auctions().await {
        warn!(%error, "guild challenge auction recovery failed");
    }
    if let Err(error) = state.recover_activity_auctions().await {
        warn!(%error, "dungeon and league auction recovery failed");
    }
    if let Err(error) = adventure_group::load(&mut state).await {
        warn!(%error, "adventure group recovery failed");
    }
    match state.stores.party_store.load_all().await {
        Ok(rows) => {
            for row in rows {
                state.parties.rows.insert(row.team_id, row);
            }
        }
        Err(error) => {
            warn!(%error, "party load failed; party operations disabled");
            state.lifecycle.parties_disabled = true;
        }
    }
    let mut ticker = tokio::time::interval(Duration::from_millis(state.config.tick_ms));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    state.async_persist_enabled = true;
    loop {
        tokio::select! {
            Some(completion) = state.persist.recv_completion() => {
                state.handle_checkpoint_completion(completion).await;
                if state.lifecycle.drain.deadline.is_some()
                    && state.drain_finished(state.clock.now_instant()).await
                {
                    state.complete_drain();
                    break;
                }
            }
            command = rx.recv() => {
                let Some(command) = command else {
                    let sessions: Vec<u64> = state.sessions.keys().copied().collect();
                    for session in sessions {
                        if let Err(error) = state.final_cleanup(session).await {
                            warn!(session, %error, "world-loop cleanup deferred");
                        }
                    }
                    state.flush_all_checkpoints().await;
                    break;
                };
                match command {
                    Command::Attach { session, reply, .. } => {
                        let result = state.attach(session).await;
                        let _ = reply.send(result);
                    }
                    Command::SwitchToAccount { context, reply } => {
                        let Some(session_id) = state.resolve_connection(context) else {
                            let _ = reply.send(Ok(()));
                            continue;
                        };
                        let result = state.detach_role(session_id).await;
                        if result.is_err() {
                            let _ = reply.send(result);
                            continue;
                        }
                        let message = rpc_message("SwitchToAccountCB", &[]);
                        if let Some(session) = state.sessions.get(&session_id) {
                            session.channel.send(2, message);
                        }
                        let _ = reply.send(Ok(()));
                    }
                    Command::ReattachAccount { context, account, channel, reply } => {
                        let result = state.reattach_account(context, account, channel).await;
                        let _ = reply.send(result);
                    }
                    Command::Message {
                        context,
                        msg_id,
                        body,
                        measurement,
                        reply,
                    } => {
                        let Some(session_id) = state.resolve_connection(context) else {
                            // The inbound request was received even though its session vanished
                            // before admission. Keep world.messages balanced with inbound counts.
                            state.metrics.messages.fetch_add(1, Ordering::Relaxed);
                            if let Some(measurement) = measurement.as_ref() {
                                measurement.complete();
                            }
                            let _ = reply.send(Ok(()));
                            continue;
                        };
                        // `handle` owns a large debug future; keep it off the
                        // game-loop thread's bounded stack in every profile.
                        let result = Box::pin(state.handle(session_id, msg_id, body)).await;
                        if result.is_ok() {
                            if let Some(measurement) = measurement.as_ref() {
                                measurement.complete();
                            }
                        }
                        let _ = reply.send(result);
                    }
                    Command::Disconnect { context } => {
                        state.disconnect(context).await;
                    }
                    Command::Reconnect { context, remote_ip, ban_status, channel, entity_info, auth, reply } => {
                        let result = state.reconnect_transport(context, remote_ip, ban_status, channel, entity_info, auth).await;
                        let _ = reply.send(result);
                    }
                    Command::ReconnectAccount { entity, reply } => {
                        state
                            .metrics
                            .reconnect_account_lookups
                            .fetch_add(1, Ordering::Relaxed);
                        let account = state.reconnect.by_entity(&entity)
                            .filter(|_| state.lifecycle.drain.deadline.is_none())
                            .and_then(|ticket| state.sessions.get(&ticket.session_id)
                                .map(|session| session.account.clone()));
                        let _ = reply.send(Ok(account));
                    }
                    Command::ReconnectAdmission { remote_ip, entity, auth, reply } => {
                        let limited_entity = entity.as_deref().filter(|entity| {
                            state.reconnect.by_entity(entity)
                                .is_some_and(|ticket| auth.is_some_and(|auth| ticket.valid_auth(auth)))
                        });
                        let now = state.clock.now_instant();
                        let mut limited = limiter.lock();
                        let limited = match limited_entity {
                            Some(entity) => limited.limited_entity(entity, now),
                            None => limited.limited(&remote_ip, None, now),
                        };
                        let admitted_limited = limited && state.lifecycle.drain.deadline.is_none();
                        if admitted_limited {
                            state
                                .metrics
                                .gate_reconnect_rate_limited
                                .fetch_add(1, Ordering::Relaxed);
                        }
                        let _ = reply.send(Ok((
                            admitted_limited,
                            limited_entity.filter(|_| limited).map(str::to_string),
                        )));
                    }
                    Command::RefuseReconnect { remote_ip, entity, channel, reply } => {
                        limiter.lock().record(
                            &remote_ip,
                            entity.as_deref(),
                            state.clock.now_instant(),
                        );
                        state.send_refusal(channel);
                        let _ = reply.send(Ok(()));
                    }
                    #[cfg(test)]
                    Command::RefusalCounts { ip, entity, reply } => {
                        let entity_count = entity.as_deref().map_or(0, |entity| {
                            limiter.lock().bucket_len(&format!("entity:{entity}"))
                        });
                        let _ = reply.send((
                            limiter.lock().bucket_len(&format!("ip:{ip}")),
                            entity_count,
                        ));
                    }
                    #[cfg(test)]
                    Command::ResetRefusalLimiter { reply } => {
                        limiter.lock().reset();
                        let _ = reply.send(());
                    }
                    #[cfg(test)]
                    Command::ConnectionCounts { session_id, reply } => {
                        let _ = reply.send((
                            usize::from(state.sessions.contains_key(&session_id)),
                            usize::from(state.connections.contains_key(&session_id)),
                            usize::from(state.live_transports.contains(&session_id)),
                            state.live_channels.len(),
                        ));
                    }
                    Command::Ready { context, flags, reply } => {
                        state.client_ready(context, flags).await;
                        let _ = reply.send(Ok(()));
                    }
                    Command::Online { reply } => {
                        let online = state.sessions.len() as u64;
                        let _ = reply.send(online);
                    }
                    Command::Shutdown { timeout, reply } => {
                        state.start_drain(timeout, reply);
                        if state.drain_finished(state.clock.now_instant()).await {
                            state.complete_drain();
                            break;
                        }
                        info!(
                            sessions = state.sessions.len(),
                            in_flight = state.persist.in_flight_count(),
                            queued = state.persist.queued_count(),
                            "waiting for sessions to drain"
                        );
                    }
                }
            }
            _ = ticker.tick() => {
                let tick_start = state.clock.now_instant();
                let now = tick_start;
                if state
                    .lifecycle
                    .drain
                    .deadline
                    .is_some_and(|deadline| now >= deadline)
                {
                    if state.drain_finished(now).await {
                        state.complete_drain();
                        break;
                    }
                } else {
                    state.tick().await;
                    let elapsed_ms = u64::try_from(
                        state
                            .clock
                            .now_instant()
                            .saturating_duration_since(tick_start)
                            .as_millis(),
                    )
                    .unwrap_or(u64::MAX);
                    let tick_outcome = state
                        .metrics
                        .record_tick_duration_outcome(elapsed_ms, state.config.tick_ms);
                    if tick_outcome.alert_triggered {
                        warn!(
                            elapsed_ms,
                            budget_ms = state.config.tick_ms,
                            slow_streak = tick_outcome.slow_streak,
                            slow_tick_alerts_total = state
                                .metrics
                                .slow_tick_alerts_total
                                .load(Ordering::Relaxed),
                            in_flight = state.persist.in_flight_count(),
                            queued = state.persist.queued_count(),
                            "world loop tick exceeded budget alert (rate-limited)"
                        );
                    } else if tick_outcome.slow {
                        debug!(
                            elapsed_ms,
                            budget_ms = state.config.tick_ms,
                            slow_streak = tick_outcome.slow_streak,
                            in_flight = state.persist.in_flight_count(),
                            queued = state.persist.queued_count(),
                            "world loop tick exceeded budget"
                        );
                    }
                    if state.lifecycle.drain.deadline.is_some()
                        && state.drain_finished(state.clock.now_instant()).await
                    {
                        state.complete_drain();
                        break;
                    }
                }
            }
        }
        // `/prontera/status` shows players in the world, not idle connections.
        let players = state
            .sessions
            .values()
            .filter(|session| session.role.is_some())
            .count() as u64;
        online.store(players, Ordering::Relaxed);
    }
}
