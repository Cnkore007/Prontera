//! Minimal five-person party state machine. Wire publication and persistence live in
//! the game loop; this module keeps the reference's ordered slots and validation testable.

use std::collections::HashMap;

use ro3_db::{PartyMember, PartyRow, PARTY_CAPACITY};
use ro3_proto::romsg::{
    TeamFlagInfo, TeamFlagType, TeamMemberBattleInfo, TeamMemberChangeResp, TeamMemberDetailInfo,
    TeamMemberOnlineState, TeamTitleType, TeamTotalDetailInfo, TeamTotalSimpleInfo, TeamType,
};

pub const NO_TARGET: i64 = 1001;
pub const INVITE_LIFETIME_MS: u64 = 30_000;
pub const TEAM_FLAG_SLOTS: i32 = 10;

pub const ERROR_ALREADY_IN_PARTY: i32 = 1201;
pub const ERROR_PARTY_MISSING: i32 = 1202;
pub const ERROR_NO_PERMISSION: i32 = 1204;
pub const ERROR_NOT_IN_PARTY: i32 = 1206;
pub const ERROR_PARTY_FULL: i32 = 1209;
pub const ERROR_MEMBER_LEFT: i32 = 1213;
pub const ERROR_PLAYER_OFFLINE: i32 = 1224;
pub const ERROR_INVITEE_IN_PARTY: i32 = 1225;
pub const ERROR_PARAMETER: i32 = 82;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    pub inviter: i64,
    pub expires_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartyChange {
    pub team_id: i64,
    pub before: Option<PartyRow>,
    pub after: Option<PartyRow>,
}

#[derive(Debug, Clone, Default)]
pub struct PartyService {
    pub rows: HashMap<i64, PartyRow>,
    pub invites: HashMap<(i64, i64), Invite>,
    pub flags: HashMap<i64, HashMap<i32, TeamFlagInfo>>,
}

impl PartyService {
    pub fn team_of(&self, guid: i64) -> Option<&PartyRow> {
        self.rows
            .values()
            .find(|party| party.members.iter().any(|member| member.guid == guid))
    }

    pub fn team_id_of(&self, guid: i64) -> i64 {
        self.team_of(guid).map_or(0, |party| party.team_id)
    }

    pub fn same_party(&self, first: i64, second: i64) -> bool {
        let first_party = self.team_id_of(first);
        first != 0 && second != 0 && first_party != 0 && first_party == self.team_id_of(second)
    }

    pub fn buff_recipient(
        &self,
        caster: i64,
        candidate: i64,
        party_only: bool,
        ordinary_ally: bool,
    ) -> bool {
        candidate == caster
            || if party_only {
                self.same_party(caster, candidate)
            } else {
                ordinary_ally
            }
    }

    pub fn clear_role_invites(&mut self, guid: i64) {
        self.invites
            .retain(|(invitee, _), invite| *invitee != guid && invite.inviter != guid);
    }

    pub fn expire_invites(&mut self, now_ms: u64) {
        self.invites.retain(|_, invite| invite.expires_ms > now_ms);
    }

    pub fn create(
        &mut self,
        member: PartyMember,
        request: &super::TeamCreateReq,
    ) -> Result<PartyChange, i32> {
        if request.team_type() != TeamType::Five {
            return Err(ERROR_PARAMETER);
        }
        if self.team_of(member.guid).is_some() {
            return Err(ERROR_ALREADY_IN_PARTY);
        }
        let target = if request.target_id == 0 {
            NO_TARGET
        } else {
            request.target_id
        };
        let now = unix_seconds();
        let after = PartyRow {
            team_id: 0,
            revision: 0,
            leader: member.guid,
            created: now,
            target_id: target,
            min_battle_point: request.limit_score,
            description: request.team_desc.clone(),
            area: if request.team_area_info.is_empty() {
                "1".into()
            } else {
                request.team_area_info.clone()
            },
            play_book_id: request.play_book_id,
            members: vec![member],
        };
        Ok(PartyChange {
            team_id: 0,
            before: None,
            after: Some(after),
        })
    }

    pub fn invite(
        &mut self,
        inviter: i64,
        invitee: i64,
        online: bool,
        now_ms: u64,
    ) -> Result<PartyChange, i32> {
        let party = self.team_of(inviter).cloned().ok_or(ERROR_NOT_IN_PARTY)?;
        // rAthena party.cpp:383 requires the leader. The C# invite path omits this
        // check; this slice follows the reference rule rather than that omission.
        if party.leader != inviter {
            return Err(ERROR_NO_PERMISSION);
        }
        let code = if !online {
            ERROR_PLAYER_OFFLINE
        } else if self.team_of(invitee).is_some() {
            ERROR_INVITEE_IN_PARTY
        } else if party.members.len() >= PARTY_CAPACITY {
            ERROR_PARTY_FULL
        } else {
            0
        };
        if code != 0 {
            return Err(code);
        }
        self.expire_invites(now_ms);
        self.invites.insert(
            (invitee, party.team_id),
            Invite {
                inviter,
                expires_ms: now_ms + INVITE_LIFETIME_MS,
            },
        );
        Ok(PartyChange {
            team_id: party.team_id,
            before: Some(party.clone()),
            after: Some(party.clone()),
        })
    }

