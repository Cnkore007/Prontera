//! Skill cooldowns, casting, damage/heal swing resolution, hatred, kills, respawn, and revive.

use super::*;

impl LoopState {
    /// The group a cooldown belongs to (`SkillConfig._iSkillID`, falling back to the row id).
    pub(crate) fn skill_cooldown_group(row: &serde_json::Value) -> i32 {
        let group = ro3_data::int(row, "_iSkillID") as i32;
        if group > 0 {
            group
        } else {
            ro3_data::int(row, "_iID") as i32
        }
    }

    /// Modes of one group that name the same non-negative `_iCdModeGroup`.
    pub(crate) fn shared_skill_cd_modes(
        data: &ro3_data::GameData,
        group: i32,
        cd_mode_group: i32,
    ) -> Vec<i32> {
        let mut modes: Vec<i32> = data
            .table("SkillConfig")
            .values()
            .filter(|row| {
                Self::skill_cooldown_group(row) == group
                    && ro3_data::int(row, "_iCdModeGroup") as i32 == cd_mode_group
            })
            .map(|row| ro3_data::int(row, "_iMode") as i32)
            .collect();
        modes.sort_unstable();
        modes.dedup();
        modes
    }

    /// `SkillCastingService.ReducedCooldown`: percentage attributes are per 10000.
    pub(crate) fn reduced_cooldown(ms: i64, percent: i64) -> u64 {
        if ms <= 0 {
            return 0;
        }
        (ms as f64 * (1.0 - percent as f64 / 10_000.0).max(0.0)).round() as u64
    }

    /// The authoritative end time for a group/mode key (`CooldownEnd`).
    pub(crate) fn skill_cooldown_end(role: &RoleInWorld, group: i32, mode: i32) -> u64 {
        role.skill_cds.get(&group).copied().unwrap_or(0).max(
            role.skill_mode_cds
                .get(&(group, mode))
                .copied()
                .unwrap_or(0),
        )
    }

    /// `SkillShow.StartMoveOffset`: place `m_fStartMoveTime` on the chant/action timeline.
    pub(crate) fn skill_start_move_offset(
        data: &ro3_data::GameData,
        row: &serde_json::Value,
        chant_ms: i32,
        action_ms: u32,
    ) -> Option<u64> {
        let show = data.skill_template(ro3_data::int(row, "_iScriptShow"))?;
        let time = ro3_data::number(show.get("m_fStartMoveTime")?)?;
        let times = ro3_data::numbers(show.get("m_kState")?, "Time");
        if time <= 0.0 || times.len() < 3 {
            return None;
        }
        let chant = times[1];
        let end = times[2];
        let action = ((time - chant) / (end - chant).max(0.001)).clamp(0.0, 1.0);
        Some((f64::from(chant_ms.max(0) as u32) + action * f64::from(action_ms)).round() as u64)
    }

    /// `SkillCastingService.HoldsCaster`/`WalkHoldMs`: Lock skills hold the caster, except
    /// normal attacks, panel-tagged normal attacks and chants the client may walk through.
    pub(crate) fn cast_walk_hold_ms(
        data: &ro3_data::GameData,
        row: &serde_json::Value,
        chant_ms: i32,
        action_ms: u32,
    ) -> Option<u64> {
        let normal = ro3_data::int(row, "_iIsNormalAtk") == 1;
        let normal_tag = ro3_data::numbers(row, "_kSkilltag").contains(&100.0);
        let walkable_chant = chant_ms > 0 && ro3_data::int(row, "_iChantMoveEffect") != 0;
        if ro3_data::int(row, "_bMovement") != 0 || normal || normal_tag || walkable_chant {
            return None;
        }
        let hold = Self::skill_start_move_offset(data, row, chant_ms, action_ms)
            .unwrap_or(chant_ms.max(0) as u64 + u64::from(action_ms));
        (hold > 0).then_some(hold)
    }

    /// Starts and publishes the cooldown keys of one successful cast. A shorter notice never
    /// replaces a longer running one, because the client overwrites by group/mode key.
    pub(crate) fn start_skill_cooldown(
        role: &mut RoleInWorld,
        data: &ro3_data::GameData,
        row: &serde_json::Value,
        asked_mode: Option<i32>,
        now: u64,
        minimum_ms: u64,
    ) -> Option<SkillCdNotify> {
        let group = Self::skill_cooldown_group(row);
        let mode = ro3_data::int(row, "_iMode") as i32;
        let cd_mode_group = ro3_data::int(row, "_iCdModeGroup") as i32;
        let shown_mode = asked_mode.unwrap_or(if cd_mode_group >= 0 {
            cd_mode_group
        } else {
            mode
        });
        let cooldown = Self::reduced_cooldown(
            ro3_data::int(row, "_iCD"),
            property_value(&role.properties, attr::PER_CD),
        )
        .max(minimum_ms);
        let mut infos: Vec<SkillCdInfo> = Vec::new();
        fn tell(infos: &mut Vec<SkillCdInfo>, group: i32, mode: i32, start: u64, end: u64) {
            if let Some(existing) = infos.iter_mut().find(|info| {
                info.skill_id == i64::from(group) && info.skill_mode == i64::from(mode)
            }) {
                existing.cd_end_timestamp_ms = existing
                    .cd_end_timestamp_ms
                    .max(i64::try_from(end).unwrap_or(i64::MAX));
            } else {
                infos.push(SkillCdInfo {
                    skill_id: i64::from(group),
                    skill_mode: i64::from(mode),
                    cd_start_timestamp_ms: i64::try_from(start).unwrap_or(i64::MAX),
                    cd_end_timestamp_ms: i64::try_from(end).unwrap_or(i64::MAX),
                });
            }
        }
        #[allow(clippy::too_many_arguments)] // mirrors the group/mode/shared cooldown tuple
        fn set(
            role: &mut RoleInWorld,
            infos: &mut Vec<SkillCdInfo>,
            group: i32,
            mode: i32,
            duration: u64,
            shared: bool,
            shown: i32,
            now: u64,
        ) {
            if duration == 0 {
                return;
            }
            let key = (group, mode);
            let end = (now + duration).max(role.skill_mode_cds.get(&key).copied().unwrap_or(0));
            role.skill_mode_cds.insert(key, end);
            role.skill_mode_cd_starts.entry(key).or_insert(now);
            if shared {
                let shared_end = end.max(role.skill_cds.get(&group).copied().unwrap_or(0));
                role.skill_cds.insert(group, shared_end);
                role.skill_cd_starts.entry(group).or_insert(now);
            }
            tell(infos, group, shown, now, end);
        }
        set(
            role,
            &mut infos,
            group,
            mode,
            cooldown,
            cd_mode_group < 0,
            shown_mode,
            now,
        );
        if cd_mode_group >= 0 && cooldown > 0 {
            let end = role.skill_mode_cds[&(group, mode)];
            for other in Self::shared_skill_cd_modes(data, group, cd_mode_group) {
                let key = (group, other);
                let shared_end = end.max(role.skill_mode_cds.get(&key).copied().unwrap_or(0));
                if other != mode {
                    role.skill_mode_cds.insert(key, shared_end);
                    role.skill_mode_cd_starts.entry(key).or_insert(now);
                }
                if other != shown_mode {
                    tell(&mut infos, group, other, now, shared_end);
                }
            }
        }
        let public = ro3_data::numbers(row, "_iPubCD");
        let groups = ro3_data::numbers(row, "_iPubCDGroup");
        let count = public.len().min(groups.len());
        for (duration, sibling) in public.into_iter().zip(groups).take(count) {
            let mut sibling = sibling as i32;
            if let Some(row) = data.row("SkillConfig", i64::from(sibling)) {
                let resolved = Self::skill_cooldown_group(row);
                if resolved > 0 {
                    sibling = resolved;
                }
            }
            if sibling > 0 {
                set(
                    role,
                    &mut infos,
                    sibling,
                    0,
                    Self::reduced_cooldown(
                        duration as i64,
                        property_value(&role.properties, attr::PER_PUB_CD),
                    ),
                    true,
                    0,
                    now,
                );
            }
        }
        (!infos.is_empty()).then_some(SkillCdNotify {
            infos,
            uuid: role.row.id,
            not_play_cd_refresh_effect: false,
        })
    }

