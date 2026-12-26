//! Adventure Group recruitment, membership and persistent group state.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use prost::Message;
use ro3_db::DbError;
use ro3_proto::romsg as msg;

use crate::{LoopState, RoleInWorld};

pub const CREATE: u32 = 34000;
pub const DELETE: u32 = 34001;
pub const HELPER_LIST: u32 = 34002;
pub const HELPER_APPLICANTS: u32 = 34004;
pub const HELPER_OPE: u32 = 34005;
pub const START_BROTHERS: u32 = 34006;
pub const EDIT: u32 = 34007;
pub const NORMAL_LIST: u32 = 34008;
pub const NORMAL_OPE: u32 = 34009;
pub const MEMBER_DATA: u32 = 34010;
pub const FULL_DATA: u32 = 34011;
pub const CHANGE_NOTIFY: u32 = 34012;
pub const CHECK_BROTHERS: u32 = 34013;
pub const ENTER_RITUAL: u32 = 34014;
pub const SELECT_SAPLING: u32 = 34015;
pub const DECLARE: u32 = 34016;
pub const CONVENE: u32 = 34017;
pub const CONVENE_NOTIFY: u32 = 34018;
pub const CONFIRM_CONVENE: u32 = 34019;
pub const COMMEMORATE: u32 = 34020;
pub const WATER: u32 = 34021;
pub const SAPLING_DATA: u32 = 34022;
pub const DETAIL: u32 = 34023;
pub const CREATED_NOTIFY: u32 = 34024;
pub const RELATION_SYNC: u32 = 5068;
const FUNCTION: i64 = 1_000_000;
const ERROR_PARAMETER: i32 = 82;
const ERROR_FEATURE: i32 = 2057;
const ERROR_UNKNOWN: i32 = 1972;
const ERROR_JOINED: i32 = 10200;
const ERROR_MAX_GROUPS: i32 = 10202;
const ERROR_NAME_TAKEN: i32 = 10203;
const ERROR_NAME_INVALID: i32 = 10204;
const ERROR_DECLARATION: i32 = 10205;
const ERROR_NOT_IN_GROUP: i32 = 10206;
const ERROR_PERMISSION: i32 = 10207;
const ERROR_NOT_HELPER: i32 = 10208;
const ERROR_APPLIED: i32 = 10209;
const ERROR_APPLY_LIMIT: i32 = 10210;
const ERROR_FULL: i32 = 10211;
const ERROR_IN_GROUP: i32 = 10212;
const ERROR_NO_APPLICATION: i32 = 10213;
const ERROR_OWNER_COOLDOWN: i32 = 10214;
const ERROR_FEW_MEMBERS: i32 = 10216;
const ERROR_NOT_NEARBY: i32 = 10217;
const ERROR_OTHER_GROUP: i32 = 10218;
const ERROR_WRONG_SAPLING: i32 = 10220;
const ERROR_WATERED: i32 = 10221;
const ERROR_NO_GROUP: i32 = 10222;
const ERROR_NO_TASK: i32 = 10223;
const ERROR_NO_SAPLING_MEMBER: i32 = 10224;
const ERROR_NO_SAPLING_OWNER: i32 = 10225;
const ERROR_COOLDOWN: i32 = 10226;
const ERROR_INVITE_EXPIRED: i32 = 10228;
const ERROR_NO_INVITE: i32 = 10229;
const ERROR_NO_RALLY: i32 = 10231;
const ERROR_RALLY_COOLDOWN: i32 = 10232;
const ERROR_FRIENDS_ONLY: i32 = 10227;
const ERROR_RECRUIT_EXPIRED: i32 = 10236;
const ERROR_NAME_EMPTY: i32 = 10234;
const ERROR_ANNOUNCE_EMPTY: i32 = 10235;
const ERROR_HELPER_LIMIT: i32 = 10237;
const ERROR_RALLY_BATTLE: i32 = 10239;
const ERROR_CLAIMED: i32 = 10240;
const ERROR_LEVEL: i32 = 10241;
const ERROR_ACCEPT_LIMIT: i32 = 10242;
const ERROR_RALLY_START_AREA: i32 = 10243;
const ERROR_RALLY_ACCEPT_AREA: i32 = 10244;
const ERROR_SAPLING_TAKEN: i32 = 10246;
const ERROR_BANNED: i32 = 10248;
pub(crate) const BOND_POINTS: i32 = 130;
const SAPLING_NPCS: [i32; 10] = [
    200032, 200033, 200034, 200035, 200036, 200037, 200038, 200039, 200040, 200041,
];

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Group {
    pub id: i64,
    pub revision: i64,
    pub name: String,
    pub level: i32,
    pub announce: String,
    pub labels: Vec<i32>,
    pub background: i32,
    pub status: i32,
    pub create_type: i32,
    pub owner: i64,
    pub created: i64,
    pub recruit_until: i64,
    pub change_owner_time: i64,
    pub last_update: i64,
    pub auto_agree_helper: bool,
    pub auto_agree_apply: bool,
    pub can_see_announce: bool,
    pub members: BTreeMap<i64, Member>,
    pub applicants: BTreeMap<i64, Applicant>,
    pub events: Vec<Event>,
    pub day_reset: i64,
    pub week_reset: i64,
    pub convene_use: i32,
    pub last_convene: i64,
    pub week_money: i32,
    pub money: i64,
    pub sapling_id: i32,
    pub sapling_watering: i32,
    pub sapling_upvote: i32,
    pub available_backgrounds: Vec<i32>,
    pub taken_rewards: Vec<i32>,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Member {
    pub role: i64,
    pub name: String,
    pub joined: i64,
    pub nickname: String,
    pub declaration: Option<Declaration>,
    pub water_day: i64,
    pub watering: i32,
    pub offline_since: i64,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Declaration {
    pub content: String,
    pub declaration_type: i32,
    pub voice: Vec<u8>,
    pub voice_duration: i32,
}

impl From<&Declaration> for msg::DeclarationInfo {
    fn from(value: &Declaration) -> Self {
        msg::DeclarationInfo {
            content: value.content.clone(),
            declaration_type: value.declaration_type,
            voice: value.voice.clone(),
            voice_duration: value.voice_duration,
        }
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Applicant {
    pub role: i64,
    pub name: String,
    pub applied: i64,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Event {
    pub event_type: i32,
    pub event_time: i32,
    pub first: i64,
    pub second: i64,
    pub third: String,
}

impl From<&Event> for msg::EventData {
    fn from(event: &Event) -> Self {
        msg::EventData {
            event_type: event.event_type,
            event_time: event.event_time,
            event_first_param: event.first,
            event_second_param: event.second,
            event_third_param: event.third.clone(),
        }
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Relation {
    pub group_id: i64,
    pub lock_apply: i64,
    pub owner: i64,
    pub status: i32,
    pub create_type: i32,
    pub level: i32,
    pub manager_leave_punish: i64,
    pub taken_rewards: Vec<i32>,
    pub week_limit: i32,
    pub backgrounds: Vec<i32>,
    pub revision: i64,
}

impl Relation {
    pub fn encode(&self) -> Vec<u8> {
        msg::DbAdventureGroupRelationData {
            adventure_group_id: self.group_id,
            lock_apply_time: self.lock_apply as i32,
            status: self.status,
            owner: self.owner,
            create_type: self.create_type,
            level: self.level,
            manager_leave_punish_time: self.manager_leave_punish as i32,
            taken_group_reward_level: self.taken_rewards.clone(),
            social_money_week_limit: self.week_limit,
            availablebackground: self.backgrounds.clone(),
            ..Default::default()
        }
        .encode_to_vec()
    }
}

impl Default for Runtime {
    fn default() -> Self {
        Self {
            groups: HashMap::new(),
            group_of: HashMap::new(),
            relations: HashMap::new(),
            invites: HashMap::new(),
            rallies: HashMap::new(),
            next_token: 0,
            next_id: 9_100_000_000,
            rituals: HashMap::new(),
            cluster_id: 1,
        }
    }
}

pub struct Runtime {
    pub groups: HashMap<i64, Group>,
    pub group_of: HashMap<i64, i64>,
    pub relations: HashMap<i64, Relation>,
    pub invites: HashMap<i64, Invite>,
    pub rallies: HashMap<i64, Rally>,
    pub next_token: i64,
    pub next_id: i64,
    pub rituals: HashMap<i64, Ritual>,
    pub cluster_id: i32,
}

#[derive(Clone, Debug)]
pub struct Ritual {
    pub group: i64,
    pub instance: i64,
    pub leader: i64,
    pub started_ms: u64,
    pub participants: std::collections::HashSet<i64>,
    pub step: i32,
    pub watered: std::collections::HashSet<i64>,
    pub declared: std::collections::HashSet<i64>,
}

#[derive(Clone, Debug)]
pub struct Invite {
    pub group: i64,
    pub inviter: i64,
    pub invitee: i64,
    pub expires: i64,
}

#[derive(Clone, Debug)]
pub struct Rally {
    pub group: i64,
    pub caller: i64,
    pub scene: i64,
    pub pos: [f32; 3],
    pub face: f32,
    pub expires: i64,
}

fn param(data: &ro3_data::GameData, name: &str, default: i64) -> i64 {
    data.table("PublicParamConfig")
        .get(name)
        .and_then(|row| ro3_data::int_value(row.get("_kValue").unwrap_or(row)))
        .unwrap_or(default)
}

pub fn day_start(offset: i64) -> i64 {
    crate::tavern::day_start(offset)
}
pub fn week_start(offset: i64) -> i64 {
    crate::tavern::week_start(offset)
}

impl Runtime {
    fn allocate(&mut self) -> i64 {
        self.next_id += 1;
        self.next_id
    }

    fn token(&mut self) -> i64 {
        self.next_token += 1;
        self.next_token
    }

    pub fn data(&self, id: i64) -> Option<msg::AdventureGroupData> {
        let group = self.groups.get(&id)?;
        Some(msg::AdventureGroupData {
            uuid: group.id,
            data: Some(base(group)),
            member_data: ordered(group)
                .into_iter()
                .map(|(id, member)| player_info(self, id, &member))
                .collect(),
            ..Default::default()
        })
    }

    pub fn full(&self, id: i64) -> Option<msg::DbAdventureGroupData> {
        let group = self.groups.get(&id)?;
        Some(msg::DbAdventureGroupData {
            uuid: group.id,
            born_area_id: self.cluster_id,
            base_data: Some(base(group)),
            member_data: ordered(group)
                .into_iter()
                .map(|(id, member)| player_info(self, id, &member))
                .collect(),
            apply_data: group
                .applicants
                .iter()
                .map(|(id, applicant)| {
                    player_info(
                        self,
                        *id,
                        &Member {
                            name: applicant.name.clone(),
                            joined: applicant.applied,
                            ..Default::default()
                        },
                    )
                })
                .collect(),
            event_data: group.events.iter().map(Into::into).collect(),
            ..Default::default()
        })
    }
}

fn base(group: &Group) -> msg::AdventureGroupBaseInfo {
    msg::AdventureGroupBaseInfo {
        name: group.name.clone(),
        level: group.level,
        announce: group.announce.clone(),
        create_time: group.created as i32,
        status: group.status,
        label: group.labels.clone(),
        auto_agree_helper_apply: group.auto_agree_helper,
        background: group.background,
        owner: group.owner,
        auto_agree_apply: group.auto_agree_apply,
        recruit_time: group.recruit_until as i32,
        change_owner_time: group.change_owner_time as i32,
        can_see_member_announce: group.can_see_announce,
        create_type: group.create_type,
        sapling_data: Some(msg::SaplingData {
            sapling_id: group.sapling_id,
            watering_count: group.sapling_watering,
            upvote_count: group.sapling_upvote,
        }),
        resource_data: Some(msg::Resource {
            advent_group_money: group.money,
            week_money: group.week_money,
        }),
        week_reset_time: group.week_reset as i32,
        day_reset_time: group.day_reset as i32,
        convene_data: Some(msg::ConveneData {
            use_time: group.convene_use,
            last_convene_time: group.last_convene as i32,
        }),
        availablebackground: group.available_backgrounds.clone(),
        last_update_time: group.last_update as i32,
        ..Default::default()
    }
}

fn ordered(group: &Group) -> Vec<(i64, Member)> {
    let mut members: Vec<_> = group
        .members
        .iter()
        .map(|(id, member)| (*id, member.clone()))
        .collect();
    members.sort_by(|a, b| {
        (b.0 == group.owner, a.1.joined, a.0).cmp(&(a.0 == group.owner, b.1.joined, b.0))
    });
    members
}

fn player_info(runtime: &Runtime, id: i64, member: &Member) -> msg::PlayerBaseInfo {
    msg::PlayerBaseInfo {
        player_id: id,
        enter_time: member.joined as i32,
        born_area_id: runtime.cluster_id,
        off_time: if runtime.group_of.contains_key(&id) {
            0
        } else {
            member.offline_since as i32
        },
        nickname: member.nickname.clone(),
        declaration_data: member.declaration.as_ref().map(Into::into),
        watering_count: member.watering,
        user_name: member.name.clone(),
        ..Default::default()
    }
}

fn relation_for(group: &Group, revision: i64) -> Relation {
    Relation {
        group_id: group.id,
        owner: group.owner,
        status: group.status,
        create_type: group.create_type,
        level: group.level,
        taken_rewards: group.taken_rewards.clone(),
        backgrounds: group.available_backgrounds.clone(),
        revision,
        ..Default::default()
    }
}

pub(crate) fn sync(state: &LoopState, session: u64, group: Option<&Group>) {
    let role = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref());
    let relation = role
        .and_then(|role| state.adventure_groups.relations.get(&role.row.id))
        .map(|relation| msg::DbAdventureGroupRelationData {
            adventure_group_id: relation.group_id,
            lock_apply_time: relation.lock_apply as i32,
            status: relation.status,
            owner: relation.owner,
            create_type: relation.create_type,
            level: relation.level,
            manager_leave_punish_time: relation.manager_leave_punish as i32,
            taken_group_reward_level: relation.taken_rewards.clone(),
            social_money_week_limit: relation.week_limit,
            availablebackground: relation.backgrounds.clone(),
            ..Default::default()
        })
        .unwrap_or_default();
    state.send_game(session, RELATION_SYNC, &relation);
    state.send_game(
        session,
        FULL_DATA,
        &group
            .map(|group| msg::AdventureGroupDataNotify {
                data: state.adventure_groups.data(group.id),
                is_join: true,
                ..Default::default()
            })
            .unwrap_or_default(),
    );
}

fn push_full(state: &LoopState, id: i64) {
    let Some(group) = state.adventure_groups.groups.get(&id) else {
        return;
    };
    let notify = msg::AdventureGroupDataNotify {
        data: state.adventure_groups.data(id),
        is_join: true,
        ..Default::default()
    };
    for (session, live) in state.sessions.iter() {
        if live
            .role
            .as_ref()
            .is_some_and(|role| group.members.contains_key(&role.row.id))
        {
            state.send_game(*session, FULL_DATA, &notify);
        }
    }
}

fn add_event(
    group: &mut Group,
    event_type: msg::AdventureGroupEventType,
    first: i64,
    second: i64,
    third: String,
) {
    group.events.push(Event {
        event_type: event_type as i32,
        event_time: crate::now_secs() as i32,
        first,
        second,
        third,
    });
    let limit = 100usize;
    if group.events.len() > limit {
        group.events.drain(..group.events.len() - limit);
    }
}

fn change(state: &LoopState, id: i64, change_type: msg::ChangeType, player: i64) {
    let member = state
        .adventure_groups
        .groups
        .get(&id)
        .and_then(|group| group.members.get(&player))
        .cloned()
        .unwrap_or_default();
    let notify = msg::AdventureGroupDataChangeNotify {
        tp: change_type as i32,
        apply_data: Some(player_info(&state.adventure_groups, player, &member)),
        ..Default::default()
    };
    for (session, live) in state.sessions.iter() {
        if live
            .role
            .as_ref()
            .is_some_and(|role| state.adventure_groups.group_of.get(&role.row.id) == Some(&id))
        {
            state.send_game(*session, CHANGE_NOTIFY, &notify);
        }
    }
}

async fn save(
    state: &mut LoopState,
    group: Group,
    relations: Vec<(i64, Relation)>,
) -> Result<(), DbError> {
    let exists = group.id != 0 && state.adventure_groups.groups.contains_key(&group.id);
    let expected = if exists { Some(group.revision) } else { None };
    let mut next = group.clone();
    next.revision = group.revision + 1;
    let mut role_updates = Vec::new();
    let mut tavern_states = Vec::new();
    for (role, relation) in &relations {
        let saved = state
            .social_role_states
            .get(role)
            .cloned()
            .unwrap_or_default();
        let mut next_relation = relation.clone();
        next_relation.revision = saved.revision + 1;
        role_updates.push((*role, saved.revision, next_relation.encode()));
        tavern_states.push((*role, saved.tavern));
    }
    let payload = serde_json::to_vec(&next)
        .map_err(|error| DbError::Commit(format!("encode adventure group: {error}")))?;
    state
        .social_store
        .commit_group(ro3_db::social_growth::GroupCommit {
            group_id: group.id,
            expected_revision: expected,
            payload,
            role_updates,
            costs: Vec::new(),
            grants: Vec::new(),
            stackable_grants: Vec::new(),
            grant_items: Vec::new(),
            receipt: None,
            tavern_states,
        })
        .await?;
    state.adventure_groups.groups.insert(group.id, next.clone());
    for (role, relation) in relations {
        state.social_role_states.insert(
            role,
            ro3_db::social_growth::SocialRoleState {
                revision: relation.revision + 1,
                tavern: state
                    .social_role_states
                    .get(&role)
                    .map(|saved| saved.tavern.clone())
                    .unwrap_or_default(),
                adventure_group: relation.encode(),
            },
        );
        state.adventure_groups.relations.insert(role, relation);
        for session in state.sessions.iter().filter_map(|(session, live)| {
            live.role
                .as_ref()
                .filter(|live| live.row.id == role)
                .map(|_| *session)
        }) {
            sync(state, session, state.adventure_groups.groups.get(&group.id));
        }
    }
    push_full(state, group.id);
    Ok(())
}

fn current_role(state: &LoopState, session: u64) -> Option<&RoleInWorld> {
    state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
}

fn member_limit(data: &ro3_data::GameData) -> usize {
    param(data, "AdventureGroupMemberLimit", 10).clamp(1, 100) as usize
}

fn name_valid(state: &LoopState, name: &str) -> i32 {
    let length = name.chars().count() as i64;
    if name.is_empty() {
        return ERROR_NAME_EMPTY;
    }
    if name != name.trim()
        || length < 2
        || length > param(state.world_data.data(), "AdventureGroupNameMax", 7)
    {
        return ERROR_NAME_INVALID;
    }
    if state
        .adventure_groups
        .groups
        .values()
        .any(|group| group.name == name)
    {
        return ERROR_NAME_TAKEN;
    }
    0
}

fn text_valid(state: &LoopState, text: &str, empty: i32, invalid: i32) -> i32 {
    if text.is_empty() {
        return empty;
    }
    if text.chars().any(char::is_control)
        || state
            .config
            .guild_blocked_words
            .iter()
            .any(|word| !word.is_empty() && text.to_lowercase().contains(&word.to_lowercase()))
    {
        return invalid;
    }
    0
}

fn roll_group(group: &mut Group, offset: i64) {
    let day = day_start(offset);
    let week = week_start(offset);
    if group.day_reset < day {
        group.day_reset = day;
        group.convene_use = 0;
    }
    if group.week_reset < week {
        group.week_reset = week;
        group.week_money = 0;
    }
}

fn application_count(state: &LoopState, role: i64, helper: bool) -> usize {
    state
        .adventure_groups
        .groups
        .values()
        .filter(|group| (group.status == 1) == helper && group.applicants.contains_key(&role))
        .count()
}

fn relation_saved(state: &LoopState, role: i64) -> Relation {
    state
        .adventure_groups
        .relations
        .get(&role)
        .cloned()
        .unwrap_or_else(|| Relation {
            revision: state
                .social_role_states
                .get(&role)
                .map_or(0, |saved| saved.revision),
            ..Default::default()
        })
}

async fn admit(state: &mut LoopState, mut group: Group, role: &RoleInWorld) -> Result<(), DbError> {
    group.members.insert(role.row.id, new_member(state, role));
    group.applicants.remove(&role.row.id);
    add_event(
        &mut group,
        msg::AdventureGroupEventType::EventTypeJoin,
        role.row.id,
        0,
        role.row.name.clone(),
    );
    let relation = relation_for(
        &group,
        state
            .social_role_states
            .get(&role.row.id)
            .map_or(0, |saved| saved.revision),
    );
    let id = group.id;
    save(state, group, vec![(role.row.id, relation.clone())]).await?;
    state.adventure_groups.group_of.insert(role.row.id, id);
    Ok(())
}

async fn add_exp(state: &mut LoopState, group_id: i64, amount: i64) -> Result<(), DbError> {
    if amount <= 0 {
        return Ok(());
    }
    let Some(group) = state.adventure_groups.groups.get(&group_id).cloned() else {
        return Ok(());
    };
    if group.status != 3 {
        return Ok(());
    }
    let mut next = group.clone();
    roll_group(&mut next, state.config.utc_offset_seconds);
    let limit = param(
        state.world_data.data(),
        "AdventureGroupMoneyWeeklyLimit",
        1000,
    );
    let gained = amount.min((limit - i64::from(next.week_money)).max(0));
    if gained == 0 {
        return Ok(());
    }
    next.week_money += gained as i32;
    next.money = next.money.saturating_add(gained);
    next.level = level_for(state.world_data.data(), next.money).max(next.level);
    for level in group.level + 1..=next.level {
        add_event(
            &mut next,
            msg::AdventureGroupEventType::EventTypeLevelUp,
            i64::from(level),
            0,
            String::new(),
        );
    }
    let revision = next.revision;
    next.revision += 1;
    let payload = serde_json::to_vec(&next)
        .map_err(|error| DbError::Commit(format!("encode adventure group: {error}")))?;
    state
        .social_store
        .add_group_exp(next.id, revision, payload, next.revision)
        .await?;
    state.adventure_groups.groups.insert(next.id, next.clone());
    for member in next.members.keys() {
        if let Some(relation) = state.adventure_groups.relations.get_mut(member) {
            relation.level = next.level;
        }
    }
    push_full(state, next.id);
    for (session, live) in state.sessions.iter() {
        if live
            .role
            .as_ref()
            .is_some_and(|role| next.members.contains_key(&role.row.id))
        {
            sync(state, *session, Some(&next));
        }
    }
    Ok(())
}

fn level_for(data: &ro3_data::GameData, money: i64) -> i32 {
    let mut levels: Vec<_> = data
        .table("AdventureGroupLevelAwardConfig")
        .values()
        .filter_map(|row| {
            let level = ro3_data::int(row, "_iLevel");
            (level > 0).then_some((level as i32, ro3_data::int(row, "_iNum")))
        })
        .collect();
    levels.sort_by_key(|(level, _)| *level);
    let mut level = levels.first().map_or(1, |(first, _)| *first);
    for (candidate, threshold) in &levels {
        if money >= *threshold && levels.iter().any(|(next, _)| *next == candidate + 1) {
            level = candidate + 1;
        }
    }
    level
}

fn party_guard(state: &LoopState, session: u64) -> (Option<i64>, i32) {
    let Some(role) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
    else {
        return (None, ERROR_NOT_IN_GROUP);
    };
    let Some(party) = state.parties.team_of(role.row.id).cloned() else {
        return (None, ERROR_PERMISSION);
    };
    if party.leader != role.row.id {
        return (None, ERROR_PERMISSION);
    }
    let members: Vec<_> = party
        .members
        .iter()
        .filter_map(|member| {
            state
                .sessions
                .values()
                .find_map(|live| live.role.as_ref().filter(|role| role.row.id == member.guid))
        })
        .collect();
    let minimum = param(
        state.world_data.data(),
        "AdventureGroupHelperCreateSuccessLimit",
        3,
    ) as usize;
    if members.len() < minimum {
        return (None, ERROR_FEW_MEMBERS);
    }
    if members.len() > member_limit(state.world_data.data()) {
        return (None, ERROR_FULL);
    }
    for member in members {
        if member.scene_loading || member.instance_id != 0 || member.scene != role.scene {
            return (None, ERROR_NOT_NEARBY);
        }
        let dx = member.pos[0] - role.pos[0];
        let dz = member.pos[2] - role.pos[2];
        if dx * dx + dz * dz > 30.0 * 30.0 {
            return (None, ERROR_NOT_NEARBY);
        }
        if state
            .adventure_groups
            .group_of
            .get(&member.row.id)
            .is_some_and(|id| {
                Some(*id) != state.adventure_groups.group_of.get(&role.row.id).copied()
            })
        {
            return (None, ERROR_OTHER_GROUP);
        }
    }
    (Some(party.team_id), 0)
}

fn new_member(_state: &LoopState, role: &RoleInWorld) -> Member {
    Member {
        role: role.row.id,
        name: role.row.name.clone(),
        joined: crate::now_secs() as i64,
        water_day: 0,
        ..Default::default()
    }
}

pub(crate) async fn load(state: &mut LoopState) -> Result<(), String> {
    state.adventure_groups.cluster_id = state.config.cluster_id;
    let ids: Vec<i64> = state
        .roles
        .db()
        .read(|conn| {
            let mut statement =
                conn.prepare("SELECT group_id FROM adventure_group ORDER BY group_id")?;
            let rows = statement.query_map([], |row| row.get(0))?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
        })
        .await
        .map_err(|error| error.to_string())?;
    for id in ids {
        let Some((revision, payload)) = state
            .social_store
            .load_group(id)
            .await
            .map_err(|error| error.to_string())?
        else {
            continue;
        };
        let mut group: Group = serde_json::from_slice(&payload)
            .map_err(|error| format!("invalid adventure group {id}: {error}"))?;
        group.revision = revision;
        for member in group.members.keys() {
            state.adventure_groups.group_of.insert(*member, id);
        }
        state.adventure_groups.groups.insert(id, group);
    }
    state.adventure_groups.next_id = state.adventure_groups.next_id.max(
        state
            .adventure_groups
            .groups
            .keys()
            .copied()
            .max()
            .unwrap_or(0),
    );
    state.adventure_groups.invites.clear();
    state.adventure_groups.rallies.clear();
    state.adventure_groups.rituals.clear();
    state.adventure_groups.next_token = crate::now_secs() as i64;
    Ok(())
}

pub(crate) async fn load_for_role(state: &mut LoopState, role_id: i64) {
    if let Ok(Some(saved)) = state.social_store.load_role(role_id).await {
        state.social_role_states.insert(role_id, saved.clone());
        if !saved.adventure_group.is_empty() {
            if let Ok(relation) =
                msg::DbAdventureGroupRelationData::decode(saved.adventure_group.as_slice())
            {
                state.adventure_groups.relations.insert(
                    role_id,
                    Relation {
                        group_id: relation.adventure_group_id,
                        lock_apply: i64::from(relation.lock_apply_time),
                        owner: relation.owner,
                        status: relation.status,
                        create_type: relation.create_type,
                        level: relation.level,
                        manager_leave_punish: i64::from(relation.manager_leave_punish_time),
                        taken_rewards: relation.taken_group_reward_level,
                        week_limit: relation.social_money_week_limit,
                        backgrounds: relation.availablebackground,
                        revision: saved.revision,
                    },
                );
            }
        }
    }
}

pub(crate) async fn request(state: &mut LoopState, session: u64, msg_id: u32, body: &[u8]) {
    let Some(role) = current_role(state, session).cloned() else {
        return;
    };
    let open = state.role_function_open(&role, FUNCTION);
    if !open {
        tracing::warn!(
            msg_id,
            role = role.row.id,
            level = role.row.level,
            "adventure feature closed"
        );
        send_error(state, session, msg_id, ERROR_FEATURE);
        return;
    }
    match msg_id {
        CREATE => create(state, session, body).await,
        DELETE => delete(state, session).await,
        HELPER_LIST => list(state, session, body, true).await,
        NORMAL_LIST => list(state, session, body, false).await,
        HELPER_APPLICANTS => applicants(state, session, body).await,
        HELPER_OPE => helper_ope(state, session, body).await,
        NORMAL_OPE => normal_ope(state, session, body).await,
        EDIT => edit(state, session, body).await,
        MEMBER_DATA | FULL_DATA | DETAIL => read(state, session, msg_id).await,
        CHECK_BROTHERS => check_brothers(state, session, msg_id).await,
        START_BROTHERS => start_brothers(state, session).await,
        ENTER_RITUAL => enter_ritual(state, session).await,
        SELECT_SAPLING => select_sapling(state, session, body).await,
        WATER => water(state, session, body).await,
        DECLARE => declare(state, session, body).await,
        CONVENE => convene(state, session).await,
        CONFIRM_CONVENE => confirm_convene(state, session, body).await,
        COMMEMORATE => commemorate(state, session, msg_id),
        SAPLING_DATA => sapling_data(state, session, body, msg_id),
        _ => (),
    };
}

fn send_error(state: &LoopState, session: u64, msg_id: u32, code: i32) {
    let _ = match msg_id {
        CREATE => state.send_game(
            session,
            msg_id,
            &msg::CreateAdventureGroupRes {
                result: code,
                ..Default::default()
            },
        ),
        DELETE => state.send_game(
            session,
            msg_id,
            &msg::DeleteAdventureGroupRes { result: code },
        ),
        HELPER_LIST | NORMAL_LIST => state.send_game(
            session,
            msg_id,
            &msg::PullAdventureGroupRes {
                result: code,
                ..Default::default()
            },
        ),
        HELPER_APPLICANTS => state.send_game(
            session,
            msg_id,
            &msg::PullHelperAdventureGroupApplyerRes {
                result: code,
                ..Default::default()
            },
        ),
        HELPER_OPE => state.send_game(
            session,
            msg_id,
            &msg::HelperAdventureGroupApplyerOpeRes {
                result: code,
                ..Default::default()
            },
        ),
        NORMAL_OPE => state.send_game(
            session,
            msg_id,
            &msg::NormalAdventureGroupOpeRes {
                result: code,
                ..Default::default()
            },
        ),
        EDIT => state.send_game(
            session,
            msg_id,
            &msg::AdventureGroupEditRes {
                result: code,
                ..Default::default()
            },
        ),
        MEMBER_DATA => state.send_game(
            session,
            msg_id,
            &msg::PullNormalAdventureGroupMemberRes::default(),
        ),
        FULL_DATA => state.send_game(session, msg_id, &msg::DbAdventureGroupData::default()),
        DETAIL => state.send_game(
            session,
            msg_id,
            &msg::GetAdventureGroupDetailDataRes {
                result: code,
                ..Default::default()
            },
        ),
        CHECK_BROTHERS => state.send_game(
            session,
            msg_id,
            &msg::CheckCanStartBecomeSwornBrothersRes { result: code },
        ),
        START_BROTHERS => state.send_game(
            session,
            msg_id,
            &msg::StartBecomeSwornBrothersRes { result: code },
        ),
        ENTER_RITUAL => state.send_game(
            session,
            msg_id,
            &msg::EnterSwornBrothersDungeonRes { result: code },
        ),
        SELECT_SAPLING => state.send_game(
            session,
            msg_id,
            &msg::SelectSaplingRes {
                result: code,
                ..Default::default()
            },
        ),
        WATER => state.send_game(
            session,
            msg_id,
            &msg::WateringSaplingRes {
                result: code,
                ..Default::default()
            },
        ),
        DECLARE => state.send_game(
            session,
            msg_id,
            &msg::AdventureGroupDeclarationRes {
                result: code,
                ..Default::default()
            },
        ),
        CONVENE => state.send_game(
            session,
            msg_id,
            &msg::AdventureGroupConveneRes {
                result: code,
                ..Default::default()
            },
        ),
        CONFIRM_CONVENE => state.send_game(
            session,
            msg_id,
            &msg::AdventureGroupConfirmConveneRes { result: code },
        ),
        COMMEMORATE => state.send_game(session, msg_id, &msg::AdventureCommemorateRes::default()),
        SAPLING_DATA => state.send_game(session, msg_id, &msg::GetSaplingDataRes::default()),
        _ => false,
    };
}

async fn create(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::CreateAdventureGroupReq::decode(body) else {
        send_error(state, session, CREATE, ERROR_PARAMETER);
        return;
    };
    let Some(role) = current_role(state, session).cloned() else {
        return;
    };
    if state.adventure_groups.group_of.contains_key(&role.row.id) {
        send_error(state, session, CREATE, ERROR_JOINED);
        return;
    }
    let saved_relation = state.social_role_states.get(&role.row.id).cloned();
    if state
        .adventure_groups
        .relations
        .get(&role.row.id)
        .is_some_and(|relation| relation.lock_apply > crate::now_secs() as i64)
    {
        send_error(state, session, CREATE, ERROR_COOLDOWN);
        return;
    }
    let mut code = name_valid(state, &req.name);
    if code == 0 && req.announce.is_empty() {
        code = ERROR_ANNOUNCE_EMPTY;
    }
    if code == 0 {
        code = text_valid(state, &req.announce, ERROR_ANNOUNCE_EMPTY, ERROR_BANNED);
    }
    if code == 0
        && req.announce.chars().count() as i64
            > param(state.world_data.data(), "AdventureGroupAnnounceMax", 30)
    {
        code = ERROR_NAME_INVALID;
    }
    if code == 0
        && req.label.len() as i64 > param(state.world_data.data(), "AdventureGroupLabelMax", 6)
    {
        code = ERROR_PARAMETER;
    }
    if code == 0
        && !matches!(req.create_type, value if value == msg::AdventureGroupCreateType::CreateTypeRecruit as i32 || value == msg::AdventureGroupCreateType::CreateTypeNpc as i32)
    {
        code = ERROR_PARAMETER;
    }
    if code == 0
        && state.adventure_groups.groups.len() as i64
            >= param(
                state.world_data.data(),
                "AdventureGroupMaxCreateLimit",
                100000,
            )
    {
        code = ERROR_MAX_GROUPS;
    }
    if code == 0 && req.create_type == msg::AdventureGroupCreateType::CreateTypeNpc as i32 {
        code = party_guard(state, session).1;
    }
    if code != 0 {
        send_error(state, session, CREATE, code);
        return;
    }
    let id = state.adventure_groups.allocate();
    let now = crate::now_secs() as i64;
    let mut group = Group {
        id,
        name: req.name.clone(),
        level: 1,
        announce: req.announce.clone(),
        labels: req.label.clone(),
        background: if req.background == 0 {
            1
        } else {
            req.background
        },
        status: if req.create_type == msg::AdventureGroupCreateType::CreateTypeNpc as i32 {
            2
        } else {
            1
        },
        create_type: if req.create_type == msg::AdventureGroupCreateType::CreateTypeNpc as i32 {
            2
        } else {
            1
        },
        owner: role.row.id,
        created: now,
        last_update: now,
        auto_agree_helper: req.auto_agree_helper_apply,
        day_reset: day_start(state.config.utc_offset_seconds),
        week_reset: week_start(state.config.utc_offset_seconds),
        sapling_id: 0,
        available_backgrounds: vec![1],
        ..Default::default()
    };
    group.members.insert(role.row.id, new_member(state, &role));
    group.recruit_until = now
        + param(
            state.world_data.data(),
            "AdventureGroupHelperCreateTimeLimit",
            12,
        ) * 3600;
    add_event(
        &mut group,
        msg::AdventureGroupEventType::EventTypeCreate,
        role.row.id,
        0,
        role.row.name.clone(),
    );
    let relation = Relation {
        revision: saved_relation.as_ref().map_or(0, |saved| saved.revision),
        ..relation_for(
            &group,
            saved_relation.as_ref().map_or(0, |saved| saved.revision),
        )
    };
    if let Err(error) = save(state, group, vec![(role.row.id, relation)]).await {
        tracing::warn!(%error, "adventure create commit failed");
        send_error(state, session, CREATE, ERROR_UNKNOWN);
        return;
    }
    state.adventure_groups.group_of.insert(role.row.id, id);
    let group = state.adventure_groups.groups.get(&id).cloned();
    state.send_game(
        session,
        CREATE,
        &msg::CreateAdventureGroupRes {
            result: 0,
            req: Some(req),
            ..Default::default()
        },
    );
    sync(state, session, group.as_ref());
}

async fn check_brothers(state: &mut LoopState, session: u64, msg_id: u32) {
    let Some(role) = current_role(state, session).cloned() else {
        return;
    };
    let Some(group) = state
        .adventure_groups
        .group_of
        .get(&role.row.id)
        .and_then(|id| state.adventure_groups.groups.get(id))
        .cloned()
    else {
        send_error(state, session, msg_id, ERROR_NOT_IN_GROUP);
        return;
    };
    let code = if group.owner != role.row.id {
        ERROR_PERMISSION
    } else if group.status == 3 {
        ERROR_JOINED
    } else if online_candidates(state, &group).len()
        < param(
            state.world_data.data(),
            "AdventureGroupHelperCreateSuccessLimit",
            3,
        ) as usize
    {
        ERROR_FEW_MEMBERS
    } else {
        0
    };
    send_error(state, session, msg_id, code);
}

fn online_candidates(state: &LoopState, group: &Group) -> Vec<u64> {
    let leader_scene = state.sessions.values().find_map(|live| {
        live.role
            .as_ref()
            .filter(|role| role.row.id == group.owner)
            .map(|role| role.scene)
    });
    let party: std::collections::HashSet<_> = state
        .parties
        .team_of(group.owner)
        .filter(|party| party.leader == group.owner)
        .map(|party| party.members.iter().map(|member| member.guid).collect())
        .unwrap_or_default();
    let mut ids: std::collections::HashSet<_> = group.members.keys().copied().collect();
    ids.extend(party);
    state
        .sessions
        .iter()
        .filter_map(|(session, live)| {
            live.role
                .as_ref()
                .filter(|role| ids.contains(&role.row.id) && Some(role.scene) == leader_scene)
                .map(|_| *session)
        })
        .collect()
}

async fn start_brothers(state: &mut LoopState, session: u64) {
    let Some(role) = current_role(state, session).cloned() else {
        return;
    };
    let Some(group) = state
        .adventure_groups
        .group_of
        .get(&role.row.id)
        .and_then(|id| state.adventure_groups.groups.get(id))
        .cloned()
    else {
        send_error(state, session, START_BROTHERS, ERROR_NOT_IN_GROUP);
        return;
    };
    let code = if group.owner != role.row.id {
        ERROR_PERMISSION
    } else if group.status == 3 {
        ERROR_JOINED
    } else if state
        .parties
        .team_of(role.row.id)
        .is_some_and(|party| party.leader != role.row.id)
    {
        ERROR_PERMISSION
    } else if online_candidates(state, &group).len()
        < param(
            state.world_data.data(),
            "AdventureGroupHelperCreateSuccessLimit",
            3,
        ) as usize
    {
        ERROR_FEW_MEMBERS
    } else {
        0
    };
    state.send_game(
        session,
        START_BROTHERS,
        &msg::StartBecomeSwornBrothersRes { result: code },
    );
    if code != 0 {
        return;
    }
    if state.parties.team_of(role.row.id).is_none() {
        let request = msg::TeamCreateReq {
            team_type: msg::TeamType::Five as i32,
            target_id: 0,
            team_area_info: state.config.cluster_id.to_string(),
            ..Default::default()
        };
        if let Err(error) = state.party_create(session, &request.encode_to_vec()).await {
            tracing::warn!(%error, "adventure party create failed");
        }
    }
    let members: Vec<_> = state
        .adventure_groups
        .groups
        .get(&group.id)
        .map(|group| {
            group
                .members
                .keys()
                .filter(|id| **id != role.row.id)
                .copied()
                .collect()
        })
        .unwrap_or_default();
    for member in members {
        if state.parties.team_of(member).is_none() {
            let request = msg::InviteIntoTeamReq {
                guid: member,
                ..Default::default()
            };
            if let Err(error) = state.party_invite(session, &request.encode_to_vec()).await {
                tracing::warn!(%error, "adventure party invite failed");
            }
        }
    }
}

async fn enter_ritual(state: &mut LoopState, session: u64) {
    let Some(role) = current_role(state, session).cloned() else {
        return;
    };
    let Some(group) = state
        .adventure_groups
        .group_of
        .get(&role.row.id)
        .and_then(|id| state.adventure_groups.groups.get(id))
        .cloned()
    else {
        send_error(state, session, ENTER_RITUAL, ERROR_NOT_IN_GROUP);
        return;
    };
    let code = if group.owner != role.row.id || group.status == 3 {
        ERROR_PERMISSION
    } else if party_guard(state, session).1 != 0 {
        party_guard(state, session).1
    } else if role.dead {
        ERROR_RALLY_BATTLE
    } else {
        0
    };
    if code != 0 {
        state.send_game(
            session,
            ENTER_RITUAL,
            &msg::EnterSwornBrothersDungeonRes { result: code },
        );
        return;
    }
    let Some(party) = state.parties.team_of(role.row.id).cloned() else {
        state.send_game(
            session,
            ENTER_RITUAL,
            &msg::EnterSwornBrothersDungeonRes {
                result: ERROR_UNKNOWN,
            },
        );
        return;
    };
    let mut next = group;
    for member in &party.members {
        if let Some(live) = state
            .sessions
            .values()
            .find_map(|live| live.role.as_ref().filter(|live| live.row.id == member.guid))
        {
            next.members
                .entry(member.guid)
                .or_insert_with(|| new_member(state, live));
            next.applicants.remove(&member.guid);
        }
    }
    for member in next.members.values_mut() {
        member.declaration = None;
    }
    next.status = 2;
    next.sapling_id = 0;
    next.sapling_watering = 0;
    let dungeon = param(
        state.world_data.data(),
        "AdventureGroupDungeonSceneId",
        1010001,
    );
    let instance = match state.roles.allocate_instance_id().await {
        Ok(instance) => instance,
        Err(error) => {
            tracing::warn!(%error, "adventure ritual instance allocation failed");
            state.send_game(
                session,
                ENTER_RITUAL,
                &msg::EnterSwornBrothersDungeonRes {
                    result: ERROR_UNKNOWN,
                },
            );
            return;
        }
    };
    state.next_instance_id = state.next_instance_id.max(instance);
    let relations = next
        .members
        .keys()
        .map(|id| {
            (
                *id,
                relation_for(
                    &next,
                    state
                        .social_role_states
                        .get(id)
                        .map_or(0, |saved| saved.revision),
                ),
            )
        })
        .collect();
    if save(state, next.clone(), relations).await.is_err() {
        send_error(state, session, ENTER_RITUAL, ERROR_UNKNOWN);
        return;
    }
    state.send_game(
        session,
        ENTER_RITUAL,
        &msg::EnterSwornBrothersDungeonRes { result: 0 },
    );
    for member in next.members.keys() {
        state.adventure_groups.group_of.insert(*member, next.id);
    }
    let participants = next.members.keys().copied().collect();
    state.adventure_groups.rituals.insert(
        next.id,
        Ritual {
            group: next.id,
            instance,
            leader: role.row.id,
            started_ms: crate::now_ms(),
            participants,
            step: 0,
            watered: std::collections::HashSet::new(),
            declared: std::collections::HashSet::new(),
        },
    );
    for session in state.sessions.keys().copied().collect::<Vec<_>>() {
        if state
            .sessions
            .get(&session)
            .and_then(|live| live.role.as_ref())
            .is_some_and(|role| next.members.contains_key(&role.row.id))
        {
            start_ritual_task(state, session, 2000500, 1, 0, true).await;
        }
    }
    for session_id in state.sessions.keys().copied().collect::<Vec<_>>() {
        if let Some(live) = state
            .sessions
            .get(&session_id)
            .and_then(|live| live.role.as_ref())
            .filter(|live| next.members.contains_key(&live.row.id))
        {
            let position = live.pos;
            let face = live.face;
            state.send_game(
                session_id,
                crate::msg_id::DUNGEON_ENTER,
                &msg::EnterDungeonRsp { result: 0 },
            );
            state.cross_map_travel(
                session_id,
                dungeon,
                ro3_data::MapPoint {
                    x: position[0],
                    y: position[1],
                    z: position[2],
                    face,
                },
                instance,
            );
        }
    }
}

fn ritual_here(state: &LoopState, role: &RoleInWorld) -> Option<Ritual> {
    let group = state.adventure_groups.group_of.get(&role.row.id).copied()?;
    let ritual = state.adventure_groups.rituals.get(&group)?;
    (role.instance_id == ritual.instance
        && role.scene
            == param(
                state.world_data.data(),
                "AdventureGroupDungeonSceneId",
                1010001,
            ))
    .then(|| ritual.clone())
}

pub(crate) async fn scene_loaded(state: &mut LoopState, session: u64) {
    let Some(role) = state
        .sessions
        .get(&session)
        .and_then(|live| live.role.as_ref())
        .cloned()
    else {
        return;
    };
    if let Some(ritual) = ritual_here(state, &role) {
        if let Some(group) = state.adventure_groups.groups.get(&ritual.group) {
            sync(state, session, Some(group));
        }
        let present = ritual_present(state, &ritual);
        let count = msg::DungeonVar {
            var_id: 127,
            vi64: vec![present.len() as i64],
            ..Default::default()
        };
        let list = msg::DungeonVar {
            var_id: 145,
            vi64: present.clone(),
            ..Default::default()
        };
        let snapshot = msg::DungeonBaseInfoNotify {
            dungeon_entry: role.scene,
            dungeon_id: ritual.instance,
            stage: 1,
            level: 1,
            change_type: 2,
            init_data: Some(msg::DungeonInitData {
                adventure_group_dungeon_init_data: Some(msg::AdventureGroupDungeonInitData {
                    adventure_group_id: ritual.group,
                }),
                ..Default::default()
            }),
            stage_module_data: Some(msg::DungeonStageModuleData {
                map_state: 1,
                stage: 1,
                map_state_start_time: ritual.started_ms as i64,
                stage_start_time: ritual.started_ms as i64,
                ..Default::default()
            }),
            vars: vec![count, list],
            ..Default::default()
        };
        state.send_game(session, crate::msg_id::DUNGEON_BASE_INFO, &snapshot);
    }
}

fn ritual_present(state: &LoopState, ritual: &Ritual) -> Vec<i64> {
    state
        .sessions
        .values()
        .filter_map(|live| live.role.as_ref())
        .filter(|role| {
            ritual.participants.contains(&role.row.id)
                && role.instance_id == ritual.instance
                && role.scene
                    == param(
                        state.world_data.data(),
                        "AdventureGroupDungeonSceneId",
                        1010001,
                    )
        })
        .map(|role| role.row.id)
        .collect()
}

async fn finish_ritual(state: &mut LoopState, ritual: &Ritual) {
    let Some(mut group) = state.adventure_groups.groups.get(&ritual.group).cloned() else {
        return;
    };
    group.status = 3;
    group.create_type = 2;
    group.recruit_until = 0;
    group.sapling_id = SAPLING_NPCS[0];
    group.available_backgrounds = vec![1];
    let relations = group
        .members
        .keys()
        .filter_map(|id| {
            state
                .social_role_states
                .get(id)
                .map(|saved| (*id, relation_for(&group, saved.revision)))
        })
        .collect();
    if save(state, group.clone(), relations).await.is_err() {
        return;
    }
    state.adventure_groups.rituals.remove(&ritual.group);
    for session in state.sessions.keys().copied().collect::<Vec<_>>() {
        if state
            .sessions
            .get(&session)
            .and_then(|live| live.role.as_ref())
            .is_some_and(|role| group.members.contains_key(&role.row.id))
        {
            sync(state, session, Some(&group));
        }
    }
}

fn commemorate(state: &LoopState, session: u64, msg_id: u32) {
    let group = state
        .sessions
        .get(&session)
        .and_then(|live| live.role.as_ref())
        .and_then(|role| state.adventure_groups.group_of.get(&role.row.id))
        .and_then(|id| state.adventure_groups.groups.get(id));
    let events = group
        .map(|group| group.events.iter().map(Into::into).collect())
        .unwrap_or_default();
    state.send_game(
        session,
        msg_id,
        &msg::AdventureCommemorateRes { event_data: events },
    );
}

fn sapling_data(state: &LoopState, session: u64, body: &[u8], msg_id: u32) {
    let Ok(req) = msg::GetSaplingDataReq::decode(body) else {
        send_error(state, session, msg_id, ERROR_PARAMETER);
        return;
    };
    let mut rows: Vec<_> = state
        .adventure_groups
        .groups
        .values()
        .filter(|group| {
            group.sapling_id != 0 && group.sapling_id == req.sapling_id && group.status != 1
        })
        .cloned()
        .collect();
    rows.sort_by(|a, b| {
        b.sapling_watering
            .cmp(&a.sapling_watering)
            .then(a.id.cmp(&b.id))
    });
    let limit = param(
        state.world_data.data(),
        "AdventureGroupSaplingRankLimit",
        50,
    )
    .clamp(1, 100) as usize;
    state.send_game(
        session,
        msg_id,
        &msg::GetSaplingDataRes {
            sapling_data_list: rows
                .into_iter()
                .take(limit)
                .map(|group| msg::AdventureGroupSaplingData {
                    watering_count: group.sapling_watering,
                    upvote_count: group.sapling_upvote,
                    adventure_id: group.id,
                    background: group.background,
                    name: group.name,
                })
                .collect(),
        },
    );
}

async fn delete(state: &mut LoopState, session: u64) {
    let Some(role) = current_role(state, session).cloned() else {
        return;
    };
    let Some(id) = state.adventure_groups.group_of.get(&role.row.id).copied() else {
        send_error(state, session, DELETE, ERROR_NOT_IN_GROUP);
        return;
    };
    let Some(group) = state.adventure_groups.groups.get(&id).cloned() else {
        send_error(state, session, DELETE, ERROR_NOT_IN_GROUP);
        return;
    };
    if group.owner != role.row.id || (group.status == 3 && group.members.len() > 1) {
        send_error(state, session, DELETE, ERROR_PERMISSION);
        return;
    }
    let mut cleared = Vec::new();
    for member in group.members.keys() {
        let saved = state
            .social_role_states
            .get(member)
            .cloned()
            .unwrap_or_default();
        cleared.push((*member, saved.revision, Vec::new()));
    }
    if state
        .social_store
        .delete_group(id, group.revision, cleared)
        .await
        .is_err()
    {
        send_error(state, session, DELETE, ERROR_UNKNOWN);
        return;
    }
    state.adventure_groups.groups.remove(&id);
    for member in group.members.keys() {
        state.adventure_groups.group_of.remove(member);
        state.adventure_groups.relations.remove(member);
        let saved = state
            .social_role_states
            .get(member)
            .cloned()
            .unwrap_or_default();
        state.social_role_states.insert(
            *member,
            ro3_db::social_growth::SocialRoleState {
                revision: saved.revision + 1,
                adventure_group: Vec::new(),
                ..saved
            },
        );
        if let Some(live) = state.sessions.iter().find(|(_, session)| {
            session
                .role
                .as_ref()
                .is_some_and(|role| role.row.id == *member)
        }) {
            sync(state, *live.0, None);
        }
    }
    state.send_game(session, DELETE, &msg::DeleteAdventureGroupRes { result: 0 });
}

async fn list(state: &mut LoopState, session: u64, body: &[u8], helper: bool) {
    let msg_id = if helper { HELPER_LIST } else { NORMAL_LIST };
    let req = if helper {
        msg::PullHelperAdventureGroupListReq::decode(body)
    } else {
        msg::PullAdventureGroupReq::decode(body).map(|req| msg::PullHelperAdventureGroupListReq {
            search_name: req.search_name,
            count: req.count,
            last_adventure_group_id: req.last_adventure_group_id,
            condition_join_data: req.condition_join_data,
        })
    };
    let Ok(req) = req else {
        send_error(state, session, msg_id, ERROR_PARAMETER);
        return;
    };
    let mut groups: Vec<_> = state
        .adventure_groups
        .groups
        .values()
        .filter(|group| {
            if helper {
                group.status == 1
            } else {
                group.status == 3
            }
        })
        .filter(|group| req.search_name.is_empty() || group.name.contains(&req.search_name))
        .cloned()
        .collect();
    groups.sort_by_key(|group| group.id);
    let total = groups.len() as i32;
    let count = if req.count <= 0 {
        20
    } else {
        req.count.min(100)
    } as usize;
    let start = groups
        .iter()
        .position(|group| group.id > req.last_adventure_group_id)
        .unwrap_or(groups.len());
    let selected: Vec<_> = groups.into_iter().skip(start).take(count).collect();
    if helper {
        state.send_game(
            session,
            msg_id,
            &msg::PullHelperAdventureGroupListRes {
                result: 0,
                data: selected
                    .iter()
                    .filter_map(|group| state.adventure_groups.data(group.id))
                    .collect(),
                search_name: req.search_name,
                total_adventure_group_count: total,
                already_helper_count: 0,
                ..Default::default()
            },
        );
    } else {
        state.send_game(
            session,
            msg_id,
            &msg::PullAdventureGroupRes {
                result: 0,
                data: selected
                    .iter()
                    .filter_map(|group| state.adventure_groups.data(group.id))
                    .collect(),
                search_name: req.search_name,
                total_adventure_group_count: total,
                ..Default::default()
            },
        );
    }
}

async fn applicants(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(_req) = msg::PullHelperAdventureGroupApplyerReq::decode(body) else {
        send_error(state, session, HELPER_APPLICANTS, ERROR_PARAMETER);
        return;
    };
    let Some(role) = current_role(state, session).cloned() else {
        return;
    };
    let Some(group) = state
        .adventure_groups
        .group_of
        .get(&role.row.id)
        .and_then(|id| state.adventure_groups.groups.get(id))
    else {
        send_error(state, session, HELPER_APPLICANTS, ERROR_NOT_IN_GROUP);
        return;
    };
    if group.owner != role.row.id {
        send_error(state, session, HELPER_APPLICANTS, ERROR_PERMISSION);
        return;
    }
    state.send_game(
        session,
        HELPER_APPLICANTS,
        &msg::PullHelperAdventureGroupApplyerRes {
            result: 0,
            adventure_group_id: group.id,
            applyer: group
                .applicants
                .iter()
                .map(|(id, applicant)| {
                    player_info(
                        &state.adventure_groups,
                        *id,
                        &Member {
                            name: applicant.name.clone(),
                            joined: applicant.applied,
                            ..Default::default()
                        },
                    )
                })
                .collect(),
        },
    );
}

async fn helper_ope(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::HelperAdventureGroupApplyerOpeReq::decode(body) else {
        send_error(state, session, HELPER_OPE, ERROR_PARAMETER);
        return;
    };
    let Some(role) = current_role(state, session).cloned() else {
        return;
    };
    match req.op {
        op if op == msg::OpeType::OpeHelperCancel as i32 => {
            let Some(mut group) = state
                .adventure_groups
                .groups
                .get(&req.adventure_group_id)
                .cloned()
                .or_else(|| {
                    state
                        .adventure_groups
                        .group_of
                        .get(&role.row.id)
                        .and_then(|id| state.adventure_groups.groups.get(id))
                        .cloned()
                })
            else {
                send_error(state, session, HELPER_OPE, ERROR_NO_GROUP);
                return;
            };
            if group.status == 3 {
                send_error(state, session, HELPER_OPE, ERROR_NOT_HELPER);
                return;
            }
            if let Some(applicant) = group.applicants.remove(&role.row.id) {
                let relation = relation_saved(state, role.row.id);
                if save(state, group, vec![(role.row.id, relation)])
                    .await
                    .is_err()
                {
                    send_error(state, session, HELPER_OPE, ERROR_UNKNOWN);
                    return;
                }
                let id = state
                    .adventure_groups
                    .group_of
                    .get(&role.row.id)
                    .copied()
                    .unwrap_or(req.adventure_group_id);
                change(state, id, msg::ChangeType::ChangeApplyDel, applicant.role);
            } else if group.members.contains_key(&role.row.id) && group.owner != role.row.id {
                group.members.remove(&role.row.id);
                let relation = Relation {
                    group_id: 0,
                    revision: state
                        .social_role_states
                        .get(&role.row.id)
                        .map_or(0, |saved| saved.revision),
                    ..Default::default()
                };
                if save(state, group, vec![(role.row.id, relation)])
                    .await
                    .is_err()
                {
                    send_error(state, session, HELPER_OPE, ERROR_UNKNOWN);
                    return;
                }
                state.adventure_groups.group_of.remove(&role.row.id);
            } else {
                send_error(state, session, HELPER_OPE, ERROR_NO_APPLICATION);
                return;
            }
            state.send_game(
                session,
                HELPER_OPE,
                &msg::HelperAdventureGroupApplyerOpeRes {
                    result: 0,
                    op: req.op,
                    target_playerid: req.target_playerid,
                    adventure_group_id: req.adventure_group_id,
                    ..Default::default()
                },
            );
        }
        op if op == msg::OpeType::OpeHelperApply as i32 => {
            let Some(group) = state
                .adventure_groups
                .groups
                .get(&req.adventure_group_id)
                .cloned()
            else {
                send_error(state, session, HELPER_OPE, ERROR_NO_GROUP);
                return;
            };
            if group.status != 1 {
                send_error(state, session, HELPER_OPE, ERROR_NOT_HELPER);
                return;
            }
            if group.recruit_until != 0 && group.recruit_until < crate::now_secs() as i64 {
                send_error(state, session, HELPER_OPE, ERROR_RECRUIT_EXPIRED);
                return;
            }
            if state.adventure_groups.group_of.contains_key(&role.row.id) {
                send_error(state, session, HELPER_OPE, ERROR_JOINED);
                return;
            }
            if group.applicants.contains_key(&role.row.id) {
                send_error(state, session, HELPER_OPE, ERROR_APPLIED);
                return;
            }
            if application_count(state, role.row.id, true) as i64
                >= param(state.world_data.data(), "AdventureGroupApplyHelperLimit", 5)
            {
                send_error(state, session, HELPER_OPE, ERROR_APPLY_LIMIT);
                return;
            }
            if group.applicants.len() as i64
                >= param(
                    state.world_data.data(),
                    "AdventureGroupNormalApplyLimit",
                    20,
                )
            {
                send_error(state, session, HELPER_OPE, ERROR_ACCEPT_LIMIT);
                return;
            }
            if group.members.len() >= member_limit(state.world_data.data()) {
                send_error(state, session, HELPER_OPE, ERROR_HELPER_LIMIT);
                return;
            }
            if group.auto_agree_helper {
                if let Err(error) = admit(state, group, &role).await {
                    tracing::warn!(%error, "adventure helper auto accept failed");
                    send_error(state, session, HELPER_OPE, ERROR_UNKNOWN);
                    return;
                }
                state.send_game(
                    session,
                    HELPER_OPE,
                    &msg::HelperAdventureGroupApplyerOpeRes {
                        result: 0,
                        op: req.op,
                        target_playerid: req.target_playerid,
                        adventure_group_id: req.adventure_group_id,
                        ..Default::default()
                    },
                );
                return;
            }
            let mut group = group;
            group.applicants.insert(
                role.row.id,
                Applicant {
                    role: role.row.id,
                    name: role.row.name.clone(),
                    applied: crate::now_secs() as i64,
                },
            );
            let mut relation = state
                .adventure_groups
                .relations
                .get(&role.row.id)
                .cloned()
                .unwrap_or_default();
            relation.revision = state
                .social_role_states
                .get(&role.row.id)
                .map(|saved| saved.revision)
                .unwrap_or(0);
            if save(state, group, vec![(role.row.id, relation)])
                .await
                .is_err()
            {
                send_error(state, session, HELPER_OPE, ERROR_UNKNOWN);
                return;
            }
            state.send_game(
                session,
                HELPER_OPE,
                &msg::HelperAdventureGroupApplyerOpeRes {
                    result: 0,
                    op: req.op,
                    target_playerid: req.target_playerid,
                    adventure_group_id: req.adventure_group_id,
                    ..Default::default()
                },
            );
        }
        op if op == msg::OpeType::OpeAgree as i32
            || op == msg::OpeType::OpeReject as i32
            || op == msg::OpeType::OpeKick as i32 =>
        {
            let Some(id) = state.adventure_groups.group_of.get(&role.row.id).copied() else {
                send_error(state, session, HELPER_OPE, ERROR_NOT_IN_GROUP);
                return;
            };
            let Some(group) = state.adventure_groups.groups.get(&id).cloned() else {
                return;
            };
            if group.owner != role.row.id {
                send_error(state, session, HELPER_OPE, ERROR_PERMISSION);
                return;
            }
            if group.status == 3 {
                send_error(state, session, HELPER_OPE, ERROR_NOT_HELPER);
                return;
            }
            let mut group = group;
            if req.op == msg::OpeType::OpeKick as i32 {
                if req.target_playerid == role.row.id
                    || !group.members.contains_key(&req.target_playerid)
                {
                    send_error(state, session, HELPER_OPE, ERROR_PARAMETER);
                    return;
                }
                if let Some(member) = group.members.remove(&req.target_playerid) {
                    add_event(
                        &mut group,
                        msg::AdventureGroupEventType::EventTypeKick,
                        req.target_playerid,
                        role.row.id,
                        member.name,
                    );
                    let relation = Relation {
                        group_id: 0,
                        revision: state
                            .social_role_states
                            .get(&req.target_playerid)
                            .map(|saved| saved.revision)
                            .unwrap_or(0),
                        ..Default::default()
                    };
                    if save(state, group, vec![(req.target_playerid, relation)])
                        .await
                        .is_err()
                    {
                        send_error(state, session, HELPER_OPE, ERROR_UNKNOWN);
                        return;
                    }
                    state.adventure_groups.group_of.remove(&req.target_playerid);
                }
            } else if let Some(applicant) = group.applicants.remove(&req.target_playerid) {
                if req.op == msg::OpeType::OpeAgree as i32 {
                    if state
                        .adventure_groups
                        .group_of
                        .contains_key(&req.target_playerid)
                        || group.members.len() >= member_limit(state.world_data.data())
                    {
                        send_error(
                            state,
                            session,
                            HELPER_OPE,
                            if state
                                .adventure_groups
                                .group_of
                                .contains_key(&req.target_playerid)
                            {
                                ERROR_IN_GROUP
                            } else {
                                ERROR_HELPER_LIMIT
                            },
                        );
                        return;
                    }
                    group.members.insert(
                        req.target_playerid,
                        Member {
                            role: req.target_playerid,
                            name: applicant.name,
                            joined: crate::now_secs() as i64,
                            ..Default::default()
                        },
                    );
                    let relation = relation_for(
                        &group,
                        state
                            .social_role_states
                            .get(&req.target_playerid)
                            .map(|saved| saved.revision)
                            .unwrap_or(0),
                    );
                    if save(state, group, vec![(req.target_playerid, relation)])
                        .await
                        .is_err()
                    {
                        send_error(state, session, HELPER_OPE, ERROR_UNKNOWN);
                        return;
                    }
                    state
                        .adventure_groups
                        .group_of
                        .insert(req.target_playerid, id);
                } else {
                    let relation = state
                        .adventure_groups
                        .relations
                        .get(&req.target_playerid)
                        .cloned()
                        .unwrap_or_default();
                    if save(state, group, vec![(req.target_playerid, relation)])
                        .await
                        .is_err()
                    {
                        send_error(state, session, HELPER_OPE, ERROR_UNKNOWN);
                        return;
                    }
                }
            } else {
                send_error(state, session, HELPER_OPE, ERROR_NO_APPLICATION);
                return;
            }
            state.send_game(
                session,
                HELPER_OPE,
                &msg::HelperAdventureGroupApplyerOpeRes {
                    result: 0,
                    op: req.op,
                    target_playerid: req.target_playerid,
                    adventure_group_id: id,
                    ..Default::default()
                },
            );
        }
        _ => send_error(state, session, HELPER_OPE, ERROR_PARAMETER),
    }
}

async fn normal_ope(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::NormalAdventureGroupOpeReq::decode(body) else {
        send_error(state, session, NORMAL_OPE, ERROR_PARAMETER);
        return;
    };
    let Some(role) = current_role(state, session).cloned() else {
        return;
    };
    let data = req.opedata.unwrap_or_default();
    let group = match data.adventure_id {
        id if id > 0 => state.adventure_groups.groups.get(&id).cloned(),
        _ => state
            .adventure_groups
            .group_of
            .get(&role.row.id)
            .and_then(|id| state.adventure_groups.groups.get(id))
            .cloned(),
    };
    let code = match req.tp {
        tp if tp == msg::OpeType::OpeApply as i32 => {
            if data.invite_token != 0 {
                return accept_invite(state, session, req.tp, data).await;
            }
            let Some(mut group) = group else {
                send_error(state, session, NORMAL_OPE, ERROR_NO_GROUP);
                return;
            };
            if state
                .adventure_groups
                .relations
                .get(&role.row.id)
                .is_some_and(|relation| relation.lock_apply > crate::now_secs() as i64)
            {
                send_error(state, session, NORMAL_OPE, ERROR_COOLDOWN);
                return;
            }
            if state.adventure_groups.group_of.contains_key(&role.row.id) {
                send_error(state, session, NORMAL_OPE, ERROR_JOINED);
                return;
            }
            if group.status != 3 {
                send_error(state, session, NORMAL_OPE, ERROR_NO_GROUP);
                return;
            }
            if group.applicants.contains_key(&role.row.id) {
                send_error(state, session, NORMAL_OPE, ERROR_APPLIED);
                return;
            }
            if group.members.len() >= member_limit(state.world_data.data()) {
                send_error(state, session, NORMAL_OPE, ERROR_FULL);
                return;
            }
            if application_count(state, role.row.id, false) as i64
                >= param(
                    state.world_data.data(),
                    "AdventureGroupApplyNormalLimit",
                    10,
                )
            {
                send_error(state, session, NORMAL_OPE, ERROR_APPLY_LIMIT);
                return;
            }
            if group.applicants.len() as i64
                >= param(
                    state.world_data.data(),
                    "AdventureGroupNormalApplyLimit",
                    20,
                )
            {
                send_error(state, session, NORMAL_OPE, ERROR_ACCEPT_LIMIT);
                return;
            }
            if group.auto_agree_apply {
                if let Err(error) = admit(state, group, &role).await {
                    tracing::warn!(%error, "adventure auto accept failed");
                    send_error(state, session, NORMAL_OPE, ERROR_UNKNOWN);
                    return;
                }
            } else {
                group.applicants.insert(
                    role.row.id,
                    Applicant {
                        role: role.row.id,
                        name: role.row.name.clone(),
                        applied: crate::now_secs() as i64,
                    },
                );
                let relation = relation_saved(state, role.row.id);
                if save(state, group, vec![(role.row.id, relation)])
                    .await
                    .is_err()
                {
                    send_error(state, session, NORMAL_OPE, ERROR_UNKNOWN);
                    return;
                }
                change(
                    state,
                    data.adventure_id,
                    msg::ChangeType::ChangeApplyAdd,
                    role.row.id,
                );
            }
            0
        }
        tp if tp == msg::OpeType::OpeCancelApply as i32 => {
            let Some(mut group) = group else {
                send_error(state, session, NORMAL_OPE, ERROR_NO_GROUP);
                return;
            };
            if group.applicants.remove(&role.row.id).is_none() {
                send_error(state, session, NORMAL_OPE, ERROR_NO_APPLICATION);
                return;
            }
            let relation = relation_saved(state, role.row.id);
            if save(state, group, vec![(role.row.id, relation)])
                .await
                .is_err()
            {
                send_error(state, session, NORMAL_OPE, ERROR_UNKNOWN);
                return;
            }
            change(
                state,
                data.adventure_id,
                msg::ChangeType::ChangeApplyDel,
                role.row.id,
            );
            0
        }
        tp if tp == msg::OpeType::OpeLeave as i32 => {
            let Some(mut group) = group else {
                send_error(state, session, NORMAL_OPE, ERROR_NOT_IN_GROUP);
                return;
            };
            if !group.members.contains_key(&role.row.id) {
                send_error(state, session, NORMAL_OPE, ERROR_NOT_IN_GROUP);
                return;
            }
            if group.owner == role.row.id && group.members.len() > 1 {
                send_error(state, session, NORMAL_OPE, ERROR_PERMISSION);
                return;
            }
            if group.status == 3
                && state
                    .adventure_groups
                    .relations
                    .get(&role.row.id)
                    .is_some_and(|relation| relation.lock_apply > crate::now_secs() as i64)
            {
                send_error(state, session, NORMAL_OPE, ERROR_COOLDOWN);
                return;
            }
            group.members.remove(&role.row.id);
            add_event(
                &mut group,
                msg::AdventureGroupEventType::EventTypeLeave,
                role.row.id,
                0,
                role.row.name.clone(),
            );
            let mut relation = Relation {
                group_id: if group.members.is_empty() {
                    0
                } else {
                    group.id
                },
                revision: state
                    .social_role_states
                    .get(&role.row.id)
                    .map(|saved| saved.revision)
                    .unwrap_or(0),
                ..Default::default()
            };
            if group.status == 3 {
                relation.lock_apply = crate::now_secs() as i64
                    + param(state.world_data.data(), "AdventureGroupLeavePunish", 1800);
            }
            if group.members.is_empty() {
                let cleared = std::iter::once(role.row.id)
                    .map(|id| {
                        (
                            id,
                            state
                                .social_role_states
                                .get(&id)
                                .map_or(0, |saved| saved.revision),
                            Vec::new(),
                        )
                    })
                    .collect();
                if state
                    .social_store
                    .delete_group(group.id, group.revision, cleared)
                    .await
                    .is_err()
                {
                    send_error(state, session, NORMAL_OPE, ERROR_UNKNOWN);
                    return;
                }
                state.adventure_groups.groups.remove(&group.id);
            } else if save(state, group, vec![(role.row.id, relation.clone())])
                .await
                .is_err()
            {
                send_error(state, session, NORMAL_OPE, ERROR_UNKNOWN);
                return;
            }
            state.adventure_groups.group_of.remove(&role.row.id);
            state
                .adventure_groups
                .relations
                .insert(role.row.id, relation);
            0
        }
        tp if tp == msg::OpeType::OpeAgreeApply as i32 || tp == msg::OpeType::OpeKick as i32 => {
            let Some(mut group) = group else {
                send_error(state, session, NORMAL_OPE, ERROR_NO_GROUP);
                return;
            };
            if group.owner != role.row.id {
                send_error(state, session, NORMAL_OPE, ERROR_PERMISSION);
                return;
            }
            if req.tp == msg::OpeType::OpeKick as i32
                && (data.invited_player_id == role.row.id
                    || !group.members.contains_key(&data.invited_player_id))
            {
                send_error(state, session, NORMAL_OPE, ERROR_PARAMETER);
                return;
            }
            if let Some(applicant) = group.applicants.remove(&data.invited_player_id) {
                let target_group = state
                    .adventure_groups
                    .group_of
                    .get(&data.invited_player_id)
                    .copied();
                if req.tp == msg::OpeType::OpeAgreeApply as i32 {
                    if target_group.is_some()
                        || group.members.len() >= member_limit(state.world_data.data())
                    {
                        group.applicants.insert(data.invited_player_id, applicant);
                        send_error(
                            state,
                            session,
                            NORMAL_OPE,
                            if target_group.is_some() {
                                ERROR_IN_GROUP
                            } else {
                                ERROR_FULL
                            },
                        );
                        return;
                    }
                    group.members.insert(
                        data.invited_player_id,
                        Member {
                            role: data.invited_player_id,
                            name: applicant.name,
                            joined: crate::now_secs() as i64,
                            ..Default::default()
                        },
                    );
                    let relation = relation_for(
                        &group,
                        state
                            .social_role_states
                            .get(&data.invited_player_id)
                            .map(|saved| saved.revision)
                            .unwrap_or(0),
                    );
                    let group_id = group.id;
                    if save(state, group, vec![(data.invited_player_id, relation)])
                        .await
                        .is_err()
                    {
                        send_error(state, session, NORMAL_OPE, ERROR_UNKNOWN);
                        return;
                    }
                    state
                        .adventure_groups
                        .group_of
                        .insert(data.invited_player_id, group_id);
                } else {
                    let relation = state
                        .adventure_groups
                        .relations
                        .get(&data.invited_player_id)
                        .cloned()
                        .unwrap_or_default();
                    if save(state, group, vec![(data.invited_player_id, relation)])
                        .await
                        .is_err()
                    {
                        send_error(state, session, NORMAL_OPE, ERROR_UNKNOWN);
                        return;
                    }
                }
                0
            } else if req.tp == msg::OpeType::OpeKick as i32 {
                let Some(member) = group.members.remove(&data.invited_player_id) else {
                    send_error(state, session, NORMAL_OPE, ERROR_PARAMETER);
                    return;
                };
                add_event(
                    &mut group,
                    msg::AdventureGroupEventType::EventTypeKick,
                    data.invited_player_id,
                    role.row.id,
                    member.name,
                );
                let relation = Relation {
                    group_id: 0,
                    revision: state
                        .social_role_states
                        .get(&data.invited_player_id)
                        .map_or(0, |saved| saved.revision),
                    ..Default::default()
                };
                if save(state, group, vec![(data.invited_player_id, relation)])
                    .await
                    .is_err()
                {
                    send_error(state, session, NORMAL_OPE, ERROR_UNKNOWN);
                    return;
                }
                state
                    .adventure_groups
                    .group_of
                    .remove(&data.invited_player_id);
                0
            } else {
                send_error(state, session, NORMAL_OPE, ERROR_NO_APPLICATION);
                return;
            }
        }
        tp if tp == msg::OpeType::OpeChangeOwner as i32 => {
            let Some(mut group) = group else {
                send_error(state, session, NORMAL_OPE, ERROR_NO_GROUP);
                return;
            };
            if group.owner != role.row.id
                || group.status != 3
                || !group.members.contains_key(&data.invited_player_id)
                || data.invited_player_id == role.row.id
            {
                send_error(state, session, NORMAL_OPE, ERROR_PERMISSION);
                return;
            }
            if group.change_owner_time
                + param(
                    state.world_data.data(),
                    "AdventureGroupChangeOwnerCD",
                    86400,
                )
                > crate::now_secs() as i64
            {
                send_error(state, session, NORMAL_OPE, ERROR_OWNER_COOLDOWN);
                return;
            }
            group.owner = data.invited_player_id;
            group.change_owner_time = crate::now_secs() as i64;
            let _ = save(state, group, Vec::new()).await;
            0
        }
        tp if tp == msg::OpeType::OpeEditNickName as i32 => {
            let Some(mut group) = group else {
                send_error(state, session, NORMAL_OPE, ERROR_NO_GROUP);
                return;
            };
            if data.nickname.chars().count() as i64
                > param(state.world_data.data(), "AdventureGroupNickNameLength", 4)
            {
                send_error(state, session, NORMAL_OPE, ERROR_PARAMETER);
                return;
            }
            if let Some(member) = group.members.get_mut(&role.row.id) {
                member.nickname = data.nickname.clone();
            }
            let _ = save(state, group, Vec::new()).await;
            0
        }
        tp if tp == msg::OpeType::OpeInvite as i32 => {
            if !state.adventure_groups.group_of.contains_key(&role.row.id) {
                send_error(state, session, NORMAL_OPE, ERROR_NOT_IN_GROUP);
                return;
            }
            let Some(group) = group else {
                send_error(state, session, NORMAL_OPE, ERROR_NO_GROUP);
                return;
            };
            if group.status != 3 || data.invited_player_id == role.row.id {
                send_error(state, session, NORMAL_OPE, ERROR_PARAMETER);
                return;
            }
            if state
                .adventure_groups
                .group_of
                .contains_key(&data.invited_player_id)
            {
                send_error(state, session, NORMAL_OPE, ERROR_IN_GROUP);
                return;
            }
            if group.members.len() >= member_limit(state.world_data.data()) {
                send_error(state, session, NORMAL_OPE, ERROR_FULL);
                return;
            }
            let target = data.invited_player_id;
            if !state
                .roles
                .db()
                .read(move |conn| {
                    Ok(conn
                        .query_row("SELECT 1 FROM role WHERE id = ?1", [target], |_| Ok(()))
                        .map(|_| true)?)
                })
                .await
                .unwrap_or(false)
            {
                send_error(state, session, NORMAL_OPE, ERROR_PARAMETER);
                return;
            }
            if !ro3_db::social::FriendStore::new(Arc::clone(state.roles.db()))
                .are_friends(role.row.id, data.invited_player_id)
                .await
                .unwrap_or(false)
            {
                send_error(state, session, NORMAL_OPE, ERROR_FRIENDS_ONLY);
                return;
            }
            let token = state.adventure_groups.token();
            state.adventure_groups.invites.insert(
                token,
                Invite {
                    group: group.id,
                    inviter: role.row.id,
                    invitee: data.invited_player_id,
                    expires: crate::now_secs() as i64 + 300,
                },
            );
            let mut data = data;
            data.inviter = role.row.id;
            state.send_game(
                session,
                NORMAL_OPE,
                &msg::NormalAdventureGroupOpeRes {
                    result: 0,
                    tp: req.tp,
                    opedata: Some(msg::NormalOpeData {
                        invite_token: token,
                        ..data
                    }),
                    ..Default::default()
                },
            );
            return;
        }
        tp if tp == msg::OpeType::OpeTakenLevelUpReward as i32 => {
            let Some(group) = group else {
                send_error(state, session, NORMAL_OPE, ERROR_NO_GROUP);
                return;
            };
            return claim_level_reward(state, session, group, data.level_reward).await;
        }
        tp if tp == msg::OpeType::OpeChangeRecruit as i32 => {
            let Some(mut group) = group else {
                send_error(state, session, NORMAL_OPE, ERROR_NO_GROUP);
                return;
            };
            if group.owner != role.row.id || group.status != 3 {
                send_error(state, session, NORMAL_OPE, ERROR_PERMISSION);
                return;
            }
            group.recruit_until = if data.is_recruit {
                crate::now_secs() as i64
            } else {
                0
            };
            if save(state, group, Vec::new()).await.is_err() {
                send_error(state, session, NORMAL_OPE, ERROR_UNKNOWN);
                return;
            }
            0
        }
        _ => ERROR_PARAMETER,
    };
    state.send_game(
        session,
        NORMAL_OPE,
        &msg::NormalAdventureGroupOpeRes {
            result: code,
            tp: req.tp,
            opedata: Some(data),
            ..Default::default()
        },
    );
}

async fn accept_invite(state: &mut LoopState, session: u64, tp: i32, data: msg::NormalOpeData) {
    let Some(role) = current_role(state, session).cloned() else {
        return;
    };
    let Some(invite) = state
        .adventure_groups
        .invites
        .get(&data.invite_token)
        .cloned()
    else {
        send_error(state, session, NORMAL_OPE, ERROR_NO_INVITE);
        return;
    };
    if invite.invitee != role.row.id || invite.inviter != data.inviter {
        send_error(state, session, NORMAL_OPE, ERROR_NO_INVITE);
        return;
    }
    if invite.expires < crate::now_secs() as i64 {
        state.adventure_groups.invites.remove(&data.invite_token);
        send_error(state, session, NORMAL_OPE, ERROR_INVITE_EXPIRED);
        return;
    }
    let Some(group) = state.adventure_groups.groups.get(&invite.group).cloned() else {
        send_error(state, session, NORMAL_OPE, ERROR_NO_GROUP);
        return;
    };
    if group.status != 3 {
        send_error(state, session, NORMAL_OPE, ERROR_NO_GROUP);
        return;
    }
    if state.adventure_groups.group_of.contains_key(&role.row.id) {
        send_error(state, session, NORMAL_OPE, ERROR_JOINED);
        return;
    }
    if group.members.len() >= member_limit(state.world_data.data()) {
        send_error(state, session, NORMAL_OPE, ERROR_FULL);
        return;
    }
    state.adventure_groups.invites.remove(&data.invite_token);
    if let Err(error) = admit(state, group, &role).await {
        tracing::warn!(%error, "adventure invite accept failed");
        send_error(state, session, NORMAL_OPE, ERROR_UNKNOWN);
        return;
    }
    let mut data = data;
    data.adventure_id = invite.group;
    state.send_game(
        session,
        NORMAL_OPE,
        &msg::NormalAdventureGroupOpeRes {
            result: 0,
            tp,
            opedata: Some(data),
            ..Default::default()
        },
    );
}

async fn claim_level_reward(state: &mut LoopState, session: u64, mut group: Group, level: i32) {
    let Some(role) = current_role(state, session).cloned() else {
        return;
    };
    let Some(row) = state
        .world_data
        .data()
        .row("AdventureGroupLevelAwardConfig", i64::from(level))
    else {
        send_error(state, session, NORMAL_OPE, ERROR_PARAMETER);
        return;
    };
    if group.status != 3 {
        send_error(state, session, NORMAL_OPE, ERROR_NOT_IN_GROUP);
        return;
    }
    if group.level < level {
        send_error(state, session, NORMAL_OPE, ERROR_LEVEL);
        return;
    }
    let mut saved = relation_saved(state, role.row.id);
    saved.revision = state
        .social_role_states
        .get(&role.row.id)
        .map_or(0, |state| state.revision);
    if saved.taken_rewards.contains(&level) {
        send_error(state, session, NORMAL_OPE, ERROR_CLAIMED);
        return;
    }
    let open_day = i32::try_from(ro3_data::GameData::server_day(
        state.config.server_open_time_secs,
        crate::now_secs(),
    ))
    .unwrap_or(i32::MAX);
    let award_id = ro3_data::int(row, "_iLevelAward");
    if award_id <= 0 {
        send_error(state, session, NORMAL_OPE, ERROR_UNKNOWN);
        return;
    }
    let plan = match crate::awards::resolve_award(
        state.world_data.data(),
        award_id,
        role.row.level,
        role.row.career,
        open_day,
        &mut rand::thread_rng(),
    ) {
        Ok(plan) => plan,
        Err(error) => {
            tracing::warn!(level, award_id, ?error, "adventure level reward unresolved");
            send_error(state, session, NORMAL_OPE, ERROR_UNKNOWN);
            return;
        }
    };
    if plan
        .grants
        .iter()
        .any(|grant| grant.bind != 0 || grant.entry == 100)
    {
        send_error(state, session, NORMAL_OPE, ERROR_UNKNOWN);
        return;
    }
    let mut relation = saved.clone();
    relation.group_id = group.id;
    relation.status = group.status;
    relation.owner = group.owner;
    relation.level = group.level;
    relation.taken_rewards.push(level);
    relation.revision += 1;
    let receipt =
        crate::tavern::receipt_for(&role, "level-reward", saved.revision, relation.revision);
    let rewards = match crate::reward_items::reward_items(
        state.world_data.data(),
        &plan
            .grants
            .iter()
            .map(|grant| (grant.entry, grant.count))
            .collect::<Vec<_>>(),
    ) {
        Ok(rewards) => rewards,
        Err(error) => {
            tracing::warn!(
                level,
                ?error,
                "adventure level reward cannot be materialized"
            );
            send_error(state, session, NORMAL_OPE, ERROR_UNKNOWN);
            return;
        }
    };
    if let Err(error) = state
        .social_store
        .claim_group_reward(
            role.row.id,
            saved.revision,
            relation.encode(),
            rewards,
            receipt,
        )
        .await
    {
        tracing::warn!(%error, "adventure level reward commit failed");
        send_error(state, session, NORMAL_OPE, ERROR_UNKNOWN);
        return;
    }
    let previous = state
        .social_role_states
        .get(&role.row.id)
        .cloned()
        .unwrap_or_default();
    state.social_role_states.insert(
        role.row.id,
        ro3_db::social_growth::SocialRoleState {
            revision: relation.revision,
            tavern: previous.tavern,
            adventure_group: relation.encode(),
        },
    );
    state
        .adventure_groups
        .relations
        .insert(role.row.id, relation);
    group.taken_rewards.push(level);
    if let Some(live) = state
        .sessions
        .get_mut(&session)
        .and_then(|live| live.role.as_mut())
    {
        live.items = state
            .roles
            .load_items(role.row.id)
            .await
            .unwrap_or_else(|_| live.items.clone());
    }
    state.send_game(
        session,
        NORMAL_OPE,
        &msg::NormalAdventureGroupOpeRes {
            result: 0,
            tp: msg::OpeType::OpeTakenLevelUpReward as i32,
            opedata: Some(msg::NormalOpeData {
                level_reward: level,
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    sync(state, session, Some(&group));
}

pub(crate) async fn task_delivered(
    state: &mut LoopState,
    role_id: i64,
    task_type: i32,
    grants: &[(i32, i64)],
) {
    if task_type != 23 {
        return;
    }
    let amount = grants
        .iter()
        .filter(|(entry, _)| *entry == BOND_POINTS)
        .map(|(_, count)| *count)
        .sum();
    let Some(group_id) = state.adventure_groups.group_of.get(&role_id).copied() else {
        return;
    };
    if let Err(error) = add_exp(state, group_id, amount).await {
        tracing::warn!(%error, role_id, "adventure quest experience commit failed");
    }
}

pub(crate) async fn tick(state: &mut LoopState) {
    let now = crate::now_secs() as i64;
    let online: std::collections::HashSet<_> = state
        .sessions
        .values()
        .filter_map(|live| live.role.as_ref())
        .map(|role| role.row.id)
        .collect();
    for group in state.adventure_groups.groups.values_mut() {
        for (id, member) in &mut group.members {
            member.offline_since = if online.contains(id) {
                0
            } else if member.offline_since == 0 {
                now
            } else {
                member.offline_since
            };
        }
    }
    state
        .adventure_groups
        .invites
        .retain(|_, invite| invite.expires >= now);
    state
        .adventure_groups
        .rallies
        .retain(|_, rally| rally.expires >= now);
    let expired: Vec<_> = state
        .adventure_groups
        .groups
        .iter()
        .filter(|(_, group)| {
            group.status == 1 && group.recruit_until != 0 && group.recruit_until < now
        })
        .map(|(id, _)| *id)
        .collect();
    for id in expired {
        let Some(group) = state.adventure_groups.groups.get(&id).cloned() else {
            continue;
        };
        let mut updates = Vec::new();
        for member in group.members.keys() {
            let expected = state
                .social_role_states
                .get(member)
                .map_or(0, |saved| saved.revision);
            updates.push((*member, expected, Vec::new()));
        }
        if state
            .social_store
            .delete_group(id, group.revision, updates)
            .await
            .is_ok()
        {
            state.adventure_groups.groups.remove(&id);
            for member in group.members.keys() {
                state.adventure_groups.group_of.remove(member);
                state.adventure_groups.relations.remove(member);
            }
        }
    }
}

async fn edit(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::AdventureGroupEditReq::decode(body) else {
        send_error(state, session, EDIT, ERROR_PARAMETER);
        return;
    };
    let Some(role) = current_role(state, session).cloned() else {
        return;
    };
    let Some(id) = state.adventure_groups.group_of.get(&role.row.id).copied() else {
        send_error(state, session, EDIT, ERROR_NOT_IN_GROUP);
        return;
    };
    let Some(mut group) = state.adventure_groups.groups.get(&id).cloned() else {
        return;
    };
    if group.owner != role.row.id && req.tp != msg::EditType::EditCanSeeAnnounce as i32 {
        send_error(state, session, EDIT, ERROR_PERMISSION);
        return;
    }
    if let Some(data) = &req.data {
        match req.tp {
            tp if tp == msg::EditType::EditName as i32 => {
                let code = name_valid(state, &data.name);
                if code != 0 {
                    send_error(state, session, EDIT, code);
                    return;
                }
                group.name = data.name.clone();
            }
            tp if tp == msg::EditType::EditAnnounce as i32 => {
                group.announce = data.announce.clone()
            }
            tp if tp == msg::EditType::EditLabel as i32 => group.labels = data.label.clone(),
            tp if tp == msg::EditType::EditBackground as i32 => group.background = data.background,
            tp if tp == msg::EditType::EditAutoAcceptApply as i32 => {
                group.auto_agree_apply = data.auto_accept_apply
            }
            tp if tp == msg::EditType::EditAutoCreateHelper as i32 => {
                group.auto_agree_helper = data.auto_create_helper
            }
            tp if tp == msg::EditType::EditCanSeeAnnounce as i32 => {
                group.can_see_announce = data.can_see_announce
            }
            _ => {}
        }
    }
    if save(state, group, Vec::new()).await.is_err() {
        send_error(state, session, EDIT, ERROR_UNKNOWN);
        return;
    }
    state.send_game(
        session,
        EDIT,
        &msg::AdventureGroupEditRes {
            result: 0,
            tp: req.tp as i64,
            data: req.data,
            ..Default::default()
        },
    );
}

async fn read(state: &LoopState, session: u64, msg_id: u32) {
    let Some(role) = current_role(state, session).cloned() else {
        return;
    };
    let Some(id) = state.adventure_groups.group_of.get(&role.row.id).copied() else {
        send_error(state, session, msg_id, ERROR_NOT_IN_GROUP);
        return;
    };
    let _ = match msg_id {
        MEMBER_DATA => state.send_game(
            session,
            msg_id,
            &msg::PullNormalAdventureGroupMemberRes {
                member_data: state
                    .adventure_groups
                    .data(id)
                    .map(|data| data.member_data)
                    .unwrap_or_default(),
            },
        ),
        FULL_DATA => {
            sync(state, session, state.adventure_groups.groups.get(&id));
            false
        }
        DETAIL => state.send_game(
            session,
            msg_id,
            &msg::GetAdventureGroupDetailDataRes {
                result: 0,
                data: state.adventure_groups.data(id),
            },
        ),
        _ => false,
    };
}

async fn select_sapling(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::SelectSaplingReq::decode(body) else {
        send_error(state, session, SELECT_SAPLING, ERROR_PARAMETER);
        return;
    };
    let Some(role) = current_role(state, session).cloned() else {
        return;
    };
    let ritual = ritual_here(state, &role);
    if let Some(ritual) = &ritual {
        let Some(group) = state.adventure_groups.groups.get(&ritual.group).cloned() else {
            send_error(state, session, SELECT_SAPLING, ERROR_NO_GROUP);
            return;
        };
        let code = if group.owner != role.row.id {
            ERROR_PERMISSION
        } else if ritual.step != 0 || group.sapling_id != 0 {
            ERROR_SAPLING_TAKEN
        } else if !SAPLING_NPCS.contains(&req.sapling_id) {
            ERROR_PARAMETER
        } else {
            0
        };
        if code != 0 {
            send_error(state, session, SELECT_SAPLING, code);
            return;
        }
        let mut group = group;
        group.sapling_id = req.sapling_id;
        if save(state, group, Vec::new()).await.is_err() {
            send_error(state, session, SELECT_SAPLING, ERROR_UNKNOWN);
            return;
        }
        if let Some(ritual) = state.adventure_groups.rituals.get_mut(&ritual.group) {
            ritual.step = 1;
        }
        for session in state.sessions.keys().copied().collect::<Vec<_>>() {
            if state
                .sessions
                .get(&session)
                .and_then(|live| live.role.as_ref())
                .is_some_and(|role| next_member(state, role.row.id, ritual.group))
            {
                start_ritual_task(state, session, 2000501, 10, 2000502, false).await;
            }
        }
        state.send_game(
            session,
            SELECT_SAPLING,
            &msg::SelectSaplingRes {
                result: 0,
                sapling_id: req.sapling_id,
            },
        );
        return;
    }
    let Some(id) = state.adventure_groups.group_of.get(&role.row.id).copied() else {
        send_error(state, session, SELECT_SAPLING, ERROR_NOT_IN_GROUP);
        return;
    };
    let Some(mut group) = state.adventure_groups.groups.get(&id).cloned() else {
        return;
    };
    if group.status != 3 || group.owner != role.row.id {
        send_error(state, session, SELECT_SAPLING, ERROR_PERMISSION);
        return;
    }
    if !SAPLING_NPCS.contains(&req.sapling_id) {
        send_error(state, session, SELECT_SAPLING, ERROR_PARAMETER);
        return;
    }
    if group.sapling_id != 0 && group.sapling_id != req.sapling_id {
        send_error(state, session, SELECT_SAPLING, ERROR_SAPLING_TAKEN);
        return;
    }
    group.sapling_id = req.sapling_id;
    if save(state, group, Vec::new()).await.is_err() {
        send_error(state, session, SELECT_SAPLING, ERROR_UNKNOWN);
        return;
    }
    state.send_game(
        session,
        SELECT_SAPLING,
        &msg::SelectSaplingRes {
            result: 0,
            sapling_id: req.sapling_id,
        },
    );
}

fn next_member(state: &LoopState, role: i64, group: i64) -> bool {
    state.adventure_groups.group_of.get(&role) == Some(&group)
}

async fn start_ritual_task(
    state: &mut LoopState,
    session: u64,
    task_id: i64,
    target: i64,
    next: i64,
    complete: bool,
) {
    let Some((mut book, raw)) = state.task_entry(session) else {
        return;
    };
    if let Some(info) = book.infos.get_mut(&task_id) {
        info.status = crate::tasks::TASK_RUNNING;
        let targets = info.complete_num.len().max(1);
        info.complete_num = vec![if complete { target } else { 0 }; targets];
    } else {
        book.infos.insert(
            task_id,
            ro3_proto::romsg::TaskInfo {
                task_id,
                status: crate::tasks::TASK_RUNNING,
                complete_num: vec![if complete { target } else { 0 }],
                start_time: crate::now_secs() as i64,
                ..Default::default()
            },
        );
    }
    if next != 0 {
        book.infos.remove(&next);
    }
    if let Err(error) = state.commit_task_state(session, book, raw).await {
        tracing::warn!(%error, task_id, "adventure ritual task commit failed");
    }
}

async fn water(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::WateringSaplingReq::decode(body) else {
        send_error(state, session, WATER, ERROR_PARAMETER);
        return;
    };
    let Some(role) = current_role(state, session).cloned() else {
        return;
    };
    let ritual = ritual_here(state, &role);
    if let Some(ritual) = &ritual {
        let Some(mut group) = state.adventure_groups.groups.get(&ritual.group).cloned() else {
            send_error(state, session, WATER, ERROR_NO_GROUP);
            return;
        };
        let code = if ritual.step == 0 {
            if group.owner == role.row.id {
                ERROR_NO_SAPLING_OWNER
            } else {
                ERROR_NO_SAPLING_MEMBER
            }
        } else if req.sapling_id != group.sapling_id {
            ERROR_WRONG_SAPLING
        } else if ritual.step != 1 || ritual.watered.contains(&role.row.id) {
            ERROR_WATERED
        } else {
            0
        };
        if code != 0 {
            send_error(state, session, WATER, code);
            return;
        }
        group.sapling_watering += 1;
        if save(state, group, Vec::new()).await.is_err() {
            send_error(state, session, WATER, ERROR_UNKNOWN);
            return;
        }
        let present = ritual_present(state, ritual);
        if let Some(ritual) = state.adventure_groups.rituals.get_mut(&ritual.group) {
            ritual.watered.insert(role.row.id);
            if !present.is_empty() && present.iter().all(|id| ritual.watered.contains(id)) {
                ritual.step = 2;
            }
        }
        if state
            .adventure_groups
            .rituals
            .get(&ritual.group)
            .is_some_and(|ritual| ritual.step == 2)
        {
            for session in state.sessions.keys().copied().collect::<Vec<_>>() {
                if state
                    .sessions
                    .get(&session)
                    .and_then(|live| live.role.as_ref())
                    .is_some_and(|role| next_member(state, role.row.id, ritual.group))
                {
                    start_ritual_task(state, session, 2000501, 10, 2000502, true).await;
                }
            }
        }
        state.send_game(
            session,
            WATER,
            &msg::WateringSaplingRes {
                result: 0,
                update_base_data: Some(player_info(
                    &state.adventure_groups,
                    role.row.id,
                    &Member {
                        name: role.row.name.clone(),
                        joined: 0,
                        ..Default::default()
                    },
                )),
            },
        );
        return;
    }
    let Some(id) = state.adventure_groups.group_of.get(&role.row.id).copied() else {
        send_error(state, session, WATER, ERROR_NOT_IN_GROUP);
        return;
    };
    let Some(mut group) = state.adventure_groups.groups.get(&id).cloned() else {
        return;
    };
    if group.status != 3 {
        send_error(state, session, WATER, ERROR_NOT_IN_GROUP);
        return;
    }
    if role.scene
        != param(
            state.world_data.data(),
            "AdventureGroupCreateSnaplingSceneId",
            10100,
        )
        || role.instance_id != 0
    {
        send_error(state, session, WATER, ERROR_WRONG_SAPLING);
        return;
    }
    if group.sapling_id == 0 {
        send_error(
            state,
            session,
            WATER,
            if group.owner == role.row.id {
                ERROR_NO_SAPLING_OWNER
            } else {
                ERROR_NO_SAPLING_MEMBER
            },
        );
        return;
    }
    let today = day_start(state.config.utc_offset_seconds);
    let Some(member) = group.members.get_mut(&role.row.id) else {
        send_error(state, session, WATER, ERROR_NOT_IN_GROUP);
        return;
    };
    if member.water_day == today
        && member.watering
            >= param(
                state.world_data.data(),
                "AdventureGroupWaterSaplingLimit",
                1,
            ) as i32
    {
        send_error(state, session, WATER, ERROR_WATERED);
        return;
    }
    if group.sapling_id != req.sapling_id {
        send_error(state, session, WATER, ERROR_WRONG_SAPLING);
        return;
    }
    member.water_day = today;
    member.watering += 1;
    group.sapling_watering += 1;
    group.sapling_upvote += 1;
    let updated = player_info(&state.adventure_groups, role.row.id, member);
    add_event(
        &mut group,
        msg::AdventureGroupEventType::EventTypeWatering,
        role.row.id,
        0,
        role.row.name.clone(),
    );
    if save(state, group, Vec::new()).await.is_err() {
        send_error(state, session, WATER, ERROR_UNKNOWN);
        return;
    }
    state.send_game(
        session,
        WATER,
        &msg::WateringSaplingRes {
            result: 0,
            update_base_data: Some(updated),
        },
    );
}

async fn declare(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::AdventureGroupDeclarationReq::decode(body) else {
        send_error(state, session, DECLARE, ERROR_PARAMETER);
        return;
    };
    let Some(role) = current_role(state, session).cloned() else {
        return;
    };
    let ritual = ritual_here(state, &role);
    if let Some(ritual) = &ritual {
        if !ritual.participants.contains(&role.row.id) || ritual.step != 2 {
            send_error(state, session, DECLARE, ERROR_NO_TASK);
            return;
        }
    }
    let Some(id) = state.adventure_groups.group_of.get(&role.row.id).copied() else {
        send_error(state, session, DECLARE, ERROR_NOT_IN_GROUP);
        return;
    };
    let Some(mut group) = state.adventure_groups.groups.get(&id).cloned() else {
        return;
    };
    let Some(member) = group.members.get_mut(&role.row.id) else {
        return;
    };
    let data = req.declaration_data.clone().unwrap_or_default();
    let code = match data.declaration_type {
        value if value == msg::DeclarationType::TextType as i32 => {
            let length = data.content.chars().count() as i64;
            if !(1..=30).contains(&length) {
                ERROR_DECLARATION
            } else {
                text_valid(state, &data.content, ERROR_DECLARATION, ERROR_BANNED)
            }
        }
        value if value == msg::DeclarationType::VoiceType as i32 => {
            if data.voice.is_empty()
                || data.voice.len() > 102400
                || !(1..=15).contains(&data.voice_duration)
            {
                ERROR_DECLARATION
            } else {
                0
            }
        }
        _ => ERROR_DECLARATION,
    };
    if code != 0 {
        send_error(state, session, DECLARE, code);
        return;
    }
    let declaration = Declaration {
        content: if data.declaration_type == msg::DeclarationType::TextType as i32 {
            data.content
        } else {
            String::new()
        },
        declaration_type: data.declaration_type,
        voice: if data.declaration_type == msg::DeclarationType::VoiceType as i32 {
            data.voice
        } else {
            Vec::new()
        },
        voice_duration: if data.declaration_type == msg::DeclarationType::VoiceType as i32 {
            data.voice_duration
        } else {
            0
        },
    };
    member.declaration = Some(declaration);
    if save(state, group, Vec::new()).await.is_err() {
        send_error(state, session, DECLARE, ERROR_UNKNOWN);
        return;
    }
    state.send_game(
        session,
        DECLARE,
        &msg::AdventureGroupDeclarationRes {
            result: 0,
            declaration_data: req.declaration_data,
        },
    );
    if let Some(ritual) = ritual {
        let present = ritual_present(state, &ritual);
        if let Some(current) = state.adventure_groups.rituals.get_mut(&ritual.group) {
            current.declared.insert(role.row.id);
        }
        start_ritual_task(state, session, 2000502, 10, 0, false).await;
        let done = state
            .adventure_groups
            .rituals
            .get(&ritual.group)
            .is_some_and(|current| {
                !present.is_empty() && present.iter().all(|id| current.declared.contains(id))
            });
        if done {
            for session in state.sessions.keys().copied().collect::<Vec<_>>() {
                if state
                    .sessions
                    .get(&session)
                    .and_then(|live| live.role.as_ref())
                    .is_some_and(|role| next_member(state, role.row.id, ritual.group))
                {
                    start_ritual_task(state, session, 2000502, 10, 0, true).await;
                }
            }
            if let Some(ritual) = state.adventure_groups.rituals.get(&ritual.group).cloned() {
                finish_ritual(state, &ritual).await;
            }
        }
    }
}

async fn convene(state: &mut LoopState, session: u64) {
    let Some(role) = current_role(state, session).cloned() else {
        return;
    };
    let Some(id) = state.adventure_groups.group_of.get(&role.row.id).copied() else {
        send_error(state, session, CONVENE, ERROR_NOT_IN_GROUP);
        return;
    };
    let Some(mut group) = state.adventure_groups.groups.get(&id).cloned() else {
        return;
    };
    if group.status != 3 {
        send_error(state, session, CONVENE, ERROR_NOT_IN_GROUP);
        return;
    }
    if role.dead || role.scene_loading || role.instance_id != 0 {
        send_error(state, session, CONVENE, ERROR_RALLY_BATTLE);
        return;
    }
    let today = day_start(state.config.utc_offset_seconds);
    if group.day_reset < today {
        group.day_reset = today;
        group.convene_use = 0;
    }
    let limit = state
        .world_data
        .data()
        .row("AdventureGroupLevelAwardConfig", i64::from(group.level))
        .map(|row| ro3_data::int(row, "_iConveneNum"))
        .unwrap_or(3) as i32;
    if group.convene_use >= limit {
        send_error(state, session, CONVENE, ERROR_NO_RALLY);
        return;
    }
    if group.last_convene + param(state.world_data.data(), "AdventureGroupConveneCD", 10)
        > crate::now_secs() as i64
    {
        send_error(state, session, CONVENE, ERROR_RALLY_COOLDOWN);
        return;
    }
    if !rally_allowed(state, &role, 0) {
        send_error(state, session, CONVENE, ERROR_RALLY_START_AREA);
        return;
    }
    group.convene_use += 1;
    group.last_convene = crate::now_secs() as i64;
    let used = group.convene_use;
    if save(state, group.clone(), Vec::new()).await.is_err() {
        send_error(state, session, CONVENE, ERROR_UNKNOWN);
        return;
    }
    state.send_game(
        session,
        CONVENE,
        &msg::AdventureGroupConveneRes {
            result: 0,
            use_convene_times: used,
        },
    );
    let token = state.adventure_groups.token();
    state.adventure_groups.rallies.insert(
        token,
        Rally {
            group: id,
            caller: role.row.id,
            scene: role.scene,
            pos: role.pos,
            face: role.face,
            expires: crate::now_secs() as i64
                + param(state.world_data.data(), "AdventureGroupConveneTime", 30),
        },
    );
    let notice = msg::AdventureGroupConveneNtf {
        player_id: role.row.id,
        token,
    };
    for (session_id, live) in state.sessions.iter() {
        if live.role.as_ref().is_some_and(|member| {
            group.members.contains_key(&member.row.id) && member.row.id != role.row.id
        }) {
            state.send_game(*session_id, CONVENE_NOTIFY, &notice);
        }
    }
}

fn rally_allowed(state: &LoopState, role: &RoleInWorld, index: usize) -> bool {
    let row = if role.instance_id != 0 {
        state.world_data.data().row("DungeonConfig", role.scene)
    } else {
        state.world_data.data().row("MapConfig", role.scene)
    };
    row.and_then(|row| row.get("_kAdventureGroupWhitelist"))
        .and_then(|value| value.as_array())
        .and_then(|list| list.get(index))
        .and_then(ro3_data::int_value)
        == Some(1)
}

async fn confirm_convene(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::AdventureGroupConfirmConveneReq::decode(body) else {
        send_error(state, session, CONFIRM_CONVENE, ERROR_PARAMETER);
        return;
    };
    let Some(role) = current_role(state, session).cloned() else {
        return;
    };
    let Some(group_id) = state.adventure_groups.group_of.get(&role.row.id).copied() else {
        send_error(state, session, CONFIRM_CONVENE, ERROR_NOT_IN_GROUP);
        return;
    };
    let Some(rally) = state.adventure_groups.rallies.get(&req.token).cloned() else {
        send_error(state, session, CONFIRM_CONVENE, ERROR_NO_INVITE);
        return;
    };
    let code = if rally.group != group_id {
        ERROR_NO_INVITE
    } else if rally.expires < crate::now_secs() as i64 {
        ERROR_INVITE_EXPIRED
    } else if req.is_agree && (role.dead || role.scene_loading || role.instance_id != 0) {
        ERROR_RALLY_BATTLE
    } else if req.is_agree && !rally_allowed(state, &role, 1) {
        ERROR_RALLY_ACCEPT_AREA
    } else if req.is_agree && rally.caller == role.row.id {
        ERROR_PARAMETER
    } else {
        0
    };
    state.send_game(
        session,
        CONFIRM_CONVENE,
        &msg::AdventureGroupConfirmConveneRes { result: code },
    );
    if code == 0 && req.is_agree {
        let point = ro3_data::MapPoint {
            x: rally.pos[0],
            y: rally.pos[1],
            z: rally.pos[2],
            face: rally.face,
        };
        if rally.scene == role.scene {
            state.teleport_in_map(session, point);
        } else {
            state.cross_map_travel(session, rally.scene, point, 0);
        }
    }
}

impl LoopState {
    pub(crate) async fn tick_adventure_groups(&mut self) {
        tick(self).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::chat_outputs;
    use std::sync::Arc;

    async fn fixture() -> (
        std::path::PathBuf,
        crate::tests::TestRoot,
        LoopState,
        [tokio::sync::mpsc::Receiver<ro3_net::Outbound>; 3],
        [i64; 3],
    ) {
        let (root, roles, _) = crate::tests::checkpoint_fixture();
        let cleanup = crate::tests::TestRoot(root.clone());
        let data = Arc::new(ro3_data::WorldData::new(Arc::new(
            ro3_data::GameData::load(root.join("data")),
        )));
        let (mut state, _) = crate::tests::checkpoint_state(roles, data).await;
        let mut receivers = Vec::new();
        for session in 1..=3u64 {
            let (tx, rx) = tokio::sync::mpsc::channel(512);
            if session == 1 {
                state.sessions.get_mut(&1).unwrap().channel =
                    ro3_net::ChannelHandle::test_channel(tx);
            } else {
                let mut role = crate::tests::card_role();
                let account = format!("adventure-{session}");
                let name = format!("Adventure{session}");
                let stored = state
                    .roles
                    .create(crate::NewRole {
                        account: &account,
                        area: 1,
                        name: &name,
                        sex: 1,
                        career: 1000,
                        hair: 1,
                        spawn: crate::Spawn::default(),
                    })
                    .await
                    .unwrap();
                role.row.id = stored.id;
                role.row.name = name;
                role.row.account = account;
                role.row.area = 1;
                role.scene = 10100;
                role.row.scene_entry = 10100;
                state.sessions.insert(
                    session,
                    crate::Session {
                        id: session,
                        account: role.row.account.clone(),
                        channel: ro3_net::ChannelHandle::test_channel(tx),
                        self_pending: false,
                        reload_generation: None,
                        deferred: std::cell::RefCell::new(crate::DeferredGame::default()),
                        stage: crate::Stage::InWorld,
                        role: Some(role),
                        settings: None,
                        sync_versions: HashMap::new(),
                        view_limit: crate::aoi::MAX_VIEW,
                        name_board_limit: 1000,
                        name_board_snapshot: std::cell::RefCell::new(Vec::new()),
                        initial_ready: false,
                        interrupted_casts: Vec::new(),
                        unit_team_id: 0,
                    },
                );
            }
            state.live_transports.insert(session);
            receivers.push(rx);
        }
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .row
            .area = 1;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .row
            .account = "checkpoint".into();
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .row
            .name = "Hero".into();
        state
            .role_owner
            .insert(state.sessions[&1].role.as_ref().unwrap().row.id, 1);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .row
            .scene_entry = 10100;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene = 10100;
        for (name, value) in [
            (
                "FunctionConfig.json",
                serde_json::json!({"1000000": {"_iID": 1000000}}),
            ),
            (
                "AdventureGroupLevelAwardConfig.json",
                serde_json::json!({"1": {"_iLevel": 1, "_iNum": 0, "_iLevelAward": 0, "_iConveneNum": 1}}),
            ),
            (
                "AwardConfig.json",
                serde_json::json!({"9001": [{"_iNum": 1, "_kAward": [[9001, 2, 0]], "_kEXP": {}}]}),
            ),
            (
                "ItemConfig.json",
                serde_json::json!({"9001": {"_iID": 9001, "_iType": 2, "_iStackLimit": 99}}),
            ),
        ] {
            std::fs::write(
                root.join(format!("data/config/{name}")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        state.world_data = Arc::new(ro3_data::WorldData::new(Arc::new(
            ro3_data::GameData::load(root.join("data")),
        )));
        let ids = [1, 2, 3].map(|session| state.sessions[&session].role.as_ref().unwrap().row.id);
        let receivers: [tokio::sync::mpsc::Receiver<ro3_net::Outbound>; 3] =
            receivers.try_into().unwrap();
        (root, cleanup, state, receivers, ids)
    }

    async fn response<T: prost::Message + Default>(
        receiver: &mut tokio::sync::mpsc::Receiver<ro3_net::Outbound>,
        id: u32,
    ) -> T {
        let outputs = chat_outputs(receiver);
        let (_, body) = outputs
            .iter()
            .find(|(message, _)| *message == id)
            .unwrap_or_else(|| panic!("missing {id}: {outputs:?}"));
        T::decode(body.as_slice()).unwrap()
    }

    #[tokio::test]
    async fn recruitment_rewards_and_restart_keep_group_and_tavern_state() {
        let (root, _cleanup, mut state, mut receivers, ids) = fixture().await;
        let tavern_revision = state
            .social_role_states
            .get(&ids[1])
            .map_or(0, |saved| saved.revision);
        assert!(state.role_function_open(state.sessions[&1].role.as_ref().unwrap(), FUNCTION));
        request(
            &mut state,
            1,
            CREATE,
            &msg::CreateAdventureGroupReq {
                name: "Astra".into(),
                announce: "Join".into(),
                label: vec![1],
                create_type: msg::AdventureGroupCreateType::CreateTypeRecruit as i32,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await;
        let created = response::<msg::CreateAdventureGroupRes>(&mut receivers[0], CREATE).await;
        assert_eq!(created.result, 0, "create failed");
        let group_id = state.adventure_groups.group_of[&ids[0]];
        request(
            &mut state,
            2,
            HELPER_OPE,
            &msg::HelperAdventureGroupApplyerOpeReq {
                op: msg::OpeType::OpeHelperApply as i32,
                target_playerid: ids[1],
                adventure_group_id: group_id,
            }
            .encode_to_vec(),
        )
        .await;
        assert_eq!(
            response::<msg::HelperAdventureGroupApplyerOpeRes>(&mut receivers[1], HELPER_OPE)
                .await
                .result,
            0
        );
        request(
            &mut state,
            1,
            HELPER_OPE,
            &msg::HelperAdventureGroupApplyerOpeReq {
                op: msg::OpeType::OpeAgree as i32,
                target_playerid: ids[1],
                adventure_group_id: group_id,
            }
            .encode_to_vec(),
        )
        .await;
        assert_eq!(
            response::<msg::HelperAdventureGroupApplyerOpeRes>(&mut receivers[0], HELPER_OPE)
                .await
                .result,
            0
        );
        assert_eq!(state.adventure_groups.groups[&group_id].members.len(), 2);
        assert_eq!(
            state.social_role_states[&ids[1]].revision,
            tavern_revision + 2
        );
        assert_eq!(
            state
                .social_store
                .load_role(ids[1])
                .await
                .unwrap()
                .unwrap()
                .tavern,
            state.social_role_states[&ids[1]].tavern
        );
        let mut group = state.adventure_groups.groups[&group_id].clone();
        group.status = 3;
        save(&mut state, group, Vec::new()).await.unwrap();
        state
            .adventure_groups
            .relations
            .get_mut(&ids[0])
            .unwrap()
            .status = 3;
        let config = serde_json::json!({"1": {"_iLevel": 1, "_iNum": 0, "_iLevelAward": 9001, "_iConveneNum": 1}});
        std::fs::write(
            root.join("data/config/AdventureGroupLevelAwardConfig.json"),
            serde_json::to_vec(&config).unwrap(),
        )
        .unwrap();
        state.world_data = Arc::new(ro3_data::WorldData::new(Arc::new(
            ro3_data::GameData::load(root.join("data")),
        )));
        request(
            &mut state,
            1,
            NORMAL_OPE,
            &msg::NormalAdventureGroupOpeReq {
                tp: msg::OpeType::OpeTakenLevelUpReward as i32,
                opedata: Some(msg::NormalOpeData {
                    level_reward: 1,
                    ..Default::default()
                }),
            }
            .encode_to_vec(),
        )
        .await;
        assert_eq!(
            state
                .world_data
                .data()
                .row("AdventureGroupLevelAwardConfig", 1)
                .map(|row| ro3_data::int(row, "_iLevelAward")),
            Some(9001)
        );
        assert_eq!(
            response::<msg::NormalAdventureGroupOpeRes>(&mut receivers[0], NORMAL_OPE)
                .await
                .result,
            0
        );
        assert_eq!(
            state
                .roles
                .load_items(ids[0])
                .await
                .unwrap()
                .iter()
                .filter(|item| item.entry == 9001)
                .map(|item| item.stack)
                .sum::<i32>(),
            2
        );
        request(
            &mut state,
            1,
            NORMAL_OPE,
            &msg::NormalAdventureGroupOpeReq {
                tp: msg::OpeType::OpeTakenLevelUpReward as i32,
                opedata: Some(msg::NormalOpeData {
                    level_reward: 1,
                    ..Default::default()
                }),
            }
            .encode_to_vec(),
        )
        .await;
        assert_eq!(
            response::<msg::NormalAdventureGroupOpeRes>(&mut receivers[0], NORMAL_OPE)
                .await
                .result,
            ERROR_CLAIMED
        );
        let saved = state.social_store.load_role(ids[1]).await.unwrap().unwrap();
        let mut restarted = LoopState::new(
            crate::WorldConfig::default(),
            state.roles.clone(),
            state.world_data.clone(),
            Arc::new(crate::WorldMetrics::default()),
            ro3_micro::GateAuthRegistry::new(),
            Arc::new(parking_lot::Mutex::new(
                crate::reconnect::RefusalLimiter::default(),
            )),
        );
        load(&mut restarted).await.unwrap();
        load_for_role(&mut restarted, ids[1]).await;
        assert_eq!(
            restarted.adventure_groups.groups[&group_id].members.len(),
            2
        );
        assert_eq!(restarted.social_role_states[&ids[1]].tavern, saved.tavern);
    }

    #[tokio::test]
    async fn failed_relation_commit_does_not_change_membership_or_durable_state() {
        let (_root, _cleanup, mut state, mut receivers, ids) = fixture().await;
        request(
            &mut state,
            1,
            CREATE,
            &msg::CreateAdventureGroupReq {
                name: "Astra".into(),
                announce: "Join".into(),
                create_type: msg::AdventureGroupCreateType::CreateTypeRecruit as i32,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await;
        let created = response::<msg::CreateAdventureGroupRes>(&mut receivers[0], CREATE).await;
        assert_eq!(created.result, 0, "create failed");
        let id = state.adventure_groups.group_of[&ids[0]];
        let mut group = state.adventure_groups.groups[&id].clone();
        group.applicants.insert(
            ids[1],
            Applicant {
                role: ids[1],
                name: "Adventure2".into(),
                applied: 1,
            },
        );
        let expected_group_revision = group.revision;
        let relation = Relation {
            revision: state
                .social_role_states
                .get(&ids[1])
                .map_or(0, |saved| saved.revision),
            ..Default::default()
        };
        group.revision += 1;
        assert!(save(&mut state, group.clone(), vec![(ids[1], relation)])
            .await
            .is_err());
        assert!(state.adventure_groups.groups[&id].applicants.is_empty());
        assert_eq!(
            state.social_store.load_group(id).await.unwrap().unwrap().0,
            expected_group_revision
        );
    }

    #[tokio::test]
    async fn three_members_complete_the_founding_ritual() {
        let (_root, _cleanup, mut state, mut receivers, ids) = fixture().await;
        let mut member = state.parties.clone();
        let change = member
            .create(
                state.party_member(ids[0]).unwrap(),
                &msg::TeamCreateReq {
                    team_type: msg::TeamType::Five as i32,
                    target_id: 0,
                    team_area_info: "1".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        state.parties = member;
        state.commit_party_change(change).await.unwrap();
        for (session, id) in [(2, ids[1]), (3, ids[2])] {
            state.role_owner.insert(id, session);
            let mut next = state.parties.clone();
            next.invite(ids[0], id, true, crate::now_ms()).unwrap();
            state.parties = next;
            let mut next = state.parties.clone();
            let change = next
                .respond(
                    id,
                    state.party_member(id).unwrap(),
                    state.parties.team_of(ids[0]).unwrap().team_id,
                    true,
                    crate::now_ms(),
                )
                .unwrap();
            state.parties.apply(change);
        }
        assert_eq!(state.parties.team_of(ids[0]).unwrap().members.len(), 3);
        request(
            &mut state,
            1,
            CREATE,
            &msg::CreateAdventureGroupReq {
                name: "Astra".into(),
                announce: "Join".into(),
                create_type: msg::AdventureGroupCreateType::CreateTypeNpc as i32,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await;
        assert_eq!(
            response::<msg::CreateAdventureGroupRes>(&mut receivers[0], CREATE)
                .await
                .result,
            0
        );
        let id = state.adventure_groups.group_of[&ids[0]];
        request(&mut state, 1, ENTER_RITUAL, &[]).await;
        assert_eq!(
            response::<msg::EnterSwornBrothersDungeonRes>(&mut receivers[0], ENTER_RITUAL)
                .await
                .result,
            0
        );
        assert_eq!(state.adventure_groups.groups[&id].status, 2);
        request(
            &mut state,
            1,
            SELECT_SAPLING,
            &msg::SelectSaplingReq { sapling_id: 200033 }.encode_to_vec(),
        )
        .await;
        assert_eq!(
            response::<msg::SelectSaplingRes>(&mut receivers[0], SELECT_SAPLING)
                .await
                .result,
            0
        );
        for session in 1..=3 {
            request(
                &mut state,
                session,
                WATER,
                &msg::WateringSaplingReq { sapling_id: 200033 }.encode_to_vec(),
            )
            .await;
            assert_eq!(
                response::<msg::WateringSaplingRes>(&mut receivers[(session - 1) as usize], WATER)
                    .await
                    .result,
                0
            );
        }
        assert_eq!(state.adventure_groups.rituals[&id].step, 2);
        for session in 1..=3 {
            request(
                &mut state,
                session,
                DECLARE,
                &msg::AdventureGroupDeclarationReq {
                    declaration_data: Some(msg::DeclarationInfo {
                        content: "Together".into(),
                        declaration_type: msg::DeclarationType::TextType as i32,
                        ..Default::default()
                    }),
                }
                .encode_to_vec(),
            )
            .await;
            assert_eq!(
                response::<msg::AdventureGroupDeclarationRes>(
                    &mut receivers[(session - 1) as usize],
                    DECLARE
                )
                .await
                .result,
                0
            );
        }
        assert_eq!(state.adventure_groups.groups[&id].status, 3);
        assert_eq!(state.adventure_groups.groups[&id].members.len(), 3);
        assert!(state.adventure_groups.rituals.is_empty());
        assert_eq!(
            state
                .social_store
                .load_group(id)
                .await
                .unwrap()
                .map(|(_, payload)| serde_json::from_slice::<Group>(&payload).unwrap().status),
            Some(3)
        );
    }
}
