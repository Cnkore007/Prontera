//! Role storage: creation, lookup, position and settings.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{Db, DbError, EconomyAppend, EconomyCommit, SPAWN_SCENE_ENTRY, SPAWN_X, SPAWN_Z};
use rusqlite::OptionalExtension;

/// Where a new role starts: the scene's born point, or the client's default spawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spawn {
    pub scene_entry: i64,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub face: f32,
}

impl Default for Spawn {
    fn default() -> Self {
        Self {
            scene_entry: SPAWN_SCENE_ENTRY,
            x: SPAWN_X,
            y: 0.0,
            z: SPAWN_Z,
            face: 0.0,
        }
    }
}

/// Durable MVP daily counters and optional shared reward-bank balances.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MvpInfo {
    pub player_id: i64,
    pub first_num: i64,
    pub end_num: i64,
    pub join_num: i64,
    pub team_num: i64,
    pub last_time: i64,
    /// `None` means the weekly reward bank has not been initialized.
    pub join_remain: Option<i64>,
    pub team_remain: Option<i64>,
    pub first_remain: Option<i64>,
    pub last_remain: Option<i64>,
}

/// Compare-and-swap update for one role's complete MVP counter/bank row.
#[derive(Debug, Clone, Copy)]
pub struct MvpInfoUpdate {
    pub expected: MvpInfo,
    pub next: MvpInfo,
}

/// Compare-and-swap replacement for one role's opaque `DBWildAFKInfo` blob.
#[derive(Debug, Clone)]
pub struct WildAfkUpdate {
    pub expected: Option<Vec<u8>>,
    pub next: Vec<u8>,
}

/// Compare-and-swap replacement for life restriction and daily-runtime blobs.
#[derive(Debug, Clone)]
pub struct LifeStateUpdate {
    pub expected: Option<(Vec<u8>, Vec<u8>)>,
    pub restrict: Vec<u8>,
    pub runtime: Vec<u8>,
}

/// Compare-and-swap replacement for one role's opaque `DBLifeJobInfo` blob.
#[derive(Debug, Clone)]
pub struct LifeJobUpdate {
    pub expected: Option<Vec<u8>>,
    pub next: Vec<u8>,
}

/// Compare-and-swap replacement for the role's opaque timed-battle JSON blob.
#[derive(Debug, Clone)]
pub struct TimedBattleUpdate {
    pub expected: Option<Vec<u8>>,
    pub next: Vec<u8>,
}

/// A frozen timed-battle result retained until the client has observed it.
#[derive(Debug, Clone)]
pub struct TimedBattleObligationRow {
    pub source_key: String,
    pub match_id: i64,
    pub entry: i32,
    pub role_id: i64,
    pub grants: Vec<u8>,
    pub costs: Vec<u8>,
    pub next_state: Vec<u8>,
    pub result: Vec<u8>,
}

/// One role's complete OnePiece settlement leg.
#[derive(Debug, Clone)]
pub struct OnePieceSettlement {
    pub source_key: String,
    pub match_id: i64,
    pub entry: i32,
    pub role_id: i64,
    pub expected_timed: Option<Vec<u8>>,
    pub next_timed: Vec<u8>,
    pub expected_task: Option<Vec<u8>>,
    pub next_task: Option<Vec<u8>>,
    pub grants: Vec<u8>,
    pub costs: Vec<u8>,
    pub result: Vec<u8>,
}

/// Assets computed from the recipient's current state for one frozen obligation.
#[derive(Debug, Clone)]
pub struct TimedBattleAward {
    pub role_id: i64,
    pub level: i32,
    pub exp: i64,
    pub job_level: i32,
    pub job_exp: i64,
    pub items: Vec<ItemRow>,
    pub currency: Vec<(i32, i64)>,
}

/// One character as stored. `Career` 1000 is Novice; `Sex` 1 male, 2 female.
#[derive(Debug, Clone, PartialEq)]
pub struct RoleRow {
    pub id: i64,
    pub account: String,
    pub area: i32,
    pub name: String,
    pub sex: i32,
    pub career: i32,
    pub level: i32,
    pub hair: i32,
    pub create_time: i64,
    pub last_login_time: i64,
    pub scene_entry: i64,
    pub pos_x: f32,
    pub pos_y: f32,
    pub pos_z: f32,
    pub face: f32,
    pub settings: Option<Vec<u8>>,
    /// Progress inside the current base level (`RoleProgress.Exp`).
    pub exp: i64,
    /// Job level and the progress inside it (`RoleProgress.JobLevel`/`JobExp`).
    pub job_level: i32,
    pub job_exp: i64,
    /// Stat points granted outside the level table (GM extras, `RoleProgress.BonusPoints`).
    pub bonus_points: i32,
    /// Allocated base stats STR, AGI, VIT, INT, DEX, LUK (`RoleProgress.Stats`, default 1s).
    /// The active 5067 plan's values.
    pub stats: [i32; 6],
    /// The saved 5067 `BaseAttrInfo` blob (every stat plan plus the selected index).
    pub stat_plans: Option<Vec<u8>>,
    /// The saved `AutoDecomposeSetting` blob (5009 field 80).
    pub auto_decompose: Option<Vec<u8>>,
    /// Current/history normal/season power as four big-endian int64 values.
    pub power_record: Option<Vec<u8>>,
    /// Per-grid strengthen, refine and refine luck (`CharacterService.EquipLevels` JSON).
    pub equip_levels: Option<Vec<u8>>,
    /// Saved card layouts (`DBStorageHoleInfo` protobuf, `CardService`'s role blob).
    pub card_plans: Option<Vec<u8>>,
    /// Purchase counters with their reset period (`ShopService.ShopState` JSON).
    pub shop: Option<Vec<u8>>,
    /// Season talent plans and unlocks (`DBSeasonTalent` protobuf).
    pub season_talent: Option<Vec<u8>>,
    /// New-activity state, including seven-day signup (`DBNewActivityInfo` protobuf).
    pub new_activity_info: Option<Vec<u8>>,
    /// Daily activity, stage rewards and growth-class state protobufs.
    pub daily_activity: Option<Vec<u8>>,
    pub stage_rewards: Option<Vec<u8>>,
    pub growth_class: Option<Vec<u8>>,
    /// Skill plans, learned levels, skill points and the skill bar (`DBSkillData` protobuf).
    pub skill_info: Option<Vec<u8>>,
    /// Current guild membership id; zero means no guild.
    pub guild_id: i64,
}

impl RoleRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            account: row.get(1)?,
            area: row.get(2)?,
            name: row.get(3)?,
            sex: row.get(4)?,
            career: row.get(5)?,
            level: row.get(6)?,
            hair: row.get(7)?,
            create_time: row.get(8)?,
            last_login_time: row.get(9)?,
            scene_entry: row.get(10)?,
            pos_x: row.get(11)?,
            pos_y: row.get(12)?,
            pos_z: row.get(13)?,
            face: row.get(14)?,
            settings: row.get(15)?,
            exp: row.get(16)?,
            job_level: row.get(17)?,
            job_exp: row.get(18)?,
            bonus_points: row.get(19)?,
            stats: [
                row.get(20)?,
                row.get(21)?,
                row.get(22)?,
                row.get(23)?,
                row.get(24)?,
                row.get(25)?,
            ],
            stat_plans: row.get(26)?,
            auto_decompose: row.get(27)?,
            power_record: row.get(28)?,
            equip_levels: row.get(29)?,
            card_plans: row.get(30)?,
            shop: row.get(31)?,
            season_talent: row.get(32)?,
            new_activity_info: row.get(33)?,
            daily_activity: row.get(34)?,
            stage_rewards: row.get(35)?,
            growth_class: row.get(36)?,
            skill_info: row.get(37)?,
            guild_id: row.get(38)?,
        })
    }
}

const ROLE_COLUMNS: &str = "id, account, area, name, sex, career, level, hair, create_time, \
                            last_login_time, scene_entry, pos_x, pos_y, pos_z, face, settings, \
                            exp, job_level, job_exp, bonus_points, \
                            stat_str, stat_agi, stat_vit, stat_int, stat_dex, stat_luk, \
                            stat_plans, auto_decompose, power_record, equip_levels, card_plans, shop,
                            season_talent, new_activity_info, daily_activity, stage_rewards, growth_class, skill_info, guild_id";

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DungeonSettlementPayload {
    #[serde(default)]
    pub auction_clear: Option<crate::dungeon_auction::DungeonAuctionClear>,
    #[serde(default)]
    pub delta_version: u32,
    #[serde(default)]
    pub granted_exp: i64,
    #[serde(default)]
    pub granted_job_exp: i64,
    pub expected_state: Option<Vec<u8>>,
    pub state: Vec<u8>,
    pub level: i32,
    pub exp: i64,
    pub job_level: i32,
    pub job_exp: i64,
    pub items: Vec<ItemRow>,
    pub currency: Vec<(i32, i64)>,
    pub rewards: HashMap<i32, i64>,
    pub scene: i64,
    pub dungeon_id: i64,
    #[serde(default)]
    pub realm_first_pass: Option<(String, Vec<u8>)>,
}

#[derive(Debug, Clone)]
pub struct DungeonJournalRow {
    pub run_key: String,
    pub role_id: i64,
    pub payload: Vec<u8>,
    pub created: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct GuildChallengeGood {
    pub entry: i32,
    pub count: i64,
    pub bind: i32,
}

/// Frozen settlement record. The attempt id is the idempotency key for task
/// participation, personal claims and the guild progress update.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct GuildChallengeAttemptRecord {
    pub id: String,
    pub guild_id: i64,
    pub season: i32,
    pub cycle: i64,
    pub difficulty: i32,
    pub stage: i32,
    pub won: bool,
    #[serde(default)]
    pub stage_time_ms: i64,
    pub pass_time_ms: i64,
    pub is_new: bool,
    pub result: Vec<u8>,
    pub personal: std::collections::BTreeMap<i64, Vec<GuildChallengeGood>>,
    #[serde(default)]
    pub challenge_id: i32,
    #[serde(default)]
    pub open_day: i32,
}

#[derive(Debug, Clone)]
pub struct GuildChallengeRoleUpdate {
    pub role_id: i64,
    pub expected_personal: Option<Vec<u8>>,
    pub next_personal: Option<Vec<u8>>,
    pub expected_task: Option<Vec<u8>>,
    pub next_task: Option<Vec<u8>>,
    pub reward: Option<GuildChallengeRoleReward>,
}

#[derive(Debug, Clone)]
pub struct GuildChallengeRoleReward {
    pub items: Vec<ItemRow>,
    pub currency: Vec<(i32, i64)>,
}

#[derive(Debug, Clone)]
pub struct GuildChallengeSettlement {
    pub attempt: GuildChallengeAttemptRecord,
    pub state: Option<crate::guild::GuildChallengeUpdate>,
    pub roles: Vec<GuildChallengeRoleUpdate>,
}

pub struct RoleStore {
    db: Arc<Db>,
    max_roles: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateRoleError {
    NameLength,
    NameTaken,
    TooManyRoles,
    InvalidSex,
}

/// The fields a new role is created from.
pub struct NewRole<'a> {
    pub account: &'a str,
    pub area: i32,
    pub name: &'a str,
    pub sex: i32,
    pub career: i32,
    pub hair: i32,
    pub spawn: Spawn,
}

/// Grid-owned equipment progression (`CharacterService.EquipLevels`). PascalCase field names
/// preserve compatibility with the upstream JSON role blob; missing maps default empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct EquipLevels {
    #[serde(default)]
    pub strength: BTreeMap<i32, i32>,
    #[serde(default)]
    pub refine: BTreeMap<i32, i32>,
    #[serde(default)]
    pub luck: BTreeMap<i32, i32>,
    #[serde(default)]
    pub craft_info: BTreeMap<i32, EquipCraftInfo>,
    #[serde(default)]
    pub craft_rank_count: BTreeMap<i32, i64>,
    #[serde(default)]
    pub equip_plans: BTreeMap<i32, EquipPlan>,
    #[serde(default)]
    pub current_equip_plan: i32,
    #[serde(default)]
    pub inited: bool,
}

/// One saved equipment set (`DBEquipPlan`); inactive plans keep references to the same
/// item instances rather than owning copies.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct EquipPlan {
    #[serde(default)]
    pub items_equip_grid: BTreeMap<i32, i64>,
    #[serde(default)]
    pub plan_name: String,
}

/// Per-recipe craft pity and total crafts (`DBEquipInfo.craftInfo`/`CraftRankCount`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct EquipCraftInfo {
    pub rank: i32,
    pub equip_type: i32,
    pub orange_guarantee: i32,
    pub red_guarantee: i32,
    pub craft_count: i32,
}

/// One installed equipment enchant (`ItemBaseInfo.enchantment`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ItemEnchantment {
    pub attr: HashMap<i32, i32>,
    pub get_time: i64,
}

/// One item instance in a role's bag (`Accounts/ItemStore.cs`'s `InvItem`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ItemRow {
    /// `ItemBaseInfo.itemGuid`; unique within the role.
    pub guid: i64,
    pub entry: i32,
    pub stack: i32,
    /// `DBPackInfo` key: 1..5 are the bag tabs, the cart and storages are not ported.
    pub pack: i32,
    pub sort: i64,
    pub expire_tm: i64,
    pub is_locked: bool,
    pub bind_type: i32,
    pub bind_expire: i64,
    /// The worn equipment grid (`InvItem.Grid`): 0 is the bag, 1..8 the pack-2 slots.
    pub grid: i32,
    /// Numeric `ItemBaseInfo.itemInfos` (`InvItem.Attrs`), including entries 100..119/140..159
    /// and specials 80..89. String card-cost attributes are not ported yet.
    pub attrs: std::collections::BTreeMap<i32, i64>,
    /// `ItemBaseInfo.enchantment`, keyed by the installed Enchantment row id.
    pub enchantments: HashMap<i32, ItemEnchantment>,
}

/// A complete item instance without its role-local bag GUID.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ItemSnapshot {
    pub entry: i32,
    pub stack: i32,
    pub expire_tm: i64,
    pub is_locked: bool,
    pub bind_type: i32,
    pub bind_expire: i64,
    pub attrs: std::collections::BTreeMap<i32, i64>,
    pub enchantments: HashMap<i32, ItemEnchantment>,
}

impl From<&ItemRow> for ItemSnapshot {
    fn from(item: &ItemRow) -> Self {
        Self {
            entry: item.entry,
            stack: item.stack,
            expire_tm: item.expire_tm,
            is_locked: item.is_locked,
            bind_type: item.bind_type,
            bind_expire: item.bind_expire,
            attrs: item.attrs.clone(),
            enchantments: item.enchantments.clone(),
        }
    }
}

impl ItemSnapshot {
    pub fn into_item(self, guid: i64, pack: i32, sort: i64) -> ItemRow {
        ItemRow {
            guid,
            entry: self.entry,
            stack: self.stack,
            pack,
            sort,
            expire_tm: self.expire_tm,
            is_locked: self.is_locked,
            bind_type: self.bind_type,
            bind_expire: self.bind_expire,
            grid: 0,
            attrs: self.attrs,
            enchantments: self.enchantments,
        }
    }
}

