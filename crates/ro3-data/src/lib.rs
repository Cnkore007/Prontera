//! The client's own data, as the C# server reads it.
//!
//! [`GameData`] holds the exported config tables (`config/*.json`, `skills/*.json`) and the
//! localized text index (`Localization_en`). [`WorldData`] loads scene-editor documents
//! (`sceneeditor/<_kResSceneEditorName>.json`) into [`MapWorld`]s: born/revive points, server
//! NPCs, spawn points and spawn groups. Both are read-only after loading and therefore safe to
//! share with the game loop.
//!
//! Formats and field names follow `server/Data/GameData.cs` and
//! `server/Maps/WorldData.cs`. A missing file is not an error: the server still starts,
//! content just stays empty.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use tracing::{debug, info, warn};

use crate::nav::NavGrid;

pub mod audit;
pub mod boss_skill_effects;
pub mod boss_skills;
pub mod catalog;
pub mod localization;
pub mod nav;
pub mod progress;
pub mod stats;
pub mod tasks;

/// Upper bound for JSON/TSV input files. Navigation grids have a separate, larger bound.
pub const MAX_DATA_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Upper bound for a binary navigation grid (the format itself is validated after reading).
pub const MAX_NAV_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// Reads at most `limit` bytes from a regular, non-symlink file. Metadata checks reject special
/// files before opening (notably FIFOs, which could otherwise block indefinitely), while the
/// bounded read also handles files that grow after the metadata check.
pub fn read_regular_file(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    if metadata.len() > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} exceeds the {limit}-byte file limit", path.display()),
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(target_os = "linux")]
        let flags = 0x0002_0000 | 0x0000_0800; // O_NOFOLLOW | O_NONBLOCK
        #[cfg(target_os = "macos")]
        let flags = 0x0000_0100 | 0x0000_0004; // O_NOFOLLOW | O_NONBLOCK
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let flags = 0;
        options.custom_flags(flags);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: open a link itself so the handle metadata can reject it.
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    let read_limit = limit.checked_add(1).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "file limit overflow")
    })?;
    let mut bytes = Vec::new();
    file.take(read_limit).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} exceeds the {limit}-byte file limit", path.display()),
        ));
    }
    Ok(bytes)
}

fn require_data_dir(path: &Path) -> std::io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_dir() {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a real directory", path.display()),
        ))
    }
}

/// Resolves a data-supplied relative path below `root`, refusing absolute paths, traversal and
/// symlinked intermediate directories. Final files are checked again by `read_regular_file`.
pub(crate) fn confined_file(root: &Path, relative: &Path) -> std::io::Result<PathBuf> {
    let invalid = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("unsafe data path: {}", relative.display()),
        )
    };
    if relative.as_os_str().is_empty() || relative.is_absolute() {
        return Err(invalid());
    }
    let components: Vec<Component<'_>> = relative.components().collect();
    if components
        .iter()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(invalid());
    }
    let mut current = root.to_path_buf();
    for (index, component) in components.iter().enumerate() {
        current.push(component.as_os_str());
        if index + 1 < components.len() {
            let metadata = fs::symlink_metadata(&current)?;
            if !metadata.file_type().is_dir() {
                return Err(invalid());
            }
        }
    }
    Ok(current)
}

/// A server-chosen spot on a map: position and facing in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MapPoint {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub face: f32,
}

/// `NpcTag` of the scene editor's `kNpcList` (`enum_NpcTagType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorldNpcKind {
    Npc = 2,
    Portal = 26,
    Kafra = 28,
}

impl WorldNpcKind {
    fn from_tag(tag: i64) -> Option<Self> {
        match tag {
            2 => Some(Self::Npc),
            26 => Some(Self::Portal),
            28 => Some(Self::Kafra),
            _ => None,
        }
    }
}

/// A town NPC, portal or Kafra the server spawns at its scene-editor position.
#[derive(Debug, Clone, PartialEq)]
pub struct WorldNpc {
    pub uid: i64,
    pub scene: i64,
    pub kind: WorldNpcKind,
    pub npc_id: i32,
    pub name: String,
    pub camp: i32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub face: f32,
    /// `IsKaPuLaPos`: Butterfly Wings land beside this Kafra.
    pub is_kapula_arrival: bool,
    /// The complete editor row, including `Id`, `AreaID`, travel targets and footholds.
    pub entry: Value,
}

impl WorldNpc {
    /// `TravelTargetInfoArray[0]`; only the first target is authoritative upstream.
    pub fn target(&self) -> Option<(i64, i32)> {
        if self.kind != WorldNpcKind::Portal {
            return None;
        }
        let target = self
            .entry
            .get("TravelTargetInfoArray")?
            .as_array()?
            .first()?;
        Some((int(target, "MapID"), int(target, "TravelPointID") as i32))
    }

    /// Authored position plus `FootholdPos`, with `FootholdPosRot` as the facing.
    pub fn arrival(&self) -> MapPoint {
        MapPoint {
            x: self.x + float(&self.entry, "FootholdPos_x"),
            y: self.y + float(&self.entry, "FootholdPos_y"),
            z: self.z + float(&self.entry, "FootholdPos_z"),
            face: float(&self.entry, "FootholdPosRot"),
        }
    }

    pub fn travel_point_id(&self) -> i32 {
        int(&self.entry, "TravelPointID") as i32
    }

    pub fn has_editor_point(&self, point: i32) -> bool {
        [int(&self.entry, "Id"), int(&self.entry, "AreaID")]
            .into_iter()
            .any(|id| id == i64::from(point))
    }
}

/// A monster spawn point (`m_kWorldMonsterSpawnPoints`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpawnPoint {
    pub id: i32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub face: f32,
    pub config_id: i32,
}

/// A monster spawn group (`m_kWorldMonsterSpawnGroups`): a mixed pool when `pool`, else the
/// fixed points of `m_kWorldMonsterSpawnPoints` sharing its id.
#[derive(Debug, Clone, PartialEq)]
pub struct SpawnGroup {
    pub id: i32,
    pub pool: bool,
    pub total: i32,
    pub respawn_seconds: i32,
    /// `(npc config id, min, max)` from `m_kMonsterRefreshLimitDatas`.
    pub limits: Vec<(i32, i32, i32)>,
    pub points: Vec<SpawnPoint>,
}

/// An authored gathering point behind a RefreshInfo group.
#[derive(Debug, Clone, PartialEq)]
pub struct GatheringSpawnPoint {
    pub id: i32,
    pub group_id: i32,
    pub refresh_id: i32,
    pub point: MapPoint,
    /// `(npc config id, weight)` from `RefreshInfo._kUnitIDs`.
    pub candidates: Vec<(i32, i32)>,
    pub minimum_population: i32,
    pub target_population: i32,
    pub refresh_seconds: i32,
}

/// A scene-editor trigger region (`m_kRegins`).
#[derive(Debug, Clone, PartialEq)]
pub struct MapRegion {
    pub id: i64,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub width: f32,
    pub length: f32,
    pub actions: String,
    pub shape: i32,
    pub direction: f32,
}

impl MapRegion {
    /// Upstream `LC_AreaHelper.CheckInArea` geometry used by scripted triggers:
    /// shape 1 is a circle of `length` radius; shape 2 is a `length x width`
    /// rectangle rotated by `-direction` degrees, matching `Quaternion.Euler(0, -direction, 0)`.
    /// Both shapes use upstream's strict boundary; unknown shapes fail closed.
    pub fn contains(&self, pos: [f32; 3]) -> bool {
        let dx = pos[0] - self.x;
        let dz = pos[2] - self.z;
        match self.shape {
            1 => dx * dx + dz * dz < self.length.max(0.0).powi(2),
            2 => {
                let angle = -self.direction.to_radians();
                let sin = angle.sin();
                let cos = angle.cos();
                let local_x = dx * cos + dz * sin;
                let local_z = -dx * sin + dz * cos;
                local_x.abs() < self.length.max(0.0) * 0.5
                    && local_z.abs() < self.width.max(0.0) * 0.5
            }
            _ => false,
        }
    }

    /// Upstream `SceneService.Near`: within the region's larger side plus 5 m of its centre.
    pub fn near(&self, pos: [f32; 3]) -> bool {
        let dx = pos[0] - self.x;
        let dz = pos[2] - self.z;
        let reach = self.width.max(self.length).max(0.0) + 5.0;
        dx * dx + dz * dz <= reach * reach
    }
}

/// Everything the server knows about one map.
#[derive(Debug, Clone, Default)]
pub struct MapWorld {
    pub scene: i64,
    /// The client's walkability grid (`*_dynamicmapdata.bytes`) when the export has one.
    pub nav: Option<Arc<NavGrid>>,
    pub born: Option<MapPoint>,
    pub revive: Option<MapPoint>,
    pub npcs: Vec<WorldNpc>,
    pub points: HashMap<i64, MapPoint>,
    /// Client-created task NPC positions from `m_kTaskPoints`, keyed by NPC config id.
    pub task_npc_points: HashMap<i64, Vec<MapPoint>>,
    /// Editor point ids whose `monsterType` is the ordinary monster value (0).
    pub monster_points: HashSet<i64>,
    /// Authored script spawn points (`m_kMonsterSpawnPoints`) used by reconstructed encounters.
    pub scripted_monster_points: BTreeMap<i64, ScriptedMonsterPoint>,
    /// Editor point ids explicitly marked `isOnGround=false`.
    pub off_ground_points: Vec<i64>,
    pub spawn_groups: Vec<SpawnGroup>,
    /// Scene-editor point groups (`m_kGroups`), used by authored dungeon scripts.
    pub scene_groups: HashMap<i32, Vec<i64>>,
    pub gathering_points: Vec<GatheringSpawnPoint>,
    pub regions: HashMap<i64, MapRegion>,
    /// Scene-editor guide route ids (`m_kGuidePoints`), sorted by id.
    pub guide_routes: Vec<i64>,
    /// Valid guide routes as `[x, y, z]` points in the editor's authored order.
    pub guide_paths: HashMap<i64, Vec<[f32; 3]>>,
    /// Valid scene-editor patrols as `[x, y, z]` points in authored order.
    pub patrol_paths: HashMap<i64, Vec<[f32; 3]>>,
    /// Scene-editor air-wall cells keyed by wall id (upstream `SceneEditorAirWalls`).
    pub air_walls: HashMap<i64, BTreeSet<(i32, i32)>>,
}

#[derive(Debug, Clone)]
pub struct ScriptedMonsterPoint {
    pub id: i64,
    pub point: MapPoint,
    pub group_id: i64,
    pub name: String,
}

impl MapWorld {
    /// The default born point, else the revive point (the client's fallback order).
    pub fn arrival(&self) -> Option<MapPoint> {
        self.born.or(self.revive)
    }

    /// The destination portal matching a travel point, as in `WorldData.MapWorld.Portal`.
    pub fn portal(&self, travel_point: i32) -> Option<&WorldNpc> {
        self.npcs
            .iter()
            .find(|npc| npc.kind == WorldNpcKind::Portal && npc.travel_point_id() == travel_point)
    }

    /// `WorldData.MapWorld.KafraArrival`; absence must not invent an arrival.
    pub fn kafra_teleport_arrival(&self) -> Option<MapPoint> {
        self.npcs
            .iter()
            .find(|npc| npc.kind == WorldNpcKind::Kafra && npc.is_kapula_arrival)
            .map(WorldNpc::arrival)
            .map(|point| self.standable(point))
    }

