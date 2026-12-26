//! Inbound message dispatch, party coordination, chat/voice handling, and game packet encoding.

use super::*;

impl LoopState {
    pub(crate) async fn handle(
        &mut self,
        session_id: u64,
        msg_id: u32,
        body: Bytes,
    ) -> Result<(), String> {
        self.metrics.messages.fetch_add(1, Ordering::Relaxed);
        let stage = match self.sessions.get(&session_id) {
            Some(session) => session.stage,
            None => return Err("session is gone".into()),
        };
        // Stage admission from the message routes: a message sent before the stage it is
        // declared for is dropped unanswered and reserves nothing (`GameMessageHandler.Refuse`).
        // The world's `Connected` already has a signed-in account (the gate attaches after
        // `ConnectServer`), so it is the client's role screen.
        let session_stage = match stage {
            Stage::Connected | Stage::RoleScreen => router::SessionStage::RoleScreen,
            Stage::InWorld => router::SessionStage::World,
        };
        if !self.routes.accepts(session_stage, msg_id) {
            self.metrics.refused.fetch_add(1, Ordering::Relaxed);
            debug!(
                session_id,
                msg_id,
                name = self.world_data.data().message_catalog().name(msg_id),
                owner = self.routes.owner(msg_id),
                "message refused at this stage"
            );
            return Ok(());
        }
        if self
            .sessions
            .get(&session_id)
            .is_some_and(|session| session.self_pending)
            && !Self::sends_pending_resync_reply(msg_id)
        {
            self.metrics.refused.fetch_add(1, Ordering::Relaxed);
            debug!(
                session_id,
                msg_id, "message refused during pending reconnect resync"
            );
            return Ok(());
        }
        if self.lifecycle.parties_disabled
            && matches!(
                msg_id,
                msg_id::TEAM_CREATE
                    | msg_id::TEAM_LEAVE
                    | msg_id::TEAM_INVITE
                    | msg_id::TEAM_INVITEE_RESP
                    | msg_id::TEAM_OPERATE
                    | msg_id::TEAM_SETFLAG
            )
        {
            return Err("party state unavailable".into());
        }
        match msg_id {
            msg_id::HEARTBEAT => {
                let pong = Pong {
                    server_time_ms: self.clock.now_ms(),
                    ..Default::default()
                };
                self.send_game(session_id, msg_id::HEARTBEAT, &pong);
            }
            msg_id::LOGIN_ROLE_CREATE => self.create_role(session_id, &body).await?,
            msg_id::LOGIN_ROLE_SELECT => Box::pin(self.select_role(session_id, &body)).await?,
            msg_id::UPLOAD_CLIENT_SDK_INFO => {}
            msg_id::LOGOUT => {
                self.detach_role(session_id).await?;
                self.send_game(session_id, msg_id::LOGOUT, &LogoutResp {});
            }
            msg_id::PRE_SWITCH_ROLE => {
                self.detach_role(session_id).await?;
                self.send_game(
                    session_id,
                    msg_id::PRE_SWITCH_ROLE,
                    &PreSwitchRoleResp { result: 0 },
                );
            }
            msg_id::CLIENT_ENTER_MAIN_UI => {
                self.send_game(
                    session_id,
                    msg_id::CLIENT_ENTER_MAIN_UI,
                    &ClientEnterRes { new_lv: 0 },
                );
            }
            msg_id::PLAYER_ASSET => self.player_assets(session_id, &body).await?,
            msg_id::SAVE_SETTING => self.save_settings(session_id, &body).await?,
            wild_afk::SET_AUTO_BATTLE => {
                Box::pin(self.set_wild_afk_auto_battle(session_id, &body)).await?
            }
            msg_id
                if matches!(
                    msg_id,
                    wild_afk::INFO
                        | wild_afk::SAVE_CHARGE
                        | wild_afk::COLLECTION
                        | wild_afk::OFFLINE_REWARD
                        | wild_afk::MAGNIFICATION
                        | wild_afk::DUNGEON_START
                        | wild_afk::START
                        | wild_afk::PAUSE
                        | wild_afk::SNAPSHOT
                ) =>
            {
                Box::pin(self.handle_wild_afk_message(session_id, msg_id, &body)).await?
            }
            msg_id
                if matches!(
                    msg_id,
                    life_forge::SWITCH
                        | life_forge::START_FORGE
                        | life_forge::STUDY_RECIPE
                        | life_forge::STUDY_COLLECTION
                        | life_forge::STUDY_DROP
                        | life_forge::CHECK_COLLECT
                        | life_forge::FORGE_TIME
                        | life_forge::HEALTH_ALL
                        | life_forge::HEALTH_ONE
                        | life_titles::CHOOSE_TITLE
                        | life_titles::REFRESH_TITLE
                        | life_titles::UPGRADE_TITLE
                        | life_titles::CHOOSE_TITLE_EX
                        | life_titles::REFRESH_TITLE_EX
                ) =>
            {
                if matches!(
                    msg_id,
                    life_titles::CHOOSE_TITLE
                        | life_titles::REFRESH_TITLE
                        | life_titles::UPGRADE_TITLE
                        | life_titles::CHOOSE_TITLE_EX
                        | life_titles::REFRESH_TITLE_EX
                ) {
                    Box::pin(self.handle_life_title_message(session_id, msg_id, &body)).await?;
                } else {
                    Box::pin(self.handle_life_forge_message(session_id, msg_id, &body)).await?;
                }
            }
            gathering::MINIGAME => {
                let req = ro3_proto::romsg::FinishLifeJobGameReq::decode(&*body)
                    .map_err(|_| "bad FinishLifeJobGameReq")?;
                Box::pin(self.finish_gathering_minigame(session_id, req)).await;
            }
            casual_battle::SIGNUP => {
                Box::pin(self.casual_battle_signup(session_id, &body)).await?;
            }
            casual_battle::TEAM_SET_FLAG
            | casual_battle::TEAM_RALLY
            | casual_battle::TEAM_RALLY_REPLY
            | casual_battle::TEAM_FOLLOW
            | casual_battle::TEAM_SWAP_POSITION
            | casual_battle::TEAM_TRANSFER => {
                Box::pin(self.casual_team_message(session_id, msg_id, &body)).await?;
            }
            30117 => {
                let req = ro3_proto::romsg::GetDungeonStatisticsInDungeonReq::decode(&*body)
                    .map_err(|_| "bad GetDungeonStatisticsInDungeonReq")?;
                let _ = req;
                let info = self.casual_statistics(session_id);
                self.send_game(
                    session_id,
                    30117,
                    &ro3_proto::romsg::GetDungeonStatisticsInDungeonResp {
                        result: if info.is_some() {
                            0
                        } else {
                            crate::ERROR_PARAMETER
                        },
                        dungeon_statistics: info,
                    },
                );
            }
            market::QUERY_PRODUCT
            | market::QUERY_INVENTORY
            | market::FIND_PRICE
            | market::BUY_HISTORY
            | market::SALE_HISTORY
            | market::OWN_BOOTH
            | market::CREDIT
            | market::RECENT_PRICE
            | market::SEARCH
            | market::BUY_TOP
            | market::PUT_ON
            | market::UNLOCK_SLOT
            | market::PUT_OFF
            | market::FOLLOW
            | market::REFRESH
            | market::QUERY_SKUS
            | market::BUY_NORMAL
            | market::REPRICE
            | market::QUERY_ALL_INVENTORY
            | market::PENALTIES
            | market::MULTI_QUERY
            | market::PREORDER
            | market::QUERY_PREORDERS
            | market::REFUND_PREORDER
            | market::STALL_START
            | market::STALL_PUT
            | market::STALL_REMOVE
            | market::STALL_UPDATE
            | market::STALL_BUY
            | market::STALL_END
            | market::STALL_INFO
            | market::STALL_VIEW
            | market::STALL_RENAME
            | market::STALL_LEAVE
            | market::STALL_PRICES
            | market::STALL_TOP
            | market::STALL_SHARE => {
                Box::pin(self.market_request(session_id, msg_id, &body)).await;
            }
            msg_id::SCENE_LOADED => self.scene_loaded(session_id, &body).await,
            appearance::USE
            | appearance::USE_ATTR
            | appearance::SAVE_PLAN
            | appearance::APPLY_PLAN
            | appearance::SET_LIKE
            | appearance::REDEEM
            | appearance::MOUNT_SET
            | appearance::MOUNT_RIDE
            | appearance::CAREER_LEASE
            | appearance::CAREER_CANCEL => {
                appearance::request(self, session_id, msg_id, &body).await;
            }
            character_growth::PET_LEVEL
            | character_growth::PET_PROGRESS
            | character_growth::PET_STAR
            | character_growth::PET_COMBINE
            | character_growth::PET_REBIRTH
            | character_growth::PET_LINEUP
            | character_growth::PET_SWITCH_PLAN
            | character_growth::PET_RENAME_PLAN
            | character_growth::PET_ACTIVATE
            | character_growth::PET_GENERATE_EGG
            | character_growth::PET_COLLECT_EGG
            | character_growth::PET_ACCELERATE_EGG => {
                character_growth::request(self, session_id, msg_id, &body).await;
            }
            character_growth::TOTEM_SETUP
            | character_growth::TOTEM_REFINE
            | character_growth::TOTEM_LEARN
            | character_growth::TOTEM_UPGRADE
            | character_growth::TOTEM_COMBINE
            | character_growth::TOTEM_SWITCH_PLAN
            | character_growth::TOTEM_RENAME_PLAN
            | character_growth::TOTEM_SWAP
            | character_growth::TOTEM_APPRAISE
            | character_growth::EMBLEM_SETUP
            | character_growth::EMBLEM_SETDOWN
            | character_growth::EMBLEM_UPGRADE
            | character_growth::EMBLEM_SWITCH_PLAN
            | character_growth::EMBLEM_RENAME_PLAN => {
                character_growth::request(self, session_id, msg_id, &body).await;
            }
            character_growth::PARAGON_ALLOCATE
            | character_growth::PARAGON_INSTALL
            | character_growth::PARAGON_REMOVE
            | character_growth::PARAGON_RESET_ALL
            | character_growth::PARAGON_RESET_SINGLE => {
                character_growth::request(self, session_id, msg_id, &body).await;
            }
            rift::ROUND_INFO => {
                Box::pin(self.one_piece_info(session_id, &body)).await?;
            }
            rift::CONFIRM_READY => {
                Box::pin(self.confirm_rift_ready(session_id, &body)).await?;
            }
            rift::REMIND => {
                self.remind_rift_ready(session_id, &body);
            }
            msg_id::CHANGE_VIEW_CFG => self.change_view_cfg(session_id, &body),
            msg_id::CHANGE_FACE => self.change_face(session_id, &body),
            guild_challenge_auction::QUERY
            | guild_challenge_auction::BID
            | guild_challenge_auction::SELF
            | guild_challenge_auction::QUERY_BONUS
            | guild_challenge_auction::GET_BONUS
            | guild_challenge_auction::GET
            | guild_challenge_auction::COUNT
            | guild_challenge_auction::HISTORY
            | guild_challenge_auction::CANCEL
            | guild_challenge_auction::QUIT
            | guild_challenge_auction::BATCH_BID
            | guild_challenge_auction::BATCH_CANCEL
            | guild_challenge_auction::RESUME
            | guild_challenge_auction::PRESTACK => {
                self.guild_challenge_auction_request(session_id, msg_id, &body)
                    .await;
            }
            msg_id::NPC_INTERACTION => {
                if self
                    .casual_madogear_interact_req_ready(session_id, &body)
                    .await
                    .unwrap_or(false)
                {
                    // Mock Battle owns its dynamic vehicle UID namespace.
                } else if self.survivor_chest_interact(session_id, &body) {
                    // Survivor owns its dynamic chest UID namespace.
                } else if self.casual_supply_interact(session_id, &body) {
                    // Mock Battle owns its supply UID namespace.
                } else if self.gathering_interact(session_id, &body) {
                    // Gathering claims its entire reserved UID namespace.
                } else if self.rift_interact(session_id, &body) {
                    // Rift owns its separate reserved UID namespace.
                } else if self.campfire_manual_interaction_applies(session_id, &body) {
                    self.guild_campfire_manual_interact_at(
                        session_id,
                        &body,
                        self.clock.now_secs() as i64,
                    )
                    .await?;
                } else if !self.npc_interact_vehicle(session_id, &body).await?
                    && !self
                        .npc_interact_with_war_machines(session_id, &body)
                        .await?
                    && !self
                        .try_territory_escort_cargo_interact(session_id, &body)
                        .await?
                {
                    self.npc_interact(session_id, &body);
                }
            }
            msg_id
                if matches!(
                    msg_id,
                    territory_escort::MSG_ESCORT_PLAY_TIME
                        | territory_escort::MSG_ESCORT_STAGE
                        | territory_escort::MSG_ESCORT_SCORE
                        | territory_escort::MSG_ESCORT_CLAIM
                        | territory_escort::MSG_ESCORT_SUBMIT
                        | territory_escort::MSG_ESCORT_CART
                ) =>
            {
                self.handle_territory_escort_message(session_id, msg_id, &body)
                    .await?
            }
            territory_season::GLORY_RANK_REWARD_MESSAGE => {
                self.claim_glory_rank_rewards(session_id, &body, |_| {
                    Err(territory_season::RewardApplyError::Missing)
                })
                .await?
            }
            msg_id if tasks::is_task_message(msg_id) => {
                self.handle_task_message(session_id, msg_id, &body).await?;
            }
            msg_id::QUERY_CURRENT_NPC => self.query_current_npc(session_id, &body),
            msg_id::BUY_COMMODITY => self.buy_commodity(session_id, &body).await?,
            msg_id::BATCH_BUY_COMMODITY => self.batch_buy_commodity(session_id, &body).await?,
            msg_id::ITEM_EXCHANGE => {
                use ro3_db::{append_economy_receipt_in, EconomyCommit};
                use ro3_proto::romsg::{ItemExchangeReq, ItemExchangeResp};

                let req = ItemExchangeReq::decode(body).map_err(|_| "bad ItemExchangeReq")?;
                let Some(role) = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                else {
                    self.send_game(
                        session_id,
                        msg_id::ITEM_EXCHANGE,
                        &ItemExchangeResp {
                            result: i64::from(ERROR_FEATURE_UNAVAILABLE),
                        },
                    );
                    return Ok(());
                };
                let data = self.world_data.data();
                let gates = shop::Gates {
                    function_open: &|id| self.role_function_open(role, id),
                    condition_met: &|id| {
                        function_condition(
                            &FunctionContext {
                                data,
                                role: &role.row,
                                items: &role.items,
                                currency: &role.currency,
                                task_book: role.task_book.as_ref().map(|(book, _)| book),
                                server_start_secs: self.config.server_open_time_secs,
                                now_secs: self.clock.now_secs(),
                            },
                            id,
                            0,
                        )
                    },
                };
                let staged = shop::item_exchange(data, &role.items, &role.currency, &req, &gates);
                if !staged.committed() {
                    self.send_game(
                        session_id,
                        msg_id::ITEM_EXCHANGE,
                        &ItemExchangeResp {
                            result: i64::from(staged.result),
                        },
                    );
                    return Ok(());
                }

                let (role_id, account) = {
                    let role = self
                        .sessions
                        .get(&session_id)
                        .and_then(|session| session.role.as_ref())
                        .expect("role remained loaded during exchange staging");
                    (role.row.id, role.row.account.clone())
                };
                static NEXT_EXCHANGE: std::sync::atomic::AtomicU64 =
                    std::sync::atomic::AtomicU64::new(1);
                let sequence = NEXT_EXCHANGE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let operation_id = format!(
                    "item-exchange:{role_id}:{}:{}:{}",
                    self.clock.now_ms(),
                    std::process::id(),
                    sequence
                );
                let request_fingerprint = format!("item-exchange:{}:{}", req.item_id, req.count);
                let revision_snapshot = |items: &[ItemRow], currency: &[(i32, i64)]| {
                    let items = items
                        .iter()
                        .map(|item| {
                            (
                                item.guid,
                                item.entry,
                                item.stack,
                                item.pack,
                                item.sort,
                                item.expire_tm,
                                item.is_locked,
                                item.grid,
                                &item.attrs,
                                &item.enchantments,
                            )
                        })
                        .collect::<Vec<_>>();
                    serde_json::to_string(&(items, currency)).unwrap_or_default()
                };
                let before_revisions = revision_snapshot(&role.items, &role.currency);
                let after_revisions = revision_snapshot(&staged.items, &staged.currency);
                let receipt = EconomyCommit {
                    operation_id: operation_id.clone(),
                    actor_account: account,
                    actor_role: role_id,
                    command_kind: "cd13a/shop-currency-redemption".into(),
                    request_fingerprint: request_fingerprint.clone(),
                    source_key: operation_id,
                    intent_hash: request_fingerprint,
                    intent_payload: req.encode_to_vec(),
                    outcome: b"committed".to_vec(),
                    child_receipts: Vec::new(),
                    before_revisions,
                    after_revisions,
                    leg_count: 2,
                    effective_utc_ms: i64::try_from(self.clock.now_ms()).unwrap_or(i64::MAX),
                };
                let items = staged.items.clone();
                let encoded_items = match items
                    .iter()
                    .map(|item| {
                        let attrs = serde_json::to_string(&item.attrs)?;
                        let enchantments = serde_json::to_string(&item.enchantments)?;
                        Ok((item.clone(), attrs, enchantments))
                    })
                    .collect::<Result<Vec<_>, serde_json::Error>>()
                {
                    Ok(encoded) => encoded,
                    Err(error) => {
                        warn!(role = role_id, %error, "item exchange serialization failed");
                        self.send_game(
                            session_id,
                            msg_id::ITEM_EXCHANGE,
                            &ItemExchangeResp {
                                result: i64::from(ERROR_UNKNOWN),
                            },
                        );
                        return Ok(());
                    }
                };
                let currency = staged.currency.clone();
                let committed = self
                    .roles
                    .db()
                    .write(move |conn| {
                        conn.execute("DELETE FROM item WHERE role_id = ?1", [role_id])?;
                        for (item, attrs_json, enchantments_json) in &encoded_items {
                            conn.execute(
                                "INSERT INTO item
                                 (role_id, guid, entry, stack, pack, sort, expire_tm, is_locked, grid, attrs, enchantments,
                                  bind_type, bind_expire)
                                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                                rusqlite::params![
                                    role_id,
                                    item.guid,
                                    item.entry,
                                    item.stack,
                                    item.pack,
                                    item.sort,
                                    item.expire_tm,
                                    item.is_locked,
                                    item.grid,
                                    attrs_json,
                                    enchantments_json,
                                    item.bind_type,
                                    item.bind_expire,
                                ],
                            )?;
                        }
                        conn.execute("DELETE FROM currency WHERE role_id = ?1", [role_id])?;
                        for (entry, amount) in &currency {
                            conn.execute(
                                "INSERT INTO currency (role_id, entry, amount) VALUES (?1, ?2, ?3)",
                                rusqlite::params![role_id, entry, amount],
                            )?;
                        }
                        append_economy_receipt_in(conn, &receipt)?;
                        Ok(())
                    })
                    .await;
                if let Err(error) = committed {
                    warn!(role = role_id, %error, "item exchange commit failed");
                    self.send_game(
                        session_id,
                        msg_id::ITEM_EXCHANGE,
                        &ItemExchangeResp {
                            result: i64::from(ERROR_UNKNOWN),
                        },
                    );
                    return Ok(());
                }

                // Commit-before-live-state: only the durable snapshot becomes authoritative.
                if let Some(role) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    role.items = staged.items;
                    role.currency = staged.currency;
                }
                // The client must validate the committed full dataset before the reply.
                let version = self.next_sync_version(session_id, msg_id::ITEMS);
                self.send_items_snapshot(session_id, version);
                self.send_game(
                    session_id,
                    msg_id::ITEM_EXCHANGE,
                    &ItemExchangeResp { result: 0 },
                );
            }
            msg_id::WALK => self.walk(session_id, &body),
            msg_id::REVIVE => self.revive(session_id, &body),
            msg_id::USE_SKILL => self.cast_skill(session_id, &body),
            msg_id::SKILL_PLAN_UPDATE => self.skill_plan_update(session_id, &body).await?,
            msg_id::SKILL_SWITCH_PLAN => self.skill_switch_plan(session_id, &body).await?,
            msg_id::SKILL_LOAD => self.skill_load(session_id, &body).await?,
            msg_id::SKILL_RESET_PLAN => self.skill_reset_plan(session_id, &body).await?,
            msg_id::SKILL_RENAME_PLAN => self.skill_rename_plan(session_id, &body).await?,
            msg_id::SKILL_QUEUE_UPDATE => self.skill_queue_update(session_id, &body).await?,
            msg_id::SKILL_SWITCH_GENRE => self.skill_switch_genre(session_id, &body).await?,
            msg_id::DUNGEON_SET_JOB_POSITION => {
                self.dungeon_set_job_position(session_id, &body).await?
            }
            msg_id::DUNGEON_SET_GUIDE => self.dungeon_set_guide(session_id, &body).await?,
            dungeon_specials::TOWER_INFO => self.tower_info(session_id, &body).await?,
            dungeon_specials::TOWER_SET_PETS => self.tower_set_pets(session_id, &body).await?,
            dungeon_specials::TOWER_START => self.tower_start(session_id, &body).await?,
            dungeon_specials::TOWER_FIRST_PASS => self.tower_first_pass(session_id, &body).await?,
            dungeon_specials::TOWER_CLAIM_FIRST_PASS => {
                self.tower_claim_first_pass(session_id, &body).await?
            }
            dungeon_specials::VALHALLA_CHALLENGE => {
                self.valhalla_challenge(session_id, &body).await?
            }
            dungeon_specials::VALHALLA_PRAY => self.valhalla_pray(session_id, &body).await?,
            dungeon_specials::TRAINING_MODE => self.training_mode(session_id, &body, true).await?,
            dungeon_specials::TRAINING_EXIT => self.training_mode(session_id, &body, false).await?,
            dungeon_specials::TRAINING_UPDATE => self.training_update(session_id, &body).await?,
            dungeon_specials::TRAINING_RECONNECT => {
                self.training_reconnect(session_id, false).await?
            }
            dungeon_specials::TRAINING_CHALLENGE_RECONNECT => {
                self.training_reconnect(session_id, true).await?
            }
            dungeon_specials::TRAINING_RESET => self.training_reset(session_id, &body).await?,
            dungeon_specials::TRAINING_AIM_AWARD => {
                self.training_aim_award(session_id, &body).await?
            }
            dungeon_specials::REALM_HALL_OF_FAME => {
                self.realm_hall_of_fame(session_id, &body).await?
            }
            dungeon_specials::REALM_MARK_BLESSINGS => {
                self.realm_mark_blessings(session_id, &body).await?
            }
            dungeon_specials::REALM_CLAIM_HONOR => {
                self.realm_claim_honor(session_id, &body).await?
            }
            dungeon_specials::REALM_START_BATTLE => {
                self.realm_start_battle(session_id, &body).await?
            }
            msg_id::DUNGEON_ENTER => self.enter_dungeon(session_id, &body).await?,
            msg_id::DUNGEON_CLAIM_FIRST_PASS => {
                self.claim_dungeon_first_pass(session_id, &body).await?
            }
            msg_id::DUNGEON_CLIENT_EVENT => {
                if !Box::pin(self.guild_challenge_client_event(session_id, &body)).await?
                    && !Box::pin(self.training_client_event(session_id, &body)).await
                {
                    self.script_client_event(session_id, &body);
                }
            }
            msg_id::DUNGEON_PLOT_ENDED | msg_id::DUNGEON_PLOT_ENDED_ALT => {
                if !self.guild_challenge_plot_ended(session_id, &body) {
                    self.script_plot_ended(session_id, &body);
                }
            }
            msg_id::DUNGEON_LEAVE => self.leave_dungeon(session_id, &body).await?,
            msg_id::DUNGEON_MATCH_START => self.start_dungeon_match(session_id, &body).await?,
            msg_id::DUNGEON_MATCH_CANCEL => self.cancel_dungeon_match(session_id, &body).await?,
            msg_id::DUNGEON_MATCH_READY => self.ready_dungeon_match(session_id, &body).await?,
            msg_id::DUNGEON_MATCH_REMINDER => self.remind_dungeon_match(session_id, &body).await?,
            survivor::SELECT_CAREER => {
                self.survivor_select_career(session_id, &body);
            }
            survivor::SELECT_POSITION => {
                self.survivor_select_position(session_id, &body);
            }
            survivor::PICKUP
            | survivor::PICKUP_ALL
            | survivor::INSERT
            | survivor::USE
            | survivor::DISCARD
            | survivor::ITEM_UPGRADE
            | survivor::ITEM_UPGRADE_ALL => {
                self.survivor_item_request(session_id, msg_id, &body);
            }
            survivor::FORCE_DEAD => {
                self.survivor_force_dead(session_id);
            }
            survivor::RELIFE => {
                self.survivor_relife(session_id, &body).await;
            }
            survivor::START_REVIVE => {
                self.survivor_start_revive(session_id);
            }
            msg_id::GUILD_CREATE => self.guild_create(session_id, &body).await?,
            msg_id::GUILD_RECOMMEND => self.guild_recommend(session_id, &body).await?,
            msg_id::GUILD_HELPER_LIST => self.guild_helper_list(session_id, &body).await?,
            msg_id::GUILD_CANCEL_CREATE => self.guild_cancel_create(session_id, &body).await?,
            msg_id::GUILD_HELPER_RESPOND => self.guild_helper_respond(session_id, &body).await?,
            msg_id::GUILD_HELPER_LEAVE => self.guild_helper_leave(session_id, &body).await?,
            msg_id::GUILD_HELPER_PULL => self.guild_helper_pull(session_id, &body).await?,
            msg_id::GUILD_HELPER_DECIDE => self.guild_helper_decide(session_id, &body).await?,
            msg_id::GUILD_HELPER_INVITE => self.guild_helper_invite(session_id, &body).await?,
            msg_id::GUILD_HELPER_INVITE_OPE => {
                self.guild_helper_invite_ope(session_id, &body).await?
            }
            msg_id::GUILD_RECRUIT => self.guild_recruit(session_id, &body).await?,
            msg_id::GUILD_RECOMMEND_PLAYERS => {
                self.guild_recommend_players(session_id, &body).await?
            }
            msg_id::GUILD_TECH_QUERY => self.guild_tech_query(session_id, &body).await?,
            msg_id::GUILD_TECH_OPERATE => self.guild_tech_operate(session_id, &body).await?,
            msg_id::GUILD_BUILD_UPGRADE => self.guild_build_upgrade(session_id, &body).await?,
            msg_id::GUILD_LEAGUE_MGR => self.guild_league_mgr(session_id, &body).await?,
            msg_id::GUILD_LEAGUE_INFO => self.guild_league_info(session_id, &body).await?,
            msg_id::GUILD_LEAGUE_GROUP => self.guild_league_group(session_id, &body).await?,
            msg_id::GUILD_ENTER_HOME => self.guild_enter_home(session_id, &body).await?,
            msg_id::GUILD_CONVENE => self.guild_convene(session_id, &body).await?,
            msg_id::GUILD_CONFIRM_CONVENE => self.guild_confirm_convene(session_id, &body).await?,
            msg_id::GUILD_BROAD_EMAIL => self.guild_broad_email(session_id, &body).await?,
            guild_caravan::MSG_GUILD_CARAVAN_SHOW => {
                self.guild_caravan_show(session_id, &body).await?
            }
            guild_caravan::MSG_GUILD_CARAVAN_SUBMIT => {
                self.guild_caravan_submit(session_id, &body).await?
            }
            guild_caravan::MSG_GUILD_CARAVAN_WANT_HELP => {
                self.guild_caravan_want_help(session_id, &body).await?
            }
            guild_caravan::MSG_GUILD_CARAVAN_HELP_LIST => {
                self.guild_caravan_help_list(session_id, &body).await?
            }
            guild_caravan::MSG_GUILD_CARAVAN_REFRESH => {
                self.guild_caravan_refresh(session_id, &body).await?
            }
            guild_caravan::MSG_GUILD_CARAVAN_HELP_OTHER => {
                self.guild_caravan_help_other(session_id, &body).await?
            }
            guild_caravan::MSG_GUILD_CARAVAN_DEPART => {
                self.guild_caravan_depart(session_id, &body).await?
            }
            guild_campfire::MSG_GUILD_CAMPFIRE_INFO => {
                self.guild_campfire_info(session_id, &body).await?
            }
            guild_campfire::MSG_GUILD_CAMPFIRE_PLAYER_INFO => {
                self.guild_campfire_player_info_at(session_id, &body, self.clock.now_secs() as i64)
                    .await?
            }
            guild_campfire::MSG_GUILD_CAMPFIRE_ACCELERANT => {
                self.guild_campfire_add_accelerant(session_id, &body)
                    .await?
            }
            guild_challenge::SYNC => {
                // Server-owned aggregate: an inbound sync cannot claim rewards or unlock stages.
            }
            guild_challenge::INFO => self.guild_challenge_info(session_id, &body).await?,
            guild_challenge::OPEN => self.guild_challenge_open(session_id, &body).await?,
            guild_challenge::CALL => self.guild_challenge_call(session_id, &body).await?,
            war_machines::MSG_GUILD_WARTIME_STORE_PREPAY => {
                self.guild_wartime_store_prepay(session_id, &body).await?
            }
            war_machines::MSG_GUILD_WARTIME_STORE_CANCEL_USE => {
                self.guild_wartime_store_cancel_use(session_id, &body)
                    .await?
            }
            war_machines::MSG_GUILD_ATTACK_CITY_BUILD => {
                self.guild_attack_city_build(session_id, &body).await?
            }
            war_machines::MSG_GUILD_WARTIME_STORE_NTF => {
                self.guild_wartime_store_status(session_id, &body).await?
            }
            war_vehicles::MSG_GUILD_VEHICLE_USE => {
                self.guild_vehicle_use(session_id, &body).await?
            }
            war_vehicles::MSG_CHANGE_VEHICLE_SEAT => {
                if !self.casual_madogear_change_seat(session_id, &body)
                    && !self.scripted_ride_change_seat(session_id, &body)
                {
                    self.change_vehicle_seat(session_id, &body).await?
                }
            }
            war_vehicles::MSG_USE_INTERACT_ACTION => {
                if self.casual_madogear_action(session_id, &body) {
                    // Mock Battle vehicle seat action.
                } else if self.scripted_ride_action(session_id, &body) {
                    // Scripted vehicle leave button.
                } else if self.scripted_cannon_action(session_id, &body) {
                    // Scripted CommonCannon leave button.
                } else if self.guild_challenge_cannon_action(session_id) {
                    // Whale CommonCannon leave button.
                } else if self.vehicle_action_applies(session_id).await? {
                    self.use_vehicle_interact_action(session_id, &body).await?;
                } else {
                    self.use_interact_action(session_id, &body).await?;
                }
            }
            war_vehicles::MSG_SYNC_VEHICLE_REQ => {
                if !self.casual_madogear_sync_face(session_id, &body)
                    && !self.scripted_ride_sync_face(session_id, &body)
                {
                    self.sync_vehicle_face(session_id, &body).await?
                }
            }
            guild_market::MSG_MARKET_BOOTH => {
                self.guild_market_request(session_id, guild_market::MSG_MARKET_BOOTH, &body)
                    .await?
            }
            guild_market::MSG_MARKET_LIST => {
                self.guild_market_request(session_id, guild_market::MSG_MARKET_LIST, &body)
                    .await?
            }
            guild_market::MSG_MARKET_UNLIST => {
                self.guild_market_request(session_id, guild_market::MSG_MARKET_UNLIST, &body)
                    .await?
            }
            guild_market::MSG_MARKET_ITEMS => {
                self.guild_market_request(session_id, guild_market::MSG_MARKET_ITEMS, &body)
                    .await?
            }
            guild_market::MSG_MARKET_BUY => {
                self.guild_market_request(session_id, guild_market::MSG_MARKET_BUY, &body)
                    .await?
            }
            guild_market::MSG_MARKET_SELL_RECORDS => {
                self.guild_market_request(session_id, guild_market::MSG_MARKET_SELL_RECORDS, &body)
                    .await?
            }
            guild_market::MSG_MARKET_BUY_RECORDS => {
                self.guild_market_request(session_id, guild_market::MSG_MARKET_BUY_RECORDS, &body)
                    .await?
            }
            guild_market::MSG_MARKET_UPDATE => {
                self.guild_market_request(session_id, guild_market::MSG_MARKET_UPDATE, &body)
                    .await?
            }
            msg_id::GUILD_APPLY => self.guild_apply(session_id, &body).await?,
            msg_id::GUILD_APPLY_OPE => self.guild_apply_ope(session_id, &body).await?,
            msg_id::GUILD_EDIT => self.guild_edit(session_id, &body).await?,
            msg_id::GUILD_CHANGE_OFFICIAL => self.guild_change_official(session_id, &body).await?,
            msg_id::GUILD_NEWS => self.guild_news(session_id, &body).await?,
            msg_id::GUILD_EVENT => self.guild_event(session_id, &body).await?,
            msg_id::TERRITORY_MAP_QUERY => self.territory_map(session_id, &body).await?,
            msg_id::TERRITORY_GUILD_QUERY => self.territory_guild(session_id, &body).await?,
            msg_id::TERRITORY_STAGE_QUERY => self.territory_stage(session_id, &body).await?,
            msg_id::TERRITORY_QUEUE_CANCEL => {
                self.territory_queue_cancel(session_id, &body).await?
            }
            msg_id::TERRITORY_AUCTION_BID => {
                self.territory_auction_bid(session_id, &body, false).await?
            }
            msg_id::TERRITORY_AUCTION_BID_LEGACY => {
                self.territory_auction_bid(session_id, &body, true).await?
            }
            msg_id::TERRITORY_AUCTION_QUERY => {
                self.territory_auction_query(session_id, &body, false)
                    .await?
            }
            msg_id::TERRITORY_AUCTION_QUERY_LEGACY => {
                self.territory_auction_query(session_id, &body, true)
                    .await?
            }
            msg_id::TERRITORY_AUTO_BID_SET => {
                self.territory_auto_bid_set(session_id, &body).await?
            }
            msg_id::TERRITORY_AUTO_BID_CANCEL => {
                self.territory_auto_bid_cancel(session_id, &body).await?
            }
            msg_id::TERRITORY_AUTO_BID_QUERY => {
                self.territory_auto_bid_query(session_id, &body).await?
            }
            msg_id::GUILD_KICK => self.guild_kick(session_id, &body).await?,
            msg_id::GUILD_LEAVE => self.guild_leave(session_id, &body).await?,
            msg_id::GUILD_INVITE => self.guild_invite(session_id, &body).await?,
            msg_id::GUILD_INVITE_ACK => self.guild_invite_ack(session_id, &body).await?,
            msg_id::ALLOCATE_ATTR_POINT => self.allocate_stats(session_id, &body).await?,
            msg_id::RESET_ATTR_POINT => self.reset_stats(session_id, &body).await?,
            msg_id::CHANGE_STAT_PLAN => self.change_stat_plan(session_id, &body).await?,
            msg_id::RENAME_STAT_PLAN => self.rename_stat_plan(session_id, &body).await?,
            msg_id::TRANSFORM_JOB => self.transform_job(session_id, &body).await?,
            msg_id::CARD_LEVEL_UP => self.card_level_up(session_id, &body).await?,
            msg_id::CARD_STAR_UP => self.card_star_up(session_id, &body).await?,
            msg_id::CLAIM_MAIL => self.claim_mail(session_id, &body).await?,
            msg_id::MVP_BRIEF_INFO => self.mvp_brief_info(session_id, &body).await?,
            msg_id::MVP_AWARD_NUM => self.mvp_award_num(session_id, &body).await?,
            msg_id::SEASON_TALENT_UPGRADE => self.talent_upgrade(session_id, &body).await?,
            msg_id::SEASON_TALENT_SET_PLAN => self.talent_set_plan(session_id, &body).await?,
            msg_id::SEASON_TALENT_RENAME_PLAN => self.talent_rename_plan(session_id, &body).await?,
            msg_id::GET_ACTIVITY_LIST => self.activity_list(session_id).await?,
            msg_id::GET_ACTIVITY_REWARD => self.activity_reward(session_id, &body).await?,
            msg_id::COMMON_ACTIVITY => self.common_activity(session_id, &body).await?,
            msg_id::STAGE_REWARD_GAIN => self.stage_reward_gain(session_id, &body).await?,
            msg_id::GROWTH_CLASS_REWARD => self.growth_class_reward(session_id, &body).await?,
            msg_id::SORT_BAG => self.sort_bag(session_id, &body).await?,
            msg_id::USE_ITEM => self.use_item(session_id, &body).await?,
            msg_id::COMBINE_ITEM => self.combine_item(session_id, &body).await?,
            msg_id::DECOMPOSE_ITEM => self.decompose_item(session_id, &body).await?,
            msg_id::ITEM_LOCK_DECOMPOSE => self.lock_decompose_item(session_id, &body).await?,
            msg_id::AUTO_DECOMPOSE_SETTING => {
                self.auto_decompose_setting(session_id, &body).await?
            }
            msg_id::APPRAISE_EQUIP => self.appraise_equip(session_id, &body).await?,
            msg_id::EQUIP_OPR => self.equip_item(session_id, &body).await?,
            msg_id::STRENGTHEN_EQUIP => self.strengthen_equipment(session_id, &body).await?,
            msg_id::REFINE_EQUIP => self.refine_equipment(session_id, &body).await?,
            msg_id::CRAFT_EQUIP => self.craft_equipment(session_id, &body).await?,
            msg_id::SWITCH_EQUIP_PLAN => self.switch_equipment_plan(session_id, &body).await?,
            msg_id::CHANGE_EQUIP_PLAN_NAME => self.rename_equipment_plan(session_id, &body).await?,
            msg_id::ENCHANT_EQUIP => self.enchant_equipment(session_id, &body).await?,
            msg_id::INSERT_CARD => self.insert_card(session_id, &body).await?,
            msg_id::REMOVE_CARD => self.remove_card(session_id, &body).await?,
            msg_id::TRANSFER_CARD => self.transfer_card(session_id, &body).await?,
            msg_id::SWITCH_CARD_PLAN => self.switch_card_plan(session_id, &body).await?,
            msg_id::CHANGE_CARD_PLAN_NAME => self.rename_card_plan(session_id, &body).await?,
            msg_id::REMOVE_BUFF => self.remove_buff(session_id, &body),
            msg_id::IM_USER_SIG => self.chat_user_sig(session_id),
            msg_id::JOIN_CHAT_CHANNEL => self.chat_join(session_id, &body),
            msg_id::CHAT_TUNNEL_UP => self.chat_tunnel(session_id, &body).await,
            msg_id::VOICE_CAPABILITY => self.voice_capability(session_id, &body),
            msg_id::VOICE_UPLOAD => self.voice_upload(session_id, &body),
            msg_id::VOICE_FETCH => self.voice_fetch(session_id, &body),
            id @ (tavern::CREATE
            | tavern::ENTER
            | tavern::EXIT
            | tavern::GET
            | tavern::INVITE
            | tavern::APPLY_MIC
            | tavern::HANDLE_APPLY
            | tavern::DOWN_MIC
            | tavern::MIC_ORDER
            | tavern::MIC_TYPE
            | tavern::SET_INFO
            | tavern::GIFT
            | tavern::TRANSFER
            | tavern::FORBID
            | tavern::UNFORBID
            | tavern::KICK
            | tavern::UNKICK
            | tavern::SHUT_UP
            | tavern::UNSHUT_UP
            | tavern::MUTE
            | tavern::INVITE_RESPONSE) => tavern::request(self, session_id, id, &body).await,
            id @ (adventure_group::CREATE
            | adventure_group::DELETE
            | adventure_group::HELPER_LIST
            | adventure_group::NORMAL_LIST
            | adventure_group::HELPER_APPLICANTS
            | adventure_group::HELPER_OPE
            | adventure_group::NORMAL_OPE
            | adventure_group::EDIT
            | adventure_group::MEMBER_DATA
            | adventure_group::FULL_DATA
            | adventure_group::DETAIL
            | adventure_group::CHECK_BROTHERS
            | adventure_group::START_BROTHERS
            | adventure_group::ENTER_RITUAL
            | adventure_group::SELECT_SAPLING
            | adventure_group::WATER
            | adventure_group::DECLARE
            | adventure_group::CONVENE
            | adventure_group::CONFIRM_CONVENE
            | adventure_group::COMMEMORATE
            | adventure_group::SAPLING_DATA) => {
                adventure_group::request(self, session_id, id, &body).await
            }
            msg_id::TEAM_CREATE => self.party_create(session_id, &body).await?,
            msg_id::TEAM_LEAVE => self.party_leave(session_id, &body).await?,
            msg_id::TEAM_INVITE => self.party_invite(session_id, &body).await?,
            msg_id::TEAM_INVITEE_RESP => self.party_respond(session_id, &body).await?,
            msg_id::TEAM_OPERATE => self.party_operate(session_id, &body).await?,
            msg_id::TEAM_SETFLAG => self.party_set_flag(session_id, &body).await?,
            _ => {
                debug!(
                    session_id,
                    msg_id,
                    name = self.world_data.data().message_catalog().name(msg_id),
                    len = body.len(),
                    "unhandled game message"
                );
            }
        }
        Ok(())
    }

    pub(crate) fn party_member(&self, guid: i64) -> Option<PartyMember> {
        let session_id = *self.role_owner.get(&guid)?;
        let role = self.sessions.get(&session_id)?.role.as_ref()?;
        Some(PartyMember {
            guid,
            joined: party::unix_seconds(),
            name: role.row.name.clone(),
            career: role.row.career,
            level: role.row.level,
            sex: role.row.sex,
            head_image: 0,
            guild_id: 0,
            guild_name: String::new(),
            map_id: role.row.scene_entry as i32,
        })
    }

    pub(crate) fn party_detail(
        &self,
        party: &PartyRow,
        member: &PartyMember,
    ) -> TeamMemberDetailInfo {
        let mut detail = party::detail(party, member);
        if let Some(session_id) = self.role_owner.get(&member.guid) {
            if let Some(role) = self
                .sessions
                .get(session_id)
                .and_then(|session| session.role.as_ref())
            {
                detail.name = role.row.name.clone();
                detail.job = role.row.career;
                detail.level = role.row.level;
                detail.gender = role.row.sex;
                detail.map_id = role.row.scene_entry as i32;
                detail.online_state = TeamMemberOnlineState::None as i32;
                detail.battle_info = Some(TeamMemberBattleInfo {
                    hp_percent: role.hp.min(i32::MAX as i64) as i32,
                    mp_percent: role.sp.min(i32::MAX as i64) as i32,
                    max_hp_value: property_value(&role.properties, attr::MAX_HP).max(1),
                    max_mp_value: property_value(&role.properties, attr::MAX_SP).max(1),
                    pos: Some(Vec3 {
                        x: role.pos[0],
                        y: role.pos[1],
                        z: role.pos[2],
                    }),
                    player_life_status: if role.dead {
                        EPlayerLifeStatus::Dead as i32
                    } else {
                        EPlayerLifeStatus::Alive as i32
                    },
                    ..Default::default()
                });
            }
        }
        detail
    }

    pub(crate) fn party_details(&self, party: &PartyRow) -> HashMap<i64, TeamMemberDetailInfo> {
        party
            .members
            .iter()
            .map(|member| (member.guid, self.party_detail(party, member)))
            .collect()
    }

    pub(crate) fn send_party_all(&self, session_id: u64, party: &PartyRow) {
        self.send_game(
            session_id,
            msg_id::TEAM_ALL,
            &party::all(
                party,
                self.party_details(party),
                self.parties.flags.get(&party.team_id),
            ),
        );
    }

    pub(crate) fn sync_party_identity(&mut self, guid: i64) {
        let team_id = self.parties.team_id_of(guid);
        let Some(session_id) = self.role_owner.get(&guid).copied() else {
            return;
        };
        let changed = self.sessions.get_mut(&session_id).is_some_and(|session| {
            if session.unit_team_id == team_id {
                false
            } else {
                session.unit_team_id = team_id;
                true
            }
        });
        if !changed {
            return;
        }
        let base = EntityBase {
            uuid: guid as u64,
            team_id,
            notify_type: entity_base::NotifyType::TeamInfo as i32,
            ..Default::default()
        };
        let mut viewers = Vec::new();
        if let Some(session) = self.sessions.get(&session_id) {
            if let Some(role) = &session.role {
                if let Some(members) = self.scenes.get(&role.scene) {
                    viewers.extend(members.iter().copied());
                }
            }
        }
        viewers.sort_unstable();
        viewers.dedup();
        for session_id in viewers {
            self.send_game(session_id, msg_id::ENTITY_BASE_CHANGE, &base);
        }
    }

    pub(crate) fn sync_party_roster(&mut self, party: &PartyRow) {
        for member in &party.members {
            self.sync_party_identity(member.guid);
        }
    }

    pub(crate) async fn commit_party_change(
        &mut self,
        mut change: party::PartyChange,
    ) -> Result<Option<PartyRow>, String> {
        if change.before == change.after {
            return Ok(change.after);
        }
        let expected = change.before.as_ref().map(|party| party.revision);
        let saved = self
            .stores
            .party_store
            .commit(change.team_id, change.after.clone(), expected)
            .await
            .map_err(|error| format!("party commit failed: {error}"))?;
        if let Some(party) = &saved {
            change.team_id = party.team_id;
            change.after = saved.clone();
        }
        let rift_votes = self
            .rift
            .votes
            .values()
            .filter(|vote| vote.team.team_id == change.team_id)
            .map(|vote| vote.id)
            .collect::<Vec<_>>();
        for vote_id in rift_votes {
            self.cancel_rift_vote(vote_id, crate::party::ERROR_MEMBER_LEFT, 0);
        }
        self.cleanup_party_chat(&change);
        self.parties.apply(change);
        Ok(saved)
    }

    pub(crate) fn cleanup_party_chat(&mut self, change: &party::PartyChange) {
        let Some(before) = &change.before else {
            return;
        };
        let after_members: HashSet<_> = change
            .after
            .as_ref()
            .into_iter()
            .flat_map(|party| party.members.iter().map(|member| member.guid))
            .collect();
        for member in &before.members {
            if !after_members.contains(&member.guid) {
                if let Some(session_id) = self.sessions.iter().find_map(|(session_id, session)| {
                    session
                        .role
                        .as_ref()
                        .filter(|role| role.row.id == member.guid)
                        .map(|_| *session_id)
                }) {
                    self.chat.leave_party_member(session_id, change.team_id);
                }
            }
        }
        if change.after.is_none() {
            self.chat.clear_party(change.team_id);
        }
    }

    pub(crate) async fn party_create(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let mut request = TeamCreateReq::decode(body).map_err(|_| "bad TeamCreateReq")?;
        if request.team_area_info.is_empty() {
            request.team_area_info = self.config.cluster_id.to_string();
        }
        if !valid_party_target(self.world_data.data(), request.target_id) {
            self.send_game(
                session_id,
                msg_id::TEAM_CREATE,
                &TeamCreateResp {
                    result: ERROR_PARAMETER,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        let guid = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
            .ok_or("session has no role")?;
        let Some(member) = self.party_member(guid) else {
            return Err("role is gone".into());
        };
        let mut next = self.parties.clone();
        let change = match next.create(member, &request) {
            Ok(change) => change,
            Err(code) => {
                self.send_game(
                    session_id,
                    msg_id::TEAM_CREATE,
                    &TeamCreateResp {
                        result: code,
                        ..Default::default()
                    },
                );
                return Ok(());
            }
        };
        let saved = match self.commit_party_change(change).await {
            Ok(Some(party)) => party,
            _ => {
                self.send_game(
                    session_id,
                    msg_id::TEAM_CREATE,
                    &TeamCreateResp {
                        result: ERROR_UNKNOWN,
                        ..Default::default()
                    },
                );
                return Ok(());
            }
        };
        self.send_game(
            session_id,
            msg_id::TEAM_CREATE,
            &TeamCreateResp {
                result: 0,
                team_id: saved.team_id,
                team_type: TeamType::Five as i32,
            },
        );
        self.send_game(
            session_id,
            msg_id::TEAM_NEW_MEMBER,
            &BroadCastNewMemberEnter {
                team_type: TeamType::Five as i32,
                detail_info: Some(self.party_detail(&saved, &saved.members[0])),
            },
        );
        self.send_party_all(session_id, &saved);
        self.sync_party_roster(&saved);
        Ok(())
    }

    pub(crate) async fn party_invite(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let request = InviteIntoTeamReq::decode(body).map_err(|_| "bad InviteIntoTeamReq")?;
        let actor = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
            .ok_or("session has no role")?;
        let mut next = self.parties.clone();
        let result = next.invite(
            actor,
            request.guid,
            self.role_owner.contains_key(&request.guid),
            self.clock.now_ms(),
        );
        if let Ok(change) = result {
            let party = change.after.as_ref().expect("invite keeps party").clone();
            self.parties = next;
            self.send_game(
                session_id,
                msg_id::TEAM_INVITE,
                &InviteIntoTeamResp { result: 0 },
            );
            if let Some(target) = self.role_owner.get(&request.guid) {
                self.send_game(
                    *target,
                    msg_id::TEAM_NOTIFY_INVITEE,
                    &NotifyInvitee {
                        invite_guid: actor,
                        team_total_simple_info: Some(party::simple_members(&party)),
                    },
                );
            }
        } else {
            let code = result.unwrap_err();
            self.send_game(
                session_id,
                msg_id::TEAM_INVITE,
                &InviteIntoTeamResp { result: code },
            );
        }
        Ok(())
    }

    pub(crate) async fn party_respond(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let request = InviteeResp::decode(body).map_err(|_| "bad InviteeResp")?;
        let guid = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
            .ok_or("session has no role")?;
        let Some(member) = self.party_member(guid) else {
            return Err("role is gone".into());
        };
        let mut next = self.parties.clone();
        let change = match next.respond(
            guid,
            member,
            request.team_id,
            request.is_agree,
            self.clock.now_ms(),
        ) {
            Ok(change) => change,
            Err(code) => {
                self.parties = next;
                self.send_game(
                    session_id,
                    msg_id::TEAM_INVITEE_RESP,
                    &InviteeRespResp {
                        result: code,
                        team_id: request.team_id,
                    },
                );
                return Ok(());
            }
        };
        let Some(party) = self.commit_party_change(change).await.ok().flatten() else {
            self.send_game(
                session_id,
                msg_id::TEAM_INVITEE_RESP,
                &InviteeRespResp {
                    result: ERROR_UNKNOWN,
                    team_id: request.team_id,
                },
            );
            return Ok(());
        };
        self.send_game(
            session_id,
            msg_id::TEAM_INVITEE_RESP,
            &InviteeRespResp {
                result: 0,
                team_id: party.team_id,
            },
        );
        if request.is_agree {
            let detail = self.party_detail(&party, &party.members.last().expect("joiner").clone());
            for member in &party.members {
                if let Some(target) = self.role_owner.get(&member.guid) {
                    self.send_game(
                        *target,
                        msg_id::TEAM_NEW_MEMBER,
                        &BroadCastNewMemberEnter {
                            team_type: TeamType::Five as i32,
                            detail_info: Some(detail.clone()),
                        },
                    );
                }
            }
            self.send_party_all(session_id, &party);
            self.sync_party_roster(&party);
        }
        Ok(())
    }

    pub(crate) async fn party_leave(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let request = LeaveTeamReq::decode(body).map_err(|_| "bad LeaveTeamReq")?;
        let actor = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
            .ok_or("session has no role")?;
        if request.guid != 0 && request.guid != actor {
            self.send_game(
                session_id,
                msg_id::TEAM_LEAVE,
                &LeaveTeamResp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(());
        }
        let mut next = self.parties.clone();
        let change = match next.leave(actor) {
            Ok(change) => change,
            Err(code) => {
                self.send_game(
                    session_id,
                    msg_id::TEAM_LEAVE,
                    &LeaveTeamResp { result: code },
                );
                return Ok(());
            }
        };
        let party = change.before.clone().expect("leave party");
        let leaving_name = self
            .party_member(actor)
            .map(|member| member.name)
            .unwrap_or_default();
        let remaining = change.after.clone();
        if let Err(error) = self.commit_party_change(change).await {
            warn!(%error, "party leave commit failed");
            self.send_game(
                session_id,
                msg_id::TEAM_LEAVE,
                &LeaveTeamResp {
                    result: ERROR_UNKNOWN,
                },
            );
            return Ok(());
        }
        self.send_game(session_id, msg_id::TEAM_LEAVE, &LeaveTeamResp { result: 0 });
        if let Some(remaining) = remaining {
            self.sync_party_identity(actor);
            self.sync_party_roster(&remaining);
            if remaining.leader != party.leader {
                self.publish_leader_change(&remaining, party.leader, remaining.leader);
            }
            let leave = BroadCastMemberLeave {
                team_id: remaining.team_id,
                leave_type: ELeaveType::None as i32,
                guid: actor,
                name: leaving_name,
                member_index: remaining
                    .members
                    .iter()
                    .enumerate()
                    .map(|(index, member)| (member.guid, index as i32))
                    .collect(),
            };
            for member in &remaining.members {
                if let Some(target) = self.role_owner.get(&member.guid) {
                    self.send_game(*target, msg_id::TEAM_BROADCAST_LEAVE, &leave);
                }
            }
        } else {
            self.sync_party_identity(actor);
        }
        Ok(())
    }

    pub(crate) async fn party_operate(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let request = TeamOperateReq::decode(body).map_err(|_| "bad TeamOperateReq")?;
        let actor = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
            .ok_or("session has no role")?;
        let kick = match request.oper() {
            TeamOperationType::TeamOperTypeKick => true,
            TeamOperationType::TeamOperTypeChangeLeader => false,
            _ => {
                self.send_game(
                    session_id,
                    msg_id::TEAM_OPERATE,
                    &TeamOperateResp {
                        result: ERROR_PARAMETER,
                        oper: request.oper,
                        target_guid: request.target_guid,
                    },
                );
                return Ok(());
            }
        };
        let mut next = self.parties.clone();
        let change = match next.operate(actor, request.target_guid, kick) {
            Ok(change) => change,
            Err(code) => {
                self.send_game(
                    session_id,
                    msg_id::TEAM_OPERATE,
                    &TeamOperateResp {
                        result: code,
                        oper: request.oper,
                        target_guid: request.target_guid,
                    },
                );
                return Ok(());
            }
        };
        let remaining = change.after.clone();
        let before = change.before.clone().expect("operate party");
        let target_name = self
            .party_member(request.target_guid)
            .map(|member| member.name)
            .unwrap_or_default();
        if let Err(error) = self.commit_party_change(change).await {
            warn!(%error, "party operate commit failed");
            self.send_game(
                session_id,
                msg_id::TEAM_OPERATE,
                &TeamOperateResp {
                    result: ERROR_UNKNOWN,
                    oper: request.oper,
                    target_guid: request.target_guid,
                },
            );
            return Ok(());
        }
        self.send_game(
            session_id,
            msg_id::TEAM_OPERATE,
            &TeamOperateResp {
                result: 0,
                oper: request.oper,
                target_guid: request.target_guid,
            },
        );
        if kick {
            if let Some(target) = self.role_owner.get(&request.target_guid) {
                self.send_game(
                    *target,
                    msg_id::TEAM_OPERATE_BROADCAST,
                    &TeamOperateNotify {
                        oper: request.oper,
                        target_guid: request.target_guid,
                    },
                );
            }
        }
        if let Some(party) = remaining {
            if kick {
                let leave = BroadCastMemberLeave {
                    team_id: party.team_id,
                    leave_type: ELeaveType::Kick as i32,
                    guid: request.target_guid,
                    name: target_name,
                    member_index: party
                        .members
                        .iter()
                        .enumerate()
                        .map(|(index, member)| (member.guid, index as i32))
                        .collect(),
                };
                for member in &party.members {
                    if let Some(target) = self.role_owner.get(&member.guid) {
                        self.send_game(*target, msg_id::TEAM_BROADCAST_LEAVE, &leave);
                    }
                }
            } else {
                self.publish_leader_change(&party, before.leader, request.target_guid);
            }
            self.sync_party_identity(request.target_guid);
            self.sync_party_roster(&party);
        } else {
            self.sync_party_identity(request.target_guid);
        }
        Ok(())
    }

    pub(crate) async fn party_set_flag(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let request = TeamSetFlagReq::decode(body).map_err(|_| "bad TeamSetFlagReq")?;
        let actor = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
            .ok_or("session has no role")?;
        let flag = request.flag_info.unwrap_or_default();
        if request.oper_guid != 0 && request.oper_guid != actor {
            self.send_game(
                session_id,
                msg_id::TEAM_SETFLAG,
                &TeamSetFlagResp {
                    result: ERROR_PARAMETER,
                    slot: request.slot,
                    flag_info: Some(flag),
                    oper_guid: actor,
                },
            );
            return Ok(());
        }
        let mut next = self.parties.clone();
        match next.set_flag(actor, request.slot, flag) {
            Ok(_) => {
                self.parties = next;
                let Some(party) = self.parties.team_of(actor).cloned() else {
                    return Ok(());
                };
                let response = TeamSetFlagResp {
                    result: 0,
                    slot: request.slot,
                    flag_info: Some(flag),
                    oper_guid: actor,
                };
                for member in &party.members {
                    if let Some(target) = self.role_owner.get(&member.guid) {
                        self.send_game(*target, msg_id::TEAM_SETFLAG, &response);
                    }
                }
            }
            Err(code) => {
                self.send_game(
                    session_id,
                    msg_id::TEAM_SETFLAG,
                    &TeamSetFlagResp {
                        result: code,
                        slot: request.slot,
                        flag_info: Some(flag),
                        oper_guid: actor,
                    },
                );
            }
        }
        Ok(())
    }

    pub(crate) fn publish_leader_change(&self, party: &PartyRow, previous: i64, leader: i64) {
        for member in &party.members {
            if let Some(target) = self.role_owner.get(&member.guid) {
                self.send_game(
                    *target,
                    msg_id::TEAM_OPERATE_BROADCAST,
                    &TeamOperateNotify {
                        oper: TeamOperationType::TeamOperTypeChangeLeader as i32,
                        target_guid: leader,
                    },
                );
            }
        }
        let members: Vec<&PartyMember> = party
            .members
            .iter()
            .filter(|member| member.guid == previous || member.guid == leader)
            .collect();
        let update = party::member_change(party, &members);
        for member in &party.members {
            if let Some(target) = self.role_owner.get(&member.guid) {
                self.send_game(*target, msg_id::TEAM_MEMBER_UPDATE, &update);
            }
        }
    }

    pub(crate) fn sends_pending_resync_reply(msg_id: u32) -> bool {
        matches!(
            msg_id,
            msg_id::HEARTBEAT
                | msg_id::LOGOUT
                | msg_id::PRE_SWITCH_ROLE
                | msg_id::CLIENT_ENTER_MAIN_UI
                | msg_id::API_ERROR
                | msg_id::SAVE_SETTING
                | msg_id::SCENE_LOADED
        )
    }

    pub(crate) fn send_chat_tunnel<M: Message>(&self, session_id: u64, command: u32, message: &M) {
        let frame = chat::tunnel_frame(command, 0, &message.encode_to_vec());
        self.send_game_encoded(session_id, msg_id::CHAT_TUNNEL_DOWN, &frame);
    }

    pub(crate) fn chat_user_sig(&self, session_id: u64) {
        self.send_game(
            session_id,
            msg_id::IM_USER_SIG,
            &ImsdkUserSigRsp {
                result: 0,
                user_sig: "prontera".into(),
                sdk_app_id: 20047690,
                expire_time: self.clock.now_secs().saturating_add(86_400) as i64,
            },
        );
    }

    pub(crate) fn chat_join(&mut self, session_id: u64, body: &[u8]) {
        let Ok(req) = JoinChatChannelReq::decode(body) else {
            return;
        };
        let scene = if chat::is_party_channel(&req.group_id) {
            if !self.party_chat_allowed(session_id, &req.group_id) {
                self.send_game(
                    session_id,
                    msg_id::JOIN_CHAT_CHANNEL,
                    &JoinChatChannelRsp {
                        result: NOT_IN_GUILD,
                        req: Some(req),
                    },
                );
                return;
            }
            0
        } else if let Some(scene) = chat::map_scene(&req.group_id) {
            scene
        } else if tavern::is_room_channel(&req.group_id).is_some() {
            if !tavern::room_chat_allowed(self, session_id, &req.group_id) {
                self.send_game(
                    session_id,
                    msg_id::JOIN_CHAT_CHANNEL,
                    &JoinChatChannelRsp {
                        result: 2578,
                        req: Some(req),
                    },
                );
                return;
            }
            0
        } else {
            self.send_game(
                session_id,
                msg_id::JOIN_CHAT_CHANNEL,
                &JoinChatChannelRsp {
                    result: ERROR_PARAMETER,
                    req: Some(req),
                },
            );
            return;
        };
        let Some(generation) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref().map(|role| role.scene_generation))
        else {
            return;
        };
        let allowed = chat::is_party_channel(&req.group_id)
            || (tavern::is_room_channel(&req.group_id).is_some()
                && tavern::room_chat_allowed(self, session_id, &req.group_id))
            || self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|role| {
                    role.scene == scene && role.instance_id == 0 && !role.scene_loading
                });
        if !allowed {
            self.send_game(
                session_id,
                msg_id::JOIN_CHAT_CHANNEL,
                &JoinChatChannelRsp {
                    result: ERROR_PARAMETER,
                    req: Some(req),
                },
            );
            return;
        }
        let newly_joined = self.chat.join(session_id, &req.group_id);
        let group_id = req.group_id.clone();
        self.send_game(
            session_id,
            msg_id::JOIN_CHAT_CHANNEL,
            &JoinChatChannelRsp {
                result: 0,
                req: Some(req),
            },
        );
        if newly_joined {
            for line in self.chat.replay(&group_id, scene, generation) {
                self.send_chat_tunnel(session_id, chat::NOTIFY_NEW_TEXT, &chat::push(line));
            }
        }
    }

    pub(crate) fn party_chat_allowed(&self, session_id: u64, group: &str) -> bool {
        let Some(party_id) = chat::party_id(group) else {
            // (inferred) Fail closed on malformed ids; unknown party ids are not Survivor teams here.
            return false;
        };
        self.sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .and_then(|role| self.parties.team_of(role.row.id).map(|party| party.team_id))
            .is_some_and(|role_id| role_id > 0 && role_id == party_id)
    }

    pub(crate) async fn chat_tunnel(&mut self, session_id: u64, body: &[u8]) {
        if let Some(command) = chat::legacy_voice_command(body) {
            match command {
                chat::STOP_RECORD_AND_SEND_AUDIO => self.send_chat_tunnel(
                    session_id,
                    command,
                    &chat::stop_audio_response(false, None),
                ),
                chat::PLAY_AUDIO => {
                    self.send_chat_tunnel(session_id, command, &chat::legacy_play_response())
                }
                _ => {
                    self.send_game_encoded(session_id, msg_id::CHAT_TUNNEL_DOWN, body);
                }
            }
            return;
        }
        if let Some(req) = chat::quit_request(body) {
            if chat::map_scene(&req.channel_id).is_some()
                || chat::is_party_channel(&req.channel_id)
                || tavern::is_room_channel(&req.channel_id).is_some()
            {
                self.chat.leave(session_id, &req.channel_id);
                self.send_chat_tunnel(
                    session_id,
                    chat::QUIT_CHANNEL,
                    &chat::quit_response(req.channel_id),
                );
            }
            return;
        }
        if let Some(req) = chat::history_request(body) {
            let Some(role_id) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .map(|role| role.row.id)
            else {
                return;
            };
            let mut response = chat::history_response(&req);
            let mut messages = Vec::new();
            if req.chat_type == 1 {
                if let Some(target_role) = chat::private_role(&req.target_id) {
                    if target_role != role_id {
                        let store = PrivateChatStore::new(Arc::clone(self.roles.db()));
                        let now = i64::try_from(self.clock.now_ms() / 1000).unwrap_or(i64::MAX);
                        if let Err(error) = store.purge_expired(now).await {
                            warn!(session_id, %error, "private chat expiry purge failed");
                        }
                        let limit = if req.count == 0 {
                            chat::MAX_PRIVATE_CHAT_HISTORY
                        } else {
                            req.count.min(chat::MAX_PRIVATE_CHAT_HISTORY)
                        };
                        match store.undelivered_count(role_id, target_role, now).await {
                            Ok(total) => {
                                match store
                                    .undelivered_page(role_id, target_role, now, limit.into())
                                    .await
                                {
                                    Ok(page) => {
                                        response.remain_cnt = total
                                            .saturating_sub(page.len() as i64)
                                            .min(u32::MAX as i64)
                                            as u32;
                                        messages = page;
                                    }
                                    Err(error) => {
                                        warn!(session_id, %error, "private chat history load failed");
                                        response.chat_result = false;
                                    }
                                }
                            }
                            Err(error) => {
                                warn!(session_id, %error, "private chat history count failed");
                                response.chat_result = false;
                            }
                        }
                    }
                }
            }
            self.send_chat_tunnel(session_id, chat::GET_HISTORY, &response);
            for (message_id, payload) in messages {
                let Ok(message) =
                    ro3_proto::tencent_im::TextChatMessage::decode(payload.as_slice())
                else {
                    warn!(session_id, %message_id, "discarding corrupt private chat payload");
                    continue;
                };
                self.send_chat_tunnel(session_id, chat::NOTIFY_NEW_TEXT, &chat::push(message));
                let store = PrivateChatStore::new(Arc::clone(self.roles.db()));
                if let Err(error) = store.mark_delivered(role_id, &message_id).await {
                    warn!(session_id, %message_id, %error, "private chat delivery mark failed");
                }
            }
            return;
        }
        if let Some(req) = chat::delete_history_request(body) {
            let mut response = chat::delete_history_response(&req);
            if req.chat_type == 1 {
                if let (Some(role_id), Some(target_role)) = (
                    self.sessions
                        .get(&session_id)
                        .and_then(|session| session.role.as_ref())
                        .map(|role| role.row.id),
                    chat::private_role(&req.target_id),
                ) {
                    if role_id != target_role {
                        let store = PrivateChatStore::new(Arc::clone(self.roles.db()));
                        response.chat_result = store
                            .delete_conversation(role_id, target_role)
                            .await
                            .is_ok();
                    }
                }
            }
            self.send_chat_tunnel(session_id, chat::DELETE_HISTORY, &response);
            return;
        }
        let Some(req) = chat::send_request(body) else {
            return;
        };
        let now = self.clock.now_ms();
        let sender = self.sessions.get(&session_id).and_then(|session| {
            let role = session.role.as_ref()?;
            Some((
                role.row.id,
                role.scene,
                role.scene_generation,
                role.scene_loading,
            ))
        });
        let Some((role_id, scene, generation, loading)) = sender else {
            return;
        };
        if req.chat_type == 1 {
            if self
                .chat
                .refuse(session_id, &req.content, &req.extra_param, now)
            {
                self.send_chat_tunnel(session_id, chat::SEND_TEXT, &chat::response(false, None));
                return;
            }
            let recipients = self
                .chat
                .private_recipients(session_id, role_id, &req.receive_id);
            let message = self.chat.remember_private(
                role_id as u64,
                &req.receive_id,
                req.content,
                req.extra_param,
                now,
            );
            if let Some(target_role) = chat::private_role(&req.receive_id)
                .filter(|target| *target != role_id)
                .filter(|_| recipients.len() == 1)
            {
                let store = PrivateChatStore::new(Arc::clone(self.roles.db()));
                if let Err(error) = store
                    .add(
                        message.message_id.clone(),
                        role_id,
                        target_role,
                        message.encode_to_vec(),
                        i64::try_from(message.send_time).unwrap_or(i64::MAX),
                    )
                    .await
                {
                    warn!(session_id, role_id, %error, "private chat outbox write failed");
                    self.send_chat_tunnel(
                        session_id,
                        chat::SEND_TEXT,
                        &chat::response(false, None),
                    );
                    return;
                }
            }
            self.send_chat_tunnel(
                session_id,
                chat::SEND_TEXT,
                &chat::response(true, Some(message.clone())),
            );
            let push = chat::push(message);
            for recipient in recipients {
                self.send_chat_tunnel(recipient, chat::NOTIFY_NEW_TEXT, &push);
            }
            return;
        }
        let party_channel = chat::is_party_channel(&req.receive_id);
        let room_channel = tavern::is_room_channel(&req.receive_id);
        if (party_channel && !self.party_chat_allowed(session_id, &req.receive_id))
            || (room_channel.is_some()
                && !tavern::room_chat_allowed(self, session_id, &req.receive_id))
        {
            self.send_chat_tunnel(session_id, chat::SEND_TEXT, &chat::response(false, None));
            return;
        }
        if req.chat_type != 2
            || (!party_channel
                && room_channel.is_none()
                && chat::map_scene(&req.receive_id) != Some(scene))
            || (!party_channel && loading)
            || !self.chat.joined(session_id, &req.receive_id)
            || self
                .chat
                .refuse(session_id, &req.content, &req.extra_param, now)
        {
            self.send_chat_tunnel(session_id, chat::SEND_TEXT, &chat::response(false, None));
            return;
        }
        let members = self
            .sessions
            .iter()
            .filter_map(|(id, session)| {
                let role = session.role.as_ref()?;
                Some((
                    *id,
                    chat::Member {
                        scene: role.scene,
                        generation: role.scene_generation,
                        loading: role.scene_loading,
                    },
                ))
            })
            .collect();
        let recipients = if party_channel {
            self.chat.party_recipients(&req.receive_id, |session| {
                self.party_chat_allowed(session, &req.receive_id)
            })
        } else if let Some(guid) = room_channel {
            let recipients = self.chat.party_recipients(&req.receive_id, |session| {
                tavern::room_chat_allowed(self, session, &req.receive_id)
            });
            if !self
                .tavern
                .may_speak(role_id, guid, self.clock.now_secs() as i64)
            {
                self.send_chat_tunnel(session_id, chat::SEND_TEXT, &chat::response(false, None));
                return;
            }
            recipients
        } else {
            self.chat
                .recipients(&req.receive_id, scene, generation, &members)
        };
        let message = self.chat.remember(
            role_id as u64,
            &req.receive_id,
            scene,
            generation,
            req.content,
            req.extra_param,
            now,
        );
        self.send_chat_tunnel(
            session_id,
            chat::SEND_TEXT,
            &chat::response(true, Some(message.clone())),
        );
        let push = chat::push(message);
        for recipient in recipients {
            self.send_chat_tunnel(recipient, chat::NOTIFY_NEW_TEXT, &push);
        }
    }

    pub(crate) fn voice_capability(&mut self, session_id: u64, body: &[u8]) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        if !chat::capability_request(body) {
            return;
        }
        let response = chat::capability_answer(role_id);
        self.send_game_encoded(session_id, msg_id::VOICE_CAPABILITY, &response);
    }

    pub(crate) fn voice_upload(&mut self, session_id: u64, body: &[u8]) {
        let Some(sender) = self.sessions.get(&session_id).and_then(|session| {
            let role = session.role.as_ref()?;
            Some((
                session.account.clone(),
                role.row.id,
                role.scene,
                role.scene_generation,
                role.scene_loading,
            ))
        }) else {
            return;
        };
        let Some(upload) = chat::parse_voice_upload(body) else {
            self.refuse_voice(session_id);
            return;
        };
        let members = self
            .sessions
            .iter()
            .filter_map(|(id, session)| {
                let role = session.role.as_ref()?;
                Some((
                    *id,
                    chat::Member {
                        scene: role.scene,
                        generation: role.scene_generation,
                        loading: role.scene_loading,
                    },
                ))
            })
            .collect();
        let Some(recipients) = self.chat.recipients_for(
            session_id,
            &upload.receive_id,
            upload.chat_type,
            |session| self.party_chat_allowed(session, &upload.receive_id),
            chat::VoiceRecipientContext {
                role_id: sender.1,
                scene: sender.2,
                generation: sender.3,
                loading: sender.4,
                members: &members,
            },
        ) else {
            self.refuse_voice(session_id);
            return;
        };
        if let Some(guid) = tavern::is_room_channel(&upload.receive_id) {
            if !self
                .tavern
                .may_speak(sender.1, guid, self.clock.now_secs() as i64)
            {
                self.refuse_voice(session_id);
                return;
            }
        }
        let listener_roles = recipients
            .iter()
            .filter_map(|session| {
                self.sessions
                    .get(session)
                    .and_then(|session| session.role.as_ref())
                    .map(|role| role.row.id)
            })
            .collect();
        let now = self.clock.now_ms();
        if self.chat.refuse(session_id, "", &upload.extra, now) {
            self.refuse_voice(session_id);
            return;
        }
        let id = self
            .chat
            .store_voice(&sender.0, listener_roles, upload.clip, now);
        let message = self.chat.voice_message(
            sender.1 as u64,
            &upload.receive_id,
            id,
            upload.extra,
            upload.duration,
            now,
        );
        self.send_chat_tunnel(
            session_id,
            chat::STOP_RECORD_AND_SEND_AUDIO,
            &chat::stop_audio_response(true, Some(message.clone())),
        );
        let push = chat::push_audio(message);
        for recipient in recipients {
            self.send_chat_tunnel(recipient, chat::NOTIFY_NEW_AUDIO, &push);
        }
    }

    pub(crate) fn refuse_voice(&mut self, session_id: u64) {
        self.send_chat_tunnel(
            session_id,
            chat::STOP_RECORD_AND_SEND_AUDIO,
            &chat::stop_audio_response(false, None),
        );
    }

    pub(crate) fn voice_fetch(&mut self, session_id: u64, body: &[u8]) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        let Some(id) = chat::parse_voice_fetch(body) else {
            return;
        };
        let now = self.clock.now_ms();
        if !self.chat.voice_fetch_allowed(session_id, now) {
            self.send_game_encoded(
                session_id,
                msg_id::VOICE_FETCH,
                &chat::fetch_answer(chat::FETCH_BUSY, id, None),
            );
            return;
        }
        self.chat.expire_voice(now);
        let (status, clip) = self.chat.voice_clip(id, role_id, now);
        self.send_game_encoded(
            session_id,
            msg_id::VOICE_FETCH,
            &chat::fetch_answer(status, id, clip),
        );
    }

    pub(crate) fn send_game<M: Message>(&self, session_id: u64, msg_id: u32, message: &M) -> bool {
        self.send_game_encoded(session_id, msg_id, &message.encode_to_vec())
    }

    /// Sends an already encoded protobuf body through the same reconnect and
    /// transport policy as ordinary game messages (chat tunnels use raw frames).
    pub(crate) fn send_game_encoded(&self, session_id: u64, msg_id: u32, body: &[u8]) -> bool {
        let Some(session) = self.sessions.get(&session_id) else {
            return false;
        };
        let mut parameters = Vec::with_capacity(4 + body.len());
        parameters.extend_from_slice(&msg_id.to_le_bytes());
        parameters.extend_from_slice(body);
        let envelope = EntityMessage {
            parameters,
            ..Default::default()
        };
        let envelope = envelope.encode_to_vec();
        let live_transport =
            session.channel.is_open() && self.live_transports.contains(&session_id);
        if !live_transport || (session.self_pending && !Self::sends_pending_resync_reply(msg_id)) {
            if session.role.is_some() && DeferredGame::accepts(msg_id) {
                session.deferred.borrow_mut().push(msg_id, envelope);
            }
            return false;
        }
        session.channel.send(2, envelope);
        true
    }
}

pub(crate) fn valid_party_target(data: &ro3_data::GameData, target: i64) -> bool {
    if matches!(target, 0 | 1000 | 1001) {
        return true;
    }
    if target < 0 {
        return false;
    }
    let kind = target >> 32;
    let id = target & 0xffff_ffff;
    if matches!(kind, 2 | 3) {
        return true;
    }
    if !(0..=1).contains(&kind) || id == 0 {
        return false;
    }
    data.row("TeamTargetConfig", id)
        .is_some_and(|row| ro3_data::int(row, "_iIsRaidTarget") != 1)
}
