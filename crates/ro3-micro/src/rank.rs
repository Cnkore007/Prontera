//! Read-only Micro `RankService` subset: 1401 equipment and 2102 Battle Merit.
//!
//! Equipment rows use one committed SQLite read transaction and a process cache.
//! Battle Merit has no Micro-local cache: its repository returns the current epoch
//! and all role point totals from one committed world snapshot. Missing sources,
//! empty epochs, corrupt data, and failed loads fail closed.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use prost::Message;
use rmpv::Value;
use ro3_data::GameData;
use ro3_db::{ItemRow, RoleStore};
use ro3_net::BoxFuture;
use ro3_proto::romsg::{leader_board_user_dada, EquipMetaData, LeaderBoardUserDada};

use super::equipment::{equipment_rating, item_base_info};
use crate::msgpack::{as_str, key, map_get};
use crate::services::{MicroConnection, MicroServiceState, ServiceReply};

pub const EQUIPMENT_BOARD: i32 = 1401;
/// `RankService.BattleGlory` / `enum_LeaderBoardType.BattleGlory`.
pub const BATTLE_GLORY_BOARD: i32 = 2102;
/// `RankService.FullRankMax`: 2102 has no config row and uses the inferred 3000.
const BATTLE_GLORY_DEFAULT_LIMIT: i64 = 3000;
const SNAPSHOT_TTL: Duration = Duration::from_secs(30);
/// Bound the work and response size of `queryUserRank`. The first distinct valid
/// ids retain caller order; malformed and repeated ids do not consume the cap.
const MAX_QUERY_USER_IDS: usize = 500;

/// One committed Battle Merit source snapshot. The repository owns epoch
/// resolution and decoding; Micro only applies the upstream board projection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GloryRankSource {
    pub epoch: String,
    pub role_points: Vec<(i64, i64)>,
}

/// Supplies the current season's persisted role point totals to RankService.
///
/// Implementations must read the epoch and every role row from one committed
/// snapshot and must fail rather than skip corrupt rows. This trait intentionally
/// lives in Micro so `ro3-world` can adapt its existing season codec without a
/// dependency cycle.
pub trait GloryRankRepository: Send + Sync {
    fn load(&self) -> BoxFuture<'_, Result<GloryRankSource, String>>;
}

#[derive(Clone)]
pub struct RankEntry {
    pub guid: i64,
    pub score: i64,
    pub game_data: Vec<u8>,
}

pub struct RankSnapshot {
    pub rows: Vec<RankEntry>,
    ranks: HashMap<i64, usize>,
}

impl RankSnapshot {
    fn new(mut rows: Vec<RankEntry>) -> Self {
        // Equipment item GUIDs are only unique within a role, while the protocol
        // exposes the bare GUID as UserId. A colliding GUID cannot identify one
        // role unambiguously, so suppress every row for that GUID rather than
        // letting the rank index overwrite one role with another role's row.
        let mut occurrences = HashMap::<i64, usize>::new();
        for row in &rows {
            *occurrences.entry(row.guid).or_default() += 1;
        }
        rows.retain(|row| occurrences.get(&row.guid) == Some(&1));
        rows.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.guid.cmp(&b.guid)));
        let ranks = rows
            .iter()
            .enumerate()
            .map(|(index, row)| (row.guid, index))
            .collect();
        Self { rows, ranks }
    }
}

struct CachedSnapshot {
    built_at: Instant,
    snapshot: Arc<RankSnapshot>,
}

pub struct RankService {
    roles: Arc<RoleStore>,
    data: Arc<GameData>,
    glory: Option<Arc<dyn GloryRankRepository>>,
    cache: Mutex<Option<CachedSnapshot>>,
    build_lock: tokio::sync::Mutex<()>,
    clock: Box<dyn Fn() -> Instant + Send + Sync>,
    #[cfg(test)]
    fail_next_load: std::sync::atomic::AtomicBool,
}

impl RankService {
    pub fn new(roles: Arc<RoleStore>, data: Arc<GameData>) -> Self {
        Self::with_clock(roles, data, Instant::now)
    }

