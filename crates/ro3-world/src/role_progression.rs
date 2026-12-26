//! Shop purchases, power/sync publishing, skill/stat plans, jobs, cards, activities, and mail.

use super::*;

impl LoopState {
    /// 5024 full sync, before the buy reply and alongside the committed bag state.
    pub(crate) fn send_shop_sync(&mut self, session_id: u64) {
        let version = self.next_sync_version(session_id, msg_id::SHOP_SYNC);
        let data = self.world_data.data().clone();
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let increment = shop::sync_at(
            &data,
            &role.shop,
            self.clock.now_secs(),
            self.config.utc_offset_seconds,
            version,
        );
        self.send_game(session_id, msg_id::SHOP_SYNC, &increment);
    }

    /// 82332: authoritative price, detached validation, then one durable commit.
    pub(crate) async fn buy_commodity(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = BuyCommodityReq::decode(body).map_err(|_| "bad BuyCommodityReq")?;
        let outcome = self.stage_purchase(session_id, req.commodity_id, req.count);
        let outcome = self
            .commit_purchase(session_id, req.commodity_id, req.count, outcome)
            .await;
        let success = outcome.committed();
        let response = shop::single_response(&req, &outcome);
        if success {
            self.send_shop_sync(session_id);
            self.send_items_sync(session_id).await;
        }
        self.send_game(session_id, msg_id::BUY_COMMODITY, &response);
        Ok(())
    }

    /// 82340: each line has its own transaction, as in upstream; partial success syncs.
    pub(crate) async fn batch_buy_commodity(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = BatchBuyCommodityReq::decode(body).map_err(|_| "bad BatchBuyCommodityReq")?;
        let mut outcomes = Vec::with_capacity(req.items.len());
        let mut succeeded = false;
        for item in &req.items {
            let staged = self.stage_purchase(session_id, item.commodity_id, item.count);
            let outcome = self
                .commit_purchase(session_id, item.commodity_id, item.count, staged)
                .await;
            succeeded |= outcome.committed();
            outcomes.push(outcome);
        }
        let response = shop::batch_response(&req, &outcomes);
        if succeeded {
            self.send_shop_sync(session_id);
            self.send_items_sync(session_id).await;
        }
        self.send_game(session_id, msg_id::BATCH_BUY_COMMODITY, &response);
        Ok(())
    }

    pub(crate) fn stage_purchase(
        &self,
        session_id: u64,
        commodity_id: i32,
        count: i32,
    ) -> shop::PurchaseOutcome {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return shop::PurchaseOutcome {
                result: ERROR_FEATURE_UNAVAILABLE,
                price: 0,
                buy_times: 0,
                items: Vec::new(),
                currency: Vec::new(),
                shop: shop::ShopState::default(),
            };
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
        shop::purchase_at(
            data,
            &role.items,
            &role.currency,
            &role.shop,
            commodity_id,
            count,
            self.clock.now_secs(),
            self.config.utc_offset_seconds,
            &gates,
        )
    }

    pub(crate) fn purchase_receipt(
        role: &RoleInWorld,
        commodity_id: i32,
        count: i32,
        prior_count: i32,
        outcome: &shop::PurchaseOutcome,
    ) -> ro3_db::EconomyCommit {
        use sha2::{Digest, Sha256};
        let now = now_ms();
        let source_key = format!("shop:{}:{commodity_id}:{prior_count}:{now}", role.row.id);
        let request = format!("{commodity_id}:{count}");
        let intent = serde_json::json!({
            "commodity_id": commodity_id,
            "count": count,
            "prior_count": prior_count,
        });
        let result = serde_json::json!({
            "result": outcome.result,
            "buy_times": outcome.buy_times,
            "items": outcome.items.len(),
            "currency": outcome.currency.len(),
        });
        ro3_db::EconomyCommit {
            operation_id: source_key.clone(),
            actor_account: role.row.account.clone(),
            actor_role: role.row.id,
            command_kind: "cd13a/npc-shop-buy".into(),
            request_fingerprint: hex::encode(Sha256::digest(request.as_bytes())),
            source_key,
            intent_hash: hex::encode(Sha256::digest(
                serde_json::to_vec(&intent).unwrap_or_default(),
            )),
            intent_payload: serde_json::to_vec(&intent).unwrap_or_default(),
            outcome: serde_json::to_vec(&result).unwrap_or_default(),
            child_receipts: Vec::new(),
            before_revisions: serde_json::json!(["shop", "bag", "currency"]).to_string(),
            after_revisions: serde_json::json!(["shop", "bag", "currency"]).to_string(),
            leg_count: 3,
            effective_utc_ms: now as i64,
        }
    }