/// A plain, stackable award terminal resolved from authoritative item configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackableGrant {
    pub entry: i32,
    pub count: i64,
    pub pack: i32,
    pub stack_limit: i32,
    pub capacity: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InstanceGrant {
    pub item: ItemRow,
    pub capacity: i32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RewardItems {
    pub currency: Vec<(i32, i64)>,
    pub stackable: Vec<StackableGrant>,
    pub instances: Vec<InstanceGrant>,
}

/// Grants plain items with upstream pack, stacking, binding and bag-capacity semantics.
/// Overflow is mailed atomically; exact equipment instances are returned separately.
pub(crate) fn grant_stackable_items(
    conn: &rusqlite::Connection,
    role_id: i64,
    items: &mut Vec<ItemRow>,
    next_guid: &mut i64,
    source: &str,
    grants: &[StackableGrant],
) -> Result<(), DbError> {
    for grant in grants {
        if grant.entry <= 0
            || grant.count <= 0
            || !(1..=5).contains(&grant.pack)
            || grant.stack_limit <= 0
            || grant.capacity <= 0
        {
            return Err(DbError::Commit("invalid stackable grant".into()));
        }
        let mut left = grant.count;
        for item in items.iter_mut().filter(|item| {
            item.grid == 0
                && item.pack == grant.pack
                && item.entry == grant.entry
                && item.stack < grant.stack_limit
                && !item.is_locked
                && item.bind_type == 0
                && item.bind_expire == 0
                && item.attrs.is_empty()
                && item.enchantments.is_empty()
        }) {
            let take = left.min(i64::from(grant.stack_limit - item.stack));
            item.stack += take as i32;
            left -= take;
            if left == 0 {
                break;
            }
        }
        let sort = items
            .iter()
            .filter(|item| item.grid == 0 && item.pack == grant.pack)
            .map(|item| item.sort)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let mut sort = sort;
        let mut overflow = Vec::new();
        while left > 0 {
            let stack = left.min(i64::from(grant.stack_limit)) as i32;
            left -= i64::from(stack);
            let occupied = items
                .iter()
                .filter(|item| item.grid == 0 && item.pack == grant.pack)
                .count();
            if occupied < grant.capacity as usize {
                let guid = *next_guid;
                *next_guid = next_guid.saturating_add(1);
                let item = ItemRow {
                    guid,
                    entry: grant.entry,
                    stack,
                    pack: grant.pack,
                    sort,
                    expire_tm: 0,
                    is_locked: false,
                    bind_type: 0,
                    bind_expire: 0,
                    grid: 0,
                    attrs: Default::default(),
                    enchantments: Default::default(),
                };
                sort = sort.saturating_add(1);
                items.push(item.clone());
            } else {
                overflow.push((grant.entry, i64::from(stack)));
            }
        }
        if !overflow.is_empty() {
            let snapshot = overflow
                .iter()
                .map(|(_, count)| {
                    Some(ItemSnapshot {
                        entry: grant.entry,
                        stack: *count as i32,
                        expire_tm: 0,
                        is_locked: false,
                        bind_type: 0,
                        bind_expire: 0,
                        attrs: Default::default(),
                        enchantments: Default::default(),
                    })
                })
                .collect::<Vec<_>>();
            crate::guild_challenge_auction::save_mail_with_items_in(
                conn,
                role_id,
                source.to_string(),
                0,
                Vec::new(),
                overflow,
                Vec::new(),
                snapshot,
                Vec::new(),
            )?;
        }
    }
    Ok(())
}

pub(crate) fn grant_instance_items(
    conn: &rusqlite::Connection,
    role_id: i64,
    items: &mut Vec<ItemRow>,
    next_guid: &mut i64,
    source: &str,
    grants: &[InstanceGrant],
) -> Result<(), DbError> {
    for (index, grant) in grants.iter().enumerate() {
        let item = &grant.item;
        if item.entry <= 0 || item.stack <= 0 || item.grid != 0 || !(1..=5).contains(&item.pack) {
            return Err(DbError::Commit("invalid reward instance".into()));
        }
        if grant.capacity <= 0 {
            return Err(DbError::Commit("invalid reward bag capacity".into()));
        }
        let occupied = items
            .iter()
            .filter(|held| held.grid == 0 && held.pack == item.pack)
            .count();
        if occupied >= grant.capacity as usize {
            crate::guild_challenge_auction::save_mail_with_items_in(
                conn,
                role_id,
                format!("{source}:{index}"),
                0,
                Vec::new(),
                vec![(item.entry, i64::from(item.stack))],
                vec![item.bind_type],
                vec![Some(ItemSnapshot::from(item))],
                Vec::new(),
            )?;
            continue;
        }
        let mut granted = item.clone();
        granted.guid = *next_guid;
        *next_guid = next_guid.saturating_add(1);
        granted.sort = items
            .iter()
            .filter(|held| held.grid == 0 && held.pack == granted.pack)
            .map(|held| held.sort)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        items.push(granted);
    }
    Ok(())
}

pub(crate) fn apply_reward_items(
    conn: &rusqlite::Connection,
    role_id: i64,
    items: &mut Vec<ItemRow>,
    currency: &mut Vec<(i32, i64)>,
    next_guid: &mut i64,
    source: &str,
    rewards: &RewardItems,
) -> Result<(), DbError> {
    for (entry, count) in &rewards.currency {
        if *entry <= 0 || *count <= 0 {
            return Err(DbError::Commit("invalid currency reward".into()));
        }
        if let Some((_, amount)) = currency.iter_mut().find(|(known, _)| known == entry) {
            *amount = amount.saturating_add(*count);
        } else {
            currency.push((*entry, *count));
        }
    }
    grant_stackable_items(conn, role_id, items, next_guid, source, &rewards.stackable)?;
    grant_instance_items(conn, role_id, items, next_guid, source, &rewards.instances)
}

impl RoleStore {
    pub fn db(&self) -> &Arc<Db> {
        &self.db
    }

    pub fn new(db: Arc<Db>, max_roles: usize) -> Self {
        Self { db, max_roles }
    }

    pub async fn for_account(&self, account: &str) -> Result<Vec<RoleRow>, DbError> {
        let account = account.to_string();
        self.db
            .read(move |conn| {
                let sql = format!("SELECT {ROLE_COLUMNS} FROM role WHERE account = ?1 ORDER BY id");
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt
                    .query_map([account], RoleRow::from_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
    }

    pub async fn get(&self, id: i64) -> Result<Option<RoleRow>, DbError> {
        self.db
            .read(move |conn| {
                let sql = format!("SELECT {ROLE_COLUMNS} FROM role WHERE id = ?1");
                let row = conn.query_row(&sql, [id], RoleRow::from_row).ok();
                Ok(row)
            })
            .await
    }

    pub async fn create(&self, role: NewRole<'_>) -> Result<RoleRow, CreateRoleError> {
        let NewRole {
            account,
            area,
            name,
            sex,
            career,
            hair,
            spawn,
        } = role;
        let name = name.trim();
        if !(2..=16).contains(&name.chars().count()) {
            return Err(CreateRoleError::NameLength);
        }
        if sex != 1 && sex != 2 {
            return Err(CreateRoleError::InvalidSex);
        }
        let existing = self
            .for_account(account)
            .await
            .map_err(|_| CreateRoleError::NameTaken)?;
        if existing.len() >= self.max_roles {
            return Err(CreateRoleError::TooManyRoles);
        }
        let account_owned = account.to_string();
        let name_owned = name.to_string();
        let now = now_secs();
        let created = self
            .db
            .write(move |conn| {
                let result = conn.execute(
                    "INSERT INTO role(account, area, name, sex, career, level, hair, create_time,
                                      last_login_time, scene_entry, pos_x, pos_y, pos_z, face)
                     VALUES(?1, ?2, ?3, ?4, ?5, 1, ?6, ?7, ?7, ?8, ?9, ?10, ?11, ?12)",
                    rusqlite::params![
                        account_owned,
                        area,
                        name_owned,
                        sex,
                        career,
                        hair,
                        now,
                        spawn.scene_entry,
                        spawn.x,
                        spawn.y,
                        spawn.z,
                        spawn.face
                    ],
                );
                match result {
                    Ok(_) => Ok(conn.last_insert_rowid()),
                    Err(rusqlite::Error::SqliteFailure(error, _))
                        if error.code == rusqlite::ErrorCode::ConstraintViolation =>
                    {
                        Err(DbError::NameTaken)
                    }
                    Err(error) => Err(error.into()),
                }
            })
            .await;
        match created {
            Ok(_) => {}
            Err(DbError::NameTaken) => return Err(CreateRoleError::NameTaken),
            Err(_) => return Err(CreateRoleError::NameTaken),
        }
        self.get_by_name_for_account(account, name)
            .await
            .map_err(|_| CreateRoleError::NameTaken)?
            .ok_or(CreateRoleError::NameTaken)
    }

    async fn get_by_name_for_account(
        &self,
        account: &str,
        name: &str,
    ) -> Result<Option<RoleRow>, DbError> {
        let account = account.to_string();
        let name = name.to_string();
        self.db
            .read(move |conn| {
                let sql = format!(
                    "SELECT {ROLE_COLUMNS} FROM role WHERE account = ?1 AND name = ?2 COLLATE NOCASE"
                );
                let row = conn
                    .query_row(&sql, rusqlite::params![account, name], RoleRow::from_row)
                    .ok();
                Ok(row)
            })
            .await
    }

    pub async fn touch_login(&self, id: i64) -> Result<(), DbError> {
        let now = now_secs();
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET last_login_time = ?1 WHERE id = ?2",
                    rusqlite::params![now, id],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn save_position(
        &self,
        id: i64,
        scene_entry: i64,
        x: f32,
        y: f32,
        z: f32,
        face: f32,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET scene_entry = ?1, pos_x = ?2, pos_y = ?3, pos_z = ?4, face = ?5 WHERE id = ?6",
                    rusqlite::params![scene_entry, x, y, z, face, id],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn save_settings(&self, id: i64, blob: Vec<u8>) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET settings = ?1 WHERE id = ?2",
                    rusqlite::params![blob, id],
                )?;
                Ok(())
            })
            .await
    }

    /// Loads one role's opaque `DBWildAFKInfo`, if it has been initialized.
    pub async fn load_wild_afk(&self, id: i64) -> Result<Option<Vec<u8>>, DbError> {
        self.db
            .read(move |conn| {
                let raw = conn
                    .query_row(
                        "SELECT payload FROM role_wild_afk WHERE role_id = ?1",
                        [id],
                        |row| row.get::<_, Vec<u8>>(0),
                    )
                    .optional()?;
                Ok(raw)
            })
            .await
    }

    /// Atomically replaces WildAFK state only when the prior revision still matches.
    pub async fn save_wild_afk(&self, id: i64, update: WildAfkUpdate) -> Result<(), DbError> {
        self.db
            .write(move |conn| write_wild_afk_in(conn, id, &update))
            .await
    }

    /// Loads the opaque life restriction and daily-runtime blobs.
    pub async fn load_life_state(&self, id: i64) -> Result<Option<(Vec<u8>, Vec<u8>)>, DbError> {
        self.db
            .read(move |conn| {
                let state = conn
                    .query_row(
                        "SELECT restrict_payload, runtime_payload FROM role_life WHERE role_id = ?1",
                        [id],
                        |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
                    )
                    .optional()?;
                Ok(state)
            })
            .await
    }

    /// Atomically replaces life restriction/runtime state after a full-state CAS check.
    pub async fn save_life_state(&self, id: i64, update: LifeStateUpdate) -> Result<(), DbError> {
        self.db
            .write(move |conn| write_life_state_in(conn, id, &update))
            .await
    }

    /// Loads the opaque life-profession blob.
    pub async fn load_life_job(&self, id: i64) -> Result<Option<Vec<u8>>, DbError> {
        self.db
            .read(move |conn| {
                let raw = conn
                    .query_row(
                        "SELECT payload FROM role_life_job WHERE role_id = ?1",
                        [id],
                        |row| row.get::<_, Vec<u8>>(0),
                    )
                    .optional()?;
                Ok(raw)
            })
            .await
    }

    pub async fn save_life_job(&self, id: i64, update: LifeJobUpdate) -> Result<(), DbError> {
        self.db
            .write(move |conn| write_life_job_in(conn, id, &update))
            .await
    }

    /// Loads the opaque timed-battle JSON blob.
    pub async fn load_timed_battle(&self, id: i64) -> Result<Option<Vec<u8>>, DbError> {
        self.db
            .read(move |conn| {
                let raw = conn
                    .query_row(
                        "SELECT payload FROM role_timed_battle WHERE role_id = ?1",
                        [id],
                        |row| row.get::<_, Vec<u8>>(0),
                    )
                    .optional()?;
                Ok(raw)
            })
            .await
    }

    pub async fn save_timed_battle(
        &self,
        id: i64,
        update: TimedBattleUpdate,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| write_timed_battle_in(conn, id, &update))
            .await
    }

    pub async fn load_guild_challenge_personal(&self, id: i64) -> Result<Option<Vec<u8>>, DbError> {
        self.db
            .read(move |conn| {
                let raw = conn
                    .query_row(
                        "SELECT payload FROM role_guild_challenge WHERE role_id = ?1",
                        [id],
                        |row| row.get::<_, Vec<u8>>(0),
                    )
                    .optional()?;
                Ok(raw)
            })
            .await
    }

    pub async fn load_guild_challenge_attempt(
        &self,
        attempt_id: String,
    ) -> Result<Option<GuildChallengeAttemptRecord>, DbError> {
        self.db
            .read(move |conn| {
                let raw: Option<Vec<u8>> = conn
                    .query_row(
                        "SELECT payload FROM guild_challenge_attempt WHERE attempt_id = ?1",
                        [attempt_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                raw.map(|bytes| {
                    serde_json::from_slice(&bytes).map_err(|error| {
                        DbError::Commit(format!("invalid Guild Challenge attempt: {error}"))
                    })
                })
                .transpose()
            })
            .await
    }

    pub async fn guild_challenge_attempts(
        &self,
        guild_id: i64,
    ) -> Result<Vec<GuildChallengeAttemptRecord>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT payload FROM guild_challenge_attempt
                     WHERE guild_id = ?1 ORDER BY season, cycle, difficulty, stage, attempt_id",
                )?;
                let rows = statement.query_map([guild_id], |row| row.get::<_, Vec<u8>>(0))?;
                let mut attempts = Vec::new();
                for row in rows {
                    let bytes = row?;
                    attempts.push(serde_json::from_slice(&bytes).map_err(|error| {
                        DbError::Commit(format!("invalid Guild Challenge attempt: {error}"))
                    })?);
                }
                Ok(attempts)
            })
            .await
    }

    pub async fn guild_challenge_attempts_all(
        &self,
    ) -> Result<Vec<GuildChallengeAttemptRecord>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT payload FROM guild_challenge_attempt ORDER BY season, cycle, difficulty, stage, attempt_id",
                )?;
                let rows = statement.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
                let mut attempts = Vec::new();
                for row in rows {
                    let bytes = row?;
                    attempts.push(serde_json::from_slice(&bytes).map_err(|error| {
                        DbError::Commit(format!("invalid Guild Challenge attempt: {error}"))
                    })?);
                }
                Ok(attempts)
            })
            .await
    }

    /// Commits one settled stage attempt, its guild progress and every present
    /// member's task/personal/bag update in a single writer transaction.
    pub async fn settle_guild_challenge(
        &self,
        settlement: GuildChallengeSettlement,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                let attempt = settlement.attempt;
                let payload = serde_json::to_vec(&attempt)
                    .map_err(|error| DbError::Commit(error.to_string()))?;
                let existing: Option<Vec<u8>> = conn
                    .query_row(
                        "SELECT payload FROM guild_challenge_attempt WHERE attempt_id = ?1",
                        [&attempt.id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(existing) = existing {
                    if existing != payload {
                        return Err(DbError::EconomyConflict(
                            "Guild Challenge attempt is bound to different semantics".into(),
                        ));
                    }
                    return Ok(());
                }
                if let Some(state) = settlement.state {
                    crate::guild::GuildStore::write_challenge_in(conn, attempt.guild_id, &state)?;
                }
                for update in settlement.roles {
                    if let Some(bytes) = update.next_task {
                        let changed = conn.execute(
                            "UPDATE role SET task_book = ?2 WHERE id = ?1 AND task_book IS ?3",
                            rusqlite::params![update.role_id, bytes, update.expected_task],
                        )?;
                        if changed != 1 {
                            return Err(DbError::Commit("task-book revision conflict".into()));
                        }
                    }
                    if let Some(bytes) = update.next_personal {
                        let current: Option<Vec<u8>> = conn
                            .query_row(
                                "SELECT payload FROM role_guild_challenge WHERE role_id = ?1",
                                [update.role_id],
                                |row| row.get(0),
                            )
                            .optional()?;
                        if current != update.expected_personal {
                            return Err(DbError::Commit(
                                "guild-challenge personal revision conflict".into(),
                            ));
                        }
                        if current.is_none() {
                            conn.execute(
                                "INSERT INTO role_guild_challenge(role_id, payload) VALUES(?1, ?2)",
                                rusqlite::params![update.role_id, bytes],
                            )?;
                        } else {
                            conn.execute(
                                "UPDATE role_guild_challenge SET payload = ?1 WHERE role_id = ?2",
                                rusqlite::params![bytes, update.role_id],
                            )?;
                        }
                    }
                    if let Some(reward) = update.reward {
                        let exists: bool = conn.query_row(
                            "SELECT EXISTS(SELECT 1 FROM role WHERE id = ?1)",
                            [update.role_id],
                            |row| row.get(0),
                        )?;
                        if !exists {
                            return Err(DbError::Rejected);
                        }
                        replace_bag(conn, update.role_id, &reward.items, &reward.currency)?;
                    }
                }
                conn.execute(
                    "INSERT INTO guild_challenge_attempt(
                        attempt_id, guild_id, season, cycle, difficulty, stage, won, payload
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    rusqlite::params![
                        attempt.id,
                        attempt.guild_id,
                        attempt.season,
                        attempt.cycle,
                        attempt.difficulty,
                        attempt.stage,
                        attempt.won,
                        payload
                    ],
                )?;
                Ok(())
            })
            .await
    }

    /// Commits every recipient's timed state, task book and frozen result in one
    /// writer transaction. Assets are applied only by `apply_timed_battle_obligation`.
    pub async fn save_onepiece_settlements(
        &self,
        settlements: Vec<OnePieceSettlement>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                for settlement in settlements {
                    type ExistingObligation = (i64, i32, i64, Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>);
                    let existing: Option<ExistingObligation> = conn
                        .query_row(
                            "SELECT match_id, entry, role_id, grants, costs, next_state, result
                             FROM timed_battle_obligation WHERE source_key = ?1",
                            [&settlement.source_key],
                            |row| {
                                Ok((
                                    row.get(0)?,
                                    row.get(1)?,
                                    row.get(2)?,
                                    row.get(3)?,
                                    row.get(4)?,
                                    row.get(5)?,
                                    row.get(6)?,
                                ))
                            },
                        )
                        .optional()?;
                    if let Some(existing) = existing {
                        if existing
                            != (
                                settlement.match_id,
                                settlement.entry,
                                settlement.role_id,
                                settlement.grants.clone(),
                                settlement.costs.clone(),
                                settlement.next_timed.clone(),
                                settlement.result.clone(),
                            )
                        {
                            return Err(DbError::EconomyConflict(format!(
                                "OnePiece settlement {} is already bound to different semantics",
                                settlement.source_key
                            )));
                        }
                        continue;
                    }
                    write_timed_battle_in(
                        conn,
                        settlement.role_id,
                        &TimedBattleUpdate {
                            expected: settlement.expected_timed,
                            next: settlement.next_timed.clone(),
                        },
                    )?;
                    if let Some(bytes) = settlement.next_task {
                        let changed = conn.execute(
                            "UPDATE role SET task_book = ?2 WHERE id = ?1 AND task_book IS ?3",
                            rusqlite::params![settlement.role_id, bytes, settlement.expected_task],
                        )?;
                        if changed != 1 {
                            return Err(DbError::Commit("task-book revision conflict".into()));
                        }
                    }
                    conn.execute(
                        "INSERT INTO timed_battle_obligation(
                            source_key, match_id, entry, role_id, grants, costs, next_state, result
                         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                        rusqlite::params![
                            settlement.source_key,
                            settlement.match_id,
                            settlement.entry,
                            settlement.role_id,
                            settlement.grants,
                            settlement.costs,
                            settlement.next_timed,
                            settlement.result
                        ],
                    )?;
                }
                Ok(())
            })
            .await
    }

    /// Atomically commits every Mock Battle recipient's ranked state and frozen
    /// award obligation before any asset delivery or result notification.
    pub async fn save_casual_settlements(
        &self,
        settlements: Vec<OnePieceSettlement>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                for settlement in settlements {
                    type ExistingObligation = (i64, i32, i64, Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>);
                    let existing: Option<ExistingObligation> = conn
                        .query_row(
                            "SELECT match_id, entry, role_id, grants, costs, next_state, result
                             FROM timed_battle_obligation WHERE source_key = ?1",
                            [&settlement.source_key],
                            |row| {
                                Ok((
                                    row.get(0)?,
                                    row.get(1)?,
                                    row.get(2)?,
                                    row.get(3)?,
                                    row.get(4)?,
                                    row.get(5)?,
                                    row.get(6)?,
                                ))
                            },
                        )
                        .optional()?;
                    if let Some(existing) = existing {
                        if existing
                            != (
                                settlement.match_id,
                                settlement.entry,
                                settlement.role_id,
                                settlement.grants.clone(),
                                settlement.costs.clone(),
                                settlement.next_timed.clone(),
                                settlement.result.clone(),
                            )
                        {
                            return Err(DbError::EconomyConflict(format!(
                                "Mock Battle settlement {} is already bound to different semantics",
                                settlement.source_key
                            )));
                        }
                        continue;
                    }
                    write_timed_battle_in(
                        conn,
                        settlement.role_id,
                        &TimedBattleUpdate {
                            expected: settlement.expected_timed,
                            next: settlement.next_timed.clone(),
                        },
                    )?;
                    conn.execute(
                        "INSERT INTO timed_battle_obligation(
                            source_key, match_id, entry, role_id, grants, costs, next_state, result
                         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                        rusqlite::params![
                            settlement.source_key,
                            settlement.match_id,
                            settlement.entry,
                            settlement.role_id,
                            settlement.grants,
                            settlement.costs,
                            settlement.next_timed,
                            settlement.result
                        ],
                    )?;
                }
                Ok(())
            })
            .await
    }

    /// Applies a frozen award and marks it delivered atomically. Returns false
    /// when an earlier attempt already committed the assets.
    pub async fn apply_timed_battle_obligation(
        &self,
        source_key: String,
        award: TimedBattleAward,
    ) -> Result<bool, DbError> {
        self.db
            .write(move |conn| {
                let (obligation_role, delivered, costs): (i64, bool, Vec<u8>) = conn.query_row(
                    "SELECT role_id, delivered, costs FROM timed_battle_obligation WHERE source_key = ?1",
                    [&source_key],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
                if obligation_role != award.role_id {
                    return Err(DbError::EconomyConflict(
                        "timed-battle obligation recipient mismatch".into(),
                    ));
                }
                if delivered {
                    return Ok(false);
                }
                let costs: Vec<(i32, i64)> = if costs.is_empty() {
                    Vec::new()
                } else {
                    serde_json::from_slice(&costs)
                        .map_err(|error| DbError::Commit(format!("invalid timed-battle costs: {error}")))?
                };
                for (entry, count) in costs {
                    let currency_held: Option<i64> = conn
                        .query_row(
                            "SELECT amount FROM currency WHERE role_id = ?1 AND entry = ?2",
                            rusqlite::params![award.role_id, entry],
                            |row| row.get(0),
                        )
                        .optional()?;
                    let held: i64 = if let Some(amount) = currency_held {
                        amount
                    } else {
                        conn.query_row(
                            "SELECT COALESCE(SUM(stack), 0) FROM item
                             WHERE role_id = ?1 AND entry = ?2",
                            rusqlite::params![award.role_id, entry],
                            |row| row.get(0),
                        )?
                    };
                    if count <= 0 || held < count {
                        return Err(DbError::Rejected);
                    }
                }
                let changed = conn.execute(
                    "UPDATE role SET level = ?2, exp = ?3, job_level = ?4, job_exp = ?5
                     WHERE id = ?1",
                    rusqlite::params![
                        award.role_id,
                        award.level,
                        award.exp,
                        award.job_level,
                        award.job_exp
                    ],
                )?;
                if changed != 1 {
                    return Err(DbError::Rejected);
                }
                replace_bag(conn, award.role_id, &award.items, &award.currency)?;
                conn.execute(
                    "UPDATE timed_battle_obligation SET delivered = 1 WHERE source_key = ?1",
                    [&source_key],
                )?;
                Ok(true)
            })
            .await
    }

    pub async fn pending_timed_battle_obligations(
        &self,
        role_id: i64,
    ) -> Result<Vec<TimedBattleObligationRow>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT source_key, match_id, entry, role_id, grants, costs, next_state, result
                     FROM timed_battle_obligation WHERE role_id = ?1 AND delivered = 0
                     ORDER BY match_id, source_key",
                )?;
                let rows = statement
                    .query_map([role_id], |row| {
                        Ok(TimedBattleObligationRow {
                            source_key: row.get(0)?,
                            match_id: row.get(1)?,
                            entry: row.get(2)?,
                            role_id: row.get(3)?,
                            grants: row.get(4)?,
                            costs: row.get(5)?,
                            next_state: row.get(6)?,
                            result: row.get(7)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
    }

    pub async fn mark_timed_battle_obligation_delivered(
        &self,
        source_key: String,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE timed_battle_obligation SET delivered = 1 WHERE source_key = ?1",
                    [source_key],
                )?;
                Ok(())
            })
            .await
    }

    /// Life-job action: bag/currency, task progress, restriction/runtime and the
    /// profession blob either all commit or all roll back.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_life_job_action(
        &self,
        id: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
        task_update: Option<(Option<Vec<u8>>, Vec<u8>)>,
        life_update: Option<LifeStateUpdate>,
        job_update: LifeJobUpdate,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                if let Some((expected, bytes)) = task_update {
                    let changed = conn.execute(
                        "UPDATE role SET task_book = ?2 WHERE id = ?1 AND task_book IS ?3",
                        rusqlite::params![id, bytes, expected],
                    )?;
                    if changed != 1 {
                        return Err(DbError::Commit("task-book revision conflict".into()));
                    }
                }
                if let Some(update) = life_update {
                    write_life_state_in(conn, id, &update)?;
                }
                write_life_job_in(conn, id, &job_update)?;
                replace_bag(conn, id, &items, &currency)?;
                Ok(())
            })
            .await
    }

    /// Atomically reconciles the life profession blob with its restriction and
    /// daily-runtime state after a season/content change.
    pub async fn save_life_job_state(
        &self,
        id: i64,
        life_update: LifeStateUpdate,
        job_update: LifeJobUpdate,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                write_life_state_in(conn, id, &life_update)?;
                write_life_job_in(conn, id, &job_update)?;
                Ok(())
            })
            .await
    }

    pub async fn save_auto_decompose(&self, id: i64, blob: Vec<u8>) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET auto_decompose = ?1 WHERE id = ?2",
                    rusqlite::params![blob, id],
                )?;
                Ok(())
            })
            .await
    }

    /// Persist the four current/history normal/season power values.
    pub async fn save_power_record(&self, id: i64, blob: Vec<u8>) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET power_record = ?1 WHERE id = ?2",
                    rusqlite::params![blob, id],
                )?;
                Ok(())
            })
            .await
    }

    /// Allocated base stats, STR..LUK.
    pub async fn save_stats(&self, id: i64, stats: [i32; 6]) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET stat_str = ?1, stat_agi = ?2, stat_vit = ?3, stat_int = ?4,
                                     stat_dex = ?5, stat_luk = ?6
                     WHERE id = ?7",
                    rusqlite::params![
                        stats[0], stats[1], stats[2], stats[3], stats[4], stats[5], id
                    ],
                )?;
                Ok(())
            })
            .await
    }

    /// Base/job level and EXP in one transaction (`CharacterService.ApplyExp`'s commit).
    pub async fn save_progress(
        &self,
        id: i64,
        level: i32,
        exp: i64,
        job_level: i32,
        job_exp: i64,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET level = ?1, exp = ?2, job_level = ?3, job_exp = ?4
                     WHERE id = ?5",
                    rusqlite::params![level, exp, job_level, job_exp, id],
                )?;
                Ok(())
            })
            .await
    }

    /// Career and job progression after a successful transform, in one transaction.
    pub async fn save_job(
        &self,
        id: i64,
        career: i32,
        job_level: i32,
        job_exp: i64,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET career = ?1, job_level = ?2, job_exp = ?3 WHERE id = ?4",
                    rusqlite::params![career, job_level, job_exp, id],
                )?;
                Ok(())
            })
            .await
    }

    /// The role's bag in pack/sort order (`RoleBagState`).
    pub async fn load_items(&self, role: i64) -> Result<Vec<ItemRow>, DbError> {
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT guid, entry, stack, pack, sort, expire_tm, is_locked, grid, attrs, enchantments,
                            bind_type, bind_expire
                     FROM item WHERE role_id = ?1 ORDER BY pack, sort, guid",
                )?;
                let rows = stmt
                    .query_map([role], |row| {
                        Ok(ItemRow {
                            guid: row.get(0)?,
                            entry: row.get(1)?,
                            stack: row.get(2)?,
                            pack: row.get(3)?,
                            sort: row.get(4)?,
                            expire_tm: row.get(5)?,
                            is_locked: row.get(6)?,
                            grid: row.get(7)?,
                            bind_type: row.get(10)?,
                            bind_expire: row.get(11)?,
                            attrs: row
                                .get::<_, Option<String>>(8)?
                                .and_then(|text| serde_json::from_str(&text).ok())
                                .unwrap_or_default(),
                            enchantments: row
                                .get::<_, Option<String>>(9)?
                                .and_then(|text| serde_json::from_str(&text).ok())
                                .unwrap_or_default(),
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
    }

    /// The role's currency balances (`DBItemsInfo.currency`).
    pub async fn load_currency(&self, role: i64) -> Result<Vec<(i32, i64)>, DbError> {
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT entry, amount FROM currency WHERE role_id = ?1 ORDER BY entry",
                )?;
                let rows = stmt
                    .query_map([role], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
    }

    /// The role's persisted `DBItemsInfo.useTimes` blob.
    pub async fn load_item_use_times(&self, role: i64) -> Result<Option<Vec<u8>>, DbError> {
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT item_use_times FROM role WHERE id = ?1",
                        [role],
                        |row| row.get::<_, Option<Vec<u8>>>(0),
                    )
                    .optional()?
                    .flatten())
            })
            .await
    }

    /// Item consumption, use-count reservation, optional EXP and task progress commit together.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_item_use(
        &self,
        id: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
        use_times: Vec<u8>,
        progress: Option<(i32, i64, i32, i64)>,
        task_update: Option<(Option<Vec<u8>>, Vec<u8>)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                write_item_use_in(
                    conn,
                    id,
                    &items,
                    &currency,
                    &use_times,
                    progress,
                    task_update,
                )
            })
            .await
    }

    /// Item consumption and its optional life-vigor recovery commit together.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_item_use_with_life(
        &self,
        id: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
        use_times: Vec<u8>,
        progress: Option<(i32, i64, i32, i64)>,
        task_update: Option<(Option<Vec<u8>>, Vec<u8>)>,
        life_update: LifeStateUpdate,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                write_life_state_in(conn, id, &life_update)?;
                write_item_use_in(
                    conn,
                    id,
                    &items,
                    &currency,
                    &use_times,
                    progress,
                    task_update,
                )
            })
            .await
    }

    /// Life magic-food consumption commits its profession counter together with
    /// the reconciled life state and the ordinary item-use legs.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_item_use_with_life_job(
        &self,
        id: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
        use_times: Vec<u8>,
        progress: Option<(i32, i64, i32, i64)>,
        task_update: Option<(Option<Vec<u8>>, Vec<u8>)>,
        life_update: LifeStateUpdate,
        job_update: LifeJobUpdate,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                write_life_state_in(conn, id, &life_update)?;
                write_life_job_in(conn, id, &job_update)?;
                write_item_use_in(
                    conn,
                    id,
                    &items,
                    &currency,
                    &use_times,
                    progress,
                    task_update,
                )
            })
            .await
    }

    /// Replaces the stored bag and currency without touching progress (a bag command's
    /// commit, e.g. arranging a pack).
    pub async fn save_bag(
        &self,
        id: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                replace_bag(conn, id, &items, &currency)?;
                Ok(())
            })
            .await
    }

    /// Bag/currency changes and an optional task-book CAS update commit together.
    pub async fn save_bag_with_task(
        &self,
        id: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
        task_update: Option<(Option<Vec<u8>>, Vec<u8>)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                if let Some((expected, bytes)) = task_update {
                    let changed = conn.execute(
                        "UPDATE role SET task_book = ?2 WHERE id = ?1 AND task_book IS ?3",
                        rusqlite::params![id, bytes, expected],
                    )?;
                    if changed != 1 {
                        return Err(DbError::Commit("task-book revision conflict".into()));
                    }
                }
                replace_bag(conn, id, &items, &currency)?;
                Ok(())
            })
            .await
    }

    /// Payment, goods and purchase counters commit together (`ShopService.BuyOneAsync`).
    /// A failed shop update rolls back the entire bag replacement.
    pub async fn save_purchase(
        &self,
        id: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
        shop: Vec<u8>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET shop = ?1 WHERE id = ?2",
                    rusqlite::params![shop, id],
                )?;
                replace_bag(conn, id, &items, &currency)?;
                Ok(())
            })
            .await
    }

    /// Shop assets and their economy receipt commit together. A replayed source key does not
    /// apply the bag/currency/shop replacement a second time.
    pub async fn save_purchase_with_receipt(
        &self,
        id: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
        shop: Vec<u8>,
        receipt: EconomyCommit,
    ) -> Result<EconomyAppend, DbError> {
        self.db
            .write(move |conn| {
                let appended = crate::append_economy_receipt_in(conn, &receipt)?;
                if matches!(appended, EconomyAppend::Replay(_)) {
                    return Ok(appended);
                }
                conn.execute(
                    "UPDATE role SET shop = ?1 WHERE id = ?2",
                    rusqlite::params![shop, id],
                )?;
                replace_bag(conn, id, &items, &currency)?;
                Ok(appended)
            })
            .await
    }

    /// Saves only the equipment-plan/upgrade blob after a bag change pruned deleted GUIDs.
    pub async fn save_equip_plans(&self, id: i64, levels: Vec<u8>) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET equip_levels = ?1 WHERE id = ?2",
                    rusqlite::params![levels, id],
                )?;
                Ok(())
            })
            .await
    }

    /// An equipment upgrade's material payment and grid levels in one transaction. A failed
    /// bag replacement or role update leaves both unchanged (`EquipmentService`'s commit).
    pub async fn save_equip_upgrade(
        &self,
        id: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
        levels: Vec<u8>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET equip_levels = ?1 WHERE id = ?2",
                    rusqlite::params![levels, id],
                )?;
                replace_bag(conn, id, &items, &currency)?;
                Ok(())
            })
            .await
    }

    /// A kill's progress and its drops in one transaction: the level/EXP update, the
    /// replaced bag and the currency balances (`RewardService`'s commit before its packets).
    #[allow(clippy::too_many_arguments)]
    pub async fn save_kill(
        &self,
        id: i64,
        level: i32,
        exp: i64,
        job_level: i32,
        job_exp: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET level = ?1, exp = ?2, job_level = ?3, job_exp = ?4
                     WHERE id = ?5",
                    rusqlite::params![level, exp, job_level, job_exp, id],
                )?;
                conn.execute("DELETE FROM item WHERE role_id = ?1", [id])?;
                for item in &items {
                    let attrs = serialize_json(&item.attrs)?;
                    let enchantments = serialize_json(&item.enchantments)?;
                    conn.execute(
                        "INSERT INTO item
                         (role_id, guid, entry, stack, pack, sort, expire_tm, is_locked, grid, attrs, enchantments,
                          bind_type, bind_expire)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                        rusqlite::params![
                            id,
                            item.guid,
                            item.entry,
                            item.stack,
                            item.pack,
                            item.sort,
                            item.expire_tm,
                            item.is_locked,
                            item.grid,
                            attrs,
                            enchantments,
                            item.bind_type,
                            item.bind_expire,
                        ],
                    )?;
                }
                conn.execute("DELETE FROM currency WHERE role_id = ?1", [id])?;
                for (entry, amount) in &currency {
                    conn.execute(
                        "INSERT INTO currency (role_id, entry, amount) VALUES (?1, ?2, ?3)",
                        rusqlite::params![id, entry, amount],
                    )?;
                }
                Ok(())
            })
            .await
    }

    /// Kill/item-use progression, drops, currency and an optional task-book CAS commit together.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_kill_with_task(
        &self,
        id: i64,
        level: i32,
        exp: i64,
        job_level: i32,
        job_exp: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
        task_update: Option<(Option<Vec<u8>>, Vec<u8>)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                if let Some((expected, bytes)) = task_update {
                    let changed = conn.execute(
                        "UPDATE role SET task_book = ?2 WHERE id = ?1 AND task_book IS ?3",
                        rusqlite::params![id, bytes, expected],
                    )?;
                    if changed != 1 {
                        return Err(DbError::Commit("task-book revision conflict".into()));
                    }
                }
                conn.execute(
                    "UPDATE role SET level = ?1, exp = ?2, job_level = ?3, job_exp = ?4
                     WHERE id = ?5",
                    rusqlite::params![level, exp, job_level, job_exp, id],
                )?;
                replace_bag(conn, id, &items, &currency)?;
                Ok(())
            })
            .await
    }

    /// Kill progression, drops, currency and the economy receipt commit together.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_kill_with_receipt(
        &self,
        id: i64,
        level: i32,
        exp: i64,
        job_level: i32,
        job_exp: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
        receipt: EconomyCommit,
    ) -> Result<EconomyAppend, DbError> {
        self.save_kill_with_task_receipt(
            id, level, exp, job_level, job_exp, items, currency, receipt, None, None, None,
        )
        .await
    }

    /// Kill rewards and an optional task-book CAS update commit with the receipt.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_kill_with_task_receipt(
        &self,
        id: i64,
        level: i32,
        exp: i64,
        job_level: i32,
        job_exp: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
        receipt: EconomyCommit,
        task_update: Option<(Option<Vec<u8>>, Vec<u8>)>,
        mvp_update: Option<MvpInfoUpdate>,
        wild_afk_update: Option<WildAfkUpdate>,
    ) -> Result<EconomyAppend, DbError> {
        self.save_kill_with_growth_progress(
            id,
            level,
            exp,
            job_level,
            job_exp,
            items,
            currency,
            receipt,
            task_update,
            mvp_update,
            wild_afk_update,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn save_kill_with_growth_progress(
        &self,
        id: i64,
        level: i32,
        exp: i64,
        job_level: i32,
        job_exp: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
        receipt: EconomyCommit,
        task_update: Option<(Option<Vec<u8>>, Vec<u8>)>,
        mvp_update: Option<MvpInfoUpdate>,
        wild_afk_update: Option<WildAfkUpdate>,
        growth_update: Option<crate::CharacterGrowthCommit>,
    ) -> Result<EconomyAppend, DbError> {
        self.db
            .write(move |conn| {
                let appended = crate::append_economy_receipt_in(conn, &receipt)?;
                if matches!(appended, EconomyAppend::Replay(_)) {
                    return Ok(appended);
                }
                if let Some((expected, bytes)) = task_update {
                    let changed = conn.execute(
                        "UPDATE role SET task_book = ?2 WHERE id = ?1 AND task_book IS ?3",
                        rusqlite::params![id, bytes, expected],
                    )?;
                    if changed != 1 {
                        return Err(DbError::Commit("task-book revision conflict".into()));
                    }
                }
                if let Some(update) = mvp_update {
                    write_mvp_info_in(conn, &update)?;
                }
                if let Some(update) = wild_afk_update {
                    write_wild_afk_in(conn, id, &update)?;
                }
                if let Some(update) = &growth_update {
                    crate::character_growth::write_growth_in(conn, id, update)?;
                }
                conn.execute(
                    "UPDATE role SET level = ?1, exp = ?2, job_level = ?3, job_exp = ?4
                     WHERE id = ?5",
                    rusqlite::params![level, exp, job_level, job_exp, id],
                )?;
                replace_bag(conn, id, &items, &currency)?;
                Ok(appended)
            })
            .await
    }

    /// Atomically claims mailbox attachments: mailbox CAS, progression, bag and currency
    /// either all commit or all remain unchanged.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_mail_claim(
        &self,
        id: i64,
        expected_mailbox: Option<Vec<u8>>,
        mailbox: Vec<u8>,
        level: i32,
        exp: i64,
        job_level: i32,
        job_exp: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                let exists = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM mailbox WHERE role_id = ?1)",
                    [id],
                    |row| row.get::<_, bool>(0),
                )?;
                let changed = if exists {
                    conn.execute(
                        "UPDATE mailbox SET payload = ?2 WHERE role_id = ?1 AND payload IS ?3",
                        rusqlite::params![id, mailbox, expected_mailbox],
                    )?
                } else if expected_mailbox.is_none() {
                    conn.execute(
                        "INSERT INTO mailbox(role_id, payload) VALUES(?1, ?2)",
                        rusqlite::params![id, mailbox],
                    )?
                } else {
                    0
                };
                if changed != 1 {
                    return Err(DbError::Commit("mailbox revision conflict".into()));
                }
                conn.execute(
                    "UPDATE role SET level = ?1, exp = ?2, job_level = ?3, job_exp = ?4
                     WHERE id = ?5",
                    rusqlite::params![level, exp, job_level, job_exp, id],
                )?;
                replace_bag(conn, id, &items, &currency)?;
                Ok(())
            })
            .await
    }

    /// Loads the opaque skill-plan blob for a role.
    pub async fn load_skill_info(&self, id: i64) -> Result<Option<Vec<u8>>, DbError> {
        self.db
            .read(move |conn| {
                let raw = conn
                    .query_row("SELECT skill_info FROM role WHERE id = ?1", [id], |row| {
                        row.get::<_, Option<Vec<u8>>>(0)
                    })
                    .optional()?
                    .flatten();
                Ok(raw)
            })
            .await
    }

    /// Atomically replaces the skill-plan blob when the prior revision still matches.
    pub async fn save_skill_info(
        &self,
        id: i64,
        expected: Option<Vec<u8>>,
        skill_info: Vec<u8>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE role SET skill_info = ?2 WHERE id = ?1 AND skill_info IS ?3",
                    rusqlite::params![id, skill_info, expected],
                )?;
                if changed != 1 {
                    return Err(DbError::Commit("skill-info revision conflict".into()));
                }
                Ok(())
            })
            .await
    }

    /// Loads the opaque dungeon-progress JSON blob for a role.
    pub async fn load_dungeon_state(&self, id: i64) -> Result<Option<Vec<u8>>, DbError> {
        self.db
            .read(move |conn| {
                let raw = conn
                    .query_row(
                        "SELECT dungeon_state FROM role WHERE id = ?1",
                        [id],
                        |row| row.get::<_, Option<Vec<u8>>>(0),
                    )
                    .optional()?
                    .flatten();
                Ok(raw)
            })
            .await
    }

    /// Loads the role's authoritative `DBPetInfo` roster.
    pub async fn load_pets(&self, id: i64) -> Result<Option<Vec<u8>>, DbError> {
        self.db
            .read(move |conn| {
                let raw = conn
                    .query_row("SELECT pets FROM role WHERE id = ?1", [id], |row| {
                        row.get::<_, Option<Vec<u8>>>(0)
                    })
                    .optional()?
                    .flatten();
                Ok(raw)
            })
            .await
    }

    /// Atomically replaces dungeon progress when the prior revision still matches.
    pub async fn save_dungeon_state(
        &self,
        id: i64,
        expected: Option<Vec<u8>>,
        state: Vec<u8>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE role SET dungeon_state = ?2 WHERE id = ?1 AND dungeon_state IS ?3",
                    rusqlite::params![id, state, expected],
                )?;
                if changed != 1 {
                    return Err(DbError::Commit("dungeon-state revision conflict".into()));
                }
                Ok(())
            })
            .await
    }

    pub async fn load_training_state(&self, id: i64) -> Result<Option<Vec<u8>>, DbError> {
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT training_state FROM role WHERE id = ?1",
                        [id],
                        |row| row.get::<_, Option<Vec<u8>>>(0),
                    )
                    .optional()?
                    .flatten())
            })
            .await
    }

    /// Special-dungeon settlement: role-state CAS, optional quest progress,
    /// bag/currency, realm first-pass and Training records commit together.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_special_dungeon_settlement(
        &self,
        id: i64,
        expected: Option<Vec<u8>>,
        state: Vec<u8>,
        expected_task_book: Option<Vec<u8>>,
        task_book: Option<Vec<u8>>,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
        first_pass: Option<(String, Vec<u8>)>,
        training: Option<(Option<Vec<u8>>, Vec<u8>)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE role SET dungeon_state = ?2 WHERE id = ?1 AND dungeon_state IS ?3",
                    rusqlite::params![id, state, expected],
                )?;
                if changed != 1 {
                    return Err(DbError::Commit("dungeon-state revision conflict".into()));
                }
                if let Some(task_book) = task_book {
                    let changed = conn.execute(
                        "UPDATE role SET task_book = ?2 WHERE id = ?1 AND task_book IS ?3",
                        rusqlite::params![id, task_book, expected_task_book],
                    )?;
                    if changed != 1 {
                        return Err(DbError::Commit(
                            "task-book revision conflict".into(),
                        ));
                    }
                }
                replace_bag(conn, id, &items, &currency)?;
                if let Some((key, value)) = first_pass {
                    conn.execute(
                        "INSERT OR IGNORE INTO server_state(key, value) VALUES(?1, ?2)",
                        rusqlite::params![key, value],
                    )?;
                }
                if let Some((expected_training, next_training)) = training {
                    let changed = conn.execute(
                        "UPDATE role SET training_state = ?2 WHERE id = ?1 AND training_state IS ?3",
                        rusqlite::params![id, next_training, expected_training],
                    )?;
                    if changed != 1 {
                        return Err(DbError::Commit(
                            "training-state revision conflict".into(),
                        ));
                    }
                }
                Ok(())
            })
            .await
    }

    /// Stages a settlement before any asset mutation. Returns the already-staged
    /// payload on conflict so a retry uses the original reward roll.
    pub async fn stage_dungeon_settlement(
        &self,
        run_key: String,
        role_id: i64,
        payload: &DungeonSettlementPayload,
        now: i64,
    ) -> Result<Option<Vec<u8>>, DbError> {
        let bytes =
            serde_json::to_vec(payload).map_err(|error| DbError::Commit(error.to_string()))?;
        self.db
            .write(move |conn| {
                let inserted = conn.execute(
                    "INSERT OR IGNORE INTO dungeon_settlement_journal(run_key, role_id, payload, created)
                     VALUES(?1, ?2, ?3, ?4)",
                    (&run_key, role_id, &bytes, now),
                )?;
                if inserted != 0 {
                    return Ok(None);
                }
                let existing = conn.query_row(
                    "SELECT payload FROM dungeon_settlement_journal WHERE run_key = ?1 AND role_id = ?2",
                    (&run_key, role_id),
                    |row| row.get::<_, Vec<u8>>(0),
                )?;
                Ok(Some(existing))
            })
            .await
    }

    pub async fn pending_dungeon_journal(
        &self,
        role_id: i64,
    ) -> Result<Vec<DungeonJournalRow>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT run_key, role_id, payload, created FROM dungeon_settlement_journal
                     WHERE role_id = ?1 ORDER BY created, run_key",
                )?;
                let rows = statement.query_map([role_id], |row| {
                    Ok(DungeonJournalRow {
                        run_key: row.get(0)?,
                        role_id: row.get(1)?,
                        payload: row.get(2)?,
                        created: row.get(3)?,
                    })
                })?;
                let mut journals = Vec::new();
                for row in rows {
                    journals.push(row?);
                }
                Ok(journals)
            })
            .await
    }

    pub async fn clear_dungeon_journal(&self, run_key: &str, role_id: i64) -> Result<(), DbError> {
        let run_key = run_key.to_owned();
        self.db
            .write(move |conn| {
                conn.execute(
                    "DELETE FROM dungeon_settlement_journal WHERE run_key = ?1 AND role_id = ?2",
                    (run_key, role_id),
                )?;
                Ok(())
            })
            .await
    }

    pub async fn has_dungeon_entitlement(
        &self,
        run_key: &str,
        role_id: i64,
    ) -> Result<bool, DbError> {
        let run_key = run_key.to_owned();
        self.db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM dungeon_entitlement WHERE run_key = ?1 AND role_id = ?2)",
                    (run_key, role_id),
                    |row| row.get(0),
                )?)
            })
            .await
    }

    /// Dungeon record, progression, bag rewards and entitlement commit as one role transaction.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_dungeon_settlement(
        &self,
        id: i64,
        run_key: String,
        settled_at: i64,
        expected_state: Option<Vec<u8>>,
        state: Vec<u8>,
        level: i32,
        exp: i64,
        job_level: i32,
        job_exp: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE role SET dungeon_state = ?3, level = ?4, exp = ?5,
                        job_level = ?6, job_exp = ?7
                     WHERE id = ?1 AND dungeon_state IS ?8",
                    rusqlite::params![
                        id, run_key, state, level, exp, job_level, job_exp, expected_state
                    ],
                )?;
                if changed != 1 {
                    return Err(DbError::Commit(
                        "dungeon settlement revision conflict".into(),
                    ));
                }
                replace_bag(conn, id, &items, &currency)?;
                conn.execute(
                    "INSERT INTO dungeon_entitlement(run_key, role_id, settled_at) VALUES(?1, ?2, ?3)",
                    (run_key, id, settled_at),
                )?;
                Ok(())
            })
            .await
    }

    /// Territory reward outbox: progression, bag and the durable claim marker commit
    /// together. The outbox row is retained so settlement replay cannot regrant it.
    pub async fn save_territory_reward(
        &self,
        zone_id: i32,
        instance_id: i64,
        role_id: i64,
        payload: crate::territory::TerritoryRewardPayload,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE role SET level = ?1, exp = ?2, job_level = ?3, job_exp = ?4 WHERE id = ?5",
                    rusqlite::params![
                        payload.level,
                        payload.exp,
                        payload.job_level,
                        payload.job_exp,
                        role_id
                    ],
                )?;
                if changed != 1 {
                    return Err(DbError::Rejected);
                }
                replace_bag(conn, role_id, &payload.items, &payload.currency)?;
                let claimed = conn.execute(
                    "UPDATE territory_reward SET claimed = 1
                     WHERE zone_id = ?1 AND instance_id = ?2 AND role_id = ?3 AND claimed = 0",
                    (zone_id, instance_id, role_id),
                )?;
                if claimed != 1 {
                    return Err(DbError::Commit("territory reward outbox entry missing or already claimed".into()));
                }
                Ok(())
            })
            .await
    }

    /// Atomically replaces several dungeon-state blobs with per-role revisions.
    pub async fn save_dungeon_states(
        &self,
        updates: Vec<(i64, Option<Vec<u8>>, Vec<u8>)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                for (id, expected, state) in updates {
                    let changed = conn.execute(
                        "UPDATE role SET dungeon_state = ?2 WHERE id = ?1 AND dungeon_state IS ?3",
                        rusqlite::params![id, state, expected],
                    )?;
                    if changed != 1 {
                        return Err(DbError::Commit(format!(
                            "dungeon-state revision conflict for role {id}"
                        )));
                    }
                }
                Ok(())
            })
            .await
    }

    /// Persists a card-plan rename or login repair without replacing the bag.
    pub async fn save_card_plans(&self, id: i64, plans: Vec<u8>) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET card_plans = ?1 WHERE id = ?2",
                    rusqlite::params![plans, id],
                )?;
                Ok(())
            })
            .await
    }

    /// Atomically commits the card layout and its saved plan selection (`CardService`).
    pub async fn save_card_state(
        &self,
        id: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
        plans: Vec<u8>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET card_plans = ?1 WHERE id = ?2",
                    rusqlite::params![plans, id],
                )?;
                replace_bag(conn, id, &items, &currency)?;
                Ok(())
            })
            .await
    }

    /// Talent state and its paid bag/currency changes commit together.
    pub async fn save_talent_upgrade(
        &self,
        id: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
        talents: Vec<u8>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET season_talent = ?1 WHERE id = ?2",
                    rusqlite::params![talents, id],
                )?;
                replace_bag(conn, id, &items, &currency)?;
                Ok(())
            })
            .await
    }

    pub async fn save_new_activity(
        &self,
        id: i64,
        expected: Option<Vec<u8>>,
        activity: Vec<u8>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE role SET new_activity_info = ?2 WHERE id = ?1 AND new_activity_info IS ?3",
                    rusqlite::params![id, activity, expected],
                )?;
                if changed != 1 {
                    return Err(DbError::Commit("new-activity revision conflict".into()));
                }
                Ok(())
            })
            .await
    }

    /// New-activity claim state, progression and rewards commit together.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_new_activity_claim(
        &self,
        id: i64,
        expected: Option<Vec<u8>>,
        activity: Vec<u8>,
        level: i32,
        exp: i64,
        job_level: i32,
        job_exp: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE role SET new_activity_info = ?2 WHERE id = ?1 AND new_activity_info IS ?3",
                    rusqlite::params![id, activity, expected],
                )?;
                if changed != 1 {
                    return Err(DbError::Commit("new-activity revision conflict".into()));
                }
                conn.execute(
                    "UPDATE role SET level = ?1, exp = ?2, job_level = ?3, job_exp = ?4
                     WHERE id = ?5",
                    rusqlite::params![level, exp, job_level, job_exp, id],
                )?;
                replace_bag(conn, id, &items, &currency)?;
                Ok(())
            })
            .await
    }

    pub async fn load_mvp_info(&self, id: i64) -> Result<MvpInfo, DbError> {
        self.db
            .read(move |conn| {
                let info = conn
                    .query_row(
                        "SELECT player_id, first_num, end_num, join_num, team_num, last_time,
                                join_remain, team_remain, first_remain, last_remain
                         FROM mvp_player WHERE player_id = ?1",
                        [id],
                        |row| {
                            Ok(MvpInfo {
                                player_id: row.get(0)?,
                                first_num: row.get(1)?,
                                end_num: row.get(2)?,
                                join_num: row.get(3)?,
                                team_num: row.get(4)?,
                                last_time: row.get(5)?,
                                join_remain: row.get(6)?,
                                team_remain: row.get(7)?,
                                first_remain: row.get(8)?,
                                last_remain: row.get(9)?,
                            })
                        },
                    )
                    .optional()?
                    .unwrap_or(MvpInfo {
                        player_id: id,
                        ..Default::default()
                    });
                Ok(info)
            })
            .await
    }

    /// Atomically replaces one role's MVP counters/banks after a full-state CAS check.
    pub async fn save_mvp_info(&self, update: MvpInfoUpdate) -> Result<(), DbError> {
        self.db
            .write(move |conn| write_mvp_info_in(conn, &update))
            .await
    }

    pub async fn load_activity_epoch(&self, id: i64) -> Result<Option<(i64, i64)>, DbError> {
        self.db
            .read(move |conn| {
                let epoch = conn
                    .query_row(
                        "SELECT daily_epoch, weekly_epoch FROM role_activity_epoch WHERE role_id = ?1",
                        [id],
                        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                    )
                    .optional()?;
                Ok(epoch)
            })
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn save_progression_activity(
        &self,
        id: i64,
        daily: Vec<u8>,
        stage: Vec<u8>,
        growth: Vec<u8>,
        daily_epoch: i64,
        weekly_epoch: i64,
        task_update: Option<(Option<Vec<u8>>, Vec<u8>)>,
        wild_afk_update: Option<WildAfkUpdate>,
        life_update: Option<LifeStateUpdate>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET daily_activity=?1,stage_rewards=?2,growth_class=?3 WHERE id=?4",
                    rusqlite::params![daily, stage, growth, id],
                )?;
                if let Some((expected, bytes)) = task_update {
                    let changed = conn.execute(
                        "UPDATE role SET task_book=?2 WHERE id=?1 AND task_book IS ?3",
                        rusqlite::params![id, bytes, expected],
                    )?;
                    if changed != 1 {
                        return Err(DbError::Commit("task-book revision conflict".into()));
                    }
                }
                if let Some(update) = wild_afk_update {
                    write_wild_afk_in(conn, id, &update)?;
                }
                if let Some(update) = life_update {
                    write_life_state_in(conn, id, &update)?;
                }
                save_activity_epoch_in(conn, id, daily_epoch, weekly_epoch)?;
                Ok(())
            })
            .await
    }

    /// Daily/stage/growth claim state and its rewards commit together.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_progression_activity_claim(
        &self,
        id: i64,
        daily: Vec<u8>,
        stage: Vec<u8>,
        growth: Vec<u8>,
        level: i32,
        exp: i64,
        job_level: i32,
        job_exp: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET daily_activity=?1,stage_rewards=?2,growth_class=?3,
                     level=?4,exp=?5,job_level=?6,job_exp=?7 WHERE id=?8",
                    rusqlite::params![daily, stage, growth, level, exp, job_level, job_exp, id],
                )?;
                replace_bag(conn, id, &items, &currency)?;
                Ok(())
            })
            .await
    }

    /// The active plan's stats and the 5067 plan blob in one transaction
    /// (`CharacterService.CommitStatsAsync`).
    pub async fn save_stats_and_plans(
        &self,
        id: i64,
        stats: [i32; 6],
        plans: Vec<u8>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET stat_str = ?1, stat_agi = ?2, stat_vit = ?3, stat_int = ?4,
                                     stat_dex = ?5, stat_luk = ?6, stat_plans = ?7
                     WHERE id = ?8",
                    rusqlite::params![
                        stats[0], stats[1], stats[2], stats[3], stats[4], stats[5], plans, id
                    ],
                )?;
                Ok(())
            })
            .await
    }
}

