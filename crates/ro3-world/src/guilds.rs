//! Guild membership, roster views and invitation flow.

use prost::Message;
use ro3_db::{GuildApplicationRow, GuildFoundingRow, GuildLogParam, GuildMemberRow, GuildRow};
use ro3_proto::romsg::{
    db_role_guild_info_increment, ConfirmConveneReq, ConfirmConveneRes, CreateHelperApplyOpeReq,
    CreateHelperApplyOpeRes, DbRoleGuildInfoIncrement, GuildApplyEnterInfo, GuildBaseInfoChangeNtf,
    GuildBroadEmailReq, GuildBroadEmailResp, GuildBuildLevelUpReq, GuildBuildLevelUpResp,
    GuildBuilding, GuildCancelCreateReq, GuildCancleCreateResp, GuildConveneNtf, GuildConveneReq,
    GuildConveneRes, GuildCreateHelperInfo, GuildCreateHelperLeaveReq, GuildCreateHelperLeaveResp,
    GuildCreateHelperListReq, GuildCreateHelperListResp, GuildCreateHelperMemberChangeNtf,
    GuildCreateHelperOpeReq, GuildCreateHelperOpeResp, GuildCreateReq, GuildCreateResp,
    GuildEditReq, GuildEditResp, GuildEnterApplyChangeNtf, GuildEnterApplyOpeReq,
    GuildEnterApplyOpeResp, GuildEnterApplyReq, GuildEnterApplyResp, GuildFullInfoNtf,
    GuildHeadIcon, GuildInviteAckReq, GuildInviteAckResp, GuildInviteNtf, GuildInviteReq,
    GuildInviteResp, GuildMemberInfo, GuildMemberKickReq, GuildMemberKickResp, GuildMemberLeaveReq,
    GuildMemberLeaveResp, GuildNewsReq, GuildNewsResp, GuildOfficalRight, GuildRecommendListReq,
    GuildRecommendListResp, GuildRecruitReq, GuildRecruitResp, GuildRedotNotify, GuildResource,
    GuildSnapInfo, GuildStatus, GuildTechInfo, InviteCreateHelperNotify, InviteCreateHelperOpeReq,
    InviteCreateHelperOpeRes, InviteCreateHelperTokenReq, InviteCreateHelperTokenRes, OfficalRight,
    OperateGuildTechReq, OperateGuildTechRes, PullCreateHelperApplyReq, PullCreateHelperApplyRes,
    PullRecommendPlayersReq, PullRecommendPlayersRes, QueryGuildTechReq, QueryGuildTechRes,
    RecommendLabel, RecommendPlayerInfo,
};

use crate::{msg_id, LoopState, RoleInWorld, ERROR_PARAMETER};
use ro3_micro::MailContentParam;

#[derive(Debug, Clone)]
pub(crate) struct GuildInvite {
    pub token: i64,
    pub expires_ms: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct GuildHelperInvite {
    pub guild_id: i64,
    pub recipient: i64,
    pub expires_ms: u64,
}

pub(crate) const ERR_NO_PERMISSION: i32 = 466;
pub(crate) const ERR_NOT_RESPONDING: i32 = 467;
pub(crate) const ERR_INVITATION_INVALID: i32 = 481;
pub(crate) const ERR_RESPONDER_LIST_FULL: i32 = 10016;

fn guild_invite_result(status: i32, official: i64, rights: &[(i64, Vec<i64>)]) -> i32 {
    let permitted = official == 1
        || rights
            .iter()
            .any(|(right, officials)| *right == 7 && officials.contains(&official));
    if status == GuildStatus::Normal as i32 && permitted {
        0
    } else {
        ERR_NO_PERMISSION
    }
}

/// `GuildService.DefaultRights`: every configured position whose detail value is at least 2.
pub(crate) fn default_guild_rights(data: &ro3_data::GameData) -> Vec<(i64, Vec<i64>)> {
    let mut rows = data
        .table("GuildPermissionConfig")
        .values()
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| ro3_data::int(row, "_iID"));
    rows.into_iter()
        .map(|row| {
            let officials = row
                .get("_iDetail")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|detail| {
                    let values = detail.as_array()?;
                    let official = ro3_data::number(values.first()?)? as i64;
                    let value = ro3_data::number(values.get(1)?)?;
                    (official > 0 && value >= 2.0).then_some(official)
                })
                .collect::<Vec<_>>();
            (ro3_data::int(row, "_iID"), officials)
        })
        .collect()
}
pub(crate) const ERR_INVITE_AGAIN_LATER: i32 = 10021;
pub(crate) const ERR_RESPONSE_INVITE_EXPIRED: i32 = 10022;
pub(crate) const ERR_RALLY_EXPIRED: i32 = 10030;
pub(crate) const ERR_RALLY_AREA: i32 = 10031;
pub(crate) const ERR_RALLY_COOLDOWN: i32 = 10032;
pub(crate) const ERR_RALLY_TARGET_AREA: i32 = 10033;
pub(crate) const ERR_GUILD_FUNDS_SHORT: i32 = 484;
pub(crate) const ERR_GUILD_MAIL_DAILY: i32 = 10025;
pub(crate) const ERR_GUILD_MAIL_CONTENT: i32 = 10026;
pub(crate) const ERR_GUILD_TEXT_LENGTH: i32 = 10027;
pub(crate) const ERR_TEXT_SENSITIVE: i32 = 33;

#[derive(Debug, Clone)]
pub(crate) struct GuildRally {
    pub guild_id: i64,
    pub caller: i64,
    pub scene: i64,
    pub point: ro3_data::MapPoint,
    pub expires_ms: u64,
}

fn icon(row: &GuildRow) -> GuildHeadIcon {
    GuildHeadIcon::decode(row.icon.as_slice()).unwrap_or_default()
}

fn rights_proto(rights: &[(i64, Vec<i64>)]) -> GuildOfficalRight {
    GuildOfficalRight {
        data: rights
            .iter()
            .map(|(official, ids)| OfficalRight {
                right_type: *official,
                abled_official: ids.clone(),
            })
            .collect(),
    }
}

fn language_params(params: Vec<GuildLogParam>) -> Vec<ro3_proto::romsg::LanguageParam> {
    params
        .into_iter()
        .map(|param| match param {
            GuildLogParam::Int(value) => ro3_proto::romsg::LanguageParam {
                tp: ro3_proto::romsg::LanguageParamType::Int as i32,
                int_param: value,
                ..Default::default()
            },
            GuildLogParam::Text(value) => ro3_proto::romsg::LanguageParam {
                tp: ro3_proto::romsg::LanguageParamType::Str as i32,
                str_param: value,
                ..Default::default()
            },
        })
        .collect()
}

fn member_info(role: Option<&RoleInWorld>, member: &GuildMemberRow) -> GuildMemberInfo {
    GuildMemberInfo {
        player_id: member.role_id,
        name: member.name.clone(),
        level: i64::from(member.level),
        fight_power: role
            .map(|role| crate::power_total(&role.power.current))
            .unwrap_or(member.power),
        career: i64::from(member.career),
        official: member.official,
        enter_time: member.joined,
        map_id: role.map(|role| i64::from(role.scene as i32)).unwrap_or(0),
        offline_time: if role.is_some() {
            -1
        } else {
            member.last_login
        },
        ..Default::default()
    }
}

fn helper_info(
    state: &LoopState,
    role_id: i64,
    name: String,
    level: i32,
    career: i32,
    power: i64,
    created: i64,
) -> GuildCreateHelperInfo {
    let online = state
        .role_owner
        .get(&role_id)
        .and_then(|session| state.sessions.get(session))
        .and_then(|session| session.role.as_ref());
    GuildCreateHelperInfo {
        player_id: role_id,
        name,
        level: i64::from(level),
        fight_power: online
            .map(|role| crate::power_total(&role.power.current))
            .unwrap_or(power),
        create_time: created,
        career: i64::from(career),
        born_area_id: i64::from(state.config.cluster_id),
        is_online: online.is_some(),
        ..Default::default()
    }
}

fn application_info(application: &GuildApplicationRow) -> GuildApplyEnterInfo {
    GuildApplyEnterInfo {
        player_id: application.role_id,
        name: application.name.clone(),
        level: i64::from(application.level),
        fight_power: application.power,
        career: i64::from(application.career),
        apply_time: application.applied,
    }
}

fn snapshot(row: &GuildRow, members: &[GuildMemberRow]) -> GuildSnapInfo {
    let leader = members
        .iter()
        .find(|member| member.role_id == row.leader_id);
    GuildSnapInfo {
        guid: row.id,
        name: row.name.clone(),
        level: 1,
        announce: row.announce.clone(),
        history_names: vec![row.name.clone()],
        member_count: members.len() as i64,
        total_member_count: members.len() as i64,
        icon: Some(icon(row)),
        leader_name: leader.map(|member| member.name.clone()).unwrap_or_default(),
        leader_id: row.leader_id,
        area_id: 1,
        ..Default::default()
    }
}

fn full_info(
    state: &LoopState,
    row: &GuildRow,
    members: &[GuildMemberRow],
    is_join: bool,
) -> GuildFullInfoNtf {
    let member_info = members
        .iter()
        .map(|member| {
            let role = state
                .role_owner
                .get(&member.role_id)
                .and_then(|session| state.sessions.get(session))
                .and_then(|session| session.role.as_ref());
            member_info(role, member)
        })
        .collect();
    GuildFullInfoNtf {
        guid: row.id,
        short_uid: row.id,
        name: row.name.clone(),
        level: 1,
        announce: row.announce.clone(),
        notice: row.announce.clone(),
        create_time: row.created,
        history_names: vec![row.name.clone()],
        status: row.status,
        max_member_count: 50,
        icon_info: Some(icon(row)),
        member_info,
        is_join,
        resource: Some(Default::default()),
        activity_info: Some(Default::default()),
        peach_info: Some(Default::default()),
        ..Default::default()
    }
}

fn role_increment(
    state: &LoopState,
    guild: Option<(&GuildRow, &GuildMemberRow)>,
    rights: &[(i64, Vec<i64>)],
    version: i64,
) -> DbRoleGuildInfoIncrement {
    use db_role_guild_info_increment::{guild_icon_field_increment, right_field_increment};
    let mut increment = DbRoleGuildInfoIncrement {
        version,
        sync_all_mark: true,
        last_guild_id: Some(0),
        history_contribute: Some(0),
        guild_id: Some(0),
        guild_name: Some(String::new()),
        official: Some(0),
        status: Some(GuildStatus::None as i32),
        ..Default::default()
    };
    if let Some((row, member)) = guild {
        let leader = state
            .role_owner
            .get(&row.leader_id)
            .and_then(|session| state.sessions.get(session))
            .and_then(|session| session.role.as_ref());
        increment.last_guild_id = Some(row.id);
        increment.guild_id = Some(row.id);
        increment.guild_name = Some(row.name.clone());
        increment.official = Some(member.official);
        increment.guild_leader_id = Some(row.leader_id);
        increment.guild_leader_name =
            Some(leader.map(|role| role.row.name.clone()).unwrap_or_default());
        increment.guild_leader_job =
            Some(leader.map(|role| i64::from(role.row.career)).unwrap_or(0));
        increment.status = Some(row.status);
        increment.guild_icon = Some(db_role_guild_info_increment::GuildIconFieldIncrement {
            value: Some(guild_icon_field_increment::Value::All(icon(row))),
        });
        increment.right = Some(db_role_guild_info_increment::RightFieldIncrement {
            value: Some(right_field_increment::Value::All(rights_proto(rights))),
        });
    }
    increment
}

impl LoopState {
    async fn decorate_guild_buildings(&self, guild_id: i64, full: &mut GuildFullInfoNtf) {
        full.building = self
            .guild_store
            .guild_buildings(guild_id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|building| GuildBuilding {
                building_id: building.building_type,
                level: building.level,
                end_level_up_time: building.end_time,
            })
            .collect();
    }

    async fn decorate_guild_broad_email(&self, guild_id: i64, full: &mut GuildFullInfoNtf) {
        let day_start = self.guild_day_start(crate::now_secs() as i64);
        if let Ok((count, next_ms)) = self
            .guild_store
            .guild_broad_email_state(guild_id, day_start)
            .await
        {
            full.next_broad_email_time = next_ms;
            full.broad_email_limit = count.clamp(0, i32::MAX as i64) as i32;
        }
    }

    async fn decorate_founding(&self, guild_id: i64, full: &mut GuildFullInfoNtf) {
        let Ok(Some(founding)) = self.guild_store.founding(guild_id).await else {
            return;
        };
        full.status = founding.guild.status;
        full.create_helper_end_time = founding.helper_deadline_ms;
        full.max_create_helper_num = self.guild_responder_limit();
        full.auto_create_helper = founding.auto_create_helper;
        let mut members = full.member_info.clone();
        members.sort_by_key(|member| member.official == 1);
        full.create_helper_info = members
            .into_iter()
            .map(|member| {
                helper_info(
                    self,
                    member.player_id,
                    member.name,
                    member.level.clamp(0, i32::MAX as i64) as i32,
                    member.career.clamp(0, i32::MAX as i64) as i32,
                    member.fight_power,
                    member.enter_time,
                )
            })
            .collect();
        if let Ok(applications) = self.guild_store.helpers(guild_id).await {
            full.create_helper_apply_data = applications
                .iter()
                .map(|application| {
                    helper_info(
                        self,
                        application.role_id,
                        application.name.clone(),
                        application.level,
                        application.career,
                        application.power,
                        application.applied,
                    )
                })
                .collect();
        }
    }