    pub fn respond(
        &mut self,
        invitee: i64,
        member: PartyMember,
        team_id: i64,
        agree: bool,
        now_ms: u64,
    ) -> Result<PartyChange, i32> {
        let invited = self
            .invites
            .get(&(invitee, team_id))
            .is_some_and(|invite| invite.expires_ms > now_ms);
        if !agree {
            self.invites.remove(&(invitee, team_id));
            return Ok(PartyChange {
                team_id,
                before: self.rows.get(&team_id).cloned(),
                after: self.rows.get(&team_id).cloned(),
            });
        }
        let code = if !invited {
            ERROR_PARAMETER
        } else if self.team_of(invitee).is_some() {
            ERROR_ALREADY_IN_PARTY
        } else {
            match self.rows.get(&team_id) {
                None => ERROR_PARTY_MISSING,
                Some(party) if party.members.len() >= PARTY_CAPACITY => ERROR_PARTY_FULL,
                Some(_) => 0,
            }
        };
        if code != 0 {
            self.invites.remove(&(invitee, team_id));
            return Err(code);
        }
        let before = self.rows[&team_id].clone();
        let mut after = before.clone();
        after.members.push(member);
        self.invites.remove(&(invitee, team_id));
        Ok(PartyChange {
            team_id,
            before: Some(before),
            after: Some(after),
        })
    }

    pub fn leave(&mut self, guid: i64) -> Result<PartyChange, i32> {
        let before = self.team_of(guid).cloned().ok_or(ERROR_NOT_IN_PARTY)?;
        Ok(self.removed(before, guid))
    }

    pub fn operate(&mut self, actor: i64, target: i64, kick: bool) -> Result<PartyChange, i32> {
        let before = self.team_of(actor).cloned().ok_or(ERROR_NOT_IN_PARTY)?;
        if before.leader != actor {
            return Err(ERROR_NO_PERMISSION);
        }
        if actor == target || !before.members.iter().any(|member| member.guid == target) {
            return Err(if actor == target {
                ERROR_PARAMETER
            } else {
                ERROR_MEMBER_LEFT
            });
        }
        if kick {
            Ok(self.removed(before, target))
        } else {
            let mut after = before.clone();
            after.leader = target;
            Ok(PartyChange {
                team_id: after.team_id,
                before: Some(before),
                after: Some(after),
            })
        }
    }

    pub fn set_flag(&mut self, actor: i64, slot: i32, flag: TeamFlagInfo) -> Result<i64, i32> {
        let party = self.team_of(actor).ok_or(ERROR_NOT_IN_PARTY)?;
        if !(1..=TEAM_FLAG_SLOTS).contains(&slot) || !valid_flag(&flag) {
            return Err(ERROR_PARAMETER);
        }
        let team_id = party.team_id;
        self.flags.entry(team_id).or_default().insert(slot, flag);
        Ok(team_id)
    }

    fn removed(&mut self, mut before: PartyRow, guid: i64) -> PartyChange {
        let team_id = before.team_id;
        before.members.retain(|member| member.guid != guid);
        if before.leader == guid && !before.members.is_empty() {
            before.leader = before.members[0].guid;
        }
        self.clear_role_invites(guid);
        let after = (!before.members.is_empty()).then_some(before);
        PartyChange {
            team_id,
            before: Some(self.rows[&team_id].clone()),
            after,
        }
    }

    pub fn apply(&mut self, change: PartyChange) {
        if let Some(before) = &change.before {
            if change
                .after
                .as_ref()
                .is_none_or(|after| after.team_id != before.team_id)
            {
                self.rows.remove(&before.team_id);
                self.flags.remove(&before.team_id);
            }
        }
        if let Some(after) = change.after {
            self.rows.insert(after.team_id, after);
        }
    }
}

fn valid_flag(flag: &TeamFlagInfo) -> bool {
    match flag.r#type {
        value if value == TeamFlagType::None as i32 => true,
        value if value == TeamFlagType::Position as i32 => {
            flag.scene_id > 0
                && flag.map_id > 0
                && flag.position.as_ref().is_some_and(|position| {
                    position.x.is_finite() && position.y.is_finite() && position.z.is_finite()
                })
        }
        value if value == TeamFlagType::Npc as i32 || value == TeamFlagType::Player as i32 => {
            flag.target_guid > 0
        }
        _ => false,
    }
}