    /// Ground on nav when available, otherwise preserve the authored point (inferred upstream fallback).
    pub fn standable(&self, mut point: MapPoint) -> MapPoint {
        let Some(nav) = &self.nav else {
            return point;
        };
        if nav.is_walkable(point.x, point.y, point.z) {
            return point;
        }
        if let Some(y) = nav.walk_height(point.x, point.z, point.y) {
            point.y = y;
            if nav.is_walkable(point.x, point.y, point.z) {
                return point;
            }
        }
        if let Some([x, y, z]) = nav.nearest_walkable(point.x, point.z, point.y, 8) {
            point.x = x;
            point.y = y;
            point.z = z;
        }
        point
    }

    /// The Kafra teleport arrival, else the born point (`WorldData.MapWorld.KafraArrival`).
    pub fn kafra_arrival(&self) -> Option<MapPoint> {
        self.npcs
            .iter()
            .find(|npc| npc.kind == WorldNpcKind::Kafra && npc.is_kapula_arrival)
            .map(|npc| MapPoint {
                x: npc.x,
                y: npc.y,
                z: npc.z,
                face: npc.face,
            })
            .or_else(|| self.arrival())
    }

    /// Fly Wing destinations (`WorldData.MapWorld.WalkableSpots`): authored points and monster
    /// spawn points, grounded on the nav grid when one exists. The upstream reachability
    /// flood fill is not ported; without candidates the map arrival is the fallback.
    pub fn wing_spots(&self) -> Vec<MapPoint> {
        let mut candidates: Vec<MapPoint> = self.points.values().copied().collect();
        candidates.extend(
            self.spawn_groups
                .iter()
                .flat_map(|group| group.points.iter())
                .map(|point| MapPoint {
                    x: point.x,
                    y: point.y,
                    z: point.z,
                    face: point.face,
                }),
        );
        if candidates.is_empty() {
            candidates.extend(self.arrival());
        }
        let mut spots = Vec::new();
        for mut point in candidates {
            if let Some(nav) = &self.nav {
                let Some([x, y, z]) = nav
                    .walk_height(point.x, point.z, point.y)
                    .map(|y| [point.x, y, point.z])
                    .or_else(|| nav.nearest_walkable(point.x, point.z, point.y, 8))
                else {
                    continue;
                };
                point.x = x;
                point.y = y;
                point.z = z;
                if !nav.is_walkable(point.x, point.y, point.z) {
                    continue;
                }
            }
            if !spots.contains(&point) {
                spots.push(point);
            }
        }
        spots
    }
}

/// The exported client config tables and their localized text index.
pub struct GameData {
    root: PathBuf,
    tables: HashMap<String, HashMap<String, Value>>,
    texts: HashMap<i64, String>,
    localization: localization::TextOverlay,
    messages: catalog::MsgCatalog,
    /// Tables that were asked for but are absent, logged once each.
    missing: std::sync::Mutex<std::collections::HashSet<String>>,
}

/// Logs a missing table once per process.
impl GameData {
    fn note_missing(&self, name: &str) {
        let mut missing = self
            .missing
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if missing.insert(name.to_string()) {
            warn!(table = name, root = %self.root.display(), "game data table is missing");
        }
    }
}

impl GameData {
    /// Loads every table in `<root>/config` and `<root>/skills`. Never fails; logs what is missing.
    pub fn load(root: impl Into<PathBuf>) -> Self {
        Self::load_with_localization(root, localization::LocalizationSettings::default())
    }

