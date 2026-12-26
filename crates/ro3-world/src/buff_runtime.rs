//! Player stats, control states, buffs, cleanse, hymns, shields, halos, and periodic ticks.

use super::*;

impl LoopState {
    /// 31008 to the owner with the whole property list, and 31048 to the player and its
    /// viewers with the AOI attributes (`CharacterStatsService.SendStatsAsync`).
    pub(crate) fn publish_player_stats(&self, session_id: u64, show_change: bool) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let all = AllProperty {
            entity_id: role.row.id,
            propertys: role
                .properties
                .iter()
                .map(|property| Property {
                    property_id: property.idx as i32,
                    data: property.data,
                    base_data: property.base_data,
                    val: Some(ro3_proto::romsg::property::Val::Vd64(property.data as f64)),
                    ..Default::default()
                })
                .collect(),
        };
        let mut change = OnePropertyChange {
            property: Some(all),
            ..Default::default()
        };
        if show_change {
            // EAttrModType.EAttrModTypeBase: the client floats the changed attributes.
            change.attr_mod_types.push(0);
        }
        self.send_game(session_id, msg_id::ONE_PROPERTY_CHANGE, &change);
        let aoi = AoiAttrChange {
            entity_uuid: role.row.id as u64,
            property: AOI_STATS
                .iter()
                .map(|id| {
                    let value = property_value(&role.properties, *id);
                    AoIProperty {
                        idx: i64::from(*id),
                        data: value,
                        base_data: value,
                    }
                })
                .collect(),
            ..Default::default()
        };
        self.broadcast_role(role.scene, role.row.id, 0, msg_id::AOI_ATTR_CHANGE, &aoi);
    }

    /// Rebuilds the self property list from the row (allocated stats, level) after a stat
    /// change, clamping current HP/SP to the new maxima and refreshing the walk speed.
    pub(crate) fn rebuild_player_properties(&mut self, session_id: u64) {
        let data = self.world_data.data();
        let paragon_attributes = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .filter(|role| self.role_function_open(role, 71))
            .map(|role| character_growth::paragon_attributes(data, &role.growth))
            .unwrap_or_default();
        let food_attributes = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| self.life_food_attributes(role.row.id))
            .unwrap_or_default();
        let survivor_attributes = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .and_then(|role| self.survivor_match_attributes(role.row.id))
            .unwrap_or_default();
        let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        else {
            return;
        };
        let mut extra = character_growth::resonance_attributes(data, &role.items, &role.growth);
        extra.extend(paragon_attributes);
        let survivor_career = !survivor_attributes.is_empty();
        let mut properties = player_properties(
            data,
            &role.row,
            &role.items,
            &role.buffs,
            &role.equip_levels,
            &role.talent_attributes,
            &food_attributes,
            &extra,
            self.guild_tech_role_attrs
                .get(&role.row.id)
                .map_or(&[][..], Vec::as_slice),
        );
        if survivor_career {
            let raw = survivor_attributes
                .iter()
                .map(|(id, value)| (*id as i32, *value))
                .collect::<HashMap<i32, f64>>();
            let sheet = data.compute_stats(&raw);
            let extra_properties = sheet
                .data
                .iter()
                .map(|(id, value)| AoIProperty {
                    idx: i64::from(*id),
                    data: *value,
                    base_data: sheet.base_value(*id),
                })
                .collect::<Vec<_>>();
            for property in extra_properties {
                set_or_add_property(&mut properties, property.idx as i32, property.data);
            }
        }
        let max_hp = property_value(&properties, attr::MAX_HP).max(1);
        let max_sp = property_value(&properties, attr::MAX_SP).max(0);
        role.hp = role.hp.min(max_hp);
        role.sp = role.sp.min(max_sp);
        set_property(&mut properties, attr::HP, role.hp);
        set_property(&mut properties, attr::SP, role.sp);
        set_or_add_property(
            &mut properties,
            attr::SHIELD,
            live_shield(&role.buffs, self.clock.now_ms()),
        );
        let speed_cm = walk::property_speed(&properties);
        if speed_cm < role.speed_cm {
            role.allowance
                .bank(self.clock.now_instant(), walk::walk_speed(role.speed_cm));
        }
        role.speed_cm = speed_cm;
        role.properties = properties;
    }

    /// Life magic food changes permanent attributes rather than timed buffs.
    pub(crate) async fn refresh_life_food_stats(&mut self, session_id: u64) {
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, true);
        self.publish_power(session_id, false).await;
    }

    /// Ends any Lock-skill walk hold owned by this session and republishes the Walk bit.
    pub(crate) fn end_cast_walk_hold(&mut self, session_id: u64) {
        let changed = if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            let changed = role.walk_hold_until_ms != 0 || role.walk_hold_cast_id != 0;
            role.walk_hold_until_ms = 0;
            role.walk_hold_cast_id = 0;
            if changed {
                role.allowance.release(self.clock.now_instant());
            }
            changed
        } else {
            false
        };
        if changed {
            self.refresh_player_control(session_id);
        }
    }

    /// Releases only the hold belonging to this cast, so an older hit cannot unlock a newer cast.
    pub(crate) fn release_cast_walk_hold(&mut self, role_id: i64, cast_id: i64) {
        let Some(session_id) = self.role_owner.get(&role_id).copied() else {
            return;
        };
        let changed = if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            if role.walk_hold_cast_id != cast_id {
                false
            } else {
                role.walk_hold_until_ms = 0;
                role.walk_hold_cast_id = 0;
                role.allowance.release(self.clock.now_instant());
                true
            }
        } else {
            false
        };
        if changed {
            self.refresh_player_control(session_id);
        }
    }

    /// Recomputes a player's buff-derived control masks (`BuffService.RefreshControlAsync`)
    /// and publishes only an actual change. Buff placement/removal call this after the list
    /// changes, so every source shares the same state calculation as monsters.
    pub(crate) fn refresh_player_control(&mut self, session_id: u64) {
        let data = self.world_data.data().clone();
        let now = self.clock.now_ms();
        let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        else {
            return;
        };
        let previous = role.control;
        let mut next = if role.dead {
            UnitControl::default()
        } else {
            unit_control(&data, &role.buffs, now)
        };
        if !role.dead && role.walk_hold_until_ms > now {
            next.forbidden |= forbidden_mask(3);
            next.forbid_move = true;
        }
        if next == previous {
            return;
        }
        let gained = next.forbidden & !previous.forbidden;
        role.control = next;
        let role_id = role.row.id;
        let scene = role.scene;
        self.broadcast_role(
            scene,
            role_id,
            0,
            msg_id::AOI_ATTR_CHANGE,
            &AoiAttrChange {
                entity_uuid: role_id as u64,
                state_info: Some(AoiObjStateInfo {
                    data: Some(CommonBigMask {
                        values: vec![next.status],
                    }),
                }),
                forbid_info: Some(AoiObjForbidInfo {
                    data: Some(CommonBigMask {
                        values: vec![next.forbidden],
                    }),
                }),
                stagger_info: Some(AoiObjStaggerInfo {
                    stagger_mask: next.stagger,
                }),
                ..Default::default()
            },
        );
        if gained & (forbidden_mask(14) | forbidden_mask(15)) != 0 {
            self.interrupt_player_casts(session_id, role_id, scene, now);
        }
    }

    /// Ends in-flight player casts whose current phase is newly forbidden
    /// (`SkillCastingService.BreakForbiddenCastAsync`). Stun/freeze rows without the
    /// SkillChant/SkillCast ordinals deliberately leave the server-side cast running.
    pub(crate) fn interrupt_player_casts(
        &mut self,
        session_id: u64,
        role_id: i64,
        scene: i64,
        now: u64,
    ) {
        let forbidden = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.control.forbidden)
            .unwrap_or(0);
        let cancelled: Vec<i64> = self
            .pending_swings
            .iter()
            .filter(|swing| {
                swing.role == role_id
                    && forbidden
                        & forbidden_mask(if now.saturating_sub(swing.started_ms) < swing.chant_ms {
                            14
                        } else {
                            15
                        })
                        != 0
            })
            .map(|swing| swing.session_id)
            .collect();
        if cancelled.is_empty() {
            return;
        }
        self.pending_swings
            .retain(|swing| !cancelled.contains(&swing.session_id));
        self.cancel_player_casts(role_id, scene, &cancelled);
    }

    pub(crate) fn cancel_player_casts(&mut self, role_id: i64, scene: i64, cancelled: &[i64]) {
        for &cast_id in cancelled {
            self.release_cast_walk_hold(role_id, cast_id);
            self.broadcast_role(
                scene,
                role_id,
                0,
                msg_id::SKILL_END,
                &SkillEndNotify {
                    src_id: role_id,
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
    }

    /// Tells a role's scene that a buff was placed (`BuffService.AddCoreAsync`): 31104 with
    /// the `BuffInfo`, then a 31048 that carries it beside the entity.
    pub(crate) fn publish_buff_added(&mut self, session_id: u64, buff: &ActiveBuff) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let role_id = role.row.id;
        let scene = role.scene;
        let shield = live_shield(&role.buffs, self.clock.now_ms());
        let info = wire_buff(buff);
        self.broadcast_role(
            scene,
            role_id,
            0,
            msg_id::BUFF_UPDATE,
            &BuffUpdateNotify {
                unit_id: role_id,
                buffs: vec![info],
                is_view_sync: false,
            },
        );
        self.broadcast_role(
            scene,
            role_id,
            0,
            msg_id::AOI_ATTR_CHANGE,
            &AoiAttrChange {
                entity_uuid: role_id as u64,
                property: vec![AoIProperty {
                    idx: i64::from(attr::SHIELD),
                    data: shield,
                    base_data: shield,
                }],
                buff_info: Some(AoIBuffInfo {
                    add_buffs: vec![info],
                    remove_buffs: Vec::new(),
                }),
                ..Default::default()
            },
        );
        self.refresh_player_control(session_id);
    }

    /// Tells a role's scene that buffs are gone (`BuffService.RemoveAsync`): 31105 with the
    /// GUIDs, then a 31048 that removes them from the entity.
    pub(crate) fn publish_buff_removed(&mut self, session_id: u64, guids: &[i64]) {
        if guids.is_empty() {
            return;
        }
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let role_id = role.row.id;
        let scene = role.scene;
        let shield = live_shield(&role.buffs, self.clock.now_ms());
        self.broadcast_role(
            scene,
            role_id,
            0,
            msg_id::BUFF_REMOVE,
            &BuffRemoveNotify {
                unit_id: role_id,
                buff_guids: guids.to_vec(),
            },
        );
        self.broadcast_role(
            scene,
            role_id,
            0,
            msg_id::AOI_ATTR_CHANGE,
            &AoiAttrChange {
                entity_uuid: role_id as u64,
                property: vec![AoIProperty {
                    idx: i64::from(attr::SHIELD),
                    data: shield,
                    base_data: shield,
                }],
                buff_info: Some(AoIBuffInfo {
                    add_buffs: Vec::new(),
                    remove_buffs: guids.to_vec(),
                }),
                ..Default::default()
            },
        );
        self.refresh_player_control(session_id);
    }

    /// A role's effective stat sheet, equipment and live buffs included (the caster or
    /// recipient side of a buff's shield formula).
    pub(crate) fn role_sheet(&self, session_id: u64) -> Option<StatSheet> {
        let data = self.world_data.data();
        let role = self.sessions.get(&session_id)?.role.as_ref()?;
        let mut extras = equipment_and_card_attributes(data, role.row.career, &role.items);
        extras.extend(role.talent_attributes.iter().copied());
        extras.extend(self.life_food_attributes(role.row.id));
        extras.extend(buff_attributes(data, &role.buffs));
        if let Some(attrs) = self.guild_tech_role_attrs.get(&role.row.id) {
            extras.extend(attrs.iter().copied());
        }
        let progression = equipment_progression_attributes(data, &role.items, &role.equip_levels);
        let sheet = player_sheet_with_split(
            data,
            role.row.career,
            role.row.level,
            role.row.stats,
            &extras,
            &progression,
        );
        let role = self.sessions.get(&session_id)?.role.as_ref()?;
        let Some(attributes) = self.survivor_match_attributes(role.row.id) else {
            return Some(sheet);
        };
        let raw = attributes
            .into_iter()
            .map(|(id, value)| (id as i32, value))
            .collect::<HashMap<i32, f64>>();
        Some(data.compute_stats(&raw))
    }

    /// Upstream `SkillCleanse.Kinds`: Cleanse reads its status kinds from `_kLogicData`,
    /// while Antidote and Detoxify always remove the Poisoned kind.
    pub(crate) fn skill_cleanse_kinds(row: &serde_json::Value) -> Vec<i32> {
        match row
            .get("_kScriptLogic")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
        {
            "Cleanse" | "Cleanse2" => ro3_data::numbers(row, "_kLogicData")
                .into_iter()
                .map(|kind| kind as i32)
                .collect(),
            "PoisonBoom" | "jieduji" => vec![1],
            _ => Vec::new(),
        }
    }

    /// `SkillCleanse.OfKind`: copied statuses retain the kind in the first category,
    /// offset by +50 or +79 (Silence 6/56/85, Poisoned 1/51/80).
    pub(crate) fn skill_cleanses_buff(kinds: &[i32], row: &serde_json::Value) -> bool {
        let Some(kind) = ro3_data::numbers(row, "_kBuffCategory").first().copied() else {
            return false;
        };
        if !kind.is_finite() || kind < i32::MIN as f64 || kind > i32::MAX as f64 {
            return false;
        }
        let kind = kind as i32;
        ro3_data::int(row, "_iType") == 2
            && ro3_data::int(row, "_iDisperse") != 0
            && kinds
                .iter()
                .any(|wanted| *wanted == kind || *wanted + 50 == kind || *wanted + 79 == kind)
    }

    /// `SkillCleanse.Poisons`: Poisoned and its copies, regardless of `_iDisperse`.
    pub(crate) fn skill_poison_buff(row: &serde_json::Value) -> bool {
        ro3_data::int(row, "_iType") == 2
            && ro3_data::numbers(row, "_kBuffCategory")
                .first()
                .is_some_and(|kind| matches!(*kind, 1.0 | 51.0 | 80.0))
    }

    /// `ApplyFriendlyRecipientsAsync` cleanses every recipient after its buff/heal pass.
    /// Detoxify's Poisoned match is the sole exception to `_iDisperse` (`SkillCleanse.Poisons`).
    pub(crate) fn apply_skill_cleanse(&mut self, session_id: u64, row: &serde_json::Value) -> bool {
        let kinds = Self::skill_cleanse_kinds(row);
        if kinds.is_empty() {
            return false;
        }
        let poison_only = matches!(
            row.get("_kScriptLogic")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default(),
            "PoisonBoom" | "jieduji"
        );
        let data = self.world_data.data();
        let now = self.clock.now_ms();
        let guids: Vec<i64> = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                role.buffs
                    .iter()
                    .filter(|buff| {
                        buff.expire_ms > now
                            && data
                                .row("BuffConfig", i64::from(buff.config_id))
                                .is_some_and(|buff_row| {
                                    Self::skill_cleanses_buff(&kinds, buff_row)
                                        || poison_only && Self::skill_poison_buff(buff_row)
                                })
                    })
                    .map(|buff| buff.guid)
                    .collect()
            })
            .unwrap_or_default();
        if guids.is_empty() {
            return false;
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.buffs.retain(|buff| !guids.contains(&buff.guid));
        }
        self.publish_buff_removed(session_id, &guids);
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, false);
        true
    }

    /// Rolls and applies a row's `_kBuff1` to one role (`ApplyFriendlyRecipientsAsync`'s
    /// buff loop), then publishes the buffs and the stat change they bring. The caster's
    /// sheet feeds shield amounts; the recipient's sheet is the other side of the formula.
    pub(crate) fn apply_skill_buffs(
        &mut self,
        caster_session: u64,
        recipient_session: u64,
        row: &serde_json::Value,
    ) -> bool {
        let tuples = buff_tuples(row);
        if tuples.is_empty() {
            return false;
        }
        // The caster's sheet is a hit-time snapshot; the recipient's is read for each
        // placement so an earlier `_kBuff1` attribute buff can feed a later shield.
        let Some(caster_sheet) = self.role_sheet(caster_session) else {
            return false;
        };
        let Some(caster_id) = self
            .sessions
            .get(&caster_session)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return false;
        };
        let periodic_source = self
            .sessions
            .get(&caster_session)
            .and_then(|session| session.role.as_ref())
            .map(player_periodic_source);
        let data = self.world_data.data();
        let now = self.clock.now_ms();
        let mut changes = Vec::new();
        let mut rng = rand::thread_rng();
        for (id, chance, mut duration) in tuples {
            if rng.gen_range(0..10_000) < chance as i32 {
                let Some(recipient_sheet) = self.role_sheet(recipient_session) else {
                    break;
                };
                let Some(role) = self
                    .sessions
                    .get_mut(&recipient_session)
                    .and_then(|session| session.role.as_mut())
                else {
                    break;
                };
                if role.dead || role.scene_loading {
                    return false;
                }
                let recipient_id = role.row.id;
                let recipient_scene = role.scene;
                let Some(buff_row) = data.row("BuffConfig", i64::from(id)) else {
                    continue;
                };
                if caster_id != recipient_id {
                    let Some(decayed) = incoming_player_buff_duration(
                        data,
                        (recipient_id, caster_id, recipient_scene),
                        buff_row,
                        duration,
                        now,
                        &role.buffs,
                        &mut self.control_decay,
                    ) else {
                        continue;
                    };
                    duration = decayed;
                }
                let shield = shield_amount(buff_row, &caster_sheet, &recipient_sheet);
                changes.push(add_skill_buff(
                    &mut role.buffs,
                    data,
                    BuffPlacement {
                        config_id: id,
                        duration_ms: duration,
                        source_id: caster_id,
                        shield_per_pile: shield,
                        periodic_source,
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
        self.publish_buff_removed(recipient_session, &removed);
        for change in &changes {
            if let Some(buff) = &change.added {
                self.publish_buff_added(recipient_session, buff);
            }
        }
        if changes.is_empty() {
            return false;
        }
        self.rebuild_player_properties(recipient_session);
        self.publish_player_stats(recipient_session, false);
        true
    }

    /// 31104/31048 for a buff placed on a monster (`BuffService.AddSupportAsync`).
    pub(crate) fn publish_monster_buff_added(&self, uid: i64, buff: &ActiveBuff) {
        let Some(unit) = self.monsters.get(&uid) else {
            return;
        };
        let info = wire_buff(buff);
        self.broadcast_monster(
            unit.scene,
            uid,
            0,
            msg_id::BUFF_UPDATE,
            &BuffUpdateNotify {
                unit_id: uid,
                buffs: vec![info],
                is_view_sync: false,
            },
        );
        self.broadcast_monster(
            unit.scene,
            uid,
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

    /// 31105/31048 for monster buffs that expired or were replaced.
    pub(crate) fn publish_monster_buff_removed(&self, uid: i64, guids: &[i64]) {
        if guids.is_empty() {
            return;
        }
        let Some(unit) = self.monsters.get(&uid) else {
            return;
        };
        self.broadcast_monster(
            unit.scene,
            uid,
            0,
            msg_id::BUFF_REMOVE,
            &BuffRemoveNotify {
                unit_id: uid,
                buff_guids: guids.to_vec(),
            },
        );
        self.broadcast_monster(
            unit.scene,
            uid,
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

    /// Recompute and publish a monster's effective attributes and control masks after its
    /// buff list changes (`CombatService.PublishMonsterAttributesAsync`).
    pub(crate) fn refresh_monster_buffs(&mut self, uid: i64) {
        let now = self.clock.now_ms();
        let data = self.world_data.data();
        let Some(unit) = self.monsters.get(&uid) else {
            return;
        };
        let sheet = monster_stat_sheet(data, unit, now);
        let combat = monster_combat(&sheet);
        let control = unit_control(data, &unit.buffs, now);
        let scene = unit.scene;
        let property = [
            attr::ATK,
            attr::MATK,
            attr::DEF,
            attr::MDEF,
            attr::HIT,
            attr::FLEE,
            attr::CRI,
            attr::RES_CRI,
            attr::SPEED,
            attr::BASE_ASPD,
            attr::CAST_SPEED,
        ]
        .into_iter()
        .map(|id| AoIProperty {
            idx: i64::from(id),
            data: if id == attr::CAST_SPEED {
                combat.cast_speed
            } else {
                sheet.value(id)
            },
            base_data: sheet.base_value(id),
        })
        .collect();
        if let Some(unit) = self.monsters.get_mut(&uid) {
            unit.combat = combat;
            unit.control = control;
        }
        self.broadcast_monster(
            scene,
            uid,
            0,
            msg_id::AOI_ATTR_CHANGE,
            &AoiAttrChange {
                entity_uuid: uid as u64,
                property,
                state_info: Some(AoiObjStateInfo {
                    data: Some(CommonBigMask {
                        values: vec![control.status],
                    }),
                }),
                forbid_info: Some(AoiObjForbidInfo {
                    data: Some(CommonBigMask {
                        values: vec![control.forbidden],
                    }),
                }),
                stagger_info: Some(AoiObjStaggerInfo {
                    stagger_mask: control.stagger,
                }),
                ..Default::default()
            },
        );
    }

    /// Rolls a skill's `_kBuff2` onto one surviving monster (`ApplyMonsterTargetsAsync`).
    /// BuffTagConfig resistance runs before placement; control immunity refuses the row.
    pub(crate) fn apply_hostile_buffs(
        &mut self,
        caster_session: u64,
        uid: i64,
        row: &serde_json::Value,
    ) -> bool {
        let tuples = hostile_tuples(row);
        if tuples.is_empty() {
            return false;
        }
        let Some(caster_sheet) = self.role_sheet(caster_session) else {
            return false;
        };
        let (caster_id, scene, instance_id, periodic_source) = self
            .sessions
            .get(&caster_session)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                (
                    role.row.id,
                    role.scene,
                    role.instance_id,
                    Some(player_periodic_source(role)),
                )
            })
            .unwrap_or((0, 0, 0, None));
        if caster_id == 0 {
            return false;
        }
        let data = self.world_data.data();
        let now = self.clock.now_ms();
        let mut changes = Vec::new();
        for (id, chance, duration) in tuples {
            let Some(unit) = self.monsters.get(&uid).filter(|unit| {
                unit.life == MonsterLife::Alive
                    && unit.scene == scene
                    && unit.instance_id == instance_id
            }) else {
                break;
            };
            let Some(buff_row) = data.row("BuffConfig", i64::from(id)) else {
                continue;
            };
            if unit_resists_control(data, &unit.buffs, buff_row, now) {
                continue;
            }
            let target_sheet = monster_stat_sheet(data, unit, now);
            let Some((id, mut duration)) =
                hostile_buff_roll(data, id, chance, duration, &caster_sheet, &target_sheet)
            else {
                continue;
            };
            let Some(decayed) = control_decay_duration(
                data,
                scene,
                (uid, caster_id),
                buff_row,
                duration,
                now,
                &mut self.control_decay,
            ) else {
                continue;
            };
            duration = decayed;
            let Some(unit) = self.monsters.get_mut(&uid) else {
                break;
            };
            changes.push(add_buff(
                &mut unit.buffs,
                data,
                BuffPlacement {
                    config_id: id,
                    duration_ms: duration,
                    source_id: caster_id,
                    shield_per_pile: 0,
                    periodic_source,
                },
                &mut self.buff_serial,
                now,
            ));
        }
        let removed: Vec<i64> = changes
            .iter()
            .flat_map(|change| change.removed.iter().copied())
            .collect();
        self.publish_monster_buff_removed(uid, &removed);
        for change in &changes {
            if let Some(buff) = &change.added {
                self.publish_monster_buff_added(uid, buff);
            }
        }
        if changes.is_empty() {
            return false;
        }
        self.refresh_monster_buffs(uid);
        true
    }

    /// Lands a buff-only cast: `_kBuff1` on the caster and `_kBuff2` on surviving monsters.
    /// A pure hostile row reports zero-damage hits on its targets and needs no damage tuple.
    pub(crate) fn resolve_buff_swing(&mut self, swing: PendingSwing) {
        let Some(session_id) = self.role_owner.get(&swing.role).copied() else {
            return;
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        if role.dead || role.scene_loading {
            return;
        }
        let scene = role.scene;
        let instance_id = role.instance_id;
        let origin = role.pos;
        let data = self.world_data.data().clone();
        let Some(row) = data.row("SkillConfig", i64::from(swing.skill)) else {
            return;
        };
        let row = row.clone();
        let script = row
            .get("_kScriptLogic")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        if script == "Offertorium" {
            self.start_hymn(session_id, swing, &row);
        }
        let caster_only = script == "KingsGrace";
        let recipients = if !swing.area {
            if !data.skill_relation(&row, true, true) && !data.skill_relation(&row, true, false) {
                vec![(session_id, swing.role, origin)]
            } else {
                let mut recipients: Vec<(u64, i64, [f32; 3])> = self
                    .role_owner
                    .get(&swing.target)
                    .map(|session| (*session, swing.target, swing.center))
                    .into_iter()
                    .collect();
                // These locked support rows also name the caster in their text.
                if swing.role != swing.target
                    && matches!(
                        script,
                        "Heal" | "HighHeal" | "S1_Poem" | "Kyrie_Eleison" | "Aspersio"
                    )
                {
                    recipients.insert(0, (session_id, swing.role, origin));
                }
                recipients
            }
        } else {
            let radius = ro3_data::first_number(&row, "_kRange").unwrap_or(0.0) as f32 / 100.0;
            let candidates = self
                .scenes
                .get(&scene)
                .into_iter()
                .flatten()
                .filter_map(|session| {
                    let role = self.sessions.get(session)?.role.as_ref()?;
                    if role.scene != scene
                        || role.instance_id != instance_id
                        || role.dead
                        || role.scene_loading
                    {
                        return None;
                    }
                    let id = role.row.id;
                    let allowed = !caster_only && self.skill_buff_recipient(&row, swing.role, id);
                    allowed.then_some((*session, id, role.pos))
                })
                .collect();
            select_friendly_recipients(
                swing.role,
                origin,
                radius,
                ro3_data::int(&row, "_iTargetMax").max(1) as usize,
                candidates,
            )
        };
        let mut dsts = Vec::new();
        for (recipient_session, recipient_id, _) in recipients {
            if !self.skill_buff_recipient(&row, swing.role, recipient_id) {
                continue;
            }
            let changed = self.apply_skill_buffs(session_id, recipient_session, &row)
                | self.apply_skill_cleanse(recipient_session, &row);
            if changed {
                dsts.push(DamageInfo {
                    dst_id: recipient_id,
                    damage: 0,
                    damage_type: 2,
                    hit_result: DamageHitResult::Normal as i32,
                    dst_element: 1,
                    ..Default::default()
                });
            }
        }
        let victims = if swing.area {
            self.area_victims(&swing, &row, scene)
        } else {
            let range = (ro3_data::int(&row, "_iDistanceMax") as f32 / 100.0).max(0.0);
            self.monsters
                .get(&swing.target)
                .filter(|unit| {
                    unit.life == MonsterLife::Alive
                        && unit.scene == scene
                        && distance_xz(origin, unit.pos) <= range + 2.0
                })
                .map(|unit| vec![unit.uid])
                .unwrap_or_default()
        };
        for uid in victims {
            if self.apply_hostile_buffs(session_id, uid, &row) {
                dsts.push(DamageInfo {
                    dst_id: uid,
                    damage: 0,
                    hit_result: DamageHitResult::Normal as i32,
                    ..Default::default()
                });
            }
        }
        if dsts.is_empty() {
            return;
        }
        let hit = SkillHitInfo {
            src_id: swing.role,
            skill_id: swing.skill,
            show_point: 1000002,
            session_id: swing.session_id,
            src_element: 1,
            dsts,
            ..Default::default()
        };
        self.broadcast_role(scene, swing.role, 0, msg_id::SKILL_HIT, &hit);
    }

    /// C# `HymnOfDevotionAsync`: the cast's `_kDescData` supplies range, percent, flat
    /// healing and seconds. The loop starts only after the cast hit and is independent
    /// of the ordinary buff's lifetime.
    pub(crate) fn start_hymn(
        &mut self,
        session_id: u64,
        swing: PendingSwing,
        row: &serde_json::Value,
    ) {
        let desc = ro3_data::numbers(row, "_kDescData");
        if desc.len() < 4 {
            return;
        }
        let (radius, ratio, flat, seconds) = (desc[0], desc[1], desc[2], desc[3]);
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        if !radius.is_finite()
            || !ratio.is_finite()
            || !flat.is_finite()
            || !seconds.is_finite()
            || radius < 0.0
            || ratio < 0.0
            || seconds <= 0.0
        {
            return;
        }
        let now = self.clock.now_ms();
        let ends_ms = now.saturating_add((seconds * 1_000.0).min(u64::MAX as f64) as u64);
        let next_tick_ms = now.saturating_add(1_000);
        self.scene_rt.hymns.retain(|hymn| hymn.role != swing.role);
        self.scene_rt.hymns.push(ActiveHymn {
            role: swing.role,
            skill: swing.skill,
            scene_generation: role.scene_generation,
            ends_ms,
            next_tick_ms,
            radius: radius as f32,
            ratio: (ratio * 100.0).round().min(i64::MAX as f64) as i64,
            flat: flat.round().min(i64::MAX as f64) as i64,
        });
    }

    /// Reselect living, loaded, connected party members around the caster's current
    /// position every second. No target cap: C# `AlliesNear` followed by same-party.
    pub(crate) fn tick_hymns(&mut self, now: u64) {
        let due: Vec<ActiveHymn> = self
            .scene_rt
            .hymns
            .iter()
            .filter(|hymn| hymn.next_tick_ms <= now)
            .copied()
            .collect();
        for hymn in due {
            let Some(session_id) = self.role_owner.get(&hymn.role).copied() else {
                self.scene_rt
                    .hymns
                    .retain(|active| active.role != hymn.role);
                continue;
            };
            let Some(caster) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
            else {
                self.scene_rt
                    .hymns
                    .retain(|active| active.role != hymn.role);
                continue;
            };
            if caster.dead
                || caster.scene_loading
                || caster.scene_generation != hymn.scene_generation
                || now > hymn.ends_ms
            {
                self.scene_rt
                    .hymns
                    .retain(|active| active.role != hymn.role);
                continue;
            }
            let scene = caster.scene;
            let instance_id = caster.instance_id;
            let origin = caster.pos;
            let level = caster.row.level;
            let matk = property_value(&caster.properties, attr::MATK);
            let mut recipients: Vec<(u64, i64, [f32; 3])> = self
                .role_owner
                .iter()
                .filter_map(|(role_id, owner)| {
                    let role = self.sessions.get(owner)?.role.as_ref()?;
                    let id = *role_id;
                    if role.dead
                        || role.scene_loading
                        || role.scene != scene
                        || role.instance_id != instance_id
                        || distance_xz(origin, role.pos) > hymn.radius + 0.1
                        || !self.parties.buff_recipient(hymn.role, id, true, false)
                    {
                        return None;
                    }
                    Some((*owner, id, role.pos))
                })
                .collect();
            recipients.sort_by(|left, right| {
                distance_xz(origin, left.2)
                    .total_cmp(&distance_xz(origin, right.2))
                    .then_with(|| left.1.cmp(&right.1))
            });
            let Some(row) = self
                .world_data
                .data()
                .row("SkillConfig", i64::from(hymn.skill))
                .cloned()
            else {
                self.scene_rt
                    .hymns
                    .retain(|active| active.role != hymn.role);
                continue;
            };
            let mut heal_row = row;
            if let Some(object) = heal_row.as_object_mut() {
                object.insert(
                    "_kDamageParam1".into(),
                    serde_json::Value::Array(vec![serde_json::json!(hymn.ratio)]),
                );
                object.insert(
                    "_kDamageParam2".into(),
                    serde_json::Value::Array(vec![serde_json::json!(hymn.flat)]),
                );
                object.insert("_kBuff1".into(), serde_json::json!([]));
            }
            self.cast_serial += 1;
            let swing = PendingSwing {
                role: hymn.role,
                target: recipients
                    .first()
                    .map_or(hymn.role, |recipient| recipient.1),
                skill: hymn.skill,
                session_id: self.cast_serial,
                at_ms: now,
                heal: true,
                buff: false,
                area: false,
                center: origin,
                face: 0.0,
                started_ms: now,
                chant_ms: 0,
            };
            self.apply_heal_swing(
                swing, &heal_row, scene, origin, matk, level, recipients, true,
            );
            if now + 1_000 <= hymn.ends_ms {
                if let Some(active) = self
                    .scene_rt
                    .hymns
                    .iter_mut()
                    .find(|active| active.role == hymn.role)
                {
                    active.next_tick_ms = now + 1_000;
                }
            } else {
                self.scene_rt
                    .hymns
                    .retain(|active| active.role != hymn.role);
            }
        }
    }

    pub(crate) fn cancel_role_hymns(&mut self, role_id: i64) {
        self.scene_rt.hymns.retain(|hymn| hymn.role != role_id);
    }

    /// 31332: a role drops one of its own buffs (`BuffService.RemoveByRequestAsync`); only a
    /// current GUID whose `BuffConfig._iHandRemove` is set succeeds.
    pub(crate) fn remove_buff(&mut self, session_id: u64, body: &[u8]) {
        let Ok(req) = ClientRemoveBuffReq::decode(body) else {
            return;
        };
        let data = self.world_data.data();
        let now = self.clock.now_ms();
        let removable = {
            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
            else {
                return;
            };
            role.buffs
                .iter()
                .find(|buff| buff.guid == req.buff_guid && buff.expire_ms > now)
                .and_then(|buff| data.row("BuffConfig", i64::from(buff.config_id)))
                .is_some_and(|row| ro3_data::int(row, "_iHandRemove") != 0)
        };
        let result = if removable { 0 } else { ERROR_PARAMETER };
        self.send_game(
            session_id,
            msg_id::REMOVE_BUFF,
            &ClientRemoveBuffRsp {
                result,
                buff_guid: req.buff_guid,
            },
        );
        if !removable {
            return;
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            if let Some(index) = role
                .buffs
                .iter()
                .position(|buff| buff.guid == req.buff_guid)
            {
                role.buffs.remove(index);
            }
        }
        self.publish_buff_removed(session_id, &[req.buff_guid]);
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, false);
    }

    /// Positive HP damage breaks Freeze/Petrify/Sleep and Lex Aeterna, then applies the
    /// broken row's `_kLogicData [buff, duration]` under the same source
    /// (`BuffService.BreakHitControlsAsync`). Shield-only and lethal hits do not break them.
    pub(crate) fn break_player_hit_controls(&mut self, session_id: u64) {
        let data = self.world_data.data().clone();
        let now = self.clock.now_ms();
        let broken: Vec<ActiveBuff> = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                role.buffs
                    .iter()
                    .filter(|buff| buff_breaks_on_damage(buff))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if broken.is_empty() {
            return;
        }
        let guids: Vec<i64> = broken.iter().map(|buff| buff.guid).collect();
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.buffs.retain(|buff| !guids.contains(&buff.guid));
        }
        self.publish_buff_removed(session_id, &guids);
        let mut followups = Vec::new();
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            for buff in broken {
                let Some(row) = data.row("BuffConfig", i64::from(buff.config_id)) else {
                    continue;
                };
                let next = ro3_data::numbers(row, "_kLogicData");
                if next.len() != 2 || next[1] <= 0.0 {
                    continue;
                }
                followups.push(add_buff(
                    &mut role.buffs,
                    &data,
                    BuffPlacement {
                        config_id: next[0] as i32,
                        duration_ms: next[1] as i64,
                        source_id: buff.source_id,
                        shield_per_pile: 0,
                        periodic_source: buff.periodic_source,
                    },
                    &mut self.buff_serial,
                    now,
                ));
            }
        }
        for change in &followups {
            if let Some(buff) = &change.added {
                self.publish_buff_added(session_id, buff);
            }
        }
        if followups.iter().any(|change| change.added.is_some()) {
            self.rebuild_player_properties(session_id);
            self.publish_player_stats(session_id, false);
        }
    }

    /// The monster-side hit-break path, including the same source-owned follow-up buff.
    pub(crate) fn break_monster_hit_controls(&mut self, uid: i64) {
        let data = self.world_data.data().clone();
        let now = self.clock.now_ms();
        let broken: Vec<ActiveBuff> = self
            .monsters
            .get(&uid)
            .map(|unit| {
                unit.buffs
                    .iter()
                    .filter(|buff| buff_breaks_on_damage(buff))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if broken.is_empty() {
            return;
        }
        let guids: Vec<i64> = broken.iter().map(|buff| buff.guid).collect();
        if let Some(unit) = self.monsters.get_mut(&uid) {
            unit.buffs.retain(|buff| !guids.contains(&buff.guid));
        }
        self.publish_monster_buff_removed(uid, &guids);
        let mut followups = Vec::new();
        if let Some(unit) = self.monsters.get_mut(&uid) {
            for buff in broken {
                let Some(row) = data.row("BuffConfig", i64::from(buff.config_id)) else {
                    continue;
                };
                let next = ro3_data::numbers(row, "_kLogicData");
                if next.len() != 2 || next[1] <= 0.0 {
                    continue;
                }
                followups.push(add_buff(
                    &mut unit.buffs,
                    &data,
                    BuffPlacement {
                        config_id: next[0] as i32,
                        duration_ms: next[1] as i64,
                        source_id: buff.source_id,
                        shield_per_pile: 0,
                        periodic_source: buff.periodic_source,
                    },
                    &mut self.buff_serial,
                    now,
                ));
            }
        }
        for change in &followups {
            if let Some(buff) = &change.added {
                self.publish_monster_buff_added(uid, buff);
            }
        }
        self.refresh_monster_buffs(uid);
    }

    /// Scene departure drops `_iSceneClear` rows before the viewer list changes
    /// (`BuffService.ClearOnSceneAsync`). Other buffs keep their remaining lifetime.
    pub(crate) fn clear_player_scene_buffs(&mut self, session_id: u64) {
        self.end_cast_walk_hold(session_id);
        let blessing_buffs = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .and_then(|role| self.realm_attempts.get(&role.instance_id))
            .map(|attempt| dungeon_specials::realm_blessing_buffs(Some(&attempt.blessing)))
            .unwrap_or_default();
        // Scene departure clears the Lope button row. The director reconciles
        // dispels/expiry on its next tick; departure also drops the cached form
        // and airtime immediately so a later scene load can publish them afresh.
        self.melody_lope_form.remove(&session_id);
        self.melody_lope_air.remove(&session_id);
        self.clear_guild_challenge_melody_staff_form(session_id);
        self.sync_guild_challenge_chaos_court_forms(session_id);
        if let Some((role_id, scene)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| (role.row.id, role.scene))
        {
            let mut mechanics = std::mem::take(&mut self.dungeon_rt.scripted_mechanics);
            mechanics.clear_player(role_id, self, scene);
            self.dungeon_rt.scripted_mechanics = mechanics;
        }
        let data = self.world_data.data().clone();
        let guids: Vec<i64> = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                role.buffs
                    .iter()
                    .filter(|buff| {
                        blessing_buffs.contains(&buff.config_id)
                            || data
                                .row("BuffConfig", i64::from(buff.config_id))
                                .is_some_and(row_clears_on_scene)
                    })
                    .map(|buff| buff.guid)
                    .collect()
            })
            .unwrap_or_default();
        if guids.is_empty() {
            return;
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.buffs.retain(|buff| !guids.contains(&buff.guid));
        }
        self.publish_buff_removed(session_id, &guids);
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, false);
    }

    /// Death drops the rows marked `_iDeadClear` (`BuffService.ClearOnDeathAsync`). The
    /// buff-removal publication also clears any control masks while the role is dead.
    pub(crate) fn clear_player_death_buffs(&mut self, session_id: u64) {
        self.end_cast_walk_hold(session_id);
        let data = self.world_data.data().clone();
        let identity = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| (role.row.id, role.scene));
        if let Some((role_id, scene)) = identity {
            let mut mechanics = std::mem::take(&mut self.dungeon_rt.scripted_mechanics);
            mechanics.clear_player(role_id, self, scene);
            self.dungeon_rt.scripted_mechanics = mechanics;
            self.cancel_role_hymns(role_id);
            let cancelled: Vec<i64> = self
                .pending_swings
                .iter()
                .filter(|swing| swing.role == role_id)
                .map(|swing| swing.session_id)
                .collect();
            self.pending_swings.retain(|swing| swing.role != role_id);
            self.cancel_player_casts(role_id, scene, &cancelled);
        }
        let guids: Vec<i64> = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| {
                role.buffs
                    .iter()
                    .filter(|buff| {
                        data.row("BuffConfig", i64::from(buff.config_id))
                            .is_some_and(|row| ro3_data::int(row, "_iDeadClear") != 0)
                    })
                    .map(|buff| buff.guid)
                    .collect()
            })
            .unwrap_or_default();
        if guids.is_empty() {
            self.refresh_player_control(session_id);
            return;
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.buffs.retain(|buff| !guids.contains(&buff.guid));
        }
        self.publish_buff_removed(session_id, &guids);
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, false);
    }

    /// Consumes the role's live shields before HP (`BuffService.AbsorbAsync`): older GUIDs
    /// first; a magic hit passes shields that absorb physical damage only. A fully spent
    /// buff is removed and published; a partial one keeps its remainder. Returns what is
    /// left of the hit.
    pub(crate) fn absorb_player_shield(
        &mut self,
        session_id: u64,
        damage: i64,
        magic: bool,
    ) -> i64 {
        if damage <= 0 {
            return 0;
        }
        let now = self.clock.now_ms();
        let data = self.world_data.data();
        let original = damage;
        let mut damage = damage;
        let mut spent = Vec::new();
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            let mut order: Vec<usize> = role
                .buffs
                .iter()
                .enumerate()
                .filter(|(_, buff)| {
                    buff.shield > 0
                        && buff.expire_ms > now
                        && !(magic && shield_physical_only(data, buff.config_id))
                })
                .map(|(index, _)| index)
                .collect();
            order.sort_by_key(|&index| role.buffs[index].guid);
            for index in order {
                if damage == 0 {
                    break;
                }
                let buff = &mut role.buffs[index];
                let absorbed = damage.min(buff.shield);
                damage -= absorbed;
                buff.shield -= absorbed;
                if buff.shield == 0 {
                    spent.push(buff.guid);
                }
            }
            if !spent.is_empty() {
                role.buffs.retain(|buff| !spent.contains(&buff.guid));
            }
        }
        if !spent.is_empty() || damage < original {
            self.publish_buff_removed(session_id, &spent);
            self.rebuild_player_properties(session_id);
            self.publish_player_stats(session_id, false);
        }
        damage
    }

    pub(crate) fn absorb_tower_pet_shield(&mut self, uid: i64, damage: i64, magic: bool) -> i64 {
        if damage <= 0 {
            return 0;
        }
        let data = self.world_data.data();
        let now = self.clock.now_ms();
        let mut remaining = damage;
        let mut spent = Vec::new();
        if let Some(pet) = self.tower_pets.get_mut(&uid) {
            let mut order = pet
                .buffs
                .iter()
                .enumerate()
                .filter(|(_, buff)| {
                    buff.shield > 0
                        && buff.expire_ms > now
                        && !(magic && shield_physical_only(data, buff.config_id))
                })
                .map(|(index, _)| index)
                .collect::<Vec<_>>();
            order.sort_by_key(|index| pet.buffs[*index].guid);
            for index in order {
                let buff = &mut pet.buffs[index];
                let absorbed = remaining.min(buff.shield);
                remaining -= absorbed;
                buff.shield -= absorbed;
                if buff.shield == 0 {
                    spent.push(buff.guid);
                }
                if remaining == 0 {
                    break;
                }
            }
            pet.buffs.retain(|buff| !spent.contains(&buff.guid));
        }
        if !spent.is_empty() || remaining < damage {
            self.refresh_tower_pet_stats(uid);
            self.publish_tower_pet_buff_removed(uid, &spent);
        }
        remaining
    }

    pub(crate) fn apply_tower_pet_support_resistance_to_pet(
        &self,
        uid: i64,
        damage: i64,
        row: Option<&serde_json::Value>,
        fallback_element: i32,
    ) -> i64 {
        let Some(pet) = self.tower_pets.get(&uid) else {
            return damage;
        };
        let now = self.clock.now_ms();
        let changes = pet
            .buffs
            .iter()
            .filter(|buff| {
                buff.expire_ms > now
                    && (tower_pets::UID_BASE..tower_pets::UID_LIMIT).contains(&buff.source_id)
            })
            .flat_map(|buff| {
                self.world_data
                    .data()
                    .row("BuffConfig", i64::from(buff.config_id))
                    .into_iter()
                    .flat_map(|row| ro3_data::pairs(row, "_kChangeAttri"))
                    .map(|(id, value)| (id as i32, value * f64::from(buff.pile)))
            })
            .collect::<Vec<_>>();
        tower_pets::support_resistance(damage, &changes, row, fallback_element)
    }

    pub(crate) fn apply_tower_pet_support_resistance(
        &self,
        session_id: u64,
        damage: i64,
        skill: Option<&HitSkill>,
    ) -> i64 {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return damage;
        };
        let now = self.clock.now_ms();
        let changes = role
            .buffs
            .iter()
            .filter(|buff| {
                buff.expire_ms > now
                    && (tower_pets::UID_BASE..tower_pets::UID_LIMIT).contains(&buff.source_id)
            })
            .flat_map(|buff| {
                self.world_data
                    .data()
                    .row("BuffConfig", i64::from(buff.config_id))
                    .into_iter()
                    .flat_map(|row| ro3_data::pairs(row, "_kChangeAttri"))
                    .map(|(id, value)| (id, value * f64::from(buff.pile)))
            })
            .collect::<Vec<_>>();
        let row = skill.and_then(|skill| {
            self.world_data
                .data()
                .row("SkillConfig", i64::from(skill.skill_id))
        });
        tower_pets::support_resistance(
            damage,
            &changes
                .into_iter()
                .map(|(id, value)| (id as i32, value))
                .collect::<Vec<_>>(),
            row,
            skill.map_or(1, |skill| skill.element),
        )
    }

    /// Registers carried auras, then reconciles only those whose cadence is due.
    pub(crate) fn tick_halos(&mut self, now: u64) {
        let data = self.world_data.data();
        for (session_id, session) in &self.sessions {
            let Some(role) = session.role.as_ref() else {
                continue;
            };
            for buff in &role.buffs {
                let Some(rule) = data
                    .row("BuffConfig", i64::from(buff.config_id))
                    .and_then(|row| halo_rule(data, row))
                else {
                    continue;
                };
                self.scene_rt
                    .halos
                    .entry(buff.guid)
                    .or_insert_with(|| HaloState {
                        carrier_session: *session_id,
                        carrier_id: role.row.id,
                        guid: buff.guid,
                        rule,
                        next_ms: now,
                        affected: HashSet::new(),
                    });
            }
        }
        let lost: Vec<i64> = self
            .scene_rt
            .halos
            .iter()
            .filter(|(_, halo)| {
                self.sessions
                    .get(&halo.carrier_session)
                    .and_then(|session| session.role.as_ref())
                    .is_none_or(|role| {
                        role.row.id != halo.carrier_id
                            || role.dead
                            || role.scene_loading
                            || !role
                                .buffs
                                .iter()
                                .any(|buff| buff.guid == halo.guid && buff.expire_ms > now)
                    })
            })
            .map(|(guid, _)| *guid)
            .collect();
        for guid in lost {
            if let Some(halo) = self.scene_rt.halos.remove(&guid) {
                self.reconcile_halo(halo, HashSet::new(), 0, now);
            }
        }
        let due: Vec<i64> = self
            .scene_rt
            .halos
            .iter()
            .filter(|(_, halo)| now >= halo.next_ms)
            .map(|(guid, _)| *guid)
            .collect();
        for guid in due {
            let Some(mut halo) = self.scene_rt.halos.remove(&guid) else {
                continue;
            };
            halo.next_ms = now + halo.rule.tick_ms;
            let Some(role) = self
                .sessions
                .get(&halo.carrier_session)
                .and_then(|session| session.role.as_ref())
            else {
                self.reconcile_halo(halo, HashSet::new(), 0, now);
                continue;
            };
            let Some(carried) = role.buffs.iter().find(|buff| buff.guid == halo.guid) else {
                self.reconcile_halo(halo, HashSet::new(), 0, now);
                continue;
            };
            let scene = role.scene;
            let instance_id = role.instance_id;
            let origin = role.pos;
            let carrier_id = role.row.id;
            let players = self
                .scenes
                .get(&scene)
                .into_iter()
                .flatten()
                .filter_map(|session_id| {
                    let role = self.sessions.get(session_id)?.role.as_ref()?;
                    (role.scene == scene
                        && role.instance_id == instance_id
                        && !role.dead
                        && !role.scene_loading)
                        .then_some((*session_id, role.row.id, role.pos))
                })
                .collect();
            let monsters = self
                .monsters
                .values()
                .filter(|unit| {
                    unit.scene == scene
                        && unit.instance_id == instance_id
                        && unit.life == MonsterLife::Alive
                })
                .map(|unit| (unit.uid, unit.pos))
                .collect();
            let desired = select_halo_targets(carrier_id, origin, &halo.rule, players, monsters)
                .into_iter()
                .collect();
            let remaining = carried.expire_ms.saturating_sub(now);
            let duration =
                remaining.clamp(halo.rule.tick_ms.saturating_mul(3), i64::MAX as u64) as i64;
            self.reconcile_halo(halo, desired, duration, now);
        }
    }

    pub(crate) fn reconcile_halo(
        &mut self,
        mut halo: HaloState,
        desired: HashSet<HaloTarget>,
        duration: i64,
        now: u64,
    ) {
        for target in halo.affected.iter().copied() {
            if !desired.contains(&target) {
                self.remove_halo_target(target, halo.carrier_id, &halo.rule.applied);
            }
        }
        let refresh_before = now.saturating_add(halo.rule.tick_ms.saturating_mul(2));
        for &target in &desired {
            let holds = self.halo_target_buffs(target).is_some_and(|buffs| {
                halo.rule.applied.iter().all(|id| {
                    buffs
                        .iter()
                        .any(|buff| buff.config_id == *id && buff.expire_ms > refresh_before)
                })
            });
            if !halo.affected.contains(&target) || stacks_every_tick(&halo.rule) || !holds {
                let source = self
                    .sessions
                    .get(&halo.carrier_session)
                    .and_then(|session| session.role.as_ref())
                    .map(player_periodic_source);
                self.give_halo_target(
                    target,
                    halo.carrier_id,
                    &halo.rule,
                    duration,
                    source,
                    refresh_before,
                );
            }
        }
        halo.affected = desired;
        if duration > 0 {
            self.scene_rt.halos.insert(halo.guid, halo);
        }
    }

    pub(crate) fn halo_target_buffs(&self, target: HaloTarget) -> Option<&[ActiveBuff]> {
        match target {
            HaloTarget::Player(id) => self
                .role_owner
                .get(&id)
                .and_then(|session| self.sessions.get(session))
                .and_then(|session| session.role.as_ref())
                .map(|role| role.buffs.as_slice()),
            HaloTarget::Monster(id) => self.monsters.get(&id).map(|unit| unit.buffs.as_slice()),
        }
    }

    pub(crate) fn remove_halo_target(&mut self, target: HaloTarget, source: i64, applied: &[i32]) {
        match target {
            HaloTarget::Player(id) => {
                let Some(session_id) = self.role_owner.get(&id).copied() else {
                    return;
                };
                let guids = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                    .map(|role| {
                        role.buffs
                            .iter()
                            .filter(|buff| {
                                buff.source_id == source && applied.contains(&buff.config_id)
                            })
                            .map(|buff| buff.guid)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                if guids.is_empty() {
                    return;
                }
                if let Some(role) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    role.buffs.retain(|buff| !guids.contains(&buff.guid));
                }
                self.publish_buff_removed(session_id, &guids);
                self.rebuild_player_properties(session_id);
                self.publish_player_stats(session_id, false);
            }
            HaloTarget::Monster(id) => {
                let Some(unit) = self.monsters.get(&id) else {
                    return;
                };
                let guids: Vec<i64> = unit
                    .buffs
                    .iter()
                    .filter(|buff| buff.source_id == source && applied.contains(&buff.config_id))
                    .map(|buff| buff.guid)
                    .collect();
                if guids.is_empty() {
                    return;
                }
                if let Some(unit) = self.monsters.get_mut(&id) {
                    unit.buffs.retain(|buff| !guids.contains(&buff.guid));
                }
                self.publish_monster_buff_removed(id, &guids);
                self.refresh_monster_buffs(id);
            }
        }
    }

    pub(crate) fn give_halo_target(
        &mut self,
        target: HaloTarget,
        source_id: i64,
        rule: &HaloRule,
        duration: i64,
        source: Option<PeriodicSource>,
        refresh_before: u64,
    ) {
        if duration <= 0 {
            return;
        }
        let applied = &rule.applied;
        let data = self.world_data.data().clone();
        let now = self.clock.now_ms();
        match target {
            HaloTarget::Player(id) => {
                let Some(session_id) = self.role_owner.get(&id).copied() else {
                    return;
                };
                let Some(role) = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                else {
                    return;
                };
                if role.dead || role.scene_loading {
                    return;
                }
                let mut changes = Vec::new();
                if let Some(role) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    for &config_id in applied {
                        if !stacks_every_tick(rule)
                            && role.buffs.iter().any(|buff| {
                                buff.config_id == config_id && buff.expire_ms > refresh_before
                            })
                        {
                            continue;
                        }
                        let Some(buff_row) = data.row("BuffConfig", i64::from(config_id)) else {
                            continue;
                        };
                        let mut duration = duration;
                        if source_id != id {
                            let Some(decayed) = incoming_player_buff_duration(
                                &data,
                                (id, source_id, role.scene),
                                buff_row,
                                duration,
                                now,
                                &role.buffs,
                                &mut self.control_decay,
                            ) else {
                                continue;
                            };
                            duration = decayed;
                        }
                        changes.push(add_buff(
                            &mut role.buffs,
                            &data,
                            BuffPlacement {
                                config_id,
                                duration_ms: duration,
                                source_id,
                                shield_per_pile: 0,
                                periodic_source: source,
                            },
                            &mut self.buff_serial,
                            now,
                        ));
                    }
                }
                self.publish_halo_player_changes(session_id, changes);
            }
            HaloTarget::Monster(id) => {
                if !self
                    .monsters
                    .get(&id)
                    .is_some_and(|unit| unit.life == MonsterLife::Alive)
                {
                    return;
                }
                let mut changes = Vec::new();
                let mut kings_grace_stun = false;
                if let Some(unit) = self.monsters.get_mut(&id) {
                    for &config_id in applied {
                        if !stacks_every_tick(rule)
                            && unit.buffs.iter().any(|buff| {
                                buff.config_id == config_id && buff.expire_ms > refresh_before
                            })
                        {
                            continue;
                        }
                        let Some(buff_row) = data.row("BuffConfig", i64::from(config_id)) else {
                            continue;
                        };
                        if unit_resists_control(&data, &unit.buffs, buff_row, now) {
                            continue;
                        }
                        let mut duration = duration;
                        if source_id != id {
                            let Some(decayed) = control_decay_duration(
                                &data,
                                unit.scene,
                                (id, source_id),
                                buff_row,
                                duration,
                                now,
                                &mut self.control_decay,
                            ) else {
                                continue;
                            };
                            duration = decayed;
                        }
                        changes.push(add_buff(
                            &mut unit.buffs,
                            &data,
                            BuffPlacement {
                                config_id,
                                duration_ms: duration,
                                source_id,
                                shield_per_pile: 0,
                                periodic_source: source,
                            },
                            &mut self.buff_serial,
                            now,
                        ));
                    }
                    kings_grace_stun =
                        stacks_every_tick(rule) && kings_grace_piles(&unit.buffs, now) >= 5;
                }
                let removed: Vec<i64> = changes
                    .iter()
                    .flat_map(|change| change.removed.iter().copied())
                    .collect();
                self.publish_monster_buff_removed(id, &removed);
                for change in &changes {
                    if let Some(buff) = &change.added {
                        self.publish_monster_buff_added(id, buff);
                    }
                }
                self.refresh_monster_buffs(id);
                if kings_grace_stun {
                    self.remove_halo_target(target, source_id, applied);
                    self.apply_kings_grace_stun(id, source_id, source, now);
                }
            }
        }
    }

    /// King's Grace turns its fifth Slow pile into a one-second Stun and removes only
    /// this carrier's Slow (`BuffService.GiveAuraAsync`).
    pub(crate) fn apply_kings_grace_stun(
        &mut self,
        uid: i64,
        source_id: i64,
        source: Option<PeriodicSource>,
        now: u64,
    ) {
        let data = self.world_data.data().clone();
        let Some(unit) = self.monsters.get_mut(&uid) else {
            return;
        };
        let Some(row) = data.row("BuffConfig", 901_601) else {
            return;
        };
        if unit_resists_control(&data, &unit.buffs, row, now) {
            return;
        }
        let Some(duration) = control_decay_duration(
            &data,
            unit.scene,
            (uid, source_id),
            row,
            1_000,
            now,
            &mut self.control_decay,
        ) else {
            return;
        };
        let change = add_buff(
            &mut unit.buffs,
            &data,
            BuffPlacement {
                config_id: 901_601,
                duration_ms: duration,
                source_id,
                shield_per_pile: 0,
                periodic_source: source,
            },
            &mut self.buff_serial,
            now,
        );
        if let Some(buff) = change.added {
            self.publish_monster_buff_added(uid, &buff);
        }
        self.refresh_monster_buffs(uid);
    }

    pub(crate) fn publish_halo_player_changes(
        &mut self,
        session_id: u64,
        changes: Vec<BuffChange>,
    ) {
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

    /// Due periodic damage/heals, before the expiry sweep (`BuffService.TickPeriodic`).
    /// The rule and applier snapshot stay attached to the buff, so removing it stops ticks.
    pub(crate) fn tick_periodic(&mut self, now: u64) {
        let data = self.world_data.data().clone();
        let data = data.as_ref();
        let heal_done: HashMap<u64, i64> = self
            .sessions
            .iter()
            .filter_map(|(session, state)| {
                let role = state.role.as_ref()?;
                Some((
                    *session,
                    healing_bonus(&role.properties, 207) + healing_bonus(&role.properties, 1207),
                ))
            })
            .collect();
        let mut players = Vec::new();
        for (session_id, session) in self.sessions.iter_mut() {
            let Some(role) = session
                .role
                .as_mut()
                .filter(|role| !role.dead && !role.scene_loading)
            else {
                continue;
            };
            for buff in &mut role.buffs {
                let Some(rule) = data
                    .row("BuffConfig", i64::from(buff.config_id))
                    .and_then(|row| periodic_rule(data, row))
                else {
                    continue;
                };
                if !periodic_due(buff, rule, now) {
                    continue;
                }
                let amount = match rule.kind {
                    PeriodicKind::Heal => {
                        let base = property_value(&role.properties, rule.heal_attr);
                        let mut amount =
                            periodic_heal_amount(base, rule.heal_ratio, rule.heal_flat)
                                .saturating_mul(i64::from(buff.pile.max(1)));
                        let received = healing_bonus(&role.properties, 208)
                            + healing_bonus(&role.properties, 1208);
                        let done = buff
                            .periodic_source
                            .and_then(|source| self.role_owner.get(&source.uid))
                            .and_then(|session| heal_done.get(session))
                            .copied()
                            .unwrap_or(0);
                        amount = modified_healing_amount(amount, done, received);
                        amount
                    }
                    PeriodicKind::Damage => {
                        let Some(source) = buff.periodic_source else {
                            continue;
                        };
                        let defender = DefenderStats {
                            def: property_value(&role.properties, attr::DEF),
                            mdef: property_value(&role.properties, attr::MDEF),
                            flee: property_value(&role.properties, attr::FLEE),
                            res_cri: property_value(&role.properties, attr::RES_CRI),
                            attributes: Default::default(),
                            race: 0,
                            element: 0,
                            size: 0,
                            kind: Default::default(),
                        };
                        periodic_damage_amount(source, defender, rule, buff.pile, data, 1)
                    }
                };
                players.push((*session_id, buff.clone(), rule, amount));
            }
        }
        let mut monsters = Vec::new();
        for unit in self.monsters.values_mut() {
            if unit.life != MonsterLife::Alive {
                continue;
            }
            for buff in &mut unit.buffs {
                let Some(rule) = data
                    .row("BuffConfig", i64::from(buff.config_id))
                    .and_then(|row| periodic_rule(data, row))
                else {
                    continue;
                };
                let PeriodicKind::Damage = rule.kind else {
                    continue;
                };
                let Some(source) = buff.periodic_source else {
                    continue;
                };
                if periodic_due(buff, rule, now) {
                    let defender = DefenderStats {
                        def: unit.combat.def,
                        mdef: unit.combat.mdef,
                        flee: unit.combat.flee,
                        res_cri: unit.combat.res_cri,
                        attributes: Default::default(),
                        race: 0,
                        element: 0,
                        size: 0,
                        kind: Default::default(),
                    };
                    monsters.push((
                        unit.uid,
                        buff.clone(),
                        rule,
                        periodic_damage_amount(
                            source,
                            defender,
                            rule,
                            buff.pile,
                            data,
                            unit.template.element,
                        ),
                    ));
                }
            }
        }
        for (session_id, buff, rule, amount) in players {
            self.apply_periodic_player(session_id, &buff, rule, amount);
        }
        for (uid, buff, rule, amount) in monsters {
            self.apply_periodic_monster(uid, &buff, rule, amount);
        }
    }

    pub(crate) fn apply_periodic_player(
        &mut self,
        session_id: u64,
        buff: &ActiveBuff,
        rule: PeriodicRule,
        amount: i64,
    ) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let role_id = role.row.id;
        let scene = role.scene;
        let instance_id = role.instance_id;
        let heal = matches!(rule.kind, PeriodicKind::Heal);
        let max_hp = property_value(&role.properties, attr::MAX_HP).max(1);
        let source_id = if heal {
            role_id
        } else {
            buff.periodic_source.map_or(0, |source| source.uid)
        };
        let mut amount = amount;
        let shield_damage = if heal {
            amount = amount.min((max_hp - role.hp).max(0));
            0
        } else {
            let before = amount;
            amount = self.absorb_player_shield(session_id, amount, rule.magic);
            before - amount
        };
        if amount == 0 && shield_damage == 0 {
            return;
        }
        if heal {
            self.record_territory_stat(instance_id, role_id, 2, amount);
        } else {
            self.record_territory_stat(instance_id, role_id, 1, amount);
        }
        let (dead, newly_dead) = {
            let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            else {
                return;
            };
            role.hp = if heal {
                (role.hp + amount).min(max_hp)
            } else {
                (role.hp - amount).max(0)
            };
            let was_dead = role.dead;
            role.dead = !heal && role.hp == 0;
            if role.dead && !was_dead {
                role.revive_deadline_ms = self.clock.now_ms() + 30_000;
            }
            set_property(&mut role.properties, attr::HP, role.hp);
            (role.dead, role.dead && !was_dead)
        };
        if newly_dead {
            self.record_territory_stat(instance_id, role_id, 4, 1);
        }
        if !heal {
            self.last_combat_ms.insert(role_id, self.clock.now_ms());
        }
        let hit = SkillHitInfo {
            src_id: source_id,
            skill_id: 0,
            show_point: 0,
            session_id: 0,
            src_element: rule.element,
            dsts: vec![DamageInfo {
                dst_id: role_id,
                damage: amount,
                damage_type: if heal { 1 } else { 0 },
                sheild_damage: shield_damage,
                hit_result: DamageHitResult::Normal as i32,
                dst_element: 1,
                is_dead: dead,
                ..Default::default()
            }],
            ..Default::default()
        };
        self.broadcast_unit(scene, source_id, 0, msg_id::SKILL_HIT, &hit);
        self.publish_hp_sp(session_id);
        if dead {
            if let Some(state) = self.wild_afk.get_mut(&role_id) {
                state.suspend_at_transition(self.clock.now_ms());
            }
            self.clear_player_death_buffs(session_id);
            if !heal && newly_dead {
                self.casual_player_died(session_id);
            }
            self.publish_life_state(session_id, true);
            self.send_revive_info(session_id, true);
        } else if !heal && amount > 0 {
            self.break_player_hit_controls(session_id);
        }
    }

    pub(crate) fn apply_periodic_monster(
        &mut self,
        uid: i64,
        buff: &ActiveBuff,
        rule: PeriodicRule,
        amount: i64,
    ) {
        let Some(source) = buff.periodic_source else {
            return;
        };
        let Some(session_id) = self.role_owner.get(&source.uid).copied() else {
            return;
        };
        let Some(unit) = self
            .monsters
            .get(&uid)
            .filter(|unit| unit.life == MonsterLife::Alive)
        else {
            return;
        };
        if self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_none_or(|role| role.dead || role.scene_loading || role.scene != unit.scene)
        {
            return;
        }
        let scene = unit.scene;
        let scene_entry = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.scene_entry)
            .unwrap_or(0);
        let instance_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map_or(0, |role| role.instance_id);
        let template = unit.template.clone();
        let now = self.clock.now_ms();
        let amount = self.guild_challenge_damage_for_session(instance_id, uid, session_id, amount);
        let hp = unit.hp.saturating_sub(amount);
        if amount > 0 {
            self.record_territory_stat(instance_id, source.uid, 0, amount);
        }
        let hit = SkillHitInfo {
            src_id: source.uid,
            skill_id: 0,
            show_point: 0,
            session_id: 0,
            src_element: rule.element,
            dsts: vec![DamageInfo {
                dst_id: uid,
                damage: amount,
                hit_result: DamageHitResult::Normal as i32,
                dst_element: template.element,
                is_dead: hp == 0,
                ..Default::default()
            }],
            ..Default::default()
        };
        self.broadcast_monster(scene, source.uid, 0, msg_id::SKILL_HIT, &hit);
        if hp == 0 {
            if !self.guild_challenge_whale_back_script_spawned(instance_id, uid)
                && !self.melody_script_unit(instance_id, uid)
                && !self.guild_challenge_chaos_script_unit(instance_id, uid)
            {
                self.pending_kill_rewards.push(PendingKill {
                    role: source.uid,
                    monster_uid: uid,
                    npc_id: template.npc_id,
                    monster_level: template.level,
                    scene_entry,
                    mvp: self.monsters.get(&uid).and_then(|unit| unit.mvp),
                });
            }
            self.kill_monster(uid, now);
            return;
        }
        if let Some(unit) = self.monsters.get_mut(&uid) {
            unit.hp = hp;
        }
        self.broadcast_monster(
            scene,
            uid,
            0,
            msg_id::AOI_ATTR_CHANGE,
            &monster_hp_change(uid, hp),
        );
        self.add_hatred(uid, source.uid, amount, now);
        self.guild_challenge_damage_committed(instance_id);
        if amount > 0 {
            self.break_monster_hit_controls(uid);
        }
    }

    /// Drops buffs whose time is up (`BuffService.Tick`'s expiry sweep) and publishes each
    /// removal with its attribute change.
    pub(crate) fn tick_buffs(&mut self) {
        let now = self.clock.now_ms();
        let expired_holds: Vec<u64> = self
            .sessions
            .iter()
            .filter_map(|(session_id, session)| {
                let role = session.role.as_ref()?;
                (role.walk_hold_until_ms != 0 && role.walk_hold_until_ms <= now)
                    .then_some(*session_id)
            })
            .collect();
        for session_id in expired_holds {
            self.end_cast_walk_hold(session_id);
        }
        self.tick_periodic(now);
        if now >= self.timers.next_decay_sweep_ms {
            self.timers.next_decay_sweep_ms = now + 10_000;
            self.control_decay.retain(|_, track| {
                now < track.immune_until_ms || now.saturating_sub(track.last_ms) <= 60_000
            });
        }
        let mut expired: Vec<(u64, Vec<i64>)> = Vec::new();
        for (session_id, session) in &mut self.sessions {
            let Some(role) = session.role.as_mut() else {
                continue;
            };
            let guids: Vec<i64> = role
                .buffs
                .iter()
                .filter(|buff| buff.expire_ms <= now)
                .map(|buff| buff.guid)
                .collect();
            if guids.is_empty() {
                continue;
            }
            role.buffs.retain(|buff| !guids.contains(&buff.guid));
            expired.push((*session_id, guids));
        }
        for (session_id, guids) in expired {
            self.publish_buff_removed(session_id, &guids);
            self.rebuild_player_properties(session_id);
            self.publish_player_stats(session_id, false);
        }
        let mut expired_monsters: Vec<(i64, Vec<i64>)> = Vec::new();
        for unit in self.monsters.values_mut() {
            let guids: Vec<i64> = unit
                .buffs
                .iter()
                .filter(|buff| buff.expire_ms <= now)
                .map(|buff| buff.guid)
                .collect();
            if guids.is_empty() {
                continue;
            }
            unit.buffs.retain(|buff| !guids.contains(&buff.guid));
            expired_monsters.push((unit.uid, guids));
        }
        for (uid, guids) in expired_monsters {
            self.publish_monster_buff_removed(uid, &guids);
            self.refresh_monster_buffs(uid);
        }
        let expired_pets = self
            .tower_pets
            .iter_mut()
            .map(|(uid, pet)| {
                let expired = pet
                    .buffs
                    .iter()
                    .filter(|buff| buff.expire_ms <= now)
                    .map(|buff| buff.guid)
                    .collect::<Vec<_>>();
                pet.buffs.retain(|buff| !expired.contains(&buff.guid));
                (*uid, expired)
            })
            .filter(|(_, expired)| !expired.is_empty())
            .collect::<Vec<_>>();
        for (uid, guids) in expired_pets {
            self.refresh_tower_pet_stats(uid);
            self.publish_tower_pet_buff_removed(uid, &guids);
        }
    }
}