pub fn unix_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub fn simple(party: &PartyRow) -> ro3_proto::romsg::TeamSimpleInfo {
    ro3_proto::romsg::TeamSimpleInfo {
        team_type: TeamType::Five as i32,
        team_id: party.team_id,
        target_id: party.target_id,
        min_battle_point: party.min_battle_point,
        team_desc: party.description.clone(),
        team_name: String::new(),
        area_info: party.area.clone(),
        is_auto_agree: false,
        creat_time: party.created,
        play_book_id: party.play_book_id,
        ..Default::default()
    }
}

pub fn all(
    party: &PartyRow,
    details: HashMap<i64, TeamMemberDetailInfo>,
    flags: Option<&HashMap<i32, TeamFlagInfo>>,
) -> TeamTotalDetailInfo {
    let mut info = ro3_proto::romsg::TeamDetailInfo {
        info: Some(simple(party)),
        ..Default::default()
    };
    for slot in 1..=TEAM_FLAG_SLOTS {
        info.flag_list.insert(
            slot,
            flags
                .and_then(|flags| flags.get(&slot))
                .cloned()
                .unwrap_or_default(),
        );
    }
    TeamTotalDetailInfo {
        info: Some(info),
        member_list: details,
    }
}

pub fn simple_members(party: &PartyRow) -> TeamTotalSimpleInfo {
    TeamTotalSimpleInfo {
        info: Some(simple(party)),
        member_list: party.members.iter().map(|member| member.guid).collect(),
    }
}

