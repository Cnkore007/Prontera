//! Durable guild roster and membership transitions.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::{Db, DbError};
use rusqlite::OptionalExtension;
use serde_json::json;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildRow {
    pub id: i64,
    pub name: String,
    pub announce: String,
    pub icon: Vec<u8>,
    pub leader_id: i64,
    pub created: i64,
    pub status: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildMemberRow {
    pub guild_id: i64,
    pub role_id: i64,
    pub name: String,
    pub career: i32,
    pub level: i32,
    pub power: i64,
    pub joined: i64,
    pub official: i64,
    pub last_login: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildApplicationRow {
    pub guild_id: i64,
    pub role_id: i64,
    pub name: String,
    pub career: i32,
    pub level: i32,
    pub power: i64,
    pub applied: i64,
}

/// A guild row joined with its founding state (`GuildService.Responders`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildFoundingRow {
    pub guild: GuildRow,
    /// Unix milliseconds; 0 once the guild is no longer being founded.
    pub helper_deadline_ms: i64,
    /// True when responders join without founder approval.
    pub auto_create_helper: bool,
    /// Item entry charged at creation, refunded if the founding fails; 0 if free.
    pub founding_item: i32,
    /// Item count charged at creation; 0 if free.
    pub founding_count: i64,
}

/// Outcome of a founder approving or rejecting one queued responder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelperDecision {
    /// The responder joined the guild.
    pub accepted: bool,
    /// This join reached the responder limit and made the guild Normal.
    pub formed: bool,
    /// The queued response was removed (on a join/rejection, not on a missing target).
    pub removed: bool,
}

/// One founding that expired and was cancelled, with its refund.
#[derive(Debug, Clone, PartialEq)]
pub struct ExpiredFounding {
    pub guild_id: i64,
    pub founder_id: i64,
    pub members: Vec<i64>,
    /// The items added to the founder's bag by this refund, empty when free.
    pub refund_items: Vec<crate::roles::ItemRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum GuildLogParam {
    Int(i64),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildBuildingRow {
    pub building_type: i64,
    pub level: i64,
    pub end_time: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildLogRow {
    pub id: i64,
    pub guild_id: i64,
    pub kind: i32,
    pub cfg_id: i64,
    pub players: Vec<i64>,
    pub param: Vec<GuildLogParam>,
    pub time: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildLeave {
    pub guild_id: i64,
    pub disbanded: bool,
    pub new_leader: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct GuildChallengeUpdate {
    pub expected: Option<Vec<u8>>,
    pub next: Vec<u8>,
}

#[derive(Clone)]
pub struct GuildStore {
    db: Arc<Db>,
}

#[derive(Debug, Clone, Copy)]
struct GuildShape {
    status: i32,
    helper_deadline_ms: i64,
    auto_create_helper: bool,
    founding_item: i32,
    founding_count: i64,
}

impl GuildShape {
    const NORMAL: Self = Self {
        status: 2,
        helper_deadline_ms: 0,
        auto_create_helper: false,
        founding_item: 0,
        founding_count: 0,
    };
}

impl GuildStore {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create(
        &self,
        role_id: i64,
        name: String,
        career: i32,
        level: i32,
        power: i64,
        announce: String,
        icon: Vec<u8>,
        now: i64,
    ) -> Result<i64, DbError> {
        self.create_inner(
            role_id,
            name,
            career,
            level,
            power,
            announce,
            icon,
            now,
            None,
            GuildShape::NORMAL,
        )
        .await
        .map(|(guild_id, _)| guild_id)
    }

    /// Instant founding with an item cost. The cost, guild, membership and role ownership
    /// commit together; insufficient items or a duplicate name leaves the bag untouched.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_with_cost(
        &self,
        role_id: i64,
        name: String,
        career: i32,
        level: i32,
        power: i64,
        announce: String,
        icon: Vec<u8>,
        cost: (i32, i64),
        now: i64,
    ) -> Result<(i64, Vec<crate::roles::ItemRow>), DbError> {
        self.create_inner(
            role_id,
            name,
            career,
            level,
            power,
            announce,
            icon,
            now,
            Some(cost),
            GuildShape::NORMAL,
        )
        .await
    }

    /// A PreCreate guild waiting for responders (`GuildService.RespondAsync`). The optional
    /// item cost is deducted now, exactly like [`Self::create_with_cost`], and remembered on
    /// the guild so a cancel or timeout can refund it. Returns the committed bag.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_founding(
        &self,
        role_id: i64,
        name: String,
        career: i32,
        level: i32,
        power: i64,
        announce: String,
        icon: Vec<u8>,
        auto_create_helper: bool,
        deadline_ms: i64,
        cost: Option<(i32, i64)>,
        now: i64,
    ) -> Result<(i64, Vec<crate::roles::ItemRow>), DbError> {
        let (founding_item, founding_count) = match cost {
            Some((entry, count)) => {
                if entry <= 0 || count <= 0 || count > i64::from(i32::MAX) {
                    return Err(DbError::Rejected);
                }
                (entry, count)
            }
            None => (0, 0),
        };
        self.create_inner(
            role_id,
            name,
            career,
            level,
            power,
            announce,
            icon,
            now,
            cost,
            GuildShape {
                status: 1,
                helper_deadline_ms: deadline_ms,
                auto_create_helper,
                founding_item,
                founding_count,
            },
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn create_inner(
        &self,
        role_id: i64,
        name: String,
        career: i32,
        level: i32,
        power: i64,
        announce: String,
        icon: Vec<u8>,
        now: i64,
        cost: Option<(i32, i64)>,
        shape: GuildShape,
    ) -> Result<(i64, Vec<crate::roles::ItemRow>), DbError> {
        self.db
            .write(move |conn| {
                let (current, role_name): (i64, String) = conn.query_row(
                    "SELECT guild_id, name FROM role WHERE id = ?1",
                    [role_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                if current != 0 {
                    return Err(DbError::Rejected);
                }
                let mut remaining = cost.map_or(0, |(_, count)| count);
                if let Some((entry, count)) = cost {
                    if entry <= 0 || count <= 0 {
                        return Err(DbError::Rejected);
                    }
                    let mut stmt = conn.prepare(
                        "SELECT guid, stack FROM item WHERE role_id = ?1 AND entry = ?2 ORDER BY guid",
                    )?;
                    let rows = stmt
                        .query_map((role_id, entry), |row| {
                            Ok((row.get::<_, i64>(0)?, row.get::<_, i32>(1)?))
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    for (guid, stack) in rows {
                        let taken = remaining.min(i64::from(stack));
                        if taken <= 0 {
                            continue;
                        }
                        if taken == i64::from(stack) {
                            conn.execute(
                                "DELETE FROM item WHERE role_id = ?1 AND guid = ?2",
                                (role_id, guid),
                            )?;
                        } else {
                            conn.execute(
                                "UPDATE item SET stack = stack - ?1 WHERE role_id = ?2 AND guid = ?3",
                                (taken, role_id, guid),
                            )?;
                        }
                        remaining -= taken;
                    }
                    if remaining != 0 {
                        return Err(DbError::Rejected);
                    }
                }
                conn.execute(
                    "INSERT INTO guild(
                        name, announce, icon, leader_id, created, status,
                        helper_deadline, auto_create_helper, founding_item, founding_count
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    rusqlite::params![
                        &name,
                        &announce,
                        &icon,
                        role_id,
                        now,
                        shape.status,
                        shape.helper_deadline_ms,
                        shape.auto_create_helper,
                        shape.founding_item,
                        shape.founding_count,
                    ],
                )?;
                let guild_id = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO guild_permission(guild_id, official, right_id)
                     SELECT ?1, official, right_id FROM guild_right_template",
                    [guild_id],
                )?;
                conn.execute(
                    "UPDATE guild SET permissions_initialized = 1 WHERE id = ?1",
                    [guild_id],
                )?;
                conn.execute(
                    "INSERT INTO guild_member(
                        guild_id, role_id, name, career, level, power, joined, official, last_login
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?7)",
                    (guild_id, role_id, &role_name, career, level, power, now),
                )?;
                conn.execute(
                    "UPDATE role SET guild_id = ?1 WHERE id = ?2",
                    (guild_id, role_id),
                )?;
                let items = load_role_items(conn, role_id)?;
                Ok((guild_id, items))
            })
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn add_member(
        &self,
        guild_id: i64,
        role_id: i64,
        name: String,
        career: i32,
        level: i32,
        power: i64,
        now: i64,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                let current: i64 = conn.query_row(
                    "SELECT guild_id FROM role WHERE id = ?1",
                    [role_id],
                    |row| row.get(0),
                )?;
                if current != 0 {
                    return Err(DbError::Rejected);
                }
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM guild_member WHERE guild_id = ?1",
                    [guild_id],
                    |row| row.get(0),
                )?;
                if count >= 50 {
                    return Err(DbError::Rejected);
                }
                conn.execute(
                    "DELETE FROM guild_application
                     WHERE guild_id = ?1 AND role_id = ?2 AND kind = 0",
                    (guild_id, role_id),
                )?;
                conn.execute(
                    "INSERT INTO guild_member(
                        guild_id, role_id, name, career, level, power, joined, official, last_login
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 20, ?7)",
                    (guild_id, role_id, &name, career, level, power, now),
                )?;
                conn.execute(
                    "UPDATE role SET guild_id = ?1 WHERE id = ?2",
                    (guild_id, role_id),
                )?;
                Ok(())
            })
            .await
    }

    pub async fn leave(&self, role_id: i64) -> Result<Option<GuildLeave>, DbError> {
        self.db.write(move |conn| leave_tx(conn, role_id)).await
    }

    /// Removes a target only after verifying that they belong to the actor's guild.
    /// Permission checks remain the caller's responsibility; the membership check and
    /// removal share one transaction so a stale target cannot be removed from elsewhere.
    pub async fn kick(
        &self,
        actor_guild_id: i64,
        target_role_id: i64,
    ) -> Result<Option<GuildLeave>, DbError> {
        if actor_guild_id <= 0 || target_role_id <= 0 {
            return Err(DbError::Rejected);
        }
        self.db
            .write(move |conn| {
                let target_guild: Option<i64> = conn
                    .query_row(
                        "SELECT guild_id FROM guild_member WHERE role_id = ?1",
                        [target_role_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if target_guild != Some(actor_guild_id) {
                    return Err(DbError::Rejected);
                }
                leave_tx(conn, target_role_id)
            })
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn apply(
        &self,
        guild_id: i64,
        role_id: i64,
        name: String,
        career: i32,
        level: i32,
        power: i64,
        now: i64,
    ) -> Result<bool, DbError> {
        self.db
            .write(move |conn| {
                let current: i64 = conn.query_row(
                    "SELECT guild_id FROM role WHERE id = ?1",
                    [role_id],
                    |row| row.get(0),
                )?;
                let normal_pending: bool = conn.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM guild_application WHERE role_id = ?1 AND kind = 0
                     )",
                    [role_id],
                    |row| row.get(0),
                )?;
                if current != 0
                    || normal_pending
                    || conn
                        .query_row(
                            "SELECT 1 FROM guild WHERE id = ?1 AND status = 2",
                            [guild_id],
                            |row| row.get::<_, i32>(0),
                        )
                        .optional()?
                        .is_none()
                {
                    return Ok(false);
                }
                let inserted = conn.execute(
                    "INSERT OR IGNORE INTO guild_application(
                        guild_id, role_id, name, career, level, power, applied, kind
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)",
                    (guild_id, role_id, &name, career, level, power, now),
                )?;
                Ok(inserted == 1)
            })
            .await
    }

    pub async fn cancel_application(&self, guild_id: i64, role_id: i64) -> Result<bool, DbError> {
        self.db
            .write(move |conn| {
                Ok(conn.execute(
                    "DELETE FROM guild_application
                     WHERE guild_id = ?1 AND role_id = ?2 AND kind = 0",
                    (guild_id, role_id),
                )? == 1)
            })
            .await
    }

    pub async fn applications(&self, guild_id: i64) -> Result<Vec<GuildApplicationRow>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT guild_id, role_id, name, career, level, power, applied
                     FROM guild_application
                     WHERE guild_id = ?1 AND kind = 0 ORDER BY applied, role_id",
                )?;
                let rows = statement.query_map([guild_id], |row| {
                    Ok(GuildApplicationRow {
                        guild_id: row.get(0)?,
                        role_id: row.get(1)?,
                        name: row.get(2)?,
                        career: row.get(3)?,
                        level: row.get(4)?,
                        power: row.get(5)?,
                        applied: row.get(6)?,
                    })
                })?;
                let mut applications = Vec::new();
                for row in rows {
                    applications.push(row?);
                }
                Ok(applications)
            })
            .await
    }