    pub fn with_clock(
        roles: Arc<RoleStore>,
        data: Arc<GameData>,
        clock: impl Fn() -> Instant + Send + Sync + 'static,
    ) -> Self {
        Self {
            roles,
            data,
            glory: None,
            cache: Mutex::new(None),
            build_lock: tokio::sync::Mutex::new(()),
            clock: Box::new(clock),
            #[cfg(test)]
            fail_next_load: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Attach the world-owned Battle Merit repository. Without one, 2102 fails
    /// closed instead of pretending that the board is empty.
    pub fn with_glory_repository(
        roles: Arc<RoleStore>,
        data: Arc<GameData>,
        glory: Arc<dyn GloryRankRepository>,
    ) -> Self {
        let mut service = Self::new(roles, data);
        service.glory = Some(glory);
        service
    }

    /// Drop the process-local snapshot so the next request rebuilds it.
    pub fn invalidate(&self) {
        self.cache.lock().take();
    }

    async fn load_rows(&self) -> Result<Vec<(i64, Vec<ItemRow>)>, String> {
        #[cfg(test)]
        if self
            .fail_next_load
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err("injected rank snapshot failure".into());
        }
        self.roles
            .db()
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                let mut statement = tx.prepare("SELECT id FROM role ORDER BY id")?;
                let role_ids = statement
                    .query_map([], |row| row.get::<_, i64>(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                drop(statement);
                let mut rows: HashMap<i64, Vec<ItemRow>> =
                    role_ids.into_iter().map(|id| (id, Vec::new())).collect();
                let mut statement = tx.prepare(
                    "SELECT role_id, guid, entry, stack, pack, sort, expire_tm, is_locked, grid, attrs, enchantments,
                            bind_type, bind_expire
                     FROM item ORDER BY role_id, guid",
                )?;
                let items = statement.query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        ItemRow {
                            guid: row.get(1)?,
                            entry: row.get(2)?,
                            stack: row.get(3)?,
                            pack: row.get(4)?,
                            sort: row.get(5)?,
                            expire_tm: row.get(6)?,
                            is_locked: row.get(7)?,
                            bind_type: row.get(11)?,
                            bind_expire: row.get(12)?,
                            grid: row.get(8)?,
                            attrs: row
                                .get::<_, Option<String>>(9)?
                                .and_then(|text| serde_json::from_str(&text).ok())
                                .unwrap_or_default(),
                            enchantments: row
                                .get::<_, Option<String>>(10)?
                                .and_then(|text| serde_json::from_str(&text).ok())
                                .unwrap_or_default(),
                        },
                    ))
                })?;
                for item in items {
                    let (role_id, item) = item?;
                    rows.entry(role_id).or_default().push(item);
                }
                drop(statement);
                tx.commit()?;
                Ok(rows.into_iter().collect::<Vec<_>>())
            })
            .await
            .map_err(|error| error.to_string())
    }

    fn fresh_snapshot(&self) -> Option<Arc<RankSnapshot>> {
        let guard = self.cache.lock();
        let cached = guard.as_ref()?;
        let elapsed = (self.clock)().checked_duration_since(cached.built_at)?;
        (elapsed < SNAPSHOT_TTL).then(|| cached.snapshot.clone())
    }

    async fn snapshot(&self) -> Result<Arc<RankSnapshot>, String> {
        if let Some(snapshot) = self.fresh_snapshot() {
            return Ok(snapshot);
        }
        let _build = self.build_lock.lock().await;
        if let Some(snapshot) = self.fresh_snapshot() {
            return Ok(snapshot);
        }
        let rows = self.load_rows().await?;
        let snapshot = Arc::new(RankSnapshot::new(
            rows.into_iter()
                .flat_map(|(role_id, items)| {
                    items.into_iter().filter_map(move |item| {
                        let score = equipment_rating(&self.data, &item);
                        (score > 0).then(|| {
                            let base = item_base_info(&self.data, &item);
                            let game_data = LeaderBoardUserDada {
                                val: Some(leader_board_user_dada::Val::EquipMetaData(
                                    EquipMetaData {
                                        user_id: role_id,
                                        craft_name: String::new(),
                                        item_base_info: base.encode_to_vec(),
                                    },
                                )),
                            }
                            .encode_to_vec();
                            RankEntry {
                                guid: item.guid,
                                score,
                                game_data,
                            }
                        })
                    })
                })
                .collect(),
        ));
        *self.cache.lock() = Some(CachedSnapshot {
            built_at: (self.clock)(),
            snapshot: snapshot.clone(),
        });
        Ok(snapshot)
    }

    /// Upstream `RankService.BuildAsync` 2102 projection: positive points only,
    /// score descending then role id ascending, capped after sorting. No cache is
    /// added here because Micro does not own season invalidation.
    async fn glory_snapshot(&self) -> Result<RankSnapshot, String> {
        let repository = self
            .glory
            .as_ref()
            .ok_or("battle glory rank source unavailable")?;
        let source = repository.load().await?;
        if source.epoch.is_empty() {
            return Err("empty battle glory rank epoch".into());
        }
        let limit = match self
            .data
            .row("LeaderBoardsConfig", i64::from(BATTLE_GLORY_BOARD))
        {
            Some(row) => ro3_data::int(row, "_iFullRankMax"),
            None => BATTLE_GLORY_DEFAULT_LIMIT,
        };
        if limit < 0 {
            return Err("invalid battle glory rank limit".into());
        }
        let mut seen = std::collections::HashSet::with_capacity(source.role_points.len());
        let mut rows = Vec::with_capacity(source.role_points.len());
        for (role_id, points) in source.role_points {
            if role_id <= 0 || points < 0 {
                return Err("invalid battle glory rank source row".into());
            }
            if !seen.insert(role_id) {
                return Err("duplicate battle glory rank role".into());
            }
            if points > 0 {
                rows.push(RankEntry {
                    guid: role_id,
                    score: points,
                    game_data: Vec::new(),
                });
            }
        }
        rows.sort_by(|left, right| {
            right
                .score
                .cmp(&left.score)
                .then_with(|| left.guid.cmp(&right.guid))
        });
        rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        Ok(RankSnapshot::new(rows))
    }

    async fn glory_range(&self, start: i64, end: i64) -> ServiceReply {
        let snapshot = self.glory_snapshot().await?;
        let count = snapshot.rows.len();
        let rows = if end < start {
            Vec::new()
        } else {
            let first = (start - 1).min(i64::try_from(count).unwrap_or(i64::MAX)) as usize;
            let available = count - first;
            let take = end
                .saturating_sub(start)
                .saturating_add(1)
                .min(i64::try_from(available).unwrap_or(i64::MAX)) as usize;
            snapshot.rows[first..first + take]
                .iter()
                .enumerate()
                .map(|(offset, row)| row_value(row, start as usize + offset))
                .collect()
        };
        Ok(reply(rows, count))
    }

    async fn glory_query(&self, params: &Value) -> ServiceReply {
        let snapshot = self.glory_snapshot().await?;
        let count = snapshot.rows.len();
        let mut rows = Vec::new();
        for id in query_user_ids(params) {
            if let Some(index) = snapshot.ranks.get(&id) {
                rows.push(row_value(&snapshot.rows[*index], *index + 1));
            }
        }
        Ok(reply(rows, count))
    }

    async fn glory_surrounding(&self, params: &Value) -> ServiceReply {
        let Some(id) = arg(params, -1, "UserId").and_then(integer) else {
            return Ok(crate::msgpack::fail("bad user id"));
        };
        let before = number(arg(params, -1, "Before")).clamp(0, 100) as usize;
        let after = number(arg(params, -1, "After")).clamp(0, 100) as usize;
        let snapshot = self.glory_snapshot().await?;
        let count = snapshot.rows.len();
        let mut rows = Vec::new();
        if let Some(index) = snapshot.ranks.get(&id) {
            let first = index.saturating_sub(before);
            let last = (index + after).min(count - 1);
            rows = snapshot.rows[first..=last]
                .iter()
                .enumerate()
                .map(|(offset, row)| row_value(row, first + offset + 1))
                .collect();
        }
        Ok(reply(rows, count))
    }

    pub async fn invoke(
        &self,
        _conn: &MicroConnection,
        _state: &MicroServiceState,
        method: &str,
        params: &Value,
    ) -> ServiceReply {
        match method {
            "rangeUserRank" => self.range(params).await,
            "queryUserRank" => self.query(params).await,
            "getUserRankSurrounding" => self.surrounding(params).await,
            _ => Ok(crate::msgpack::fail("unknown method")),
        }
    }

    async fn range(&self, params: &Value) -> ServiceReply {
        let Some((board, sub)) = parse_rank_id(arg(params, 0, "RankId")) else {
            return Ok(crate::msgpack::fail("bad rank id"));
        };
        let start = number(arg(params, 1, "Start")).max(1);
        let end = number(arg(params, 2, "End"));
        if sub {
            return Ok(reply(Vec::new(), 0));
        }
        match board {
            BATTLE_GLORY_BOARD => return self.glory_range(start, end).await,
            EQUIPMENT_BOARD => {}
            _ => return Ok(reply(Vec::new(), 0)),
        }
        let snapshot = self.snapshot().await?;
        let count = snapshot.rows.len();
        let rows = if end < start {
            Vec::new()
        } else {
            let first = (start - 1).min(i64::try_from(count).unwrap_or(i64::MAX)) as usize;
            let available = count - first;
            let take = end
                .saturating_sub(start)
                .saturating_add(1)
                .min(i64::try_from(available).unwrap_or(i64::MAX)) as usize;
            snapshot.rows[first..first + take]
                .iter()
                .enumerate()
                .map(|(offset, row)| row_value(row, start as usize + offset))
                .collect()
        };
        Ok(reply(rows, count))
    }

    async fn query(&self, params: &Value) -> ServiceReply {
        let Some((board, sub)) = parse_rank_id(arg(params, 0, "RankId")) else {
            return Ok(crate::msgpack::fail("bad rank id"));
        };
        if sub {
            return Ok(reply(Vec::new(), 0));
        }
        match board {
            BATTLE_GLORY_BOARD => return self.glory_query(params).await,
            EQUIPMENT_BOARD => {}
            _ => return Ok(reply(Vec::new(), 0)),
        }
        let snapshot = self.snapshot().await?;
        let count = snapshot.rows.len();
        let mut rows = Vec::new();
        for id in query_user_ids(params) {
            if let Some(index) = snapshot.ranks.get(&id) {
                rows.push(row_value(&snapshot.rows[*index], *index + 1));
            }
        }
        Ok(reply(rows, count))
    }

    async fn surrounding(&self, params: &Value) -> ServiceReply {
        let Some((board, sub)) = parse_rank_id(arg(params, -1, "RankId")) else {
            return Ok(crate::msgpack::fail("bad rank id"));
        };
        if sub {
            return Ok(reply(Vec::new(), 0));
        }
        match board {
            BATTLE_GLORY_BOARD => return self.glory_surrounding(params).await,
            EQUIPMENT_BOARD => {}
            _ => return Ok(reply(Vec::new(), 0)),
        }
        let Some(id) = arg(params, -1, "UserId").and_then(integer) else {
            return Ok(crate::msgpack::fail("bad user id"));
        };
        let before = number(arg(params, -1, "Before")).clamp(0, 100) as usize;
        let after = number(arg(params, -1, "After")).clamp(0, 100) as usize;
        let snapshot = self.snapshot().await?;
        let count = snapshot.rows.len();
        let mut rows = Vec::new();
        if let Some(index) = snapshot.ranks.get(&id) {
            let first = index.saturating_sub(before);
            let last = (index + after).min(count - 1);
            rows = snapshot.rows[first..=last]
                .iter()
                .enumerate()
                .map(|(offset, row)| row_value(row, first + offset + 1))
                .collect();
        }
        Ok(reply(rows, count))
    }
}