    /// 31102 `CastSkillReq` (`SkillCastingService.CastAsync`). Normal attacks, costs,
    /// chants, per-group cooldowns, lineup and auto-attack share the combat path; learned
    /// active skills are admitted through the persisted five-plan skill book.
    pub(crate) fn cast_skill(&mut self, session_id: u64, body: &[u8]) {
        let Ok(mut req) = CastSkillReq::decode(body) else {
            return;
        };
        if let Some(skill) = self.guild_challenge_cast_skill(session_id, req.skill_id) {
            req.skill_id = skill;
        }
        if self.scripted_cannon_fire(session_id, &req) {
            return;
        }
        if self.guild_challenge_cannon_fire(session_id, req.skill_id, req.target_id) {
            return;
        }
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let refuse = |this: &Self, result: i32| {
            this.send_game(
                session_id,
                msg_id::USE_SKILL,
                &CastSkillRsp {
                    result,
                    is_auto_cast: req.is_auto_cast,
                    ..Default::default()
                },
            );
        };
        if role.dead || role.scene_loading {
            // `ErrorCodes.SkillBadState`.
            return refuse(self, 3004);
        }
        let data = self.world_data.data().clone();
        let data = data.as_ref();
        let Some(row) = data.row("SkillConfig", i64::from(req.skill_id)) else {
            // `ErrorCodes.SkillUnknown`.
            return refuse(self, 3001);
        };
        // Learning and ownership are not ported: the normal attack the client itself picks
        // for a career and single-target damage skills are accepted.
        if ro3_data::int(row, "_iBasicType") != 1 {
            // `ErrorCodes.SkillPassive`.
            return refuse(self, 3032);
        }
        let normal = ro3_data::int(row, "_iIsNormalAtk") == 1;
        if self.chicken_skill_allowed(session_id, req.skill_id) == Some(false) {
            return refuse(self, 3001);
        }
        if self
            .survivor
            .match_id(session_id)
            .and_then(|match_id| self.survivor.matches.get(&match_id))
            .is_some_and(|state| state.stage != 3 || state.settled)
        {
            return refuse(self, 3004);
        }
        let casual = self.casual_match(session_id);
        if casual
            .and_then(|(match_id, _)| self.casual_battle.matches.get(&match_id))
            .is_some_and(|match_state| match_state.stage == 0 || match_state.ending)
        {
            return refuse(self, 3004);
        }
        if !normal
            && !self.guild_challenge_lope_damage(session_id, req.skill_id)
            && !self
                .casual_madogear_skills(session_id)
                .contains(&req.skill_id)
            && !casual.is_some_and(|(instance, _)| {
                self.casual_battle.matches[&instance]
                    .players
                    .values()
                    .any(|player| {
                        player.session_id == session_id && player.battlefield == req.skill_id
                    })
            })
            && data.has_table("SkillTreeConfig")
            && !self.skill_index.is_empty()
        {
            let granted = cards::skill_grants(data, role.row.career, &role.items);
            if skills::learned_row_level(
                &self.skill_index,
                &role.row,
                &role.skills,
                &granted,
                req.skill_id,
            )
            .is_none()
            {
                // `ErrorCodes.SkillNotLearned`.
                return refuse(self, 3002);
            }
        }
        if role.control.forbidden & forbidden_mask(if normal { 5 } else { 4 }) != 0 {
            // `ErrorCodes.SkillBadState`, including a separate normal-attack restriction.
            return refuse(self, 3004);
        }
        let damaging = ro3_data::first_number(row, "_kDamageParam1").unwrap_or(0.0) > 0.0
            || ro3_data::first_number(row, "_kDamageParam2").unwrap_or(0.0) > 0.0;
        // `_iDmgType` 3 is the typed recovery fallback (`SkillCastingService.Relation`).
        let heal = ro3_data::int(row, "_iDmgType") == 3;
        let range_type = ro3_data::int(row, "_iRangeType");
        let release = ro3_data::int(row, "_iRelease");
        // An area-damage row is `_iRangeType` 2 (`SkillRelease.Area`); its `_kRange` circle
        // (and the fan's angle) is ported, the rectangle/arrow shapes are not.
        let area = range_type == 2;
        if area && matches!(release, 3 | 5 | 6 | 7) {
            // `ErrorCodes.SkillRequirements`: rectangle and arrow areas are not ported.
            return refuse(self, 3018);
        }
        // Buffs without damage/recovery are buff-only casts; hostile rows need a monster
        // target (or an area), while friendly-only rows fall back to the caster.
        let hostile = !hostile_tuples(row).is_empty();
        let friendly =
            data.skill_relation(row, true, true) || data.skill_relation(row, true, false);
        let buff_only = !normal
            && !heal
            && !damaging
            && (!buff_tuples(row).is_empty()
                || hostile
                || !Self::skill_cleanse_kinds(row).is_empty());
        if buff_only && friendly && release == 8 {
            // `ErrorCodes.SkillRequirements`: an aimed-point friendly-buff area is not ported.
            return refuse(self, 3018);
        }
        if buff_only
            && !hostile
            && !friendly
            && release == 1
            && req.target_id != 0
            && req.target_id != role.row.id
        {
            // `ErrorCodes.SkillTargetInvalid`.
            return refuse(self, 3022);
        }
        if !normal
            && !heal
            && !buff_only
            && !(damaging && matches!(ro3_data::int(row, "_iDmgType"), 1 | 2))
        {
            // `ErrorCodes.SkillRequirements`.
            return refuse(self, 3018);
        }
        let scene = role.scene;
        let instance_id = role.instance_id;
        let role_id = role.row.id;
        let origin = role.pos;
        let now = self.clock.now_ms();
        let group = ro3_data::int(row, "_iSkillID") as i32;
        let group = if group > 0 { group } else { req.skill_id };
        let mode = ro3_data::int(row, "_iMode") as i32;
        if normal {
            if now < role.next_swing_ms {
                self.metrics
                    .skill_cast_cooldown_refused
                    .fetch_add(1, Ordering::Relaxed);
                // `ErrorCodes.SkillCooldown`.
                return refuse(self, 3012);
            }
        } else if now < Self::skill_cooldown_end(role, group, mode) {
            self.metrics
                .skill_cast_cooldown_refused
                .fetch_add(1, Ordering::Relaxed);
            // `ErrorCodes.SkillCooldown`.
            return refuse(self, 3012);
        }
        // A heal reaches the caster or another live player in the scene; a damaging cast
        // needs a live monster. An origin-centred area (releases other than Lock/DragCircle)
        // uses the caster's point; a drag circle uses the client's aimed point.
        let (target_pos, target_id, face) = if buff_only && friendly && !hostile && !area {
            let target_id = if req.target_id == 0 {
                role_id
            } else {
                req.target_id
            };
            let target = if target_id == role_id {
                role
            } else {
                let Some(target) = self
                    .role_owner
                    .get(&target_id)
                    .and_then(|session| self.sessions.get(session))
                    .and_then(|session| session.role.as_ref())
                    .filter(|target| {
                        target.scene == scene && target.instance_id == instance_id && !target.dead
                    })
                else {
                    // `ErrorCodes.SkillTargetInvalid`.
                    return refuse(self, 3022);
                };
                if !self.skill_buff_recipient(row, role_id, target_id) {
                    return refuse(self, 3022);
                }
                target
            };
            if !data.skill_relation(row, true, target_id == role_id) {
                return refuse(self, 3022);
            }
            let pos = target.pos;
            let face = facing_angle(origin[0], origin[2], pos[0], pos[2]);
            (pos, target_id, face)
        } else if buff_only && !hostile {
            (role.pos, role_id, role.face)
        } else if heal && area {
            // Friendly areas released around the caster use its origin, not the client's
            // optional aimed point (`SelectFriendlyRecipients`).
            (role.pos, req.target_id, role.face)
        } else if heal {
            let id = if req.target_id == 0 {
                role_id
            } else {
                req.target_id
            };
            let pos = if id == role_id {
                if !data.skill_relation(row, true, true) {
                    return refuse(self, 3022);
                }
                role.pos
            } else {
                if let Some(unit) = self.monsters.get(&id).filter(|unit| {
                    unit.life == MonsterLife::Alive
                        && unit.scene == scene
                        && unit.instance_id == instance_id
                        && data.skill_relation_for_race(row, false, false, unit.template.race)
                }) {
                    unit.pos
                } else {
                    let Some(target) = self
                        .role_owner
                        .get(&id)
                        .and_then(|session| self.sessions.get(session))
                        .and_then(|session| session.role.as_ref())
                        .filter(|target| {
                            target.scene == scene
                                && target.instance_id == instance_id
                                && !target.dead
                        })
                    else {
                        // `ErrorCodes.SkillTargetInvalid`.
                        return refuse(self, 3022);
                    };
                    if !data.skill_relation(row, true, false) {
                        return refuse(self, 3022);
                    }
                    target.pos
                }
            };
            let face = facing_angle(origin[0], origin[2], pos[0], pos[2]);
            (pos, id, face)
        } else if area && release != 1 {
            // `ValidateTarget`'s release 8 branch: the aimed point itself.
            let center = if release == 8 {
                let Some(point) = req.target_pos.as_ref() else {
                    // `ErrorCodes.SkillTargetInvalid`.
                    return refuse(self, 3022);
                };
                [point.x, point.y, point.z]
            } else {
                origin
            };
            let face = if req.face != 0.0 {
                req.face
            } else if distance_xz(origin, center) > 0.01 {
                facing_angle(origin[0], origin[2], center[0], center[2])
            } else {
                role.face
            };
            let target_id = if self.casual_match(session_id).is_some() {
                self.casual_enemy_target(session_id, req.target_id, center)
                    .unwrap_or(req.target_id)
            } else {
                req.target_id
            };
            (center, target_id, face)
        } else if self.casual_match(session_id).is_some() {
            let Some(target) = self
                .role_owner
                .get(&req.target_id)
                .and_then(|session| self.sessions.get(session))
                .and_then(|session| session.role.as_ref())
                .filter(|target| {
                    !target.dead
                        && !target.scene_loading
                        && target.scene == scene
                        && target.instance_id == instance_id
                        && self.casual_enemies(session_id, req.target_id)
                })
            else {
                return refuse(self, 3022);
            };
            let face = facing_angle(origin[0], origin[2], target.pos[0], target.pos[2]);
            (target.pos, req.target_id, face)
        } else if instance_id == 0 {
            let target_pos = if let Some(actor) = self
                .dungeon_rt
                .territory_escort_carts
                .actor_by_uid(req.target_id)
                .filter(|actor| actor.alive() && actor.scene == scene)
            {
                actor.position
            } else if let Some(unit) = self.monsters.get(&req.target_id).filter(|unit| {
                unit.life == MonsterLife::Alive
                    && unit.scene == scene
                    && unit.instance_id == instance_id
            }) {
                unit.pos
            } else {
                // `ErrorCodes.SkillTargetInvalid`.
                return refuse(self, 3022);
            };
            let face = facing_angle(origin[0], origin[2], target_pos[0], target_pos[2]);
            (target_pos, req.target_id, face)
        } else {
            let Some(unit) = self.monsters.get(&req.target_id).filter(|unit| {
                unit.life == MonsterLife::Alive
                    && unit.scene == scene
                    && unit.instance_id == instance_id
            }) else {
                // `ErrorCodes.SkillTargetInvalid`.
                return refuse(self, 3022);
            };
            let face = facing_angle(origin[0], origin[2], unit.pos[0], unit.pos[2]);
            (unit.pos, req.target_id, face)
        };
        // `ValidateTarget`: a locked target is checked against the row's reach plus half a
        // metre for the client's aim; an area around the caster is not.
        let range = (ro3_data::int(row, "_iDistanceMax") as f32 / 100.0).max(0.0);
        if (!buff_only || hostile || (friendly && !area))
            && (!area || release == 1)
            && distance_xz(origin, target_pos) > range + 0.5
        {
            // `ErrorCodes.SkillDistance`.
            return refuse(self, 3024);
        }
        // `SkillCastingService.ResolveCosts`/`ValidateCosts`: items, buffs and energy costs
        // stay unsupported and refuse the whole cast.
        let Some(mut cost) = skill_cost(row, &role.properties) else {
            return refuse(self, 3018);
        };
        cost.sp = modified_sp_cost(&role.properties, cost.sp);
        if cost.hp > 0 && cost.hp >= role.hp {
            // `ErrorCodes.SkillCostShort`: an HP cost may not take the caster down.
            return refuse(self, 3013);
        }
        if cost.sp > role.sp {
            // `ErrorCodes.SkillCostShort`.
            return refuse(self, 3013);
        }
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
        let chant_ms = chant_ms(data, row, &sheet);
        let skill_ms = player_skill_ms(row, &role.properties);
        let hit_ms = chant_ms.max(0) as u64
            + u64::from(impact_offset(
                data.skill_template(ro3_data::int(row, "_iScriptShow")),
                skill_ms,
            ));
        let cooldown = ro3_data::int(row, "_iCD").max(i64::from(skill_ms)).max(0) as u64;
        // A newly accepted cast replaces the previous action; its pending hit must not
        // land later (`SkillCastingService.CancelCastAsync`).
        let cancelled: Vec<i64> = self
            .pending_swings
            .iter()
            .filter(|swing| swing.role == role_id)
            .map(|swing| swing.session_id)
            .collect();
        let high = ro3_data::int(row, "_iSkillEffectLevel") > 0;
        let walk_hold_ms = Self::cast_walk_hold_ms(data, row, chant_ms, skill_ms);
        self.pending_swings.retain(|swing| swing.role != role_id);
        self.cancel_player_casts(role_id, scene, &cancelled);
        self.cast_serial += 1;
        let cast_id = self.cast_serial;
        let cooldown_notice = if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.face = face;
            if normal {
                role.next_swing_ms = now + cooldown;
            }
            if cost.hp > 0 || cost.sp > 0 {
                role.hp = (role.hp - cost.hp).max(0);
                role.sp = (role.sp - cost.sp).max(0);
                set_property(&mut role.properties, attr::HP, role.hp);
                set_property(&mut role.properties, attr::SP, role.sp);
            }
            if let Some(hold) = walk_hold_ms {
                role.walk_hold_until_ms = now + hold;
                role.walk_hold_cast_id = cast_id;
                let instant = self.clock.now_instant();
                role.allowance.hold(
                    instant,
                    instant + Duration::from_millis(hold),
                    walk::walk_speed(role.speed_cm),
                    0.0,
                );
            } else if role.walk_hold_cast_id != 0 {
                role.walk_hold_until_ms = 0;
                role.walk_hold_cast_id = 0;
                role.allowance.release(self.clock.now_instant());
            }
            Self::start_skill_cooldown(role, data, row, Some(mode), now, u64::from(skill_ms))
        } else {
            None
        };
        self.refresh_player_control(session_id);
        if cost.hp > 0 || cost.sp > 0 {
            self.publish_hp_sp(session_id);
        }
        self.send_game(
            session_id,
            msg_id::USE_SKILL,
            &CastSkillRsp {
                result: 0,
                session_id: cast_id,
                is_auto_cast: req.is_auto_cast,
                ..Default::default()
            },
        );
        if let Some(notice) = cooldown_notice {
            self.send_game(session_id, msg_id::SKILL_CD_NOTIFY, &notice);
        }
        let info = UseInSkillInfo {
            src_id: role_id,
            skill_id: req.skill_id,
            target_id,
            target_pos: Some(Vec3 {
                x: target_pos[0],
                y: target_pos[1],
                z: target_pos[2],
            }),
            face,
            session_id: cast_id,
            chant_ms,
            skill_ms: skill_ms as i32,
            start_time: now as i64,
            play_act: true,
            ..Default::default()
        };
        let message_id = if high {
            msg_id::USE_IN_SKILL_HIGH
        } else {
            msg_id::USE_IN_SKILL
        };
        self.broadcast_role(scene, role_id, 0, message_id, &info);
        self.pending_swings.push(PendingSwing {
            role: role_id,
            target: target_id,
            skill: req.skill_id,
            session_id: cast_id,
            at_ms: now + hit_ms,
            heal,
            buff: buff_only,
            area,
            center: target_pos,
            face,
            started_ms: now,
            chant_ms: chant_ms.max(0) as u64,
        });
    }

    /// The single party-buff admission rule shared by locked casts, area selection and
    /// delayed impacts. PartyService::buff_recipient remains the membership authority.
    pub(crate) fn skill_buff_recipient(
        &self,
        row: &serde_json::Value,
        caster: i64,
        candidate: i64,
    ) -> bool {
        let script = row
            .get("_kScriptLogic")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let party_only = matches!(
            script,
            "Praefatio" | "Cantocandidus" | "Epiclesis" | "Offertorium"
        );
        let reaches_allies = matches!(script, "Magnificat" | "ImpositioManus" | "Assumptio");
        let ordinary_ally =
            reaches_allies || self.world_data.data().skill_relation(row, true, false);
        let Some(candidate_session) = self.role_owner.get(&candidate).copied() else {
            return candidate == caster;
        };
        let Some(caster_session) = self.role_owner.get(&caster).copied() else {
            return false;
        };
        let (Some(candidate_role), Some(caster_role)) = (
            self.sessions
                .get(&candidate_session)
                .and_then(|session| session.role.as_ref()),
            self.sessions
                .get(&caster_session)
                .and_then(|session| session.role.as_ref()),
        ) else {
            return false;
        };
        !candidate_role.dead
            && !candidate_role.scene_loading
            && candidate_role.scene == caster_role.scene
            && candidate_role.instance_id == caster_role.instance_id
            && (self
                .casual_match(candidate_session)
                .is_some_and(|(instance, camp)| {
                    self.casual_match(caster_session) == Some((instance, camp))
                })
                || self
                    .parties
                    .buff_recipient(caster, candidate, party_only, ordinary_ally))
    }

    /// Lands a recovery cast (`CombatEffectsService.ApplyFriendlyRecipientsAsync`): the
    /// caster's MATK × `_kDamageParam1[0]` × the heal formula plus `_kDamageParam2[0]`,
    /// clamped to each recipient's missing HP. A circle area selects the nearest living
    /// players around the caster, up to `_iTargetMax`; a locked row heals only its target.
    pub(crate) fn resolve_heal_swing(&mut self, swing: PendingSwing) {
        let Some(session_id) = self.role_owner.get(&swing.role).copied() else {
            return;
        };
        let data = self.world_data.data();
        let Some(row) = data.row("SkillConfig", i64::from(swing.skill)).cloned() else {
            return;
        };
        let (scene, instance_id, origin, matk, level) = {
            let Some(caster) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
            else {
                return;
            };
            if caster.dead || caster.scene_loading {
                return;
            }
            (
                caster.scene,
                caster.instance_id,
                caster.pos,
                property_value(&caster.properties, attr::MATK),
                caster.row.level,
            )
        };
        let script = row
            .get("_kScriptLogic")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let recipients = if swing.area {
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
                    let allowed = self.skill_buff_recipient(&row, swing.role, id);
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
        } else {
            let mut recipients: Vec<(u64, i64, [f32; 3])> = self
                .role_owner
                .get(&swing.target)
                .map(|session| (*session, swing.target, swing.center))
                .into_iter()
                .collect();
            if swing.role != swing.target
                && matches!(
                    script,
                    "Heal" | "HighHeal" | "S1_Poem" | "Kyrie_Eleison" | "Aspersio"
                )
            {
                recipients.insert(0, (session_id, swing.role, origin));
            }
            recipients
        };
        self.apply_heal_swing(
            swing, &row, scene, origin, matk, level, recipients, swing.area,
        );
    }

    /// Shares the ordinary heal hit path with Offertorium's preselected party tick.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_heal_swing(
        &mut self,
        swing: PendingSwing,
        row: &serde_json::Value,
        scene: i64,
        origin: [f32; 3],
        matk: i64,
        level: i32,
        recipients: Vec<(u64, i64, [f32; 3])>,
        selected: bool,
    ) {
        let Some(session_id) = self.role_owner.get(&swing.role).copied() else {
            return;
        };
        let instance_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map_or(0, |role| role.instance_id);
        let range = (ro3_data::int(row, "_iDistanceMax") as f32 / 100.0).max(0.0);
        let mut recipients = recipients;
        recipients.retain(|(session, _, pos)| {
            self.sessions
                .get(session)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|role| {
                    !role.dead
                        && role.scene == scene
                        && (selected || swing.area || distance_xz(origin, *pos) <= range + 2.0)
                })
        });
        let ratio = ro3_data::first_number(row, "_kDamageParam1").unwrap_or(0.0);
        let flat = ro3_data::first_number(row, "_kDamageParam2").unwrap_or(0.0);
        let formula = Self::heal_formula_factor(row, i64::from(level));
        let caster_properties = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.properties.clone())
            .unwrap_or_default();
        let heal_done =
            healing_bonus(&caster_properties, 207) + healing_bonus(&caster_properties, 1207);
        let heal_crit_rate = (property_value(&caster_properties, attr::CRI) as f64 * 0.5
            + property_value(&caster_properties, 237) as f64)
            .max(0.0)
            / 10_000.0
            * ro3_data::int(row, "_iSkillCri") as f64
            / 10_000.0;
        let crit_damage = property_value(&caster_properties, 209);
        let mut dsts = Vec::new();
        for (target_session, target_id, _) in recipients {
            if !self.skill_buff_recipient(row, swing.role, target_id) {
                continue;
            }
            let Some(target) = self
                .sessions
                .get(&target_session)
                .and_then(|session| session.role.as_ref())
            else {
                continue;
            };
            let max_hp = property_value(&target.properties, attr::MAX_HP).max(1);
            let mut actual = heal_amount(matk, ratio, flat, formula, max_hp - target.hp);
            let mut hit_result = 0;
            if rand::random::<f64>() < heal_crit_rate {
                actual = (actual as f64 * (1.5 + crit_damage as f64 / 10_000.0 * 0.5))
                    .round()
                    .max(0.0) as i64;
                actual = actual.min(max_hp - target.hp);
                hit_result = DamageHitResult::Critical as i32;
            }
            let received =
                healing_bonus(&target.properties, 208) + healing_bonus(&target.properties, 1208);
            actual = modified_healing_amount(actual, heal_done, received).min(max_hp - target.hp);
            if actual > 0 {
                self.record_territory_stat(instance_id, swing.role, 2, actual);
                self.casual_healing(session_id, target_id, actual);
                self.survivor_healing(session_id, actual);
            }
            if let Some(role) = self
                .sessions
                .get_mut(&target_session)
                .and_then(|session| session.role.as_mut())
            {
                role.hp = (role.hp + actual).min(max_hp);
                set_property(&mut role.properties, attr::HP, role.hp);
            }
            if actual > 0 {
                self.add_heal_hatred(swing.role, target_id, actual, self.clock.now_ms());
            }
            dsts.push(DamageInfo {
                dst_id: target_id,
                damage: actual,
                damage_type: 1,
                hit_result,
                dst_element: 1,
                ..Default::default()
            });
            // Buffs and stat publication apply to every healed ally.
            self.apply_skill_buffs(session_id, target_session, row);
            self.apply_skill_cleanse(target_session, row);
            self.publish_player_stats(target_session, true);
        }
        if dsts.is_empty() {
            return;
        }
        // 31101 with `DamageType.Heal` (1): the client draws the green numbers.
        self.broadcast_role(
            scene,
            swing.role,
            0,
            msg_id::SKILL_HIT,
            &SkillHitInfo {
                src_id: swing.role,
                skill_id: swing.skill,
                show_point: 1000002,
                session_id: swing.session_id,
                src_element: 1,
                dsts,
                ..Default::default()
            },
        );
    }

    /// The heal's percentage factor (`DamageFormula.HealFactor`): Heal's
    /// `T_AXadd0_Xisskilllv [1, c, 0, 1]` adds `c` per 10000 of the caster's base level.
    pub(crate) fn heal_formula_factor(row: &serde_json::Value, level: i64) -> f64 {
        let names = row
            .get("_kDamageFormulaExtra")
            .and_then(serde_json::Value::as_array);
        let tuples = row
            .get("_kDamageParamExtra")
            .and_then(serde_json::Value::as_array);
        if let (Some(names), Some(tuples)) = (names, tuples) {
            if names.first().and_then(serde_json::Value::as_str) == Some("T_AXadd0_Xisskilllv") {
                if let Some(params) = tuples.first().and_then(serde_json::Value::as_array) {
                    if params.len() >= 2 && params[0].as_i64() == Some(1) {
                        let coefficient = ro3_data::number(&params[1]).unwrap_or(0.0);
                        return 1.0 + coefficient * level.max(0) as f64 / 10_000.0;
                    }
                }
            }
        }
        1.0
    }

    /// Lands a player's cast hit on one monster (`SkillCastingService.ResolveCastAsync`):
    /// skipped when the caster died or the monster died or left reach. 31101 carries the
    /// damage; HP, the monster's retaliation and its death follow.
    pub(crate) async fn resolve_player_swing(&mut self, swing: PendingSwing, now: u64) {
        self.release_cast_walk_hold(swing.role, swing.session_id);
        if self.casual_battlefield_landed(
            self.role_owner.get(&swing.role).copied().unwrap_or(0),
            swing.skill,
        ) {
            return;
        }
        if swing.buff {
            self.resolve_buff_swing(swing);
            return;
        }
        if swing.heal && !self.monsters.contains_key(&swing.target) {
            self.resolve_heal_swing(swing);
            return;
        }
        let Some(session_id) = self.role_owner.get(&swing.role).copied() else {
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
        if role.dead || role.scene_loading {
            return;
        }
        let scene = role.scene;
        let instance_id = role.instance_id;
        let origin = role.pos;
        let properties = role.properties.clone();
        let level = role.row.level;
        let scene_entry = role.row.scene_entry;
        let data = self.world_data.data().clone();
        let data = data.as_ref();
        let holy_cross_weapon = role.items.iter().any(|item| {
            matches!(item.grid, 1 | 2)
                && data
                    .row("ItemConfig", i64::from(item.entry))
                    .is_some_and(|row| ro3_data::int(row, "_iSubType") == 5)
        });
        let stealthed = role.buffs.iter().any(|buff| {
            buff.expire_ms > now
                && data
                    .row("BuffConfig", i64::from(buff.config_id))
                    .is_some_and(|row| ro3_data::numbers(row, "_kBuffCategory").contains(&31.0))
        });
        let Some(row) = data.row("SkillConfig", i64::from(swing.skill)) else {
            return;
        };
        // The row is cloned so the buff pass can borrow the world mutably below.
        let row = row.clone();
        if ro3_data::int(&row, "_iIsNormalAtk") == 1
            && role.control.forbidden & forbidden_mask(5) != 0
        {
            return;
        }
        if guild_challenge_whale::is_lope_skill(swing.skill) {
            self.melody_lope_air
                .insert(session_id, now.saturating_add(900));
            if swing.skill == guild_challenge_whale::LOPE_JUMP {
                self.grant_whale_double_jump(session_id);
            }
        }
        // The cast's own area (`_kRange` circle or fan), or the single monster it locked.
        let range = (ro3_data::int(&row, "_iDistanceMax") as f32 / 100.0).max(0.0);
        let player_target = self.casual_enemies(session_id, swing.target);
        let monster_target = self.monsters.get(&swing.target).is_some_and(|unit| {
            unit.life == MonsterLife::Alive
                && unit.scene == scene
                && unit.instance_id == instance_id
                && distance_xz(origin, unit.pos) <= range + 2.0
        });
        let cart_target = instance_id == 0
            && self
                .dungeon_rt
                .territory_escort_carts
                .actor_by_uid(swing.target)
                .is_some_and(|actor| {
                    actor.alive()
                        && actor.scene == scene
                        && distance_xz(origin, actor.position) <= range + 2.0
                });
        let madogear_target = self.casual_madogear_target(session_id, swing.target);
        let victims = if swing.area {
            self.area_victims(&swing, &row, scene)
        } else if monster_target || cart_target || player_target || madogear_target {
            vec![swing.target]
        } else {
            Vec::new()
        };
        // A player's element is Neutral until weapons, cards and buffs contribute one.
        // Damage parameters are selected per victim below, not once for the whole area.
        let skill_element = HitSkill::from_row(&row, 1, 0, &HashMap::new()).element;
        let attacker = attacker_stats(&properties, level);
        #[derive(Clone)]
        struct CartHit {
            uid: i64,
            cart_id: i64,
            cart: territory_escort::EscortCartState,
            position: [f32; 3],
            template: ro3_data::MonsterTemplate,
            damage: i64,
            result: crate::DamageHitResult,
            hp: i64,
            remaining: i64,
            tier_changed: bool,
            destroyed: bool,
        }
        let mut hits = Vec::new();
        let mut cart_hits = Vec::new();
        let mut pet_hits = Vec::new();
        let mut player_hits = Vec::new();
        let mut madogear_hits = Vec::new();
        for uid in victims {
            if self.casual_madogear_target(session_id, uid) {
                let Some(unit) = self
                    .casual_battle
                    .matches
                    .values()
                    .find_map(|match_state| match_state.arena.madogears.get(&uid))
                    .cloned()
                else {
                    continue;
                };
                if distance_xz(origin, unit.pos) > range + 2.0 {
                    continue;
                }
                let skill = HitSkill::from_row(&row, 1, 0, &attacker.attributes);
                let defender = crate::DefenderStats {
                    def: unit.template.def,
                    mdef: unit.template.mdef,
                    flee: unit.template.flee,
                    res_cri: unit.template.res_cri,
                    attributes: Default::default(),
                    race: unit.template.race,
                    element: unit.template.element,
                    size: unit.template.size,
                    kind: if unit.template.max_hp >= 100_000 {
                        crate::UnitKind::Boss
                    } else {
                        crate::UnitKind::Normal
                    },
                };
                let (damage, result) = strike_damage(
                    &attacker,
                    skill,
                    &defender,
                    HitRolls::roll(),
                    element_factor(data, skill.element, unit.template.element),
                );
                madogear_hits.push((
                    uid,
                    damage,
                    result,
                    unit.hp.saturating_sub(damage).max(0),
                    unit.template.element,
                ));
                continue;
            }
            if self.casual_enemies(session_id, uid)
                || self
                    .survivor_enemies(session_id, self.role_owner.get(&uid).copied().unwrap_or(0))
            {
                let Some(target_session) = self.role_owner.get(&uid).copied() else {
                    continue;
                };
                let Some(target) = self
                    .sessions
                    .get(&target_session)
                    .and_then(|session| session.role.as_ref())
                    .cloned()
                else {
                    continue;
                };
                let skill = HitSkill::from_row(&row, 1, 0, &attacker.attributes);
                let defender = defender_stats(&target.properties);
                let (damage, result) = if swing.heal {
                    (0, crate::DamageHitResult::Normal)
                } else {
                    strike_damage(
                        &attacker,
                        skill,
                        &defender,
                        HitRolls::roll(),
                        element_factor(data, skill.element, 1),
                    )
                };
                let damage = self.absorb_player_shield(target_session, damage, skill.magic);
                let hp = target.hp.saturating_sub(damage).max(0);
                player_hits.push((uid, target_session, damage, result, hp));
                continue;
            }
            if let Some(pet) = self
                .tower_pets
                .values()
                .find(|pet| {
                    pet.uid == uid
                        && !pet.dead
                        && !pet.removed
                        && pet.scene == scene
                        && pet.instance_id == instance_id
                })
                .cloned()
            {
                let template = ro3_data::MonsterTemplate::resolve(data, pet.npc_id);
                let Some(template) = template else { continue };
                if !data.skill_relation_for_race(&row, false, false, template.race) {
                    continue;
                }
                let skill = HitSkill::from_row(
                    &row,
                    1,
                    damage_branch(&row, Some(&template), holy_cross_weapon, stealthed),
                    &attacker.attributes,
                );
                let defender = DefenderStats {
                    def: pet.attribute(attr::DEF),
                    mdef: pet.attribute(attr::MDEF),
                    flee: pet.attribute(attr::FLEE),
                    res_cri: pet.attribute(attr::RES_CRI),
                    attributes: Default::default(),
                    race: template.race,
                    element: template.element,
                    size: template.size,
                    kind: UnitKind::Normal,
                };
                let (damage, result) = if swing.heal {
                    (0, crate::DamageHitResult::Normal)
                } else {
                    strike_damage(
                        &attacker,
                        skill,
                        &defender,
                        HitRolls::roll(),
                        element_factor(data, skill.element, template.element),
                    )
                };
                pet_hits.push((
                    pet.uid,
                    damage,
                    result,
                    pet.hp.saturating_sub(damage).max(0),
                ));
                continue;
            }
            if let Some(unit) = self.monsters.get(&uid).filter(|unit| {
                unit.life == MonsterLife::Alive
                    && unit.scene == scene
                    && unit.instance_id == instance_id
            }) {
                let template = unit.template.clone();
                if !self.guild_challenge_rapid_fire_damage(session_id, swing.skill)
                    && !data.skill_relation_for_race(&row, false, false, template.race)
                {
                    continue;
                }
                let branch = if swing.heal {
                    1
                } else {
                    damage_branch(&row, Some(&template), holy_cross_weapon, stealthed)
                };
                let skill = HitSkill::from_row(&row, 1, branch, &attacker.attributes);
                let defender = DefenderStats {
                    def: unit.combat.def,
                    mdef: unit.combat.mdef,
                    flee: unit.combat.flee,
                    res_cri: unit.combat.res_cri,
                    attributes: Default::default(),
                    race: template.race,
                    element: template.element,
                    size: template.size,
                    kind: if template.max_hp >= 100_000 {
                        UnitKind::Boss
                    } else {
                        UnitKind::Normal
                    },
                };
                let correction = element_factor(data, skill.element, template.element);
                let (damage, result) =
                    strike_damage(&attacker, skill, &defender, HitRolls::roll(), correction);
                let current_hp = unit.hp;
                if unit.training_dummy {
                    let damage = if swing.heal { 0 } else { damage };
                    hits.push((uid, damage, result, current_hp, template));
                    if damage > 0 {
                        self.record_training_damage(instance_id, uid, damage);
                    }
                    continue;
                }
                let taken_ratio = unit.tower_taken_ratio;
                let damage = if guild_challenge_whale::is_lope_skill(swing.skill) {
                    0
                } else {
                    if unit.invulnerable {
                        hits.push((uid, 0, result, current_hp, template));
                        continue;
                    }
                    let adjusted = self.guild_challenge_damage_for_session(
                        instance_id,
                        uid,
                        swing.session_id.try_into().unwrap_or(0),
                        damage,
                    );
                    let adjusted = if taken_ratio != 0 {
                        (adjusted * (10_000 - taken_ratio) / 10_000).max(0)
                    } else {
                        adjusted
                    };
                    if unit.training_dummy {
                        hits.push((uid, adjusted, result, current_hp, template));
                        if adjusted > 0 {
                            self.record_training_damage(instance_id, uid, adjusted);
                        }
                        continue;
                    }
                    self.raid_trial_damage(instance_id, swing.role, uid, adjusted)
                };
                let hp = (current_hp - damage).max(0);
                self.casual_boss_damage(session_id, uid, damage);
                hits.push((uid, damage, result, hp, template));
                if damage > 0 {
                    self.record_training_damage(instance_id, uid, damage);
                }
                self.raid_trial_boss_hit(instance_id, swing.role, uid, damage, now);
                continue;
            }
            let Some(actor) = self
                .dungeon_rt
                .territory_escort_carts
                .actor_by_uid(uid)
                .filter(|actor| actor.alive() && actor.scene == scene && instance_id == 0)
            else {
                continue;
            };
            let Some(npc_id) = i32::try_from(actor.entity_template_id).ok() else {
                continue;
            };
            let Some(template) = ro3_data::MonsterTemplate::resolve(data, npc_id) else {
                continue;
            };
            let skill = HitSkill::from_row(
                &row,
                1,
                damage_branch(&row, Some(&template), holy_cross_weapon, stealthed),
                &attacker.attributes,
            );
            let Some(cart) = self.territory_escort.cart(actor.cart_id).cloned() else {
                continue;
            };
            let combat = MonsterCombat::from_template(&template);
            let defender = DefenderStats {
                def: combat.def,
                mdef: combat.mdef,
                flee: combat.flee,
                res_cri: combat.res_cri,
                attributes: Default::default(),
                race: template.race,
                element: template.element,
                size: template.size,
                kind: if template.max_hp >= 100_000 {
                    UnitKind::Boss
                } else {
                    UnitKind::Normal
                },
            };
            let correction = element_factor(data, skill.element, template.element);
            let (damage, result) =
                strike_damage(&attacker, skill, &defender, HitRolls::roll(), correction);
            cart_hits.push(CartHit {
                uid,
                cart_id: actor.cart_id,
                remaining: cart.count,
                cart,
                position: actor.position,
                template,
                damage,
                result,
                hp: (actor.hp - damage).max(0),
                tier_changed: false,
                destroyed: false,
            });
        }
        let mut committed_cart_hits = Vec::new();
        for hit in cart_hits {
            let Some(mut actor) = self
                .dungeon_rt
                .territory_escort_carts
                .actor_by_uid(hit.uid)
                .cloned()
            else {
                continue;
            };
            let mut runtime = std::mem::take(&mut self.territory_escort);
            let outcome = self
                .territory_escort_damage_actor(session_id, &mut runtime, &mut actor, hit.damage)
                .await;
            self.territory_escort = runtime;
            match outcome {
                Ok(result) if result.changed => {
                    let mut committed = hit;
                    committed.hp = result.remaining_hp;
                    committed.remaining = result.remaining;
                    committed.tier_changed = result.tier_changed;
                    committed.destroyed = result.destroyed;
                    committed_cart_hits.push(committed);
                }
                Ok(_) => {}
                Err(error) => {
                    warn!(%error, cart_id = hit.cart_id, "escort cart hit commit failed");
                }
            }
        }
        if hits.is_empty()
            && committed_cart_hits.is_empty()
            && player_hits.is_empty()
            && madogear_hits.is_empty()
        {
            // `_kBuff1` reaches a hostile cast's caster even when nothing was hit
            // (`ApplyFriendlyRecipientsAsync` receives `[s]` for any non-friendly row).
            self.apply_skill_buffs(session_id, session_id, &row);
            return;
        }
        let mut damage_infos = hits
            .iter()
            .map(|(uid, damage, result, hp, template)| DamageInfo {
                dst_id: *uid,
                damage: *damage,
                hit_result: *result as i32,
                dst_element: template.element,
                is_dead: *hp == 0,
                ..Default::default()
            })
            .collect::<Vec<_>>();
        damage_infos.extend(committed_cart_hits.iter().map(|hit| DamageInfo {
            dst_id: hit.uid,
            damage: hit.damage,
            hit_result: hit.result as i32,
            dst_element: hit.template.element,
            is_dead: hit.hp == 0,
            ..Default::default()
        }));
        damage_infos.extend(pet_hits.iter().map(|(uid, damage, result, hp)| DamageInfo {
            dst_id: *uid,
            damage: *damage,
            hit_result: *result as i32,
            is_dead: *hp == 0,
            ..Default::default()
        }));
        damage_infos.extend(
            player_hits
                .iter()
                .map(|(uid, _, damage, result, hp)| DamageInfo {
                    dst_id: *uid,
                    damage: *damage,
                    hit_result: *result as i32,
                    dst_element: 1,
                    is_dead: *hp == 0,
                    ..Default::default()
                }),
        );
        damage_infos.extend(
            madogear_hits
                .iter()
                .map(|(uid, damage, result, hp, element)| DamageInfo {
                    dst_id: *uid,
                    damage: *damage,
                    hit_result: *result as i32,
                    dst_element: *element,
                    is_dead: *hp == 0,
                    ..Default::default()
                }),
        );
        let hit_info = SkillHitInfo {
            src_id: swing.role,
            skill_id: swing.skill,
            // `HitEffect`'s fallback: the effect table's damage/hit-reaction rows are not
            // ported, and 1000002 is what it answers for most basic attacks.
            show_point: 1000002,
            session_id: swing.session_id,
            src_element: skill_element,
            dsts: damage_infos,
            ..Default::default()
        };
        self.broadcast_role(scene, swing.role, 0, msg_id::SKILL_HIT, &hit_info);
        for (uid, damage, _result, _hp, _element) in madogear_hits {
            if self.casual_madogear_damage(session_id, uid, damage).await && damage > 0 {
                self.casual_damage(session_id, damage);
            }
        }
        for (uid, damage, _result, hp, template) in hits {
            if damage > 0 {
                self.record_territory_stat(instance_id, swing.role, 0, damage);
            }
            if hp == 0 {
                // Reward settlement runs after the death packets are out. Script-spawned
                // Whaleback units are mechanics, not stage kills or reward obligations.
                if !self.guild_challenge_whale_back_script_spawned(instance_id, uid)
                    && !self.melody_script_unit(instance_id, uid)
                    && !self.raid_trial_unit(instance_id, uid)
                {
                    self.pending_kill_rewards.push(PendingKill {
                        role: swing.role,
                        monster_uid: uid,
                        npc_id: template.npc_id,
                        monster_level: template.level,
                        scene_entry,
                        mvp: self.monsters.get(&uid).and_then(|unit| unit.mvp),
                    });
                }
                self.kill_monster(uid, now);
                self.casual_monster_killed(session_id, uid);
                continue;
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
            // A damaged monster adds the damage to its threat table (`PublishEffectHitAsync`'s
            // AddHatred): an idle one engages, a fighting one may turn to a bigger threat.
            self.add_hatred(uid, swing.role, damage, now);
            if damage > 0 && hp > 0 {
                self.break_monster_hit_controls(uid);
            }
            // A hostile row's `_kBuff2` lands only on a monster that survived the hit.
            self.apply_hostile_buffs(session_id, uid, &row);
        }
        for (uid, damage, _result, hp) in pet_hits {
            if let Some(pet) = self.tower_pets.get_mut(&uid) {
                pet.hp = hp;
                pet.dead = hp == 0;
                pet.target = None;
            }
            let Some(pet) = self.tower_pets.get(&uid).cloned() else {
                continue;
            };
            let entity_uuid = uid as u64;
            let property = vec![AoIProperty {
                idx: attr::HP as i64,
                data: hp,
                base_data: hp,
            }];
            self.broadcast_entity_at_instance(
                pet.scene,
                pet.instance_id,
                aoi::Entity::Npc(uid),
                pet.pos,
                0,
                msg_id::AOI_ATTR_CHANGE,
                &ro3_proto::romsg::AoiAttrChange {
                    entity_uuid,
                    property,
                    ..Default::default()
                },
            );
            if pet.dead {
                let _ = damage;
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
                self.tower_replace_dead_pet(pet.instance_id, uid);
            }
        }
        for (uid, target_session, damage, result, hp) in player_hits {
            self.casual_hit_by(session_id, uid, damage);
            self.casual_damage(session_id, damage);
            let survivor = self.survivor.match_id(target_session).is_some();
            self.survivor_hit_by(session_id, uid, damage);
            let casual_revive_ms = if survivor {
                0
            } else if self.casual_match(target_session).is_some() {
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
            let Some(target) = self
                .sessions
                .get_mut(&target_session)
                .and_then(|session| session.role.as_mut())
            else {
                continue;
            };
            let was_dead = target.dead;
            target.hp = hp;
            target.dead = hp == 0;
            set_property(&mut target.properties, attr::HP, hp);
            if target.dead && !was_dead {
                target.revive_deadline_ms = self.clock.now_ms().saturating_add(casual_revive_ms);
            }
            let died = target.dead && !was_dead;
            let _ = target;
            if died {
                self.clear_player_death_buffs(target_session);
                self.casual_player_died(target_session);
                if survivor {
                    Box::pin(self.survivor_player_died(target_session)).await;
                }
            }
            self.last_combat_ms.insert(uid, self.clock.now_ms());
            self.publish_hp_sp(target_session);
            if hp == 0 && !was_dead {
                self.publish_life_state(target_session, true);
                self.send_revive_info(target_session, true);
                if survivor {
                    self.survivor_kill(session_id, target_session);
                } else {
                    self.casual_player_killed(session_id, target_session);
                }
            }
            let _ = result;
        }
        self.guild_challenge_damage_committed(instance_id);
        if !committed_cart_hits.is_empty() {
            for hit in &committed_cart_hits {
                if hit.tier_changed {
                    let notify = ro3_proto::romsg::TerritoryWarsEscortCartInfoChange {
                        uuid: hit.cart_id,
                        cart_varinfo: Some(ro3_proto::romsg::EscortCartVarInfo {
                            cur_num: i32::try_from(hit.remaining).unwrap_or(i32::MAX),
                            damage_level: 0,
                            follow_player: hit.cart.owner,
                        }),
                    };
                    self.broadcast_entity_at_instance(
                        scene,
                        0,
                        aoi::Entity::Monster(hit.uid),
                        hit.position,
                        0,
                        territory_escort::MSG_ESCORT_CART_VAR_NTF,
                        &notify,
                    );
                    let season_start = self.territory_escort.ledger().season_start;
                    let config = territory_escort::EscortConfig::from_data_with_season_start(
                        self.world_data.data(),
                        season_start,
                    );
                    if let Some(stage) = config.stage_at(
                        self.clock.now_secs() as i64,
                        territory_escort::ESCORT_PLAY_BOOK,
                    ) {
                        let score = self.territory_escort.score_proto(swing.role, stage.round);
                        self.send_game(session_id, territory_escort::MSG_ESCORT_SCORE, &score);
                    }
                }
                if hit.destroyed {
                    if !self.monsters.contains_key(&hit.uid) {
                        let point = SpawnPoint {
                            id: hit.cart.point,
                            x: hit.position[0],
                            y: hit.position[1],
                            z: hit.position[2],
                            face: 0.0,
                            config_id: hit.template.npc_id,
                        };
                        let mut corpse =
                            self.spawn_monster(scene, 0, hit.template.clone(), point, -1, 0);
                        let transient_uid = corpse.uid;
                        self.monsters.remove(&transient_uid);
                        if let Some(units) = self.scene_monsters.get_mut(&scene) {
                            units.remove(&transient_uid);
                        }
                        corpse.uid = hit.uid;
                        self.monsters.insert(corpse.uid, corpse.clone());
                        self.scene_monsters
                            .entry(scene)
                            .or_default()
                            .insert(corpse.uid);
                        self.kill_monster(corpse.uid, now);
                    }
                    let (map_id, pos) = self
                        .role_owner
                        .get(&hit.cart.owner)
                        .and_then(|session_id| self.sessions.get(session_id))
                        .and_then(|session| session.role.as_ref())
                        .map(|role| (role.scene, role.pos))
                        .unwrap_or((hit.cart.scene, hit.position));
                    let notify = ro3_proto::romsg::TerritoryWarsEscortCartNtf {
                        cart_info: Some(ro3_proto::romsg::TerritoryWarEscortCartInfo {
                            cart_id: hit.cart.id,
                            follow_player_id: hit.cart.owner,
                            map_id,
                            pos: Some(Vec3 {
                                x: pos[0],
                                y: pos[1],
                                z: pos[2],
                            }),
                            point_config_id: hit.cart.point,
                            owner_player_id: hit.cart.owner,
                        }),
                        reason: ro3_proto::romsg::TerritoryWarEscortCartChangeReason::Destroy
                            as i32,
                    };
                    self.broadcast_entity_at_instance(
                        scene,
                        0,
                        aoi::Entity::Monster(hit.uid),
                        hit.position,
                        0,
                        territory_escort::MSG_ESCORT_CART_NTF,
                        &notify,
                    );
                }
            }
            self.sync_territory_escort_cart_actors();
        }
        self.apply_skill_buffs(session_id, session_id, &row);
        self.apply_skill_cleanse(session_id, &row);
    }

    /// The monsters an `_iRangeType` 2 row covers around the cast's centre
    /// (`CombatEffectsService.SelectEnemies`): the row's `_kRange` circle (or its fan),
    /// nearest first, up to `_iTargetMax`. Rectangle and arrow releases are refused at
    /// admission.
    pub(crate) fn area_victims(
        &self,
        swing: &PendingSwing,
        row: &serde_json::Value,
        scene: i64,
    ) -> Vec<i64> {
        let Some(session_id) = self.role_owner.get(&swing.role).copied() else {
            return Vec::new();
        };
        let instance_id = self
            .role_owner
            .get(&swing.role)
            .and_then(|session_id| self.sessions.get(session_id))
            .and_then(|session| session.role.as_ref())
            .map(|role| role.instance_id)
            .unwrap_or(0);
        let release = ro3_data::int(row, "_iRelease");
        let range = ro3_data::numbers(row, "_kRange");
        let height = ro3_data::int(row, "_iAreaHeightRange") as f32 / 100.0;
        let max = ro3_data::int(row, "_iTargetMax").max(1) as usize;
        let mut hits: Vec<(f32, i64)> = self
            .monsters
            .values()
            .filter(|unit| {
                unit.life == MonsterLife::Alive
                    && unit.scene == scene
                    && unit.instance_id == instance_id
                    && self.world_data.data().skill_relation_for_race(
                        row,
                        false,
                        false,
                        unit.template.race,
                    )
            })
            .filter(|unit| {
                (height <= 0.0 || (unit.pos[1] - swing.center[1]).abs() <= height)
                    && inside_area(swing.center, swing.face, release, &range, unit.pos)
            })
            .map(|unit| (distance_xz(swing.center, unit.pos), unit.uid))
            .collect();
        if let Some((instance_id, _)) = self.casual_match(session_id) {
            hits.extend(
                self.casual_battle.matches[&instance_id]
                    .arena
                    .madogears
                    .values()
                    .filter(|unit| {
                        !unit.removed
                            && self.casual_madogear_target(session_id, unit.uid)
                            && (height <= 0.0 || (unit.pos[1] - swing.center[1]).abs() <= height)
                            && inside_area(swing.center, swing.face, release, &range, unit.pos)
                    })
                    .map(|unit| (distance_xz(swing.center, unit.pos), unit.uid)),
            );
        }
        if instance_id == 0 {
            hits.extend(
                self.dungeon_rt
                    .territory_escort_carts
                    .actors()
                    .values()
                    .filter(|actor| {
                        actor.alive()
                            && actor.scene == scene
                            && (height <= 0.0
                                || (actor.position[1] - swing.center[1]).abs() <= height)
                            && inside_area(
                                swing.center,
                                swing.face,
                                release,
                                &range,
                                actor.position,
                            )
                    })
                    .map(|actor| (distance_xz(swing.center, actor.position), actor.uid)),
            );
        }
        hits.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        hits.extend(
            self.role_owner
                .iter()
                .filter_map(|(role_id, session)| {
                    let role = self.sessions.get(session)?.role.as_ref()?;
                    let present = !role.dead
                        && !role.scene_loading
                        && role.scene == scene
                        && role.instance_id == instance_id
                        && self.casual_enemies(session_id, *role_id);
                    (present
                        && (height <= 0.0 || (role.pos[1] - swing.center[1]).abs() <= height)
                        && inside_area(swing.center, swing.face, release, &range, role.pos))
                    .then_some((distance_xz(swing.center, role.pos), *role_id))
                })
                .collect::<Vec<_>>(),
        );
        hits.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        hits.truncate(max);
        hits.into_iter().map(|(_, uid)| uid).collect()
    }

    /// `MonsterService.AddHatred`: damage grows the attacker's entry; an idle monster
    /// engages, a fighting one turns when the entry beats its target's by
    /// `HatredExceedValue` per 10000.
    pub(crate) fn add_hatred(&mut self, uid: i64, role: i64, amount: i64, now: u64) {
        let Some(unit) = self.monsters.get_mut(&uid) else {
            return;
        };
        if unit.life != MonsterLife::Alive {
            return;
        }
        let rules = unit.hatred;
        let entry = unit.threat.entry(role).or_insert(Threat {
            value: 0,
            last_hit_ms: now,
            declined_at_ms: now,
        });
        entry.value = entry.value.saturating_add(amount.max(0));
        entry.last_hit_ms = now;
        let hatred = entry.value;
        if unit.target.is_none() {
            engage(unit, role, now);
        } else if unit.target != Some(role) {
            let held = unit
                .target
                .and_then(|target| unit.threat.get(&target))
                .map(|held| held.value)
                .unwrap_or(0);
            if exceeds_hatred(hatred, held, rules.exceed_bp) {
                engage(unit, role, now);
            }
        }
    }

    /// `MonsterService.AddHealHatred`: actual healing earns its configured share on monsters
    /// that already hate the healed player. Idle monsters and other scenes are untouched.
    pub(crate) fn add_heal_hatred(&mut self, healer: i64, healed: i64, amount: i64, now: u64) {
        if amount <= 0 {
            return;
        }
        let Some((healer_session, healed_session)) = self
            .role_owner
            .get(&healer)
            .copied()
            .zip(self.role_owner.get(&healed).copied())
        else {
            return;
        };
        let (Some(healer_role), Some(healed_role)) = (
            self.sessions
                .get(&healer_session)
                .and_then(|session| session.role.as_ref()),
            self.sessions
                .get(&healed_session)
                .and_then(|session| session.role.as_ref()),
        ) else {
            return;
        };
        if healer_role.dead
            || healer_role.scene_loading
            || healed_role.dead
            || healed_role.scene_loading
        {
            return;
        }
        let scene = healed_role.scene;
        let instance_id = healed_role.instance_id;
        let targets: Vec<i64> = self
            .monsters
            .iter()
            .filter_map(|(uid, unit)| {
                (unit.life == MonsterLife::Alive
                    && unit.scene == scene
                    && unit.instance_id == instance_id
                    && unit.threat.contains_key(&healed))
                .then_some(*uid)
            })
            .collect();
        for uid in targets {
            let Some(unit) = self.monsters.get(&uid) else {
                continue;
            };
            let share = (i128::from(amount) * i128::from(unit.hatred.heal_bp) / 10_000)
                .min(i128::from(i64::MAX)) as i64;
            if share > 0 {
                self.add_hatred(uid, healer, share, now);
            }
        }
    }

    /// `MonsterService.KillAsync`: stop where it stands, HP 0 and the Dead state to every
    /// viewer, the corpse gone after `_iBodyRemainTime`, a group replacement after its
    /// respawn time. Reward settlement (exp, drops) is not ported yet.
    pub(crate) fn kill_monster(&mut self, uid: i64, now: u64) {
        if let Some(instance_id) = self.monsters.get(&uid).map(|unit| unit.instance_id) {
            if let Some(attempt) = self.tower_attempts.get_mut(&instance_id) {
                if attempt.spawned > 0 && !attempt.killed.contains(&uid) {
                    attempt.killed.insert(uid);
                }
            }
        }
        if self
            .dungeon_rt
            .valhalla_bosses
            .values()
            .any(|boss| *boss == uid)
        {
            let instance_id = self
                .dungeon_rt
                .valhalla_bosses
                .iter()
                .find_map(|(instance_id, boss)| (*boss == uid).then_some(*instance_id));
            if let Some(instance_id) = instance_id {
                self.pending_dungeon_completions.push(instance_id);
            }
        }
        if self
            .monsters
            .get(&uid)
            .and_then(|unit| unit.boss_rotation.as_ref())
            .is_some_and(|rotation| !rotation.summons.is_empty())
        {
            self.cleanup_boss_summons(uid);
        }
        let Some(unit) = self.monsters.get(&uid).cloned() else {
            return;
        };
        if unit.life != MonsterLife::Alive {
            return;
        }
        let (unit_instance_id, unit_scene) = (unit.instance_id, unit.scene);
        if self.guild_challenge_blocks_death(unit_instance_id, uid) {
            let protected_hp =
                unit.hp - self.guild_challenge_damage(unit_instance_id, uid, i64::MAX);
            if protected_hp > 0 {
                let change = monster_hp_change(uid, protected_hp);
                if let Some(monster) = self.monsters.get_mut(&uid) {
                    monster.hp = protected_hp;
                }
                self.broadcast_monster(unit_scene, uid, 0, msg_id::AOI_ATTR_CHANGE, &change);
                self.guild_challenge_damage_committed(unit_instance_id);
                return;
            }
        }
        let scene = unit.scene;
        let unit_instance_id = unit.instance_id;
        self.raid_trial_object_killed(unit_instance_id, uid);
        let template = unit.template.clone();
        let removed: Vec<i64> = unit.buffs.iter().map(|buff| buff.guid).collect();
        self.cleanup_boss_grounds(uid);
        let stop = {
            let Some(unit) = self.monsters.get_mut(&uid) else {
                return;
            };
            // A corpse must not slide on: stop it where it stands, before the death shows.
            advance_walk(unit, now);
            let stop = if unit.moving.is_some() {
                unit.moving = None;
                Some(monster_stop(unit, now))
            } else {
                None
            };
            unit.pending_boss_warnings.clear();
            unit.hp = 0;
            unit.life = MonsterLife::Dead {
                remove_at_ms: now + u64::from(template.body_remain_ms) + 200,
            };
            unit.target = None;
            unit.companion_target = None;
            unit.returning = false;
            unit.pending_hits.clear();
            unit.pending_boss_hits.clear();
            unit.buffs.clear();
            unit.combat = MonsterCombat::from_template(&unit.template);
            unit.control = UnitControl::default();
            stop
        };
        self.publish_monster_buff_removed(uid, &removed);
        self.refresh_monster_buffs(uid);
        if let Some(stop) = stop {
            self.broadcast_monster(scene, uid, 0, msg_id::MOVEMENT_CHANGE, &stop);
        }
        self.broadcast_monster(
            scene,
            uid,
            0,
            msg_id::AOI_ATTR_CHANGE,
            &monster_hp_change(uid, 0),
        );
        self.broadcast_monster(
            scene,
            uid,
            0,
            msg_id::ENTITY_BASE_CHANGE,
            &monster_state_change(uid, &template, true),
        );
        info!(monster = uid, npc = template.npc_id, "monster killed");
        self.scripted_flights.remove(&uid);
        self.send_scripted_cannon_progress(unit_instance_id);
        self.queue_rift_kill(unit_instance_id, uid, now);
        self.queue_guild_challenge_kill(unit_instance_id);
        self.advance_instance_wave(unit_instance_id);
        self.advance_script_instance(unit_instance_id);
    }

    /// A new level changes the stat budget and the sheet; a level-up refills HP/SP.
    pub(crate) fn publish_level_up(&mut self, session_id: u64) {
        self.request_task_settle(session_id);
        self.send_stat_plan_sync(session_id);
        self.rebuild_player_properties(session_id);
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            if !role.dead {
                let max_hp = property_value(&role.properties, attr::MAX_HP).max(1);
                let max_sp = property_value(&role.properties, attr::MAX_SP).max(0);
                role.hp = max_hp;
                role.sp = max_sp;
                set_property(&mut role.properties, attr::HP, max_hp);
                set_property(&mut role.properties, attr::SP, max_sp);
            }
        }
        self.publish_player_stats(session_id, true);
    }

    /// The corpse's time is up: it leaves every viewer, frees its spawn point, and its
    /// group schedules a replacement (`KillAsync`'s corpse timer).
    pub(crate) fn remove_corpse(&mut self, uid: i64, now: u64) {
        let Some(unit) = self.monsters.get(&uid) else {
            return;
        };
        let scene = unit.scene;
        let instance_id = unit.instance_id;
        let group_id = unit.group_id;
        let respawn_seconds = unit.respawn_seconds;
        let home_point_id = unit.home_point_id;
        if instance_id == 0 {
            if let Some(set) = self.scene_monsters.get_mut(&scene) {
                set.remove(&uid);
            }
        } else if let Some(set) = self.instance_monsters.get_mut(&instance_id) {
            set.remove(&uid);
        }
        if group_id >= 0 {
            if let Some(used) = self
                .scene_rt
                .spawn_used
                .get_mut(&(scene, instance_id, group_id))
            {
                used.remove(&home_point_id);
            }
            let respawn_at_ms = now + u64::from(respawn_seconds.max(1)) * 1000;
            if let Some(unit) = self.monsters.get_mut(&uid) {
                unit.life = MonsterLife::Gone { respawn_at_ms };
            }
        } else {
            self.monsters.remove(&uid);
        }
        debug!(monster = uid, scene, "monster corpse removed");
    }

    /// The group's respawn time is up: the same point if it is still free, else any free
    /// one (`MonsterService.HomeIfFree`/`SpawnAsync`); nobody notices the new entity.
    pub(crate) fn respawn_monster(&mut self, uid: i64, _now: u64) {
        let Some(old) = self.monsters.remove(&uid) else {
            return;
        };
        let scene = old.scene;
        let instance_id = old.instance_id;
        let map = self.world_data.map(scene);
        let Some(group) = map
            .spawn_groups
            .iter()
            .find(|group| group.id == old.group_id)
        else {
            return;
        };
        let point = {
            let used = self
                .scene_rt
                .spawn_used
                .entry((scene, instance_id, group.id))
                .or_default();
            if !used.contains(&old.home_point_id) {
                group
                    .points
                    .iter()
                    .find(|point| point.id == old.home_point_id)
                    .copied()
            } else {
                let candidates: Vec<SpawnPoint> = group
                    .points
                    .iter()
                    .filter(|point| !used.contains(&point.id))
                    .copied()
                    .collect();
                candidates.choose(&mut rand::thread_rng()).copied()
            }
        };
        let Some(point) = point else {
            // Every point of the group is taken: its replacement waits for a free one
            // upstream too (`SpawnAsync` returns false), which here means no respawn.
            return;
        };
        self.scene_rt
            .spawn_used
            .entry((scene, instance_id, group.id))
            .or_default()
            .insert(point.id);
        let unit = self.spawn_monster(
            scene,
            instance_id,
            old.template,
            point,
            group.id,
            old.respawn_seconds,
        );
        debug!(monster = unit.uid, scene, "monster respawned");
    }

    /// `SetHpSpAsync`: 31008 to the owner and 31048 to the player and its viewers.
    pub(crate) fn publish_hp_sp(&self, session_id: u64) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return;
        };
        let role_id = role.row.id;
        let change = OnePropertyChange {
            property: Some(ro3_proto::romsg::AllProperty {
                entity_id: role_id,
                propertys: vec![
                    property_change(attr::HP, role.hp),
                    property_change(attr::SP, role.sp),
                ],
            }),
            ..Default::default()
        };
        self.send_game(session_id, msg_id::ONE_PROPERTY_CHANGE, &change);
        let aoi = AoiAttrChange {
            entity_uuid: role_id as u64,
            property: vec![
                AoIProperty {
                    idx: i64::from(attr::HP),
                    data: role.hp,
                    base_data: 0,
                },
                AoIProperty {
                    idx: i64::from(attr::SP),
                    data: role.sp,
                    base_data: 0,
                },
            ],
            ..Default::default()
        };
        self.broadcast_role(role.scene, role_id, 0, msg_id::AOI_ATTR_CHANGE, &aoi);
    }

    /// 31024 then 31049 to the player and its viewers (`PublishLifeStateAsync`).
    pub(crate) fn publish_life_state(&self, session_id: u64, dead: bool) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let role_id = role.row.id;
        let status = if dead {
            EPlayerLifeStatus::Dead
        } else {
            EPlayerLifeStatus::Alive
        };
        self.broadcast_role(
            role.scene,
            role_id,
            0,
            msg_id::LIFE_STATUS,
            &PlayerLifeStatusNotify {
                entity_id: role_id,
                player_life_status: status as i32,
            },
        );
        let base = EntityBase {
            uuid: role_id as u64,
            entity_template_id: role.row.career as u64,
            entity_camp: 1,
            state: if dead {
                EntityState::Dead
            } else {
                EntityState::Alive
            } as i32,
            player_life_status: status as i32,
            notify_type: entity_base::NotifyType::Base as i32,
            ..Default::default()
        };
        self.broadcast_role(role.scene, role_id, 0, msg_id::ENTITY_BASE_CHANGE, &base);
    }

    /// 30112: the death countdown, or the cleared state after a revive.
    pub(crate) fn send_revive_info(&self, session_id: u64, dead: bool) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        self.send_game(
            session_id,
            msg_id::REVIVE_INFO,
            &SyncClientPlayerReviveInfoNtf {
                b_dead: dead,
                revive_time: if dead {
                    if role.revive_deadline_ms > 0 {
                        i64::try_from(role.revive_deadline_ms / 1000).unwrap_or(i64::MAX)
                    } else {
                        self.clock.now_secs() as i64 + 30
                    }
                } else {
                    0
                },
                scene_entry: role.scene,
                ..Default::default()
            },
        );
    }

    pub(crate) fn revive_role_in_place(&mut self, session_id: u64) {
        let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        else {
            return;
        };
        role.hp = property_value(&role.properties, attr::MAX_HP).max(1);
        role.sp = property_value(&role.properties, attr::MAX_SP);
        role.dead = false;
        role.revive_deadline_ms = 0;
        set_property(&mut role.properties, attr::HP, role.hp);
        set_property(&mut role.properties, attr::SP, role.sp);
        self.refresh_player_control(session_id);
        self.publish_life_state(session_id, false);
    }

    /// 31013: back to life at the map's resurrection point with full HP and SP, and the
    /// error when the role is not dead (`CombatService.ReviveAsync`).
    pub(crate) fn revive(&mut self, session_id: u64, body: &[u8]) {
        if EntityReliveReq::decode(body).is_err() {
            return;
        }
        if self.in_rift_fight(session_id) || self.in_guild_challenge_fight(session_id) {
            self.send_game(
                session_id,
                msg_id::REVIVE,
                &EntityReliveAck {
                    result: 566,
                    entity_id: self
                        .sessions
                        .get(&session_id)
                        .and_then(|session| session.role.as_ref())
                        .map_or(0, |role| role.row.id as u64),
                    ..Default::default()
                },
            );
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
        let role_id = role.row.id;
        if !role.dead {
            self.send_game(
                session_id,
                msg_id::REVIVE,
                &EntityReliveAck {
                    result: 551,
                    entity_id: role_id as u64,
                    ..Default::default()
                },
            );
            return;
        }
        let realm_revives = self
            .realm_attempts
            .get(&role.instance_id)
            .filter(|attempt| {
                !attempt.preparing && !self.completed_instances.contains(&role.instance_id)
            })
            .is_some_and(|attempt| attempt.revives_left() > 0);
        if realm_revives {
            if let Some(current) = self.realm_attempts.get_mut(&role.instance_id) {
                current.revives_used = current.revives_used.saturating_add(1);
            }
            self.send_realm_snapshot(role.instance_id);
        }
        if self.realm_attempts.contains_key(&role.instance_id) && !realm_revives {
            self.send_game(
                session_id,
                msg_id::REVIVE,
                &EntityReliveAck {
                    result: 570,
                    entity_id: role_id as u64,
                    ..Default::default()
                },
            );
            return;
        }
        let scene = role.scene;
        let max_hp = property_value(&role.properties, attr::MAX_HP).max(1);
        let max_sp = property_value(&role.properties, attr::MAX_SP);
        // The ack precedes the publication of the new state (`ReviveClaimedAsync`).
        self.send_game(
            session_id,
            msg_id::REVIVE,
            &EntityReliveAck {
                result: 0,
                entity_id: role_id as u64,
                ..Default::default()
            },
        );
        let point = {
            let map = self.world_data.map(scene);
            map.revive.or(map.born)
        };
        let (pos, face) = {
            let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            else {
                return;
            };
            role.hp = max_hp;
            role.sp = max_sp;
            role.dead = false;
            role.revive_deadline_ms = 0;
            set_property(&mut role.properties, attr::HP, role.hp);
            set_property(&mut role.properties, attr::SP, role.sp);
            if let Some(point) = point {
                role.pos = [point.x, point.y, point.z];
                role.face = point.face;
                mark_checkpoint_dirty(role);
            }
            (role.pos, role.face)
        };
        self.refresh_player_control(session_id);
        self.publish_life_state(session_id, false);
        if point.is_some() {
            self.send_game(
                session_id,
                msg_id::MOVEMENT_CHANGE,
                &movement_at(
                    role_id,
                    pos,
                    face,
                    MovementTransitionType::MoveTransForceTeleport,
                ),
            );
            self.broadcast_role(
                scene,
                role_id,
                session_id,
                msg_id::MOVEMENT_CHANGE,
                &movement_at(role_id, pos, face, MovementTransitionType::MoveTransNormal),
            );
        }
        self.publish_hp_sp(session_id);
        self.send_revive_info(session_id, false);
        info!(role = role_id, "player revived");
    }
}