    pub async fn reject_application(&self, guild_id: i64, role_id: i64) -> Result<bool, DbError> {
        self.cancel_application(guild_id, role_id).await
    }

    /// The guild's founding state, or `None` when the guild does not exist.
    pub async fn founding(&self, guild_id: i64) -> Result<Option<GuildFoundingRow>, DbError> {
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT id, name, announce, icon, leader_id, created, status,
                                helper_deadline, auto_create_helper, founding_item, founding_count
                         FROM guild WHERE id = ?1",
                        [guild_id],
                        guild_founding_from_row,
                    )
                    .optional()?)
            })
            .await
    }

    /// Guilds still being founded (`PreCreate`) whose deadline is after `now_ms`.
    pub async fn list_foundings(&self, now_ms: i64) -> Result<Vec<GuildFoundingRow>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT id, name, announce, icon, leader_id, created, status,
                            helper_deadline, auto_create_helper, founding_item, founding_count
                     FROM guild
                     WHERE status = 1 AND helper_deadline > ?1
                     ORDER BY created, id",
                )?;
                let rows = statement.query_map([now_ms], guild_founding_from_row)?;
                let mut foundings = Vec::new();
                for row in rows {
                    foundings.push(row?);
                }
                Ok(foundings)
            })
            .await
    }

    /// Pending responses whose role is still guildless (`GuildService.LiveResponses`).
    pub async fn helpers(&self, guild_id: i64) -> Result<Vec<GuildApplicationRow>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT a.guild_id, a.role_id, a.name, a.career, a.level, a.power, a.applied
                     FROM guild_application a JOIN role r ON r.id = a.role_id
                     WHERE a.guild_id = ?1 AND a.kind = 1 AND r.guild_id = 0
                     ORDER BY a.applied, a.role_id",
                )?;
                let rows = statement.query_map([guild_id], |row| {
                    Ok(GuildApplicationRow {
                        guild_id: row.get(0)?,
                        role_id: row.get(1)?,
                        name: row.get(2)?,
                        career: row.get(3)?,
                        level: row.get(4)?,
                        power: row.get(5)?,
                        applied: row.get(6)?,
                    })
                })?;
                let mut helpers = Vec::new();
                for row in rows {
                    helpers.push(row?);
                }
                Ok(helpers)
            })
            .await
    }

    /// 32220 for one founding guild: join immediately when the founder needs no approval,
    /// otherwise queue the response. `Some((guild_id, formed))` means the role joined.
    #[allow(clippy::too_many_arguments)]
    pub async fn respond_to_founding(
        &self,
        guild_id: i64,
        role_id: i64,
        name: String,
        career: i32,
        level: i32,
        now_ms: i64,
        responder_limit: i64,
        max_responses: i64,
        personal_response_limit: i64,
        auto_from_row: bool,
    ) -> Result<Option<(i64, bool)>, DbError> {
        self.db
            .write(move |conn| {
                let row: Option<(i32, i64, i32)> = conn
                    .query_row(
                        "SELECT status, helper_deadline, auto_create_helper
                         FROM guild WHERE id = ?1",
                        [guild_id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()?;
                let Some((status, deadline, stored_auto)) = row else {
                    return Err(DbError::Rejected);
                };
                if status != 1 || deadline <= now_ms {
                    return Err(DbError::Rejected);
                }
                let role_guild: Option<i64> = conn
                    .query_row(
                        "SELECT guild_id FROM role WHERE id = ?1",
                        [role_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if role_guild != Some(0) {
                    return Err(DbError::Rejected);
                }
                if member_count(conn, guild_id)? >= responder_limit {
                    return Err(DbError::Rejected);
                }
                if auto_from_row || stored_auto != 0 {
                    let (accepted, formed) = admit_helper(
                        conn,
                        guild_id,
                        role_id,
                        &name,
                        career,
                        level,
                        responder_limit,
                        now_ms,
                    )?;
                    if !accepted {
                        return Err(DbError::Rejected);
                    }
                    return Ok(Some((guild_id, formed)));
                }
                let existing: bool = conn.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM guild_application
                        WHERE guild_id = ?1 AND role_id = ?2 AND kind = 1
                     )",
                    (guild_id, role_id),
                    |row| row.get(0),
                )?;
                if existing {
                    return Ok(None);
                }
                let live: i64 = conn.query_row(
                    "SELECT COUNT(*)
                     FROM guild_application a JOIN role r ON r.id = a.role_id
                     WHERE a.guild_id = ?1 AND a.kind = 1 AND r.guild_id = 0",
                    [guild_id],
                    |row| row.get(0),
                )?;
                if live >= max_responses {
                    return Err(DbError::Rejected);
                }
                let elsewhere: i64 = conn.query_row(
                    "SELECT COUNT(*)
                     FROM guild_application a
                     JOIN role r ON r.id = a.role_id
                     JOIN guild g ON g.id = a.guild_id
                     WHERE a.role_id = ?1 AND a.kind = 1 AND a.guild_id <> ?2
                       AND r.guild_id = 0 AND g.status = 1 AND g.helper_deadline > ?3",
                    (role_id, guild_id, now_ms),
                    |row| row.get(0),
                )?;
                if elsewhere >= personal_response_limit {
                    return Err(DbError::Rejected);
                }
                conn.execute(
                    "INSERT INTO guild_application(
                        guild_id, role_id, name, career, level, power, applied, kind
                     ) VALUES(?1, ?2, ?3, ?4, ?5, 0, ?6, 1)",
                    (guild_id, role_id, &name, career, level, now_ms),
                )?;
                Ok(None)
            })
            .await
    }

    /// 32293: the founder approves or rejects one queued response.
    pub async fn decide_helper(
        &self,
        founder_id: i64,
        guild_id: i64,
        target_role_id: i64,
        agree: bool,
        now_ms: i64,
        responder_limit: i64,
    ) -> Result<HelperDecision, DbError> {
        self.db
            .write(move |conn| {
                let row: Option<(i64, i32, i64)> = conn
                    .query_row(
                        "SELECT leader_id, status, helper_deadline FROM guild WHERE id = ?1",
                        [guild_id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()?;
                let Some((leader_id, status, deadline)) = row else {
                    return Err(DbError::Rejected);
                };
                if leader_id != founder_id || status != 1 || deadline <= now_ms {
                    return Err(DbError::Rejected);
                }
                let exists: bool = conn.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM guild_application
                        WHERE guild_id = ?1 AND role_id = ?2 AND kind = 1
                     )",
                    (guild_id, target_role_id),
                    |row| row.get(0),
                )?;
                if !exists {
                    return Ok(HelperDecision {
                        accepted: false,
                        formed: false,
                        removed: false,
                    });
                }
                if agree {
                    let role: Option<(String, i32, i32, i64)> = conn
                        .query_row(
                            "SELECT name, career, level, guild_id FROM role WHERE id = ?1",
                            [target_role_id],
                            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                        )
                        .optional()?;
                    let members = member_count(conn, guild_id)?;
                    if let Some((name, career, level, role_guild)) = role {
                        if role_guild == 0 && members < responder_limit {
                            let (accepted, formed) = admit_helper(
                                conn,
                                guild_id,
                                target_role_id,
                                &name,
                                career,
                                level,
                                responder_limit,
                                now_ms,
                            )?;
                            if accepted {
                                return Ok(HelperDecision {
                                    accepted: true,
                                    formed,
                                    removed: true,
                                });
                            }
                        }
                    }
                }
                // Rejections and responses that can no longer join lapse.
                conn.execute(
                    "DELETE FROM guild_application
                     WHERE guild_id = ?1 AND role_id = ?2 AND kind = 1",
                    (guild_id, target_role_id),
                )?;
                Ok(HelperDecision {
                    accepted: false,
                    formed: false,
                    removed: true,
                })
            })
            .await
    }

    /// 32215: the founder cancels a founding. Returns the founder's committed bag when a
    /// refund was granted, an empty bag otherwise, and `None` when the caller may not cancel.
    pub async fn cancel_founding(
        &self,
        founder_id: i64,
        guild_id: i64,
        _now_ms: i64,
    ) -> Result<Option<Vec<crate::roles::ItemRow>>, DbError> {
        self.db
            .write(move |conn| {
                let Some(cancelled) = cancel_founding_tx(conn, guild_id, Some(founder_id), None)?
                else {
                    return Ok(None);
                };
                let bag = if cancelled.refunded.is_some() {
                    load_role_items(conn, cancelled.founder_id)?
                } else {
                    Vec::new()
                };
                Ok(Some(bag))
            })
            .await
    }

    /// Cancels every founding whose deadline has passed, refunding each founder in its own
    /// transaction. A guild that fails to cancel is logged and left for the next tick.
    pub async fn expire_foundings(&self, now_ms: i64) -> Vec<ExpiredFounding> {
        let due = match self
            .db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT id FROM guild
                     WHERE status = 1 AND helper_deadline <= ?1 ORDER BY id",
                )?;
                let rows = statement.query_map([now_ms], |row| row.get::<_, i64>(0))?;
                let mut ids = Vec::new();
                for row in rows {
                    ids.push(row?);
                }
                Ok(ids)
            })
            .await
        {
            Ok(ids) => ids,
            Err(error) => {
                tracing::warn!(%error, "could not list due guild foundings");
                return Vec::new();
            }
        };
        let mut expired = Vec::new();
        for guild_id in due {
            match self.expire_one(guild_id, now_ms).await {
                Ok(Some(founding)) => expired.push(founding),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(%error, guild_id, "guild founding expiry failed");
                }
            }
        }
        expired
    }

    async fn expire_one(
        &self,
        guild_id: i64,
        now_ms: i64,
    ) -> Result<Option<ExpiredFounding>, DbError> {
        self.db
            .write(move |conn| {
                let Some(cancelled) = cancel_founding_tx(conn, guild_id, None, Some(now_ms))?
                else {
                    return Ok(None);
                };
                Ok(Some(ExpiredFounding {
                    guild_id,
                    founder_id: cancelled.founder_id,
                    members: cancelled.members,
                    refund_items: cancelled.refunded.into_iter().collect(),
                }))
            })
            .await
    }

    pub async fn list(&self, search: &str, limit: i64) -> Result<Vec<(GuildRow, i64)>, DbError> {
        let search = search.to_ascii_lowercase();
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT g.id, g.name, g.announce, g.icon, g.leader_id, g.created, g.status,
                            COUNT(m.role_id)
                     FROM guild g LEFT JOIN guild_member m ON m.guild_id = g.id
                     WHERE g.status = 2
                     GROUP BY g.id ORDER BY g.created DESC, g.id DESC LIMIT ?1",
                )?;
                let rows = statement.query_map([limit.clamp(1, 100)], |row| {
                    let guild = GuildRow {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        announce: row.get(2)?,
                        icon: row.get(3)?,
                        leader_id: row.get(4)?,
                        created: row.get(5)?,
                        status: row.get(6)?,
                    };
                    Ok((guild, row.get::<_, i64>(7)?))
                })?;
                let mut guilds = Vec::new();
                for row in rows {
                    let (guild, count) = row?;
                    if search.is_empty() || guild.name.to_ascii_lowercase().contains(&search) {
                        guilds.push((guild, count));
                    }
                }
                Ok(guilds)
            })
            .await
    }

    pub async fn change_official(
        &self,
        guild_id: i64,
        actor_id: i64,
        target_id: i64,
        official: i64,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                let leader: i64 = conn.query_row(
                    "SELECT leader_id FROM guild WHERE id = ?1",
                    [guild_id],
                    |row| row.get(0),
                )?;
                if leader != actor_id {
                    return Err(DbError::Rejected);
                }
                let target: (i64, i64) = conn.query_row(
                    "SELECT guild_id, official FROM guild_member WHERE role_id = ?1",
                    [target_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                if target.0 != guild_id || official <= 0 {
                    return Err(DbError::Rejected);
                }
                if official == 1 {
                    if target.1 == 1 || actor_id == target_id {
                        return Err(DbError::Rejected);
                    }
                    conn.execute(
                        "UPDATE guild_member SET official = 20 WHERE role_id = ?1",
                        [actor_id],
                    )?;
                    conn.execute(
                        "UPDATE guild_member SET official = 1 WHERE role_id = ?1",
                        [target_id],
                    )?;
                    conn.execute(
                        "UPDATE guild SET leader_id = ?1 WHERE id = ?2",
                        (target_id, guild_id),
                    )?;
                } else {
                    if target.1 == 1 {
                        return Err(DbError::Rejected);
                    }
                    conn.execute(
                        "UPDATE guild_member SET official = ?1 WHERE role_id = ?2",
                        (official, target_id),
                    )?;
                }
                Ok(())
            })
            .await
    }

    pub async fn set_auto_create_helper(
        &self,
        founder_id: i64,
        guild_id: i64,
        enabled: bool,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE guild SET auto_create_helper = ?1
                     WHERE id = ?2 AND leader_id = ?3 AND status = 1",
                    (i64::from(enabled), guild_id, founder_id),
                )?;
                if changed == 1 {
                    Ok(())
                } else {
                    Err(DbError::Rejected)
                }
            })
            .await
    }

    pub async fn ensure_guild_buildings(
        &self,
        guild_id: i64,
        building_types: Vec<i64>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                for building_type in building_types {
                    if building_type <= 0 {
                        return Err(DbError::Rejected);
                    }
                    conn.execute(
                        "INSERT OR IGNORE INTO guild_building(guild_id, building_type, level)
                         VALUES(?1, ?2, 1)",
                        (guild_id, building_type),
                    )?;
                }
                Ok(())
            })
            .await
    }

    pub async fn guild_building_level(
        &self,
        guild_id: i64,
        building_type: i64,
    ) -> Result<i64, DbError> {
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT level FROM guild_building WHERE guild_id = ?1 AND building_type = ?2",
                        (guild_id, building_type),
                        |row| row.get(0),
                    )
                    .optional()?
                    .unwrap_or(0))
            })
            .await
    }

    pub async fn guild_buildings(&self, guild_id: i64) -> Result<Vec<GuildBuildingRow>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT building_type, level, end_time FROM guild_building
                     WHERE guild_id = ?1 ORDER BY building_type",
                )?;
                let rows = statement.query_map([guild_id], |row| {
                    Ok(GuildBuildingRow {
                        building_type: row.get(0)?,
                        level: row.get(1)?,
                        end_time: row.get(2)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            })
            .await
    }

    pub async fn start_building_upgrade(
        &self,
        guild_id: i64,
        building_type: i64,
        expected_level: i64,
        cost: i64,
        duration_ms: i64,
        now: i64,
    ) -> Result<i64, DbError> {
        if guild_id <= 0
            || building_type <= 0
            || expected_level <= 0
            || cost <= 0
            || duration_ms <= 0
        {
            return Err(DbError::Rejected);
        }
        self.db
            .write(move |conn| {
                let current: Option<(i64, i64)> = conn
                    .query_row(
                        "SELECT level, end_time FROM guild_building
                         WHERE guild_id = ?1 AND building_type = ?2",
                        (guild_id, building_type),
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                if current.map(|(level, _)| level) != Some(expected_level) {
                    return Err(DbError::Rejected);
                }
                let busy: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM guild_building WHERE guild_id = ?1 AND end_time > ?2)",
                    (guild_id, now),
                    |row| row.get(0),
                )?;
                if busy {
                    return Err(DbError::Rejected);
                }
                let changed = conn.execute(
                    "UPDATE guild SET contribution = contribution - ?1
                     WHERE id = ?2 AND status = 2 AND contribution >= ?1",
                    (cost, guild_id),
                )?;
                if changed != 1 {
                    return Err(DbError::Rejected);
                }
                let end_time = now.saturating_add(duration_ms);
                conn.execute(
                    "UPDATE guild_building SET end_time = ?1 WHERE guild_id = ?2 AND building_type = ?3",
                    (end_time, guild_id, building_type),
                )?;
                Ok(end_time)
            })
            .await
    }

    pub async fn complete_due_buildings(&self, now: i64) -> Result<Vec<(i64, i64)>, DbError> {
        self.db
            .write(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT guild_id, building_type FROM guild_building
                     WHERE end_time > 0 AND end_time <= ?1 ORDER BY guild_id, building_type",
                )?;
                let rows = statement.query_map([now], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                })?;
                let due = rows.collect::<rusqlite::Result<Vec<_>>>()?;
                for (guild_id, building_type) in &due {
                    conn.execute(
                        "UPDATE guild_building SET level = level + 1, end_time = 0
                         WHERE guild_id = ?1 AND building_type = ?2",
                        (guild_id, building_type),
                    )?;
                }
                Ok(due)
            })
            .await
    }

    pub async fn deposit_guild_currencies(
        &self,
        role_id: i64,
        guild_id: i64,
        amounts: Vec<(i32, i64)>,
        week_start: i64,
        previous_week_start: i64,
    ) -> Result<Vec<(i32, i64)>, DbError> {
        self.db
            .write(move |conn| {
                let role_guild: i64 = conn.query_row(
                    "SELECT guild_id FROM role WHERE id = ?1",
                    [role_id],
                    |row| row.get(0),
                )?;
                if role_guild != guild_id {
                    return Err(DbError::Rejected);
                }
                let (activity_week, cur_activity, stored_last, funds, prestige, contribution): (i64, i64, i64, i64, i64, i64) =
                    conn.query_row(
                        "SELECT activity_week, cur_activity, last_activity, funds, prestige, contribution FROM guild WHERE id = ?1",
                        [guild_id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
                    )?;
                let (activity_week, last_activity, cur_activity) = if activity_week == week_start {
                    (activity_week, stored_last, cur_activity)
                } else {
                    let last = if activity_week == previous_week_start {
                        cur_activity
                    } else {
                        0
                    };
                    (week_start, last, 0)
                };
                let mut add_funds = 0_i64;
                let mut add_prestige = 0_i64;
                let mut add_contribution = 0_i64;
                let mut add_activity = 0_i64;
                let mut totals = BTreeMap::new();
                for (entry, count) in amounts {
                    if count <= 0 {
                        return Err(DbError::Rejected);
                    }
                    let total = match entry {
                        104 => &mut add_funds,
                        105 => &mut add_prestige,
                        106 => &mut add_activity,
                        107 => &mut add_contribution,
                        _ => return Err(DbError::Rejected),
                    };
                    *total = total.checked_add(count).ok_or(DbError::Rejected)?;
                    let aggregated = totals.entry(entry).or_insert(0_i64);
                    *aggregated = aggregated.checked_add(count).ok_or(DbError::Rejected)?;
                }
                let funds = funds.checked_add(add_funds).ok_or(DbError::Rejected)?;
                let prestige = prestige.checked_add(add_prestige).ok_or(DbError::Rejected)?;
                let contribution = contribution
                    .checked_add(add_contribution)
                    .ok_or(DbError::Rejected)?;
                let cur_activity = cur_activity
                    .checked_add(add_activity)
                    .ok_or(DbError::Rejected)?;
                for (entry, count) in &totals {
                    let available: i64 = conn.query_row(
                        "SELECT amount FROM currency WHERE role_id = ?1 AND entry = ?2",
                        (role_id, entry),
                        |row| row.get(0),
                    )?;
                    if available < *count {
                        return Err(DbError::Rejected);
                    }
                }
                for (entry, count) in &totals {
                    let changed = conn.execute(
                        "UPDATE currency SET amount = amount - ?1
                         WHERE role_id = ?2 AND entry = ?3 AND amount >= ?1",
                        (count, role_id, entry),
                    )?;
                    if changed != 1 {
                        return Err(DbError::Rejected);
                    }
                }
                conn.execute(
                    "UPDATE guild SET activity_week = ?1, cur_activity = ?2, last_activity = ?3,
                        funds = ?4, prestige = ?5, contribution = ?6 WHERE id = ?7",
                    (activity_week, cur_activity, last_activity, funds, prestige, contribution, guild_id),
                )?;
                let mut statement = conn.prepare(
                    "SELECT entry, amount FROM currency WHERE role_id = ?1 ORDER BY entry",
                )?;
                let rows = statement.query_map([role_id], |row| {
                    Ok((row.get::<_, i32>(0)?, row.get::<_, i64>(1)?))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
            })
            .await
    }

    pub async fn guild_activity(
        &self,
        guild_id: i64,
        week_start: i64,
        previous_week_start: i64,
    ) -> Result<(i64, i64), DbError> {
        self.db
            .write(move |conn| {
                let (activity_week, cur_activity, stored_last): (i64, i64, i64) = conn.query_row(
                    "SELECT activity_week, cur_activity, last_activity FROM guild WHERE id = ?1",
                    [guild_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
                if activity_week == week_start {
                    return Ok((cur_activity, stored_last));
                }
                let last_activity = if activity_week == previous_week_start {
                    cur_activity
                } else {
                    0
                };
                conn.execute(
                    "UPDATE guild SET activity_week = ?1, cur_activity = 0, last_activity = ?2 WHERE id = ?3",
                    (week_start, last_activity, guild_id),
                )?;
                Ok((0, last_activity))
            })
            .await
    }

    pub async fn guild_resources(&self, guild_id: i64) -> Result<(i64, i64, i64), DbError> {
        self.db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT funds, prestige, contribution FROM guild WHERE id = ?1",
                    [guild_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?)
            })
            .await
    }

    /// Atomically spends guild funds for a current member of a normal guild.
    /// Returns the remaining funds; insufficient balance or stale membership rejects.
    pub async fn spend_guild_funds(
        &self,
        role_id: i64,
        guild_id: i64,
        amount: i64,
    ) -> Result<i64, DbError> {
        if amount <= 0 {
            return Err(DbError::Rejected);
        }
        self.db
            .write(move |conn| {
                let role_guild: i64 = conn.query_row(
                    "SELECT guild_id FROM role WHERE id = ?1",
                    [role_id],
                    |row| row.get(0),
                )?;
                if role_guild != guild_id {
                    return Err(DbError::Rejected);
                }
                let changed = conn.execute(
                    "UPDATE guild SET funds = funds - ?1
                     WHERE id = ?2 AND status = 2 AND funds >= ?1",
                    (amount, guild_id),
                )?;
                if changed != 1 {
                    return Err(DbError::Rejected);
                }
                Ok(
                    conn.query_row("SELECT funds FROM guild WHERE id = ?1", [guild_id], |row| {
                        row.get(0)
                    })?,
                )
            })
            .await
    }

    pub async fn guild_broad_email_state(
        &self,
        guild_id: i64,
        day_start: i64,
    ) -> Result<(i64, i64), DbError> {
        self.db
            .read(move |conn| {
                let (stored_day, count, next_ms): (i64, i64, i64) = conn.query_row(
                    "SELECT broad_email_day, broad_email_count, next_broad_email_ms
                     FROM guild WHERE id = ?1",
                    [guild_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
                Ok(if stored_day == day_start {
                    (count, next_ms)
                } else {
                    (0, next_ms)
                })
            })
            .await
    }

    /// Atomically reserves one guild broadcast mail after rechecking membership,
    /// normal status, daily limit and cooldown.
    pub async fn reserve_guild_broad_email(
        &self,
        role_id: i64,
        guild_id: i64,
        day_start: i64,
        now_ms: i64,
        next_ms: i64,
        daily_limit: i64,
    ) -> Result<(i64, i64), DbError> {
        if daily_limit <= 0 || next_ms < now_ms {
            return Err(DbError::Rejected);
        }
        self.db
            .write(move |conn| {
                let role_guild: i64 = conn.query_row(
                    "SELECT guild_id FROM role WHERE id = ?1",
                    [role_id],
                    |row| row.get(0),
                )?;
                if role_guild != guild_id {
                    return Err(DbError::Rejected);
                }
                let (status, stored_day, stored_count, stored_next): (i64, i64, i64, i64) = conn
                    .query_row(
                        "SELECT status, broad_email_day, broad_email_count, next_broad_email_ms
                         FROM guild WHERE id = ?1",
                        [guild_id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                    )?;
                if status != 2 || now_ms < stored_next {
                    return Err(DbError::Rejected);
                }
                let count = if stored_day == day_start {
                    stored_count
                } else {
                    0
                };
                if count >= daily_limit {
                    return Err(DbError::Rejected);
                }
                let count = count.checked_add(1).ok_or(DbError::Rejected)?;
                conn.execute(
                    "UPDATE guild SET broad_email_day = ?1, broad_email_count = ?2,
                        next_broad_email_ms = ?3 WHERE id = ?4",
                    (day_start, count, next_ms, guild_id),
                )?;
                Ok((count, next_ms))
            })
            .await
    }

    pub async fn guild_tech(
        &self,
        guild_id: i64,
        season: i64,
    ) -> Result<std::collections::HashMap<i64, i64>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT tech_id, level FROM guild_tech WHERE guild_id = ?1 AND season = ?2",
                )?;
                let rows = statement.query_map((guild_id, season), |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                })?;
                rows.collect::<rusqlite::Result<std::collections::HashMap<_, _>>>()
                    .map_err(Into::into)
            })
            .await
    }

    pub async fn upgrade_guild_tech(
        &self,
        guild_id: i64,
        season: i64,
        tech_id: i64,
        expected_level: i64,
        new_level: i64,
        cost: i64,
    ) -> Result<(), DbError> {
        if guild_id <= 0 || tech_id <= 0 || new_level != expected_level + 1 || cost <= 0 {
            return Err(DbError::Rejected);
        }
        self.db
            .write(move |conn| {
                let current: i64 = conn.query_row(
                    "SELECT COALESCE(MAX(level), 0) FROM guild_tech
                     WHERE guild_id = ?1 AND season = ?2 AND tech_id = ?3",
                    (guild_id, season, tech_id),
                    |row| row.get(0),
                )?;
                if current != expected_level {
                    return Err(DbError::Rejected);
                }
                let changed = conn.execute(
                    "UPDATE guild SET materials = materials - ?1
                     WHERE id = ?2 AND status = 2 AND materials >= ?1",
                    (cost, guild_id),
                )?;
                if changed != 1 {
                    return Err(DbError::Rejected);
                }
                conn.execute(
                    "INSERT INTO guild_tech(guild_id, season, tech_id, level) VALUES(?1, ?2, ?3, ?4)
                     ON CONFLICT(guild_id, season, tech_id) DO UPDATE SET level = excluded.level",
                    (guild_id, season, tech_id, new_level),
                )?;
                Ok(())
            })
            .await
    }

    pub async fn set_rights(
        &self,
        guild_id: i64,
        leader_id: i64,
        rights: Vec<(i64, Vec<i64>)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                let leader: i64 = conn.query_row(
                    "SELECT leader_id FROM guild WHERE id = ?1",
                    [guild_id],
                    |row| row.get(0),
                )?;
                if leader != leader_id {
                    return Err(DbError::Rejected);
                }
                conn.execute("DELETE FROM guild_permission WHERE guild_id = ?1", [guild_id])?;
                for (official, right_ids) in rights {
                    for right_id in right_ids {
                        conn.execute(
                            "INSERT INTO guild_permission(guild_id, official, right_id) VALUES(?1, ?2, ?3)",
                            (guild_id, official, right_id),
                        )?;
                    }
                }
                conn.execute(
                    "UPDATE guild SET permissions_initialized = 1 WHERE id = ?1",
                    [guild_id],
                )?;
                Ok(())
            })
            .await
    }

    /// Replaces the process-wide default-right template used by future guild creations.
    pub async fn set_default_rights(&self, rights: Vec<(i64, Vec<i64>)>) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute("DELETE FROM guild_right_template", [])?;
                for (right_id, officials) in rights {
                    for official in officials {
                        conn.execute(
                            "INSERT INTO guild_right_template(right_id, official) VALUES(?1, ?2)",
                            (right_id, official),
                        )?;
                    }
                }
                Ok(())
            })
            .await
    }

    /// One-time migration for legacy guilds that never initialized permissions. Non-empty
    /// custom rights were marked during the schema migration and are never overwritten.
    pub async fn initialize_permissions(&self) -> Result<usize, DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO guild_permission(guild_id, official, right_id)
                     SELECT g.id, t.official, t.right_id FROM guild g
                     CROSS JOIN guild_right_template t
                     WHERE g.permissions_initialized = 0
                       AND NOT EXISTS (SELECT 1 FROM guild_permission p WHERE p.guild_id = g.id)",
                    [],
                )?;
                let changed = conn.execute(
                    "UPDATE guild SET permissions_initialized = 1 WHERE permissions_initialized = 0",
                    [],
                )?;
                Ok(changed)
            })
            .await
    }

    pub async fn rights(&self, guild_id: i64) -> Result<Vec<(i64, Vec<i64>)>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT official, right_id FROM guild_permission
                     WHERE guild_id = ?1 ORDER BY official, right_id",
                )?;
                let rows = statement.query_map([guild_id], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                })?;
                let mut rights: Vec<(i64, Vec<i64>)> = Vec::new();
                for row in rows {
                    let (official, right_id) = row?;
                    if let Some((_, ids)) =
                        rights.last_mut().filter(|(value, _)| *value == official)
                    {
                        ids.push(right_id);
                    } else {
                        rights.push((official, vec![right_id]));
                    }
                }
                Ok(rights)
            })
            .await
    }

    pub async fn append_log(
        &self,
        guild_id: i64,
        kind: i32,
        cfg_id: i64,
        players: Vec<i64>,
        param: Vec<i64>,
        now: i64,
    ) -> Result<i64, DbError> {
        self.append_log_with_params(
            guild_id,
            kind,
            cfg_id,
            players,
            param.into_iter().map(GuildLogParam::Int).collect(),
            now,
        )
        .await
    }

    pub async fn append_log_with_params(
        &self,
        guild_id: i64,
        kind: i32,
        cfg_id: i64,
        players: Vec<i64>,
        param: Vec<GuildLogParam>,
        now: i64,
    ) -> Result<i64, DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO guild_log(guild_id, kind, cfg_id, players, param, time)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                    (
                        guild_id,
                        kind,
                        cfg_id,
                        json!(players).to_string(),
                        json!(param).to_string(),
                        now,
                    ),
                )?;
                let id = conn.last_insert_rowid();
                conn.execute(
                    "DELETE FROM guild_log WHERE guild_id = ?1 AND kind = ?2
                     AND id NOT IN (
                        SELECT id FROM guild_log WHERE guild_id = ?1 AND kind = ?2
                        ORDER BY id DESC LIMIT 500
                     )",
                    (guild_id, kind),
                )?;
                Ok(id)
            })
            .await
    }

    pub async fn logs(
        &self,
        guild_id: i64,
        kind: i32,
        limit: i64,
    ) -> Result<Vec<GuildLogRow>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT id, guild_id, kind, cfg_id, players, param, time
                     FROM guild_log WHERE guild_id = ?1 AND kind = ?2
                     ORDER BY id DESC LIMIT ?3",
                )?;
                let rows = statement.query_map((guild_id, kind, limit.clamp(1, 100)), |row| {
                    Ok(GuildLogRow {
                        id: row.get(0)?,
                        guild_id: row.get(1)?,
                        kind: row.get(2)?,
                        cfg_id: row.get(3)?,
                        players: serde_json::from_str(row.get::<_, String>(4)?.as_str())
                            .unwrap_or_default(),
                        param: serde_json::from_str(row.get::<_, String>(5)?.as_str())
                            .unwrap_or_default(),
                        time: row.get(6)?,
                    })
                })?;
                let mut logs = Vec::new();
                for row in rows {
                    logs.push(row?);
                }
                Ok(logs)
            })
            .await
    }

    pub async fn edit(
        &self,
        guild_id: i64,
        leader_id: i64,
        name: Option<String>,
        announce: Option<String>,
        icon: Option<Vec<u8>>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                let leader: i64 = conn.query_row(
                    "SELECT leader_id FROM guild WHERE id = ?1",
                    [guild_id],
                    |row| row.get(0),
                )?;
                if leader != leader_id {
                    return Err(DbError::Rejected);
                }
                conn.execute(
                    "UPDATE guild SET
                        name = COALESCE(?2, name),
                        announce = COALESCE(?3, announce),
                        icon = COALESCE(?4, icon)
                     WHERE id = ?1",
                    (guild_id, name, announce, icon.as_deref()),
                )?;
                Ok(())
            })
            .await
    }

    pub async fn disband(&self, guild_id: i64, leader_id: i64) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                let leader: i64 = conn.query_row(
                    "SELECT leader_id FROM guild WHERE id = ?1",
                    [guild_id],
                    |row| row.get(0),
                )?;
                if leader != leader_id {
                    return Err(DbError::Rejected);
                }
                conn.execute(
                    "UPDATE role SET guild_id = 0 WHERE id IN (
                        SELECT role_id FROM guild_member WHERE guild_id = ?1
                     )",
                    [guild_id],
                )?;
                conn.execute("DELETE FROM guild WHERE id = ?1", [guild_id])?;
                Ok(())
            })
            .await
    }

    pub async fn load_challenge(&self, guild_id: i64) -> Result<Option<Vec<u8>>, DbError> {
        self.db
            .read(move |conn| {
                let raw = conn
                    .query_row(
                        "SELECT payload FROM guild_challenge WHERE guild_id = ?1",
                        [guild_id],
                        |row| row.get::<_, Vec<u8>>(0),
                    )
                    .optional()?;
                Ok(raw)
            })
            .await
    }

    pub(crate) fn write_challenge_in(
        conn: &rusqlite::Connection,
        guild_id: i64,
        update: &GuildChallengeUpdate,
    ) -> Result<(), DbError> {
        let current: Option<Vec<u8>> = conn
            .query_row(
                "SELECT payload FROM guild_challenge WHERE guild_id = ?1",
                [guild_id],
                |row| row.get(0),
            )
            .optional()?;
        if current != update.expected {
            return Err(DbError::Commit("guild-challenge revision conflict".into()));
        }
        match update.expected {
            None => conn.execute(
                "INSERT INTO guild_challenge(guild_id, payload) VALUES(?1, ?2)",
                rusqlite::params![guild_id, update.next],
            )?,
            Some(_) => conn.execute(
                "UPDATE guild_challenge SET payload = ?2 WHERE guild_id = ?1",
                rusqlite::params![guild_id, update.next],
            )?,
        };
        Ok(())
    }

    pub async fn save_challenge(
        &self,
        guild_id: i64,
        update: GuildChallengeUpdate,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| Self::write_challenge_in(conn, guild_id, &update))
            .await
    }

    pub async fn get(&self, guild_id: i64) -> Result<Option<GuildRow>, DbError> {
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT id, name, announce, icon, leader_id, created, status
                         FROM guild WHERE id = ?1",
                        [guild_id],
                        |row| {
                            Ok(GuildRow {
                                id: row.get(0)?,
                                name: row.get(1)?,
                                announce: row.get(2)?,
                                icon: row.get(3)?,
                                leader_id: row.get(4)?,
                                created: row.get(5)?,
                                status: row.get(6)?,
                            })
                        },
                    )
                    .optional()?)
            })
            .await
    }

    pub async fn members(&self, guild_id: i64) -> Result<Vec<GuildMemberRow>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT guild_id, role_id, name, career, level, power, joined, official, last_login
                     FROM guild_member WHERE guild_id = ?1 ORDER BY joined, role_id",
                )?;
                let rows = statement.query_map([guild_id], |row| {
                    Ok(GuildMemberRow {
                        guild_id: row.get(0)?,
                        role_id: row.get(1)?,
                        name: row.get(2)?,
                        career: row.get(3)?,
                        level: row.get(4)?,
                        power: row.get(5)?,
                        joined: row.get(6)?,
                        official: row.get(7)?,
                        last_login: row.get(8)?,
                    })
                })?;
                let mut members = Vec::new();
                for row in rows {
                    members.push(row?);
                }
                Ok(members)
            })
            .await
    }

    pub async fn for_role(
        &self,
        role_id: i64,
    ) -> Result<Option<(GuildRow, GuildMemberRow)>, DbError> {
        self.db
            .read(move |conn| {
                let guild_id: i64 = conn.query_row(
                    "SELECT guild_id FROM role WHERE id = ?1",
                    [role_id],
                    |row| row.get(0),
                )?;
                if guild_id == 0 {
                    return Ok(None);
                }
                let guild = conn.query_row(
                    "SELECT id, name, announce, icon, leader_id, created, status
                     FROM guild WHERE id = ?1",
                    [guild_id],
                    |row| {
                        Ok(GuildRow {
                            id: row.get(0)?,
                            name: row.get(1)?,
                            announce: row.get(2)?,
                            icon: row.get(3)?,
                            leader_id: row.get(4)?,
                            created: row.get(5)?,
                            status: row.get(6)?,
                        })
                    },
                )?;
                let member = conn.query_row(
                    "SELECT guild_id, role_id, name, career, level, power, joined, official, last_login
                     FROM guild_member WHERE role_id = ?1",
                    [role_id],
                    |row| {
                        Ok(GuildMemberRow {
                            guild_id: row.get(0)?,
                            role_id: row.get(1)?,
                            name: row.get(2)?,
                            career: row.get(3)?,
                            level: row.get(4)?,
                            power: row.get(5)?,
                            joined: row.get(6)?,
                            official: row.get(7)?,
                            last_login: row.get(8)?,
                        })
                    },
                )?;
                Ok(Some((guild, member)))
            })
            .await
    }
}