pub fn detail(party: &PartyRow, member: &PartyMember) -> TeamMemberDetailInfo {
    let index = party
        .members
        .iter()
        .position(|item| item.guid == member.guid)
        .unwrap_or(0) as i32;
    TeamMemberDetailInfo {
        guid: member.guid,
        head_image: member.head_image,
        job: member.career,
        level: member.level,
        name: member.name.clone(),
        gender: member.sex,
        guild_id: member.guild_id,
        guild_name: member.guild_name.clone(),
        scene_id: 0,
        map_id: member.map_id,
        line_id: 1,
        title: if party.leader == member.guid {
            TeamTitleType::Leader as i32
        } else {
            TeamTitleType::None as i32
        },
        team_index: index,
        join_team_time: member.joined,
        online_state: TeamMemberOnlineState::Offline as i32,
        battle_info: Some(TeamMemberBattleInfo {
            max_hp_value: 1,
            max_mp_value: 1,
            pos: Some(ro3_proto::romsg::Vec3::default()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

pub fn member_change(party: &PartyRow, members: &[&PartyMember]) -> TeamMemberChangeResp {
    TeamMemberChangeResp {
        team_id: party.team_id,
        member_list: members
            .iter()
            .map(|member| (member.guid, detail(party, member)))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(guid: i64) -> PartyMember {
        PartyMember {
            guid,
            joined: 1,
            name: format!("Hero{guid}"),
            career: 1000,
            level: 1,
            sex: 1,
            head_image: 0,
            guild_id: 0,
            guild_name: String::new(),
            map_id: 10111,
        }
    }

    fn request() -> super::super::TeamCreateReq {
        super::super::TeamCreateReq {
            team_type: TeamType::Five as i32,
            target_id: NO_TARGET,
            ..Default::default()
        }
    }

    fn create(service: &mut PartyService, guid: i64) -> PartyChange {
        let mut change = service.create(member(guid), &request()).unwrap();
        if let Some(party) = change.after.as_mut() {
            party.team_id = 1 << 24;
            party.revision = 1;
        }
        change.before = None;
        service.apply(change.clone());
        change
    }

    #[test]
    fn full_party_lifecycle_preserves_order_and_elects_first_member() {
        let mut service = PartyService::default();
        create(&mut service, 1);
        let party_id = service.team_id_of(1);
        for guid in 2..=5 {
            service.invite(1, guid, true, 10).unwrap();
            let change = service
                .respond(guid, member(guid), party_id, true, 11)
                .unwrap();
            service.apply(change);
            service.invites.clear();
        }
        assert_eq!(service.invite(1, 6, true, 20), Err(ERROR_PARTY_FULL));
        let change = service.operate(1, 3, false).unwrap();
        service.apply(change);
        assert_eq!(service.team_of(1).unwrap().leader, 3);
        assert_eq!(service.invite(1, 6, true, 20), Err(ERROR_NO_PERMISSION));
        assert_eq!(service.operate(1, 2, true), Err(ERROR_NO_PERMISSION));
        let change = service.operate(3, 2, true).unwrap();
        service.apply(change);
        assert_eq!(
            service
                .team_of(1)
                .unwrap()
                .members
                .iter()
                .map(|m| m.guid)
                .collect::<Vec<_>>(),
            vec![1, 3, 4, 5]
        );
        let change = service.leave(3).unwrap();
        service.apply(change);
        assert_eq!(service.team_of(1).unwrap().leader, 1);
        for guid in [1, 4, 5] {
            let change = service.leave(guid).unwrap();
            service.apply(change);
        }
        assert!(service.rows.is_empty());
    }

    #[test]
    fn invite_expiry_disconnect_and_decline_cannot_join() {
        let mut service = PartyService::default();
        create(&mut service, 1);
        let party_id = service.team_id_of(1);
        service.invite(1, 2, true, 100).unwrap();
        assert_eq!(
            service.respond(2, member(2), party_id, true, 100 + INVITE_LIFETIME_MS),
            Err(ERROR_PARAMETER)
        );
        service.invite(1, 2, true, 200).unwrap();
        service.clear_role_invites(2);
        assert_eq!(
            service.respond(2, member(2), party_id, true, 201),
            Err(ERROR_PARAMETER)
        );
        service.invite(1, 2, true, 250).unwrap();
        service.clear_role_invites(1);
        assert_eq!(
            service.respond(2, member(2), party_id, true, 251),
            Err(ERROR_PARAMETER)
        );
        service.invite(1, 2, true, 300).unwrap();
        assert!(service
            .respond(2, member(2), party_id, false, 301)
            .unwrap()
            .after
            .is_some());
        assert_eq!(
            service.respond(2, member(2), party_id, true, 302),
            Err(ERROR_PARAMETER)
        );
        assert_eq!(service.team_of(2), None);
    }

    #[test]
    fn buff_identity_and_wire_shapes_follow_ordered_membership() {
        let mut service = PartyService::default();
        create(&mut service, 1);
        let party_id = service.team_id_of(1);
        service.invite(1, 2, true, 0).unwrap();
        let change = service.respond(2, member(2), party_id, true, 1).unwrap();
        service.apply(change);
        assert!(service.same_party(1, 2));
        assert!(service.buff_recipient(1, 2, true, false));
        assert!(!service.same_party(1, 3));
        assert!(!service.buff_recipient(1, 3, true, false));
        let change = service.leave(2).unwrap();
        service.apply(change);
        assert!(!service.same_party(1, 2));
        assert!(service.buff_recipient(1, 1, true, false));
        assert!(!service.buff_recipient(1, 2, true, false));
        assert!(!service.buff_recipient(1, 3, true, true));
        assert!(service.buff_recipient(1, 3, false, true));
        let party = service.team_of(1).unwrap();
        let details = party
            .members
            .iter()
            .map(|m| (m.guid, detail(party, m)))
            .collect();
        let all = all(party, details, None);
        let info = all.info.unwrap();
        assert_eq!(info.flag_list.len(), TEAM_FLAG_SLOTS as usize);
        assert!(info.flag_list.contains_key(&1));
        assert_eq!(simple_members(party).member_list, vec![1]);
    }

    #[test]
    fn team_flags_use_ten_client_slots_and_clear_with_the_party() {
        let mut service = PartyService::default();
        create(&mut service, 1);
        let party_id = service.team_id_of(1);
        let flag = ro3_proto::romsg::TeamFlagInfo {
            r#type: TeamFlagType::Position as i32,
            position: Some(ro3_proto::romsg::Vec3 {
                x: 1.0,
                y: 2.0,
                z: 3.0,
            }),
            scene_id: 10111,
            map_id: 10111,
            ..Default::default()
        };
        assert_eq!(service.set_flag(1, 1, flag), Ok(party_id));
        assert_eq!(service.set_flag(1, 0, flag), Err(ERROR_PARAMETER));
        assert_eq!(
            service.set_flag(1, TEAM_FLAG_SLOTS + 1, flag),
            Err(ERROR_PARAMETER)
        );
        assert_eq!(service.set_flag(2, 1, flag), Err(ERROR_NOT_IN_PARTY));
        let party = service.team_of(1).unwrap();
        let details = party
            .members
            .iter()
            .map(|member| (member.guid, detail(party, member)))
            .collect();
        let all = all(party, details, service.flags.get(&party_id));
        assert_eq!(all.info.unwrap().flag_list[&1], flag);

        let change = service.leave(1).unwrap();
        service.apply(change);
        assert!(!service.flags.contains_key(&party_id));
    }
}