    async fn clear_guild_state(&mut self, session_id: u64, former: &GuildRow) {
        self.send_game(
            session_id,
            msg_id::GUILD_FULL,
            &GuildFullInfoNtf {
                history_names: vec![former.name.clone()],
                status: GuildStatus::None as i32,
                ..Default::default()
            },
        );
        self.send_guild_sync(session_id).await;
    }

    async fn clear_expired_guild_state(&mut self, session_id: u64) {
        self.send_game(
            session_id,
            msg_id::GUILD_FULL,
            &GuildFullInfoNtf {
                status: GuildStatus::None as i32,
                ..Default::default()
            },
        );
        self.send_guild_sync(session_id).await;
    }

    async fn push_helper_redot(&self, guild_id: i64) {
        let (Ok(Some(guild)), Ok(helpers)) = (
            self.guild_store.get(guild_id).await,
            self.guild_store.helpers(guild_id).await,
        ) else {
            return;
        };
        if let Some(session) = self.role_owner.get(&guild.leader_id) {
            self.send_game(
                *session,
                msg_id::GUILD_HELPER_REDOT,
                &GuildRedotNotify {
                    change_type: 0,
                    count: helpers.len() as i32,
                },
            );
        }
    }

    async fn broadcast_helper_change(
        &self,
        guild_id: i64,
        change: i32,
        info: GuildCreateHelperInfo,
    ) {
        let Ok(members) = self.guild_store.members(guild_id).await else {
            return;
        };
        let notify = GuildCreateHelperMemberChangeNtf {
            status: change,
            info: Some(info),
        };
        for member in members {
            if let Some(session) = self.role_owner.get(&member.role_id) {
                self.send_game(*session, msg_id::GUILD_HELPER_CHANGE, &notify);
            }
        }
    }

    pub(crate) async fn guild_snapshot(&self, guild_id: i64) -> Option<GuildSnapInfo> {
        let guild = self.guild_store.get(guild_id).await.ok()??;
        let members = self.guild_store.members(guild_id).await.ok()?;
        Some(snapshot(&guild, &members))
    }