fn leave_tx(conn: &rusqlite::Connection, role_id: i64) -> Result<Option<GuildLeave>, DbError> {
    let member: Option<(i64, i64)> = conn
        .query_row(
            "SELECT guild_id, official FROM guild_member WHERE role_id = ?1",
            [role_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((guild_id, official)) = member else {
        return Ok(None);
    };
    conn.execute("DELETE FROM guild_member WHERE role_id = ?1", [role_id])?;
    conn.execute("UPDATE role SET guild_id = 0 WHERE id = ?1", [role_id])?;
    let remaining: i64 = conn.query_row(
        "SELECT COUNT(*) FROM guild_member WHERE guild_id = ?1",
        [guild_id],
        |row| row.get(0),
    )?;
    if remaining == 0 {
        conn.execute("DELETE FROM guild WHERE id = ?1", [guild_id])?;
        return Ok(Some(GuildLeave {
            guild_id,
            disbanded: true,
            new_leader: None,
        }));
    }
    let mut new_leader = None;
    if official == 1 {
        let next: i64 = conn.query_row(
            "SELECT role_id FROM guild_member WHERE guild_id = ?1
             ORDER BY joined, role_id LIMIT 1",
            [guild_id],
            |row| row.get(0),
        )?;
        conn.execute(
            "UPDATE guild SET leader_id = ?1 WHERE id = ?2",
            (next, guild_id),
        )?;
        conn.execute(
            "UPDATE guild_member SET official = 1 WHERE role_id = ?1",
            [next],
        )?;
        new_leader = Some(next);
    }
    Ok(Some(GuildLeave {
        guild_id,
        disbanded: false,
        new_leader,
    }))
}

fn guild_founding_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<GuildFoundingRow> {
    Ok(GuildFoundingRow {
        guild: GuildRow {
            id: row.get(0)?,
            name: row.get(1)?,
            announce: row.get(2)?,
            icon: row.get(3)?,
            leader_id: row.get(4)?,
            created: row.get(5)?,
            status: row.get(6)?,
        },
        helper_deadline_ms: row.get(7)?,
        auto_create_helper: row.get::<_, i64>(8)? != 0,
        founding_item: row.get(9)?,
        founding_count: row.get(10)?,
    })
}

fn load_role_items(
    conn: &rusqlite::Connection,
    role_id: i64,
) -> Result<Vec<crate::roles::ItemRow>, DbError> {
    let mut statement = conn.prepare(
        "SELECT guid, entry, stack, pack, sort, expire_tm, is_locked, grid, attrs, enchantments,
                bind_type, bind_expire
         FROM item WHERE role_id = ?1 ORDER BY pack, sort, guid",
    )?;
    let items = statement
        .query_map([role_id], |row| {
            Ok(crate::roles::ItemRow {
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
    Ok(items)
}

fn member_count(conn: &rusqlite::Connection, guild_id: i64) -> Result<i64, DbError> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM guild_member WHERE guild_id = ?1",
        [guild_id],
        |row| row.get(0),
    )?)
}

/// Admits a guildless role as member 20 and forms the guild when the limit is reached.
#[allow(clippy::too_many_arguments)]
fn admit_helper(
    conn: &rusqlite::Connection,
    guild_id: i64,
    role_id: i64,
    name: &str,
    career: i32,
    level: i32,
    responder_limit: i64,
    now_ms: i64,
) -> Result<(bool, bool), DbError> {
    let role_guild: Option<i64> = conn
        .query_row(
            "SELECT guild_id FROM role WHERE id = ?1",
            [role_id],
            |row| row.get(0),
        )
        .optional()?;
    if role_guild != Some(0) {
        return Ok((false, false));
    }
    conn.execute(
        "INSERT INTO guild_member(
            guild_id, role_id, name, career, level, power, joined, official, last_login
         ) VALUES(?1, ?2, ?3, ?4, ?5, 0, ?6, 20, ?6)",
        (guild_id, role_id, name, career, level, now_ms),
    )?;
    // A role holds one guild: responses queued elsewhere lapse when it joins.
    conn.execute(
        "DELETE FROM guild_application WHERE role_id = ?1 AND kind = 1",
        [role_id],
    )?;
    conn.execute(
        "UPDATE role SET guild_id = ?1 WHERE id = ?2",
        (guild_id, role_id),
    )?;
    let formed = member_count(conn, guild_id)? >= responder_limit;
    if formed {
        form_guild(conn, guild_id)?;
    }
    Ok((true, formed))
}

fn form_guild(conn: &rusqlite::Connection, guild_id: i64) -> Result<(), DbError> {
    conn.execute(
        "UPDATE guild SET status = 2, helper_deadline = 0, founding_item = 0, founding_count = 0
         WHERE id = ?1",
        [guild_id],
    )?;
    conn.execute(
        "DELETE FROM guild_application WHERE guild_id = ?1 AND kind = 1",
        [guild_id],
    )?;
    Ok(())
}

fn refund_item(
    conn: &rusqlite::Connection,
    role_id: i64,
    entry: i32,
    count: i64,
) -> Result<crate::roles::ItemRow, DbError> {
    let stack = i32::try_from(count).map_err(|_| DbError::Rejected)?;
    let guid: i64 = conn.query_row(
        "SELECT COALESCE(MAX(guid), 0) + 1 FROM item WHERE role_id = ?1",
        [role_id],
        |row| row.get(0),
    )?;
    let sort: i64 = conn.query_row(
        "SELECT COALESCE(MAX(sort), 0) + 1 FROM item WHERE role_id = ?1",
        [role_id],
        |row| row.get(0),
    )?;
    conn.execute(
        "INSERT INTO item(role_id, guid, entry, stack, pack, sort, expire_tm, is_locked, grid)
         VALUES(?1, ?2, ?3, ?4, 1, ?5, 0, 0, 0)",
        (role_id, guid, entry, stack, sort),
    )?;
    Ok(crate::roles::ItemRow {
        guid,
        entry,
        stack,
        pack: 1,
        sort,
        expire_tm: 0,
        is_locked: false,
        bind_type: 0,
        bind_expire: 0,
        grid: 0,
        attrs: Default::default(),
        enchantments: Default::default(),
    })
}

struct CancelledFounding {
    founder_id: i64,
    members: Vec<i64>,
    refunded: Option<crate::roles::ItemRow>,
}

/// Deletes a PreCreate guild and its rows, clears its members' `role.guild_id`, and refunds
/// the founder's founding cost directly into their bag.
fn cancel_founding_tx(
    conn: &rusqlite::Connection,
    guild_id: i64,
    founder_filter: Option<i64>,
    due_by: Option<i64>,
) -> Result<Option<CancelledFounding>, DbError> {
    let row: Option<(i64, i32, i64, i32, i64)> = conn
        .query_row(
            "SELECT leader_id, status, helper_deadline, founding_item, founding_count
             FROM guild WHERE id = ?1",
            [guild_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    let Some((founder_id, status, deadline, founding_item, founding_count)) = row else {
        return Ok(None);
    };
    if status != 1 {
        return Ok(None);
    }
    if founder_filter.is_some_and(|founder| founder != founder_id) {
        return Ok(None);
    }
    if due_by.is_some_and(|now_ms| deadline > now_ms) {
        return Ok(None);
    }
    let members = {
        let mut statement = conn.prepare(
            "SELECT role_id FROM guild_member
             WHERE guild_id = ?1 ORDER BY joined, role_id",
        )?;
        let members = statement
            .query_map([guild_id], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        members
    };
    conn.execute(
        "UPDATE role SET guild_id = 0
         WHERE id IN (SELECT role_id FROM guild_member WHERE guild_id = ?1)",
        [guild_id],
    )?;
    conn.execute(
        "DELETE FROM guild_application WHERE guild_id = ?1",
        [guild_id],
    )?;
    conn.execute("DELETE FROM guild_member WHERE guild_id = ?1", [guild_id])?;
    conn.execute("DELETE FROM guild WHERE id = ?1", [guild_id])?;
    let refunded = if founding_item > 0 && founding_count > 0 {
        Some(refund_item(
            conn,
            founder_id,
            founding_item,
            founding_count,
        )?)
    } else {
        None
    };
    Ok(Some(CancelledFounding {
        founder_id,
        members,
        refunded,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DbConfig, NewRole, RoleStore, Spawn, SCHEMA_VERSION};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT: AtomicU64 = AtomicU64::new(1);

    async fn fixture_many(count: usize) -> (std::path::PathBuf, RoleStore, Vec<i64>) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ro3-guild-{}-{nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let roles = RoleStore::new(db.clone(), 6);
        let mut ids = Vec::new();
        for index in 0..count {
            let role = roles
                .create(NewRole {
                    account: "guild",
                    area: 1,
                    name: &format!("GuildHero{index}"),
                    sex: 1,
                    career: 1000,
                    hair: 0,
                    spawn: Spawn::default(),
                })
                .await
                .unwrap();
            ids.push(role.id);
        }
        (dir, roles, ids)
    }

    async fn fixture() -> (std::path::PathBuf, RoleStore, i64, i64) {
        let (dir, roles, ids) = fixture_many(3).await;
        (dir, roles, ids[0], ids[1])
    }

    fn bag_item(guid: i64, entry: i32, stack: i32, sort: i64) -> crate::roles::ItemRow {
        crate::roles::ItemRow {
            guid,
            entry,
            stack,
            pack: 1,
            sort,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        }
    }

    #[tokio::test]
    async fn create_join_leave_transfers_leader_and_disbands_last_member() {
        let (dir, roles, first, second) = fixture().await;
        let store = GuildStore::new(roles.db().clone());
        store
            .set_default_rights(vec![(23, vec![1, 2])])
            .await
            .unwrap();
        let guild_id = store
            .create(
                first,
                "Guild".into(),
                1000,
                10,
                100,
                "notice".into(),
                vec![1],
                1,
            )
            .await
            .unwrap();
        assert_eq!(store.members(guild_id).await.unwrap()[0].name, "GuildHero0");
        assert_eq!(
            store.rights(guild_id).await.unwrap(),
            vec![(1, vec![23]), (2, vec![23])]
        );
        assert!(store
            .create(
                first,
                "Other".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                2
            )
            .await
            .is_err());
        store
            .add_member(guild_id, second, "Second".into(), 1000, 10, 90, 2)
            .await
            .unwrap();
        assert_eq!(store.members(guild_id).await.unwrap().len(), 2);
        let left = store.leave(first).await.unwrap().unwrap();
        assert!(!left.disbanded);
        assert_eq!(left.new_leader, Some(second));
        assert_eq!(
            store.get(guild_id).await.unwrap().unwrap().leader_id,
            second
        );
        assert!(store.for_role(first).await.unwrap().is_none());
        let left = store.leave(second).await.unwrap().unwrap();
        assert!(left.disbanded);
        assert!(store.get(guild_id).await.unwrap().is_none());
        assert!(store.for_role(second).await.unwrap().is_none());
        drop(store);
        drop(roles);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn creation_cost_commits_with_guild_and_rolls_back_on_failure() {
        let (dir, roles, first, second) = fixture().await;
        let store = GuildStore::new(roles.db().clone());
        let item = |guid, stack| crate::roles::ItemRow {
            guid,
            entry: 501,
            stack,
            pack: 1,
            sort: guid,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        };
        roles
            .save_bag(first, vec![item(1, 1), item(2, 1)], vec![(7, 5)])
            .await
            .unwrap();
        assert!(store
            .create_with_cost(
                first,
                "CostGuild".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                (501, 3),
                1,
            )
            .await
            .is_err());
        assert_eq!(roles.load_items(first).await.unwrap().len(), 2);
        assert!(store.for_role(first).await.unwrap().is_none());

        roles
            .save_bag(first, vec![item(1, 2), item(2, 2)], vec![(7, 5)])
            .await
            .unwrap();
        let (guild_id, committed) = store
            .create_with_cost(
                first,
                "CostGuild".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                (501, 3),
                2,
            )
            .await
            .unwrap();
        assert_eq!(committed, vec![item(2, 1)]);
        assert_eq!(roles.load_items(first).await.unwrap(), committed);
        assert_eq!(roles.load_currency(first).await.unwrap(), vec![(7, 5)]);
        assert_eq!(store.for_role(first).await.unwrap().unwrap().0.id, guild_id);

        roles
            .save_bag(second, vec![item(3, 3)], vec![])
            .await
            .unwrap();
        assert!(store
            .create_with_cost(
                second,
                "CostGuild".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                (501, 3),
                3,
            )
            .await
            .is_err());
        assert_eq!(roles.load_items(second).await.unwrap(), vec![item(3, 3)]);
        assert!(store.for_role(second).await.unwrap().is_none());
        drop(store);
        drop(roles);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn applications_approval_listing_and_leader_edit_are_atomic() {
        let (dir, roles, first, second) = fixture().await;
        let store = GuildStore::new(roles.db().clone());
        let guild_id = store
            .create(
                first,
                "ApplyGuild".into(),
                1000,
                10,
                100,
                "old".into(),
                vec![1],
                1,
            )
            .await
            .unwrap();
        assert!(store
            .apply(guild_id, second, "Second".into(), 1000, 10, 90, 2)
            .await
            .unwrap());
        assert_eq!(store.applications(guild_id).await.unwrap().len(), 1);
        assert!(store.reject_application(guild_id, second).await.unwrap());
        assert!(store.applications(guild_id).await.unwrap().is_empty());
        assert!(store
            .apply(guild_id, second, "Second".into(), 1000, 10, 90, 3)
            .await
            .unwrap());
        store
            .add_member(guild_id, second, "Second".into(), 1000, 10, 90, 4)
            .await
            .unwrap();
        assert!(store.applications(guild_id).await.unwrap().is_empty());
        assert_eq!(store.list("apply", 10).await.unwrap()[0].0.id, guild_id);
        assert!(store.list("missing", 10).await.unwrap().is_empty());
        store
            .edit(
                guild_id,
                first,
                Some("Renamed".into()),
                Some("new".into()),
                Some(vec![2]),
            )
            .await
            .unwrap();
        let guild = store.get(guild_id).await.unwrap().unwrap();
        assert_eq!(
            (guild.name.as_str(), guild.announce.as_str(), guild.icon),
            ("Renamed", "new", vec![2])
        );
        assert!(store
            .edit(guild_id, second, Some("Bad".into()), None, None)
            .await
            .is_err());
        drop(store);
        drop(roles);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn official_rights_and_logs_follow_membership_changes() {
        let (dir, roles, first, second) = fixture().await;
        let store = GuildStore::new(roles.db().clone());
        let guild_id = store
            .create(
                first,
                "Rights".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                1,
            )
            .await
            .unwrap();
        store
            .add_member(guild_id, second, "Second".into(), 1000, 10, 90, 2)
            .await
            .unwrap();
        store
            .change_official(guild_id, first, second, 2)
            .await
            .unwrap();
        assert_eq!(store.for_role(second).await.unwrap().unwrap().1.official, 2);
        store
            .set_rights(guild_id, first, vec![(2, vec![7, 9])])
            .await
            .unwrap();
        assert_eq!(store.rights(guild_id).await.unwrap(), vec![(2, vec![7, 9])]);
        let id = store
            .append_log(guild_id, 1, 4, vec![first, second], vec![2, 1], 3)
            .await
            .unwrap();
        let logs = store.logs(guild_id, 1, 20).await.unwrap();
        assert_eq!(logs[0].id, id);
        assert_eq!(logs[0].players, vec![first, second]);
        store
            .append_log_with_params(
                guild_id,
                2,
                13,
                vec![first, second],
                vec![GuildLogParam::Text("Founder".into()), GuildLogParam::Int(3)],
                4,
            )
            .await
            .unwrap();
        assert_eq!(
            store.logs(guild_id, 2, 20).await.unwrap()[0].param,
            vec![GuildLogParam::Text("Founder".into()), GuildLogParam::Int(3)]
        );
        store
            .change_official(guild_id, first, second, 1)
            .await
            .unwrap();
        assert_eq!(
            store.get(guild_id).await.unwrap().unwrap().leader_id,
            second
        );
        assert_eq!(store.for_role(first).await.unwrap().unwrap().1.official, 20);
        drop(store);
        drop(roles);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn guild_currency_deposit_rolls_weekly_activity_atomically() {
        let (dir, roles, ids) = fixture_many(1).await;
        let store = GuildStore::new(roles.db().clone());
        let guild_id = store
            .create(
                ids[0],
                "ActivityGuild".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                1,
            )
            .await
            .unwrap();
        roles
            .save_bag(ids[0], vec![], vec![(106, 100), (107, 50)])
            .await
            .unwrap();
        store
            .deposit_guild_currencies(ids[0], guild_id, vec![(106, 100), (107, 50)], 1000, 930)
            .await
            .unwrap();
        assert_eq!(
            store.guild_activity(guild_id, 1000, 930).await.unwrap(),
            (100, 0)
        );
        assert_eq!(
            store.guild_activity(guild_id, 1070, 1000).await.unwrap(),
            (0, 100)
        );
        assert!(roles
            .load_currency(ids[0])
            .await
            .unwrap()
            .iter()
            .all(|(_, amount)| *amount == 0));
        roles
            .save_bag(ids[0], vec![], vec![(106, 5)])
            .await
            .unwrap();
        assert!(store
            .deposit_guild_currencies(ids[0], guild_id, vec![(106, 6)], 1070, 1000)
            .await
            .is_err());
        assert_eq!(roles.load_currency(ids[0]).await.unwrap(), vec![(106, 5)]);
        drop(store);
        drop(roles);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn guild_currency_deposit_aggregates_duplicates_before_validation() {
        let (dir, roles, ids) = fixture_many(1).await;
        let store = GuildStore::new(roles.db().clone());
        let guild_id = store
            .create(
                ids[0],
                "DuplicateGuild".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                1,
            )
            .await
            .unwrap();
        roles
            .save_bag(ids[0], vec![], vec![(104, 12), (106, 10)])
            .await
            .unwrap();
        assert!(store
            .deposit_guild_currencies(
                ids[0],
                guild_id,
                vec![(104, 7), (104, 6), (106, 6), (106, 6)],
                1000,
                930,
            )
            .await
            .is_err());
        assert_eq!(
            roles.load_currency(ids[0]).await.unwrap(),
            vec![(104, 12), (106, 10)]
        );
        assert_eq!(store.guild_resources(guild_id).await.unwrap(), (0, 0, 0));
        assert_eq!(
            store.guild_activity(guild_id, 1000, 930).await.unwrap(),
            (0, 0)
        );

        store
            .deposit_guild_currencies(
                ids[0],
                guild_id,
                vec![(104, 7), (104, 5), (106, 6), (106, 4)],
                1000,
                930,
            )
            .await
            .unwrap();
        assert_eq!(store.guild_resources(guild_id).await.unwrap(), (12, 0, 0));
        assert_eq!(
            store.guild_activity(guild_id, 1000, 930).await.unwrap(),
            (10, 0)
        );
        assert_eq!(
            roles.load_currency(ids[0]).await.unwrap(),
            vec![(104, 0), (106, 0)]
        );

        roles
            .save_bag(ids[0], vec![], vec![(104, i64::MAX)])
            .await
            .unwrap();
        assert!(store
            .deposit_guild_currencies(ids[0], guild_id, vec![(104, i64::MAX), (104, 1)], 1000, 930,)
            .await
            .is_err());
        assert_eq!(
            roles.load_currency(ids[0]).await.unwrap(),
            vec![(104, i64::MAX)]
        );
        assert_eq!(store.guild_resources(guild_id).await.unwrap(), (12, 0, 0));
        drop(store);
        drop(roles);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn kick_requires_target_membership_in_the_actors_guild() {
        let (dir, roles, ids) = fixture_many(4).await;
        let (founder, target, other_founder, other_target) = (ids[0], ids[1], ids[2], ids[3]);
        let store = GuildStore::new(roles.db().clone());
        let guild_id = store
            .create(
                founder,
                "KickGuild".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                1,
            )
            .await
            .unwrap();
        let other_guild = store
            .create(
                other_founder,
                "OtherKickGuild".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                1,
            )
            .await
            .unwrap();
        store
            .add_member(guild_id, target, "Target".into(), 1000, 10, 90, 2)
            .await
            .unwrap();
        store
            .add_member(
                other_guild,
                other_target,
                "OtherTarget".into(),
                1000,
                10,
                90,
                2,
            )
            .await
            .unwrap();

        assert!(store.kick(other_guild, target).await.is_err());
        assert_eq!(
            store.for_role(target).await.unwrap().unwrap().0.id,
            guild_id
        );
        assert!(store.kick(guild_id, other_target).await.is_err());
        assert_eq!(
            store.for_role(other_target).await.unwrap().unwrap().0.id,
            other_guild
        );
        assert!(store.kick(guild_id, 999_999).await.is_err());

        let left = store.kick(guild_id, target).await.unwrap().unwrap();
        assert_eq!(left.guild_id, guild_id);
        assert!(!left.disbanded);
        assert!(store.for_role(target).await.unwrap().is_none());
        assert_eq!(store.members(guild_id).await.unwrap().len(), 1);
        assert!(store.leave(target).await.unwrap().is_none());
        drop(store);
        drop(roles);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn guild_funds_spend_is_atomic_and_requires_current_membership() {
        let (dir, roles, ids) = fixture_many(2).await;
        let store = GuildStore::new(roles.db().clone());
        let guild_id = store
            .create(
                ids[0],
                "FundsGuild".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                1,
            )
            .await
            .unwrap();
        roles
            .save_bag(ids[0], vec![], vec![(104, 20)])
            .await
            .unwrap();
        store
            .deposit_guild_currencies(ids[0], guild_id, vec![(104, 20)], 1000, 930)
            .await
            .unwrap();
        assert_eq!(store.guild_resources(guild_id).await.unwrap(), (20, 0, 0));
        assert_eq!(
            store.spend_guild_funds(ids[0], guild_id, 5).await.unwrap(),
            15
        );
        assert!(store.spend_guild_funds(ids[0], guild_id, 16).await.is_err());
        assert!(store.spend_guild_funds(ids[1], guild_id, 1).await.is_err());
        assert!(store.spend_guild_funds(ids[0], guild_id, 0).await.is_err());
        assert_eq!(store.guild_resources(guild_id).await.unwrap(), (15, 0, 0));
        drop(store);
        drop(roles);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn guild_broad_email_reservation_enforces_cooldown_daily_limit_and_membership() {
        let (dir, roles, ids) = fixture_many(2).await;
        let store = GuildStore::new(roles.db().clone());
        let guild_id = store
            .create(
                ids[0],
                "MailGuild".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                1,
            )
            .await
            .unwrap();
        assert_eq!(
            store.guild_broad_email_state(guild_id, 100).await.unwrap(),
            (0, 0)
        );
        assert_eq!(
            store
                .reserve_guild_broad_email(ids[0], guild_id, 100, 1_000, 2_000, 2)
                .await
                .unwrap(),
            (1, 2_000)
        );
        assert!(store
            .reserve_guild_broad_email(ids[0], guild_id, 100, 1_500, 2_500, 2)
            .await
            .is_err());
        assert_eq!(
            store
                .reserve_guild_broad_email(ids[0], guild_id, 100, 2_000, 3_000, 2)
                .await
                .unwrap(),
            (2, 3_000)
        );
        assert!(store
            .reserve_guild_broad_email(ids[0], guild_id, 100, 3_000, 4_000, 2)
            .await
            .is_err());
        assert!(store
            .reserve_guild_broad_email(ids[1], guild_id, 200, 4_000, 5_000, 2)
            .await
            .is_err());
        assert_eq!(
            store
                .reserve_guild_broad_email(ids[0], guild_id, 200, 4_000, 5_000, 2)
                .await
                .unwrap(),
            (1, 5_000)
        );
        assert_eq!(
            store.guild_broad_email_state(guild_id, 200).await.unwrap(),
            (1, 5_000)
        );
        drop(store);
        drop(roles);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn guild_challenge_blob_is_revisioned_and_survives_reopen() {
        let (dir, roles, ids) = fixture_many(1).await;
        let store = GuildStore::new(roles.db().clone());
        let guild_id = store
            .create(
                ids[0],
                "ChallengeGuild".into(),
                1000,
                50,
                100,
                String::new(),
                vec![],
                1,
            )
            .await
            .unwrap();
        assert_eq!(store.load_challenge(guild_id).await.unwrap(), None);
        store
            .save_challenge(
                guild_id,
                GuildChallengeUpdate {
                    expected: None,
                    next: br#"{"Season":1,"Unlocked":1}"#.to_vec(),
                },
            )
            .await
            .unwrap();
        assert!(store
            .save_challenge(
                guild_id,
                GuildChallengeUpdate {
                    expected: None,
                    next: b"stale".to_vec(),
                },
            )
            .await
            .is_err());
        let reopened = GuildStore::new(roles.db().clone());
        assert_eq!(
            reopened.load_challenge(guild_id).await.unwrap(),
            Some(br#"{"Season":1,"Unlocked":1}"#.to_vec())
        );
        assert_eq!(
            roles
                .db()
                .read(move |conn| Ok(
                    conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))?
                ))
                .await
                .unwrap(),
            SCHEMA_VERSION
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn v56_upgrade_adds_guild_challenge_without_replacing_guilds() {
        let (dir, roles, ids) = fixture_many(1).await;
        let store = GuildStore::new(roles.db().clone());
        let guild_id = store
            .create(
                ids[0],
                "UpgradeGuild".into(),
                1000,
                50,
                100,
                String::new(),
                vec![],
                1,
            )
            .await
            .unwrap();
        roles
            .db()
            .write(move |tx| {
                tx.execute_batch("DROP TABLE guild_challenge; PRAGMA user_version = 56;")?;
                Ok(())
            })
            .await
            .unwrap();
        drop(store);
        drop(roles);
        let reopened = Db::open(DbConfig::new(
            std::path::PathBuf::from(&dir).join("prontera.db"),
        ))
        .unwrap();
        assert_eq!(
            reopened
                .read(move |conn| {
                    Ok(conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))?)
                })
                .await
                .unwrap(),
            SCHEMA_VERSION
        );
        let reopened = Arc::new(reopened);
        let store = GuildStore::new(reopened.clone());
        assert!(store.get(guild_id).await.unwrap().is_some());
        assert_eq!(store.load_challenge(guild_id).await.unwrap(), None);
        assert!(reopened
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='role_guild_challenge')
                     AND EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='guild_challenge_attempt')",
                    [],
                    |row| row.get::<_, bool>(0),
                )?)
            })
            .await
            .unwrap());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn guild_challenge_schema_rejects_non_cascading_foreign_key() {
        let (dir, roles, _) = fixture_many(1).await;
        roles
            .db()
            .write(move |tx| {
                tx.execute_batch(
                    "DROP TABLE guild_challenge;
                     CREATE TABLE guild_challenge(
                         guild_id INTEGER PRIMARY KEY REFERENCES guild(id) ON DELETE NO ACTION,
                         payload BLOB NOT NULL
                     );",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        drop(roles);
        assert!(Db::open(DbConfig::new(
            std::path::PathBuf::from(&dir).join("prontera.db")
        ))
        .is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn guild_challenge_attempt_rejects_cascading_foreign_keys() {
        let (dir, roles, _) = fixture_many(1).await;
        roles
            .db()
            .write(move |tx| {
                tx.execute_batch(
                    "DROP TABLE guild_challenge_attempt;
                     CREATE TABLE guild_challenge_attempt(
                         attempt_id TEXT PRIMARY KEY,
                         guild_id INTEGER NOT NULL REFERENCES guild(id) ON DELETE CASCADE,
                         season INTEGER NOT NULL,
                         cycle INTEGER NOT NULL,
                         difficulty INTEGER NOT NULL,
                         stage INTEGER NOT NULL,
                         won INTEGER NOT NULL CHECK(won IN (0,1)),
                         payload BLOB NOT NULL
                     );",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        drop(roles);
        assert!(Db::open(DbConfig::new(
            std::path::PathBuf::from(&dir).join("prontera.db")
        ))
        .is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn building_upgrade_commits_contribution_and_completion() {
        let (dir, roles, ids) = fixture_many(1).await;
        let store = GuildStore::new(roles.db().clone());
        let guild_id = store
            .create(
                ids[0],
                "BuildGuild".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                1,
            )
            .await
            .unwrap();
        store
            .ensure_guild_buildings(guild_id, vec![1])
            .await
            .unwrap();
        roles
            .db()
            .write(move |conn| {
                conn.execute(
                    "UPDATE guild SET contribution = 100 WHERE id = ?1",
                    [guild_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            store
                .start_building_upgrade(guild_id, 1, 1, 100, 1000, 100)
                .await
                .unwrap(),
            1100
        );
        assert!(store.complete_due_buildings(1099).await.unwrap().is_empty());
        assert_eq!(store.guild_building_level(guild_id, 1).await.unwrap(), 1);
        assert_eq!(
            store.complete_due_buildings(1100).await.unwrap(),
            vec![(guild_id, 1)]
        );
        assert_eq!(store.guild_building_level(guild_id, 1).await.unwrap(), 2);
        assert!(store
            .start_building_upgrade(guild_id, 1, 2, 100, 1000, 1200)
            .await
            .is_err());
        drop(store);
        drop(roles);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn guild_tech_upgrade_commits_level_and_supplies_atomically() {
        let (dir, roles, ids) = fixture_many(1).await;
        let store = GuildStore::new(roles.db().clone());
        let guild_id = store
            .create(
                ids[0],
                "TechGuild".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                1,
            )
            .await
            .unwrap();
        roles
            .db()
            .write(move |conn| {
                conn.execute("UPDATE guild SET materials = 100 WHERE id = ?1", [guild_id])?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(store
            .upgrade_guild_tech(guild_id, 1, 10, 1, 2, 20)
            .await
            .is_err());
        assert_eq!(store.guild_tech(guild_id, 1).await.unwrap().len(), 0);
        store
            .ensure_guild_buildings(guild_id, vec![1])
            .await
            .unwrap();
        assert_eq!(store.guild_building_level(guild_id, 1).await.unwrap(), 1);
        store
            .upgrade_guild_tech(guild_id, 1, 10, 0, 1, 20)
            .await
            .unwrap();
        assert_eq!(
            store.guild_tech(guild_id, 1).await.unwrap().get(&10),
            Some(&1)
        );
        assert_eq!(
            roles
                .db()
                .read(move |conn| {
                    Ok(conn.query_row(
                        "SELECT materials FROM guild WHERE id = ?1",
                        [guild_id],
                        |row| row.get::<_, i64>(0),
                    )?)
                })
                .await
                .unwrap(),
            80
        );
        assert!(store
            .upgrade_guild_tech(guild_id, 1, 10, 0, 1, 20)
            .await
            .is_err());
        drop(store);
        drop(roles);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn founding_payment_and_creation_are_atomic() {
        let (dir, roles, ids) = fixture_many(3).await;
        let first = ids[0];
        let store = GuildStore::new(roles.db().clone());
        roles
            .save_bag(
                first,
                vec![bag_item(1, 501, 1, 1), bag_item(2, 501, 1, 2)],
                vec![],
            )
            .await
            .unwrap();
        assert!(store
            .create_founding(
                first,
                "Found".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                false,
                1_000,
                Some((501, 3)),
                1,
            )
            .await
            .is_err());
        assert_eq!(roles.load_items(first).await.unwrap().len(), 2);
        assert!(store.for_role(first).await.unwrap().is_none());
        assert!(store.list_foundings(0).await.unwrap().is_empty());

        roles
            .save_bag(
                first,
                vec![bag_item(1, 501, 2, 1), bag_item(2, 501, 2, 2)],
                vec![],
            )
            .await
            .unwrap();
        let (guild_id, committed) = store
            .create_founding(
                first,
                "Found".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                false,
                1_000,
                Some((501, 3)),
                2,
            )
            .await
            .unwrap();
        assert_eq!(committed, vec![bag_item(2, 501, 1, 2)]);
        let row = store.founding(guild_id).await.unwrap().unwrap();
        assert_eq!(
            (
                row.guild.status,
                row.helper_deadline_ms,
                row.auto_create_helper,
                row.founding_item,
                row.founding_count,
            ),
            (1, 1_000, false, 501, 3)
        );
        assert_eq!(store.list_foundings(999).await.unwrap().len(), 1);
        assert!(store.list_foundings(1_000).await.unwrap().is_empty());
        assert_eq!(roles.load_items(first).await.unwrap(), committed);
        drop(store);
        drop(roles);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn founding_duplicate_name_rolls_back_payment() {
        let (dir, roles, ids) = fixture_many(2).await;
        let (first, second) = (ids[0], ids[1]);
        let store = GuildStore::new(roles.db().clone());
        let guild_id = store
            .create_founding(
                first,
                "Taken".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                false,
                1_000,
                None,
                1,
            )
            .await
            .unwrap()
            .0;
        let items = vec![bag_item(1, 501, 2, 1)];
        roles.save_bag(second, items.clone(), vec![]).await.unwrap();
        assert!(store
            .create_founding(
                second,
                "taken".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                false,
                1_000,
                Some((501, 2)),
                2,
            )
            .await
            .is_err());
        assert_eq!(roles.load_items(second).await.unwrap(), items);
        assert!(store.for_role(second).await.unwrap().is_none());
        assert_eq!(store.list_foundings(0).await.unwrap().len(), 1);
        assert_eq!(store.list_foundings(0).await.unwrap()[0].guild.id, guild_id);
        drop(store);
        drop(roles);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn auto_response_forms_at_limit() {
        let (dir, roles, ids) = fixture_many(4).await;
        let (founder, second, third, fourth) = (ids[0], ids[1], ids[2], ids[3]);
        let store = GuildStore::new(roles.db().clone());
        let guild_id = store
            .create_founding(
                founder,
                "Auto".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                true,
                10_000,
                None,
                1,
            )
            .await
            .unwrap()
            .0;
        assert_eq!(
            store
                .respond_to_founding(
                    guild_id,
                    second,
                    "Second".into(),
                    1000,
                    10,
                    2,
                    3,
                    50,
                    10,
                    true,
                )
                .await
                .unwrap(),
            Some((guild_id, false))
        );
        assert!(store.helpers(guild_id).await.unwrap().is_empty());
        assert_eq!(store.members(guild_id).await.unwrap().len(), 2);
        assert_eq!(
            store
                .respond_to_founding(
                    guild_id,
                    third,
                    "Third".into(),
                    1000,
                    10,
                    3,
                    3,
                    50,
                    10,
                    true,
                )
                .await
                .unwrap(),
            Some((guild_id, true))
        );
        let row = store.founding(guild_id).await.unwrap().unwrap();
        assert_eq!(
            (row.guild.status, row.helper_deadline_ms, row.founding_item),
            (2, 0, 0)
        );
        assert_eq!(store.members(guild_id).await.unwrap().len(), 3);
        assert!(store.helpers(guild_id).await.unwrap().is_empty());
        assert!(store.list_foundings(1).await.unwrap().is_empty());
        assert!(store
            .respond_to_founding(
                guild_id,
                fourth,
                "Fourth".into(),
                1000,
                10,
                4,
                3,
                50,
                10,
                true,
            )
            .await
            .is_err());
        drop(store);
        drop(roles);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn manual_queue_approve_reject_and_limits() {
        let (dir, roles, ids) = fixture_many(6).await;
        let (founder, first, second, third, _, rival) =
            (ids[0], ids[1], ids[2], ids[3], ids[4], ids[5]);
        let store = GuildStore::new(roles.db().clone());
        let guild_id = store
            .create_founding(
                founder,
                "Manual".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                false,
                10_000,
                None,
                1,
            )
            .await
            .unwrap()
            .0;
        let rival_guild = store
            .create_founding(
                rival,
                "Rival".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                false,
                10_000,
                None,
                1,
            )
            .await
            .unwrap()
            .0;
        assert_eq!(
            store
                .respond_to_founding(guild_id, first, "First".into(), 1000, 10, 2, 5, 2, 1, false,)
                .await
                .unwrap(),
            None
        );
        assert!(store
            .respond_to_founding(
                rival_guild,
                first,
                "First".into(),
                1000,
                10,
                2,
                5,
                2,
                1,
                false,
            )
            .await
            .is_err());
        assert_eq!(
            store
                .respond_to_founding(
                    guild_id,
                    second,
                    "Second".into(),
                    1000,
                    10,
                    3,
                    5,
                    2,
                    1,
                    false,
                )
                .await
                .unwrap(),
            None
        );
        assert!(store
            .respond_to_founding(guild_id, third, "Third".into(), 1000, 10, 4, 5, 2, 1, false,)
            .await
            .is_err());
        // A live response is idempotent.
        assert_eq!(
            store
                .respond_to_founding(guild_id, first, "First".into(), 1000, 10, 5, 5, 2, 1, false,)
                .await
                .unwrap(),
            None
        );
        let queued: Vec<i64> = store
            .helpers(guild_id)
            .await
            .unwrap()
            .iter()
            .map(|row| row.role_id)
            .collect();
        assert_eq!(queued, vec![first, second]);
        assert!(store
            .decide_helper(first, guild_id, second, true, 6, 5)
            .await
            .is_err());
        assert_eq!(
            store
                .decide_helper(founder, guild_id, first, true, 6, 5)
                .await
                .unwrap(),
            HelperDecision {
                accepted: true,
                formed: false,
                removed: true,
            }
        );
        assert_eq!(
            store
                .helpers(guild_id)
                .await
                .unwrap()
                .iter()
                .map(|row| row.role_id)
                .collect::<Vec<_>>(),
            vec![second]
        );
        assert_eq!(
            store
                .decide_helper(founder, guild_id, second, false, 7, 5)
                .await
                .unwrap(),
            HelperDecision {
                accepted: false,
                formed: false,
                removed: true,
            }
        );
        assert!(store.helpers(guild_id).await.unwrap().is_empty());
        assert_eq!(
            store
                .decide_helper(founder, guild_id, third, true, 8, 5)
                .await
                .unwrap(),
            HelperDecision {
                accepted: false,
                formed: false,
                removed: false,
            }
        );
        assert!(store.for_role(third).await.unwrap().is_none());
        drop(store);
        drop(roles);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn cancel_refunds_founder_and_clears_members() {
        let (dir, roles, ids) = fixture_many(2).await;
        let (founder, helper) = (ids[0], ids[1]);
        let store = GuildStore::new(roles.db().clone());
        roles
            .save_bag(
                founder,
                vec![bag_item(5, 999, 1, 7), bag_item(6, 501, 2, 8)],
                vec![],
            )
            .await
            .unwrap();
        let guild_id = store
            .create_founding(
                founder,
                "Cancel".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                false,
                10_000,
                Some((501, 2)),
                1,
            )
            .await
            .unwrap()
            .0;
        store
            .respond_to_founding(
                guild_id,
                helper,
                "Helper".into(),
                1000,
                10,
                2,
                3,
                50,
                10,
                true,
            )
            .await
            .unwrap();
        assert!(store
            .cancel_founding(helper, guild_id, 3)
            .await
            .unwrap()
            .is_none());
        assert!(store.get(guild_id).await.unwrap().is_some());
        let bag = store
            .cancel_founding(founder, guild_id, 3)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(bag, vec![bag_item(5, 999, 1, 7), bag_item(6, 501, 2, 8)]);
        assert!(store.get(guild_id).await.unwrap().is_none());
        assert!(store.members(guild_id).await.unwrap().is_empty());
        assert!(store.helpers(guild_id).await.unwrap().is_empty());
        assert!(store.for_role(founder).await.unwrap().is_none());
        assert!(store.for_role(helper).await.unwrap().is_none());

        let free_id = store
            .create_founding(
                founder,
                "Free".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                false,
                10_000,
                None,
                4,
            )
            .await
            .unwrap()
            .0;
        assert_eq!(
            store.cancel_founding(founder, free_id, 5).await.unwrap(),
            Some(Vec::new())
        );
        drop(store);
        drop(roles);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn expiry_refunds_each_due_founding() {
        let (dir, roles, ids) = fixture_many(3).await;
        let (founder, helper, other) = (ids[0], ids[1], ids[2]);
        let store = GuildStore::new(roles.db().clone());
        roles
            .save_bag(
                founder,
                vec![bag_item(1, 999, 1, 1), bag_item(2, 501, 3, 2)],
                vec![],
            )
            .await
            .unwrap();
        let guild_id = store
            .create_founding(
                founder,
                "Expire".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                true,
                100,
                Some((501, 3)),
                1,
            )
            .await
            .unwrap()
            .0;
        store
            .respond_to_founding(
                guild_id,
                helper,
                "Helper".into(),
                1000,
                10,
                2,
                3,
                50,
                10,
                true,
            )
            .await
            .unwrap();
        let normal_id = store
            .create(
                other,
                "Normal".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                3,
            )
            .await
            .unwrap();
        assert!(store.expire_foundings(99).await.is_empty());
        let expired = store.expire_foundings(100).await;
        assert_eq!(expired.len(), 1);
        assert_eq!(
            (
                expired[0].guild_id,
                expired[0].founder_id,
                expired[0].members.clone(),
                expired[0].refund_items.clone(),
            ),
            (
                guild_id,
                founder,
                vec![founder, helper],
                vec![bag_item(2, 501, 3, 2)],
            )
        );
        assert!(store.get(guild_id).await.unwrap().is_none());
        assert!(store.for_role(founder).await.unwrap().is_none());
        assert!(store.for_role(helper).await.unwrap().is_none());
        assert!(store.get(normal_id).await.unwrap().is_some());

        let free_id = store
            .create_founding(
                founder,
                "FreeExpire".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                false,
                200,
                None,
                150,
            )
            .await
            .unwrap()
            .0;
        let expired = store.expire_foundings(200).await;
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].guild_id, free_id);
        assert!(expired[0].refund_items.is_empty());
        drop(store);
        drop(roles);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn normal_and_founding_applications_stay_isolated() {
        let (dir, roles, ids) = fixture_many(3).await;
        let (founder, applicant, normal_founder) = (ids[0], ids[1], ids[2]);
        let store = GuildStore::new(roles.db().clone());
        let normal_id = store
            .create(
                normal_founder,
                "NormalGuild".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                1,
            )
            .await
            .unwrap();
        let founding_id = store
            .create_founding(
                founder,
                "FoundingGuild".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                false,
                10_000,
                None,
                1,
            )
            .await
            .unwrap()
            .0;
        assert!(store
            .apply(normal_id, applicant, "Applicant".into(), 1000, 10, 90, 2)
            .await
            .unwrap());
        assert_eq!(store.applications(normal_id).await.unwrap().len(), 1);
        assert_eq!(store.list("", 10).await.unwrap().len(), 1);
        assert_eq!(store.list("", 10).await.unwrap()[0].0.id, normal_id);
        assert_eq!(
            store
                .respond_to_founding(
                    founding_id,
                    applicant,
                    "Applicant".into(),
                    1000,
                    10,
                    3,
                    3,
                    50,
                    10,
                    false,
                )
                .await
                .unwrap(),
            None
        );
        assert_eq!(store.applications(normal_id).await.unwrap().len(), 1);
        assert_eq!(store.helpers(founding_id).await.unwrap().len(), 1);
        // A normal application may not target a guild being founded.
        assert!(!store
            .apply(founding_id, applicant, "Applicant".into(), 1000, 10, 90, 4)
            .await
            .unwrap());
        assert!(!store
            .apply(normal_id, applicant, "Applicant".into(), 1000, 10, 90, 5)
            .await
            .unwrap());
        assert!(store
            .cancel_application(normal_id, applicant)
            .await
            .unwrap());
        assert!(store.applications(normal_id).await.unwrap().is_empty());
        assert_eq!(store.helpers(founding_id).await.unwrap().len(), 1);
        // Re-applying for the normal guild leaves the founding response untouched.
        assert!(store
            .apply(normal_id, applicant, "Applicant".into(), 1000, 10, 90, 6)
            .await
            .unwrap());
        let counts: Vec<(i32, i64)> = roles
            .db()
            .read(|conn| {
                let mut statement = conn.prepare(
                    "SELECT kind, COUNT(*) FROM guild_application GROUP BY kind ORDER BY kind",
                )?;
                let rows = statement
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .unwrap();
        assert_eq!(counts, vec![(0, 1), (1, 1)]);
        drop(store);
        drop(roles);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn v27_applications_migrate_to_kind_and_composite_key() {
        let (dir, roles, ids) = fixture_many(3).await;
        let (founder, applicant, other_founder) = (ids[0], ids[1], ids[2]);
        let store = GuildStore::new(roles.db().clone());
        let guild_id = store
            .create(
                founder,
                "Legacy".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                1,
            )
            .await
            .unwrap();
        assert!(store
            .apply(guild_id, applicant, "Applicant".into(), 1000, 10, 90, 2)
            .await
            .unwrap());
        roles
            .db()
            .write(|conn| {
                conn.execute_batch(
                    "DROP INDEX IF EXISTS guild_application_guild;
                     DROP INDEX IF EXISTS guild_application_role;
                     ALTER TABLE guild_application RENAME TO guild_application_current;
                     CREATE TABLE guild_application (
                         guild_id INTEGER NOT NULL REFERENCES guild(id) ON DELETE CASCADE,
                         role_id INTEGER PRIMARY KEY REFERENCES role(id),
                         name TEXT NOT NULL,
                         career INTEGER NOT NULL,
                         level INTEGER NOT NULL,
                         power INTEGER NOT NULL DEFAULT 0,
                         applied INTEGER NOT NULL,
                         UNIQUE(guild_id, role_id)
                     );
                     INSERT INTO guild_application(
                         guild_id, role_id, name, career, level, power, applied
                     )
                     SELECT guild_id, role_id, name, career, level, power, applied
                     FROM guild_application_current;
                     DROP TABLE guild_application_current;
                     CREATE INDEX guild_application_guild
                         ON guild_application(guild_id, applied);
                     PRAGMA user_version = 27;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        drop(store);
        drop(roles);

        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let store = GuildStore::new(db.clone());
        let applications = store.applications(guild_id).await.unwrap();
        assert_eq!(applications.len(), 1);
        assert_eq!(applications[0].role_id, applicant);
        let founding_id = store
            .create_founding(
                other_founder,
                "MigratedFounding".into(),
                1000,
                10,
                100,
                String::new(),
                vec![],
                false,
                10_000,
                None,
                3,
            )
            .await
            .unwrap()
            .0;
        assert_eq!(
            store
                .respond_to_founding(
                    founding_id,
                    applicant,
                    "Applicant".into(),
                    1000,
                    10,
                    4,
                    3,
                    50,
                    10,
                    false,
                )
                .await
                .unwrap(),
            None
        );
        let counts: Vec<(i32, i64)> = db
            .read(|conn| {
                let mut statement = conn.prepare(
                    "SELECT kind, COUNT(*) FROM guild_application GROUP BY kind ORDER BY kind",
                )?;
                let rows = statement
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .unwrap();
        assert_eq!(counts, vec![(0, 1), (1, 1)]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn schema_v23_migration_preserves_roles_and_reopens_guilds() {
        let (dir, roles, first, _) = fixture().await;
        let store = GuildStore::new(roles.db().clone());
        let guild_id = store
            .create(
                first,
                "Persist".into(),
                1000,
                1,
                1,
                String::new(),
                vec![2],
                1,
            )
            .await
            .unwrap();
        roles
            .db()
            .write(|conn| {
                conn.execute_batch("PRAGMA user_version = 22;")?;
                Ok(())
            })
            .await
            .unwrap();
        drop(store);
        drop(roles);
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let version = db
            .read(|conn| Ok(conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))?))
            .await
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let store = GuildStore::new(db);
        assert_eq!(store.get(guild_id).await.unwrap().unwrap().name, "Persist");
        assert!(store.for_role(first).await.unwrap().is_some());
        let _ = std::fs::remove_dir_all(dir);
    }
}