fn parse_rank_id(value: Option<&Value>) -> Option<(i32, bool)> {
    let parts = as_str(value?)?.split(':').collect::<Vec<_>>();
    if !matches!(parts.len(), 2 | 3) {
        return None;
    }
    parts[0].parse::<i64>().ok()?;
    let board = parts[1].parse::<i32>().ok()?;
    if parts.len() == 3 {
        parts[2].parse::<i64>().ok()?;
    }
    Some((board, parts.len() == 3))
}

fn arg<'a>(params: &'a Value, index: i32, name: &str) -> Option<&'a Value> {
    match params {
        Value::Array(items) => usize::try_from(index)
            .ok()
            .and_then(|index| items.get(index)),
        Value::Map(_) => map_get(params, name).or_else(|| {
            let wanted = Value::Integer((index + 1).into());
            params
                .as_map()?
                .iter()
                .find_map(|(key, value)| (*key == wanted).then_some(value))
        }),
        _ => None,
    }
}

fn number(value: Option<&Value>) -> i64 {
    value.and_then(integer).unwrap_or(0)
}

fn integer(value: &Value) -> Option<i64> {
    match value {
        Value::Integer(value) => value
            .as_i64()
            .or_else(|| i64::try_from(value.as_u64()?).ok()),
        Value::String(text) => text.as_str()?.parse().ok(),
        _ => None,
    }
}

fn query_user_ids(params: &Value) -> Vec<i64> {
    let Some(ids) = arg(params, 1, "UserIds").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen = HashSet::with_capacity(ids.len().min(MAX_QUERY_USER_IDS));
    let mut accepted = Vec::with_capacity(ids.len().min(MAX_QUERY_USER_IDS));
    for value in ids {
        let Some(id) = integer(value) else { continue };
        if !seen.insert(id) {
            continue;
        }
        accepted.push(id);
        if accepted.len() == MAX_QUERY_USER_IDS {
            break;
        }
    }
    accepted
}