    pub(crate) async fn commit_purchase(
        &mut self,
        session_id: u64,
        commodity_id: i32,
        count: i32,
        mut outcome: shop::PurchaseOutcome,
    ) -> shop::PurchaseOutcome {
        if !outcome.committed() {
            return outcome;
        }
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            outcome.result = ERROR_FEATURE_UNAVAILABLE;
            return outcome;
        };
        let role_id = role.row.id;
        let prior_count = shop::current_bought_at(
            self.world_data.data(),
            &role.shop,
            commodity_id,
            self.clock.now_secs(),
            self.config.utc_offset_seconds,
        );
        let blob = match serde_json::to_vec(&outcome.shop) {
            Ok(blob) => blob,
            Err(_) => {
                outcome.result = ERROR_UNKNOWN;
                outcome.buy_times = prior_count;
                return outcome;
            }
        };
        let receipt = Self::purchase_receipt(role, commodity_id, count, prior_count, &outcome);
        if let Err(error) = self
            .roles
            .save_purchase_with_receipt(
                role_id,
                outcome.items.clone(),
                outcome.currency.clone(),
                blob,
                receipt,
            )
            .await
        {
            warn!(role = role_id, commodity = commodity_id, count, %error, "shop purchase save failed");
            outcome.result = ERROR_UNKNOWN;
            outcome.buy_times = prior_count;
            return outcome;
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.items = outcome.items.clone();
            role.currency = outcome.currency.clone();
            role.shop = outcome.shop.clone();
        }
        outcome
    }

    pub(crate) fn role_function_open(&self, role: &RoleInWorld, id: i64) -> bool {
        function_open(
            &FunctionContext {
                data: self.world_data.data(),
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
    }

    /// Compute and publish the ported power terms. The record commits before 31502/31503/5066;
    /// a failed write leaves both the live snapshot and the client unchanged.
    pub(crate) async fn publish_power(&mut self, session_id: u64, always: bool) {
        let data = self.world_data.data().clone();
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let mut next = compute_power(
            &data,
            &role.row,
            &role.items,
            &role.equip_levels,
            &role.growth,
            self.role_function_open(role, 71),
        );
        if power_total(&next.current) <= power_total(&role.power.history) {
            next.history = role.power.history;
        }
        if !always
            && next.current == role.power.current
            && next.history == role.power.history
            && next.package == role.power.package
        {
            return;
        }
        let record_changed =
            next.current != role.power.current || next.history != role.power.history;
        let role_id = role.row.id;
        if record_changed {
            if let Err(error) = self
                .roles
                .save_power_record(role_id, encode_power_record(&next))
                .await
            {
                warn!(role = role_id, %error, "power record save failed");
                return;
            }
        }
        let change = PowerUnit {
            normal_power: next
                .current
                .normal_power
                .saturating_sub(role.power.current.normal_power),
            season_power: next
                .current
                .season_power
                .saturating_sub(role.power.current.season_power),
        };
        let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        else {
            return;
        };
        role.power = next.clone();
        self.send_game(
            session_id,
            msg_id::POWER_CHANGE,
            &PlayerChangePowerNtf {
                cur_power: Some(next.current),
                change_power: Some(change),
                max_history_power: Some(next.history),
                power_package: Some(next.package),
            },
        );
        self.send_game(
            session_id,
            msg_id::POWER_PACKAGE,
            &PlayerPowerPackageNtf {
                power_package: Some(next.package),
            },
        );
        self.send_base_info_sync(session_id);
    }

    /// 5056: the functions open for this role, as a full `FunctionOpenInfoIncrement`.
    pub(crate) fn send_function_sync(&mut self, session_id: u64) {
        let version = self.next_sync_version(session_id, msg_id::FUNCTION_OPEN);
        let data = self.world_data.data().clone();
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let task_book = function_task_book(role.task_book.as_ref().map(|(book, _)| book));
        let info = function_increment(
            &FunctionContext {
                data: &data,
                role: &role.row,
                items: &role.items,
                currency: &role.currency,
                task_book,
                server_start_secs: self.config.server_open_time_secs,
                now_secs: self.clock.now_secs(),
            },
            version,
        );
        self.send_game(session_id, msg_id::FUNCTION_OPEN, &info);
    }

    /// 5009: every bag pack as a full `DBItemsInfoIncrement` (`CharacterService.BuildItems`).
    /// Deleted instances are pruned from every saved equipment plan before publication.
    pub(crate) async fn send_items_sync(&mut self, session_id: u64) {
        self.flush_guild_currency_deposit(session_id).await;
        let version = self.next_sync_version(session_id, msg_id::ITEMS);
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let mut levels = role.equip_levels.clone();
        let mut pruned = false;
        if prune_equipment_plans(&mut levels, &role.items) {
            let blob = serde_json::to_vec(&levels).expect("equipment plans serialize");
            if let Err(error) = self.roles.save_equip_plans(role.row.id, blob).await {
                warn!(role = role.row.id, %error, "equipment plan prune save failed");
            } else if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                role.equip_levels = levels;
                pruned = true;
            }
        }
        if !self.sessions.contains_key(&session_id) {
            return;
        }
        self.send_items_snapshot(session_id, version);
        if pruned {
            self.send_equip_sync(session_id);
        }
        self.send_function_sync(session_id);
        self.request_task_settle(session_id);
    }

    pub(crate) fn send_items_snapshot(&mut self, session_id: u64, version: i64) {
        let data = self.world_data.data().clone();
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let use_times = item_use::projection(
            &data,
            &role.item_use_times,
            self.clock.now_secs() as i64,
            self.config.utc_offset_seconds,
        );
        let info = items_increment_with_use_times(
            &data,
            &role.items,
            &role.currency,
            &role.auto_decompose,
            &use_times,
            version,
        );
        self.send_game(session_id, msg_id::ITEMS, &info);
    }

    /// 5007: every worn item and every saved plan's grid map/power as a full
    /// `DBEquipInfoIncrement` (`CharacterService.BuildEquip`).
    pub(crate) fn send_equip_sync(&mut self, session_id: u64) {
        let version = self.next_sync_version(session_id, msg_id::EQUIP_INFO);
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let current_plan = role.equip_levels.current_equip_plan;
        let info = equip_increment(
            self.world_data.data(),
            &role.items,
            &role.equip_levels,
            current_plan,
            version,
        );
        self.send_game(session_id, msg_id::EQUIP_INFO, &info);
    }

    /// 5066: level, EXP and job level as a full `RoleBaseInfoIncrement`.
    /// Full 5026 snapshot; plan power is recomputed from the live/current and saved layouts.
    pub(crate) fn send_card_plan_sync(&mut self, session_id: u64) {
        let version = self.next_sync_version(session_id, msg_id::STORAGE_HOLE_SYNC);
        let data = self.world_data.data().clone();
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let sync = cards::plans::snapshot(&data, &role.items, &role.card_plans, version);
        self.send_game(session_id, msg_id::STORAGE_HOLE_SYNC, &sync);
    }

    pub(crate) fn send_base_info_sync(&mut self, session_id: u64) {
        let version = self.next_sync_version(session_id, msg_id::ROLE_BASE_INFO);
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let info = role_base_info_increment(&role.row, &role.power, version);
        self.send_game(session_id, msg_id::ROLE_BASE_INFO, &info);
        self.send_function_sync(session_id);
    }

    /// 5067: every stat plan and the point budget as a full `BaseAttrInfoIncrement`.
    pub(crate) fn send_stat_plan_sync(&mut self, session_id: u64) {
        let version = self.next_sync_version(session_id, msg_id::BASE_ATTR);
        let data = self.world_data.data().clone();
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let total = data.total_stat_points(role.row.level, role.row.bonus_points);
        let info = base_attr_increment(&data, total, &role.stat_plans, version);
        self.send_game(session_id, msg_id::BASE_ATTR, &info);
    }

    pub(crate) fn send_skill_sync(&mut self, session_id: u64) {
        let version = self.next_sync_version(session_id, msg_id::SKILL_DATA_SYNC);
        let Some((row, skills, granted)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                let granted =
                    cards::skill_grants(self.world_data.data(), role.row.career, &role.items);
                (role.row.clone(), role.skills.clone(), granted)
            })
        else {
            return;
        };
        let shown = skills::shown(&self.skill_index, &row, &skills, &granted);
        self.send_game(
            session_id,
            msg_id::SKILL_DATA_SYNC,
            &skills::full_increment(&shown, version),
        );
    }

    pub(crate) async fn commit_skills(
        &mut self,
        session_id: u64,
        next: DbSkillData,
    ) -> Result<(), String> {
        let Some((role_id, expected)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| (role.row.id, role.skills_raw.clone()))
        else {
            return Ok(());
        };
        let bytes = next.encode_to_vec();
        self.roles
            .save_skill_info(role_id, expected, bytes.clone())
            .await
            .map_err(|error| error.to_string())?;
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.skills = next;
            role.skills_raw = Some(bytes);
        }
        self.request_task_settle(session_id);
        self.send_skill_sync(session_id);
        Ok(())
    }

    pub(crate) fn skill_api_error(&self, session_id: u64, origin: u32, code: i32) {
        self.send_game(
            session_id,
            msg_id::API_ERROR,
            &ApiErrorMsg {
                error_code: i64::from(code),
                origin_msg_id: i64::from(origin),
                ..Default::default()
            },
        );
    }

    pub(crate) async fn skill_plan_update(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        use ro3_proto::romsg::{SkillGrowthSkillPlanUpdateReq, SkillGrowthSkillPlanUpdateResp};
        let Ok(req) = SkillGrowthSkillPlanUpdateReq::decode(body) else {
            self.skill_api_error(session_id, msg_id::SKILL_PLAN_UPDATE, ERROR_PARAMETER);
            return Ok(());
        };
        let Some((row, current)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| (role.row.clone(), role.skills.clone()))
        else {
            return Ok(());
        };
        let mut next = current;
        let result = skills::update_plan(&self.skill_index, &row, &mut next, &req);
        if result == 0 {
            if let Err(error) = self.commit_skills(session_id, next).await {
                warn!(%error, "skill plan commit failed");
                self.skill_api_error(session_id, msg_id::SKILL_PLAN_UPDATE, ERROR_UNKNOWN);
                return Ok(());
            }
        }
        self.send_game(
            session_id,
            msg_id::SKILL_PLAN_UPDATE,
            &SkillGrowthSkillPlanUpdateResp { result },
        );
        Ok(())
    }

    pub(crate) async fn skill_load(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        use ro3_proto::romsg::SkillLoadReq;
        let Ok(req) = SkillLoadReq::decode(body) else {
            self.skill_api_error(session_id, msg_id::SKILL_LOAD, ERROR_PARAMETER);
            return Ok(());
        };
        let Some((row, current, granted)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                let granted =
                    cards::skill_grants(self.world_data.data(), role.row.career, &role.items);
                (role.row.clone(), role.skills.clone(), granted)
            })
        else {
            return Ok(());
        };
        let mut next = current;
        let response = skills::load_skill(&self.skill_index, &row, &mut next, &granted, &req);
        if response.result == 0 {
            if let Err(error) = self.commit_skills(session_id, next).await {
                warn!(%error, "skill bar commit failed");
                self.skill_api_error(session_id, msg_id::SKILL_LOAD, ERROR_UNKNOWN);
                return Ok(());
            }
        }
        self.send_game(session_id, msg_id::SKILL_LOAD, &response);
        Ok(())
    }

    pub(crate) async fn skill_switch_plan(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        use ro3_proto::romsg::SwitchPlanReq;
        let Ok(req) = SwitchPlanReq::decode(body) else {
            self.skill_api_error(session_id, msg_id::SKILL_SWITCH_PLAN, ERROR_PARAMETER);
            return Ok(());
        };
        let Some((row, current, granted)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                let granted =
                    cards::skill_grants(self.world_data.data(), role.row.career, &role.items);
                (role.row.clone(), role.skills.clone(), granted)
            })
        else {
            return Ok(());
        };
        let mut next = current;
        let response = skills::switch_plan(&mut next, &req, &self.skill_index, &row, &granted);
        if response.result == 0 {
            if let Err(error) = self.commit_skills(session_id, next).await {
                warn!(%error, "skill plan switch failed");
                self.skill_api_error(session_id, msg_id::SKILL_SWITCH_PLAN, ERROR_UNKNOWN);
                return Ok(());
            }
        }
        self.send_game(session_id, msg_id::SKILL_SWITCH_PLAN, &response);
        Ok(())
    }

    pub(crate) async fn skill_reset_plan(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        use ro3_proto::romsg::SkillResetReq;
        let Ok(req) = SkillResetReq::decode(body) else {
            self.skill_api_error(session_id, msg_id::SKILL_RESET_PLAN, ERROR_PARAMETER);
            return Ok(());
        };
        let Some((row, current, granted)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                let granted =
                    cards::skill_grants(self.world_data.data(), role.row.career, &role.items);
                (role.row.clone(), role.skills.clone(), granted)
            })
        else {
            return Ok(());
        };
        let mut next = current;
        let response = skills::reset_plan(&self.skill_index, &row, &mut next, &granted, &req);
        if response.result == 0 {
            if let Err(error) = self.commit_skills(session_id, next).await {
                warn!(%error, "skill plan reset failed");
                self.skill_api_error(session_id, msg_id::SKILL_RESET_PLAN, ERROR_UNKNOWN);
                return Ok(());
            }
        }
        self.send_game(session_id, msg_id::SKILL_RESET_PLAN, &response);
        Ok(())
    }

    pub(crate) async fn skill_rename_plan(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        use ro3_proto::romsg::SkillPlanChangeNameReq;
        let Ok(req) = SkillPlanChangeNameReq::decode(body) else {
            self.skill_api_error(session_id, msg_id::SKILL_RENAME_PLAN, ERROR_PARAMETER);
            return Ok(());
        };
        let Some(current) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.skills.clone())
        else {
            return Ok(());
        };
        let mut next = current;
        let response = skills::rename_plan(&mut next, &req);
        if response.result == 0 {
            if let Err(error) = self.commit_skills(session_id, next).await {
                warn!(%error, "skill plan rename failed");
                self.skill_api_error(session_id, msg_id::SKILL_RENAME_PLAN, ERROR_UNKNOWN);
                return Ok(());
            }
        }
        self.send_game(session_id, msg_id::SKILL_RENAME_PLAN, &response);
        Ok(())
    }

    pub(crate) async fn skill_queue_update(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        use ro3_proto::romsg::SkillQueueUpdateReq;
        let Ok(req) = SkillQueueUpdateReq::decode(body) else {
            self.skill_api_error(session_id, msg_id::SKILL_QUEUE_UPDATE, ERROR_PARAMETER);
            return Ok(());
        };
        let Some(current) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.skills.clone())
        else {
            return Ok(());
        };
        let mut next = current;
        let response = skills::queue_update(&mut next, &req);
        if response.result == 0 {
            if let Err(error) = self.commit_skills(session_id, next).await {
                warn!(%error, "skill queue update failed");
                self.skill_api_error(session_id, msg_id::SKILL_QUEUE_UPDATE, ERROR_UNKNOWN);
                return Ok(());
            }
        }
        self.send_game(session_id, msg_id::SKILL_QUEUE_UPDATE, &response);
        Ok(())
    }

    pub(crate) async fn skill_switch_genre(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        use ro3_proto::romsg::SkillSwitchGenreReq;
        let Ok(req) = SkillSwitchGenreReq::decode(body) else {
            self.skill_api_error(session_id, msg_id::SKILL_SWITCH_GENRE, ERROR_PARAMETER);
            return Ok(());
        };
        let response = skills::switch_genre(&mut DbSkillData::default(), &req);
        self.send_game(session_id, msg_id::SKILL_SWITCH_GENRE, &response);
        Ok(())
    }

    pub(crate) async fn resync_asset_dataset(&mut self, session_id: u64, dataset: u32) -> bool {
        match dataset {
            msg_id::ROLE_BASE_INFO => {
                self.send_base_info_sync(session_id);
                true
            }
            msg_id::FUNCTION_OPEN => {
                self.send_function_sync(session_id);
                true
            }
            msg_id::SKILL_DATA_SYNC => {
                self.send_skill_sync(session_id);
                true
            }
            msg_id::ITEMS => {
                self.send_items_sync(session_id).await;
                true
            }
            msg_id::STORAGE_HOLE_SYNC => {
                self.send_card_plan_sync(session_id);
                true
            }
            msg_id::EQUIP_INFO => {
                self.send_equip_sync(session_id);
                true
            }
            msg_id::SHOP_SYNC => {
                self.send_shop_sync(session_id);
                true
            }
            msg_id::BASE_ATTR => {
                self.send_stat_plan_sync(session_id);
                true
            }
            tasks::TASK_INFO_SYNC => {
                self.tasks_login_sync(session_id).await;
                true
            }
            msg_id::DAILY_ACTIVITY_SYNC | msg_id::STAGE_REWARD_SYNC | msg_id::GROWTH_CLASS_SYNC => {
                self.send_progression_activity_sync(session_id);
                true
            }
            msg_id::SEASON_TALENT_SYNC => {
                self.send_talent_sync(session_id);
                true
            }
            msg_id::DUNGEON_SYNC => {
                self.send_dungeon_sync(session_id).await;
                true
            }
            msg_id::GUILD_SYNC => {
                self.send_guild_sync(session_id).await;
                true
            }
            5063 => {
                let Some(role_id) = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                    .map(|role| role.row.id)
                else {
                    return false;
                };
                self.sync_auction_personal(role_id).await.is_ok()
            }
            msg_id::NEW_ACTIVITY_SYNC => {
                self.send_new_activity_sync(session_id);
                true
            }
            territory_season::GLORY_SYNC_MESSAGE => self.sync_glory(session_id).await,
            msg_id::AUTO_SYNC_SETTINGS => {
                let Some(settings) = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.settings.clone())
                else {
                    return false;
                };
                self.send_game(
                    session_id,
                    msg_id::AUTO_SYNC_SETTINGS,
                    &settings_sync(&settings),
                );
                true
            }
            wild_afk::SYNC => {
                self.send_wild_afk_sync(session_id, true);
                true
            }
            tavern::SYNC => {
                tavern::sync(self, session_id);
                true
            }
            adventure_group::RELATION_SYNC => {
                let role_id = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                    .map(|role| role.row.id);
                let group = role_id
                    .and_then(|role| self.adventure_groups.group_of.get(&role))
                    .and_then(|id| self.adventure_groups.groups.get(id));
                adventure_group::sync(self, session_id, group);
                true
            }
            life_jobs::RESTRICT_SYNC => {
                self.send_life_sync(session_id);
                true
            }
            life_forge::SYNC => {
                self.send_life_job_sync(session_id);
                true
            }
            5038 => {
                self.send_timed_battle_sync(session_id, false);
                true
            }
            casual_battle::PROFILE_SYNC => {
                self.send_casual_profile_sync(session_id);
                true
            }
            _ => false,
        }
    }

    /// 1023: replay every materialized dataset in the requested asset categories before replying.
    pub(crate) async fn player_assets(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = PlayerAssetReq::decode(body).map_err(|_| "bad PlayerAssetReq")?;
        let mut response = PlayerAssetResp::default();
        let mut emitted = HashSet::new();
        let mut progression_sent = false;
        for asset_type in assets::requested(&req.asset_type) {
            let mut present = false;
            for dataset in assets::datasets(asset_type) {
                if !emitted.insert(*dataset) {
                    continue;
                }
                if matches!(
                    *dataset,
                    msg_id::DAILY_ACTIVITY_SYNC
                        | msg_id::STAGE_REWARD_SYNC
                        | msg_id::GROWTH_CLASS_SYNC
                ) {
                    if progression_sent {
                        present = true;
                        continue;
                    }
                    progression_sent = true;
                }
                if self.resync_asset_dataset(session_id, *dataset).await {
                    present = true;
                }
            }
            if present {
                response.asset_type.push(asset_type);
            }
        }
        self.send_game(session_id, msg_id::PLAYER_ASSET, &response);
        Ok(())
    }

    /// 31176: validate and commit a direct-parent job transform. The reply precedes the
    /// base/model/stat publications so the client can play its model-change effect.
    pub(crate) async fn transform_job(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let Ok(req) = PlayerTransformJobReq::decode(body) else {
            return Ok(());
        };
        let Some((role_id, current_career, sex, level, job_level)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                (
                    role.row.id,
                    role.row.career,
                    role.row.sex,
                    role.row.level,
                    role.row.job_level,
                )
            })
        else {
            return Ok(());
        };
        let planned = jobs::plan(
            self.world_data.data(),
            current_career,
            req.job_id,
            sex,
            level,
            job_level,
        );
        let next_job_level = match planned {
            Ok(plan) => plan.job_level,
            Err(result) => {
                self.send_game(
                    session_id,
                    msg_id::TRANSFORM_JOB,
                    &PlayerTransformJobResp {
                        result,
                        job_id: req.job_id,
                    },
                );
                return Ok(());
            }
        };
        if let Err(error) = self
            .roles
            .save_job(role_id, req.job_id, next_job_level, 0)
            .await
        {
            warn!(role = role_id, %error, "job transform save failed");
            self.send_game(
                session_id,
                msg_id::TRANSFORM_JOB,
                &PlayerTransformJobResp {
                    result: ERROR_UNKNOWN,
                    job_id: req.job_id,
                },
            );
            return Ok(());
        }
        let (scene, dead) = {
            let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            else {
                return Ok(());
            };
            role.row.career = req.job_id;
            role.row.job_level = next_job_level;
            role.row.job_exp = 0;
            (role.scene, role.dead)
        };
        self.send_game(
            session_id,
            msg_id::TRANSFORM_JOB,
            &PlayerTransformJobResp {
                result: 0,
                job_id: req.job_id,
            },
        );
        self.rebuild_player_properties(session_id);
        self.request_task_settle(session_id);
        self.send_base_info_sync(session_id);
        let skill_update = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                let granted =
                    cards::skill_grants(self.world_data.data(), role.row.career, &role.items);
                let mut next = role.skills.clone();
                let changed = skills::normalize(&self.skill_index, &role.row, &mut next, &granted);
                (next, changed)
            });
        match skill_update {
            Some((next, true)) => {
                if let Err(error) = self.commit_skills(session_id, next).await {
                    warn!(%error, "job transform skill plan save failed");
                    self.send_skill_sync(session_id);
                }
            }
            Some((_, false)) => self.send_skill_sync(session_id),
            None => {}
        }
        let status = if dead {
            EPlayerLifeStatus::Dead
        } else {
            EPlayerLifeStatus::Alive
        };
        self.broadcast_role(
            scene,
            role_id,
            0,
            msg_id::ENTITY_BASE_CHANGE,
            &EntityBase {
                uuid: role_id as u64,
                entity_template_id: req.job_id as u64,
                entity_camp: 1,
                state: if dead {
                    EntityState::Dead
                } else {
                    EntityState::Alive
                } as i32,
                player_life_status: status as i32,
                notify_type: entity_base::NotifyType::Base as i32,
                ..Default::default()
            },
        );
        self.publish_player_stats(session_id, true);
        self.publish_power(session_id, false).await;
        Ok(())
    }

    /// 31461: deterministic card level-up with material/currency payment and one atomic
    /// bag/card-plan commit. Card level is `ItemBaseInfo.itemInfos[501]`.
    pub(crate) async fn card_level_up(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let Ok(req) = CardLevelUpReq::decode(body) else {
            return Ok(());
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let change = cards::progress::level_up(
            self.world_data.data(),
            role,
            req.source_type,
            req.guid,
            req.grid_type,
            req.slot_index,
        );
        let change = match change {
            Ok(change) => change,
            Err(result) => {
                self.send_game(
                    session_id,
                    msg_id::CARD_LEVEL_UP,
                    &CardLevelUpResp {
                        result,
                        source_type: req.source_type,
                        guid: req.guid,
                        slot_index: req.slot_index,
                        grid_type: req.grid_type,
                        new_level: 0,
                    },
                );
                return Ok(());
            }
        };
        let new_level = change
            .items
            .iter()
            .find(|item| item.guid == change.target_guid)
            .and_then(|item| item.attrs.get(&501))
            .copied()
            .unwrap_or(0) as i32;
        if let Err(error) = self.commit_card_change(session_id, change.clone()).await {
            warn!(%error, "card level-up commit failed");
            self.send_game(
                session_id,
                msg_id::CARD_LEVEL_UP,
                &CardLevelUpResp {
                    result: ERROR_UNKNOWN,
                    source_type: req.source_type,
                    guid: req.guid,
                    slot_index: req.slot_index,
                    grid_type: req.grid_type,
                    new_level: 0,
                },
            );
            return Ok(());
        }
        self.publish_card_change(session_id, &change).await;
        self.send_game(
            session_id,
            msg_id::CARD_LEVEL_UP,
            &CardLevelUpResp {
                result: 0,
                source_type: req.source_type,
                guid: req.guid,
                slot_index: req.slot_index,
                grid_type: req.grid_type,
                new_level,
            },
        );
        Ok(())
    }

    /// 31462: deterministic card star-up. Socketed targets reply before their syncs;
    /// bag targets publish the committed item first, matching upstream ordering.
    pub(crate) async fn card_star_up(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let Ok(req) = CardStarUpReq::decode(body) else {
            return Ok(());
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let change = cards::progress::star_up(
            self.world_data.data(),
            role,
            req.source_type,
            req.guid,
            req.grid_type,
            req.slot_index,
        );
        let change = match change {
            Ok(change) => change,
            Err(result) => {
                self.send_game(
                    session_id,
                    msg_id::CARD_STAR_UP,
                    &CardStarUpResp {
                        result,
                        source_type: req.source_type,
                        guid: req.guid,
                        slot_index: req.slot_index,
                        grid_type: req.grid_type,
                        new_star_num: 0,
                    },
                );
                return Ok(());
            }
        };
        let new_star_num = change
            .items
            .iter()
            .find(|item| item.guid == change.target_guid)
            .and_then(|item| item.attrs.get(&502))
            .copied()
            .unwrap_or(0) as i32;
        if let Err(error) = self.commit_card_change(session_id, change.clone()).await {
            warn!(%error, "card star-up commit failed");
            self.send_game(
                session_id,
                msg_id::CARD_STAR_UP,
                &CardStarUpResp {
                    result: ERROR_UNKNOWN,
                    source_type: req.source_type,
                    guid: req.guid,
                    slot_index: req.slot_index,
                    grid_type: req.grid_type,
                    new_star_num: 0,
                },
            );
            return Ok(());
        }
        if change.socketed {
            self.send_game(
                session_id,
                msg_id::CARD_STAR_UP,
                &CardStarUpResp {
                    result: 0,
                    source_type: req.source_type,
                    guid: req.guid,
                    slot_index: req.slot_index,
                    grid_type: req.grid_type,
                    new_star_num,
                },
            );
            self.publish_card_change(session_id, &change).await;
        } else {
            self.publish_card_change(session_id, &change).await;
            self.send_game(
                session_id,
                msg_id::CARD_STAR_UP,
                &CardStarUpResp {
                    result: 0,
                    source_type: req.source_type,
                    guid: req.guid,
                    slot_index: req.slot_index,
                    grid_type: req.grid_type,
                    new_star_num,
                },
            );
        }
        Ok(())
    }

    pub(crate) async fn commit_card_change(
        &mut self,
        session_id: u64,
        change: cards::progress::Change,
    ) -> Result<(), String> {
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
            .ok_or("card upgrade without a role")?;
        let plans = cards::plans::storage_blob(change.plans.clone());
        self.roles
            .save_card_state(
                role_id,
                change.items.clone(),
                change.currency.clone(),
                plans,
            )
            .await
            .map_err(|error| error.to_string())?;
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.items = change.items;
            role.currency = change.currency;
            role.card_plans = change.plans;
        }
        Ok(())
    }

    pub(crate) async fn publish_card_change(
        &mut self,
        session_id: u64,
        change: &cards::progress::Change,
    ) {
        self.send_items_sync(session_id).await;
        if change.plans_changed {
            self.send_card_plan_sync(session_id);
        }
        if change.socketed {
            self.send_skill_sync(session_id);
            self.rebuild_player_properties(session_id);
            self.publish_player_stats(session_id, true);
            self.publish_power(session_id, false).await;
        }
    }

    pub(crate) async fn refresh_progression_activity(&mut self, session_id: u64) -> bool {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return false;
        };
        if self.wild_afk_pending_daily_award(role_id) {
            self.settle_tasks(session_id).await;
            if self.wild_afk_pending_daily_award(role_id) {
                return false;
            }
        }
        let afk_before = self.wild_afk.get(&role_id).cloned();
        let life_before = self.life_jobs.get(&role_id).cloned();
        if let Some(runtime) = self.life_jobs.get_mut(&role_id) {
            runtime.state.reconcile_day(
                self.world_data.data(),
                self.clock.now_secs() as i64,
                self.config.utc_offset_seconds,
            );
        }
        let afk_outcome = match self
            .reconcile_wild_afk_inner(session_id, false, false, false)
            .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                warn!(role = role_id, %error, "WildAFK daily reconcile failed");
                return false;
            }
        };
        let afk_reset = afk_outcome.as_ref().is_some_and(|outcome| outcome.reset);
        if let Some(outcome) = afk_outcome {
            if outcome.reset {
                if outcome.consumed > 0 {
                    if let Err(error) = self
                        .record_party_afk_consumption(session_id, role_id, outcome.consumed)
                        .await
                    {
                        warn!(role = role_id, %error, "ending-period party AFK refresh failed");
                    }
                }
                // The reconcile consumed through the 05:00 boundary and restored the
                // new bank. Credit and settle the ending period before its quest is reset.
                if let Err(error) = self
                    .refresh_wild_afk_tasks(session_id, outcome.ending_today_seconds)
                    .await
                {
                    warn!(role = role_id, %error, "ending-period WildAFK task refresh failed");
                    if let Some(previous) = afk_before.clone() {
                        self.wild_afk.insert(role_id, previous);
                    }
                    return false;
                }
                let ending_epoch = afk_before.as_ref().map_or(0, |state| state.daily_epoch);
                if self.wild_afk_pending_daily_award_for(
                    role_id,
                    outcome.ending_today_seconds,
                    ending_epoch,
                ) {
                    self.settle_tasks(session_id).await;
                    if self.wild_afk_pending_daily_award_for(
                        role_id,
                        outcome.ending_today_seconds,
                        ending_epoch,
                    ) {
                        if let Some(previous) = afk_before {
                            self.wild_afk.insert(role_id, previous);
                        }
                        return false;
                    }
                }
            }
        }
        let data = self.world_data.data().clone();
        let now = self.clock.now_secs() as i64;
        let offset = self.config.utc_offset_seconds;
        let Some((daily, stage, growth, daily_epoch, weekly_epoch, mut task_book, changed)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                let mut daily = role.daily_activity.clone();
                let mut daily_epoch = role.daily_epoch;
                let mut weekly_epoch = role.weekly_epoch;
                let mut task_book = role.task_book.clone();
                let before_epochs = (daily_epoch, weekly_epoch);
                let reset = progression::reset_daily_with_tasks(
                    &data,
                    &mut daily,
                    now,
                    offset,
                    &mut daily_epoch,
                    &mut weekly_epoch,
                    task_book.as_mut().map(|(book, _)| book),
                );
                (
                    daily,
                    role.stage_rewards.clone(),
                    role.growth_class.clone(),
                    daily_epoch,
                    weekly_epoch,
                    task_book,
                    reset || before_epochs != (daily_epoch, weekly_epoch),
                )
            })
        else {
            return false;
        };
        let wild_afk_update = self.wild_afk.get_mut(&role_id).and_then(|state| {
            (state.dirty && (afk_reset || changed)).then(|| {
                let next = state.bytes();
                (
                    ro3_db::WildAfkUpdate {
                        expected: state.persisted.clone(),
                        next: next.clone(),
                    },
                    next,
                )
            })
        });
        let life_update = self.life_jobs.get(&role_id).and_then(|runtime| {
            let bytes = runtime.bytes();
            (runtime.persisted.as_ref() != Some(&bytes)).then(|| {
                (
                    ro3_db::LifeStateUpdate {
                        expected: runtime.persisted.clone(),
                        restrict: bytes.0.clone(),
                        runtime: bytes.1.clone(),
                    },
                    bytes,
                )
            })
        });
        if changed {
            let daily_bytes = daily.encode_to_vec();
            let stage_bytes = stage.encode_to_vec();
            let growth_bytes = growth.encode_to_vec();
            let task_update = task_book
                .as_ref()
                .map(|(book, raw)| (raw.clone(), book.encode_to_vec()));
            let wild_update = wild_afk_update.as_ref().map(|(update, _)| update.clone());
            let life_update = life_update.as_ref().map(|(update, _)| update.clone());
            if let Err(error) = self
                .roles
                .save_progression_activity(
                    role_id,
                    daily_bytes,
                    stage_bytes,
                    growth_bytes,
                    daily_epoch,
                    weekly_epoch,
                    task_update,
                    wild_update,
                    life_update,
                )
                .await
            {
                warn!(role = role_id, %error, "daily activity login save failed");
                if let Some(previous) = afk_before {
                    self.wild_afk.insert(role_id, previous);
                } else {
                    self.wild_afk.remove(&role_id);
                }
                if let Some(previous) = life_before {
                    self.life_jobs.insert(role_id, previous);
                } else {
                    self.life_jobs.remove(&role_id);
                }
                return false;
            }
            if let Some((book, raw)) = task_book.as_mut() {
                *raw = Some(book.encode_to_vec());
            }
            if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                role.daily_activity = daily;
                role.stage_rewards = stage;
                role.growth_class = growth;
                role.daily_epoch = daily_epoch;
                role.weekly_epoch = weekly_epoch;
                role.task_book = task_book;
            }
        }
        let mut activity_changed = changed;
        if let Some((_, bytes)) = wild_afk_update {
            if !changed {
                if let Err(error) = self.persist_wild_afk_state(role_id).await {
                    warn!(role = role_id, %error, "WildAFK activity checkpoint failed");
                    return false;
                }
            }
            if let Some(state) = self.wild_afk.get_mut(&role_id) {
                state.persisted = Some(bytes);
                state.dirty = false;
            }
            self.send_wild_afk_sync(session_id, true);
            activity_changed = true;
        }
        if let Some((_, (restrict, runtime))) = life_update {
            if !changed {
                if let Err(error) = self
                    .persist_life_state(role_id, Some((restrict.clone(), runtime.clone())))
                    .await
                {
                    warn!(role = role_id, %error, "life activity checkpoint failed");
                    return false;
                }
            }
            if let Some(state) = self.life_jobs.get_mut(&role_id) {
                state.persisted = Some((restrict, runtime));
            }
            self.send_life_sync(session_id);
            activity_changed = true;
        }
        if changed {
            // Reset removed the previous day's tracking book. Reissue its eligible
            // chains in this rollover, not on a later unrelated client action.
            self.settle_tasks(session_id).await;
        }
        if let Err(error) = self
            .reconcile_wild_afk_inner(session_id, false, false, true)
            .await
        {
            warn!(session = session_id, %error, "WildAFK publish failed");
            return false;
        }
        activity_changed
    }

    pub(crate) fn send_progression_activity_sync(&mut self, session_id: u64) {
        let Some((mut daily, stage, growth)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                (
                    role.daily_activity.clone(),
                    role.stage_rewards.clone(),
                    role.growth_class.clone(),
                )
            })
        else {
            return;
        };
        if self.world_data.data().has_table("DailyActivityConfig") {
            let now = self.clock.now_secs() as i64;
            let windows = casual_battle::segments(
                self.world_data.data().as_ref(),
                now,
                self.config.utc_offset_seconds,
                self.config.server_open_time_secs as i64,
            );
            casual_battle::project_daily(&mut daily, &windows, now);
            guild_challenge::project_daily(
                &mut daily,
                guild_campfire::current_or_next_window_within(
                    self.world_data.data().as_ref(),
                    guild_challenge::ACTIVITY_ID,
                    self.config.utc_offset_seconds,
                    self.config.server_open_time_secs as i64,
                    now,
                    14,
                ),
            );
            let version = self.next_sync_version(session_id, msg_id::DAILY_ACTIVITY_SYNC);
            self.send_game(
                session_id,
                msg_id::DAILY_ACTIVITY_SYNC,
                &progression::daily_increment(&daily, version),
            );
        }
        if self
            .world_data
            .data()
            .has_table("GenericStageRewardsConfig")
        {
            let version = self.next_sync_version(session_id, msg_id::STAGE_REWARD_SYNC);
            self.send_game(
                session_id,
                msg_id::STAGE_REWARD_SYNC,
                &progression::stage_increment(&stage, version),
            );
        }
        if self.world_data.data().has_table("BecomeStrongerRankConfig") {
            let version = self.next_sync_version(session_id, msg_id::GROWTH_CLASS_SYNC);
            self.send_game(
                session_id,
                msg_id::GROWTH_CLASS_SYNC,
                &progression::growth_increment(&growth, version),
            );
        }
    }

    pub(crate) async fn stage_reward_gain(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let Ok(req) = StageRewardGainReq::decode(body) else {
            return Ok(());
        };
        let result = self.claim_stage_reward(session_id, req.stage_id).await;
        let code = result.err().unwrap_or(0);
        self.send_game(
            session_id,
            msg_id::STAGE_REWARD_GAIN,
            &StageRewardGainResp {
                result: code,
                stage_id: req.stage_id,
            },
        );
        Ok(())
    }

    pub(crate) async fn claim_stage_reward(
        &mut self,
        session_id: u64,
        stage_id: i32,
    ) -> Result<(), i32> {
        let data = self.world_data.data().clone();
        let day = ro3_data::GameData::server_day(
            self.config.server_open_time_secs,
            self.clock.now_secs(),
        );
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Err(progression::ERROR_STAGE);
        };
        let mut stages = role.stage_rewards.clone();
        let reward = progression::claim_stage(
            &data,
            role,
            &role.daily_activity,
            &mut stages,
            stage_id,
            day,
        )?;
        let role_id = role.row.id;
        self.roles
            .save_progression_activity_claim(
                role_id,
                role.daily_activity.encode_to_vec(),
                stages.encode_to_vec(),
                role.growth_class.encode_to_vec(),
                reward.level,
                reward.exp,
                reward.job_level,
                reward.job_exp,
                reward.items.clone(),
                reward.currency.clone(),
            )
            .await
            .map_err(|_| 24)?;
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.stage_rewards = stages;
            role.row.level = reward.level;
            role.row.exp = reward.exp;
            role.row.job_level = reward.job_level;
            role.row.job_exp = reward.job_exp;
            role.items = reward.items;
            role.currency = reward.currency;
        }
        self.publish_progression_reward(session_id).await;
        Ok(())
    }

    pub(crate) async fn growth_class_reward(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let Ok(req) = GrowthClassGetRankRewardReq::decode(body) else {
            return Ok(());
        };
        let result = self.claim_growth_reward(session_id, req.rank_id).await;
        let code = result.err().unwrap_or(0);
        self.send_game(
            session_id,
            msg_id::GROWTH_CLASS_REWARD,
            &GrowthClassGetRankRewardRsp {
                result: code,
                rank_id: req.rank_id,
            },
        );
        Ok(())
    }

    pub(crate) async fn claim_growth_reward(
        &mut self,
        session_id: u64,
        rank_id: i32,
    ) -> Result<(), i32> {
        let data = self.world_data.data().clone();
        let day = ro3_data::GameData::server_day(
            self.config.server_open_time_secs,
            self.clock.now_secs(),
        );
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Err(progression::ERROR_STAGE);
        };
        let mut growth = role.growth_class.clone();
        let reward = progression::claim_growth(&data, role, &mut growth, rank_id, day)?;
        let role_id = role.row.id;
        self.roles
            .save_progression_activity_claim(
                role_id,
                role.daily_activity.encode_to_vec(),
                role.stage_rewards.encode_to_vec(),
                growth.encode_to_vec(),
                reward.level,
                reward.exp,
                reward.job_level,
                reward.job_exp,
                reward.items.clone(),
                reward.currency.clone(),
            )
            .await
            .map_err(|_| 24)?;
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.growth_class = growth;
            role.row.level = reward.level;
            role.row.exp = reward.exp;
            role.row.job_level = reward.job_level;
            role.row.job_exp = reward.job_exp;
            role.items = reward.items;
            role.currency = reward.currency;
        }
        self.publish_progression_reward(session_id).await;
        Ok(())
    }

    pub(crate) async fn publish_progression_reward(&mut self, session_id: u64) {
        self.send_items_sync(session_id).await;
        self.send_progression_activity_sync(session_id);
        self.send_base_info_sync(session_id);
    }

    pub(crate) async fn refresh_new_activity(&mut self, session_id: u64) -> bool {
        if !self.world_data.data().has_table("NewActivityConfig") {
            return false;
        }
        let data = self.world_data.data().clone();
        let now = self.clock.now_secs() as i64;
        let offset = self.config.utc_offset_seconds;
        let Some((role_id, expected, activity, changed)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                let mut activity = role.new_activity.clone();
                let changed = activities::refresh(&data, &mut activity, now, offset, |row| {
                    activities::active(&data, role, row, now, self.config.server_open_time_secs)
                });
                (
                    role.row.id,
                    role.new_activity_raw.clone(),
                    activity,
                    changed,
                )
            })
        else {
            return false;
        };
        if changed {
            let bytes = activity.encode_to_vec();
            if let Err(error) = self
                .roles
                .save_new_activity(role_id, expected.clone(), bytes.clone())
                .await
            {
                warn!(role = role_id, %error, "new-activity login save failed");
                return false;
            }
            if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                role.new_activity = activity;
                role.new_activity_raw = Some(bytes);
            }
            true
        } else {
            false
        }
    }

    pub(crate) fn send_new_activity_sync(&mut self, session_id: u64) {
        if !self.world_data.data().has_table("NewActivityConfig") {
            return;
        }
        let version = self.next_sync_version(session_id, msg_id::NEW_ACTIVITY_SYNC);
        let Some(activity) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.new_activity.clone())
        else {
            return;
        };
        self.send_game(
            session_id,
            msg_id::NEW_ACTIVITY_SYNC,
            &activities::full_increment(&activity, version),
        );
    }

    pub(crate) async fn activity_list(&mut self, session_id: u64) -> Result<(), String> {
        self.send_game(
            session_id,
            msg_id::GET_ACTIVITY_LIST,
            &activities::list_response(activities::list(
                self.world_data.data(),
                self.clock.now_secs() as i64,
                self.config.server_open_time_secs,
            )),
        );
        Ok(())
    }

    pub(crate) async fn activity_reward(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let Ok(req) = NewActivityGetRewardCommonReq::decode(body) else {
            return Ok(());
        };
        let result = self
            .claim_activity_reward(session_id, req.activity_id, req.index)
            .await;
        let code = result.err().unwrap_or(0);
        self.send_game(
            session_id,
            msg_id::GET_ACTIVITY_REWARD,
            &NewActivityGetRewardCommonResp { result: code },
        );
        Ok(())
    }

    pub(crate) async fn common_activity(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let Ok(req) = CommonActivityReq::decode(body) else {
            return Ok(());
        };
        let Some(ro3_proto::romsg::common_activity_req::Activity::GetRewardCommon(claim)) =
            &req.activity
        else {
            self.send_game(
                session_id,
                msg_id::COMMON_ACTIVITY,
                &activities::common_response(&req, activities::ERROR_PARAMETER),
            );
            return Ok(());
        };
        if req.activity_id != claim.activity_id {
            self.send_game(
                session_id,
                msg_id::COMMON_ACTIVITY,
                &activities::common_response(&req, activities::ERROR_PARAMETER),
            );
            return Ok(());
        }
        let result = self
            .claim_activity_reward(session_id, claim.activity_id, claim.index)
            .await;
        let code = result.err().unwrap_or(0);
        self.send_game(
            session_id,
            msg_id::COMMON_ACTIVITY,
            &activities::common_response(&req, code),
        );
        Ok(())
    }

    pub(crate) async fn claim_activity_reward(
        &mut self,
        session_id: u64,
        activity_id: i64,
        index: i32,
    ) -> Result<(), i32> {
        let data = self.world_data.data().clone();
        let start = self.config.server_open_time_secs;
        let day = ro3_data::GameData::server_day(start, self.clock.now_secs());
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Err(activities::ERROR_UNAVAILABLE);
        };
        let mut activity = role.new_activity.clone();
        let claim = activities::claim(&data, role, &mut activity, activity_id, index, day, start)?;
        let role_id = role.row.id;
        let expected = role.new_activity_raw.clone();
        let bytes = activity.encode_to_vec();
        self.roles
            .save_new_activity_claim(
                role_id,
                expected,
                bytes.clone(),
                claim.level,
                claim.exp,
                claim.job_level,
                claim.job_exp,
                claim.items.clone(),
                claim.currency.clone(),
            )
            .await
            .map_err(|_| 24)?;
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.new_activity = activity;
            role.new_activity_raw = Some(bytes);
            role.row.level = claim.level;
            role.row.exp = claim.exp;
            role.row.job_level = claim.job_level;
            role.row.job_exp = claim.job_exp;
            role.items = claim.items;
            role.currency = claim.currency;
        }
        self.send_items_sync(session_id).await;
        self.send_new_activity_sync(session_id);
        self.send_base_info_sync(session_id);
        Ok(())
    }

    pub(crate) fn refresh_talents(&mut self, session_id: u64) {
        let data = self.world_data.data().clone();
        let start = self.config.server_open_time_secs;
        let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        else {
            return;
        };
        let mut talents = role.talents.clone();
        role.talent_attributes = talents::refresh(&data, role, start, &mut talents);
        role.talents = talents;
    }

    pub(crate) fn send_talent_sync(&mut self, session_id: u64) {
        if !self.world_data.data().has_table("SeasonTalentConfig") {
            return;
        }
        let version = self.next_sync_version(session_id, msg_id::SEASON_TALENT_SYNC);
        let Some(talents) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.talents.clone())
        else {
            return;
        };
        self.send_game(
            session_id,
            msg_id::SEASON_TALENT_SYNC,
            &talents::full_increment(&talents, version),
        );
    }

    pub(crate) async fn talent_upgrade(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let Ok(req) = SeasonTalentUpgradeReq::decode(body) else {
            return Ok(());
        };
        let data = self.world_data.data().clone();
        let start = self.config.server_open_time_secs;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let planned = talents::upgrade(
            &data,
            role,
            start,
            &mut role.talents.clone(),
            i64::from(req.talent_id),
        );
        let plan = match planned {
            Ok(plan) => plan,
            Err(result) => {
                self.send_game(
                    session_id,
                    msg_id::SEASON_TALENT_UPGRADE,
                    &SeasonTalentUpgradeResp {
                        result,
                        talent_id: req.talent_id,
                    },
                );
                return Ok(());
            }
        };
        let role_id = role.row.id;
        if let Err(error) = self
            .roles
            .save_talent_upgrade(
                role_id,
                plan.items.clone(),
                plan.currency.clone(),
                plan.talents.encode_to_vec(),
            )
            .await
        {
            warn!(role = role_id, %error, "talent upgrade save failed");
            self.send_game(
                session_id,
                msg_id::SEASON_TALENT_UPGRADE,
                &SeasonTalentUpgradeResp {
                    result: ERROR_UNKNOWN,
                    talent_id: req.talent_id,
                },
            );
            return Ok(());
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.talents = plan.talents;
            role.items = plan.items;
            role.currency = plan.currency;
        }
        self.refresh_talents(session_id);
        self.send_items_sync(session_id).await;
        self.send_talent_sync(session_id);
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, true);
        self.publish_power(session_id, false).await;
        self.send_game(
            session_id,
            msg_id::SEASON_TALENT_UPGRADE,
            &SeasonTalentUpgradeResp {
                result: 0,
                talent_id: req.talent_id,
            },
        );
        Ok(())
    }

    pub(crate) async fn talent_set_plan(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let Ok(req) = SeasonTalentSetCurPlanReq::decode(body) else {
            return Ok(());
        };
        let Some((role_id, changed, items, currency, talents)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                let mut talents = role.talents.clone();
                let changed = talents::switch_plan(&mut talents, i64::from(req.plan_id));
                (
                    role.row.id,
                    changed,
                    role.items.clone(),
                    role.currency.clone(),
                    talents,
                )
            })
        else {
            return Ok(());
        };
        if !changed {
            self.send_game(
                session_id,
                msg_id::SEASON_TALENT_SET_PLAN,
                &SeasonTalentSetCurPlanResp {
                    result: talents::ERROR_INVALID,
                    req: Some(req),
                },
            );
            return Ok(());
        }
        if let Err(error) = self
            .roles
            .save_talent_upgrade(
                role_id,
                items.clone(),
                currency.clone(),
                talents.encode_to_vec(),
            )
            .await
        {
            warn!(role = role_id, %error, "talent plan save failed");
            self.send_game(
                session_id,
                msg_id::SEASON_TALENT_SET_PLAN,
                &SeasonTalentSetCurPlanResp {
                    result: ERROR_UNKNOWN,
                    req: Some(req),
                },
            );
            return Ok(());
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.talents = talents;
            role.items = items;
            role.currency = currency;
        }
        self.refresh_talents(session_id);
        self.send_talent_sync(session_id);
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, true);
        self.send_game(
            session_id,
            msg_id::SEASON_TALENT_SET_PLAN,
            &SeasonTalentSetCurPlanResp {
                result: 0,
                req: Some(req),
            },
        );
        Ok(())
    }

    pub(crate) async fn talent_rename_plan(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let Ok(req) = SeasonTalentSetPlanNameReq::decode(body) else {
            return Ok(());
        };
        let Some((role_id, changed, items, currency, talents)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                let mut talents = role.talents.clone();
                let changed = talents::rename_plan(
                    &mut talents,
                    i64::from(req.plan_id),
                    req.plan_name.clone(),
                );
                (
                    role.row.id,
                    changed,
                    role.items.clone(),
                    role.currency.clone(),
                    talents,
                )
            })
        else {
            return Ok(());
        };
        if !changed {
            self.send_game(
                session_id,
                msg_id::SEASON_TALENT_RENAME_PLAN,
                &SeasonTalentSetPlanNameResp {
                    result: talents::ERROR_INVALID,
                    req: Some(req),
                },
            );
            return Ok(());
        }
        if let Err(error) = self
            .roles
            .save_talent_upgrade(
                role_id,
                items.clone(),
                currency.clone(),
                talents.encode_to_vec(),
            )
            .await
        {
            warn!(role = role_id, %error, "talent rename save failed");
            self.send_game(
                session_id,
                msg_id::SEASON_TALENT_RENAME_PLAN,
                &SeasonTalentSetPlanNameResp {
                    result: ERROR_UNKNOWN,
                    req: Some(req),
                },
            );
            return Ok(());
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.talents = talents;
            role.items = items;
            role.currency = currency;
        }
        self.send_talent_sync(session_id);
        self.send_game(
            session_id,
            msg_id::SEASON_TALENT_RENAME_PLAN,
            &SeasonTalentSetPlanNameResp {
                result: 0,
                req: Some(req),
            },
        );
        Ok(())
    }

    /// 43011: shared MVP reward attempts, projected and persisted before the reply.
    pub(crate) async fn mvp_award_num(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let Ok(req) = MvpAwardNumReq::decode(body) else {
            return Ok(());
        };
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
            .unwrap_or(0);
        if role_id == 0 || (req.player_id != 0 && req.player_id != role_id) {
            self.send_game(
                session_id,
                msg_id::MVP_AWARD_NUM,
                &MvpAwardNumRsp {
                    result: ERROR_PARAMETER,
                    info: None,
                },
            );
            return Ok(());
        }
        let stored = match self.roles.load_mvp_info(role_id).await {
            Ok(stored) => stored,
            Err(error) => {
                warn!(role = role_id, %error, "MVP counter load failed");
                self.send_game(
                    session_id,
                    msg_id::MVP_AWARD_NUM,
                    &MvpAwardNumRsp {
                        result: ERROR_UNKNOWN,
                        info: None,
                    },
                );
                return Ok(());
            }
        };
        let mut info = mvp::from_stored(stored);
        let changed = mvp::project_counters(
            &mut info,
            self.clock.now_ms(),
            self.config.utc_offset_seconds,
            mvp::BankConfig::from_data(self.world_data.data()),
            mvp::stored_bank(stored),
        );
        if changed {
            let update = ro3_db::MvpInfoUpdate {
                expected: stored,
                next: mvp::to_stored(info),
            };
            if let Err(error) = self.roles.save_mvp_info(update).await {
                warn!(role = role_id, %error, "MVP bank projection save failed");
                self.send_game(
                    session_id,
                    msg_id::MVP_AWARD_NUM,
                    &MvpAwardNumRsp {
                        result: ERROR_UNKNOWN,
                        info: None,
                    },
                );
                return Ok(());
            }
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.mvp_info = info;
        }
        self.send_game(
            session_id,
            msg_id::MVP_AWARD_NUM,
            &MvpAwardNumRsp {
                result: 0,
                info: Some(info),
            },
        );
        Ok(())
    }

    /// 43009: all configured wild MVPs, with live state and the client-side reborn clock.
    pub(crate) async fn mvp_brief_info(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let Ok(_req) = MvpBriefInfoReq::decode(body) else {
            return Ok(());
        };
        let now = self.clock.now_ms();
        let infos = mvp::briefs(self.world_data.data())
            .into_iter()
            .map(|brief| {
                let unit = self
                    .monsters
                    .values()
                    .filter(|unit| {
                        unit.instance_id == 0
                            && unit.mvp.is_some_and(|mvp| mvp.cfg_id == brief.cfg_id)
                    })
                    .min_by_key(|unit| {
                        let respawn_at = match unit.life {
                            MonsterLife::Alive => unit.born_time_ms,
                            MonsterLife::Dead { remove_at_ms } => remove_at_ms
                                .saturating_add(u64::from(unit.respawn_seconds.max(1)) * 1000),
                            MonsterLife::Gone { respawn_at_ms } => respawn_at_ms,
                        };
                        (unit.life != MonsterLife::Alive, respawn_at)
                    });
                let (state, state_time) = match unit {
                    Some(unit) => match unit.life {
                        MonsterLife::Alive => (MvpState::Born, unit.born_time_ms as i64),
                        MonsterLife::Dead { remove_at_ms } => (
                            MvpState::Reborn,
                            mvp::reborn_state_time(
                                remove_at_ms
                                    .saturating_add(u64::from(unit.respawn_seconds.max(1)) * 1000),
                                brief.refresh_seconds,
                            ),
                        ),
                        MonsterLife::Gone { respawn_at_ms } => (
                            MvpState::Reborn,
                            mvp::reborn_state_time(respawn_at_ms, brief.refresh_seconds),
                        ),
                    },
                    None => (MvpState::Reborn, now as i64),
                };
                MvpBriefInfo {
                    cfg_id: brief.cfg_id,
                    state: state as i32,
                    state_time,
                    level: brief.ui_level,
                }
            })
            .collect();
        self.send_game(
            session_id,
            msg_id::MVP_BRIEF_INFO,
            &MvpBriefInfoRsp { result: 0, infos },
        );
        Ok(())
    }

    /// 31602: claim system-mail attachments in one mailbox/progression/bag transaction.
    pub(crate) async fn claim_mail(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let Ok(req) = ClaimMailReq::decode(body) else {
            return Ok(());
        };
        let Some(mail) = self.config.mail.clone() else {
            self.send_game(
                session_id,
                msg_id::CLAIM_MAIL,
                &ClaimMailRsp {
                    result: ERROR_FEATURE_UNAVAILABLE,
                    mail_uid: req.mail_uid,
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
        let claimed = mail
            .claim(
                role_id,
                req.mail_uid.clone(),
                self.config.server_open_time_secs,
            )
            .await;
        let claimed = match claimed {
            Ok(claimed) => claimed,
            Err(result) => {
                self.send_game(
                    session_id,
                    msg_id::CLAIM_MAIL,
                    &ClaimMailRsp {
                        result,
                        mail_uid: req.mail_uid,
                    },
                );
                return Ok(());
            }
        };
        let progression_changed = {
            let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            else {
                return Ok(());
            };
            let changed = (
                role.row.level,
                role.row.exp,
                role.row.job_level,
                role.row.job_exp,
            ) != (
                claimed.level,
                claimed.exp,
                claimed.job_level,
                claimed.job_exp,
            );
            role.row.level = claimed.level;
            role.row.exp = claimed.exp;
            role.row.job_level = claimed.job_level;
            role.row.job_exp = claimed.job_exp;
            role.items = claimed.items;
            role.currency = claimed.currency;
            changed
        };
        self.send_items_sync(session_id).await;
        if progression_changed {
            self.send_base_info_sync(session_id);
        }
        self.send_game(
            session_id,
            msg_id::CLAIM_MAIL,
            &ClaimMailRsp {
                result: 0,
                mail_uid: req.mail_uid,
            },
        );
        if claimed.levelled {
            self.rebuild_player_properties(session_id);
            self.publish_level_up(session_id);
        }
        Ok(())
    }

    /// 31500: six absolute values for one saved plan; the active plan also changes the
    /// role's stats (`CharacterService.AllocateAsync`). The reply travels before 5067 and
    /// the attribute publication, after the durable commit.
    pub(crate) async fn allocate_stats(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let Ok(req) = AllocateAttrPointReq::decode(body) else {
            return Ok(());
        };
        struct Apply {
            active: bool,
            stats: [i32; 6],
            plans: BaseAttrInfo,
            reply: PlanBaseProperty,
        }
        let data = self.world_data.data().clone();
        let plan_index = req.plan_index;
        let outcome = {
            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
            else {
                return Ok(());
            };
            let total = data.total_stat_points(role.row.level, role.row.bonus_points);
            let Some(selected) = role.stat_plans.all_plan_base_property.get(&plan_index) else {
                self.send_game(
                    session_id,
                    msg_id::ALLOCATE_ATTR_POINT,
                    &AllocateAttrPointRsp {
                        result: ERROR_PARAMETER,
                        plan_index,
                        ..Default::default()
                    },
                );
                return Ok(());
            };
            let mut wanted = plan_values(selected);
            for (stat, value) in &req.points {
                if (1..=6).contains(stat) {
                    wanted[(stat - 1) as usize] = *value;
                }
            }
            let keys_ok = req.points.keys().all(|stat| (1..=6).contains(stat));
            let in_range = wanted.iter().all(|value| (1..=MAX_STAT).contains(value));
            // `stat_plan_used` sums the supplied deltas. Never let an unvalidated i32
            // become a multi-billion-iteration loop in the single world thread.
            if !(keys_ok && in_range) {
                self.send_game(
                    session_id,
                    msg_id::ALLOCATE_ATTR_POINT,
                    &AllocateAttrPointRsp {
                        result: ERROR_PARAMETER,
                        plan_index,
                        plan_base_property: Some(selected.clone()),
                    },
                );
                return Ok(());
            }
            let cost = data.stat_plan_used(&wanted);
            if cost > total {
                let code = ERROR_STAT_POINTS_SHORT;
                self.send_game(
                    session_id,
                    msg_id::ALLOCATE_ATTR_POINT,
                    &AllocateAttrPointRsp {
                        result: code,
                        plan_index,
                        plan_base_property: Some(selected.clone()),
                    },
                );
                return Ok(());
            }
            let active = plan_index == role.stat_plans.cur_plan_index;
            let mut plans = role.stat_plans.clone();
            let mut stats = role.row.stats;
            if active {
                stats = wanted;
            }
            {
                let plan = plans
                    .all_plan_base_property
                    .get_mut(&plan_index)
                    .expect("the plan was checked above");
                set_plan_values(plan, &wanted);
                plan.used_attr_points = cost as i32;
                plan.attr_points = (total - cost).max(0) as i32;
            }
            // The selected plan mirrors the role's stats (`CurrentPlan`).
            if let Some(plan) = plans.all_plan_base_property.get_mut(&plans.cur_plan_index) {
                set_plan_values(plan, &stats);
                let used = data.stat_plan_used(&stats);
                plan.used_attr_points = used as i32;
                plan.attr_points = (total - used).max(0) as i32;
            }
            plans.all_attr_points = total as i32;
            let reply = plans
                .all_plan_base_property
                .get(&plan_index)
                .cloned()
                .unwrap_or_default();
            Some(Apply {
                active,
                stats,
                plans,
                reply,
            })
        };
        let Some(apply) = outcome else {
            return Ok(());
        };
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
            .unwrap_or(0);
        if let Err(error) = self
            .roles
            .save_stats_and_plans(role_id, apply.stats, apply.plans.encode_to_vec())
            .await
        {
            warn!(role = role_id, %error, "stat allocation save failed");
            self.send_game(
                session_id,
                msg_id::ALLOCATE_ATTR_POINT,
                &AllocateAttrPointRsp {
                    result: ERROR_PARAMETER,
                    plan_index,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.stat_plans = apply.plans;
            if apply.active {
                role.row.stats = apply.stats;
            }
        }
        if apply.active {
            self.rebuild_player_properties(session_id);
        }
        self.send_game(
            session_id,
            msg_id::ALLOCATE_ATTR_POINT,
            &AllocateAttrPointRsp {
                result: 0,
                plan_index,
                plan_base_property: Some(apply.reply),
            },
        );
        self.send_stat_plan_sync(session_id);
        if apply.active {
            self.publish_player_stats(session_id, true);
            self.publish_power(session_id, false).await;
        }
        Ok(())
    }

    /// 31501: every stat of the addressed plan back to 1; the active plan also resets the
    /// role's stats (`CharacterService.ResetStatsAsync`).
    pub(crate) async fn reset_stats(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let Ok(req) = ResetAttrPointReq::decode(body) else {
            return Ok(());
        };
        struct Apply {
            active: bool,
            stats: [i32; 6],
            plans: BaseAttrInfo,
            reply: PlanBaseProperty,
        }
        let data = self.world_data.data().clone();
        let plan_index = req.plan_index;
        let outcome = {
            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
            else {
                return Ok(());
            };
            let total = data.total_stat_points(role.row.level, role.row.bonus_points);
            if !role
                .stat_plans
                .all_plan_base_property
                .contains_key(&plan_index)
            {
                self.send_game(
                    session_id,
                    msg_id::RESET_ATTR_POINT,
                    &ResetAttrPointResp {
                        result: ERROR_PARAMETER,
                        plan_index,
                        ..Default::default()
                    },
                );
                return Ok(());
            }
            let active = plan_index == role.stat_plans.cur_plan_index;
            let mut plans = role.stat_plans.clone();
            let mut stats = role.row.stats;
            if active {
                stats = [1; 6];
            }
            {
                let plan = plans
                    .all_plan_base_property
                    .get_mut(&plan_index)
                    .expect("the plan was checked above");
                set_plan_values(plan, &[1; 6]);
                plan.used_attr_points = 0;
                plan.attr_points = total as i32;
            }
            if let Some(plan) = plans.all_plan_base_property.get_mut(&plans.cur_plan_index) {
                set_plan_values(plan, &stats);
                let used = data.stat_plan_used(&stats);
                plan.used_attr_points = used as i32;
                plan.attr_points = (total - used).max(0) as i32;
            }
            plans.all_attr_points = total as i32;
            let reply = plans
                .all_plan_base_property
                .get(&plan_index)
                .cloned()
                .unwrap_or_default();
            Apply {
                active,
                stats,
                plans,
                reply,
            }
        };
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
            .unwrap_or(0);
        if let Err(error) = self
            .roles
            .save_stats_and_plans(role_id, outcome.stats, outcome.plans.encode_to_vec())
            .await
        {
            warn!(role = role_id, %error, "stat reset save failed");
            self.send_game(
                session_id,
                msg_id::RESET_ATTR_POINT,
                &ResetAttrPointResp {
                    result: ERROR_PARAMETER,
                    plan_index,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.stat_plans = outcome.plans;
            if outcome.active {
                role.row.stats = outcome.stats;
            }
        }
        if outcome.active {
            self.rebuild_player_properties(session_id);
        }
        self.send_game(
            session_id,
            msg_id::RESET_ATTR_POINT,
            &ResetAttrPointResp {
                result: 0,
                plan_index,
                plan_base_property: Some(outcome.reply),
            },
        );
        self.send_stat_plan_sync(session_id);
        if outcome.active {
            self.publish_player_stats(session_id, true);
            self.publish_power(session_id, false).await;
        }
        Ok(())
    }

    /// 31504: switches the active 5067 plan (`CharacterService.ChangeStatPlanAsync`). Every
    /// plan shares the earned budget, so the destination's saved allocation is validated
    /// again; a refusal echoes the retained index with `flag` 1.
    pub(crate) async fn change_stat_plan(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let Ok(req) = PlanAttrPointChangeReq::decode(body) else {
            return Ok(());
        };
        let data = self.world_data.data().clone();
        let dest = req.dest_plan_index;
        struct Apply {
            stats: [i32; 6],
            plans: BaseAttrInfo,
        }
        // `Err((result, retained))` refuses, `Ok(None)` is the already-active plan, and
        // `Ok(Some(apply))` is committed then published.
        let outcome: Result<Option<Apply>, (i32, i32)> = {
            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
            else {
                return Ok(());
            };
            let total = data.total_stat_points(role.row.level, role.row.bonus_points);
            let old = &role.stat_plans;
            let retained = old.cur_plan_index;
            let plan = old.all_plan_base_property.get(&dest);
            let mut result = if !(0..STAT_PLAN_COUNT).contains(&dest)
                || plan.is_none()
                || plan.is_some_and(|plan| plan.base_property.len() != 6)
            {
                ERROR_PARAMETER
            } else {
                0
            };
            let wanted = plan.map(plan_values).unwrap_or([1; 6]);
            if result == 0
                && (wanted.iter().any(|value| !(1..=MAX_STAT).contains(value))
                    || data.stat_plan_used(&wanted) > total)
            {
                result = ERROR_STAT_POINTS_SHORT;
            }
            if result != 0 {
                Err((result, retained))
            } else if dest == retained {
                Ok(None)
            } else {
                let mut plans = old.clone();
                // The outgoing plan mirrors the role's stats (`CurrentPlan`).
                if let Some(plan) = plans.all_plan_base_property.get_mut(&retained) {
                    let used = data.stat_plan_used(&role.row.stats);
                    set_plan_values(plan, &role.row.stats);
                    plan.used_attr_points = used as i32;
                    plan.attr_points = (total - used).max(0) as i32;
                }
                plans.cur_plan_index = dest;
                if let Some(plan) = plans.all_plan_base_property.get_mut(&dest) {
                    let used = data.stat_plan_used(&wanted);
                    set_plan_values(plan, &wanted);
                    plan.used_attr_points = used as i32;
                    plan.attr_points = (total - used).max(0) as i32;
                }
                plans.all_attr_points = total as i32;
                Ok(Some(Apply {
                    stats: wanted,
                    plans,
                }))
            }
        };
        let retained = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.stat_plans.cur_plan_index)
            .unwrap_or(0);
        match outcome {
            Ok(None) => {
                self.send_game(
                    session_id,
                    msg_id::CHANGE_STAT_PLAN,
                    &PlanAttrPointChangeResq {
                        result: 0,
                        dest_plan_index: dest,
                        flag: 0,
                    },
                );
            }
            Ok(Some(apply)) => {
                let role_id = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                    .map(|role| role.row.id)
                    .unwrap_or(0);
                if let Err(error) = self
                    .roles
                    .save_stats_and_plans(role_id, apply.stats, apply.plans.encode_to_vec())
                    .await
                {
                    warn!(role = role_id, %error, "stat plan switch save failed");
                    self.send_game(
                        session_id,
                        msg_id::CHANGE_STAT_PLAN,
                        &PlanAttrPointChangeResq {
                            result: ERROR_PARAMETER,
                            dest_plan_index: retained,
                            flag: 1,
                        },
                    );
                    return Ok(());
                }
                if let Some(role) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    role.stat_plans = apply.plans;
                    role.row.stats = apply.stats;
                }
                self.rebuild_player_properties(session_id);
                self.send_game(
                    session_id,
                    msg_id::CHANGE_STAT_PLAN,
                    &PlanAttrPointChangeResq {
                        result: 0,
                        dest_plan_index: dest,
                        flag: 0,
                    },
                );
                self.send_stat_plan_sync(session_id);
                self.publish_player_stats(session_id, true);
                self.publish_power(session_id, false).await;
            }
            Err((result, retained)) => {
                self.send_game(
                    session_id,
                    msg_id::CHANGE_STAT_PLAN,
                    &PlanAttrPointChangeResq {
                        result,
                        dest_plan_index: retained,
                        flag: 1,
                    },
                );
            }
        }
        Ok(())
    }

    /// 31505: renames a saved plan (`CharacterService.RenameStatPlanAsync`). The reply echoes
    /// the persisted name because the client writes it without checking `result`; an unknown
    /// index is answered with `ApiError` instead.
    pub(crate) async fn rename_stat_plan(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let Ok(req) = PlanAttrPointNameChangeReq::decode(body) else {
            return Ok(());
        };
        let index = req.plan_index;
        let name = req.plan_name;
        let valid = !name.trim().is_empty()
            && !name.chars().any(char::is_control)
            && name.chars().count() <= STAT_PLAN_NAME_LIMIT;
        enum Outcome {
            Refused(String),
            Apply { plans: BaseAttrInfo },
        }
        let outcome: Option<Outcome> = {
            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
            else {
                return Ok(());
            };
            match role.stat_plans.all_plan_base_property.get(&index) {
                None => None,
                Some(plan) if !valid => Some(Outcome::Refused(plan.plan_name.clone())),
                Some(_) => {
                    let mut plans = role.stat_plans.clone();
                    if let Some(plan) = plans.all_plan_base_property.get_mut(&index) {
                        plan.plan_name = name.clone();
                    }
                    Some(Outcome::Apply { plans })
                }
            }
        };
        let Some(outcome) = outcome else {
            return self.send_unknown_plan_rename(session_id);
        };
        match outcome {
            Outcome::Refused(retained) => {
                self.send_game(
                    session_id,
                    msg_id::RENAME_STAT_PLAN,
                    &PlanAttrPointNameChangeResq {
                        result: ERROR_PARAMETER,
                        plan_index: index,
                        plan_name: retained,
                    },
                );
            }
            Outcome::Apply { plans } => {
                let Some((role_id, stats)) = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                    .map(|role| (role.row.id, role.row.stats))
                else {
                    return Ok(());
                };
                let previous = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                    .and_then(|role| role.stat_plans.all_plan_base_property.get(&index))
                    .map(|plan| plan.plan_name.clone())
                    .unwrap_or_default();
                if let Err(error) = self
                    .roles
                    .save_stats_and_plans(role_id, stats, plans.encode_to_vec())
                    .await
                {
                    warn!(role = role_id, %error, "stat plan rename save failed");
                    self.send_game(
                        session_id,
                        msg_id::RENAME_STAT_PLAN,
                        &PlanAttrPointNameChangeResq {
                            result: ERROR_PARAMETER,
                            plan_index: index,
                            plan_name: previous,
                        },
                    );
                    return Ok(());
                }
                if let Some(role) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    role.stat_plans = plans;
                }
                self.send_game(
                    session_id,
                    msg_id::RENAME_STAT_PLAN,
                    &PlanAttrPointNameChangeResq {
                        result: 0,
                        plan_index: index,
                        plan_name: name,
                    },
                );
                self.send_stat_plan_sync(session_id);
            }
        }
        Ok(())
    }

    /// `TaskService.ApiError` for a rename of a plan the role does not have.
    pub(crate) fn send_unknown_plan_rename(&mut self, session_id: u64) -> Result<(), String> {
        self.send_game(
            session_id,
            msg_id::API_ERROR,
            &ApiErrorMsg {
                error_code: i64::from(ERROR_PARAMETER),
                origin_msg_id: i64::from(msg_id::RENAME_STAT_PLAN),
                ..Default::default()
            },
        );
        Ok(())
    }
}