/// Upserts the independent daily/weekly rollover epochs inside an existing transaction.
fn write_mvp_info_in(conn: &rusqlite::Connection, update: &MvpInfoUpdate) -> Result<(), DbError> {
    let next = update.next;
    let expected = update.expected;
    let banks = [
        next.join_remain,
        next.team_remain,
        next.first_remain,
        next.last_remain,
    ];
    if banks.iter().any(Option::is_none) && banks.iter().any(Option::is_some)
        || banks.iter().flatten().any(|value| *value < 0)
        || [next.first_num, next.end_num, next.join_num, next.team_num]
            .iter()
            .any(|value| *value < 0)
    {
        return Err(DbError::Commit("invalid MVP counter/bank state".into()));
    }
    let changed = conn.execute(
        "INSERT INTO mvp_player(
            player_id, first_num, end_num, join_num, team_num, last_time,
            join_remain, team_remain, first_remain, last_remain
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(player_id) DO UPDATE SET
            first_num=excluded.first_num, end_num=excluded.end_num,
            join_num=excluded.join_num, team_num=excluded.team_num,
            last_time=excluded.last_time,
            join_remain=excluded.join_remain, team_remain=excluded.team_remain,
            first_remain=excluded.first_remain, last_remain=excluded.last_remain
         WHERE mvp_player.first_num = ?11
           AND mvp_player.end_num = ?12
           AND mvp_player.join_num = ?13
           AND mvp_player.team_num = ?14
           AND mvp_player.last_time = ?15
           AND mvp_player.join_remain IS ?16
           AND mvp_player.team_remain IS ?17
           AND mvp_player.first_remain IS ?18
           AND mvp_player.last_remain IS ?19",
        rusqlite::params![
            next.player_id,
            next.first_num,
            next.end_num,
            next.join_num,
            next.team_num,
            next.last_time,
            next.join_remain,
            next.team_remain,
            next.first_remain,
            next.last_remain,
            expected.first_num,
            expected.end_num,
            expected.join_num,
            expected.team_num,
            expected.last_time,
            expected.join_remain,
            expected.team_remain,
            expected.first_remain,
            expected.last_remain,
        ],
    )?;
    if changed != 1 {
        return Err(DbError::Commit("MVP counter/bank revision conflict".into()));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_item_use_in(
    conn: &rusqlite::Connection,
    id: i64,
    items: &[ItemRow],
    currency: &[(i32, i64)],
    use_times: &[u8],
    progress: Option<(i32, i64, i32, i64)>,
    task_update: Option<(Option<Vec<u8>>, Vec<u8>)>,
) -> Result<(), DbError> {
    if let Some((level, exp, job_level, job_exp)) = progress {
        conn.execute(
            "UPDATE role SET level = ?1, exp = ?2, job_level = ?3, job_exp = ?4 WHERE id = ?5",
            rusqlite::params![level, exp, job_level, job_exp, id],
        )?;
    }
    if let Some((expected, bytes)) = task_update {
        let changed = conn.execute(
            "UPDATE role SET task_book = ?2 WHERE id = ?1 AND task_book IS ?3",
            rusqlite::params![id, bytes, expected],
        )?;
        if changed != 1 {
            return Err(DbError::Commit("task-book revision conflict".into()));
        }
    }
    let changed = conn.execute(
        "UPDATE role SET item_use_times = ?1 WHERE id = ?2",
        rusqlite::params![use_times, id],
    )?;
    if changed != 1 {
        return Err(DbError::Commit("item-use role missing".into()));
    }
    replace_bag(conn, id, items, currency)?;
    Ok(())
}

pub(crate) fn write_wild_afk_in(
    conn: &rusqlite::Connection,
    role_id: i64,
    update: &WildAfkUpdate,
) -> Result<(), DbError> {
    let current: Option<Vec<u8>> = conn
        .query_row(
            "SELECT payload FROM role_wild_afk WHERE role_id = ?1",
            [role_id],
            |row| row.get(0),
        )
        .optional()?;
    if current != update.expected {
        return Err(DbError::Commit("WildAFK revision conflict".into()));
    }
    if current.is_none() {
        conn.execute(
            "INSERT INTO role_wild_afk(role_id, payload) VALUES(?1, ?2)",
            rusqlite::params![role_id, update.next],
        )?;
    } else {
        conn.execute(
            "UPDATE role_wild_afk SET payload = ?1 WHERE role_id = ?2",
            rusqlite::params![update.next, role_id],
        )?;
    }
    Ok(())
}

pub(crate) fn write_life_job_in(
    conn: &rusqlite::Connection,
    role_id: i64,
    update: &LifeJobUpdate,
) -> Result<(), DbError> {
    let current: Option<Vec<u8>> = conn
        .query_row(
            "SELECT payload FROM role_life_job WHERE role_id = ?1",
            [role_id],
            |row| row.get(0),
        )
        .optional()?;
    if current != update.expected {
        return Err(DbError::Commit("life-job revision conflict".into()));
    }
    if current.is_none() {
        conn.execute(
            "INSERT INTO role_life_job(role_id, payload) VALUES(?1, ?2)",
            rusqlite::params![role_id, update.next],
        )?;
    } else {
        conn.execute(
            "UPDATE role_life_job SET payload = ?1 WHERE role_id = ?2",
            rusqlite::params![update.next, role_id],
        )?;
    }
    Ok(())
}

pub(crate) fn write_timed_battle_in(
    conn: &rusqlite::Connection,
    role_id: i64,
    update: &TimedBattleUpdate,
) -> Result<(), DbError> {
    let current: Option<Vec<u8>> = conn
        .query_row(
            "SELECT payload FROM role_timed_battle WHERE role_id = ?1",
            [role_id],
            |row| row.get(0),
        )
        .optional()?;
    if current != update.expected {
        return Err(DbError::Commit("timed-battle revision conflict".into()));
    }
    if current.is_none() {
        conn.execute(
            "INSERT INTO role_timed_battle(role_id, payload) VALUES(?1, ?2)",
            rusqlite::params![role_id, update.next],
        )?;
    } else {
        conn.execute(
            "UPDATE role_timed_battle SET payload = ?1 WHERE role_id = ?2",
            rusqlite::params![update.next, role_id],
        )?;
    }
    Ok(())
}

pub(crate) fn write_life_state_in(
    conn: &rusqlite::Connection,
    role_id: i64,
    update: &LifeStateUpdate,
) -> Result<(), DbError> {
    let current: Option<(Vec<u8>, Vec<u8>)> = conn
        .query_row(
            "SELECT restrict_payload, runtime_payload FROM role_life WHERE role_id = ?1",
            [role_id],
            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?;
    if current != update.expected {
        return Err(DbError::Commit("life-state revision conflict".into()));
    }
    if current.is_none() {
        conn.execute(
            "INSERT INTO role_life(role_id, restrict_payload, runtime_payload) VALUES(?1, ?2, ?3)",
            rusqlite::params![role_id, update.restrict, update.runtime],
        )?;
    } else {
        conn.execute(
            "UPDATE role_life SET restrict_payload = ?1, runtime_payload = ?2 WHERE role_id = ?3",
            rusqlite::params![update.restrict, update.runtime, role_id],
        )?;
    }
    Ok(())
}

pub fn save_activity_epoch_in(
    conn: &rusqlite::Connection,
    role_id: i64,
    daily_epoch: i64,
    weekly_epoch: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO role_activity_epoch(role_id, daily_epoch, weekly_epoch) VALUES(?1, ?2, ?3)
         ON CONFLICT(role_id) DO UPDATE SET daily_epoch=excluded.daily_epoch, weekly_epoch=excluded.weekly_epoch",
        rusqlite::params![role_id, daily_epoch, weekly_epoch],
    )?;
    Ok(())
}

pub(crate) fn replace_bag(
    conn: &rusqlite::Connection,
    id: i64,
    items: &[ItemRow],
    currency: &[(i32, i64)],
) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM item WHERE role_id = ?1", [id])?;
    for item in items {
        let attrs = serialize_json(&item.attrs)?;
        let enchantments = serialize_json(&item.enchantments)?;
        conn.execute(
            "INSERT INTO item
             (role_id, guid, entry, stack, pack, sort, expire_tm, is_locked, grid, attrs, enchantments,
              bind_type, bind_expire)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            rusqlite::params![
                id,
                item.guid,
                item.entry,
                item.stack,
                item.pack,
                item.sort,
                item.expire_tm,
                item.is_locked,
                item.grid,
                attrs,
                enchantments,
                item.bind_type,
                item.bind_expire,
            ],
        )?;
    }
    conn.execute("DELETE FROM currency WHERE role_id = ?1", [id])?;
    for (entry, amount) in currency {
        conn.execute(
            "INSERT INTO currency (role_id, entry, amount) VALUES (?1, ?2, ?3)",
            rusqlite::params![id, entry, amount],
        )?;
    }
    Ok(())
}

fn serialize_json<T: serde::Serialize>(value: &T) -> rusqlite::Result<String> {
    serde_json::to_string(value)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod purchase_tests {
    use super::*;
    use crate::DbConfig;

    #[tokio::test]
    async fn item_use_count_and_assets_commit_or_roll_back_together() {
        let dir = std::env::temp_dir().join(format!(
            "ro3-item-use-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let store = RoleStore::new(db.clone(), 6);
        let role = store
            .create(NewRole {
                account: "user",
                area: 1,
                name: "User",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        let item = ItemRow {
            guid: 1,
            entry: 501,
            stack: 2,
            pack: 1,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        };
        store
            .save_item_use(
                role.id,
                vec![item.clone()],
                vec![(7, 5)],
                vec![8, 0, 1],
                None,
                None,
            )
            .await
            .unwrap();
        db.write(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_item_use BEFORE UPDATE OF item_use_times ON role
                 BEGIN SELECT RAISE(ABORT, 'item use rollback test'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(store
            .save_item_use(
                role.id,
                vec![ItemRow {
                    stack: 1,
                    ..item.clone()
                }],
                vec![(7, 4)],
                vec![8, 0, 2],
                Some((2, 10, 1, 5)),
                None,
            )
            .await
            .is_err());
        assert_eq!(store.load_items(role.id).await.unwrap(), vec![item.clone()]);
        assert_eq!(store.load_currency(role.id).await.unwrap(), vec![(7, 5)]);
        assert_eq!(
            store.load_item_use_times(role.id).await.unwrap(),
            Some(vec![8, 0, 1])
        );
        assert_eq!(store.get(role.id).await.unwrap().unwrap().level, 1);
        db.write(|conn| {
            conn.execute_batch("DROP TRIGGER fail_item_use;")?;
            Ok(())
        })
        .await
        .unwrap();
        store
            .save_item_use(
                role.id,
                vec![ItemRow { stack: 1, ..item }],
                vec![(7, 4)],
                vec![8, 0, 2],
                Some((2, 10, 1, 5)),
                None,
            )
            .await
            .unwrap();
        assert_eq!(store.load_items(role.id).await.unwrap()[0].stack, 1);
        assert_eq!(store.load_currency(role.id).await.unwrap(), vec![(7, 4)]);
        assert_eq!(
            store.load_item_use_times(role.id).await.unwrap(),
            Some(vec![8, 0, 2])
        );
        let progress = store.get(role.id).await.unwrap().unwrap();
        assert_eq!(
            (
                progress.level,
                progress.exp,
                progress.job_level,
                progress.job_exp
            ),
            (2, 10, 1, 5)
        );
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn purchase_commit_rolls_back_bag_currency_and_shop_together() {
        let dir = std::env::temp_dir().join(format!(
            "ro3-shop-rollback-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let store = RoleStore::new(db.clone(), 6);
        let role = store
            .create(NewRole {
                account: "shopper",
                area: 1,
                name: "Shopper",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        let item = ItemRow {
            guid: 1,
            entry: 501,
            stack: 1,
            pack: 1,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        };
        store
            .save_purchase(
                role.id,
                vec![item.clone()],
                vec![(1, 50)],
                br#"{"bought":{}}"#.to_vec(),
            )
            .await
            .unwrap();
        db.write(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_shop BEFORE UPDATE OF shop ON role
                 BEGIN SELECT RAISE(ABORT, 'shop rollback test'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(store
            .save_purchase(
                role.id,
                vec![ItemRow {
                    stack: 4,
                    ..item.clone()
                }],
                vec![(1, 10)],
                br#"{"bought":{"9801":{"count":1,"period":"20261211"}}}"#.to_vec(),
            )
            .await
            .is_err());
        assert_eq!(store.load_items(role.id).await.unwrap(), vec![item.clone()]);
        assert_eq!(store.load_currency(role.id).await.unwrap(), vec![(1, 50)]);
        assert_eq!(
            store.get(role.id).await.unwrap().unwrap().shop,
            Some(br#"{"bought":{}}"#.to_vec())
        );
        db.write(|conn| {
            conn.execute_batch("DROP TRIGGER fail_shop;")?;
            Ok(())
        })
        .await
        .unwrap();
        store
            .save_purchase(
                role.id,
                vec![ItemRow { stack: 4, ..item }],
                vec![(1, 10)],
                br#"{"bought":{"9801":{"count":1,"period":"20261211"}}}"#.to_vec(),
            )
            .await
            .unwrap();
        assert_eq!(store.load_items(role.id).await.unwrap()[0].stack, 4);
        assert_eq!(store.load_currency(role.id).await.unwrap(), vec![(1, 10)]);
        assert!(
            store
                .get(role.id)
                .await
                .unwrap()
                .unwrap()
                .shop
                .unwrap()
                .len()
                > 20
        );
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn purchase_receipt_commits_with_assets_and_replay_does_not_reapply() {
        let dir = std::env::temp_dir().join(format!(
            "ro3-shop-receipt-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let store = RoleStore::new(db.clone(), 6);
        let role = store
            .create(NewRole {
                account: "shopper",
                area: 1,
                name: "Shopper",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        let item = ItemRow {
            guid: 1,
            entry: 501,
            stack: 1,
            pack: 1,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        };
        let receipt = EconomyCommit {
            operation_id: "shop-receipt-1".into(),
            actor_account: role.account.clone(),
            actor_role: role.id,
            command_kind: "cd13a/npc-shop-buy".into(),
            request_fingerprint: "request".into(),
            source_key: "shop:1:1".into(),
            intent_hash: "intent".into(),
            intent_payload: b"{}".to_vec(),
            outcome: b"{}".to_vec(),
            child_receipts: Vec::new(),
            before_revisions: "[]".into(),
            after_revisions: "[]".into(),
            leg_count: 3,
            effective_utc_ms: 1,
        };
        assert!(matches!(
            store
                .save_purchase_with_receipt(
                    role.id,
                    vec![item.clone()],
                    vec![(1, 50)],
                    br#"{"bought":{}}"#.to_vec(),
                    receipt.clone(),
                )
                .await
                .unwrap(),
            EconomyAppend::Committed(_)
        ));
        assert!(matches!(
            store
                .save_purchase_with_receipt(
                    role.id,
                    vec![ItemRow {
                        stack: 9,
                        ..item.clone()
                    }],
                    vec![(1, 0)],
                    br#"{"bought":{"x":1}}"#.to_vec(),
                    receipt,
                )
                .await
                .unwrap(),
            EconomyAppend::Replay(_)
        ));
        assert_eq!(store.load_items(role.id).await.unwrap(), vec![item]);
        assert_eq!(store.load_currency(role.id).await.unwrap(), vec![(1, 50)]);
        let count: i64 = db
            .read(|conn| {
                Ok(
                    conn.query_row("SELECT COUNT(*) FROM operation_receipt", [], |row| {
                        row.get(0)
                    })?,
                )
            })
            .await
            .unwrap();
        assert_eq!(count, 1);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn daily_rollover_commits_afk_and_life_state_or_rolls_everything_back() {
        let dir = std::env::temp_dir().join(format!(
            "ro3roles-daily-content-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let store = RoleStore::new(db.clone(), 6);
        let role = store
            .create(NewRole {
                account: "daily-content",
                area: 1,
                name: "DailyContent",
                sex: 1,
                career: 1000,
                hair: 1,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        store
            .save_wild_afk(
                role.id,
                WildAfkUpdate {
                    expected: None,
                    next: vec![1],
                },
            )
            .await
            .unwrap();
        store
            .save_life_state(
                role.id,
                LifeStateUpdate {
                    expected: None,
                    restrict: vec![2],
                    runtime: vec![3],
                },
            )
            .await
            .unwrap();
        store
            .save_progression_activity(
                role.id,
                b"daily-1".to_vec(),
                b"stage".to_vec(),
                b"growth".to_vec(),
                10,
                10,
                None,
                Some(WildAfkUpdate {
                    expected: Some(vec![1]),
                    next: vec![4],
                }),
                Some(LifeStateUpdate {
                    expected: Some((vec![2], vec![3])),
                    restrict: vec![5],
                    runtime: vec![6],
                }),
            )
            .await
            .unwrap();
        assert_eq!(store.load_wild_afk(role.id).await.unwrap(), Some(vec![4]));
        assert_eq!(
            store.load_life_state(role.id).await.unwrap(),
            Some((vec![5], vec![6]))
        );
        assert!(store
            .save_progression_activity(
                role.id,
                b"daily-2".to_vec(),
                b"stage".to_vec(),
                b"growth".to_vec(),
                11,
                11,
                None,
                Some(WildAfkUpdate {
                    expected: None,
                    next: vec![7],
                }),
                Some(LifeStateUpdate {
                    expected: Some((vec![5], vec![6])),
                    restrict: vec![8],
                    runtime: vec![9],
                }),
            )
            .await
            .is_err());
        let daily: Vec<u8> = db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT daily_activity FROM role WHERE id = ?1",
                    [role.id],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(daily, b"daily-1");
        assert_eq!(store.load_wild_afk(role.id).await.unwrap(), Some(vec![4]));
        assert_eq!(
            store.load_life_state(role.id).await.unwrap(),
            Some((vec![5], vec![6]))
        );
    }

    #[tokio::test]
    async fn schema_twelve_upgrade_adds_shop_and_parties_without_replacing_roles() {
        let dir = std::env::temp_dir().join(format!(
            "ro3-shop-migration-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let path = dir.join("prontera.db");
        let db = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        let store = RoleStore::new(db.clone(), 6);
        let role = store
            .create(NewRole {
                account: "shopper",
                area: 1,
                name: "Shopper",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        db.write(|conn| {
            conn.execute_batch(
                "DROP TABLE party_member; DROP TABLE party; \
                 ALTER TABLE role DROP COLUMN shop; PRAGMA user_version = 12;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        drop(db);
        let db = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        let store = RoleStore::new(db, 6);
        let migrated = store.get(role.id).await.unwrap().unwrap();
        assert_eq!(migrated.name, "Shopper");
        assert_eq!(migrated.shop, None);
        let version = store
            .db
            .read(|conn| Ok(conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))?))
            .await
            .unwrap();
        assert_eq!(version, crate::SCHEMA_VERSION);
        let party_tables = store
            .db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM sqlite_master \
                     WHERE type = 'table' AND name IN ('party', 'party_member')",
                    [],
                    |row| row.get::<_, i32>(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(party_tables, 2);
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DbConfig;

    #[tokio::test]
    async fn wild_afk_blob_persists_and_rejects_stale_revisions() {
        let dir = std::env::temp_dir().join(format!(
            "ro3roles-wild-afk-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let store = RoleStore::new(db, 6);
        let role = store
            .create(NewRole {
                account: "afk",
                area: 1,
                name: "Afk",
                sex: 1,
                career: 1000,
                hair: 1,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        assert_eq!(store.load_wild_afk(role.id).await.unwrap(), None);
        assert!(store
            .save_wild_afk(
                role.id,
                WildAfkUpdate {
                    expected: Some(vec![7]),
                    next: vec![9],
                },
            )
            .await
            .is_err());
        store
            .save_wild_afk(
                role.id,
                WildAfkUpdate {
                    expected: None,
                    next: vec![1, 2, 3],
                },
            )
            .await
            .unwrap();
        assert_eq!(
            store.load_wild_afk(role.id).await.unwrap(),
            Some(vec![1, 2, 3])
        );
        assert!(store
            .save_wild_afk(
                role.id,
                WildAfkUpdate {
                    expected: None,
                    next: vec![9],
                },
            )
            .await
            .is_err());
        assert_eq!(
            store.load_wild_afk(role.id).await.unwrap(),
            Some(vec![1, 2, 3])
        );
        store
            .save_wild_afk(
                role.id,
                WildAfkUpdate {
                    expected: Some(vec![1, 2, 3]),
                    next: vec![4, 5],
                },
            )
            .await
            .unwrap();
        assert_eq!(
            store.load_wild_afk(role.id).await.unwrap(),
            Some(vec![4, 5])
        );
    }

    #[tokio::test]
    async fn timed_battle_blob_is_revisioned_and_obligations_survive_until_delivery() {
        let dir = std::env::temp_dir().join(format!(
            "ro3roles-timed-battle-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let store = RoleStore::new(db.clone(), 6);
        let role = store
            .create(NewRole {
                account: "rift",
                area: 1,
                name: "Rift",
                sex: 1,
                career: 1000,
                hair: 1,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        assert_eq!(store.load_timed_battle(role.id).await.unwrap(), None);
        store
            .save_timed_battle(
                role.id,
                TimedBattleUpdate {
                    expected: None,
                    next: br#"{"OnePieceExtraUsed":1}"#.to_vec(),
                },
            )
            .await
            .unwrap();
        assert!(store
            .save_timed_battle(
                role.id,
                TimedBattleUpdate {
                    expected: None,
                    next: vec![9],
                },
            )
            .await
            .is_err());
        assert_eq!(
            store.load_timed_battle(role.id).await.unwrap(),
            Some(br#"{"OnePieceExtraUsed":1}"#.to_vec())
        );
        let role_id = role.id;
        db.write(move |conn| {
            conn.execute(
                "INSERT INTO timed_battle_obligation(
                    source_key, match_id, entry, role_id, grants, costs, next_state, result
                 ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                rusqlite::params![
                    "timed_battle/onepiece/1/100000001",
                    1_i64,
                    3200101_i32,
                    role_id,
                    vec![1_u8],
                    vec![2_u8],
                    vec![3_u8],
                    vec![4_u8]
                ],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let pending = store
            .pending_timed_battle_obligations(role.id)
            .await
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].grants, vec![1]);
        store
            .mark_timed_battle_obligation_delivered(pending[0].source_key.clone())
            .await
            .unwrap();
        assert!(store
            .pending_timed_battle_obligations(role.id)
            .await
            .unwrap()
            .is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn onepiece_multi_role_settlement_rolls_back_replays_and_survives_store_reopen() {
        let dir = std::env::temp_dir().join(format!(
            "ro3roles-onepiece-atomic-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let store = RoleStore::new(db.clone(), 6);
        let mut roles = Vec::new();
        for index in 0..2 {
            roles.push(
                store
                    .create(NewRole {
                        account: if index == 0 { "rift-a" } else { "rift-b" },
                        area: 1,
                        name: if index == 0 { "RiftA" } else { "RiftB" },
                        sex: 1,
                        career: 1000,
                        hair: 1,
                        spawn: Spawn::default(),
                    })
                    .await
                    .unwrap(),
            );
        }
        store
            .save_timed_battle(
                roles[1].id,
                TimedBattleUpdate {
                    expected: None,
                    next: br#"{"OnePieceExtraUsed":4}"#.to_vec(),
                },
            )
            .await
            .unwrap();
        let settlement = |role: &RoleRow, source: &str, expected: Option<Vec<u8>>, used: i32| {
            OnePieceSettlement {
                source_key: source.into(),
                match_id: 9,
                entry: 3200101,
                role_id: role.id,
                expected_timed: expected,
                next_timed: format!(r#"{{"OnePieceExtraUsed":{used}}}"#).into_bytes(),
                expected_task: None,
                next_task: None,
                grants: b"[[501,1]]".to_vec(),
                costs: Vec::new(),
                result: vec![1, 2, 3],
            }
        };
        let first = settlement(&roles[0], "timed_battle/onepiece/9/1/1000/1", None, 1);
        let stale_second = settlement(&roles[1], "timed_battle/onepiece/9/1/1000/2", None, 5);
        assert!(store
            .save_onepiece_settlements(vec![first.clone(), stale_second])
            .await
            .is_err());
        assert_eq!(store.load_timed_battle(roles[0].id).await.unwrap(), None);
        assert!(store
            .pending_timed_battle_obligations(roles[0].id)
            .await
            .unwrap()
            .is_empty());
        assert!(store.load_currency(roles[0].id).await.unwrap().is_empty());

        let second = settlement(
            &roles[1],
            "timed_battle/onepiece/9/1/1000/2",
            Some(br#"{"OnePieceExtraUsed":4}"#.to_vec()),
            5,
        );
        let committed = vec![first.clone(), second.clone()];
        store
            .save_onepiece_settlements(committed.clone())
            .await
            .unwrap();
        let reopened = RoleStore::new(db, 6);
        reopened.save_onepiece_settlements(committed).await.unwrap();
        for (role, used) in roles.iter().zip([1, 5]) {
            assert_eq!(
                reopened.load_timed_battle(role.id).await.unwrap(),
                Some(format!(r#"{{"OnePieceExtraUsed":{used}}}"#).into_bytes())
            );
            assert!(reopened.load_currency(role.id).await.unwrap().is_empty());
            assert_eq!(
                reopened
                    .pending_timed_battle_obligations(role.id)
                    .await
                    .unwrap()
                    .len(),
                1
            );
        }
        let award = |role: &RoleRow| TimedBattleAward {
            role_id: role.id,
            level: 45,
            exp: 12,
            job_level: 2,
            job_exp: 3,
            items: Vec::new(),
            currency: vec![(7, 50)],
        };
        assert!(reopened
            .apply_timed_battle_obligation(first.source_key.clone(), award(&roles[1]))
            .await
            .is_err());
        assert!(reopened
            .apply_timed_battle_obligation(first.source_key.clone(), award(&roles[0]))
            .await
            .unwrap());
        assert!(!reopened
            .apply_timed_battle_obligation(first.source_key.clone(), award(&roles[0]))
            .await
            .unwrap());
        assert!(reopened
            .apply_timed_battle_obligation(second.source_key.clone(), award(&roles[1]))
            .await
            .unwrap());
        for role in &roles {
            assert_eq!(
                reopened.load_currency(role.id).await.unwrap(),
                vec![(7, 50)]
            );
            assert!(reopened
                .pending_timed_battle_obligations(role.id)
                .await
                .unwrap()
                .is_empty());
        }
        let currency_cost = OnePieceSettlement {
            source_key: "timed_battle/survivor/9/1/1000/3".into(),
            match_id: 9,
            entry: 2,
            role_id: roles[0].id,
            expected_timed: Some(br#"{"OnePieceExtraUsed":1}"#.to_vec()),
            next_timed: br#"{"OnePieceExtraUsed":1}"#.to_vec(),
            expected_task: None,
            next_task: None,
            grants: Vec::new(),
            costs: b"[[7,10]]".to_vec(),
            result: vec![4, 5, 6],
        };
        store
            .save_onepiece_settlements(vec![currency_cost.clone()])
            .await
            .unwrap();
        assert!(store
            .apply_timed_battle_obligation(
                currency_cost.source_key.clone(),
                TimedBattleAward {
                    role_id: roles[0].id,
                    level: 45,
                    exp: 12,
                    job_level: 2,
                    job_exp: 3,
                    items: Vec::new(),
                    currency: vec![(7, 40)],
                },
            )
            .await
            .unwrap());
        assert_eq!(
            store.load_currency(roles[0].id).await.unwrap(),
            vec![(7, 40)]
        );
        assert!(store
            .pending_timed_battle_obligations(roles[0].id)
            .await
            .unwrap()
            .is_empty());
        let insufficient_currency_cost = OnePieceSettlement {
            source_key: "timed_battle/survivor/9/1/1000/4".into(),
            expected_timed: Some(br#"{"OnePieceExtraUsed":1}"#.to_vec()),
            next_timed: br#"{"OnePieceExtraUsed":1}"#.to_vec(),
            match_id: 9,
            entry: 2,
            role_id: roles[0].id,
            expected_task: None,
            next_task: None,
            grants: Vec::new(),
            costs: b"[[7,50]]".to_vec(),
            result: vec![4, 5, 6],
        };
        store
            .save_onepiece_settlements(vec![insufficient_currency_cost.clone()])
            .await
            .unwrap();
        store
            .apply_timed_battle_obligation(
                insufficient_currency_cost.source_key.clone(),
                TimedBattleAward {
                    role_id: roles[0].id,
                    level: 45,
                    exp: 12,
                    job_level: 2,
                    job_exp: 3,
                    items: Vec::new(),
                    currency: vec![(7, 90)],
                },
            )
            .await
            .unwrap_err();
        assert_eq!(
            store.load_timed_battle(roles[0].id).await.unwrap(),
            Some(br#"{"OnePieceExtraUsed":1}"#.to_vec())
        );
        assert_eq!(
            store
                .db()
                .read({
                    let source_key = insufficient_currency_cost.source_key.clone();
                    move |conn| {
                        Ok(conn.query_row(
                            "SELECT costs, delivered FROM timed_battle_obligation WHERE source_key = ?1",
                            rusqlite::params![source_key],
                            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, bool>(1)?)),
                        )?)
                    }
                })
                .await
                .unwrap(),
            (b"[[7,50]]".to_vec(), false)
        );
        assert_eq!(
            store.load_currency(roles[0].id).await.unwrap(),
            vec![(7, 40)]
        );
        assert_eq!(
            store
                .pending_timed_battle_obligations(roles[0].id)
                .await
                .unwrap()
                .len(),
            1
        );
        let mut conflict = first;
        conflict.result = vec![9];
        assert!(reopened
            .save_onepiece_settlements(vec![conflict])
            .await
            .is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn wild_afk_conflict_rolls_back_kill_receipt_progress_and_bag() {
        let dir = std::env::temp_dir().join(format!(
            "ro3roles-wild-afk-kill-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let store = RoleStore::new(db.clone(), 6);
        let role = store
            .create(NewRole {
                account: "afk-kill",
                area: 1,
                name: "AfkKill",
                sex: 1,
                career: 1000,
                hair: 1,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        let original = ItemRow {
            guid: 1,
            entry: 501,
            stack: 1,
            pack: 1,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        };
        store
            .save_kill(role.id, 1, 0, 1, 0, vec![original.clone()], vec![(1, 5)])
            .await
            .unwrap();
        let receipt = EconomyCommit {
            operation_id: "kill-afk-1".into(),
            actor_account: role.account.clone(),
            actor_role: role.id,
            command_kind: "cd13a/kill-reward".into(),
            request_fingerprint: "request".into(),
            source_key: "kill:afk:1".into(),
            intent_hash: "intent".into(),
            intent_payload: b"{}".to_vec(),
            outcome: b"{}".to_vec(),
            child_receipts: Vec::new(),
            before_revisions: "[]".into(),
            after_revisions: "[]".into(),
            leg_count: 3,
            effective_utc_ms: 1,
        };
        assert!(store
            .save_kill_with_task_receipt(
                role.id,
                2,
                10,
                2,
                20,
                Vec::new(),
                vec![(1, 9)],
                receipt,
                None,
                None,
                Some(WildAfkUpdate {
                    expected: Some(vec![7]),
                    next: vec![8],
                }),
            )
            .await
            .is_err());
        let saved = store.get(role.id).await.unwrap().unwrap();
        assert_eq!(
            (saved.level, saved.exp, saved.job_level, saved.job_exp),
            (1, 0, 1, 0)
        );
        assert_eq!(store.load_items(role.id).await.unwrap(), vec![original]);
        assert_eq!(store.load_currency(role.id).await.unwrap(), vec![(1, 5)]);
        assert_eq!(store.load_wild_afk(role.id).await.unwrap(), None);
        let receipts: i64 = db
            .read(|conn| {
                Ok(
                    conn.query_row("SELECT COUNT(*) FROM operation_receipt", [], |row| {
                        row.get(0)
                    })?,
                )
            })
            .await
            .unwrap();
        assert_eq!(receipts, 0);
    }

    #[tokio::test]
    async fn life_state_blobs_persist_and_reject_stale_revisions() {
        let dir = std::env::temp_dir().join(format!(
            "ro3roles-life-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let store = RoleStore::new(db, 6);
        let role = store
            .create(NewRole {
                account: "life",
                area: 1,
                name: "Life",
                sex: 1,
                career: 1000,
                hair: 1,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        assert_eq!(store.load_life_state(role.id).await.unwrap(), None);
        store
            .save_life_state(
                role.id,
                LifeStateUpdate {
                    expected: None,
                    restrict: vec![1, 2],
                    runtime: vec![3, 4],
                },
            )
            .await
            .unwrap();
        assert_eq!(
            store.load_life_state(role.id).await.unwrap(),
            Some((vec![1, 2], vec![3, 4]))
        );
        assert!(store
            .save_life_state(
                role.id,
                LifeStateUpdate {
                    expected: None,
                    restrict: vec![9],
                    runtime: vec![9],
                },
            )
            .await
            .is_err());
        store
            .save_life_state(
                role.id,
                LifeStateUpdate {
                    expected: Some((vec![1, 2], vec![3, 4])),
                    restrict: vec![5],
                    runtime: vec![6],
                },
            )
            .await
            .unwrap();
        assert_eq!(
            store.load_life_state(role.id).await.unwrap(),
            Some((vec![5], vec![6]))
        );
    }

    #[tokio::test]
    async fn life_job_blob_and_combined_action_are_atomic_and_revisioned() {
        let dir = std::env::temp_dir().join(format!(
            "ro3roles-life-job-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let store = RoleStore::new(db, 6);
        let role = store
            .create(NewRole {
                account: "life-job",
                area: 1,
                name: "LifeJob",
                sex: 1,
                career: 1000,
                hair: 1,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        assert_eq!(store.load_life_job(role.id).await.unwrap(), None);
        store
            .save_life_job(
                role.id,
                LifeJobUpdate {
                    expected: None,
                    next: vec![1, 2],
                },
            )
            .await
            .unwrap();
        assert!(store
            .save_life_job(
                role.id,
                LifeJobUpdate {
                    expected: None,
                    next: vec![9],
                },
            )
            .await
            .is_err());
        store
            .save_life_state(
                role.id,
                LifeStateUpdate {
                    expected: None,
                    restrict: vec![3],
                    runtime: vec![4],
                },
            )
            .await
            .unwrap();
        let item = ItemRow {
            guid: 1,
            entry: 501,
            stack: 2,
            pack: 1,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        };
        let stale = store
            .save_life_job_action(
                role.id,
                vec![item.clone()],
                vec![(407, 7)],
                None,
                Some(LifeStateUpdate {
                    expected: Some((vec![3], vec![4])),
                    restrict: vec![5],
                    runtime: vec![6],
                }),
                LifeJobUpdate {
                    expected: None,
                    next: vec![7],
                },
            )
            .await;
        assert!(stale.is_err());
        assert!(store.load_items(role.id).await.unwrap().is_empty());
        assert_eq!(
            store.load_life_job(role.id).await.unwrap(),
            Some(vec![1, 2])
        );
        assert_eq!(
            store.load_life_state(role.id).await.unwrap(),
            Some((vec![3], vec![4]))
        );
        store
            .save_life_job_action(
                role.id,
                vec![item.clone()],
                vec![(407, 7)],
                None,
                Some(LifeStateUpdate {
                    expected: Some((vec![3], vec![4])),
                    restrict: vec![5],
                    runtime: vec![6],
                }),
                LifeJobUpdate {
                    expected: Some(vec![1, 2]),
                    next: vec![7],
                },
            )
            .await
            .unwrap();
        assert_eq!(store.load_items(role.id).await.unwrap(), vec![item]);
        assert_eq!(store.load_currency(role.id).await.unwrap(), vec![(407, 7)]);
        assert_eq!(store.load_life_job(role.id).await.unwrap(), Some(vec![7]));
        assert_eq!(
            store.load_life_state(role.id).await.unwrap(),
            Some((vec![5], vec![6]))
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn creates_and_reads_a_role() {
        let dir =
            std::env::temp_dir().join(format!("ro3roles-{}-{}", std::process::id(), now_secs()));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let store = RoleStore::new(db, 6);
        let role = store
            .create(NewRole {
                account: "player1",
                area: 1,
                name: "Hero",
                sex: 1,
                career: 1000,
                hair: 7,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        assert_eq!(role.name, "Hero");
        assert_eq!(role.scene_entry, SPAWN_SCENE_ENTRY);
        assert_eq!(role.stats, [1, 1, 1, 1, 1, 1]);
        assert_eq!(role.exp, 0);
        assert_eq!(role.job_level, 1);
        assert_eq!(role.job_exp, 0);
        assert_eq!(role.bonus_points, 0);
        assert_eq!(role.stat_plans, None);
        store.save_stats(role.id, [9, 8, 7, 6, 5, 4]).await.unwrap();
        assert_eq!(
            store.get(role.id).await.unwrap().unwrap().stats,
            [9, 8, 7, 6, 5, 4]
        );
        store
            .save_stats_and_plans(role.id, [2, 3, 4, 5, 6, 7], vec![1, 2, 3])
            .await
            .unwrap();
        let saved = store.get(role.id).await.unwrap().unwrap();
        assert_eq!(saved.stats, [2, 3, 4, 5, 6, 7]);
        assert_eq!(saved.stat_plans, Some(vec![1, 2, 3]));
        store
            .save_auto_decompose(role.id, vec![4, 5, 6])
            .await
            .unwrap();
        assert_eq!(
            store.get(role.id).await.unwrap().unwrap().auto_decompose,
            Some(vec![4, 5, 6])
        );
        store
            .save_power_record(role.id, vec![7, 8, 9])
            .await
            .unwrap();
        assert_eq!(
            store.get(role.id).await.unwrap().unwrap().power_record,
            Some(vec![7, 8, 9])
        );
        store
            .save_card_plans(role.id, vec![10, 11, 12])
            .await
            .unwrap();
        assert_eq!(
            store.get(role.id).await.unwrap().unwrap().card_plans,
            Some(vec![10, 11, 12])
        );
        let levels = EquipLevels {
            strength: [(1, 2), (2, 1)].into(),
            refine: [(3, 4)].into(),
            luck: [(3, 250)].into(),
            craft_info: [(
                3001,
                EquipCraftInfo {
                    rank: 3,
                    equip_type: 1,
                    orange_guarantee: 10,
                    red_guarantee: 299,
                    craft_count: 3,
                },
            )]
            .into(),
            craft_rank_count: [(3, 3)].into(),
            equip_plans: [(
                0,
                EquipPlan {
                    items_equip_grid: [(3, 2)].into(),
                    plan_name: "One".into(),
                },
            )]
            .into(),
            current_equip_plan: 0,
            inited: true,
        };
        let blob = serde_json::to_vec(&levels).unwrap();
        assert!(String::from_utf8_lossy(&blob).contains("\"Strength\""));
        store
            .save_equip_upgrade(role.id, Vec::new(), vec![(7, 49)], blob)
            .await
            .unwrap();
        let saved = store.get(role.id).await.unwrap().unwrap();
        assert_eq!(
            serde_json::from_slice::<EquipLevels>(saved.equip_levels.as_deref().unwrap()).unwrap(),
            levels
        );
        assert_eq!(store.load_currency(role.id).await.unwrap(), vec![(7, 49)]);
        let items = vec![
            ItemRow {
                guid: 1,
                entry: 501,
                stack: 5,
                pack: 1,
                sort: 1,
                expire_tm: 0,
                is_locked: false,
                bind_type: 0,
                bind_expire: 0,
                grid: 0,
                attrs: Default::default(),
                enchantments: Default::default(),
            },
            ItemRow {
                guid: 2,
                entry: 502,
                stack: 1,
                pack: 2,
                sort: 1,
                expire_tm: 99,
                is_locked: true,
                bind_type: 0,
                bind_expire: 0,
                grid: 3,
                attrs: [(100, 11), (140, 7), (80, 22)].into(),
                enchantments: [(
                    7001,
                    ItemEnchantment {
                        attr: [(2, 3), (14, 2)].into(),
                        get_time: 12345,
                    },
                )]
                .into(),
            },
        ];
        store
            .save_kill(role.id, 2, 20, 3, 5, items.clone(), vec![(7, 50)])
            .await
            .unwrap();
        assert_eq!(store.load_currency(role.id).await.unwrap(), vec![(7, 50)]);
        assert_eq!(store.load_items(role.id).await.unwrap(), items);
        let enchanted = serde_json::to_string(&items[1].enchantments).unwrap();
        assert!(enchanted.contains("\"Attr\"") && enchanted.contains("\"GetTime\""));
        store
            .save_bag(role.id, items.clone(), vec![(7, 50)])
            .await
            .unwrap();
        assert_eq!(store.load_items(role.id).await.unwrap(), items);
        store
            .save_card_state(role.id, items.clone(), vec![(7, 50)], vec![21, 22, 23])
            .await
            .unwrap();
        let saved = store.get(role.id).await.unwrap().unwrap();
        assert_eq!(saved.card_plans, Some(vec![21, 22, 23]));
        assert_eq!(store.load_items(role.id).await.unwrap(), items);
        assert_eq!(store.load_currency(role.id).await.unwrap(), vec![(7, 50)]);
        let saved = store.get(role.id).await.unwrap().unwrap();
        assert_eq!(
            (saved.level, saved.exp, saved.job_level, saved.job_exp),
            (2, 20, 3, 5)
        );
        // The bag is replaced, not appended, by the next kill's commit.
        let replaced = vec![ItemRow {
            guid: 3,
            entry: 501,
            stack: 2,
            pack: 1,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        }];
        store
            .save_kill(role.id, 2, 20, 3, 5, replaced.clone(), vec![(7, 70)])
            .await
            .unwrap();
        assert_eq!(store.load_currency(role.id).await.unwrap(), vec![(7, 70)]);
        assert_eq!(store.load_items(role.id).await.unwrap(), replaced);
        assert_eq!(store.for_account("player1").await.unwrap().len(), 1);
        assert_eq!(
            store
                .create(NewRole {
                    account: "player1",
                    area: 1,
                    name: "hero",
                    sex: 2,
                    career: 1000,
                    hair: 3,
                    spawn: Spawn::default(),
                })
                .await,
            Err(CreateRoleError::NameTaken)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn saves_the_complete_return_location_in_one_statement() {
        let dir = std::env::temp_dir().join(format!(
            "ro3-position-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let store = RoleStore::new(db, 6);
        let role = store
            .create(NewRole {
                account: "player1",
                area: 1,
                name: "Traveler",
                sex: 1,
                career: 1000,
                hair: 7,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        store
            .save_position(role.id, 20222, 11.5, 22.5, 33.5, 270.0)
            .await
            .unwrap();
        let saved = store.get(role.id).await.unwrap().unwrap();
        assert_eq!(saved.scene_entry, 20222);
        assert_eq!(
            (saved.pos_x, saved.pos_y, saved.pos_z, saved.face),
            (11.5, 22.5, 33.5, 270.0)
        );
        store
            .save_position(role.id, 30333, 0.0, 0.0, 0.0, 0.0)
            .await
            .unwrap();
        let reopened = RoleStore::new(
            Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap()),
            6,
        );
        let saved = reopened.get(role.id).await.unwrap().unwrap();
        assert_eq!(saved.scene_entry, 30333);
        assert_eq!(
            (saved.pos_x, saved.pos_y, saved.pos_z, saved.face),
            (0.0, 0.0, 0.0, 0.0)
        );
        reopened
            .db
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER reject_position BEFORE UPDATE ON role
                     WHEN NEW.scene_entry = -1 BEGIN SELECT RAISE(ABORT, 'injected'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(reopened
            .save_position(role.id, -1, 99.0, 99.0, 99.0, 99.0)
            .await
            .is_err());
        let unchanged = reopened.get(role.id).await.unwrap().unwrap();
        assert_eq!(unchanged.scene_entry, 30333);
        assert_eq!(
            (
                unchanged.pos_x,
                unchanged.pos_y,
                unchanged.pos_z,
                unchanged.face
            ),
            (0.0, 0.0, 0.0, 0.0)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn dungeon_state_cas_and_v21_upgrade_preserve_the_blob() {
        let dir = std::env::temp_dir().join(format!(
            "ro3-dungeon-state-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let path = dir.join("prontera.db");
        let db = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        let store = RoleStore::new(db.clone(), 6);
        let role = store
            .create(NewRole {
                account: "dungeon",
                area: 1,
                name: "DungeonRunner",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        assert_eq!(store.load_dungeon_state(role.id).await.unwrap(), None);
        let first = br#"{"JobPosition":11,"FirstSetted":true}"#.to_vec();
        store
            .save_dungeon_state(role.id, None, first.clone())
            .await
            .unwrap();
        assert!(store
            .save_dungeon_state(role.id, None, br#"{"JobPosition":12}"#.to_vec())
            .await
            .is_err());
        assert_eq!(
            store.load_dungeon_state(role.id).await.unwrap(),
            Some(first.clone())
        );
        let second_role = store
            .create(NewRole {
                account: "dungeon",
                area: 1,
                name: "DungeonRunner2",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        assert!(store
            .save_dungeon_states(vec![
                (
                    role.id,
                    Some(first.clone()),
                    br#"{"JobPosition":12}"#.to_vec()
                ),
                (second_role.id, Some(b"stale".to_vec()), b"{}".to_vec()),
            ])
            .await
            .is_err());
        assert_eq!(
            store.load_dungeon_state(role.id).await.unwrap(),
            Some(first.clone())
        );
        store
            .save_dungeon_states(vec![
                (
                    role.id,
                    Some(first.clone()),
                    br#"{"JobPosition":12}"#.to_vec(),
                ),
                (second_role.id, None, b"{}".to_vec()),
            ])
            .await
            .unwrap();
        assert_eq!(
            store.load_dungeon_state(role.id).await.unwrap(),
            Some(br#"{"JobPosition":12}"#.to_vec())
        );
        assert_eq!(
            store.load_dungeon_state(second_role.id).await.unwrap(),
            Some(b"{}".to_vec())
        );
        db.write(|conn| {
            conn.execute_batch("PRAGMA user_version = 21;")?;
            Ok(())
        })
        .await
        .unwrap();
        drop(db);

        let reopened = RoleStore::new(Arc::new(Db::open(DbConfig::new(&path)).unwrap()), 6);
        assert_eq!(
            reopened.load_dungeon_state(role.id).await.unwrap(),
            Some(br#"{"JobPosition":12}"#.to_vec())
        );
        let expected = reopened.load_dungeon_state(role.id).await.unwrap();
        let reward_state =
            br#"{"JobPosition":12,"Records":{"1:1":{"Passed":true,"FastestMs":5}}}"#.to_vec();
        let reward_item = ItemRow {
            guid: 1,
            entry: 501,
            stack: 2,
            pack: 1,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        };
        reopened.db.write(|conn| {
            conn.execute_batch("CREATE TRIGGER fail_dungeon_item BEFORE INSERT ON item BEGIN SELECT RAISE(ABORT, 'injected'); END;")?;
            Ok(())
        }).await.unwrap();
        assert!(reopened
            .save_dungeon_settlement(
                role.id,
                "run-1".into(),
                100,
                expected.clone(),
                reward_state.clone(),
                2,
                10,
                2,
                5,
                vec![reward_item.clone()],
                vec![(7, 5)]
            )
            .await
            .is_err());
        assert_eq!(
            reopened.load_dungeon_state(role.id).await.unwrap(),
            expected
        );
        assert_eq!(reopened.get(role.id).await.unwrap().unwrap().level, 1);
        assert!(reopened.load_items(role.id).await.unwrap().is_empty());
        reopened
            .db
            .write(|conn| {
                conn.execute_batch("DROP TRIGGER fail_dungeon_item;")?;
                Ok(())
            })
            .await
            .unwrap();
        reopened
            .save_dungeon_settlement(
                role.id,
                "run-1".into(),
                100,
                expected,
                reward_state.clone(),
                2,
                10,
                2,
                5,
                vec![reward_item.clone()],
                vec![(7, 5)],
            )
            .await
            .unwrap();
        assert_eq!(
            reopened.load_dungeon_state(role.id).await.unwrap(),
            Some(reward_state.clone())
        );
        assert_eq!(
            reopened.load_items(role.id).await.unwrap(),
            vec![reward_item.clone()]
        );
        assert_eq!(reopened.load_currency(role.id).await.unwrap(), vec![(7, 5)]);
        assert!(reopened
            .has_dungeon_entitlement("run-1", role.id)
            .await
            .unwrap());
        assert!(!reopened
            .has_dungeon_entitlement("run-2", role.id)
            .await
            .unwrap());
        let journal_payload = DungeonSettlementPayload {
            auction_clear: None,
            realm_first_pass: None,
            expected_state: Some(reward_state.clone()),
            state: reward_state.clone(),
            level: 3,
            exp: 20,
            job_level: 3,
            job_exp: 10,
            items: vec![reward_item.clone()],
            currency: vec![(7, 10)],
            rewards: [(501, 2), (7, 5)].into(),
            delta_version: 1,
            granted_exp: 0,
            granted_job_exp: 0,
            scene: 30333,
            dungeon_id: 99,
        };
        assert!(reopened
            .stage_dungeon_settlement("run-2".into(), role.id, &journal_payload, 200)
            .await
            .unwrap()
            .is_none());
        assert!(reopened
            .stage_dungeon_settlement("run-2".into(), role.id, &journal_payload, 200)
            .await
            .unwrap()
            .is_some());
        assert_eq!(
            reopened
                .pending_dungeon_journal(role.id)
                .await
                .unwrap()
                .len(),
            1
        );
        reopened
            .save_dungeon_settlement(
                role.id,
                "run-2".into(),
                200,
                journal_payload.expected_state,
                journal_payload.state,
                journal_payload.level,
                journal_payload.exp,
                journal_payload.job_level,
                journal_payload.job_exp,
                journal_payload.items,
                journal_payload.currency,
            )
            .await
            .unwrap();
        reopened
            .clear_dungeon_journal("run-2", role.id)
            .await
            .unwrap();
        assert!(reopened
            .pending_dungeon_journal(role.id)
            .await
            .unwrap()
            .is_empty());
        let version = reopened
            .db
            .read(|conn| Ok(conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))?))
            .await
            .unwrap();
        assert_eq!(version, crate::SCHEMA_VERSION);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn special_dungeon_settlement_commits_task_progress_without_losing_rewards() {
        let dir = std::env::temp_dir().join(format!(
            "ro3-special-dungeon-settlement-{}-{}",
            std::process::id(),
            now_secs()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let store = RoleStore::new(db.clone(), 6);
        let role = store
            .create(NewRole {
                account: "special-dungeon",
                area: 1,
                name: "SpecialDungeon",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        store
            .save_dungeon_state(role.id, None, br#"{"JobPosition":1}"#.to_vec())
            .await
            .unwrap();
        let task_book = br#"{"Infos":{},"CompleteTaskNum":{}}"#.to_vec();
        let role_id = role.id;
        let initial_task_book = task_book.clone();
        db.write(move |conn| {
            conn.execute(
                "UPDATE role SET task_book = ?2 WHERE id = ?1",
                rusqlite::params![role_id, initial_task_book],
            )?;
            conn.execute_batch(
                "CREATE TRIGGER fail_special_reward BEFORE INSERT ON item
                 BEGIN SELECT RAISE(ABORT, 'injected'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let reward = ItemRow {
            guid: 1,
            entry: 501,
            stack: 1,
            pack: 1,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        };
        assert!(store
            .save_special_dungeon_settlement(
                role.id,
                Some(br#"{"JobPosition":1}"#.to_vec()),
                br#"{"JobPosition":2}"#.to_vec(),
                Some(task_book.clone()),
                Some(br#"{"Infos":{"7":{"TaskId":7,"Status":3,"CompleteNum":[1]}}}"#.to_vec()),
                vec![reward.clone()],
                Vec::new(),
                None,
                None,
            )
            .await
            .is_err());
        assert_eq!(
            store.load_dungeon_state(role.id).await.unwrap(),
            Some(br#"{"JobPosition":1}"#.to_vec())
        );
        let saved_task: Option<Vec<u8>> = db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT task_book FROM role WHERE id = ?1",
                    [role.id],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(saved_task, Some(task_book.clone()));
        assert!(store.load_items(role.id).await.unwrap().is_empty());
        db.write(|conn| {
            conn.execute_batch("DROP TRIGGER fail_special_reward;")?;
            Ok(())
        })
        .await
        .unwrap();
        store
            .save_special_dungeon_settlement(
                role.id,
                Some(br#"{"JobPosition":1}"#.to_vec()),
                br#"{"JobPosition":2}"#.to_vec(),
                Some(task_book.clone()),
                Some(br#"{"Infos":{"7":{"TaskId":7,"Status":3,"CompleteNum":[1]}}}"#.to_vec()),
                vec![reward],
                Vec::new(),
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            store.load_dungeon_state(role.id).await.unwrap(),
            Some(br#"{"JobPosition":2}"#.to_vec())
        );
        assert_eq!(store.load_items(role.id).await.unwrap().len(), 1);
        assert!(store
            .save_special_dungeon_settlement(
                role.id,
                Some(br#"{"JobPosition":2}"#.to_vec()),
                br#"{"JobPosition":3}"#.to_vec(),
                Some(task_book),
                Some(br#"{"Infos":{}}"#.to_vec()),
                Vec::new(),
                Vec::new(),
                None,
                None,
            )
            .await
            .is_err());
        assert_eq!(
            store.load_dungeon_state(role.id).await.unwrap(),
            Some(br#"{"JobPosition":2}"#.to_vec())
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn pet_roster_can_reopen_and_rejects_stale_revisions() {
        use prost::Message;
        let dir = std::env::temp_dir().join(format!(
            "ro3db-pet-roster-{}-{}",
            std::process::id(),
            now_secs()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("prontera.db");
        let account = format!("pet-roster-{}-{}", std::process::id(), now_secs());
        let role_name = format!("Pet{}", now_secs() % 100_000_000);
        let db = Arc::new(crate::Db::open(crate::DbConfig::new(&path)).unwrap());
        let store = RoleStore::new(db.clone(), 6);
        let role = store
            .create(NewRole {
                account: &account,
                area: 0,
                name: &role_name,
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        store
            .save_dungeon_state(role.id, None, br#"{"JobPosition":7}"#.to_vec())
            .await
            .unwrap();
        db.write(|conn| {
            conn.execute_batch("ALTER TABLE role DROP COLUMN pets; PRAGMA user_version = 62;")?;
            Ok(())
        })
        .await
        .unwrap();
        drop(db);
        let db = Arc::new(crate::Db::open(crate::DbConfig::new(&path)).unwrap());
        let store = RoleStore::new(db.clone(), 6);
        assert_eq!(
            store.load_dungeon_state(role.id).await.unwrap(),
            Some(br#"{"JobPosition":7}"#.to_vec())
        );
        let roster = ro3_proto::romsg::DbPetInfo {
            list_pet: [(
                1,
                ro3_proto::romsg::PetData {
                    pet_id: 1,
                    level: 12,
                    star: 2,
                    star_progress: 1,
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        }
        .encode_to_vec();
        assert_eq!(store.load_pets(role.id).await.unwrap(), None);
        let roster_expected = roster.clone();
        db.write(move |conn| {
            conn.execute(
                "UPDATE role SET pets = ?2 WHERE id = ?1",
                rusqlite::params![role.id, roster.clone()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(
            store.load_pets(role.id).await.unwrap(),
            Some(roster_expected.clone())
        );
        drop(db);
        let db = Arc::new(crate::Db::open(crate::DbConfig::new(&path)).unwrap());
        let store = RoleStore::new(db.clone(), 6);
        assert_eq!(
            store.load_pets(role.id).await.unwrap(),
            Some(roster_expected)
        );
        assert!(store
            .save_dungeon_state(role.id, None, br#"{"JobPosition":8}"#.to_vec())
            .await
            .is_err());
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn mvp_banks_persist_and_reject_stale_or_partial_updates() {
        let dir = std::env::temp_dir().join(format!(
            "ro3roles-mvp-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let store = RoleStore::new(db, 6);
        let role = store
            .create(NewRole {
                account: "mvp-bank",
                area: 1,
                name: "MvpBank",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        let expected = store.load_mvp_info(role.id).await.unwrap();
        assert_eq!(expected.player_id, role.id);
        assert_eq!(expected.join_remain, None);
        let mut next = expected;
        next.join_remain = Some(5);
        next.team_remain = Some(3);
        next.first_remain = Some(3);
        next.last_remain = Some(2);
        next.end_num = 1;
        next.last_time = 1234;
        store
            .save_mvp_info(MvpInfoUpdate { expected, next })
            .await
            .unwrap();
        assert_eq!(store.load_mvp_info(role.id).await.unwrap(), next);

        let mut stale = next;
        stale.last_remain = Some(1);
        assert!(matches!(
            store.save_mvp_info(MvpInfoUpdate { expected, next: stale }).await,
            Err(DbError::Commit(message)) if message.contains("revision conflict")
        ));
        assert_eq!(store.load_mvp_info(role.id).await.unwrap(), next);

        let mut partial = next;
        partial.team_remain = None;
        assert!(matches!(
            store.save_mvp_info(MvpInfoUpdate { expected: next, next: partial }).await,
            Err(DbError::Commit(message)) if message.contains("invalid MVP")
        ));
        assert_eq!(store.load_mvp_info(role.id).await.unwrap(), next);
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod guild_challenge_reward_tests {
    use super::*;
    use crate::{DbConfig, GuildChallengeUpdate, GuildStore};

    fn attempt(guild_id: i64) -> GuildChallengeAttemptRecord {
        GuildChallengeAttemptRecord {
            id: "guild:1:1:1:1:10".into(),
            guild_id,
            season: 1,
            cycle: 1,
            difficulty: 1,
            stage: 1,
            won: true,
            stage_time_ms: 1234,
            pass_time_ms: 1234,
            is_new: true,
            result: vec![8, 0],
            personal: std::collections::BTreeMap::from([(
                100000001,
                vec![GuildChallengeGood {
                    entry: 1,
                    count: 5000,
                    bind: 0,
                }],
            )]),
            challenge_id: 1001,
            open_day: 1,
        }
    }

    #[tokio::test]
    async fn settlement_is_atomic_and_replay_does_not_regrant() {
        let dir = std::env::temp_dir().join(format!(
            "ro3-guild-challenge-reward-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let roles = RoleStore::new(db.clone(), 4);
        let first = roles
            .create(NewRole {
                account: "first",
                area: 1,
                name: "First",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        let second = roles
            .create(NewRole {
                account: "second",
                area: 1,
                name: "Second",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        let guilds = GuildStore::new(db.clone());
        let guild_id = guilds
            .create(
                first.id,
                "RewardGuild".into(),
                1000,
                50,
                100,
                String::new(),
                vec![],
                1,
            )
            .await
            .unwrap();
        let initial = br#"{"Season":1,"Cycle":1,"Stage":1}"#.to_vec();
        guilds
            .save_challenge(
                guild_id,
                GuildChallengeUpdate {
                    expected: None,
                    next: initial.clone(),
                },
            )
            .await
            .unwrap();
        let settlement = GuildChallengeSettlement {
            attempt: attempt(guild_id),
            state: Some(GuildChallengeUpdate {
                expected: Some(initial.clone()),
                next: br#"{"Season":1,"Cycle":1,"Stage":2}"#.to_vec(),
            }),
            roles: vec![
                GuildChallengeRoleUpdate {
                    role_id: first.id,
                    expected_personal: None,
                    next_personal: Some(br#"{"Granted":{"1:1:1":1}}"#.to_vec()),
                    expected_task: None,
                    next_task: Some(b"task-first".to_vec()),
                    reward: Some(GuildChallengeRoleReward {
                        items: Vec::new(),
                        currency: vec![(1, 5000)],
                    }),
                },
                GuildChallengeRoleUpdate {
                    role_id: second.id,
                    expected_personal: None,
                    next_personal: Some(br#"{"Granted":{"1:1:1":1}}"#.to_vec()),
                    expected_task: None,
                    next_task: Some(b"task-second".to_vec()),
                    reward: Some(GuildChallengeRoleReward {
                        items: Vec::new(),
                        currency: vec![(1, 5000)],
                    }),
                },
            ],
        };
        roles
            .settle_guild_challenge(settlement.clone())
            .await
            .unwrap();
        roles.settle_guild_challenge(settlement).await.unwrap();
        assert_eq!(
            roles.load_currency(first.id).await.unwrap(),
            vec![(1, 5000)]
        );
        assert_eq!(
            roles.load_currency(second.id).await.unwrap(),
            vec![(1, 5000)]
        );
        assert_eq!(
            roles.load_guild_challenge_personal(first.id).await.unwrap(),
            Some(br#"{"Granted":{"1:1:1":1}}"#.to_vec())
        );
        assert_eq!(
            guilds.load_challenge(guild_id).await.unwrap(),
            Some(br#"{"Season":1,"Cycle":1,"Stage":2}"#.to_vec())
        );
        assert_eq!(
            roles
                .load_guild_challenge_attempt("guild:1:1:1:1:10".into())
                .await
                .unwrap()
                .unwrap()
                .pass_time_ms,
            1234
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn one_stale_role_rolls_back_state_attempt_tasks_and_rewards() {
        let dir = std::env::temp_dir().join(format!(
            "ro3-guild-challenge-rollback-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let roles = RoleStore::new(db.clone(), 4);
        let first = roles
            .create(NewRole {
                account: "first",
                area: 1,
                name: "First",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        let second = roles
            .create(NewRole {
                account: "second",
                area: 1,
                name: "Second",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        let guilds = GuildStore::new(db.clone());
        let guild_id = guilds
            .create(
                first.id,
                "RollbackGuild".into(),
                1000,
                50,
                100,
                String::new(),
                vec![],
                1,
            )
            .await
            .unwrap();
        let initial = br#"{"Season":1,"Cycle":1,"Stage":1}"#.to_vec();
        guilds
            .save_challenge(
                guild_id,
                GuildChallengeUpdate {
                    expected: None,
                    next: initial.clone(),
                },
            )
            .await
            .unwrap();
        let update = |role_id, expected_task| GuildChallengeRoleUpdate {
            role_id,
            expected_personal: None,
            next_personal: Some(b"personal".to_vec()),
            expected_task,
            next_task: Some(b"task".to_vec()),
            reward: Some(GuildChallengeRoleReward {
                items: Vec::new(),
                currency: vec![(1, 5000)],
            }),
        };
        assert!(roles
            .settle_guild_challenge(GuildChallengeSettlement {
                attempt: attempt(guild_id),
                state: Some(GuildChallengeUpdate {
                    expected: Some(initial.clone()),
                    next: b"next".to_vec(),
                }),
                roles: vec![
                    update(first.id, None),
                    update(second.id, Some(b"stale".to_vec()))
                ],
            })
            .await
            .is_err());
        assert_eq!(
            guilds.load_challenge(guild_id).await.unwrap(),
            Some(initial)
        );
        assert!(roles
            .load_guild_challenge_attempt("guild:1:1:1:1:10".into())
            .await
            .unwrap()
            .is_none());
        assert!(roles.load_currency(first.id).await.unwrap().is_empty());
        assert!(roles.load_currency(second.id).await.unwrap().is_empty());
        assert!(roles
            .load_guild_challenge_personal(first.id)
            .await
            .unwrap()
            .is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