fn reply(rows: Vec<Value>, count: usize) -> Value {
    crate::msgpack::with_ret(
        vec![
            (key("RankList"), Value::Array(rows)),
            (
                key("Count"),
                Value::Integer(i64::try_from(count).unwrap_or(i64::MAX).into()),
            ),
        ],
        true,
        "",
    )
}

fn row_value(row: &RankEntry, rank: usize) -> Value {
    Value::Map(vec![
        (key("UserId"), Value::String(row.guid.to_string().into())),
        (
            key("Rank"),
            Value::Integer(i64::try_from(rank).unwrap_or(i64::MAX).into()),
        ),
        (
            key("Score"),
            Value::Map(vec![(
                key("Values"),
                Value::Array(vec![
                    Value::Integer(row.score.into()),
                    Value::Integer(0.into()),
                ]),
            )]),
        ),
        (key("GameData"), Value::Binary(row.game_data.clone())),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClusterConfig, GateAuthRegistry, MicroRouter, MicroSessionData};
    use ro3_db::{AccountStore, Db, DbConfig, NewRole, Spawn};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

    fn temp_root(prefix: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("{prefix}-{}-{nanos}-{seq}", std::process::id()))
    }

    #[test]
    fn temp_roots_are_unique_across_threads() {
        let handles: Vec<_> = (0..32)
            .map(|_| std::thread::spawn(|| temp_root("ro3-rank-test")))
            .collect();
        let roots: std::collections::HashSet<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert_eq!(roots.len(), 32);
    }

    struct Fixture {
        _root: std::path::PathBuf,
        roles: Arc<RoleStore>,
        data: Arc<GameData>,
        service: Arc<RankService>,
        role_id: i64,
    }

    async fn fixture() -> Fixture {
        let root = temp_root("ro3-rank");
        std::fs::create_dir_all(root.join("config")).unwrap();
        for (table, value) in [
            (
                "ItemConfig",
                serde_json::json!({"605": {"_iID": 605, "_iType": 5}, "606": {"_iID": 606, "_iType": 1}}),
            ),
            (
                "AttributeConfig",
                serde_json::json!({"1": {"_iID": 1, "_iPower": 10}, "2": {"_iID": 2, "_iPower": 1}}),
            ),
            ("SpecialEffectConfig", serde_json::json!({})),
        ] {
            std::fs::write(
                root.join(format!("config/{table}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let db = Arc::new(Db::open(DbConfig::new(root.join("test.db"))).unwrap());
        let roles = Arc::new(RoleStore::new(db, 6));
        let role = roles
            .create(NewRole {
                account: "player",
                area: 1,
                name: "RankHero",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        let data = Arc::new(GameData::load(&root));
        let service = Arc::new(RankService::new(roles.clone(), data.clone()));
        Fixture {
            _root: root,
            roles,
            data,
            service,
            role_id: role.id,
        }
    }

    struct MemoryGloryRepository {
        source: Mutex<Result<GloryRankSource, String>>,
        loads: AtomicUsize,
    }

    impl MemoryGloryRepository {
        fn new(source: GloryRankSource) -> Self {
            Self {
                source: Mutex::new(Ok(source)),
                loads: AtomicUsize::new(0),
            }
        }
    }

    impl GloryRankRepository for MemoryGloryRepository {
        fn load(&self) -> BoxFuture<'_, Result<GloryRankSource, String>> {
            Box::pin(async move {
                self.loads.fetch_add(1, Ordering::SeqCst);
                self.source.lock().clone()
            })
        }
    }

    async fn fixture_with_glory(source: GloryRankSource) -> (Fixture, Arc<MemoryGloryRepository>) {
        let mut fixture = fixture().await;
        let repository = Arc::new(MemoryGloryRepository::new(source));
        fixture.service = Arc::new(RankService::with_glory_repository(
            fixture.roles.clone(),
            fixture.data.clone(),
            repository.clone(),
        ));
        (fixture, repository)
    }

    fn item(guid: i64, entry: i32, appraised: bool, attr: i32, value: i64) -> ItemRow {
        let mut attrs = std::collections::BTreeMap::<i32, i64>::new();
        if appraised {
            attrs.insert(3, 1);
            attrs.insert(30, i64::from(attr));
            attrs.insert(60, value);
        }
        ItemRow {
            guid,
            entry,
            stack: 1,
            pack: 1,
            sort: guid,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs,
            enchantments: HashMap::new(),
        }
    }

    async fn save(fixture: &Fixture, items: Vec<ItemRow>) {
        fixture
            .roles
            .save_bag(fixture.role_id, items, Vec::new())
            .await
            .unwrap();
    }

    fn connection() -> MicroConnection {
        MicroConnection {
            id: 1,
            remote: "127.0.0.1:1".parse().unwrap(),
            session: Arc::new(Mutex::new(MicroSessionData::default())),
        }
    }

    fn service_state(fixture: &Fixture) -> MicroServiceState {
        MicroServiceState {
            accounts: Arc::new(AccountStore::new(fixture.roles.db().clone(), false)),
            roles: fixture.roles.clone(),
            cluster: ClusterConfig {
                id: 1,
                name: "test".into(),
            },
            gate_auths: GateAuthRegistry::new(),
            rank: fixture.service.clone(),
        }
    }

    fn rows(reply: &Value) -> &[Value] {
        map_get(reply, "RankList").unwrap().as_array().unwrap()
    }

    fn count(reply: &Value) -> usize {
        map_get(reply, "Count").unwrap().as_i64().unwrap() as usize
    }

    fn ret(reply: &Value) -> bool {
        map_get(reply, "Ret").unwrap().as_array().unwrap()[0]
            .as_bool()
            .unwrap()
    }

    fn range_params(start: i64, end: i64) -> Value {
        Value::Array(vec![
            Value::String("1:1401".into()),
            Value::Integer(start.into()),
            Value::Integer(end.into()),
        ])
    }

    fn glory_range_params(start: i64, end: i64) -> Value {
        Value::Array(vec![
            Value::String("1:2102".into()),
            Value::Integer(start.into()),
            Value::Integer(end.into()),
        ])
    }

    fn glory_query_params(ids: &[i64]) -> Value {
        Value::Array(vec![
            Value::String("1:2102".into()),
            Value::Array(
                ids.iter()
                    .map(|id| Value::String(id.to_string().into()))
                    .collect(),
            ),
        ])
    }

    fn equipment_query_params(ids: &[i64]) -> Value {
        Value::Array(vec![
            Value::String("1:1401".into()),
            Value::Array(
                ids.iter()
                    .map(|id| Value::String(id.to_string().into()))
                    .collect(),
            ),
        ])
    }

    fn glory_surrounding_params(id: i64, before: i64, after: i64) -> Value {
        Value::Map(vec![
            (key("RankId"), Value::String("1:2102".into())),
            (key("UserId"), Value::String(id.to_string().into())),
            (key("Before"), Value::Integer(before.into())),
            (key("After"), Value::Integer(after.into())),
        ])
    }

    fn row_user_id(row: &Value) -> i64 {
        map_get(row, "UserId")
            .unwrap()
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    }

    fn row_values(row: &Value) -> (i64, i64) {
        let values = map_get(map_get(row, "Score").unwrap(), "Values")
            .unwrap()
            .as_array()
            .unwrap();
        (values[0].as_i64().unwrap(), values[1].as_i64().unwrap())
    }

    #[tokio::test]
    async fn rank_battle_glory_range_sorts_ties_and_encodes_empty_game_data() {
        let (fixture, repository) = fixture_with_glory(GloryRankSource {
            epoch: "season:101".into(),
            role_points: vec![(30, 50), (10, 50), (20, 40), (40, 0)],
        })
        .await;
        let conn = connection();
        let state = service_state(&fixture);
        let reply = fixture
            .service
            .invoke(&conn, &state, "rangeUserRank", &glory_range_params(2, 3))
            .await
            .unwrap();
        assert!(ret(&reply));
        assert_eq!(count(&reply), 3);
        let rows = rows(&reply);
        assert_eq!(rows.len(), 2);
        for (row, (role_id, rank, score)) in rows.iter().zip([(30, 2, 50), (20, 3, 40)]) {
            assert_eq!(row_user_id(row), role_id);
            assert_eq!(map_get(row, "Rank").unwrap().as_i64().unwrap(), rank);
            assert_eq!(row_values(row), (score, 0));
            assert!(map_get(row, "GameData")
                .unwrap()
                .as_slice()
                .unwrap()
                .is_empty());
        }
        assert_eq!(repository.loads.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn rank_battle_glory_query_and_surrounding_match_upstream_windows() {
        let (fixture, _) = fixture_with_glory(GloryRankSource {
            epoch: "season:101".into(),
            role_points: vec![(1, 30), (2, 20), (3, 10)],
        })
        .await;
        let conn = connection();
        let state = service_state(&fixture);
        let reply = fixture
            .service
            .invoke(
                &conn,
                &state,
                "queryUserRank",
                &glory_query_params(&[3, 99, 1, 2]),
            )
            .await
            .unwrap();
        assert_eq!(count(&reply), 3);
        assert_eq!(
            rows(&reply)
                .iter()
                .map(|row| (
                    row_user_id(row),
                    map_get(row, "Rank").unwrap().as_i64().unwrap()
                ))
                .collect::<Vec<_>>(),
            vec![(3, 3), (1, 1), (2, 2)]
        );
        let reply = fixture
            .service
            .invoke(
                &conn,
                &state,
                "getUserRankSurrounding",
                &glory_surrounding_params(2, 100, 100),
            )
            .await
            .unwrap();
        assert_eq!(
            rows(&reply)
                .iter()
                .map(|row| map_get(row, "Rank").unwrap().as_i64().unwrap())
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        let reply = fixture
            .service
            .invoke(
                &conn,
                &state,
                "getUserRankSurrounding",
                &glory_surrounding_params(1, -100, 1),
            )
            .await
            .unwrap();
        assert_eq!(
            rows(&reply)
                .iter()
                .map(|row| map_get(row, "Rank").unwrap().as_i64().unwrap())
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    #[tokio::test]
    async fn rank_queries_deduplicate_and_cap_user_ids() {
        let total = i64::try_from(MAX_QUERY_USER_IDS).unwrap() + 25;
        let (fixture, _) = fixture_with_glory(GloryRankSource {
            epoch: "season:101".into(),
            role_points: (1..=total).map(|id| (id, id)).collect(),
        })
        .await;
        let conn = connection();
        let state = service_state(&fixture);
        let reply = fixture
            .service
            .invoke(
                &conn,
                &state,
                "queryUserRank",
                &glory_query_params(&[3, 3, 2, 1, 2]),
            )
            .await
            .unwrap();
        assert_eq!(
            rows(&reply).iter().map(row_user_id).collect::<Vec<_>>(),
            vec![3, 2, 1]
        );

        let requested = (1..=total).collect::<Vec<_>>();
        let reply = fixture
            .service
            .invoke(
                &conn,
                &state,
                "queryUserRank",
                &glory_query_params(&requested),
            )
            .await
            .unwrap();
        assert_eq!(count(&reply), usize::try_from(total).unwrap());
        assert_eq!(rows(&reply).len(), MAX_QUERY_USER_IDS);
        assert_eq!(row_user_id(rows(&reply).first().unwrap()), 1);
        assert_eq!(
            row_user_id(rows(&reply).last().unwrap()),
            i64::try_from(MAX_QUERY_USER_IDS).unwrap()
        );
    }

    #[tokio::test]
    async fn rank_battle_glory_uses_configured_or_upstream_default_limit() {
        let mut fixture = fixture().await;
        let repository = Arc::new(MemoryGloryRepository::new(GloryRankSource {
            epoch: "season:101".into(),
            role_points: (1..=3001).map(|id| (id, 1)).collect(),
        }));
        fixture.service = Arc::new(RankService::with_glory_repository(
            fixture.roles.clone(),
            fixture.data.clone(),
            repository.clone(),
        ));
        let conn = connection();
        let state = service_state(&fixture);
        let reply = fixture
            .service
            .invoke(&conn, &state, "rangeUserRank", &glory_range_params(1, 4000))
            .await
            .unwrap();
        assert_eq!(count(&reply), 3000);
        assert_eq!(rows(&reply).len(), 3000);
        assert_eq!(row_user_id(rows(&reply).last().unwrap()), 3000);

        std::fs::write(
            fixture._root.join("config/LeaderBoardsConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "2102": {"_iID": 2102, "_iFullRankMax": 2}
            }))
            .unwrap(),
        )
        .unwrap();
        fixture.data = Arc::new(GameData::load(&fixture._root));
        fixture.service = Arc::new(RankService::with_glory_repository(
            fixture.roles.clone(),
            fixture.data.clone(),
            repository,
        ));
        let service_state = service_state(&fixture);
        let reply = fixture
            .service
            .invoke(
                &conn,
                &service_state,
                "rangeUserRank",
                &glory_range_params(1, 4000),
            )
            .await
            .unwrap();
        assert_eq!(count(&reply), 2);
        assert_eq!(rows(&reply).len(), 2);
    }

    #[tokio::test]
    async fn rank_battle_glory_has_no_micro_cache_and_reads_each_request() {
        let (fixture, repository) = fixture_with_glory(GloryRankSource {
            epoch: "season:101".into(),
            role_points: vec![(1, 10)],
        })
        .await;
        let conn = connection();
        let state = service_state(&fixture);
        let params = glory_range_params(1, 10);
        assert_eq!(
            count(
                &fixture
                    .service
                    .invoke(&conn, &state, "rangeUserRank", &params)
                    .await
                    .unwrap()
            ),
            1
        );
        let extreme = fixture
            .service
            .invoke(
                &conn,
                &state,
                "rangeUserRank",
                &glory_range_params(1, i64::MAX),
            )
            .await
            .unwrap();
        assert_eq!(count(&extreme), 1);
        assert_eq!(rows(&extreme).len(), 1);
        *repository.source.lock() = Ok(GloryRankSource {
            epoch: "season:101".into(),
            role_points: vec![(1, 10), (2, 20)],
        });
        assert_eq!(
            count(
                &fixture
                    .service
                    .invoke(&conn, &state, "rangeUserRank", &params)
                    .await
                    .unwrap()
            ),
            2
        );
        assert_eq!(repository.loads.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn rank_battle_glory_missing_or_invalid_sources_fail_closed() {
        let fixture = fixture().await;
        let conn = connection();
        let state = service_state(&fixture);
        assert!(fixture
            .service
            .invoke(&conn, &state, "rangeUserRank", &glory_range_params(1, 10),)
            .await
            .is_err());
        let sub = Value::Array(vec![
            Value::String("1:2102:3".into()),
            Value::Integer(1.into()),
            Value::Integer(10.into()),
        ]);
        let reply = fixture
            .service
            .invoke(&conn, &state, "rangeUserRank", &sub)
            .await
            .unwrap();
        assert!(ret(&reply));
        assert_eq!(count(&reply), 0);

        for source in [
            Err("injected glory load failure".to_string()),
            Ok(GloryRankSource {
                epoch: String::new(),
                role_points: vec![(1, 10)],
            }),
            Ok(GloryRankSource {
                epoch: "season:101".into(),
                role_points: vec![(1, 10), (1, 20)],
            }),
            Ok(GloryRankSource {
                epoch: "season:101".into(),
                role_points: vec![(1, -1)],
            }),
            Ok(GloryRankSource {
                epoch: "season:101".into(),
                role_points: vec![(0, 10)],
            }),
        ] {
            let (fixture, repository) = fixture_with_glory(GloryRankSource {
                epoch: "season:101".into(),
                role_points: Vec::new(),
            })
            .await;
            *repository.source.lock() = source;
            let service_state = service_state(&fixture);
            assert!(fixture
                .service
                .invoke(
                    &conn,
                    &service_state,
                    "rangeUserRank",
                    &glory_range_params(1, 10),
                )
                .await
                .is_err());
        }
    }

    #[tokio::test]
    async fn rank_equipment_range_sorts_and_encodes_committed_items() {
        let fixture = fixture().await;
        save(
            &fixture,
            vec![
                item(40, 605, true, 1, 2),
                item(30, 605, true, 1, 1),
                item(20, 605, true, 1, 1),
                item(10, 605, true, 1, 0),
                item(11, 605, false, 1, 5),
                item(12, 606, true, 1, 5),
                item(13, 605, true, 1, -1),
            ],
        )
        .await;
        let conn = connection();
        let state = service_state(&fixture);
        let reply = fixture
            .service
            .invoke(&conn, &state, "rangeUserRank", &range_params(1, 200))
            .await
            .unwrap();
        assert!(ret(&reply));
        assert_eq!(count(&reply), 3);
        let rows = rows(&reply);
        assert_eq!(rows.len(), 3);
        for (index, ((row, guid), score)) in
            rows.iter().zip([40, 20, 30]).zip([20, 10, 10]).enumerate()
        {
            assert_eq!(
                map_get(row, "UserId").unwrap().as_str().unwrap(),
                guid.to_string()
            );
            assert_eq!(
                map_get(row, "Rank").unwrap().as_i64().unwrap(),
                index as i64 + 1
            );
            let values = map_get(map_get(row, "Score").unwrap(), "Values")
                .unwrap()
                .as_array()
                .unwrap();
            assert_eq!(values[0].as_i64().unwrap(), score);
            assert_eq!(values[1].as_i64().unwrap(), 0);
            let data =
                LeaderBoardUserDada::decode(map_get(row, "GameData").unwrap().as_slice().unwrap())
                    .unwrap();
            let Some(leader_board_user_dada::Val::EquipMetaData(equip)) = data.val else {
                panic!("missing equip metadata")
            };
            assert_eq!(equip.user_id, fixture.role_id);
            let base =
                ro3_proto::romsg::ItemBaseInfo::decode(equip.item_base_info.as_slice()).unwrap();
            assert_eq!(base.item_guid, guid);
            assert_eq!(
                base.item_infos[&2].val.as_ref(),
                Some(&ro3_proto::romsg::item_attr_value::Val::LongVal(score))
            );
        }
    }

    #[tokio::test]
    async fn rank_equipment_suppresses_guids_shared_across_roles() {
        let fixture = fixture().await;
        let other = fixture
            .roles
            .create(NewRole {
                account: "other",
                area: 1,
                name: "OtherHero",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap()
            .id;
        save(
            &fixture,
            vec![item(7, 605, true, 1, 2), item(1, 605, true, 1, 1)],
        )
        .await;
        fixture
            .roles
            .save_bag(
                other,
                vec![item(7, 605, true, 1, 9), item(2, 605, true, 2, 1)],
                Vec::new(),
            )
            .await
            .unwrap();
        let conn = connection();
        let state = service_state(&fixture);

        let range = fixture
            .service
            .invoke(&conn, &state, "rangeUserRank", &range_params(1, 200))
            .await
            .unwrap();
        assert_eq!(count(&range), 2);
        assert_eq!(
            rows(&range).iter().map(row_user_id).collect::<Vec<_>>(),
            vec![1, 2]
        );
        let query = fixture
            .service
            .invoke(
                &conn,
                &state,
                "queryUserRank",
                &equipment_query_params(&[7, 1, 2, 7]),
            )
            .await
            .unwrap();
        assert_eq!(count(&query), 2);
        assert_eq!(
            rows(&query).iter().map(row_user_id).collect::<Vec<_>>(),
            vec![1, 2]
        );
        for (row, expected_role) in rows(&query).iter().zip([fixture.role_id, other]) {
            let data =
                LeaderBoardUserDada::decode(map_get(row, "GameData").unwrap().as_slice().unwrap())
                    .unwrap();
            let Some(leader_board_user_dada::Val::EquipMetaData(equip)) = data.val else {
                panic!("missing equip metadata")
            };
            assert_eq!(equip.user_id, expected_role);
        }

        fixture.service.invalidate();
        let rebuilt = fixture
            .service
            .invoke(&conn, &state, "rangeUserRank", &range_params(1, 200))
            .await
            .unwrap();
        assert_eq!(count(&range), count(&rebuilt));
        assert_eq!(
            rows(&range)
                .iter()
                .map(|row| (
                    row_user_id(row),
                    map_get(row, "Rank").unwrap().as_i64().unwrap(),
                    row_values(row),
                ))
                .collect::<Vec<_>>(),
            rows(&rebuilt)
                .iter()
                .map(|row| (
                    row_user_id(row),
                    map_get(row, "Rank").unwrap().as_i64().unwrap(),
                    row_values(row),
                ))
                .collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn rank_equipment_query_and_surrounding_are_contiguous() {
        let fixture = fixture().await;
        save(
            &fixture,
            vec![
                item(1, 605, true, 1, 3),
                item(2, 605, true, 1, 2),
                item(3, 605, true, 1, 1),
            ],
        )
        .await;
        let conn = connection();
        let state = service_state(&fixture);
        let query = Value::Array(vec![
            Value::String("1:1401".into()),
            Value::Array(vec![Value::String("2".into())]),
        ]);
        let reply = fixture
            .service
            .invoke(&conn, &state, "queryUserRank", &query)
            .await
            .unwrap();
        assert_eq!(count(&reply), 3);
        assert_eq!(rows(&reply).len(), 1);
        assert_eq!(
            map_get(&rows(&reply)[0], "Rank").unwrap().as_i64().unwrap(),
            2
        );
        let duplicate = fixture
            .service
            .invoke(
                &conn,
                &state,
                "queryUserRank",
                &equipment_query_params(&[2, 2, 1, 2]),
            )
            .await
            .unwrap();
        assert_eq!(
            rows(&duplicate).iter().map(row_user_id).collect::<Vec<_>>(),
            vec![2, 1]
        );
        let unknown = Value::Array(vec![
            Value::String("1:1401".into()),
            Value::Array(vec![Value::String("999".into())]),
        ]);
        let reply = fixture
            .service
            .invoke(&conn, &state, "queryUserRank", &unknown)
            .await
            .unwrap();
        assert!(rows(&reply).is_empty());
        assert_eq!(count(&reply), 3);
        let surrounding = Value::Map(vec![
            (key("RankId"), Value::String("1:1401".into())),
            (key("UserId"), Value::String("2".into())),
            (key("Before"), Value::Integer(100.into())),
            (key("After"), Value::Integer(100.into())),
        ]);
        let reply = fixture
            .service
            .invoke(&conn, &state, "getUserRankSurrounding", &surrounding)
            .await
            .unwrap();
        assert_eq!(
            rows(&reply)
                .iter()
                .map(|row| map_get(row, "Rank").unwrap().as_i64().unwrap())
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        let edge = Value::Map(vec![
            (key("RankId"), Value::String("1:1401".into())),
            (key("UserId"), Value::String("1".into())),
            (key("Before"), Value::Integer((-100).into())),
            (key("After"), Value::Integer(1.into())),
        ]);
        let reply = fixture
            .service
            .invoke(&conn, &state, "getUserRankSurrounding", &edge)
            .await
            .unwrap();
        assert_eq!(
            rows(&reply)
                .iter()
                .map(|row| map_get(row, "Rank").unwrap().as_i64().unwrap())
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    #[tokio::test]
    async fn rank_equipment_bad_and_unsupported_ids_match_upstream() {
        let fixture = fixture().await;
        save(&fixture, vec![item(1, 605, true, 1, 1)]).await;
        let conn = connection();
        let state = service_state(&fixture);
        for bad in ["1401", "x:1401", "1:x", "1:1401:x"] {
            let params = Value::Array(vec![
                Value::String(bad.into()),
                Value::Integer(1.into()),
                Value::Integer(2.into()),
            ]);
            let reply = fixture
                .service
                .invoke(&conn, &state, "rangeUserRank", &params)
                .await
                .unwrap();
            assert!(!ret(&reply), "{bad}");
        }
        for empty in ["1:1401:3", "1:9999", "1:1011"] {
            let params = Value::Array(vec![
                Value::String(empty.into()),
                Value::Integer(1.into()),
                Value::Integer(2.into()),
            ]);
            let reply = fixture
                .service
                .invoke(&conn, &state, "rangeUserRank", &params)
                .await
                .unwrap();
            assert!(ret(&reply));
            assert!(rows(&reply).is_empty());
            assert_eq!(count(&reply), 0);
        }
        let reply = fixture
            .service
            .invoke(&conn, &state, "rangeUserRank", &range_params(2, 1))
            .await
            .unwrap();
        assert!(rows(&reply).is_empty());
        assert_eq!(count(&reply), 1);
    }

    #[tokio::test]
    async fn rank_equipment_snapshot_ttl_and_failed_rebuild_are_deterministic() {
        let root = temp_root("ro3-rank-clock");
        std::fs::create_dir_all(root.join("config")).unwrap();
        for (table, value) in [
            (
                "ItemConfig",
                serde_json::json!({"605": {"_iID": 605, "_iType": 5}}),
            ),
            (
                "AttributeConfig",
                serde_json::json!({"1": {"_iID": 1, "_iPower": 1}}),
            ),
            ("SpecialEffectConfig", serde_json::json!({})),
        ] {
            std::fs::write(
                root.join(format!("config/{table}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let db = Arc::new(Db::open(DbConfig::new(root.join("test.db"))).unwrap());
        let roles = Arc::new(RoleStore::new(db, 6));
        let role = roles
            .create(NewRole {
                account: "player",
                area: 1,
                name: "ClockHero",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        roles
            .save_bag(role.id, vec![item(1, 605, true, 1, 1)], Vec::new())
            .await
            .unwrap();
        let clock = Arc::new(Mutex::new(Instant::now()));
        let service = Arc::new(RankService::with_clock(
            roles.clone(),
            Arc::new(GameData::load(&root)),
            {
                let clock = clock.clone();
                move || *clock.lock()
            },
        ));
        let conn = connection();
        let state = MicroServiceState {
            accounts: Arc::new(AccountStore::new(roles.db().clone(), false)),
            roles: roles.clone(),
            cluster: ClusterConfig {
                id: 1,
                name: "test".into(),
            },
            gate_auths: GateAuthRegistry::new(),
            rank: service.clone(),
        };
        let params = range_params(1, 200);
        assert_eq!(
            count(
                &service
                    .invoke(&conn, &state, "rangeUserRank", &params)
                    .await
                    .unwrap()
            ),
            1
        );
        roles
            .save_bag(
                role.id,
                vec![item(1, 605, true, 1, 1), item(2, 605, true, 1, 2)],
                Vec::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            count(
                &service
                    .invoke(&conn, &state, "rangeUserRank", &params)
                    .await
                    .unwrap()
            ),
            1
        );
        *clock.lock() += Duration::from_secs(31);
        service.fail_next_load.store(true, Ordering::SeqCst);
        assert!(service
            .invoke(&conn, &state, "rangeUserRank", &params)
            .await
            .is_err());
        assert_eq!(
            count(
                &service
                    .invoke(&conn, &state, "rangeUserRank", &params)
                    .await
                    .unwrap()
            ),
            2
        );
        roles
            .save_bag(
                role.id,
                vec![
                    item(1, 605, true, 1, 1),
                    item(2, 605, true, 1, 2),
                    item(3, 605, true, 1, 3),
                ],
                Vec::new(),
            )
            .await
            .unwrap();
        service.invalidate();
        assert_eq!(
            count(
                &service
                    .invoke(&conn, &state, "rangeUserRank", &params)
                    .await
                    .unwrap()
            ),
            3
        );
    }

    #[tokio::test]
    async fn micro_router_rank_service_requires_verified_account() {
        let fixture = fixture().await;
        let accounts = Arc::new(AccountStore::new(fixture.roles.db().clone(), false));
        let state = MicroServiceState {
            accounts: accounts.clone(),
            roles: fixture.roles.clone(),
            cluster: ClusterConfig {
                id: 1,
                name: "test".into(),
            },
            gate_auths: GateAuthRegistry::new(),
            rank: fixture.service.clone(),
        };
        let conn = connection();
        let router = MicroRouter::with_rank_service(fixture.service.clone());
        let params = range_params(1, 2);
        let refused = router
            .invoke(&conn, &state, "RankService", "rangeUserRank", &params)
            .await;
        assert!(!ret(&refused));
        let ticket = accounts.issue_token("sdk", "player", 16).await.unwrap();
        let verify = Value::Map(vec![(key("Ticket"), Value::String(ticket.into()))]);
        let reply = router
            .invoke(&conn, &state, "LoginService", "verifySdk", &verify)
            .await;
        assert!(ret(&reply));
        let reply = router
            .invoke(&conn, &state, "RankService", "rangeUserRank", &params)
            .await;
        assert!(ret(&reply));
    }
}