    pub(crate) async fn send_guild_sync(&mut self, session_id: u64) {
        self.complete_guild_buildings().await;
        self.refresh_guild_tech_attributes(session_id).await;
        let version = self.next_sync_version(session_id, msg_id::GUILD_SYNC);
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        let membership = match self.guild_store.for_role(role_id).await {
            Ok(membership) => membership,
            Err(error) => {
                tracing::warn!(session_id, %error, "guild membership load failed");
                return;
            }
        };
        let guild_id = membership.as_ref().map_or(0, |(guild, _)| guild.id);
        if let Some(live) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            live.row.guild_id = guild_id;
        }
        let rights = if let Some((guild, _)) = &membership {
            self.guild_store.rights(guild.id).await.unwrap_or_default()
        } else {
            Vec::new()
        };
        let increment = role_increment(
            self,
            membership.as_ref().map(|(guild, member)| (guild, member)),
            &rights,
            version,
        );
        self.send_game(session_id, msg_id::GUILD_SYNC, &increment);
        if let Some((guild, _)) = membership {
            if let (Ok(members), Ok(applications)) = (
                self.guild_store.members(guild.id).await,
                self.guild_store.applications(guild.id).await,
            ) {
                let mut full = full_info(self, &guild, &members, true);
                self.decorate_guild_buildings(guild.id, &mut full).await;
                self.decorate_founding(guild.id, &mut full).await;
                self.decorate_guild_broad_email(guild.id, &mut full).await;
                full.apply_info = applications.iter().map(application_info).collect();
                full.offical_right = Some(rights_proto(&rights));
                self.send_game(session_id, msg_id::GUILD_FULL, &full);
            }
        }
    }

    async fn broadcast_guild_full(&self, guild_id: i64) {
        let Ok(Some(guild)) = self.guild_store.get(guild_id).await else {
            return;
        };
        let (Ok(members), Ok(applications), Ok(rights)) = (
            self.guild_store.members(guild_id).await,
            self.guild_store.applications(guild_id).await,
            self.guild_store.rights(guild_id).await,
        ) else {
            return;
        };
        let mut full = full_info(self, &guild, &members, true);
        self.decorate_guild_buildings(guild_id, &mut full).await;
        self.decorate_founding(guild_id, &mut full).await;
        self.decorate_guild_broad_email(guild_id, &mut full).await;
        full.apply_info = applications.iter().map(application_info).collect();
        full.offical_right = Some(rights_proto(&rights));
        for member in members {
            if let Some(session) = self.role_owner.get(&member.role_id) {
                self.send_game(*session, msg_id::GUILD_FULL, &full);
            }
        }
    }

    async fn log_guild(
        &self,
        guild_id: i64,
        kind: i32,
        cfg_id: i64,
        players: Vec<i64>,
        param: Vec<i64>,
    ) {
        self.log_guild_params(
            guild_id,
            kind,
            cfg_id,
            players,
            param.into_iter().map(GuildLogParam::Int).collect(),
        )
        .await;
    }

    async fn log_guild_params(
        &self,
        guild_id: i64,
        kind: i32,
        cfg_id: i64,
        players: Vec<i64>,
        param: Vec<GuildLogParam>,
    ) {
        let Ok(index) = self
            .guild_store
            .append_log_with_params(
                guild_id,
                kind,
                cfg_id,
                players,
                param,
                crate::now_secs() as i64,
            )
            .await
        else {
            return;
        };
        let Ok(members) = self.guild_store.members(guild_id).await else {
            return;
        };
        for member in members {
            if let Some(session) = self.role_owner.get(&member.role_id) {
                if kind == 1 {
                    self.send_game(
                        *session,
                        msg_id::GUILD_NEWS_NOTIFY,
                        &ro3_proto::romsg::GuildNewsNtf { last_index: index },
                    );
                } else {
                    self.send_game(
                        *session,
                        msg_id::GUILD_EVENT_NOTIFY,
                        &ro3_proto::romsg::GuildEventNtf { last_index: index },
                    );
                }
            }
        }
    }

    pub(crate) async fn guild_change_official(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = ro3_proto::romsg::GuildChangeOfficialReq::decode(body)
            .map_err(|_| "bad GuildChangeOfficialReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let Some((guild, member)) = self
            .guild_store
            .for_role(role.row.id)
            .await
            .map_err(|error| error.to_string())?
        else {
            self.send_game(
                session_id,
                msg_id::GUILD_CHANGE_OFFICIAL,
                &ro3_proto::romsg::GuildChangeOfficialResp {
                    result: ERROR_PARAMETER,
                    tar_player_id: req.tar_player_id,
                    tar_official: req.tar_official,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        let position_valid = req.tar_official == 1
            || self
                .world_data
                .data()
                .row("GuildPositionConfig", req.tar_official)
                .is_some();
        let mut valid = member.official == 1
            && position_valid
            && req.tar_player_id != role.row.id
            && req.tar_official > 0;
        if valid && req.tar_official != 1 {
            if let Ok(Some((_, target))) = self.guild_store.for_role(req.tar_player_id).await {
                let limit = self
                    .world_data
                    .data()
                    .row("GuildPositionConfig", req.tar_official)
                    .map(|row| ro3_data::int(row, "_iPositionNum"))
                    .unwrap_or(-1);
                let count = self
                    .guild_store
                    .members(guild.id)
                    .await
                    .unwrap_or_default()
                    .iter()
                    .filter(|member| member.official == req.tar_official)
                    .count() as i64;
                valid = target.guild_id == guild.id
                    && target.official != 1
                    && (limit < 0 || count < limit);
            } else {
                valid = false;
            }
        }
        if !valid {
            self.send_game(
                session_id,
                msg_id::GUILD_CHANGE_OFFICIAL,
                &ro3_proto::romsg::GuildChangeOfficialResp {
                    result: ERROR_PARAMETER,
                    tar_player_id: req.tar_player_id,
                    tar_official: req.tar_official,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        if let Err(error) = self
            .guild_store
            .change_official(guild.id, role.row.id, req.tar_player_id, req.tar_official)
            .await
        {
            tracing::warn!(session_id, %error, "guild appointment failed");
            self.send_game(
                session_id,
                msg_id::GUILD_CHANGE_OFFICIAL,
                &ro3_proto::romsg::GuildChangeOfficialResp {
                    result: ERROR_PARAMETER,
                    tar_player_id: req.tar_player_id,
                    tar_official: req.tar_official,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        self.send_game(
            session_id,
            msg_id::GUILD_CHANGE_OFFICIAL,
            &ro3_proto::romsg::GuildChangeOfficialResp {
                result: 0,
                tar_player_id: req.tar_player_id,
                tar_official: req.tar_official,
                reset_elit: req.reset_elit,
                elit_ids: req.elit_ids,
            },
        );
        self.log_guild(
            guild.id,
            2,
            if req.tar_official == 1 { 6 } else { 4 },
            vec![role.row.id, req.tar_player_id],
            vec![req.tar_official],
        )
        .await;
        if let Some(session) = self.role_owner.get(&req.tar_player_id) {
            self.send_guild_sync(*session).await;
        }
        self.send_guild_sync(session_id).await;
        self.broadcast_guild_full(guild.id).await;
        Ok(())
    }

    pub(crate) async fn guild_news(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let req = GuildNewsReq::decode(body).map_err(|_| "bad GuildNewsReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let Some((guild, _)) = self
            .guild_store
            .for_role(role.row.id)
            .await
            .map_err(|error| error.to_string())?
        else {
            self.send_game(
                session_id,
                msg_id::GUILD_NEWS,
                &GuildNewsResp {
                    result: ERROR_PARAMETER,
                    from_index: req.from_index,
                    count: req.count,
                    get_up: req.get_up,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        let count = if req.count <= 0 {
            20
        } else {
            req.count.min(100)
        };
        let logs = self
            .guild_store
            .logs(guild.id, 1, count)
            .await
            .map_err(|error| error.to_string())?;
        let last_index = logs.first().map(|log| log.id).unwrap_or(0);
        let datas = logs
            .into_iter()
            .map(|log| ro3_proto::romsg::guild_news_resp::NewsData {
                data: Some(ro3_proto::romsg::GuildNewsData {
                    news_cfg_id: log.cfg_id,
                    player_id: log.players.first().copied().unwrap_or(0),
                    param: Some(ro3_proto::romsg::LanguageData {
                        param: language_params(log.param),
                    }),
                    time: log.time,
                }),
                index: log.id,
            })
            .collect();
        self.send_game(
            session_id,
            msg_id::GUILD_NEWS,
            &GuildNewsResp {
                result: 0,
                datas,
                from_index: req.from_index,
                count: req.count,
                get_up: req.get_up,
                last_index,
                ..Default::default()
            },
        );
        Ok(())
    }

    pub(crate) async fn guild_event(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let req = ro3_proto::romsg::GuildEventReq::decode(body).map_err(|_| "bad GuildEventReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let Some((guild, _)) = self
            .guild_store
            .for_role(role.row.id)
            .await
            .map_err(|error| error.to_string())?
        else {
            self.send_game(
                session_id,
                msg_id::GUILD_EVENT,
                &ro3_proto::romsg::GuildEventResp {
                    result: ERROR_PARAMETER,
                    from_index: req.from_index,
                    count: req.count,
                    get_up: req.get_up,
                    only_show_me: req.only_show_me,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        let count = if req.count <= 0 {
            20
        } else {
            req.count.min(100)
        };
        let logs = self
            .guild_store
            .logs(guild.id, 2, count)
            .await
            .map_err(|error| error.to_string())?;
        let last_index = logs.first().map(|log| log.id).unwrap_or(0);
        let datas = logs
            .into_iter()
            .filter(|log| !req.only_show_me || log.players.contains(&role.row.id))
            .map(|log| ro3_proto::romsg::guild_event_resp::EventData {
                data: Some(ro3_proto::romsg::GuildEventData {
                    event_cfg_id: log.cfg_id,
                    player_id: log.players,
                    param: Some(ro3_proto::romsg::LanguageData {
                        param: language_params(log.param),
                    }),
                    time: log.time,
                }),
                index: log.id,
            })
            .collect();
        self.send_game(
            session_id,
            msg_id::GUILD_EVENT,
            &ro3_proto::romsg::GuildEventResp {
                result: 0,
                datas,
                from_index: req.from_index,
                count: req.count,
                get_up: req.get_up,
                only_show_me: req.only_show_me,
                last_index,
                ..Default::default()
            },
        );
        Ok(())
    }

    pub(crate) async fn guild_recommend(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = GuildRecommendListReq::decode(body).map_err(|_| "bad GuildRecommendListReq")?;
        if self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_none()
        {
            return Ok(());
        }
        let count = if req.count <= 0 {
            20
        } else {
            req.count.min(100)
        };
        let guilds = self
            .guild_store
            .list(&req.search_name, count.into())
            .await
            .map_err(|error| error.to_string())?;
        let total = guilds.len() as i32;
        let mut snapshots = Vec::new();
        for (guild, member_count) in guilds {
            let members = self.guild_store.members(guild.id).await.unwrap_or_default();
            let mut snap = snapshot(&guild, &members);
            snap.member_count = member_count;
            snap.total_member_count = member_count;
            snapshots.push(snap);
        }
        self.send_game(
            session_id,
            msg_id::GUILD_RECOMMEND,
            &GuildRecommendListResp {
                result: 0,
                guilds: snapshots,
                search_name: req.search_name,
                total_guild_count: total,
            },
        );
        Ok(())
    }

    async fn notify_guild_application(
        &self,
        guild_id: i64,
        application: &GuildApplicationRow,
        change_type: ro3_proto::romsg::guild_enter_apply_change_ntf::ChangeType,
    ) {
        let Some(leader_session) = self
            .guild_store
            .get(guild_id)
            .await
            .ok()
            .flatten()
            .and_then(|guild| self.role_owner.get(&guild.leader_id).copied())
        else {
            return;
        };
        let notify = GuildEnterApplyChangeNtf {
            change: vec![
                ro3_proto::romsg::guild_enter_apply_change_ntf::ApplyChangeInfo {
                    change_type: change_type as i32,
                    info: Some(application_info(application)),
                },
            ],
        };
        self.send_game(leader_session, msg_id::GUILD_APPLY_CHANGE, &notify);
    }

    pub(crate) async fn guild_apply(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let req = GuildEnterApplyReq::decode(body).map_err(|_| "bad GuildEnterApplyReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let guildless = self
            .guild_store
            .for_role(role.row.id)
            .await
            .map_err(|error| error.to_string())?
            .is_none();
        let mut response = GuildEnterApplyResp {
            result: 0,
            punish_time: 0,
            batch_apply: req.batch_apply,
            cancel: req.cancel,
            ..Default::default()
        };
        let mut seen = std::collections::HashSet::new();
        let mut successes = 0;
        for guild_id in req.guild_ids {
            if !seen.insert(guild_id) {
                continue;
            }
            let success = if req.cancel {
                self.guild_store
                    .cancel_application(guild_id, role.row.id)
                    .await
                    .unwrap_or(false)
            } else if guildless {
                match self
                    .guild_store
                    .apply(
                        guild_id,
                        role.row.id,
                        role.row.name.clone(),
                        role.row.career,
                        role.row.level,
                        crate::power_total(&role.power.current),
                        crate::now_secs() as i64,
                    )
                    .await
                {
                    Ok(inserted) => inserted,
                    Err(error) => {
                        tracing::warn!(session_id, %error, "guild application failed");
                        false
                    }
                }
            } else {
                false
            };
            if success {
                successes += 1;
                let application = GuildApplicationRow {
                    guild_id,
                    role_id: role.row.id,
                    name: role.row.name.clone(),
                    career: role.row.career,
                    level: role.row.level,
                    power: crate::power_total(&role.power.current),
                    applied: crate::now_secs() as i64,
                };
                self.notify_guild_application(
                    guild_id,
                    &application,
                    if req.cancel {
                        ro3_proto::romsg::guild_enter_apply_change_ntf::ChangeType::Delete
                    } else {
                        ro3_proto::romsg::guild_enter_apply_change_ntf::ChangeType::Add
                    },
                )
                .await;
            }
            response
                .apply_result
                .push(ro3_proto::romsg::guild_enter_apply_resp::ApplyResult {
                    result: if success { 0 } else { ERROR_PARAMETER },
                    guild_id,
                });
        }
        if response.apply_result.is_empty() || successes == 0 {
            response.result = ERROR_PARAMETER;
        }
        self.send_game(session_id, msg_id::GUILD_APPLY, &response);
        Ok(())
    }

    pub(crate) async fn guild_apply_ope(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = GuildEnterApplyOpeReq::decode(body).map_err(|_| "bad GuildEnterApplyOpeReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let Some((guild, member)) = self
            .guild_store
            .for_role(role.row.id)
            .await
            .map_err(|error| error.to_string())?
        else {
            self.send_game(
                session_id,
                msg_id::GUILD_APPLY_OPE,
                &GuildEnterApplyOpeResp {
                    result: ERROR_PARAMETER,
                    agree: req.agree,
                    is_batch: req.is_batch,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        if member.official != 1 {
            self.send_game(
                session_id,
                msg_id::GUILD_APPLY_OPE,
                &GuildEnterApplyOpeResp {
                    result: ERROR_PARAMETER,
                    agree: req.agree,
                    is_batch: req.is_batch,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        let applications = self
            .guild_store
            .applications(guild.id)
            .await
            .map_err(|error| error.to_string())?;
        let mut response = GuildEnterApplyOpeResp {
            result: 0,
            agree: req.agree,
            is_batch: req.is_batch,
            ..Default::default()
        };
        let mut seen = std::collections::HashSet::new();
        let mut successes = 0;
        for target in req.player_ids {
            if !seen.insert(target) {
                continue;
            }
            let Some(application) = applications
                .iter()
                .find(|application| application.role_id == target)
            else {
                response
                    .data
                    .push(ro3_proto::romsg::guild_enter_apply_ope_resp::ApplyRes {
                        result: ERROR_PARAMETER,
                        player_id: target,
                    });
                continue;
            };
            let success = if req.agree {
                self.guild_store
                    .add_member(
                        guild.id,
                        application.role_id,
                        application.name.clone(),
                        application.career,
                        application.level,
                        application.power,
                        crate::now_secs() as i64,
                    )
                    .await
                    .is_ok()
            } else {
                self.guild_store
                    .reject_application(guild.id, application.role_id)
                    .await
                    .unwrap_or(false)
            };
            if success {
                successes += 1;
                if req.agree {
                    self.log_guild(guild.id, 2, 8, vec![target], Vec::new())
                        .await;
                }
                self.notify_guild_application(
                    guild.id,
                    application,
                    ro3_proto::romsg::guild_enter_apply_change_ntf::ChangeType::Delete,
                )
                .await;
                if let Some(session) = self.role_owner.get(&target) {
                    self.send_guild_sync(*session).await;
                }
            }
            response
                .data
                .push(ro3_proto::romsg::guild_enter_apply_ope_resp::ApplyRes {
                    result: if success { 0 } else { ERROR_PARAMETER },
                    player_id: target,
                });
        }
        if response.data.is_empty() || successes == 0 {
            response.result = ERROR_PARAMETER;
        }
        self.send_game(session_id, msg_id::GUILD_APPLY_OPE, &response);
        self.broadcast_guild_full(guild.id).await;
        Ok(())
    }

    pub(crate) async fn guild_edit(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let req = GuildEditReq::decode(body).map_err(|_| "bad GuildEditReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let Some((guild, member)) = self
            .guild_store
            .for_role(role.row.id)
            .await
            .map_err(|error| error.to_string())?
        else {
            self.send_game(
                session_id,
                msg_id::GUILD_EDIT,
                &GuildEditResp {
                    result: ERROR_PARAMETER,
                    tp: req.tp as i64,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        if member.official != 1 || (req.guild_id != 0 && req.guild_id != guild.id) {
            self.send_game(
                session_id,
                msg_id::GUILD_EDIT,
                &GuildEditResp {
                    result: ERROR_PARAMETER,
                    tp: req.tp as i64,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        let name = match req.tp {
            2 => Some(req.name.trim().to_string()),
            _ => None,
        };
        let announce = match req.tp {
            1 => Some(req.announce),
            5 => Some(req.notice),
            _ => None,
        };
        let icon_blob = match req.tp {
            3 => Some(req.icon.unwrap_or_default().encode_to_vec()),
            _ => None,
        };
        let rights_input = req.right.map(|rights| {
            rights
                .data
                .into_iter()
                .map(|right| (right.right_type, right.abled_official))
                .collect::<Vec<_>>()
        });
        let valid = match req.tp {
            1 | 5 => announce.as_ref().is_some_and(|text| {
                text.chars().count() <= 200 && !text.chars().any(char::is_control)
            }),
            2 => name.as_ref().is_some_and(|name| {
                (2..=20).contains(&name.chars().count()) && !name.chars().any(char::is_control)
            }),
            3 | 4 | 7 => true,
            _ => false,
        };
        if !valid {
            self.send_game(
                session_id,
                msg_id::GUILD_EDIT,
                &GuildEditResp {
                    result: ERROR_PARAMETER,
                    tp: req.tp as i64,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        if !req.is_check {
            let saved = if req.tp == 4 {
                self.guild_store
                    .set_rights(
                        guild.id,
                        role.row.id,
                        rights_input.clone().unwrap_or_default(),
                    )
                    .await
            } else if req.tp == 7 {
                self.guild_store
                    .set_auto_create_helper(role.row.id, guild.id, req.auto_create_helper)
                    .await
            } else {
                self.guild_store
                    .edit(
                        guild.id,
                        role.row.id,
                        name.clone(),
                        announce.clone(),
                        icon_blob.clone(),
                    )
                    .await
            };
            if let Err(error) = saved {
                tracing::warn!(session_id, %error, "guild edit failed");
                self.send_game(
                    session_id,
                    msg_id::GUILD_EDIT,
                    &GuildEditResp {
                        result: ERROR_PARAMETER,
                        tp: req.tp as i64,
                        ..Default::default()
                    },
                );
                return Ok(());
            }
        }
        let Some(current) = self
            .guild_store
            .get(guild.id)
            .await
            .map_err(|error| error.to_string())?
        else {
            tracing::warn!(session_id, guild_id = guild.id, "guild missing after edit");
            self.send_game(
                session_id,
                msg_id::GUILD_EDIT,
                &GuildEditResp {
                    result: ERROR_PARAMETER,
                    tp: req.tp as i64,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        let rights = self
            .guild_store
            .rights(current.id)
            .await
            .unwrap_or_default();
        self.send_game(
            session_id,
            msg_id::GUILD_EDIT,
            &GuildEditResp {
                result: 0,
                tp: req.tp as i64,
                announce: current.announce.clone(),
                name: current.name.clone(),
                icon: Some(icon(&current)),
                right: Some(rights_proto(&rights)),
                notice: current.announce.clone(),
                ..Default::default()
            },
        );
        if !req.is_check {
            let notify = GuildBaseInfoChangeNtf {
                tp: if req.tp == 4 {
                    ro3_proto::romsg::guild_base_info_change_ntf::ChangeType::ChangeOfficalRight
                        as i32
                } else {
                    ro3_proto::romsg::guild_base_info_change_ntf::ChangeType::ChangeBase as i32
                },
                base: if req.tp == 4 {
                    None
                } else {
                    Some(
                        ro3_proto::romsg::guild_base_info_change_ntf::BaseChangeInfo {
                            name: current.name.clone(),
                            level: 1,
                            announce: current.announce.clone(),
                            history_names: vec![current.name.clone()],
                            status: current.status,
                            notice: current.announce.clone(),
                            max_member_count: 50,
                            ..Default::default()
                        },
                    )
                },
                icon: Some(icon(&current)),
                right: Some(rights_proto(&rights)),
                ..Default::default()
            };
            let members = self
                .guild_store
                .members(current.id)
                .await
                .unwrap_or_default();
            for member in &members {
                if let Some(session) = self.role_owner.get(&member.role_id) {
                    self.send_game(*session, msg_id::GUILD_BASE_CHANGE, &notify);
                    self.send_guild_sync(*session).await;
                }
            }
            self.broadcast_guild_full(current.id).await;
        }
        Ok(())
    }

    fn guild_creation_cost(data: &ro3_data::GameData) -> Result<Option<(i32, i64)>, ()> {
        for key in ["GuildCreateCostShow", "GuildCreateCost"] {
            let Some(row) = data.table("GuildSettingConfig").get(key) else {
                continue;
            };
            let Some(value) = row.get("_kValue").and_then(serde_json::Value::as_array) else {
                return Err(());
            };
            if value.len() < 2 {
                return Err(());
            }
            let entry = value[0].as_i64().ok_or(())?;
            let count = value[1].as_i64().ok_or(())?;
            if entry < 0 || count < 0 || entry > i64::from(i32::MAX) {
                return Err(());
            }
            if entry > 0 && count > 0 {
                return Ok(Some((entry as i32, count)));
            }
        }
        Ok(None)
    }

    fn guild_setting_i64(&self, key: &str, default: i64, min: i64, max: i64) -> i64 {
        self.world_data
            .data()
            .table("GuildSettingConfig")
            .get(key)
            .and_then(|row| row.get("_kValue"))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(default)
            .clamp(min, max)
    }

    fn guild_responder_limit(&self) -> i64 {
        self.guild_setting_i64("GuildResponsePeopleLimit", 3, 1, 50)
    }

    fn guild_response_time_limit_ms(&self) -> i64 {
        self.guild_setting_i64("GuildResponseTimeLimit", 86_400, 1, 2_592_000)
            .saturating_mul(1000)
    }

    pub(crate) async fn guild_create(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = GuildCreateReq::decode(body).map_err(|_| "bad GuildCreateReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let name = req.name.trim();
        let valid = (2..=20).contains(&name.chars().count())
            && !name.chars().any(char::is_control)
            && self
                .guild_store
                .for_role(role.row.id)
                .await
                .map_err(|error| error.to_string())?
                .is_none();
        if !valid {
            self.send_game(
                session_id,
                msg_id::GUILD_CREATE,
                &GuildCreateResp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(());
        }
        let founding = self.config.guild_founding == crate::GuildFoundingMode::Responders;
        let cost = match Self::guild_creation_cost(self.world_data.data()) {
            Ok(cost) => cost,
            Err(()) => {
                self.send_game(
                    session_id,
                    msg_id::GUILD_CREATE,
                    &GuildCreateResp {
                        result: ERROR_PARAMETER,
                    },
                );
                return Ok(());
            }
        };
        if req.only_check {
            self.send_game(
                session_id,
                msg_id::GUILD_CREATE,
                &GuildCreateResp { result: 0 },
            );
            return Ok(());
        }
        let created = if founding {
            self.guild_store
                .create_founding(
                    role.row.id,
                    name.into(),
                    role.row.career,
                    role.row.level,
                    crate::power_total(&role.power.current),
                    req.announce,
                    req.icon.unwrap_or_default().encode_to_vec(),
                    req.auto_create_helper,
                    crate::now_ms().saturating_add(self.guild_response_time_limit_ms() as u64)
                        as i64,
                    cost,
                    crate::now_secs() as i64,
                )
                .await
        } else if let Some(cost) = cost {
            self.guild_store
                .create_with_cost(
                    role.row.id,
                    name.into(),
                    role.row.career,
                    role.row.level,
                    crate::power_total(&role.power.current),
                    req.announce,
                    req.icon.unwrap_or_default().encode_to_vec(),
                    cost,
                    crate::now_secs() as i64,
                )
                .await
        } else {
            self.guild_store
                .create(
                    role.row.id,
                    name.into(),
                    role.row.career,
                    role.row.level,
                    crate::power_total(&role.power.current),
                    req.announce,
                    req.icon.unwrap_or_default().encode_to_vec(),
                    crate::now_secs() as i64,
                )
                .await
                .map(|guild_id| (guild_id, Vec::new()))
        };
        let (guild_id, committed_items) = match created {
            Ok(created) => created,
            Err(_) => {
                self.send_game(
                    session_id,
                    msg_id::GUILD_CREATE,
                    &GuildCreateResp {
                        result: ERROR_PARAMETER,
                    },
                );
                return Ok(());
            }
        };
        self.send_game(
            session_id,
            msg_id::GUILD_CREATE,
            &GuildCreateResp { result: 0 },
        );
        self.ensure_guild_buildings(guild_id).await;
        if !founding {
            self.log_guild(guild_id, 1, 13, vec![role.row.id], Vec::new())
                .await;
            self.log_guild(guild_id, 2, 13, vec![role.row.id], Vec::new())
                .await;
        }
        if cost.is_some() {
            if let Some(live) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                live.items = committed_items;
            }
            self.send_items_sync(session_id).await;
        }
        self.send_guild_sync(session_id).await;
        self.broadcast_guild_full(guild_id).await;
        Ok(())
    }

    async fn live_founding(&self, guild_id: i64) -> Option<GuildFoundingRow> {
        let founding = self.guild_store.founding(guild_id).await.ok()??;
        (founding.guild.status == GuildStatus::PreCreate as i32
            && founding.helper_deadline_ms > crate::now_ms() as i64)
            .then_some(founding)
    }

    async fn send_founding_mail(
        &self,
        role_id: i64,
        setting: &str,
        default_template: i64,
        params: Vec<MailContentParam>,
    ) {
        let Some(mail) = self.config.mail.clone() else {
            return;
        };
        let template = self.guild_setting_i64(setting, default_template, 1, i32::MAX as i64) as i32;
        if let Err(error) = mail
            .deliver_template_mail(role_id, template, params, Vec::new())
            .await
        {
            tracing::warn!(role_id, template, %error, "founding mail delivery failed");
        }
    }

    async fn notify_helper_joined(&mut self, guild_id: i64, role_id: i64, formed: bool) {
        let Ok(members) = self.guild_store.members(guild_id).await else {
            return;
        };
        let Some(member) = members.into_iter().find(|member| member.role_id == role_id) else {
            return;
        };
        let info = helper_info(
            self,
            member.role_id,
            member.name.clone(),
            member.level,
            member.career,
            member.power,
            member.joined,
        );
        if let Some(session) = self.role_owner.get(&role_id) {
            self.send_guild_sync(*session).await;
        }
        self.broadcast_helper_change(guild_id, 1, info).await;
        self.broadcast_guild_full(guild_id).await;
        self.push_helper_redot(guild_id).await;
        if formed {
            let members = self.guild_store.members(guild_id).await.unwrap_or_default();
            let mut founders = members;
            founders.sort_by_key(|member| (member.official != 1, member.joined, member.role_id));
            founders.truncate(3);
            let players = founders
                .iter()
                .map(|member| member.role_id)
                .collect::<Vec<_>>();
            let params = founders
                .into_iter()
                .map(|member| GuildLogParam::Text(member.name))
                .collect::<Vec<_>>();
            self.log_guild_params(guild_id, 1, 13, players.clone(), params.clone())
                .await;
            self.log_guild_params(guild_id, 2, 13, players, params)
                .await;
            if let Ok(Some(guild)) = self.guild_store.get(guild_id).await {
                self.send_founding_mail(
                    guild.leader_id,
                    "GuildMail17",
                    1017,
                    vec![MailContentParam::Text(guild.name)],
                )
                .await;
            }
        }
    }

    pub(crate) async fn guild_helper_list(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req =
            GuildCreateHelperListReq::decode(body).map_err(|_| "bad GuildCreateHelperListReq")?;
        let mut data = Vec::new();
        for founding in self
            .guild_store
            .list_foundings(crate::now_ms() as i64)
            .await
            .unwrap_or_default()
        {
            if !req.search_name.is_empty()
                && !founding
                    .guild
                    .name
                    .to_lowercase()
                    .contains(&req.search_name.to_lowercase())
            {
                continue;
            }
            let Ok(members) = self.guild_store.members(founding.guild.id).await else {
                continue;
            };
            data.push(
                ro3_proto::romsg::guild_create_helper_list_resp::GuildHelperInfo {
                    guild: Some(snapshot(&founding.guild, &members)),
                    finish_time: founding.helper_deadline_ms,
                },
            );
        }
        self.send_game(
            session_id,
            msg_id::GUILD_HELPER_LIST,
            &GuildCreateHelperListResp {
                result: 0,
                data,
                search_name: req.search_name,
            },
        );
        Ok(())
    }

    pub(crate) async fn guild_helper_respond(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req =
            GuildCreateHelperOpeReq::decode(body).map_err(|_| "bad GuildCreateHelperOpeReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        let mut response = GuildCreateHelperOpeResp::default();
        if req.guild_ids.is_empty()
            || self
                .guild_store
                .for_role(role.row.id)
                .await
                .unwrap_or(None)
                .is_some()
        {
            response.result = ERROR_PARAMETER;
        } else {
            let mut failure = 0;
            for guild_id in req.guild_ids.iter().copied().take(50) {
                let result = self
                    .guild_store
                    .respond_to_founding(
                        guild_id,
                        role.row.id,
                        role.row.name.clone(),
                        role.row.career,
                        role.row.level,
                        crate::now_ms() as i64,
                        self.guild_responder_limit(),
                        self.guild_setting_i64("GuildResponseMaxNum", 50, 1, 500),
                        self.guild_setting_i64("GuildPersonResponseMaxNum", 10, 1, 500),
                        false,
                    )
                    .await;
                let (success, joined, formed) = match result {
                    Ok(Some((_, formed))) => (true, true, formed),
                    Ok(None) => (true, false, false),
                    Err(_) => (false, false, false),
                };
                if joined {
                    self.notify_helper_joined(guild_id, role.row.id, formed)
                        .await;
                } else if success {
                    self.push_helper_redot(guild_id).await;
                    self.broadcast_guild_full(guild_id).await;
                }
                if !success && failure == 0 {
                    failure = ERR_NOT_RESPONDING;
                }
                response.helper_result.push(
                    ro3_proto::romsg::guild_create_helper_ope_resp::HelperResultData {
                        guild_id,
                        success,
                    },
                );
            }
            if !response.helper_result.iter().any(|result| result.success) {
                response.result = failure;
            }
        }
        self.send_game(session_id, msg_id::GUILD_HELPER_RESPOND, &response);
        Ok(())
    }

    pub(crate) async fn guild_helper_pull(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let _ =
            PullCreateHelperApplyReq::decode(body).map_err(|_| "bad PullCreateHelperApplyReq")?;
        let mut response = PullCreateHelperApplyRes::default();
        if let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        {
            if let Ok(Some((guild, member))) = self.guild_store.for_role(role.row.id).await {
                if member.official == 1 && self.live_founding(guild.id).await.is_some() {
                    response.create_helper_apply_data = self
                        .guild_store
                        .helpers(guild.id)
                        .await
                        .unwrap_or_default()
                        .iter()
                        .map(|application| {
                            helper_info(
                                self,
                                application.role_id,
                                application.name.clone(),
                                application.level,
                                application.career,
                                application.power,
                                application.applied,
                            )
                        })
                        .collect();
                }
            }
        }
        self.send_game(session_id, msg_id::GUILD_HELPER_PULL, &response);
        Ok(())
    }

    pub(crate) async fn guild_helper_decide(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req =
            CreateHelperApplyOpeReq::decode(body).map_err(|_| "bad CreateHelperApplyOpeReq")?;
        let Some(actor) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        let mut response = CreateHelperApplyOpeRes {
            agree: req.agree,
            is_batch: req.is_batch,
            ..Default::default()
        };
        let own = self.guild_store.for_role(actor).await.unwrap_or(None);
        let Some((guild, member)) = own else {
            response.result = ERROR_PARAMETER;
            self.send_game(session_id, msg_id::GUILD_HELPER_DECIDE, &response);
            return Ok(());
        };
        if member.official != 1 || self.live_founding(guild.id).await.is_none() {
            response.result = ERR_NO_PERMISSION;
            self.send_game(session_id, msg_id::GUILD_HELPER_DECIDE, &response);
            return Ok(());
        }
        let mut ids = req.player_id_list.clone();
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            ids = self
                .guild_store
                .helpers(guild.id)
                .await
                .unwrap_or_default()
                .iter()
                .map(|application| application.role_id)
                .collect();
        }
        if ids.is_empty() {
            response.result = ERROR_PARAMETER;
        }
        for role_id in ids {
            let decision = self
                .guild_store
                .decide_helper(
                    actor,
                    guild.id,
                    role_id,
                    req.agree,
                    crate::now_ms() as i64,
                    self.guild_responder_limit(),
                )
                .await;
            let Ok(decision) = decision else {
                continue;
            };
            if decision.accepted {
                response.player_id_list.push(role_id);
                self.notify_helper_joined(guild.id, role_id, decision.formed)
                    .await;
            } else if decision.removed {
                response.player_id_list.push(role_id);
            }
        }
        self.broadcast_guild_full(guild.id).await;
        self.push_helper_redot(guild.id).await;
        self.send_game(session_id, msg_id::GUILD_HELPER_DECIDE, &response);
        Ok(())
    }

    pub(crate) async fn guild_helper_invite(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = InviteCreateHelperTokenReq::decode(body)
            .map_err(|_| "bad InviteCreateHelperTokenReq")?;
        let Some(actor) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        let mut result = ERR_NO_PERMISSION;
        let mut token = 0;
        let own = self.guild_store.for_role(actor).await.unwrap_or(None);
        if let Some((guild, member)) = own {
            if member.official == 1 && self.live_founding(guild.id).await.is_some() {
                let now = crate::now_ms();
                let target_online = self
                    .role_owner
                    .get(&req.invite_player_id)
                    .and_then(|session| self.sessions.get(session));
                let target_guild = self
                    .guild_store
                    .for_role(req.invite_player_id)
                    .await
                    .unwrap_or(None);
                let members = self.guild_store.members(guild.id).await.unwrap_or_default();
                result = if target_online.is_none() || target_guild.is_some() {
                    ERROR_PARAMETER
                } else if members.len() as i64 >= self.guild_responder_limit() {
                    ERR_RESPONDER_LIST_FULL
                } else if self.helper_invites.values().any(|invite| {
                    invite.guild_id == guild.id
                        && invite.recipient == req.invite_player_id
                        && invite.expires_ms > now
                }) {
                    ERR_INVITE_AGAIN_LATER
                } else {
                    0
                };
                if result == 0 {
                    if let Some(&target_session) = self.role_owner.get(&req.invite_player_id) {
                        self.helper_invites
                            .retain(|_, invite| invite.expires_ms > now);
                        self.next_helper_token = self.next_helper_token.saturating_add(1);
                        token = self.next_helper_token;
                        self.helper_invites.insert(
                            token,
                            GuildHelperInvite {
                                guild_id: guild.id,
                                recipient: req.invite_player_id,
                                expires_ms: now
                                    + self.guild_setting_i64("GuildResponseInviteTime", 30, 1, 3600)
                                        as u64
                                        * 1000,
                            },
                        );
                        self.send_game(
                            target_session,
                            msg_id::GUILD_HELPER_INVITE_NOTIFY,
                            &InviteCreateHelperNotify {
                                token,
                                player_id: actor,
                                guild_id: guild.id,
                                helper_count: members.len() as i32,
                                guild_name: guild.name,
                            },
                        );
                    } else {
                        result = ERROR_PARAMETER;
                    }
                }
            }
        }
        self.send_game(
            session_id,
            msg_id::GUILD_HELPER_INVITE,
            &InviteCreateHelperTokenRes { token, result },
        );
        Ok(())
    }

    pub(crate) async fn guild_helper_invite_ope(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req =
            InviteCreateHelperOpeReq::decode(body).map_err(|_| "bad InviteCreateHelperOpeReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        let mut result = ERR_INVITATION_INVALID;
        let invite = self.helper_invites.get(&req.token).cloned();
        if let Some(invite) = invite {
            if invite.recipient == role.row.id {
                result = if invite.expires_ms < crate::now_ms() {
                    ERR_RESPONSE_INVITE_EXPIRED
                } else {
                    0
                };
                self.helper_invites.remove(&req.token);
                if result == 0 && req.agree {
                    match self
                        .guild_store
                        .respond_to_founding(
                            invite.guild_id,
                            role.row.id,
                            role.row.name.clone(),
                            role.row.career,
                            role.row.level,
                            crate::now_ms() as i64,
                            self.guild_responder_limit(),
                            self.guild_setting_i64("GuildResponseMaxNum", 50, 1, 500),
                            self.guild_setting_i64("GuildPersonResponseMaxNum", 10, 1, 500),
                            true,
                        )
                        .await
                    {
                        Ok(Some((_, formed))) => {
                            self.notify_helper_joined(invite.guild_id, role.row.id, formed)
                                .await;
                        }
                        _ => result = ERR_NOT_RESPONDING,
                    }
                }
            }
        }
        self.send_game(
            session_id,
            msg_id::GUILD_HELPER_INVITE_OPE,
            &InviteCreateHelperOpeRes { result },
        );
        Ok(())
    }

    pub(crate) async fn guild_helper_leave(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req =
            GuildCreateHelperLeaveReq::decode(body).map_err(|_| "bad GuildCreateHelperLeaveReq")?;
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        let mut result = ERR_NO_PERMISSION;
        let own = self.guild_store.for_role(role_id).await.ok().flatten();
        if let Some((guild, member)) = own {
            if guild.id == req.guild_id
                && member.official != 1
                && self.live_founding(guild.id).await.is_some()
                && self
                    .guild_store
                    .leave(role_id)
                    .await
                    .ok()
                    .flatten()
                    .is_some()
            {
                result = 0;
                self.broadcast_helper_change(
                    guild.id,
                    2,
                    GuildCreateHelperInfo {
                        player_id: role_id,
                        ..Default::default()
                    },
                )
                .await;
                self.clear_guild_state(session_id, &guild).await;
                self.broadcast_guild_full(guild.id).await;
            }
        }
        self.send_game(
            session_id,
            msg_id::GUILD_HELPER_LEAVE,
            &GuildCreateHelperLeaveResp {
                result,
                guild_id: req.guild_id,
            },
        );
        Ok(())
    }

    pub(crate) async fn guild_cancel_create(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let _ = GuildCancelCreateReq::decode(body).map_err(|_| "bad GuildCancelCreateReq")?;
        let Some(actor) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        let mut result = ERR_NO_PERMISSION;
        if let Ok(Some((guild, member))) = self.guild_store.for_role(actor).await {
            if member.official == 1 && self.live_founding(guild.id).await.is_some() {
                let members = self.guild_store.members(guild.id).await.unwrap_or_default();
                if let Ok(Some(items)) = self
                    .guild_store
                    .cancel_founding(actor, guild.id, crate::now_ms() as i64)
                    .await
                {
                    result = 0;
                    if let Some(live) = self
                        .sessions
                        .get_mut(&session_id)
                        .and_then(|session| session.role.as_mut())
                    {
                        live.items = items;
                    }
                    self.send_items_sync(session_id).await;
                    self.send_founding_mail(
                        actor,
                        "GuildMail18",
                        1018,
                        vec![
                            MailContentParam::Number(
                                self.guild_setting_i64(
                                    "GuildResponseTimeLimit",
                                    86_400,
                                    1,
                                    2_592_000,
                                ) / 3600,
                            ),
                            MailContentParam::Number(self.guild_responder_limit()),
                        ],
                    )
                    .await;
                    self.helper_invites
                        .retain(|_, invite| invite.guild_id != guild.id);
                    for member in members {
                        if let Some(session) = self.role_owner.get(&member.role_id) {
                            self.clear_guild_state(*session, &guild).await;
                        }
                    }
                }
            }
        }
        self.send_game(
            session_id,
            msg_id::GUILD_CANCEL_CREATE,
            &GuildCancleCreateResp { result },
        );
        Ok(())
    }

    pub(crate) async fn expire_guild_foundings(&mut self) {
        let expired = self
            .guild_store
            .expire_foundings(crate::now_ms() as i64)
            .await;
        for founding in expired {
            self.send_founding_mail(
                founding.founder_id,
                "GuildMail18",
                1018,
                vec![
                    MailContentParam::Number(
                        self.guild_setting_i64("GuildResponseTimeLimit", 86_400, 1, 2_592_000)
                            / 3600,
                    ),
                    MailContentParam::Number(self.guild_responder_limit()),
                ],
            )
            .await;
            for member_id in &founding.members {
                if let Some(session) = self.role_owner.get(member_id) {
                    self.clear_expired_guild_state(*session).await;
                }
            }
            if !founding.refund_items.is_empty() {
                if let Some(session) = self.role_owner.get(&founding.founder_id) {
                    let session = *session;
                    if let Some(live) = self
                        .sessions
                        .get_mut(&session)
                        .and_then(|session| session.role.as_mut())
                    {
                        live.items = founding.refund_items;
                    }
                    self.send_items_sync(session).await;
                }
            }
            self.helper_invites
                .retain(|_, invite| invite.guild_id != founding.guild_id);
        }
    }

    pub(crate) async fn guild_recommend_players(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req =
            PullRecommendPlayersReq::decode(body).map_err(|_| "bad PullRecommendPlayersReq")?;
        let Some(actor) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        let mut response = PullRecommendPlayersRes {
            r#type: req.r#type,
            label: req.label,
            ..Default::default()
        };
        let own = self
            .guild_store
            .for_role(actor.row.id)
            .await
            .unwrap_or(None);
        let Some((guild, member)) = own else {
            response.result = ERROR_PARAMETER;
            self.send_game(session_id, msg_id::GUILD_RECOMMEND_PLAYERS, &response);
            return Ok(());
        };
        let normal = guild.status == GuildStatus::Normal as i32;
        let permitted = match RecommendLabel::try_from(req.label) {
            Ok(RecommendLabel::InviteJoinGuild) => {
                normal
                    && (member.official == 1
                        || self
                            .guild_store
                            .rights(guild.id)
                            .await
                            .unwrap_or_default()
                            .iter()
                            .any(|(right, officials)| {
                                *right == 7 && officials.contains(&member.official)
                            }))
            }
            Ok(RecommendLabel::InviteJoinGuildHelper) => {
                !normal && member.official == 1 && self.live_founding(guild.id).await.is_some()
            }
            _ => false,
        };
        let now = crate::now_ms();
        let previous = self
            .guild_recommend_at
            .get(&actor.row.id)
            .copied()
            .unwrap_or(0);
        response.result = if !permitted {
            ERR_NO_PERMISSION
        } else if previous.saturating_add(3000) > now {
            10023
        } else {
            0
        };
        if response.result == 0 {
            self.guild_recommend_at.insert(actor.row.id, now);
            let mut candidates = Vec::new();
            for session in self.sessions.values() {
                let Some(role) = session.role.as_ref() else {
                    continue;
                };
                if role.row.id == actor.row.id || role.scene_loading {
                    continue;
                }
                if self
                    .guild_store
                    .for_role(role.row.id)
                    .await
                    .unwrap_or(None)
                    .is_some()
                {
                    continue;
                }
                candidates.push((
                    (i64::from(role.row.level) - i64::from(actor.row.level)).abs(),
                    role.row.id,
                ));
            }
            candidates.sort();
            let limit = self.guild_setting_i64("GuildRecruitInviteListNum", 20, 1, 100) as usize;
            for (_, role_id) in candidates.into_iter().take(limit) {
                let is_invited = if normal {
                    self.guild_invites.contains_key(&(guild.id, role_id))
                } else {
                    self.helper_invites
                        .values()
                        .any(|invite| invite.guild_id == guild.id && invite.recipient == role_id)
                };
                response.recommend_list.push(RecommendPlayerInfo {
                    player_id: role_id,
                    area: i64::from(self.config.cluster_id),
                    is_invited,
                });
            }
        }
        self.send_game(session_id, msg_id::GUILD_RECOMMEND_PLAYERS, &response);
        Ok(())
    }

    fn guild_whitelisted(&self, role: &RoleInWorld, index: usize) -> bool {
        let table = if role.instance_id != 0 {
            "DungeonConfig"
        } else {
            "MapConfig"
        };
        self.world_data
            .data()
            .table(table)
            .get(&role.scene.to_string())
            .and_then(|row| row.get("_kGuildWhitelist"))
            .and_then(serde_json::Value::as_array)
            .and_then(|values| values.get(index))
            .and_then(serde_json::Value::as_i64)
            == Some(1)
    }

    fn role_in_combat(&self, role_id: i64) -> bool {
        self.monsters
            .values()
            .any(|monster| monster.target == Some(role_id) || monster.threat.contains_key(&role_id))
    }

    fn guild_rally_cost(&self) -> Option<i64> {
        let values = self
            .world_data
            .data()
            .table("GuildSettingConfig")
            .get("GuildGatherCost")
            .and_then(|row| row.get("_kValue"))
            .and_then(serde_json::Value::as_array);
        match values {
            Some(values) if values.len() == 2 && values[0].as_i64() == Some(104) => {
                values[1].as_i64().filter(|amount| *amount > 0)
            }
            Some(_) => None,
            None => Some(5),
        }
    }

    async fn publish_guild_resource(&self, guild_id: i64) {
        let Ok((funds, prestige, contribution)) = self.guild_store.guild_resources(guild_id).await
        else {
            return;
        };
        let notify = GuildBaseInfoChangeNtf {
            tp: ro3_proto::romsg::guild_base_info_change_ntf::ChangeType::ChangeResource as i32,
            resource: Some(GuildResource {
                money: funds,
                contribute: contribution,
                reputation: prestige,
                ..Default::default()
            }),
            ..Default::default()
        };
        let members = self.guild_store.members(guild_id).await.unwrap_or_default();
        for member in members {
            if let Some(session) = self.role_owner.get(&member.role_id) {
                self.send_game(*session, msg_id::GUILD_BASE_CHANGE, &notify);
            }
        }
    }

    pub(crate) async fn guild_convene(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let _ = GuildConveneReq::decode(body).map_err(|_| "bad guild convene request")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        let Some((guild, member)) = self.guild_store.for_role(role.row.id).await.unwrap_or(None)
        else {
            self.send_game(
                session_id,
                msg_id::GUILD_CONVENE,
                &GuildConveneRes {
                    result: crate::ERROR_NOT_IN_GUILD,
                },
            );
            return Ok(());
        };
        let rights = self.guild_store.rights(guild.id).await.unwrap_or_default();
        let permitted = member.official == 1
            || rights
                .iter()
                .any(|(right, officials)| *right == 22 && officials.contains(&member.official));
        let now = crate::now_ms();
        let cooldown_ms = self.guild_setting_i64("GuildGatherCD", 300, 0, 86_400) as u64 * 1000;
        let Some(cost) = self.guild_rally_cost() else {
            self.send_game(
                session_id,
                msg_id::GUILD_CONVENE,
                &GuildConveneRes {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(());
        };
        let resources = self
            .guild_store
            .guild_resources(guild.id)
            .await
            .unwrap_or((0, 0, 0));
        let mut result = if guild.status != GuildStatus::Normal as i32 {
            crate::ERROR_FEATURE_UNAVAILABLE
        } else if !permitted {
            ERR_NO_PERMISSION
        } else if self
            .guild_last_rally_ms
            .get(&guild.id)
            .is_some_and(|last| now.saturating_sub(*last) < cooldown_ms)
        {
            ERR_RALLY_COOLDOWN
        } else if !self.guild_whitelisted(&role, 0) || self.role_in_combat(role.row.id) {
            ERR_RALLY_AREA
        } else if resources.0 < cost {
            ERR_GUILD_FUNDS_SHORT
        } else {
            0
        };
        if result == 0 {
            match self
                .guild_store
                .spend_guild_funds(role.row.id, guild.id, cost)
                .await
            {
                Ok(_) => {}
                Err(_) => result = ERR_GUILD_FUNDS_SHORT,
            }
        }
        self.send_game(
            session_id,
            msg_id::GUILD_CONVENE,
            &GuildConveneRes { result },
        );
        if result != 0 {
            return Ok(());
        }
        self.guild_last_rally_ms.insert(guild.id, now);
        self.guild_rallies.retain(|_, rally| rally.expires_ms > now);
        self.next_guild_rally_token = self.next_guild_rally_token.saturating_add(1);
        let token = self.next_guild_rally_token;
        let invite_ms = self.guild_setting_i64("GuildGatherInviteTime", 60, 1, 3600) as u64 * 1000;
        self.guild_rallies.insert(
            token,
            GuildRally {
                guild_id: guild.id,
                caller: role.row.id,
                scene: role.scene,
                point: ro3_data::MapPoint {
                    x: role.pos[0],
                    y: role.pos[1],
                    z: role.pos[2],
                    face: role.face,
                },
                expires_ms: now.saturating_add(invite_ms),
            },
        );
        self.publish_guild_resource(guild.id).await;
        let notify = GuildConveneNtf {
            player_id: role.row.id,
            token,
        };
        let members = self.guild_store.members(guild.id).await.unwrap_or_default();
        for member in members {
            if member.role_id == role.row.id {
                continue;
            }
            if let Some(session) = self.role_owner.get(&member.role_id) {
                self.send_game(*session, msg_id::GUILD_CONVENE_NOTIFY, &notify);
            }
        }
        Ok(())
    }

    pub(crate) async fn guild_confirm_convene(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = ConfirmConveneReq::decode(body).map_err(|_| "bad guild confirm convene")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        let Some((guild, _)) = self.guild_store.for_role(role.row.id).await.unwrap_or(None) else {
            self.send_game(
                session_id,
                msg_id::GUILD_CONFIRM_CONVENE,
                &ConfirmConveneRes {
                    result: crate::ERROR_NOT_IN_GUILD,
                },
            );
            return Ok(());
        };
        let rally = self.guild_rallies.get(&req.token).cloned();
        let result = match rally.as_ref() {
            None => ERR_INVITATION_INVALID,
            Some(rally) if rally.guild_id != guild.id || rally.caller == role.row.id => {
                ERR_INVITATION_INVALID
            }
            Some(rally) if rally.expires_ms < crate::now_ms() => ERR_RALLY_EXPIRED,
            Some(_)
                if role.scene_loading
                    || role.instance_id != 0
                    || role.dead
                    || self.role_in_combat(role.row.id)
                    || !self.guild_whitelisted(&role, 1) =>
            {
                ERR_RALLY_TARGET_AREA
            }
            Some(_) => 0,
        };
        self.send_game(
            session_id,
            msg_id::GUILD_CONFIRM_CONVENE,
            &ConfirmConveneRes { result },
        );
        if result != 0 {
            return Ok(());
        }
        let rally = rally.expect("successful rally");
        if rally.scene == role.scene {
            self.teleport_in_map(session_id, rally.point);
        } else {
            self.cross_map_travel(session_id, rally.scene, rally.point, 0);
        }
        Ok(())
    }

    fn guild_day_start(&self, now_secs: i64) -> i64 {
        let offset = self.config.utc_offset_seconds;
        let shifted = now_secs.saturating_add(offset).saturating_sub(5 * 3600);
        shifted.div_euclid(86_400) * 86_400 - offset + 5 * 3600
    }

    fn guild_email_content_limit(&self) -> usize {
        self.world_data
            .data()
            .table("GuildSettingConfig")
            .get("GuildEmailContentNumNew")
            .and_then(|row| row.get("_kValue"))
            .and_then(serde_json::Value::as_array)
            .and_then(|values| values.last())
            .and_then(serde_json::Value::as_i64)
            .filter(|limit| *limit > 0)
            .map(|limit| limit as usize)
            .unwrap_or(80)
    }

    fn guild_text_sensitive(&self, text: &str) -> bool {
        let text = text.to_lowercase();
        self.config
            .guild_blocked_words
            .iter()
            .filter(|word| !word.trim().is_empty())
            .map(|word| word.to_lowercase())
            .any(|word| text.contains(&word))
    }

    pub(crate) async fn guild_broad_email(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = GuildBroadEmailReq::decode(body).map_err(|_| "bad guild broad email")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        let content = req.req.map(|req| req.content).unwrap_or_default();
        let now = crate::now_ms() as i64;
        let now_secs = now / 1000;
        let day_start = self.guild_day_start(now_secs);
        let Some((guild, member)) = self.guild_store.for_role(role.row.id).await.unwrap_or(None)
        else {
            self.send_game(
                session_id,
                msg_id::GUILD_BROAD_EMAIL,
                &GuildBroadEmailResp {
                    result: crate::ERROR_NOT_IN_GUILD,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        let right = self.guild_setting_i64("GuildSendEmailPermission", 6, 0, 100);
        let rights = self.guild_store.rights(guild.id).await.unwrap_or_default();
        let permitted = member.official == 1
            || rights.iter().any(|(candidate, officials)| {
                *candidate == right && officials.contains(&member.official)
            });
        let daily_limit = self.guild_setting_i64("GuildMassEmailNum", 10, 1, 10_000);
        let cooldown_ms = self.guild_setting_i64("GuildMassEmailCD", 3600, 0, 7 * 86_400) * 1000;
        let (mut count, mut next_ms) = self
            .guild_store
            .guild_broad_email_state(guild.id, day_start)
            .await
            .unwrap_or((0, 0));
        let content_limit = self.guild_email_content_limit();
        let mut result = if !permitted {
            ERR_NO_PERMISSION
        } else if content.trim().is_empty() {
            ERR_GUILD_MAIL_CONTENT
        } else if content.encode_utf16().count() > content_limit {
            ERR_GUILD_TEXT_LENGTH
        } else if self.guild_text_sensitive(&content) {
            ERR_TEXT_SENSITIVE
        } else if self.config.mail.is_none() {
            crate::ERROR_FEATURE_UNAVAILABLE
        } else if count >= daily_limit {
            ERR_GUILD_MAIL_DAILY
        } else if now < next_ms {
            crate::ERROR_COOLDOWN
        } else {
            0
        };
        if result == 0 {
            let requested_next = now.saturating_add(cooldown_ms);
            match self
                .guild_store
                .reserve_guild_broad_email(
                    role.row.id,
                    guild.id,
                    day_start,
                    now,
                    requested_next,
                    daily_limit,
                )
                .await
            {
                Ok((reserved_count, reserved_next)) => {
                    count = reserved_count;
                    next_ms = reserved_next;
                }
                Err(_) => {
                    (count, next_ms) = self
                        .guild_store
                        .guild_broad_email_state(guild.id, day_start)
                        .await
                        .unwrap_or((count, next_ms));
                    result = if count >= daily_limit {
                        ERR_GUILD_MAIL_DAILY
                    } else {
                        crate::ERROR_COOLDOWN
                    };
                }
            }
        }
        self.send_game(
            session_id,
            msg_id::GUILD_BROAD_EMAIL,
            &GuildBroadEmailResp {
                result,
                next_broad_email_time: next_ms,
                broad_email_limit: count,
            },
        );
        if result != 0 {
            return Ok(());
        }
        let notify = GuildBaseInfoChangeNtf {
            tp: ro3_proto::romsg::guild_base_info_change_ntf::ChangeType::ChangeBroadEmail as i32,
            next_broad_email_time: next_ms,
            broad_email_limit: count.clamp(0, i32::MAX as i64) as i32,
            ..Default::default()
        };
        let mut members = self.guild_store.members(guild.id).await.unwrap_or_default();
        members.sort_by_key(|member| member.role_id);
        for member in &members {
            if let Some(session) = self.role_owner.get(&member.role_id) {
                self.send_game(*session, msg_id::GUILD_BASE_CHANGE, &notify);
            }
        }
        if let Some(mail) = self.config.mail.clone() {
            for member in members {
                if let Err(error) = mail
                    .deliver_guild_mail(
                        member.role_id,
                        guild.name.clone(),
                        content.clone(),
                        role.row.name.clone(),
                        role.row.id,
                    )
                    .await
                {
                    tracing::warn!(
                        guild = guild.id,
                        role = member.role_id,
                        %error,
                        "guild group mail delivery failed"
                    );
                }
            }
        }
        Ok(())
    }

    pub(crate) fn guild_week_starts(&self, now: i64) -> (i64, i64) {
        let offset = self.config.utc_offset_seconds;
        let day = (now + offset).div_euclid(86_400);
        let weekday = (day + 3).rem_euclid(7);
        let monday = day - weekday;
        let start = monday * 86_400 - offset + 5 * 3600;
        (start, start - 7 * 86_400)
    }

    pub(crate) async fn flush_guild_currency_deposit(&mut self, session_id: u64) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return;
        };
        let amounts = role
            .currency
            .iter()
            .copied()
            .filter(|(entry, amount)| (104..=107).contains(entry) && *amount > 0)
            .collect::<Vec<_>>();
        if amounts.is_empty() {
            return;
        }
        let Ok(Some((guild, _))) = self.guild_store.for_role(role.row.id).await else {
            return;
        };
        let (week_start, previous_week_start) = self.guild_week_starts(crate::now_secs() as i64);
        let Ok(currency) = self
            .guild_store
            .deposit_guild_currencies(
                role.row.id,
                guild.id,
                amounts,
                week_start,
                previous_week_start,
            )
            .await
        else {
            return;
        };
        if let Some(live) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            live.currency = currency;
        }
    }

    async fn ensure_guild_buildings(&self, guild_id: i64) {
        let types = self
            .world_data
            .data()
            .table("GuildBuildingConfig")
            .values()
            .filter(|row| ro3_data::int(row, "_iLv") == 1)
            .map(|row| ro3_data::int(row, "_iType"))
            .collect::<Vec<_>>();
        let _ = self
            .guild_store
            .ensure_guild_buildings(guild_id, types)
            .await;
    }

    async fn guild_tech_limit_met(&self, guild_id: i64, condition_id: i64) -> bool {
        if condition_id == 0 {
            return true;
        }
        let Some(condition) = self.world_data.data().row("LC_ConditionList", condition_id) else {
            return false;
        };
        let Some(conditions) = condition
            .get("m_kSubConditionList")
            .and_then(serde_json::Value::as_array)
        else {
            return false;
        };
        for condition in conditions {
            let Some(values) = condition.as_array() else {
                return false;
            };
            if values.len() < 4 || values[0].as_i64() != Some(9008) {
                return false;
            }
            let building = values[1].as_i64().unwrap_or(0);
            let op = values[2].as_i64().unwrap_or(0);
            let expected = values[3].as_i64().unwrap_or(0);
            let actual = self
                .guild_store
                .guild_building_level(guild_id, building)
                .await
                .unwrap_or(0);
            let met = match op {
                1 => actual == expected,
                2 => actual != expected,
                3 => actual > expected,
                4 => actual >= expected,
                5 => actual < expected,
                6 => actual <= expected,
                _ => false,
            };
            if !met {
                return false;
            }
        }
        true
    }

    pub(crate) async fn refresh_guild_tech_attributes(&mut self, session_id: u64) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return;
        };
        let mut attributes = Vec::new();
        if role.instance_id > 0 && self.territory_instances.contains_key(&role.instance_id) {
            if let Ok(Some((guild, _))) = self.guild_store.for_role(role.row.id).await {
                let levels = self
                    .guild_store
                    .guild_tech(guild.id, self.config.server_open_time_secs as i64)
                    .await
                    .unwrap_or_default();
                for (group, level) in levels {
                    let Some(row) = self
                        .world_data
                        .data()
                        .table("GuildWarTechConfig")
                        .values()
                        .find(|row| {
                            ro3_data::int(row, "_iGroup") == group
                                && ro3_data::int(row, "_iLv") == level
                        })
                    else {
                        continue;
                    };
                    if !row
                        .get("_iPlayingMethodID")
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|methods| {
                            methods.iter().any(|method| method.as_i64() == Some(1000))
                        })
                    {
                        continue;
                    }
                    for effect_id in row
                        .get("_iSpSkillID")
                        .and_then(serde_json::Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(serde_json::Value::as_i64)
                    {
                        let Some(effect) =
                            self.world_data.data().row("SpecialEffectConfig", effect_id)
                        else {
                            continue;
                        };
                        for op in effect
                            .get("_kSpecialEffect")
                            .and_then(serde_json::Value::as_array)
                            .into_iter()
                            .flatten()
                        {
                            let Some(op) = op.as_array() else {
                                continue;
                            };
                            if op.len() == 3 && op[0].as_i64() == Some(1) {
                                if let (Some(attribute), Some(value)) = (
                                    op[1].as_i64(),
                                    op[2].as_f64().or_else(|| op[2].as_i64().map(|v| v as f64)),
                                ) {
                                    attributes.push((attribute, value));
                                }
                            }
                        }
                    }
                }
            }
        }
        if self.guild_tech_role_attrs.get(&role.row.id) == Some(&attributes) {
            return;
        }
        self.guild_tech_role_attrs.insert(role.row.id, attributes);
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, true);
    }

    async fn publish_guild_building(&self, guild_id: i64, building: GuildBuilding) {
        let notify = GuildBaseInfoChangeNtf {
            tp: ro3_proto::romsg::guild_base_info_change_ntf::ChangeType::ChangeBuilding as i32,
            build: Some(building),
            ..Default::default()
        };
        let members = self.guild_store.members(guild_id).await.unwrap_or_default();
        for member in members {
            if let Some(session) = self.role_owner.get(&member.role_id) {
                self.send_game(*session, msg_id::GUILD_BASE_CHANGE, &notify);
            }
        }
    }

    pub(crate) async fn complete_guild_buildings(&mut self) {
        let due = self
            .guild_store
            .complete_due_buildings(crate::now_ms() as i64)
            .await
            .unwrap_or_default();
        for (guild_id, building_type) in due {
            let level = self
                .guild_store
                .guild_building_level(guild_id, building_type)
                .await
                .unwrap_or(0);
            self.publish_guild_building(
                guild_id,
                GuildBuilding {
                    building_id: building_type,
                    level,
                    end_level_up_time: 0,
                },
            )
            .await;
            self.guild_building_pending.remove(&guild_id);
            self.refresh_guild_tech_attributes_for_guild(guild_id).await;
        }
    }

    async fn refresh_guild_tech_attributes_for_guild(&mut self, guild_id: i64) {
        let members = self.guild_store.members(guild_id).await.unwrap_or_default();
        for member in members {
            if let Some(session) = self.role_owner.get(&member.role_id).copied() {
                self.refresh_guild_tech_attributes(session).await;
            }
        }
    }

    pub(crate) async fn guild_build_upgrade(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = GuildBuildLevelUpReq::decode(body).map_err(|_| "bad guild build upgrade")?;
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        let Some((guild, member)) = self.guild_store.for_role(role_id).await.unwrap_or(None) else {
            self.send_game(
                session_id,
                msg_id::GUILD_BUILD_UPGRADE,
                &GuildBuildLevelUpResp {
                    result: ERROR_PARAMETER,
                    building_id: req.building_id,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        self.ensure_guild_buildings(guild.id).await;
        let rights = self.guild_store.rights(guild.id).await.unwrap_or_default();
        let permitted = member.official == 1
            || rights
                .iter()
                .any(|(right, officials)| *right == 11 && officials.contains(&member.official));
        let buildings = self
            .guild_store
            .guild_buildings(guild.id)
            .await
            .unwrap_or_default();
        let now = crate::now_ms() as i64;
        let current = buildings
            .iter()
            .find(|building| building.building_type == req.building_id)
            .map(|building| building.level)
            .unwrap_or(0);
        let row = self
            .world_data
            .data()
            .table("GuildBuildingConfig")
            .values()
            .find(|row| {
                ro3_data::int(row, "_iType") == req.building_id
                    && ro3_data::int(row, "_iLv") == current
            })
            .cloned();
        let next = self
            .world_data
            .data()
            .table("GuildBuildingConfig")
            .values()
            .any(|row| {
                ro3_data::int(row, "_iType") == req.building_id
                    && ro3_data::int(row, "_iLv") == current + 1
            });
        let cost = row.as_ref().and_then(|row| {
            let values = row.get("_iNewCostMoney")?.as_array()?;
            (values.len() == 2 && values[0].as_i64() == Some(107))
                .then(|| values[1].as_i64())
                .flatten()
        });
        let mut result = if guild.status != GuildStatus::Normal as i32 {
            ERROR_PARAMETER
        } else if !permitted {
            1204
        } else if current == 0 {
            ERROR_PARAMETER
        } else if buildings.iter().any(|building| building.end_time > now) {
            485
        } else if row.is_none() || !next {
            487
        } else if cost.is_none_or(|cost| cost <= 0) {
            ERROR_PARAMETER
        } else {
            0
        };
        if result == 0 {
            if let Some(row) = row.as_ref() {
                let limits_met = row
                    .get("_kLimit")
                    .and_then(serde_json::Value::as_array)
                    .is_none_or(|limits| {
                        limits.iter().all(|limit| {
                            let Some(limit) = limit.as_array() else {
                                return false;
                            };
                            if limit.len() < 2 {
                                return false;
                            }
                            let building_type = limit[0].as_i64().unwrap_or(0);
                            let required = limit[1].as_i64().unwrap_or(0);
                            buildings
                                .iter()
                                .find(|building| building.building_type == building_type)
                                .is_some_and(|building| building.level >= required)
                        })
                    });
                if !limits_met {
                    result = 486;
                }
            } else {
                result = 487;
            }
        }
        let mut end_time = 0;
        if result == 0 {
            if let Some(row) = row.as_ref() {
                let duration = ro3_data::int(row, "_iTime").max(1) * 60_000;
                match self
                    .guild_store
                    .start_building_upgrade(
                        guild.id,
                        req.building_id,
                        current,
                        cost.unwrap_or(0),
                        duration,
                        now,
                    )
                    .await
                {
                    Ok(end) => {
                        end_time = end;
                        self.guild_building_pending.insert(guild.id);
                    }
                    Err(_) => result = 10040,
                }
            } else {
                result = 487;
            }
        }
        self.send_game(
            session_id,
            msg_id::GUILD_BUILD_UPGRADE,
            &GuildBuildLevelUpResp {
                result,
                building_id: req.building_id,
                end_level_up_time: end_time,
            },
        );
        if result == 0 {
            self.publish_guild_building(
                guild.id,
                GuildBuilding {
                    building_id: req.building_id,
                    level: current,
                    end_level_up_time: end_time,
                },
            )
            .await;
        }
        Ok(())
    }

    async fn guild_tech_info(&self, guild_id: i64) -> GuildTechInfo {
        let data = self.world_data.data();
        let mut tech_level = data
            .table("GuildWarTechConfig")
            .values()
            .filter_map(|row| {
                let group = ro3_data::int(row, "_iGroup");
                (group > 0).then_some(group)
            })
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .map(|group| (group, 0))
            .collect::<std::collections::HashMap<_, _>>();
        for (group, level) in self
            .guild_store
            .guild_tech(guild_id, self.config.server_open_time_secs as i64)
            .await
            .unwrap_or_default()
        {
            tech_level.insert(group, level);
        }
        GuildTechInfo { tech_level }
    }

    pub(crate) async fn guild_tech_query(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let _ = QueryGuildTechReq::decode(body).map_err(|_| "bad guild tech query")?;
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        let own = self.guild_store.for_role(role_id).await.unwrap_or(None);
        let Some((guild, _)) = own else {
            self.send_game(
                session_id,
                msg_id::GUILD_TECH_QUERY,
                &QueryGuildTechRes {
                    result: ERROR_PARAMETER,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        self.ensure_guild_buildings(guild.id).await;
        let result = if guild.status == GuildStatus::Normal as i32 {
            0
        } else {
            ERROR_PARAMETER
        };
        if result == 0 {
            self.send_game(
                session_id,
                msg_id::GUILD_TECH_QUERY,
                &QueryGuildTechRes {
                    result,
                    tech_info: Some(self.guild_tech_info(guild.id).await),
                },
            );
        } else {
            self.send_game(
                session_id,
                msg_id::GUILD_TECH_QUERY,
                &QueryGuildTechRes {
                    result,
                    tech_info: None,
                },
            );
        }
        Ok(())
    }

    pub(crate) async fn guild_tech_operate(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = OperateGuildTechReq::decode(body).map_err(|_| "bad guild tech operate")?;
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        let Some((guild, member)) = self.guild_store.for_role(role_id).await.unwrap_or(None) else {
            self.send_game(
                session_id,
                msg_id::GUILD_TECH_OPERATE,
                &OperateGuildTechRes {
                    result: ERROR_PARAMETER,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        self.ensure_guild_buildings(guild.id).await;
        let rights = self.guild_store.rights(guild.id).await.unwrap_or_default();
        let permitted = member.official == 1
            || rights
                .iter()
                .any(|(right, officials)| *right == 11 && officials.contains(&member.official));
        let mut result = if guild.status != GuildStatus::Normal as i32 {
            ERROR_PARAMETER
        } else if !permitted {
            1204
        } else {
            0
        };
        let levels = self
            .guild_store
            .guild_tech(guild.id, self.config.server_open_time_secs as i64)
            .await
            .unwrap_or_default();
        let current = levels.get(&req.tech_id).copied().unwrap_or(0);
        let row = self
            .world_data
            .data()
            .table("GuildWarTechConfig")
            .values()
            .find(|row| {
                ro3_data::int(row, "_iGroup") == req.tech_id
                    && ro3_data::int(row, "_iLv") == i64::from(req.level)
            })
            .cloned();
        let cost = row.as_ref().and_then(|row| {
            let values = row.get("_iCostMoney")?.as_array()?;
            (values.len() == 2 && values[0].as_i64() == Some(126))
                .then(|| values[1].as_i64())
                .flatten()
        });
        if result == 0 {
            result = if req.level as i64 != current + 1 {
                ERROR_PARAMETER
            } else if let Some(row) = row.as_ref() {
                if !self
                    .guild_tech_limit_met(guild.id, ro3_data::int(row, "_iLimit"))
                    .await
                {
                    542
                } else if cost.is_none_or(|cost| cost <= 0) {
                    ERROR_PARAMETER
                } else {
                    0
                }
            } else if current > 0 {
                541
            } else {
                ERROR_PARAMETER
            };
        }
        if result == 0 {
            let cost = cost.unwrap_or(0);
            if self
                .guild_store
                .upgrade_guild_tech(
                    guild.id,
                    self.config.server_open_time_secs as i64,
                    req.tech_id,
                    current,
                    i64::from(req.level),
                    cost,
                )
                .await
                .is_err()
            {
                result = 535;
            }
        }
        let tech_info = if result == 0 {
            Some(self.guild_tech_info(guild.id).await)
        } else {
            None
        };
        self.send_game(
            session_id,
            msg_id::GUILD_TECH_OPERATE,
            &OperateGuildTechRes { result, tech_info },
        );
        if result == 0 {
            self.refresh_guild_tech_attributes(session_id).await;
            let update = QueryGuildTechRes {
                result: 0,
                tech_info: Some(self.guild_tech_info(guild.id).await),
            };
            let members = self.guild_store.members(guild.id).await.unwrap_or_default();
            for member in members {
                if let Some(peer) = self.role_owner.get(&member.role_id).copied() {
                    if peer != session_id {
                        self.refresh_guild_tech_attributes(peer).await;
                        self.send_game(peer, msg_id::GUILD_TECH_QUERY, &update);
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn guild_recruit(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = GuildRecruitReq::decode(body).map_err(|_| "bad GuildRecruitReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        let own = self.guild_store.for_role(role.row.id).await.unwrap_or(None);
        let mut permitted = true;
        let mut is_normal = false;
        let mut guild_id = 0;
        let mut helper_count = 0;
        if let Some((guild, member)) = own.as_ref() {
            guild_id = guild.id;
            is_normal = guild.status == GuildStatus::Normal as i32;
            let members = self.guild_store.members(guild.id).await.unwrap_or_default();
            helper_count = members.len() as i32;
            permitted = if is_normal {
                if member.official == 1 {
                    true
                } else {
                    let rights = self.guild_store.rights(guild.id).await.unwrap_or_default();
                    rights.iter().any(|(right, officials)| {
                        *right == 7 && officials.contains(&member.official)
                    })
                }
            } else {
                member.official == 1 && self.live_founding(guild.id).await.is_some()
            };
        }
        let max = self.guild_setting_i64("GuildRecruitNoticeMaxNum", 80, 1, 500) as usize;
        let content_valid = !req.content.trim().is_empty()
            && req.content.chars().count() <= max
            && !req.content.chars().any(char::is_control);
        let now = crate::now_ms();
        let delay = self.guild_setting_i64(
            if is_normal {
                "GuildRecruitButtonCD"
            } else {
                "GuildResponseReleaseRecruitment"
            },
            300,
            0,
            86_400,
        ) as u64;
        let key = (guild_id, if guild_id == 0 { role.row.id } else { 0 });
        let previous = self.guild_recruit_at.get(&key).copied().unwrap_or(0);
        let result = if !permitted || !content_valid {
            ERROR_PARAMETER
        } else if previous.saturating_add(delay * 1000) > now {
            161
        } else {
            0
        };
        if result == 0 {
            self.guild_recruit_at.insert(key, now);
            let common_data = if is_normal {
                serde_json::json!({"guildId": guild_id, "playerId": role.row.id.to_string()})
                    .to_string()
            } else {
                serde_json::json!({"guildId": guild_id, "helperCount": helper_count}).to_string()
            };
            let extra = serde_json::json!({
                "templateId": if is_normal { 101 } else { 100 },
                "commonData": common_data,
            })
            .to_string();
            let channels = self.chat.recruitment_channels();
            for (channel, recipients) in channels {
                let message = self.chat.remember_actor(
                    role.row.id,
                    &channel,
                    req.content.clone(),
                    extra.clone(),
                    now,
                );
                let push = crate::chat::push(message);
                for recipient in recipients {
                    self.send_chat_tunnel(recipient, crate::chat::NOTIFY_NEW_TEXT, &push);
                }
            }
        }
        self.send_game(
            session_id,
            msg_id::GUILD_RECRUIT,
            &GuildRecruitResp {
                result,
                content: req.content,
                next_time: (if result == 0 {
                    now.saturating_add(delay * 1000)
                } else {
                    previous.saturating_add(delay * 1000)
                } / 1000) as i64,
                is_normal,
            },
        );
        Ok(())
    }

    pub(crate) async fn guild_invite(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = GuildInviteReq::decode(body).map_err(|_| "bad GuildInviteReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let mut response = GuildInviteResp {
            result: ERROR_PARAMETER,
            is_batch: req.is_batch,
            ..Default::default()
        };
        let Some((guild, member)) = self
            .guild_store
            .for_role(role.row.id)
            .await
            .map_err(|error| error.to_string())?
        else {
            self.send_game(session_id, msg_id::GUILD_INVITE, &response);
            return Ok(());
        };
        let rights = self
            .guild_store
            .rights(guild.id)
            .await
            .map_err(|error| error.to_string())?;
        let result = guild_invite_result(guild.status, member.official, &rights);
        if result != 0 {
            response.result = result;
            self.send_game(session_id, msg_id::GUILD_INVITE, &response);
            return Ok(());
        }
        let members = self
            .guild_store
            .members(guild.id)
            .await
            .map_err(|error| error.to_string())?;
        let snap = snapshot(&guild, &members);
        response.result = 0;
        let mut seen = std::collections::HashSet::new();
        for target in req.tar_player_id {
            if !seen.insert(target) || target == role.row.id {
                continue;
            }
            let Some(target_session) = self.role_owner.get(&target).copied() else {
                response
                    .invite_result
                    .push(ro3_proto::romsg::guild_invite_resp::InviteResult {
                        result: ERROR_PARAMETER,
                        target_player_id: target,
                    });
                continue;
            };
            let guildless = self
                .guild_store
                .for_role(target)
                .await
                .map_err(|error| error.to_string())?
                .is_none();
            if !guildless {
                response
                    .invite_result
                    .push(ro3_proto::romsg::guild_invite_resp::InviteResult {
                        result: ERROR_PARAMETER,
                        target_player_id: target,
                    });
                continue;
            }
            self.next_guild_invite_token = self.next_guild_invite_token.saturating_add(1);
            let token = self.next_guild_invite_token;
            self.guild_invites.insert(
                (guild.id, target),
                GuildInvite {
                    token,
                    expires_ms: crate::now_ms().saturating_add(60_000),
                },
            );
            self.send_game(
                target_session,
                msg_id::GUILD_INVITE_NOTIFY,
                &GuildInviteNtf {
                    info: Some(snap.clone()),
                    token,
                    player_id: role.row.id,
                },
            );
            response
                .invite_result
                .push(ro3_proto::romsg::guild_invite_resp::InviteResult {
                    result: 0,
                    target_player_id: target,
                });
        }
        self.send_game(session_id, msg_id::GUILD_INVITE, &response);
        Ok(())
    }

    pub(crate) async fn guild_invite_ack(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = GuildInviteAckReq::decode(body).map_err(|_| "bad GuildInviteAckReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let invite = self
            .guild_invites
            .get(&(req.guild_id, role.row.id))
            .cloned();
        let valid = invite
            .as_ref()
            .is_some_and(|invite| invite.token == req.token && invite.expires_ms > crate::now_ms());
        if !valid {
            self.send_game(
                session_id,
                msg_id::GUILD_INVITE_ACK,
                &GuildInviteAckResp {
                    result: ERROR_PARAMETER,
                    guild_id: req.guild_id,
                    accept: req.accept,
                },
            );
            return Ok(());
        }
        self.guild_invites.remove(&(req.guild_id, role.row.id));
        if !req.accept || req.reject {
            self.send_game(
                session_id,
                msg_id::GUILD_INVITE_ACK,
                &GuildInviteAckResp {
                    result: 0,
                    guild_id: req.guild_id,
                    accept: false,
                },
            );
            return Ok(());
        }
        if let Err(error) = self
            .guild_store
            .add_member(
                req.guild_id,
                role.row.id,
                role.row.name.clone(),
                role.row.career,
                role.row.level,
                crate::power_total(&role.power.current),
                crate::now_secs() as i64,
            )
            .await
        {
            tracing::warn!(session_id, %error, "guild invite join failed");
            self.send_game(
                session_id,
                msg_id::GUILD_INVITE_ACK,
                &GuildInviteAckResp {
                    result: ERROR_PARAMETER,
                    guild_id: req.guild_id,
                    accept: true,
                },
            );
            return Ok(());
        }
        self.send_game(
            session_id,
            msg_id::GUILD_INVITE_ACK,
            &GuildInviteAckResp {
                result: 0,
                guild_id: req.guild_id,
                accept: true,
            },
        );
        self.log_guild(req.guild_id, 2, 8, vec![role.row.id], Vec::new())
            .await;
        self.send_guild_sync(session_id).await;
        self.broadcast_guild_full(req.guild_id).await;
        Ok(())
    }

    pub(crate) async fn guild_leave(
        &mut self,
        session_id: u64,
        _body: &[u8],
    ) -> Result<(), String> {
        let _ = GuildMemberLeaveReq::decode(_body).map_err(|_| "bad GuildMemberLeaveReq")?;
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        let left = match self.guild_store.leave(role_id).await {
            Ok(Some(left)) => left,
            _ => {
                self.send_game(
                    session_id,
                    msg_id::GUILD_LEAVE,
                    &GuildMemberLeaveResp {
                        result: ERROR_PARAMETER,
                        punish_time: 0,
                    },
                );
                return Ok(());
            }
        };
        self.send_game(
            session_id,
            msg_id::GUILD_LEAVE,
            &GuildMemberLeaveResp {
                result: 0,
                punish_time: 0,
            },
        );
        self.send_guild_sync(session_id).await;
        if let Some(leader) = left.new_leader {
            if let Some(session) = self.role_owner.get(&leader) {
                self.send_guild_sync(*session).await;
            }
        }
        if !left.disbanded {
            self.log_guild(left.guild_id, 2, 2, vec![role_id], Vec::new())
                .await;
            if left.new_leader.is_some() {
                self.log_guild(left.guild_id, 2, 6, vec![role_id], Vec::new())
                    .await;
            }
            self.broadcast_guild_full(left.guild_id).await;
        } else if let Err(error) = self.delete_guild_campfire(left.guild_id).await {
            tracing::warn!(guild = left.guild_id, %error, "guild campfire cleanup failed");
        }
        if left.disbanded {
            if let Err(error) = self.delete_guild_war_machines(left.guild_id).await {
                tracing::warn!(guild = left.guild_id, %error, "guild war machine cleanup failed");
            }
        }
        Ok(())
    }

    pub(crate) async fn guild_kick(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let req = GuildMemberKickReq::decode(body).map_err(|_| "bad GuildMemberKickReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let Some((guild, member)) = self
            .guild_store
            .for_role(role.row.id)
            .await
            .map_err(|error| error.to_string())?
        else {
            self.send_game(
                session_id,
                msg_id::GUILD_KICK,
                &GuildMemberKickResp {
                    result: ERROR_PARAMETER,
                    tar_player_i_ds: Vec::new(),
                },
            );
            return Ok(());
        };
        if member.official != 1 {
            self.send_game(
                session_id,
                msg_id::GUILD_KICK,
                &GuildMemberKickResp {
                    result: ERROR_PARAMETER,
                    tar_player_i_ds: Vec::new(),
                },
            );
            return Ok(());
        }
        let actor_id = role.row.id;
        let mut kicked = Vec::new();
        let mut disbanded = false;
        let mut active_guild_id = guild.id;
        for target in req.tar_player_i_ds {
            if target == actor_id || kicked.contains(&target) {
                continue;
            }
            let Ok(Some(left)) = self.guild_store.kick(active_guild_id, target).await else {
                continue;
            };
            active_guild_id = left.guild_id;
            disbanded = left.disbanded;
            kicked.push(target);
            if let Some(session) = self.role_owner.get(&target).copied() {
                self.clear_guild_state(session, &guild).await;
            }
            if let Some(leader) = left.new_leader {
                if let Some(session) = self.role_owner.get(&leader).copied() {
                    self.send_guild_sync(session).await;
                }
            }
            self.guild_invites
                .retain(|(invite_guild, invite_target), _| {
                    *invite_guild != left.guild_id || *invite_target != target
                });
            if !left.disbanded {
                self.log_guild(left.guild_id, 2, 3, vec![actor_id, target], Vec::new())
                    .await;
                if left.new_leader.is_some() {
                    self.log_guild(left.guild_id, 2, 6, vec![actor_id, target], Vec::new())
                        .await;
                }
            }
        }
        if !kicked.is_empty() && disbanded {
            self.guild_invites
                .retain(|(invite_guild, _), _| *invite_guild != active_guild_id);
            self.helper_invites
                .retain(|_, invite| invite.guild_id != active_guild_id);
            if let Err(error) = self.delete_guild_campfire(active_guild_id).await {
                tracing::warn!(guild = active_guild_id, %error, "guild campfire cleanup failed");
            }
            if let Err(error) = self.delete_guild_war_machines(active_guild_id).await {
                tracing::warn!(guild = active_guild_id, %error, "guild war machine cleanup failed");
            }
        }
        self.send_game(
            session_id,
            msg_id::GUILD_KICK,
            &GuildMemberKickResp {
                result: if kicked.is_empty() {
                    ERROR_PARAMETER
                } else {
                    0
                },
                tar_player_i_ds: kicked,
            },
        );
        if !disbanded && active_guild_id > 0 {
            self.broadcast_guild_full(active_guild_id).await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creation_cost_prefers_the_client_visible_entry_and_falls_back_to_legacy() {
        let root = std::env::temp_dir().join(format!(
            "ro3-guild-create-cost-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/GuildSettingConfig.json"),
            br#"{"GuildCreateCost":{"_kValue":[501,2]},"GuildCreateCostShow":{"_kValue":[1250714,1]}}"#,
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        assert_eq!(
            LoopState::guild_creation_cost(&data),
            Ok(Some((1250714, 1)))
        );

        std::fs::write(
            root.join("config/GuildSettingConfig.json"),
            br#"{"GuildCreateCost":{"_kValue":[501,2]}}"#,
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        assert_eq!(LoopState::guild_creation_cost(&data), Ok(Some((501, 2))));

        std::fs::write(
            root.join("config/GuildSettingConfig.json"),
            br#"{"GuildCreateCost":{"_kValue":[0,0]},"GuildCreateCostShow":{"_kValue":[0,0]}}"#,
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        assert_eq!(LoopState::guild_creation_cost(&data), Ok(None));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn default_rights_include_only_positions_with_detail_at_least_two() {
        let root = std::env::temp_dir().join(format!("ro3-guild-rights-{}", std::process::id()));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/GuildPermissionConfig.json"),
            br#"{"23":{"_iID":23,"_iDetail":[[1,3],[2,2],[3,1]]},"24":{"_iID":24,"_iIsShow":0,"_iDetail":[[2,2]]}}"#,
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        assert_eq!(
            default_guild_rights(&data),
            vec![(23, vec![1, 2]), (24, vec![2])]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn invitations_require_normal_status_and_leader_or_right_seven() {
        let rights = vec![(7, vec![20])];
        assert_eq!(
            guild_invite_result(GuildStatus::Normal as i32, 1, &rights),
            0
        );
        assert_eq!(
            guild_invite_result(GuildStatus::Normal as i32, 20, &rights),
            0
        );
        assert_eq!(
            guild_invite_result(GuildStatus::Normal as i32, 30, &rights),
            ERR_NO_PERMISSION
        );
        assert_eq!(
            guild_invite_result(GuildStatus::PreCreate as i32, 1, &rights),
            ERR_NO_PERMISSION
        );
        assert_eq!(
            guild_invite_result(GuildStatus::Normal as i32, 20, &[(8, vec![20])]),
            ERR_NO_PERMISSION
        );
    }

    #[tokio::test]
    async fn kick_rejects_cross_guild_targets_and_reports_leader_and_disband_cleanup() {
        use std::sync::Arc;

        let root = std::env::temp_dir().join(format!(
            "ro3-world-guild-kick-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let db = Arc::new(ro3_db::Db::open(ro3_db::DbConfig::new(root.join("world.db"))).unwrap());
        let roles = Arc::new(ro3_db::RoleStore::new(db.clone(), 4));
        let spawn = ro3_db::Spawn::default();
        let mut ids = Vec::new();
        for index in 0..3 {
            let account = format!("kick-{index}");
            let name = format!("Kick{index}");
            ids.push(
                roles
                    .create(ro3_db::NewRole {
                        account: &account,
                        area: 1,
                        name: &name,
                        sex: 1,
                        career: 1000,
                        hair: 0,
                        spawn,
                    })
                    .await
                    .unwrap()
                    .id,
            );
        }
        let leader = ids[0];
        let member = ids[1];
        let outsider = ids[2];
        let store = ro3_db::GuildStore::new(db);
        let guild_id = store
            .create(
                leader,
                "KickGuild".into(),
                1000,
                1,
                0,
                String::new(),
                Vec::new(),
                1,
            )
            .await
            .unwrap();
        store
            .add_member(guild_id, member, "Kick1".into(), 1000, 1, 0, 1)
            .await
            .unwrap();
        let other_guild = store
            .create(
                outsider,
                "OtherGuild".into(),
                1000,
                1,
                0,
                String::new(),
                Vec::new(),
                1,
            )
            .await
            .unwrap();

        assert!(store.kick(guild_id, outsider).await.is_err());
        assert_eq!(
            store.for_role(outsider).await.unwrap().unwrap().0.id,
            other_guild
        );

        let leader_left = store.kick(guild_id, leader).await.unwrap().unwrap();
        assert!(!leader_left.disbanded);
        assert_eq!(leader_left.new_leader, Some(member));
        assert_eq!(
            store.get(guild_id).await.unwrap().unwrap().leader_id,
            member
        );

        let final_left = store.kick(guild_id, member).await.unwrap().unwrap();
        assert!(final_left.disbanded);
        assert_eq!(final_left.new_leader, None);
        assert!(store.get(guild_id).await.unwrap().is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn guild_snapshot_and_icon_are_built_from_committed_rows() {
        let row = GuildRow {
            id: 7,
            name: "Guild".into(),
            announce: "notice".into(),
            icon: GuildHeadIcon {
                background_type: 1,
                icon_type: 2,
                star: 3,
            }
            .encode_to_vec(),
            leader_id: 10,
            created: 100,
            status: GuildStatus::Normal as i32,
        };
        let member = GuildMemberRow {
            guild_id: 7,
            role_id: 10,
            name: "Leader".into(),
            career: 1000,
            level: 10,
            power: 123,
            joined: 100,
            official: 1,
            last_login: 0,
        };
        let snap = snapshot(&row, &[member]);
        assert_eq!(snap.guid, 7);
        assert_eq!(snap.leader_id, 10);
        assert_eq!(snap.member_count, 1);
        assert_eq!(snap.icon.unwrap().icon_type, 2);
    }
}