    /// Loads client tables and an optional display-only localization overlay.
    pub fn load_with_localization(
        root: impl Into<PathBuf>,
        settings: localization::LocalizationSettings,
    ) -> Self {
        let root = root.into();
        let mut tables = HashMap::new();
        for (sub, prefix) in [("config", ""), ("skills", "skills/")] {
            let dir = root.join(sub);
            if require_data_dir(&dir).is_err() {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                    continue;
                }
                let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                let bytes = match read_regular_file(&path, MAX_DATA_FILE_BYTES) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        warn!(path = %path.display(), %error, "cannot read a game data table");
                        continue;
                    }
                };
                match serde_json::from_slice::<Value>(&bytes) {
                    Ok(Value::Object(map)) => {
                        tables.insert(format!("{prefix}{name}"), map.into_iter().collect());
                    }
                    Ok(Value::Array(rows)) => {
                        // An array export is keyed by `_iID`, else by its 1-based row number.
                        let mut table = HashMap::new();
                        for (index, row) in rows.into_iter().enumerate() {
                            let key = row
                                .get("_iID")
                                .and_then(Value::as_i64)
                                .map(|id| id.to_string())
                                .unwrap_or_else(|| (index + 1).to_string());
                            table.insert(key, row);
                        }
                        tables.insert(format!("{prefix}{name}"), table);
                    }
                    Ok(_) => warn!(path = %path.display(), "game data table is not an object"),
                    Err(error) => {
                        warn!(path = %path.display(), %error, "game data table is not JSON")
                    }
                }
            }
        }
        let texts: HashMap<i64, String> = tables
            .get("Localization_en")
            .map(|table| {
                table
                    .values()
                    .filter_map(|row| {
                        let id = row.get("_iID")?.as_i64()?;
                        let text = row.get("_kDes")?.as_str()?;
                        Some((id, text.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut localization = localization::TextOverlay::load(
            settings.dir.as_deref(),
            settings.locale.as_deref(),
            &texts,
        );
        let categories = localization::category_report(&tables, &texts, &localization);
        localization.report.categories = categories;
        let messages = catalog::MsgCatalog::load(&root);
        if !root.join("config").is_dir() {
            warn!(
                root = %root.display(),
                "no client data export (config/ is missing); tables, maps and NPCs will be empty"
            );
        }
        info!(
            tables = tables.len(),
            texts = texts.len(),
            locale = %localization.report.locale,
            translated = localization.report.translated,
            root = %root.display(),
            "game data loaded"
        );
        Self {
            root,
            tables,
            texts,
            localization,
            messages,
            missing: Default::default(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn message_catalog(&self) -> &catalog::MsgCatalog {
        &self.messages
    }

    /// Rows of a table keyed as in the client (usually the id as a string). Empty when absent.
    pub fn table(&self, name: &str) -> &HashMap<String, Value> {
        if let Some(table) = self.tables.get(name) {
            return table;
        }
        self.note_missing(name);
        static EMPTY: std::sync::OnceLock<HashMap<String, Value>> = std::sync::OnceLock::new();
        EMPTY.get_or_init(HashMap::new)
    }

    pub fn row(&self, table: &str, id: i64) -> Option<&Value> {
        self.table(table).get(&id.to_string())
    }

    pub fn has_table(&self, name: &str) -> bool {
        self.tables.contains_key(name)
    }

    /// The first row of an exported skill show template (`skills/skill_<show>.json`, loaded
    /// lazily by `GameData.SkillTemplate`). Absent files are ordinary: not every script show
    /// has a template, and the caller falls back to defaults.
    pub fn skill_template(&self, script_show: i64) -> Option<&Value> {
        self.tables
            .get(&format!("skills/skill_{script_show}"))
            .and_then(|table| table.values().next())
    }

    /// `SkillCastingService.Relation`: a skill template's friendly/hostile selector masks.
    /// Rows without a template use the typed-recovery fallback. The second mask bit also
    /// admits dead units; this helper is for living recipients.
    pub fn skill_relation(&self, row: &Value, friendly: bool, is_self: bool) -> bool {
        let Some(template) = self.skill_template(int(row, "_iScriptShow")) else {
            return friendly == (int(row, "_iDmgType") == 3);
        };
        let Some(selectors) = template.get("m_kSelectInfo").and_then(Value::as_array) else {
            return friendly == (int(row, "_iDmgType") == 3);
        };
        let relation_bit = if friendly { 2 } else { 1 };
        selectors.iter().any(|selector| {
            let relation = int(selector, "m_kSelectType");
            let subtype = int(selector, "m_kSelectSubType");
            (relation & 4 != 0 || relation & relation_bit != 0)
                && (is_self || subtype != 2)
                && !(subtype == 16 && is_self)
        })
    }

    /// Hostile selectors may restrict monster races with a one-hot bit mask.
    pub fn skill_relation_for_race(
        &self,
        row: &Value,
        friendly: bool,
        is_self: bool,
        race: i32,
    ) -> bool {
        let Some(template) = self.skill_template(int(row, "_iScriptShow")) else {
            return self.skill_relation(row, friendly, is_self);
        };
        let Some(selectors) = template.get("m_kSelectInfo").and_then(Value::as_array) else {
            return self.skill_relation(row, friendly, is_self);
        };
        let relation_bit = if friendly { 2 } else { 1 };
        selectors.iter().any(|selector| {
            let relation = int(selector, "m_kSelectType");
            let subtype = int(selector, "m_kSelectSubType");
            let mask = int(selector, "m_kSelectRaceType");
            (relation & 4 != 0 || relation & relation_bit != 0)
                && (is_self || subtype != 2)
                && !(subtype == 16 && is_self)
                && (friendly
                    || mask <= 0
                    || (race > 0
                        && race
                            .checked_sub(1)
                            .and_then(|shift| 1_i64.checked_shl(shift as u32))
                            .is_some_and(|bit| mask & bit != 0)))
        })
    }

    /// Base localized text (`Localization_en`: id → `_kDes`), or `""`.
    ///
    /// Gameplay rules must use this method so translations cannot change logic.
    pub fn text(&self, id: i64) -> &str {
        self.texts.get(&id).map(String::as_str).unwrap_or("")
    }

    /// Display text: localization overlay first, then the base English table.
    pub fn display_text(&self, id: i64) -> &str {
        self.localization.text(id, &self.texts)
    }

    pub fn localization_report(&self) -> &localization::LocalizationReport {
        &self.localization.report
    }

    /// All base text ids in stable order, used by localization export and audit tools.
    pub fn text_ids(&self) -> Vec<i64> {
        let mut ids: Vec<i64> = self.texts.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// Base text of a field holding `[textId, param, ...]` or a plain string.
    pub fn text_of(&self, row: &Value, field: &str) -> String {
        row.get(field)
            .map(|value| self.text_of_value(value))
            .unwrap_or_default()
    }

    /// Display text of a field holding `[textId, param, ...]` or a plain string.
    pub fn display_text_of(&self, row: &Value, field: &str) -> String {
        row.get(field)
            .map(|value| self.display_text_of_value(value))
            .unwrap_or_default()
    }

    /// `[textId, param, ...]` resolved with `@{n}` placeholders, as the client's `GetWordNew`.
    pub fn text_of_value(&self, value: &Value) -> String {
        match value {
            Value::String(text) => text.clone(),
            Value::Array(items) => {
                let Some(id) = items.first().and_then(Value::as_i64) else {
                    return String::new();
                };
                render_text(self.text(id), items)
            }
            _ => String::new(),
        }
    }

    /// Display variant of [`Self::text_of_value`].
    pub fn display_text_of_value(&self, value: &Value) -> String {
        match value {
            Value::String(text) => text.clone(),
            Value::Array(items) => {
                let Some(id) = items.first().and_then(Value::as_i64) else {
                    return String::new();
                };
                render_text(self.display_text(id), items)
            }
            _ => String::new(),
        }
    }

    pub fn item_name(&self, item_id: i64) -> String {
        self.row("ItemConfig", item_id)
            .map(|row| self.display_text_of(row, "_iName"))
            .unwrap_or_default()
    }

    /// `JobConfig._kAttri` base attributes of a career (`[[attrIdx, value], ...]`).
    pub fn job_attributes(&self, career: i32) -> HashMap<i64, i64> {
        let mut attributes = HashMap::new();
        if let Some(job) = self.row("JobConfig", career as i64) {
            if let Some(Value::Array(pairs)) = job.get("_kAttri") {
                for pair in pairs {
                    if let Value::Array(pair) = pair {
                        if pair.len() == 2 {
                            if let (Some(id), Some(value)) = (pair[0].as_i64(), int_value(&pair[1]))
                            {
                                attributes.insert(id, value);
                            }
                        }
                    }
                }
            }
        }
        attributes
    }

    /// The scene entry's config row (`MapConfig`, else `DungeonConfig`).
    pub fn map_row(&self, scene: i64) -> Option<&Value> {
        self.row("MapConfig", scene)
            .or_else(|| self.row("DungeonConfig", scene))
    }

    /// A readable map name for logs (`_kName`, else the scene id).
    pub fn map_name(&self, scene: i64) -> String {
        self.map_row(scene)
            .map(|row| {
                let name = self.display_text_of(row, "_kName");
                if name.is_empty() {
                    self.display_text_of(row, "_iName")
                } else {
                    name
                }
            })
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| scene.to_string())
    }
}

fn render_text(text: &str, items: &[Value]) -> String {
    let mut rendered = text.to_string();
    for (index, param) in items.iter().enumerate().skip(1) {
        let placeholder = format!("@{{{index}}}");
        if rendered.contains(&placeholder) {
            let value = match param {
                Value::String(value) => value.clone(),
                other => other.to_string(),
            };
            rendered = rendered.replace(&placeholder, &value);
        }
    }
    rendered
}

/// An integer field of a row (0 when absent or not a number).
pub fn int(row: &Value, field: &str) -> i64 {
    row.get(field).and_then(int_value).unwrap_or(0)
}

/// An integer held as a JSON number, numeric string or bool.
pub fn int_value(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|f| f as i64)),
        Value::String(text) => text.trim().parse().ok(),
        Value::Bool(flag) => Some(i64::from(*flag)),
        _ => None,
    }
}

/// A float field of a row (0 when absent or not a number).
pub fn float(row: &Value, field: &str) -> f32 {
    row.get(field).and_then(number).unwrap_or(0.0) as f32
}

/// A numeric JSON value as f64.
pub fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// The first number of an array field (`m_kAtkPoints[0]`, `_kDamageParam1[0]`).
pub fn first_number(row: &Value, field: &str) -> Option<f64> {
    row.get(field)?.as_array()?.first().and_then(number)
}

/// Every number of an array field in order (`m_kState.Time`), empty when the field is
/// absent or not an array.
pub fn numbers(row: &Value, field: &str) -> Vec<f64> {
    row.get(field)
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(number).collect())
        .unwrap_or_default()
}

/// A field holding `[[id, value, ...], ...]`: `(id, first value)` pairs.
pub fn pairs(row: &Value, field: &str) -> Vec<(i64, f64)> {
    let Some(Value::Array(items)) = row.get(field) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let Value::Array(pair) = item else {
                return None;
            };
            Some((pair.first()?.as_i64()?, number(pair.get(1)?)?))
        })
        .collect()
}

/// What a monster kind is, resolved once per `NPCConfig` id.
///
/// Follows `MonsterService.Build`: `NPCConfig` (`_iNPCType` 1), attributes from
/// `AttriMonsterConfig` (row `_iAttribute`, else `_iAttributeVariated * 1000 + level`),
/// each scaled by the NPC's `_kAttriScale` per 10000, the AI ranges from `AIConfig`
/// (`_iAI`), and the normal attack's range, swing pacing and hit point from `SkillConfig`
/// and the attack's show template. The body remain time is read by the death slice.
#[derive(Debug, Clone, PartialEq)]
pub struct MonsterTemplate {
    pub npc_id: i32,
    pub level: i32,
    pub max_hp: i64,
    pub max_sp: i64,
    pub atk: i64,
    pub matk: i64,
    pub def: i64,
    pub mdef: i64,
    pub hit: i64,
    pub flee: i64,
    pub cri: i64,
    pub res_cri: i64,
    /// Cast-speed attribute 116, in per-10000 units.
    pub cast_speed: i64,
    /// Speed attribute 113, in centimetres per second.
    pub speed_cm: i32,
    pub element: i32,
    pub race: i32,
    pub size: i32,
    pub camp: i32,
    /// `AIConfig` 20000004: attacks players on sight (`MonsterService.AggressiveAi`, inferred
    /// upstream because the client does not establish it).
    pub aggressive: bool,
    /// `AIConfig._iRoamDis` in metres; 0 when the monster cannot walk.
    pub roam_distance: f32,
    /// `AIConfig._iRoamTime` (at least 2000 ms; 8000 when the NPC has no AI row).
    pub roam_time_ms: u32,
    /// `AIConfig._iViewRange` in metres (default 5).
    pub view_range: f32,
    /// How far a fight may draw the monster from home: `_iUnFightParam[0]` in metres, else
    /// `_iChaseDistance` (default 18).
    pub leash_distance: f32,
    /// `SkillConfig` id of its normal attack (0: none; bosses whose server AI picks one by
    /// name are not reconstructed yet).
    pub normal_attack: i32,
    /// The action time of that attack (`_iActionTime`, at least 300 ms; 1000 without one).
    pub skill_ms: u32,
    /// Time between two swings (`_iCD`, at least `skill_ms`; 2000 ms without an attack).
    pub swing_interval_ms: u32,
    /// The attack's `_iDistanceMax` in metres (at least 1; 2 without an attack).
    pub attack_range: f32,
    /// When the swing lands after it starts, in ms: the show template's first `m_kAtkPoints`
    /// (`MonsterService.Build`; 200 ms without one).
    pub hit_point_ms: u32,
    /// How long the corpse stays after death (`_iBodyRemainTime`, at least 500 ms);
    /// the replacement follows the spawn group's respawn time.
    pub body_remain_ms: u32,
    /// `AIConfig._iHatredDeclineSpeed`: share per 10000 an entry loses every decline step.
    pub hatred_decline_speed: i64,
    /// `AIConfig._iHatredDeclineTime` in ms; 0 or negative never declines.
    pub hatred_decline_time_ms: i64,
    /// `AIConfig._iMinHatredDecline`: the least one decline step removes.
    pub min_hatred_decline: i64,
}

impl MonsterTemplate {
    pub fn resolve(data: &GameData, npc_id: i32) -> Option<Self> {
        Self::resolve_with_vehicle(data, npc_id, false)
    }

    /// Resolves a vehicle's combat statistics from its NPC row. Vehicles are
    /// `NPCType` 2 / `NPCSubType` 103 and use the same attribute scaling as monsters.
    pub fn resolve_vehicle(data: &GameData, npc_id: i32) -> Option<Self> {
        Self::resolve_with_vehicle(data, npc_id, true)
    }

    fn resolve_with_vehicle(data: &GameData, npc_id: i32, vehicle: bool) -> Option<Self> {
        let npc = data.row("NPCConfig", npc_id as i64)?;
        if int(npc, "_iNPCType") != 1
            && !(vehicle && int(npc, "_iNPCType") == 2 && int(npc, "_iNPCSubType") == 103)
        {
            return None;
        }
        let level = int(npc, "_iLevel") as i32;
        let mut attributes = HashMap::new();
        let mut attribute_id = int(npc, "_iAttribute");
        if attribute_id == 0 {
            attribute_id = int(npc, "_iAttributeVariated")
                .saturating_mul(1000)
                .saturating_add(level as i64);
        }
        if let Some(row) = data.row("AttriMonsterConfig", attribute_id) {
            for (id, value) in pairs(row, "_kAttri") {
                attributes.insert(id, value);
            }
        }
        for (id, scale) in pairs(npc, "_kAttriScale") {
            if let Some(value) = attributes.get_mut(&id) {
                *value = *value * scale / 10_000.0;
            }
        }
        let stat = |id: i64, fallback: f64| {
            attributes.get(&id).copied().unwrap_or(fallback).round() as i64
        };
        let speed_cm = if attributes.contains_key(&113) {
            stat(113, 0.0) as i32
        } else {
            int(npc, "_iSpeed") as i32
        };
        // `AIConfig` fields are centimetres, read as metres; a missing or non-positive field
        // takes the fallback (`MonsterService.Build`'s Cm).
        let ai = int(npc, "_iAI") as i32;
        let ai_row = data.row("AIConfig", ai as i64);
        let cm = |field: &str, fallback: f32| {
            ai_row
                .map(|row| int(row, field))
                .filter(|value| *value > 0)
                .map(|value| value as f32 / 100.0)
                .unwrap_or(fallback)
        };
        let leash_distance = ai_row
            .and_then(|row| row.get("_iUnFightParam"))
            .and_then(Value::as_array)
            .and_then(|param| param.first())
            .and_then(number)
            .map(|value| value as f32 / 100.0)
            .unwrap_or_else(|| cm("_iChaseDistance", 18.0));
        let normal = normal_attack(data, npc);
        let (skill_ms, swing_interval_ms, attack_range) = match data.row("SkillConfig", normal) {
            Some(row) if normal != 0 => {
                let skill_ms = int(row, "_iActionTime").max(300) as u32;
                (
                    skill_ms,
                    int(row, "_iCD").max(i64::from(skill_ms)) as u32,
                    (int(row, "_iDistanceMax") as f32 / 100.0).max(1.0),
                )
            }
            _ => (1000, 2000, 2.0),
        };
        // The hit lands on the show's first attack point; a row or template without one
        // keeps upstream's 0.2 s.
        let hit_point_ms = data
            .row("SkillConfig", normal)
            .and_then(|row| data.skill_template(int(row, "_iScriptShow")))
            .and_then(|template| first_number(template, "m_kAtkPoints"))
            .map_or(200, |seconds| (seconds * 1000.0).round().max(0.0) as u32);
        Some(Self {
            npc_id,
            level,
            max_hp: stat(101, 1.0).max(1),
            max_sp: stat(102, 0.0),
            atk: stat(103, 0.0),
            matk: stat(104, 0.0),
            def: stat(105, 0.0),
            mdef: stat(106, 0.0),
            hit: if attributes.contains_key(&109) {
                stat(109, 0.0)
            } else {
                level as i64 + 1
            },
            flee: if attributes.contains_key(&110) {
                stat(110, 0.0)
            } else {
                level as i64
            },
            cri: stat(111, 0.0),
            res_cri: stat(112, 0.0),
            cast_speed: stat(116, 0.0),
            speed_cm,
            element: int(npc, "_iElement") as i32,
            race: int(npc, "_iRace") as i32,
            size: int(npc, "_iSize") as i32,
            camp: (int(npc, "_iCamp") as i32).max(1),
            aggressive: ai == AGGRESSIVE_AI,
            roam_distance: if speed_cm > 0 {
                cm("_iRoamDis", 0.0)
            } else {
                0.0
            },
            roam_time_ms: ai_row
                .map(|row| int(row, "_iRoamTime").max(2000) as u32)
                .unwrap_or(8000),
            view_range: cm("_iViewRange", 5.0),
            leash_distance,
            normal_attack: normal as i32,
            skill_ms,
            swing_interval_ms,
            attack_range,
            hit_point_ms,
            body_remain_ms: int(npc, "_iBodyRemainTime").max(500) as u32,
            hatred_decline_speed: ai_row
                .map(|row| int(row, "_iHatredDeclineSpeed").max(0))
                .unwrap_or(0),
            hatred_decline_time_ms: ai_row
                .map(|row| int(row, "_iHatredDeclineTime"))
                .unwrap_or(0),
            min_hatred_decline: ai_row
                .map(|row| int(row, "_iMinHatredDecline").max(0))
                .unwrap_or(0),
        })
    }
}

/// The monster's normal attack (`MonsterService.NormalAttack`): the first of its `_kSkills`
/// flagged `_iIsNormalAtk`, else the listed row whose script logic is named as a swing
/// ("...NormalAttack1", "..._Attacking", "..._atk", "..._PG"), shortest cooldown first
/// (inferred from the name; the client does not flag those rows).
fn normal_attack(data: &GameData, npc: &Value) -> i64 {
    let Some(Value::Array(skills)) = npc.get("_kSkills") else {
        return 0;
    };
    let listed: Vec<(i64, &Value)> = skills
        .iter()
        .filter_map(|skill| {
            let id = number(skill)? as i64;
            Some((id, data.row("SkillConfig", id)?))
        })
        .collect();
    if let Some((id, _)) = listed
        .iter()
        .find(|(_, row)| int(row, "_iIsNormalAtk") == 1)
    {
        return *id;
    }
    listed
        .iter()
        .filter(|(_, row)| is_named_swing(row))
        .min_by_key(|(_, row)| int(row, "_iCD"))
        .map(|(id, _)| *id)
        .unwrap_or(0)
}

/// Whether a `SkillConfig` row's `_kScriptLogic` ends in a swing's name
/// (`BossNormalAttacks.IsNamedSwing`).
fn is_named_swing(row: &Value) -> bool {
    let Some(logic) = row.get("_kScriptLogic").and_then(Value::as_str) else {
        return false;
    };
    let logic = logic.to_ascii_lowercase();
    ["normalattack", "attack", "attacking", "_atk", "_pg"]
        .iter()
        .any(|stem| {
            logic
                .rsplit_once(stem)
                .is_some_and(|(_, suffix)| suffix.chars().all(|c| c.is_ascii_digit()))
        })
}

/// The only AI whose monsters attack on sight (`MonsterService.AggressiveAi`; the client
/// does not establish it, upstream marks the rule inferred).
const AGGRESSIVE_AI: i32 = 20000004;

/// Walks the scene-editor data for one scene at a time.
pub struct WorldData {
    data: Arc<GameData>,
    maps: std::sync::Mutex<HashMap<i64, Arc<MapWorld>>>,
    /// Existing scene documents that failed to parse/read. Missing optional files are not errors.
    map_errors: std::sync::Mutex<HashMap<i64, String>>,
    kafra_destinations: std::sync::OnceLock<HashSet<i64>>,
}

impl WorldData {
    pub fn new(data: Arc<GameData>) -> Self {
        Self {
            data,
            maps: std::sync::Mutex::new(HashMap::new()),
            map_errors: std::sync::Mutex::new(HashMap::new()),
            kafra_destinations: std::sync::OnceLock::new(),
        }
    }

    pub fn data(&self) -> &Arc<GameData> {
        &self.data
    }

    /// `MapLinkData.Capra` keys. Missing or malformed exports fail closed.
    pub fn is_kafra_destination(&self, scene: i64) -> bool {
        self.kafra_destinations
            .get_or_init(|| {
                let mut destinations = HashSet::new();
                let Some(path) = find_case_insensitive(&self.scene_dir(), Path::new("MapLinkData.json")) else {
                    warn!("scene editor MapLinkData.json is missing; every Kafra teleport is refused");
                    return destinations;
                };
                match read_regular_file(&path, MAX_DATA_FILE_BYTES)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                {
                    Some(document) => {
                        if let Some(capra) = document.get("Capra").and_then(Value::as_object) {
                            destinations.extend(capra.keys().filter_map(|key| key.parse::<i64>().ok()));
                        }
                    }
                    None => warn!(path = %path.display(), "cannot read scene editor MapLinkData.json; Kafra teleport is refused"),
                }
                destinations
            })
            .contains(&scene)
    }

    /// The map, cached after the first load. An unknown scene entry or missing optional file
    /// yields an empty map; an unreadable/malformed existing scene document also returns a cached
    /// empty map, but records a failure. Use [`Self::map_is_valid`] before admitting a scene.
    pub fn map(&self, scene: i64) -> Arc<MapWorld> {
        if let Some(map) = self.lock_maps().get(&scene) {
            return map.clone();
        }
        let map = Arc::new(match self.load(scene) {
            Ok(map) => map,
            Err(error) => {
                warn!(scene, %error, "scene editor load failed; map admission is refused");
                self.lock_map_errors().insert(scene, error);
                MapWorld {
                    scene,
                    ..Default::default()
                }
            }
        });
        self.lock_maps().insert(scene, map.clone());
        map
    }

    /// Whether the cached map is safe to admit. Missing optional files retain the legacy empty-map
    /// behavior; damaged existing scene-editor JSON fails closed.
    pub fn map_is_valid(&self, scene: i64) -> bool {
        self.map(scene);
        !self.lock_map_errors().contains_key(&scene)
    }

    /// The cached scene-editor load failure, if any.
    pub fn map_error(&self, scene: i64) -> Option<String> {
        self.map(scene);
        self.lock_map_errors().get(&scene).cloned()
    }

    fn lock_maps(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Arc<MapWorld>>> {
        self.maps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_map_errors(&self) -> std::sync::MutexGuard<'_, HashMap<i64, String>> {
        self.map_errors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn scene_dir(&self) -> PathBuf {
        self.data.root().join("sceneeditor")
    }

    fn load(&self, scene: i64) -> Result<MapWorld, String> {
        let Some(row) = self.data.map_row(scene) else {
            return Ok(MapWorld {
                scene,
                ..Default::default()
            });
        };
        let mut map = MapWorld {
            scene,
            nav: self.load_nav(row),
            ..Default::default()
        };
        let Some(name) = row.get("_kResSceneEditorName").and_then(Value::as_str) else {
            return Ok(map);
        };
        if name.is_empty() {
            return Ok(map);
        }
        let scene_file = format!("{name}.json");
        let Some(path) = find_case_insensitive(&self.scene_dir(), Path::new(&scene_file)) else {
            warn!(
                scene,
                file = %self.scene_dir().join(&scene_file).display(),
                "scene editor file is missing; the map has no NPCs or spawns"
            );
            return Ok(map);
        };
        let bytes = read_regular_file(&path, MAX_DATA_FILE_BYTES)
            .map_err(|error| format!("cannot read scene editor {}: {error}", path.display()))?;
        let document: Value = serde_json::from_slice(&bytes).map_err(|error| {
            format!("scene editor {} is not valid JSON: {error}", path.display())
        })?;
        if !document.is_object() {
            return Err(format!(
                "scene editor {} has a non-object root",
                path.display()
            ));
        }
        map.born = default_born(&document);
        map.revive = document
            .get("m_kResurrectionPointList")
            .and_then(Value::as_array)
            .and_then(|list| list.first())
            .and_then(|point| point_at(point, "direction"));
        map.regions = load_regions(&document);
        (map.guide_routes, map.guide_paths) = load_guides(&document);
        map.patrol_paths = load_patrols(&document);
        if let Some(Value::Object(points)) = document.get("m_kAllPoints") {
            for (key, point) in points {
                let Ok(id) = key.parse::<i64>() else {
                    continue;
                };
                if let Some(position) = point_at(point, "direction") {
                    map.points.insert(id, position);
                }
                if point.get("monsterType").and_then(int_value).unwrap_or(0) == 0 {
                    map.monster_points.insert(id);
                }
                if point.get("isOnGround").and_then(Value::as_bool) == Some(false) {
                    map.off_ground_points.push(id);
                }
            }
        }
        if let Some(Value::Object(points)) = document.get("m_kMonsterSpawnPoints") {
            for (key, point) in points {
                let Ok(id) = key.parse::<i64>() else {
                    continue;
                };
                if int(point, "monsterType") != 0 {
                    continue;
                }
                let Some(position) = point_at(point, "direction") else {
                    continue;
                };
                map.scripted_monster_points.insert(
                    id,
                    ScriptedMonsterPoint {
                        id,
                        point: position,
                        group_id: int(point, "GroupId"),
                        name: point
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    },
                );
            }
        }
        if let Some(Value::Object(points)) = document.get("m_kTaskPoints") {
            for (key, point) in points {
                let Ok(id) = key.parse::<i64>() else {
                    continue;
                };
                let face_field = if point.get("eulerAnglesY").is_some() {
                    "eulerAnglesY"
                } else {
                    "direction"
                };
                if let Some(position) = point_at(point, face_field) {
                    map.points.entry(id).or_insert(position);
                    let npc_id = int(point, "npcId");
                    if npc_id > 0 {
                        let positions = map.task_npc_points.entry(npc_id).or_default();
                        if !positions.contains(&position) {
                            positions.push(position);
                        }
                    }
                }
            }
        }
        self.load_npcs(&document, scene, &mut map);
        map.spawn_groups = load_spawn_groups(&document);
        map.scene_groups = load_scene_groups(&document);
        map.air_walls = load_air_walls(&document);
        map.gathering_points = self.load_gathering_points(&document, scene);
        info!(
            scene,
            name = %self.data.map_name(scene),
            npcs = map.npcs.len(),
            spawn_groups = map.spawn_groups.len(),
            gathering_points = map.gathering_points.len(),
            born = map.born.is_some(),
            nav_width = map.nav.as_ref().map_or(0, |nav| nav.width()),
            nav_height = map.nav.as_ref().map_or(0, |nav| nav.height()),
            "map loaded"
        );
        Ok(map)
    }

    /// The map's nav grid: `MapConfig._iMapResourceID` → `MapResource._kNavDataName` →
    /// `<root>/nav/*_dynamicmapdata.bytes` (`WorldData.LoadNav`).
    fn load_nav(&self, row: &Value) -> Option<Arc<NavGrid>> {
        let resource_id = int(row, "_iMapResourceID");
        let resource = self.data.row("MapResource", resource_id)?;
        let nav_name = resource.get("_kNavDataName")?.as_str()?;
        if nav_name.is_empty() {
            return None;
        }
        let file = if nav_name.contains("_dynamicmapdata.bytes") {
            nav_name.to_string()
        } else {
            nav_name.replace("data.bytes", "_dynamicmapdata.bytes")
        };
        let nav_dir = self.data.root().join("nav");
        let Some(path) = find_case_insensitive(&nav_dir, Path::new(&file)) else {
            debug!(file = %file, "nav grid is missing; the map has no walkability data");
            return None;
        };
        match NavGrid::load(&path) {
            Ok(grid) => Some(Arc::new(grid)),
            Err(error) => {
                warn!(path = %path.display(), %error, "bad nav grid");
                None
            }
        }
    }

    /// Gathering points are refresh-info monster-spawn points whose candidates are
    /// gathering NPCs for a collection available on this map (`WorldData.Gathering`).
    fn load_gathering_points(&self, document: &Value, scene: i64) -> Vec<GatheringSpawnPoint> {
        let Some(Value::Object(groups)) = document.get("m_kWorldMonsterSpawnGroups") else {
            return Vec::new();
        };
        let Some(Value::Object(points)) = document.get("m_kWorldMonsterSpawnPoints") else {
            return Vec::new();
        };
        let mut result = Vec::new();
        for point in points.values() {
            let group_id = int(point, "monsterGroupId") as i32;
            let Some(group) = groups.get(&group_id.to_string()) else {
                continue;
            };
            if group.get("useRefreshInfo").and_then(Value::as_bool) != Some(true)
                || point.get("useRefreshInfo").and_then(Value::as_bool) == Some(false)
            {
                continue;
            }
            let mut refresh_id = int(point, "m_iRefreshId") as i32;
            if refresh_id == 0 {
                refresh_id = int(group, "m_iRefreshId") as i32;
            }
            let Some(refresh) = self.data.row("RefreshInfo", i64::from(refresh_id)) else {
                continue;
            };
            let Some(units) = refresh.get("_kUnitIDs").and_then(Value::as_array) else {
                continue;
            };
            let Some(position) = point.get("position") else {
                continue;
            };
            let mut candidates = Vec::new();
            for unit in units {
                let Some(unit) = unit.as_array().filter(|unit| unit.len() >= 2) else {
                    continue;
                };
                let npc_id = int_value(&unit[0]).unwrap_or(0) as i32;
                let weight = int_value(&unit[1]).unwrap_or(0) as i32;
                if weight <= 0 {
                    continue;
                }
                let Some(npc) = self.data.row("NPCConfig", i64::from(npc_id)) else {
                    continue;
                };
                if int(npc, "_iNPCType") != 2
                    || int(npc, "_iNPCSubType") != 12
                    || !current_gathering_row(npc)
                {
                    continue;
                }
                let collection_id = int(npc, "_iSubTypeValue");
                let Some(collection) = self.data.row("LifeCollectionConfig", collection_id) else {
                    continue;
                };
                if !current_gathering_row(collection)
                    || !collection
                        .get("_iMapIds")
                        .and_then(Value::as_array)
                        .is_some_and(|maps| maps.iter().any(|map| int_value(map) == Some(scene)))
                {
                    continue;
                }
                candidates.push((npc_id, weight));
            }
            let id = int(point, "Id") as i32;
            if id <= 0
                || candidates.is_empty()
                || result
                    .iter()
                    .any(|known: &GatheringSpawnPoint| known.id == id)
            {
                continue;
            }
            result.push(GatheringSpawnPoint {
                id,
                group_id,
                refresh_id,
                point: MapPoint {
                    x: float(position, "x"),
                    y: float(position, "y"),
                    z: float(position, "z"),
                    face: float(point, "direction"),
                },
                candidates,
                minimum_population: int(refresh, "_iMinExistUnitNum") as i32,
                target_population: int(refresh, "_iUnitNum") as i32,
                refresh_seconds: int(refresh, "_iRefreshTime") as i32,
            });
        }
        result
    }

    fn load_npcs(&self, document: &Value, scene: i64, map: &mut MapWorld) {
        let Some(Value::Object(list)) = document.get("kNpcList") else {
            return;
        };
        for entry in list.values() {
            let Some(kind) = WorldNpcKind::from_tag(int(entry, "NpcTag")) else {
                continue;
            };
            let is_server = match kind {
                WorldNpcKind::Npc => {
                    entry.get("IsServerNpc").and_then(Value::as_bool) == Some(true)
                }
                WorldNpcKind::Portal | WorldNpcKind::Kafra => true,
            };
            let npc_id = int(entry, "NpcId") as i32;
            if !is_server || npc_id == 0 {
                continue;
            }
            let Some(npc_row) = self.data.row("NPCConfig", npc_id as i64) else {
                continue;
            };
            // Air portals (subtype 300) wait for flying.
            if kind == WorldNpcKind::Portal && int(npc_row, "_iNPCSubType") == 300 {
                continue;
            }
            let face = match kind {
                WorldNpcKind::Npc => float(entry, "FaceDirection"),
                _ => float(entry, "eulerAnglesY"),
            };
            let mut y = float(entry, "y");
            if kind != WorldNpcKind::Portal {
                if let Some(nav) = &map.nav {
                    let on_ground = entry.get("isOnGround").and_then(Value::as_bool) != Some(false);
                    if kind == WorldNpcKind::Kafra {
                        // Upstream always puts Kafra on the nav surface.
                        if let Some(height) =
                            nav.walk_height(float(entry, "x"), float(entry, "z"), y)
                        {
                            y = height;
                        }
                    } else if on_ground {
                        // Ordinary ground NPCs only move when the editor placeholder is more
                        // than 0.3 m away from the nearest walkable layer.
                        if let Some(height) =
                            nav.walk_height(float(entry, "x"), float(entry, "z"), y)
                        {
                            if (y - height).abs() > 0.3 {
                                y = height;
                            }
                        }
                    }
                }
            }
            let index = map.npcs.len() as i64;
            map.npcs.push(WorldNpc {
                // 1<<40 | scene<<16 | index, far above role ids (WorldData.NpcUidBase).
                uid: (1i64 << 40) | (scene << 16) | index,
                scene,
                kind,
                npc_id,
                name: self.data.display_text_of(npc_row, "_kName"),
                camp: int(npc_row, "_iCamp") as i32,
                x: float(entry, "x"),
                y,
                z: float(entry, "z"),
                face,
                is_kapula_arrival: entry.get("IsKaPuLaPos").and_then(Value::as_bool) == Some(true),
                entry: entry.clone(),
            });
        }
    }
}

fn load_regions(document: &Value) -> HashMap<i64, MapRegion> {
    let mut regions = HashMap::new();
    let Some(Value::Object(rows)) = document.get("m_kRegins") else {
        return regions;
    };
    for (key, row) in rows {
        let Ok(id) = key.parse::<i64>() else {
            continue;
        };
        let Some(center) = row.get("center") else {
            continue;
        };
        regions.insert(
            id,
            MapRegion {
                id,
                x: float(center, "x"),
                y: float(center, "y"),
                z: float(center, "z"),
                width: float(row, "width"),
                length: float(row, "length"),
                actions: row
                    .get("actions")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                shape: int(row, "shapeType") as i32,
                direction: float(row, "direction"),
            },
        );
    }
    regions
}

fn default_born(document: &Value) -> Option<MapPoint> {
    let borns = document.get("m_kBornPoints")?.as_array()?;
    let chosen = borns
        .iter()
        .find(|born| born.get("isDefault").and_then(Value::as_bool) == Some(true))
        .or_else(|| borns.first())?;
    let position = chosen.get("position")?;
    Some(MapPoint {
        x: float(position, "x"),
        y: float(position, "y"),
        z: float(position, "z"),
        face: float(chosen, "direction"),
    })
}

/// Upstream `SceneEditorGuides`: route ids require at least two authored points;
/// a path is drawable/walkable only when every point has finite x/y/z coordinates.
fn load_guides(document: &Value) -> (Vec<i64>, HashMap<i64, Vec<[f32; 3]>>) {
    let mut routes = Vec::new();
    let mut paths = HashMap::new();
    let Some(Value::Object(guides)) = document.get("m_kGuidePoints") else {
        return (routes, paths);
    };
    for (key, guide) in guides {
        let Ok(id) = key.parse::<i64>() else {
            continue;
        };
        let Some(points) = guide.get("pointList").and_then(Value::as_array) else {
            continue;
        };
        if points.len() < 2 {
            continue;
        }
        routes.push(id);
        let mut path = Vec::with_capacity(points.len());
        let mut valid = true;
        for point in points {
            let point = ["x", "y", "z"].map(|axis| {
                point
                    .get(axis)
                    .and_then(Value::as_f64)
                    .map(|value| value as f32)
                    .filter(|value| value.is_finite())
            });
            let point = match point {
                [Some(x), Some(y), Some(z)] => [x, y, z],
                _ => {
                    valid = false;
                    break;
                }
            };
            path.push(point);
        }
        if valid {
            paths.insert(id, path);
        }
    }
    routes.sort_unstable();
    (routes, paths)
}

fn load_patrols(document: &Value) -> HashMap<i64, Vec<[f32; 3]>> {
    let mut paths = HashMap::new();
    let Some(Value::Array(patrols)) = document.get("kPatrolList") else {
        return paths;
    };
    for patrol in patrols {
        let Some(id) = patrol.get("id").and_then(Value::as_i64) else {
            continue;
        };
        let Some(points) = patrol.get("pathPoints").and_then(Value::as_array) else {
            continue;
        };
        if points.len() < 2 {
            continue;
        }
        let mut path = Vec::with_capacity(points.len());
        let mut valid = true;
        for point in points {
            let Some(point) = point.as_array().filter(|point| point.len() == 3) else {
                valid = false;
                break;
            };
            let point = [0, 1, 2].map(|index| {
                point
                    .get(index)
                    .and_then(Value::as_f64)
                    .map(|value| value as f32)
                    .filter(|value| value.is_finite())
            });
            let point = match point {
                [Some(x), Some(y), Some(z)] => [x, y, z],
                _ => {
                    valid = false;
                    break;
                }
            };
            path.push(point);
        }
        if valid {
            paths.insert(id, path);
        }
    }
    paths
}

fn point_at(point: &Value, face_field: &str) -> Option<MapPoint> {
    let position = point.get("position")?;
    Some(MapPoint {
        x: float(position, "x"),
        y: float(position, "y"),
        z: float(position, "z"),
        face: float(point, face_field),
    })
}

fn current_gathering_row(row: &Value) -> bool {
    let books = numbers(row, "_kMultiverseArray");
    books.is_empty() || books.iter().any(|book| *book == 0.0 || *book == 101.0)
}

/// Loads scene-editor point groups (`m_kGroups`). Each group's item ids name
/// entries in `m_kAllPoints`; malformed or missing entries are ignored.
fn load_scene_groups(document: &Value) -> HashMap<i32, Vec<i64>> {
    let Some(groups) = document.get("m_kGroups").and_then(Value::as_object) else {
        return HashMap::new();
    };
    let Some(points) = document.get("m_kAllPoints").and_then(Value::as_object) else {
        return HashMap::new();
    };
    let mut result = HashMap::new();
    for group in groups.values() {
        let id = int(group, "Id") as i32;
        let Some(items) = group.get("itemIdList").and_then(Value::as_array) else {
            continue;
        };
        let mut points_in_group = items
            .iter()
            .filter_map(int_value)
            .filter(|point| points.contains_key(&point.to_string()))
            .collect::<Vec<_>>();
        points_in_group.sort_unstable();
        points_in_group.dedup();
        if !points_in_group.is_empty() {
            result.insert(id, points_in_group);
        }
    }
    result
}

/// Loads one-metre air-wall cells, matching upstream `SceneEditorAirWalls.Read`.
fn load_air_walls(document: &Value) -> HashMap<i64, BTreeSet<(i32, i32)>> {
    document
        .get("m_kAirWalls")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(id, wall)| {
            let cells = wall
                .get("wallPoints")?
                .as_array()?
                .iter()
                .filter_map(|point| {
                    let x = point.get("x").and_then(Value::as_f64)?;
                    let z = point.get("z").and_then(Value::as_f64)?;
                    Some((x.floor() as i32, z.floor() as i32))
                })
                .collect::<BTreeSet<_>>();
            let id = id.parse().ok()?;
            (!cells.is_empty()).then_some((id, cells))
        })
        .collect()
}

fn load_spawn_groups(document: &Value) -> Vec<SpawnGroup> {
    let mut points: HashMap<i32, Vec<SpawnPoint>> = HashMap::new();
    if let Some(Value::Object(spawn_points)) = document.get("m_kWorldMonsterSpawnPoints") {
        for entry in spawn_points.values() {
            let group = int(entry, "monsterGroupId") as i32;
            let config_id = entry
                .get("m_kConfigIds")
                .and_then(Value::as_array)
                .and_then(|ids| ids.first())
                .and_then(int_value)
                .unwrap_or(0) as i32;
            let Some(position) = entry.get("position") else {
                continue;
            };
            points.entry(group).or_default().push(SpawnPoint {
                id: int(entry, "Id") as i32,
                x: float(position, "x"),
                y: float(position, "y"),
                z: float(position, "z"),
                face: float(entry, "direction"),
                config_id,
            });
        }
    }
    let Some(Value::Object(groups)) = document.get("m_kWorldMonsterSpawnGroups") else {
        return Vec::new();
    };
    let mut result = Vec::new();
    for entry in groups.values() {
        let id = int(entry, "Id") as i32;
        let pool = entry.get("m_bUseMaxMinRefreshId").and_then(Value::as_bool) == Some(true);
        let total = entry
            .get("genNumberRandomRange")
            .and_then(|range| range.get("x"))
            .and_then(number)
            .unwrap_or(0.0) as i32;
        let respawn_seconds = entry
            .get("reSpawnTime")
            .and_then(|time| time.get("x"))
            .and_then(number)
            .unwrap_or(5.0) as i32;
        let limits = entry
            .get("m_kMonsterRefreshLimitDatas")
            .and_then(Value::as_array)
            .map(|limits| {
                limits
                    .iter()
                    .map(|limit| {
                        (
                            int(limit, "m_kConfigId") as i32,
                            int(limit, "m_iLimitCount_min") as i32,
                            int(limit, "m_iLimitCount_max") as i32,
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        result.push(SpawnGroup {
            id,
            pool,
            total,
            respawn_seconds,
            limits,
            points: points.remove(&id).unwrap_or_default(),
        });
    }
    result
}

/// Finds `file_name` directly in `dir`, matching case-insensitively as the export's file names do.
/// Data-supplied names may not escape the directory.
fn find_case_insensitive(dir: &Path, file_name: &Path) -> Option<PathBuf> {
    require_data_dir(dir).ok()?;
    let confined = confined_file(dir, file_name).ok()?;
    let requested = confined.file_name()?.to_string_lossy();
    if confined.is_file() {
        return Some(confined);
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().eq_ignore_ascii_case(&requested) {
            return Some(entry.path());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn write(path: &Path, value: &Value) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
    }

    #[test]
    fn numbers_read_an_array_in_order() {
        let row = json!({"m_kState": {"Time": [0, 0.3, 1.267]}, "m_kAtkPoints": []});
        assert_eq!(numbers(&row["m_kState"], "Time"), vec![0.0, 0.3, 1.267]);
        assert!(numbers(&row, "m_kAtkPoints").is_empty());
        assert!(numbers(&row, "missing").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn data_reads_reject_links_special_files_and_oversize_inputs() {
        let root = sample_root();
        let outside = root.join("outside.json");
        write(&outside, &json!({"1": {"_iID": 1}}));
        let link = root.join("config/Linked.json");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert!(read_regular_file(&link, MAX_DATA_FILE_BYTES).is_err());

        let socket_path = std::env::temp_dir().join(format!("ro3s-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&socket_path);
        let socket = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
        assert_eq!(
            read_regular_file(&socket_path, MAX_DATA_FILE_BYTES)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidInput
        );
        drop(socket);
        std::fs::remove_file(socket_path).unwrap();

        let huge = root.join("config/Huge.json");
        std::fs::write(&huge, b"{}").unwrap();
        let file = OpenOptions::new().write(true).open(&huge).unwrap();
        file.set_len(MAX_DATA_FILE_BYTES + 1).unwrap();
        drop(file);
        assert!(read_regular_file(&huge, MAX_DATA_FILE_BYTES).is_err());

        let data = GameData::load(&root);
        assert!(!data.has_table("Linked"));
        assert!(!data.has_table("Huge"));
        assert!(read_regular_file(&outside, MAX_DATA_FILE_BYTES).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn scene_and_nav_paths_stay_below_their_roots() {
        let root = sample_root();
        write(
            &root.join("sceneeditor/outside.json"),
            &json!({"m_kBornPoints": [{"isDefault": true, "position": {"x": 1, "y": 2, "z": 3}}]}),
        );
        write(
            &root.join("config/MapConfig.json"),
            &json!({"1": {"_iID": 1, "_kResSceneEditorName": "../sceneeditor/outside", "_iMapResourceID": 1}}),
        );
        write(
            &root.join("config/MapResource.json"),
            &json!({"1": {"_iID": 1, "_kNavDataName": "../../outside_dynamicmapdata.bytes"}}),
        );
        let data = Arc::new(GameData::load(&root));
        let world = WorldData::new(data);
        let map = world.map(1);
        assert!(map.born.is_none());
        assert!(map.nav.is_none());
        assert!(world.map_is_valid(1));
    }

    #[test]
    fn skill_race_masks_do_not_overflow_for_invalid_race_ordinals() {
        let root = sample_root();
        write(
            &root.join("skills/skill_700001.json"),
            &json!({"700001": {"m_kSelectInfo": [{"m_kSelectType": 1, "m_kSelectRaceType": 1}]}}),
        );
        let data = GameData::load(&root);
        let row = json!({"_iScriptShow": 700001});
        assert!(data.skill_relation_for_race(&row, false, false, 1));
        assert!(!data.skill_relation_for_race(&row, false, false, 65));
        assert!(!data.skill_relation_for_race(&row, false, false, i32::MAX));
        assert!(!data.skill_relation_for_race(&row, false, false, i32::MIN));
    }

    static NEXT_SAMPLE_ROOT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn sample_root() -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "ro3-data-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let root = root.with_extension(format!(
            "{}",
            NEXT_SAMPLE_ROOT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        write(
            &root.join("config/Localization_en.json"),
            &json!({
                "1": {"_iID": 1, "_kDes": "Lv. @{1} Ore Vein"},
                "2": {"_iID": 2, "_kDes": "Prontera South Gate"},
                "3": {"_iID": 3, "_kDes": "Green Potion"}
            }),
        );
        write(
            &root.join("config/ItemConfig.json"),
            &json!({"501": {"_iID": 501, "_iName": [3]}}),
        );
        write(
            &root.join("config/JobConfig.json"),
            &json!({"1000": {"_iID": 1000, "_kAttri": [[113, 700], [101, 120]]}}),
        );
        write(
            &root.join("config/NPCConfig.json"),
            &json!({
                "7010001": {"_iID": 7010001, "_kName": [1, "1"], "_iCamp": 1},
                "7010002": {"_iID": 7010002, "_kName": [2], "_iCamp": 2},
                "150001": {"_iID": 150001, "_iNPCType": 1, "_iLevel": 5, "_iAttribute": 9001,
                           "_iAI": 20000001, "_iCamp": 2, "_iElement": 3, "_iRace": 1, "_iSize": 1,
                           "_kAttriScale": [[101, 12000]], "_kSkills": [600101],
                           "_iBodyRemainTime": 1200},
                "150002": {"_iID": 150002, "_iNPCType": 1, "_iLevel": 3, "_iAttribute": 9001,
                           "_iAI": 20000004, "_iCamp": 1, "_iElement": 1,
                           "_kSkills": [600102, 600103]},
                "150003": {"_iID": 150003, "_iNPCType": 1, "_iLevel": 1, "_iCamp": 1}
            }),
        );
        write(
            &root.join("config/SkillConfig.json"),
            &json!({
                "600101": {"_iID": 600101, "_iIsNormalAtk": 1, "_iActionTime": 700,
                           "_iCD": 1500, "_iDistanceMax": 250, "_iScriptShow": 700001},
                "600102": {"_iID": 600102, "_kScriptLogic": "Test_Attacking",
                           "_iActionTime": 400, "_iCD": 900, "_iDistanceMax": 150},
                "600103": {"_iID": 600103, "_kScriptLogic": "Test_Fireball",
                           "_iActionTime": 200, "_iCD": 100, "_iDistanceMax": 900}
            }),
        );
        write(
            &root.join("skills/skill_700001.json"),
            &json!({"700001": {"m_kAtkPoints": [0.35]}}),
        );
        write(
            &root.join("config/AIConfig.json"),
            &json!({
                "20000001": {"_iID": 20000001, "_iRoamDis": 500, "_iRoamTime": 2500,
                             "_iViewRange": 800, "_iChaseDistance": 1800},
                "20000004": {"_iID": 20000004, "_iUnFightParam": [900, 0]}
            }),
        );
        write(
            &root.join("config/AttriMonsterConfig.json"),
            &json!({"9001": {"_iID": 9001, "_kAttri": [[101, 500], [102, 10], [103, 20], [104, 5],
                                                     [105, 3], [106, 2], [109, 12], [110, 8], [111, 1], [113, 140]]}}),
        );
        write(
            &root.join("config/MapConfig.json"),
            &json!({"10111": {"_iID": 10111, "_kName": [2], "_kResSceneEditorName": "south_gate",
                              "_iMapResourceID": 501}}),
        );
        write(
            &root.join("config/MapResource.json"),
            &json!({"501": {"_iID": 501, "_kNavDataName": "south_gatedata.bytes"}}),
        );
        std::fs::create_dir_all(root.join("nav")).unwrap();
        std::fs::write(
            root.join("nav/south_gate_dynamicmapdata.bytes"),
            crate::nav::synthetic_grid(4, 4, &[(1, 1)], &[], 0, &[]),
        )
        .unwrap();
        write(
            &root.join("sceneeditor/south_gate.json"),
            &json!({
                "m_kBornPoints": [
                    {"isDefault": false, "position": {"x": 1.0, "y": 2.0, "z": 3.0}, "direction": 90.0},
                    {"isDefault": true, "position": {"x": 156.0, "y": 0.0, "z": 192.0}, "direction": 45.0}
                ],
                "m_kResurrectionPointList": [
                    {"position": {"x": 10.0, "y": 0.0, "z": 20.0}, "direction": 180.0}
                ],
                "m_kAllPoints": {
                    "7": {"position": {"x": 5.0, "y": 0.0, "z": 6.0}, "direction": 30.0, "isOnGround": false}
                },
                "m_kTaskPoints": {
                    "7": {"npcId": 7010001, "position": {"x": 50.0, "y": 0.0, "z": 60.0}, "eulerAnglesY": 90.0},
                    "8": {"npcId": 7010002, "position": {"x": 8.0, "y": 0.0, "z": 9.0}, "eulerAnglesY": 180.0}
                },
                "kNpcList": {
                    "0": {"NpcTag": 2, "IsServerNpc": true, "NpcId": 7010001, "x": 160.0, "y": 0.0, "z": 190.0, "FaceDirection": 90.0, "Id": 11},
                    "1": {"NpcTag": 26, "NpcId": 7010002, "x": 150.0, "y": 0.5, "z": 180.0, "eulerAnglesY": 180.0, "Id": 12},
                    "2": {"NpcTag": 2, "IsServerNpc": false, "NpcId": 7010001, "x": 0.0, "y": 0.0, "z": 0.0, "Id": 13}
                },
                "m_kWorldMonsterSpawnPoints": {
                    "1": {"Id": 1, "monsterGroupId": 9, "m_kConfigIds": [150001], "position": {"x": 200.0, "y": 0.0, "z": 210.0}, "direction": 270.0}
                },
                "m_kWorldMonsterSpawnGroups": {
                    "9": {"Id": 9, "m_bUseMaxMinRefreshId": false, "genNumberRandomRange": {"x": 3.0}, "reSpawnTime": {"x": 7.0},
                          "m_kMonsterRefreshLimitDatas": [{"m_kConfigId": 150001, "m_iLimitCount_min": 1, "m_iLimitCount_max": 3}]}
                }
            }),
        );
        root
    }

    #[test]
    fn loads_tables_and_resolves_localized_text() {
        let root = sample_root();
        let data = GameData::load(&root);
        assert_eq!(
            data.text_of(data.row("NPCConfig", 7010001).unwrap(), "_kName"),
            "Lv. 1 Ore Vein"
        );
        assert_eq!(data.item_name(501), "Green Potion");
        assert_eq!(data.text_of_value(&json!([2])), "Prontera South Gate");
        assert_eq!(data.job_attributes(1000).get(&113), Some(&700));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn display_overlay_does_not_change_logic_text() {
        let root = sample_root();
        let pack = root.join("localization/zh-CN");
        std::fs::create_dir_all(&pack).unwrap();
        std::fs::write(
            pack.join("text.json"),
            r#"{"1":"@{1} 级矿脉","2":"普隆德拉南门","3":"绿色药水"}"#,
        )
        .unwrap();
        let data = GameData::load_with_localization(
            &root,
            localization::LocalizationSettings {
                locale: Some("zh-CN".into()),
                dir: Some(root.join("localization")),
            },
        );
        assert_eq!(data.text(1), "Lv. @{1} Ore Vein");
        assert_eq!(data.display_text(1), "@{1} 级矿脉");
        assert_eq!(data.text_of_value(&json!([1, "1"])), "Lv. 1 Ore Vein");
        assert_eq!(data.display_text_of_value(&json!([1, "1"])), "1 级矿脉");
        assert_eq!(data.item_name(501), "绿色药水");
        assert_eq!(data.map_name(10111), "普隆德拉南门");
        assert_eq!(data.localization_report().translated, 3);

        let world = WorldData::new(Arc::new(data));
        assert_eq!(world.map(10111).npcs[0].name, "1 级矿脉");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn loads_scene_point_groups_and_drops_missing_points() {
        let groups = load_scene_groups(&json!({
            "m_kAllPoints": {"72":{"Id":72},"73":{"Id":73},"74":{"Id":74}},
            "m_kGroups": {
                "71":{"Id":71,"itemIdList":[74,72,72,999]},
                "72":{"Id":72,"itemIdList":[999]},
                "73":{"Id":73,"itemIdList":[]}
            }
        }));
        assert_eq!(groups, HashMap::from([(71, vec![72, 74])]));
    }

    #[test]
    fn parses_guide_routes_and_rejects_incomplete_paths() {
        let (routes, paths) = load_guides(&json!({
            "m_kGuidePoints": {
                "36": {"pointList": [{"x":3.0,"y":4.0,"z":5.0},{"x":6.0,"y":7.0,"z":8.0}]},
                "25": {"pointList": [{"x":1.0,"y":2.0,"z":3.0},{"x":4.0,"y":5.0,"z":6.0}]},
                "26": {"pointList": [{"x":1.0,"y":2.0},{"x":4.0,"y":5.0,"z":6.0}]},
                "27": {"pointList": [{"x":1.0,"y":2.0,"z":3.0}]},
                "bad": {"pointList": [{"x":1.0,"y":2.0,"z":3.0},{"x":4.0,"y":5.0,"z":6.0}]}
            }
        }));
        assert_eq!(routes, vec![25, 26, 36]);
        assert_eq!(paths[&25], vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]]);
        assert_eq!(paths[&36], vec![[3.0, 4.0, 5.0], [6.0, 7.0, 8.0]]);
        assert!(!paths.contains_key(&26));
        assert!(!paths.contains_key(&27));
        assert_eq!(load_guides(&json!({})), (Vec::new(), HashMap::new()));
    }

    #[test]
    fn parses_patrol_paths_and_rejects_incomplete_points() {
        let paths = load_patrols(&json!({
            "kPatrolList": [
                {"id":97,"pathPoints":[[1.0,2.0,3.0],[4.0,5.0,6.0]]},
                {"id":95,"pathPoints":[[1.0,2.0],[4.0,5.0,6.0]]},
                {"id":96,"pathPoints":[[1.0,2.0,3.0]]},
                {"id":94,"pathPoints":[[1.0,2.0,3.0],[4.0,5.0,6.0],[7.0,8.0]]}
            ]
        }));
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[&97], vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]]);
        assert!(load_patrols(&json!({})).is_empty());
    }

    #[test]
    fn parses_scene_regions_and_measures_nearby_reports() {
        let regions = load_regions(&json!({
            "m_kRegins": {
                "5": {"center":{"x":10.0,"y":0.0,"z":20.0},"width":8.0,"length":12.0,
                      "actions":"36|11","shapeType":2,"direction":90.0}
            }
        }));
        let region = &regions[&5];
        assert_eq!(region.actions, "36|11");
        assert!(region.near([10.0, 0.0, 20.0]));
        assert!(region.near([26.0, 0.0, 20.0]));
        assert!(!region.near([28.0, 0.0, 20.0]));
        assert!(region.contains([10.0, 0.0, 20.0]));
        assert!(region.contains([13.9, 0.0, 20.0]));
        assert!(region.contains([10.0, 0.0, 14.1]));
        assert!(!region.contains([10.0, 0.0, 26.0]));
        assert!(!region.contains([10.0, 0.0, 28.0]));
        assert!(!region.contains([18.0, 0.0, 20.0]));
        // Strict rectangle edges in the rotated local frame.
        let axis_aligned = MapRegion {
            direction: 0.0,
            ..region.clone()
        };
        assert!(!axis_aligned.contains([16.0, 0.0, 20.0]));
        assert!(!axis_aligned.contains([10.0, 0.0, 24.0]));
        let circle = MapRegion {
            id: 6,
            x: 0.0,
            y: 0.0,
            z: 0.0,
            width: 0.0,
            length: 5.0,
            actions: String::new(),
            shape: 1,
            direction: 0.0,
        };
        assert!(circle.contains([3.0, 0.0, 3.9]));
        assert!(!circle.contains([4.0, 0.0, 4.0]));
        assert!(!circle.contains([5.0, 0.0, 0.0]));
    }

    #[test]
    fn loads_gathering_points_from_refresh_info_candidates() {
        let root = sample_root();
        write(
            &root.join("config/NPCConfig.json"),
            &json!({
                "7010001": {"_iID": 7010001, "_iNPCType": 2, "_iNPCSubType": 12,
                           "_iSubTypeValue": 100100, "_kMultiverseArray": [0]},
                "7010002": {"_iID": 7010002, "_iNPCType": 2, "_iNPCSubType": 12,
                           "_iSubTypeValue": 100200, "_kMultiverseArray": [101]},
                "7010003": {"_iID": 7010003, "_iNPCType": 2, "_iNPCSubType": 12,
                           "_iSubTypeValue": 999999, "_kMultiverseArray": [0]}
            }),
        );
        write(
            &root.join("config/LifeCollectionConfig.json"),
            &json!({
                "100100": {"_iCollectionId": 100100, "_iMapIds": [10111], "_kMultiverseArray": [0]},
                "100200": {"_iCollectionId": 100200, "_iMapIds": [10111], "_kMultiverseArray": [101]}
            }),
        );
        write(
            &root.join("config/RefreshInfo.json"),
            &json!({"77": {"_iMinExistUnitNum": 1, "_iUnitNum": 3, "_iRefreshTime": 12,
                           "_kUnitIDs": [[7010001, 1000], [7010002, 500], [7010003, 100]]}}),
        );
        let scene_path = root.join("sceneeditor/south_gate.json");
        let mut scene: Value =
            serde_json::from_slice(&std::fs::read(&scene_path).unwrap()).unwrap();
        scene["m_kWorldMonsterSpawnPoints"]["77"] = json!({
            "Id": 77, "monsterGroupId": 77, "m_iRefreshId": 77,
            "position": {"x": 12.0, "y": 0.0, "z": 13.0}, "direction": 45.0
        });
        scene["m_kWorldMonsterSpawnGroups"]["77"] = json!({
            "Id": 77, "useRefreshInfo": true, "m_iRefreshId": 77
        });
        write(&scene_path, &scene);
        let world = WorldData::new(Arc::new(GameData::load(&root)));
        let points = &world.map(10111).gathering_points;
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].id, 77);
        assert_eq!(points[0].candidates, vec![(7010001, 1000), (7010002, 500)]);
        assert_eq!(points[0].target_population, 3);
        assert_eq!(points[0].minimum_population, 1);
        assert_eq!(points[0].refresh_seconds, 12);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn loads_npcs_born_and_spawn_groups() {
        let root = sample_root();
        let data = Arc::new(GameData::load(&root));
        let world = WorldData::new(data);
        let map = world.map(10111);
        assert_eq!(map.scene, 10111);
        assert_eq!(
            map.born,
            Some(MapPoint {
                x: 156.0,
                y: 0.0,
                z: 192.0,
                face: 45.0
            })
        );
        assert_eq!(map.revive.unwrap().face, 180.0);
        assert_eq!(map.points.len(), 2);
        assert_eq!(
            map.points[&7],
            MapPoint {
                x: 5.0,
                y: 0.0,
                z: 6.0,
                face: 30.0
            }
        );
        assert_eq!(
            map.points[&8],
            MapPoint {
                x: 8.0,
                y: 0.0,
                z: 9.0,
                face: 180.0
            }
        );
        assert!(!map.monster_points.contains(&8));
        assert_eq!(
            map.task_npc_points[&7010002],
            vec![MapPoint {
                x: 8.0,
                y: 0.0,
                z: 9.0,
                face: 180.0
            }]
        );
        assert_eq!(map.off_ground_points, vec![7]);
        // The non-server NPC is skipped; the portal stays and both get stable uids.
        assert_eq!(map.npcs.len(), 2);
        assert_eq!(map.npcs[0].name, "Lv. 1 Ore Vein");
        assert_eq!(map.npcs[0].kind, WorldNpcKind::Npc);
        assert_eq!(map.npcs[1].kind, WorldNpcKind::Portal);
        assert_eq!(map.portal(99), None);
        assert_eq!(map.npcs[0].uid, (1i64 << 40) | (10111 << 16));
        assert_eq!(map.npcs[1].uid, (1i64 << 40) | (10111 << 16) | 1);
        let group = &map.spawn_groups[0];
        assert_eq!((group.id, group.total, group.respawn_seconds), (9, 3, 7));
        assert_eq!(group.points.len(), 1);
        assert_eq!(group.points[0].config_id, 150001);
        // `_kNavDataName` "south_gatedata.bytes" turns into "*_dynamicmapdata.bytes".
        let nav = map.nav.as_ref().expect("a nav grid");
        assert_eq!((nav.width(), nav.height()), (4, 4));
        assert!(nav.is_walkable(0.5, 0.0, 0.5));
        assert!(!nav.is_walkable(1.5, 0.0, 1.5));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn corrupt_scene_documents_are_cached_as_invalid_not_empty_successes() {
        for document in ["not json", "[]"] {
            let root = sample_root();
            std::fs::write(root.join("sceneeditor/south_gate.json"), document).unwrap();
            let world = WorldData::new(Arc::new(GameData::load(&root)));
            let first = world.map(10111);
            assert!(!world.map_is_valid(10111));
            assert!(world.map_error(10111).is_some());
            assert!(first.npcs.is_empty());
            assert!(first.born.is_none());
            let second = world.map(10111);
            assert!(Arc::ptr_eq(&first, &second));
            assert_eq!(world.map_error(10111), world.map_error(10111));
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn scene_npcs_ground_by_kind_and_leave_portals_and_air_npcs_alone() {
        let root = sample_root();
        let data = Arc::new(GameData::load(&root));
        let world = WorldData::new(data);
        let nav_path = root.join("nav/test-grid.bytes");
        std::fs::write(
            &nav_path,
            crate::nav::synthetic_grid(4, 4, &[], &[((2, 2), 250)], 0, &[]),
        )
        .unwrap();
        let mut map = MapWorld {
            scene: 10111,
            nav: Some(Arc::new(crate::nav::NavGrid::load(&nav_path).unwrap())),
            ..Default::default()
        };
        let document = json!({"kNpcList": {
            "0": {"NpcTag": 2, "IsServerNpc": true, "NpcId": 7010001, "x": 0.5, "y": -2.0, "z": 0.5},
            "1": {"NpcTag": 2, "IsServerNpc": true, "NpcId": 7010001, "x": 1.5, "y": -2.0, "z": 1.5, "isOnGround": false},
            "2": {"NpcTag": 2, "IsServerNpc": true, "NpcId": 7010001, "x": 2.5, "y": -2.0, "z": 2.5},
            "3": {"NpcTag": 26, "NpcId": 7010002, "x": 3.5, "y": -2.0, "z": 3.5},
            "4": {"NpcTag": 28, "NpcId": 7010001, "x": 2.5, "y": -2.0, "z": 2.5, "isOnGround": false}
        }});
        world.load_npcs(&document, 10111, &mut map);
        assert_eq!(map.npcs[0].y, 0.0);
        assert_eq!(map.npcs[1].y, -2.0);
        assert_eq!(map.npcs[2].y, 2.5);
        assert_eq!(map.npcs[3].y, -2.0);
        assert_eq!(map.npcs[4].y, 2.5);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn portal_targets_arrivals_and_kafra_allowlist_come_from_exports() {
        let root = sample_root();
        let path = root.join("sceneeditor/south_gate.json");
        let mut document: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let portal = document["kNpcList"]["1"].as_object_mut().unwrap();
        portal.insert("TravelPointID".into(), json!(99));
        portal.insert(
            "TravelTargetInfoArray".into(),
            json!([
                {"MapID": 20222, "TravelPointID": 4}, {"MapID": 30333, "TravelPointID": 5}
            ]),
        );
        portal.insert("FootholdPos_x".into(), json!(1.5));
        portal.insert("FootholdPos_y".into(), json!(-0.5));
        portal.insert("FootholdPos_z".into(), json!(2.5));
        portal.insert("FootholdPosRot".into(), json!(270));
        std::fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
        std::fs::write(
            root.join("sceneeditor/MapLinkData.json"),
            br#"{"Capra":{"20222":{},"bad":{}}}"#,
        )
        .unwrap();
        let world = WorldData::new(Arc::new(GameData::load(&root)));
        let map = world.map(10111);
        assert_eq!(map.portal(99).unwrap().target(), Some((20222, 4)));
        assert_eq!(map.portal(99).unwrap().travel_point_id(), 99);
        assert_eq!(
            map.portal(99).unwrap().arrival(),
            MapPoint {
                x: 151.5,
                y: 0.0,
                z: 182.5,
                face: 270.0
            }
        );
        assert!(world.is_kafra_destination(20222));
        assert!(!world.is_kafra_destination(30333));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn missing_or_malformed_kafra_links_are_empty_not_permissive() {
        let root = sample_root();
        let world = WorldData::new(Arc::new(GameData::load(&root)));
        assert!(!world.is_kafra_destination(10111));
        std::fs::write(root.join("sceneeditor/MapLinkData.json"), b"not json").unwrap();
        let world = WorldData::new(Arc::new(GameData::load(&root)));
        assert!(!world.is_kafra_destination(10111));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn wing_spots_use_authored_points_then_the_arrival_fallback() {
        let mut map = MapWorld {
            scene: 1,
            born: Some(MapPoint {
                x: 1.0,
                y: 2.0,
                z: 3.0,
                face: 4.0,
            }),
            ..Default::default()
        };
        assert_eq!(map.wing_spots(), vec![map.born.unwrap()]);
        let point = MapPoint {
            x: 5.0,
            y: 6.0,
            z: 7.0,
            face: 8.0,
        };
        map.points.insert(9, point);
        assert_eq!(map.wing_spots(), vec![point]);
    }

    #[test]
    fn butterfly_wing_arrival_prefers_a_flagged_kafra_then_born() {
        let born = MapPoint {
            x: 1.0,
            y: 2.0,
            z: 3.0,
            face: 4.0,
        };
        let mut map = MapWorld {
            scene: 1,
            born: Some(born),
            ..Default::default()
        };
        assert_eq!(map.kafra_arrival(), Some(born));
        map.npcs.push(WorldNpc {
            uid: 1,
            scene: 1,
            kind: WorldNpcKind::Kafra,
            npc_id: 1,
            name: String::new(),
            camp: 0,
            x: 5.0,
            y: 6.0,
            z: 7.0,
            face: 8.0,
            is_kapula_arrival: true,
            entry: Value::Null,
        });
        assert_eq!(
            map.kafra_arrival(),
            Some(MapPoint {
                x: 5.0,
                y: 6.0,
                z: 7.0,
                face: 8.0
            })
        );
    }

    #[test]
    fn skill_relations_follow_selector_masks_and_typed_fallback() {
        let root = std::env::temp_dir().join(format!(
            "ro3-skill-relation-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("skills")).unwrap();
        std::fs::write(
            root.join("skills/skill_700003.json"),
            json!({"700003": {"m_kSelectInfo": [
                {"m_kSelectType": 2, "m_kSelectSubType": 2},
                {"m_kSelectType": 2, "m_kSelectSubType": 16}
            ]}})
            .to_string(),
        )
        .unwrap();
        let data = GameData::load(&root);
        let row = json!({"_iScriptShow": 700003, "_iDmgType": 2});
        assert!(data.skill_relation(&row, true, true));
        assert!(data.skill_relation(&row, true, false));
        assert!(!data.skill_relation(&row, false, true));
        assert!(!data.skill_relation(&row, false, false));
        let self_only = json!({"_iScriptShow": 700003, "_iDmgType": 2});
        std::fs::write(
            root.join("skills/skill_700003.json"),
            json!({"700003": {"m_kSelectInfo": [
                {"m_kSelectType": 2, "m_kSelectSubType": 2}
            ]}})
            .to_string(),
        )
        .unwrap();
        let data = GameData::load(&root);
        assert!(data.skill_relation(&self_only, true, true));
        assert!(!data.skill_relation(&self_only, true, false));
        let fallback = json!({"_iScriptShow": 700004, "_iDmgType": 3});
        assert!(data.skill_relation(&fallback, true, false));
        assert!(!data.skill_relation(&fallback, false, false));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn resolves_monster_templates_from_attributes() {
        let root = sample_root();
        let data = GameData::load(&root);
        let template = MonsterTemplate::resolve(&data, 150001).expect("a monster row");
        assert_eq!(template.level, 5);
        // 500 scaled by 12000/10000.
        assert_eq!(template.max_hp, 600);
        assert_eq!(template.atk, 20);
        assert_eq!(template.speed_cm, 140);
        assert_eq!((template.camp, template.element), (2, 3));
        assert!(!template.aggressive);
        assert_eq!(template.roam_distance, 5.0);
        assert_eq!(template.roam_time_ms, 2500);
        assert_eq!(template.view_range, 8.0);
        // No _iUnFightParam: the chase distance (1800 cm) is the leash.
        assert_eq!(template.leash_distance, 18.0);
        // The flagged normal attack gives the swing pacing and the attack range.
        assert_eq!(template.normal_attack, 600101);
        assert_eq!(template.skill_ms, 700);
        assert_eq!(template.swing_interval_ms, 1500);
        assert_eq!(template.attack_range, 2.5);
        // skills/skill_700001.json's first m_kAtkPoints (0.35 s) is the hit moment.
        assert_eq!(template.hit_point_ms, 350);
        // The corpse stays for _iBodyRemainTime, floored at upstream's 500 ms.
        assert_eq!(template.body_remain_ms, 1200);
        assert!(data.skill_template(700001).is_some());
        assert!(data.skill_template(700002).is_none());
        let aggressive = MonsterTemplate::resolve(&data, 150002).expect("a monster row");
        assert!(aggressive.aggressive);
        assert_eq!(aggressive.roam_distance, 0.0);
        // An AI row without _iRoamTime still floors at 2000 ms (8000 only without a row).
        assert_eq!(aggressive.roam_time_ms, 2000);
        assert_eq!(aggressive.leash_distance, 9.0);
        // Unflagged rows are swings when their script logic is named as one ("Test_Attacking",
        // not the shorter-cooldown "Test_Fireball").
        assert_eq!(aggressive.normal_attack, 600102);
        assert_eq!(aggressive.skill_ms, 400);
        assert_eq!(aggressive.swing_interval_ms, 900);
        assert_eq!(aggressive.attack_range, 1.5);
        // No show template for 600102: the hit lands at upstream's default 0.2 s.
        assert_eq!(aggressive.hit_point_ms, 200);
        // A monster without a normal attack keeps upstream's defaults.
        let unarmed = MonsterTemplate::resolve(&data, 150003).expect("a monster row");
        assert_eq!((unarmed.normal_attack, unarmed.skill_ms), (0, 1000));
        assert_eq!(
            (unarmed.swing_interval_ms, unarmed.attack_range),
            (2000, 2.0)
        );
        assert_eq!(unarmed.hit_point_ms, 200);
        assert_eq!(unarmed.body_remain_ms, 500);
        // A town NPC is not a monster.
        assert!(MonsterTemplate::resolve(&data, 7010001).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_unknown_scene_is_empty_and_does_not_fail() {
        let root = sample_root();
        let data = Arc::new(GameData::load(&root));
        let world = WorldData::new(data);
        let map = world.map(99999);
        assert!(map.npcs.is_empty() && map.spawn_groups.is_empty() && map.born.is_none());
        let _ = std::fs::remove_dir_all(root);
    }
}
