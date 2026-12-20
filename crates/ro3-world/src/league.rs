//! Guild league scoring, round settlement, reward delivery and projections.
//!
//! This module is deliberately self-contained so it can be added to the world
//! crate without changing protocol or client code.  The currently wired runtime
//! remains `crate::guild_league`; this file is the additive server-side slice.
//!
//! Rules that are not present in the repository are not guessed here:
//!
//! * a scored match is decided by comparing the two supplied scores;
//! * `Timeout` preserves the existing zero-score blue-winner fallback;
//! * ranking points and tie-break order are explicit inputs;
//! * reward award groups, mail templates and recipients are explicit inputs;
//! * a draw blocks bracket advancement because v39 and the current bracket
//!   runtime have no draw representation.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use rand::thread_rng;
use ro3_data::GameData;
#[cfg(test)]
use ro3_db::league::{resolve_league_match, GuildLeagueRoundStatus};
use ro3_db::league::{
    GuildLeagueEntryRow, GuildLeagueMatchFinish, GuildLeagueMatchOutcome,
    GuildLeagueMatchResultRow, GuildLeagueResolvedMatch, GuildLeagueRewardRow,
    GuildLeagueRewardStatus, GuildLeagueRoundSettlement, GuildLeagueSettlement, GuildLeagueStore,
};
use ro3_micro::{MailAttachment, MailContentParam, MailService};
use serde::{Deserialize, Serialize};
use sha2::Digest;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeagueError {
    Invalid(String),
    MissingResult(i64),
    DrawBlocksBracket(i64),
    DrawNotRepresentable(i64),
    RewardDeliveryFailed(String),
    Persistence(String),
}

impl std::fmt::Display for LeagueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) => write!(f, "invalid league input: {message}"),
            Self::MissingResult(pair) => write!(f, "missing league result for pair {pair}"),
            Self::DrawBlocksBracket(pair) => {
                write!(f, "pair {pair} is drawn and cannot advance without a rule")
            }
            Self::DrawNotRepresentable(pair) => write!(
                f,
                "pair {pair} is drawn and the current protocol has no draw result"
            ),
            Self::RewardDeliveryFailed(message) => {
                write!(f, "league reward delivery failed: {message}")
            }
            Self::Persistence(message) => write!(f, "league persistence failed: {message}"),
        }
    }
}

impl std::error::Error for LeagueError {}

impl From<ro3_db::DbError> for LeagueError {
    fn from(value: ro3_db::DbError) -> Self {
        Self::Persistence(value.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaguePair {
    pub pair_order: i64,
    pub blue_guild_id: i64,
    pub red_guild_id: i64,
}

/// Advances the already-implemented upstream bracket schedule `[1, 3, 2, 4]`.
/// Missing results and draws fail closed rather than inventing a fallback.
pub fn advance_bracket(
    source: &[LeaguePair],
    results: &HashMap<i64, GuildLeagueResolvedMatch>,
    final_round: bool,
) -> Result<Vec<LeaguePair>, LeagueError> {
    if source.len() != 4 {
        return Err(LeagueError::Invalid(
            "a league bracket round must contain four pairs".into(),
        ));
    }
    let schedule = [1_usize, 3, 2, 4];
    let mut slots = [0_i64; 9];
    for (index, sort) in schedule.into_iter().enumerate() {
        let pair = &source[sort - 1];
        let result = results
            .get(&pair.pair_order)
            .ok_or(LeagueError::MissingResult(pair.pair_order))?;
        if result.outcome == GuildLeagueMatchOutcome::Draw {
            return Err(LeagueError::DrawBlocksBracket(pair.pair_order));
        }
        if result.blue_guild_id != pair.blue_guild_id || result.red_guild_id != pair.red_guild_id {
            return Err(LeagueError::Invalid(format!(
                "result for pair {} does not match its bracket slots",
                pair.pair_order
            )));
        }
        let winner = result.winner_guild_id();
        let loser = result.loser_guild_id();
        let i = index + 1;
        if !final_round {
            slots[i] = winner;
            slots[i + 4] = loser;
        } else if i % 2 == 1 {
            slots[2 * i - 1] = winner;
            slots[2 * i + 1] = loser;
        } else {
            slots[2 * (i - 1)] = winner;
            slots[2 * i] = loser;
        }
    }
    Ok(schedule
        .into_iter()
        .enumerate()
        .map(|(index, sort)| LeaguePair {
            pair_order: index as i64 + 1,
            blue_guild_id: slots[2 * sort - 1],
            red_guild_id: slots[2 * sort],
        })
        .collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TieBreak {
    SeedRank,
    Wins,
    ScoreDifference,
    ScoreFor,
    GuildId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankingPoints {
    pub win: i64,
    pub draw: i64,
    pub loss: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankingPolicy {
    pub points: RankingPoints,
    pub tie_breaks: Vec<TieBreak>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeagueStanding {
    pub tournament_index: i64,
    pub guild_id: i64,
    pub seed_rank: i64,
    pub wins: i64,
    pub losses: i64,
    pub draws: i64,
    pub score_for: i64,
    pub score_against: i64,
    pub rank_points: i64,
    pub rank: i64,
}

/// Projects raw results into standings using only the supplied points and
/// tie-break policy. No win/draw/loss point values are hard-coded.
pub fn project_standings(
    entries: &[GuildLeagueEntryRow],
    results: &[GuildLeagueMatchResultRow],
    policy: &RankingPolicy,
) -> Result<Vec<LeagueStanding>, LeagueError> {
    if policy.points.win < 0 || policy.points.draw < 0 || policy.points.loss < 0 {
        return Err(LeagueError::Invalid(
            "ranking points must be non-negative".into(),
        ));
    }
    if policy.tie_breaks.is_empty() {
        return Err(LeagueError::Invalid(
            "an explicit ranking tie-break policy is required".into(),
        ));
    }
    let tournament_index = entries
        .first()
        .map(|entry| entry.tournament_index)
        .or_else(|| results.first().map(|result| result.tournament_index));
    if let Some(tournament_index) = tournament_index {
        if entries
            .iter()
            .any(|entry| entry.tournament_index != tournament_index)
            || results
                .iter()
                .any(|result| result.tournament_index != tournament_index)
        {
            return Err(LeagueError::Invalid(
                "standing projection mixes tournaments".into(),
            ));
        }
    }
    let mut rows = BTreeMap::<i64, LeagueStanding>::new();
    let mut seed_ranks = HashSet::new();
    for entry in entries {
        if entry.guild_id <= 0
            || entry.rank <= 0
            || rows.contains_key(&entry.guild_id)
            || !seed_ranks.insert(entry.rank)
        {
            return Err(LeagueError::Invalid(
                "league entries contain an invalid or duplicate guild/rank".into(),
            ));
        }
        rows.insert(
            entry.guild_id,
            LeagueStanding {
                tournament_index: entry.tournament_index,
                guild_id: entry.guild_id,
                seed_rank: entry.rank,
                wins: 0,
                losses: 0,
                draws: 0,
                score_for: 0,
                score_against: 0,
                rank_points: 0,
                rank: 0,
            },
        );
    }
    for result in results {
        if result.round <= 0
            || result.pair_order <= 0
            || result.blue_guild_id <= 0
            || result.red_guild_id <= 0
            || result.blue_guild_id == result.red_guild_id
            || result.blue_score < 0
            || result.red_score < 0
        {
            return Err(LeagueError::Invalid("invalid match result".into()));
        }
        let blue_before = rows
            .get(&result.blue_guild_id)
            .ok_or_else(|| LeagueError::Invalid("result guild is not registered".into()))?;
        let red_before = rows
            .get(&result.red_guild_id)
            .ok_or_else(|| LeagueError::Invalid("result guild is not registered".into()))?;
        let blue_score_for = blue_before
            .score_for
            .checked_add(result.blue_score)
            .ok_or_else(|| LeagueError::Invalid("score overflow".into()))?;
        let blue_score_against = blue_before
            .score_against
            .checked_add(result.red_score)
            .ok_or_else(|| LeagueError::Invalid("score overflow".into()))?;
        let red_score_for = red_before
            .score_for
            .checked_add(result.red_score)
            .ok_or_else(|| LeagueError::Invalid("score overflow".into()))?;
        let red_score_against = red_before
            .score_against
            .checked_add(result.blue_score)
            .ok_or_else(|| LeagueError::Invalid("score overflow".into()))?;
        let (blue_points, red_points) = match result.outcome {
            GuildLeagueMatchOutcome::Blue => (policy.points.win, policy.points.loss),
            GuildLeagueMatchOutcome::Red => (policy.points.loss, policy.points.win),
            GuildLeagueMatchOutcome::Draw => (policy.points.draw, policy.points.draw),
        };
        let blue_rank_points = blue_before
            .rank_points
            .checked_add(blue_points)
            .ok_or_else(|| LeagueError::Invalid("ranking point overflow".into()))?;
        let red_rank_points = red_before
            .rank_points
            .checked_add(red_points)
            .ok_or_else(|| LeagueError::Invalid("ranking point overflow".into()))?;
        {
            let blue = rows
                .get_mut(&result.blue_guild_id)
                .ok_or_else(|| LeagueError::Invalid("result guild is not registered".into()))?;
            blue.score_for = blue_score_for;
            blue.score_against = blue_score_against;
            blue.rank_points = blue_rank_points;
            match result.outcome {
                GuildLeagueMatchOutcome::Blue => blue.wins += 1,
                GuildLeagueMatchOutcome::Red => blue.losses += 1,
                GuildLeagueMatchOutcome::Draw => blue.draws += 1,
            }
        }
        {
            let red = rows
                .get_mut(&result.red_guild_id)
                .ok_or_else(|| LeagueError::Invalid("result guild is not registered".into()))?;
            red.score_for = red_score_for;
            red.score_against = red_score_against;
            red.rank_points = red_rank_points;
            match result.outcome {
                GuildLeagueMatchOutcome::Blue => red.losses += 1,
                GuildLeagueMatchOutcome::Red => red.wins += 1,
                GuildLeagueMatchOutcome::Draw => red.draws += 1,
            }
        }
    }
    let mut rows = rows.into_values().collect::<Vec<_>>();
    rows.sort_by(|left, right| {
        let mut ordering = right.rank_points.cmp(&left.rank_points);
        for tie_break in &policy.tie_breaks {
            if ordering != std::cmp::Ordering::Equal {
                break;
            }
            ordering = match tie_break {
                TieBreak::SeedRank => left.seed_rank.cmp(&right.seed_rank),
                TieBreak::Wins => right.wins.cmp(&left.wins),
                TieBreak::ScoreDifference => right
                    .score_for
                    .saturating_sub(right.score_against)
                    .cmp(&left.score_for.saturating_sub(left.score_against)),
                TieBreak::ScoreFor => right.score_for.cmp(&left.score_for),
                TieBreak::GuildId => left.guild_id.cmp(&right.guild_id),
            };
        }
        ordering.then_with(|| left.guild_id.cmp(&right.guild_id))
    });
    for (index, row) in rows.iter_mut().enumerate() {
        row.rank = index as i64 + 1;
    }
    Ok(rows)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeagueHistoryEntry {
    pub result_id: String,
    pub tournament_index: i64,
    pub round: i64,
    pub pair_order: i64,
    pub blue_guild_id: i64,
    pub red_guild_id: i64,
    pub blue_score: i64,
    pub red_score: i64,
    pub outcome: GuildLeagueMatchOutcome,
    pub ended_ms: i64,
}

impl LeagueHistoryEntry {
    /// Existing protocol values: BlueWin = 0, RedWin = 1. A draw has no value in
    /// the current proto and therefore fails closed instead of being misreported.
    pub fn protocol_result(&self) -> Result<i32, LeagueError> {
        match self.outcome {
            GuildLeagueMatchOutcome::Blue => Ok(0),
            GuildLeagueMatchOutcome::Red => Ok(1),
            GuildLeagueMatchOutcome::Draw => {
                Err(LeagueError::DrawNotRepresentable(self.pair_order))
            }
        }
    }
}

pub fn history_projection(result: &GuildLeagueMatchResultRow) -> LeagueHistoryEntry {
    LeagueHistoryEntry {
        result_id: format!(
            "{}:{}:{}",
            result.tournament_index, result.round, result.pair_order
        ),
        tournament_index: result.tournament_index,
        round: result.round,
        pair_order: result.pair_order,
        blue_guild_id: result.blue_guild_id,
        red_guild_id: result.red_guild_id,
        blue_score: result.blue_score,
        red_score: result.red_score,
        outcome: result.outcome,
        ended_ms: result.ended.saturating_mul(1000),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RewardContentParam {
    Text(String),
    Number(i64),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewardPayload {
    pub level: i32,
    pub career: i32,
    pub open_day: i32,
    pub content_params: Vec<RewardContentParam>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewardObligationInput {
    pub tournament_index: i64,
    pub source_key: String,
    pub recipient_role_id: i64,
    pub award_group: i64,
    pub mail_template_id: i64,
    pub payload: RewardPayload,
}

impl RewardObligationInput {
    pub fn to_row(&self) -> Result<GuildLeagueRewardRow, LeagueError> {
        if self.source_key.is_empty()
            || self.source_key.len() > 256
            || self.recipient_role_id <= 0
            || self.award_group <= 0
            || self.mail_template_id <= 0
            || self.mail_template_id > i64::from(i32::MAX)
        {
            return Err(LeagueError::Invalid("invalid reward obligation".into()));
        }
        Ok(GuildLeagueRewardRow {
            tournament_index: self.tournament_index,
            source_key: self.source_key.clone(),
            recipient_role_id: self.recipient_role_id,
            award_group: self.award_group,
            mail_template_id: self.mail_template_id,
            payload: serde_json::to_vec(&self.payload)
                .map_err(|error| LeagueError::Invalid(error.to_string()))?,
            status: GuildLeagueRewardStatus::Pending,
            attempts: 0,
            last_error: None,
            delivered_at: None,
            mail_id: None,
        })
    }
}

pub trait RewardExecutor {
    fn execute<'a>(
        &'a self,
        obligation: &'a GuildLeagueRewardRow,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>>;
}

/// Concrete adapter over the existing award resolver and idempotent template
/// mail service. Reward content remains caller/configuration supplied.
pub struct MailRewardExecutor {
    pub mail: MailService,
    pub data: Arc<GameData>,
}

impl MailRewardExecutor {
    fn source_key(row: &GuildLeagueRewardRow) -> String {
        let material = format!("guild-league:{}:{}", row.tournament_index, row.source_key);
        format!(
            "guild-league:{}",
            hex::encode(sha2::Sha256::digest(material))
        )
    }
}

impl RewardExecutor for MailRewardExecutor {
    fn execute<'a>(
        &'a self,
        obligation: &'a GuildLeagueRewardRow,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        Box::pin(async move {
            let payload: RewardPayload = serde_json::from_slice(&obligation.payload)
                .map_err(|error| format!("invalid league reward payload: {error}"))?;
            let plan = crate::awards::resolve(
                self.data.as_ref(),
                obligation.award_group,
                payload.level,
                payload.career,
                payload.open_day,
                &mut thread_rng(),
            )
            .map_err(|_| "league award resolution failed".to_string())?;
            let attachments = mail_attachments(&plan).map_err(|error| error.to_string())?;
            let content_params = payload
                .content_params
                .into_iter()
                .map(|param| match param {
                    RewardContentParam::Text(text) => MailContentParam::Text(text),
                    RewardContentParam::Number(number) => MailContentParam::Number(number),
                })
                .collect();
            self.mail
                .deliver_template_mail_with_source_key(
                    obligation.recipient_role_id,
                    obligation.mail_template_id as i32,
                    content_params,
                    attachments,
                    Self::source_key(obligation),
                )
                .await
        })
    }
}

/// Converts the existing `awards::Plan` into mail attachments using the same
/// safe subset as other server reward paths: unbound ordinary items/currency and
/// Base EXP only. Job EXP and guild-resource entries fail closed.
pub fn mail_attachments(plan: &crate::awards::Plan) -> Result<Vec<MailAttachment>, LeagueError> {
    let mut attachments = Vec::new();
    for grant in &plan.grants {
        if grant.bind != 0
            || grant.entry == 101
            || (104..=107).contains(&grant.entry)
            || grant.entry <= 0
            || grant.count <= 0
            || grant.count > i64::from(i32::MAX)
        {
            return Err(LeagueError::Invalid(
                "league reward contains an unsupported grant".into(),
            ));
        }
        attachments.push(MailAttachment {
            entry: grant.entry,
            count: grant.count,
        });
    }
    Ok(attachments)
}

pub trait LeagueRepository {
    fn settle_match<'a>(
        &'a self,
        tournament_index: i64,
        round: i64,
        pair: &'a LeaguePair,
        finish: GuildLeagueMatchFinish,
        now: i64,
    ) -> Pin<Box<dyn Future<Output = Result<GuildLeagueSettlement, LeagueError>> + Send + 'a>>;

    fn settle_round<'a>(
        &'a self,
        tournament_index: i64,
        tier: i64,
        group_order: i64,
        round: i64,
        pairs: &'a [LeaguePair],
        now: i64,
    ) -> Pin<Box<dyn Future<Output = Result<GuildLeagueRoundSettlement, LeagueError>> + Send + 'a>>;

    fn enqueue_reward<'a>(
        &'a self,
        row: GuildLeagueRewardRow,
    ) -> Pin<Box<dyn Future<Output = Result<bool, LeagueError>> + Send + 'a>>;

    fn pending_rewards<'a>(
        &'a self,
        tournament_index: i64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<GuildLeagueRewardRow>, LeagueError>> + Send + 'a>>;

    fn record_reward_failure<'a>(
        &'a self,
        tournament_index: i64,
        source_key: &'a str,
        error: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<bool, LeagueError>> + Send + 'a>>;

    fn mark_reward_delivered<'a>(
        &'a self,
        tournament_index: i64,
        source_key: &'a str,
        mail_id: &'a str,
        now: i64,
    ) -> Pin<Box<dyn Future<Output = Result<bool, LeagueError>> + Send + 'a>>;
}

impl LeagueRepository for GuildLeagueStore {
    fn settle_match<'a>(
        &'a self,
        tournament_index: i64,
        round: i64,
        pair: &'a LeaguePair,
        finish: GuildLeagueMatchFinish,
        now: i64,
    ) -> Pin<Box<dyn Future<Output = Result<GuildLeagueSettlement, LeagueError>> + Send + 'a>> {
        Box::pin(async move {
            self.settle_scored_match(
                tournament_index,
                round,
                pair.pair_order,
                pair.blue_guild_id,
                pair.red_guild_id,
                finish,
                now,
            )
            .await
            .map_err(LeagueError::from)
        })
    }

    fn settle_round<'a>(
        &'a self,
        tournament_index: i64,
        tier: i64,
        group_order: i64,
        round: i64,
        pairs: &'a [LeaguePair],
        now: i64,
    ) -> Pin<Box<dyn Future<Output = Result<GuildLeagueRoundSettlement, LeagueError>> + Send + 'a>>
    {
        Box::pin(async move {
            let pairs = pairs
                .iter()
                .map(|pair| (pair.pair_order, pair.blue_guild_id, pair.red_guild_id))
                .collect();
            self.settle_round(tournament_index, tier, group_order, round, pairs, now)
                .await
                .map_err(LeagueError::from)
        })
    }

    fn enqueue_reward<'a>(
        &'a self,
        row: GuildLeagueRewardRow,
    ) -> Pin<Box<dyn Future<Output = Result<bool, LeagueError>> + Send + 'a>> {
        Box::pin(async move { self.enqueue_reward(row).await.map_err(LeagueError::from) })
    }

    fn pending_rewards<'a>(
        &'a self,
        tournament_index: i64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<GuildLeagueRewardRow>, LeagueError>> + Send + 'a>>
    {
        Box::pin(async move {
            self.pending_rewards(tournament_index)
                .await
                .map_err(LeagueError::from)
        })
    }

    fn record_reward_failure<'a>(
        &'a self,
        tournament_index: i64,
        source_key: &'a str,
        error: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<bool, LeagueError>> + Send + 'a>> {
        Box::pin(async move {
            self.record_reward_failure(tournament_index, source_key, error)
                .await
                .map_err(LeagueError::from)
        })
    }

    fn mark_reward_delivered<'a>(
        &'a self,
        tournament_index: i64,
        source_key: &'a str,
        mail_id: &'a str,
        now: i64,
    ) -> Pin<Box<dyn Future<Output = Result<bool, LeagueError>> + Send + 'a>> {
        Box::pin(async move {
            self.mark_reward_delivered(tournament_index, source_key, mail_id, now)
                .await
                .map_err(LeagueError::from)
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RewardDeliveryReport {
    pub delivered: usize,
    pub failed: usize,
}

pub(crate) async fn deliver_pending_rewards<R: LeagueRepository, E: RewardExecutor>(
    repository: &R,
    executor: &E,
    tournament_index: i64,
    now: i64,
) -> Result<RewardDeliveryReport, LeagueError> {
    let mut report = RewardDeliveryReport {
        delivered: 0,
        failed: 0,
    };
    for row in repository.pending_rewards(tournament_index).await? {
        match executor.execute(&row).await {
            Ok(mail_id) => {
                repository
                    .mark_reward_delivered(tournament_index, &row.source_key, &mail_id, now)
                    .await?;
                report.delivered += 1;
            }
            Err(error) => {
                repository
                    .record_reward_failure(tournament_index, &row.source_key, &error)
                    .await?;
                report.failed += 1;
            }
        }
    }
    Ok(report)
}

/// Persists match results and reward obligations, delivers pending rewards, and
/// only then settles the round. A callback failure leaves the round unsettled
/// and the obligation pending for an idempotent retry.
#[allow(clippy::too_many_arguments)]
pub async fn settle_round_with_rewards<R: LeagueRepository, E: RewardExecutor>(
    repository: &R,
    executor: &E,
    tournament_index: i64,
    tier: i64,
    group_order: i64,
    round: i64,
    pairs: Vec<LeaguePair>,
    finishes: HashMap<i64, GuildLeagueMatchFinish>,
    obligations: Vec<RewardObligationInput>,
    now: i64,
) -> Result<GuildLeagueRoundSettlement, LeagueError> {
    if pairs.is_empty() || finishes.len() != pairs.len() {
        return Err(LeagueError::Invalid(
            "every pair must have exactly one finish".into(),
        ));
    }
    let mut finishes = finishes;
    for pair in &pairs {
        if pair.pair_order <= 0 || pair.blue_guild_id <= 0 || pair.red_guild_id <= 0 {
            return Err(LeagueError::Invalid("invalid bracket pair".into()));
        }
        let finish = finishes
            .remove(&pair.pair_order)
            .ok_or(LeagueError::MissingResult(pair.pair_order))?;
        repository
            .settle_match(tournament_index, round, pair, finish, now)
            .await?;
    }
    if !finishes.is_empty() {
        return Err(LeagueError::Invalid(
            "finish map contains pairs outside the round".into(),
        ));
    }
    for obligation in obligations {
        if obligation.tournament_index != tournament_index {
            return Err(LeagueError::Invalid(
                "reward obligation belongs to another tournament".into(),
            ));
        }
        repository.enqueue_reward(obligation.to_row()?).await?;
    }
    let report = deliver_pending_rewards(repository, executor, tournament_index, now).await?;
    if report.failed != 0 {
        return Err(LeagueError::RewardDeliveryFailed(format!(
            "{} obligation(s) remain pending",
            report.failed
        )));
    }
    repository
        .settle_round(tournament_index, tier, group_order, round, &pairs, now)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn pair(order: i64, blue: i64, red: i64) -> LeaguePair {
        LeaguePair {
            pair_order: order,
            blue_guild_id: blue,
            red_guild_id: red,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn resolved(
        tournament: i64,
        round: i64,
        pair_order: i64,
        blue: i64,
        red: i64,
        blue_score: i64,
        red_score: i64,
        ended: i64,
    ) -> GuildLeagueResolvedMatch {
        resolve_league_match(
            tournament,
            round,
            pair_order,
            blue,
            red,
            GuildLeagueMatchFinish::Scored {
                blue_score,
                red_score,
            },
            ended,
        )
        .unwrap()
    }

    #[test]
    fn score_resolution_and_history_cover_wins_draw_and_timeout() {
        let blue = resolved(1, 1, 1, 10, 20, 5, 3, 100);
        let red = resolved(1, 1, 2, 30, 40, 1, 4, 101);
        let draw = resolved(1, 1, 3, 50, 60, 2, 2, 102);
        let timeout =
            resolve_league_match(1, 1, 4, 70, 80, GuildLeagueMatchFinish::Timeout, 103).unwrap();
        assert_eq!(blue.outcome, GuildLeagueMatchOutcome::Blue);
        assert_eq!(red.outcome, GuildLeagueMatchOutcome::Red);
        assert_eq!(draw.outcome, GuildLeagueMatchOutcome::Draw);
        assert_eq!(timeout.outcome, GuildLeagueMatchOutcome::Blue);
        assert_eq!((timeout.blue_score, timeout.red_score), (0, 0));

        let history = history_projection(&GuildLeagueMatchResultRow::from(draw));
        assert_eq!(history.result_id, "1:1:3");
        assert_eq!(history.ended_ms, 102_000);
        assert!(history.protocol_result().is_err());
        let red_history = history_projection(&GuildLeagueMatchResultRow::from(red));
        assert_eq!(red_history.protocol_result().unwrap(), 1);
        assert_eq!(red_history.blue_guild_id, 30);
        assert_eq!(red_history.red_guild_id, 40);
    }

    #[test]
    fn score_resolution_rejects_negative_and_preserves_large_boundaries() {
        let maximum = resolve_league_match(
            1,
            1,
            1,
            10,
            20,
            GuildLeagueMatchFinish::Scored {
                blue_score: i64::MAX,
                red_score: i64::MAX - 1,
            },
            100,
        )
        .unwrap();
        assert_eq!(maximum.outcome, GuildLeagueMatchOutcome::Blue);
        assert_eq!(maximum.blue_score, i64::MAX);
        assert!(resolve_league_match(
            1,
            1,
            2,
            10,
            20,
            GuildLeagueMatchFinish::Scored {
                blue_score: -1,
                red_score: 0,
            },
            100,
        )
        .is_err());
    }

    #[test]
    fn bracket_advancement_uses_existing_schedule_and_rejects_draw() {
        let source = vec![pair(1, 1, 2), pair(2, 3, 4), pair(3, 5, 6), pair(4, 7, 8)];
        let results = source
            .iter()
            .map(|pair| {
                (
                    pair.pair_order,
                    resolved(
                        1,
                        1,
                        pair.pair_order,
                        pair.blue_guild_id,
                        pair.red_guild_id,
                        1,
                        0,
                        100,
                    ),
                )
            })
            .collect();
        assert_eq!(
            advance_bracket(&source, &results, false).unwrap(),
            vec![pair(1, 1, 5), pair(2, 2, 6), pair(3, 3, 7), pair(4, 4, 8),]
        );
        let mut drawn = results;
        drawn.insert(2, resolved(1, 1, 2, 3, 4, 1, 1, 100));
        assert_eq!(
            advance_bracket(&source, &drawn, false),
            Err(LeagueError::DrawBlocksBracket(2))
        );
    }

    #[test]
    fn ranking_projection_uses_explicit_points_and_tiebreaks() {
        let entries = (1..=4)
            .map(|guild| GuildLeagueEntryRow {
                tournament_index: 1,
                guild_id: guild,
                strength: 100,
                rank: guild,
            })
            .collect::<Vec<_>>();
        let results = vec![
            resolved(1, 1, 1, 1, 2, 3, 1, 100).into(),
            resolved(1, 1, 2, 3, 4, 0, 2, 100).into(),
            resolved(1, 2, 1, 1, 3, 1, 1, 101).into(),
        ];
        let policy = RankingPolicy {
            points: RankingPoints {
                win: 3,
                draw: 1,
                loss: 0,
            },
            tie_breaks: vec![
                TieBreak::Wins,
                TieBreak::ScoreDifference,
                TieBreak::SeedRank,
            ],
        };
        let standings = project_standings(&entries, &results, &policy).unwrap();
        assert_eq!(
            standings
                .iter()
                .map(|row| (row.guild_id, row.rank_points, row.rank))
                .collect::<Vec<_>>(),
            vec![(1, 4, 1), (4, 3, 2), (3, 1, 3), (2, 0, 4)]
        );
        assert_eq!(standings[0].draws, 1);
        assert_eq!(standings[1].wins, 1);
    }

    #[test]
    fn award_plans_use_the_safe_mail_subset() {
        let plan = crate::awards::Plan {
            grants: vec![
                crate::awards::Grant {
                    entry: 100,
                    count: 10,
                    bind: 0,
                },
                crate::awards::Grant {
                    entry: 501,
                    count: 2,
                    bind: 0,
                },
            ],
        };
        assert_eq!(
            mail_attachments(&plan).unwrap(),
            vec![
                MailAttachment {
                    entry: 100,
                    count: 10,
                },
                MailAttachment {
                    entry: 501,
                    count: 2,
                },
            ]
        );
        let unsafe_plan = crate::awards::Plan {
            grants: vec![crate::awards::Grant {
                entry: 104,
                count: 1,
                bind: 0,
            }],
        };
        assert!(mail_attachments(&unsafe_plan).is_err());
    }

    #[derive(Default)]
    struct MemoryRepository {
        results: Mutex<HashMap<(i64, i64, i64), GuildLeagueResolvedMatch>>,
        rounds: Mutex<HashMap<(i64, i64, i64, i64), GuildLeagueRoundStatus>>,
        rewards: Mutex<BTreeMap<(i64, String), GuildLeagueRewardRow>>,
    }

    impl LeagueRepository for MemoryRepository {
        fn settle_match<'a>(
            &'a self,
            tournament_index: i64,
            round: i64,
            pair: &'a LeaguePair,
            finish: GuildLeagueMatchFinish,
            now: i64,
        ) -> Pin<Box<dyn Future<Output = Result<GuildLeagueSettlement, LeagueError>> + Send + 'a>>
        {
            Box::pin(async move {
                let resolved = resolve_league_match(
                    tournament_index,
                    round,
                    pair.pair_order,
                    pair.blue_guild_id,
                    pair.red_guild_id,
                    finish,
                    now,
                )
                .map_err(LeagueError::from)?;
                let mut results = self.results.lock().unwrap();
                let key = (tournament_index, round, pair.pair_order);
                if let Some(existing) = results.get(&key) {
                    return if existing.tournament_index == resolved.tournament_index
                        && existing.round == resolved.round
                        && existing.pair_order == resolved.pair_order
                        && existing.blue_guild_id == resolved.blue_guild_id
                        && existing.red_guild_id == resolved.red_guild_id
                        && existing.blue_score == resolved.blue_score
                        && existing.red_score == resolved.red_score
                        && existing.outcome == resolved.outcome
                    {
                        Ok(GuildLeagueSettlement::Replay)
                    } else {
                        Err(LeagueError::Invalid("conflicting result".into()))
                    };
                }
                results.insert(key, resolved);
                Ok(GuildLeagueSettlement::Committed)
            })
        }

        fn settle_round<'a>(
            &'a self,
            tournament_index: i64,
            tier: i64,
            group_order: i64,
            round: i64,
            pairs: &'a [LeaguePair],
            _now: i64,
        ) -> Pin<
            Box<dyn Future<Output = Result<GuildLeagueRoundSettlement, LeagueError>> + Send + 'a>,
        > {
            Box::pin(async move {
                let key = (tournament_index, tier, group_order, round);
                let mut rounds = self.rounds.lock().unwrap();
                if let Some(status) = rounds.get(&key) {
                    return Ok(match status {
                        GuildLeagueRoundStatus::Settled => GuildLeagueRoundSettlement::Replay,
                        GuildLeagueRoundStatus::BlockedDraw => {
                            GuildLeagueRoundSettlement::BlockedDraw
                        }
                    });
                }
                let results = self.results.lock().unwrap();
                let mut blocked = false;
                for pair in pairs {
                    let result = results
                        .get(&(tournament_index, round, pair.pair_order))
                        .ok_or(LeagueError::MissingResult(pair.pair_order))?;
                    if result.blue_guild_id != pair.blue_guild_id
                        || result.red_guild_id != pair.red_guild_id
                    {
                        return Err(LeagueError::Invalid("pair/result mismatch".into()));
                    }
                    blocked |= result.outcome == GuildLeagueMatchOutcome::Draw;
                }
                let status = if blocked {
                    GuildLeagueRoundStatus::BlockedDraw
                } else {
                    GuildLeagueRoundStatus::Settled
                };
                rounds.insert(key, status);
                Ok(if blocked {
                    GuildLeagueRoundSettlement::BlockedDraw
                } else {
                    GuildLeagueRoundSettlement::Committed
                })
            })
        }

        fn enqueue_reward<'a>(
            &'a self,
            row: GuildLeagueRewardRow,
        ) -> Pin<Box<dyn Future<Output = Result<bool, LeagueError>> + Send + 'a>> {
            Box::pin(async move {
                let mut rewards = self.rewards.lock().unwrap();
                let key = (row.tournament_index, row.source_key.clone());
                if let Some(existing) = rewards.get(&key) {
                    return Ok(existing == &row);
                }
                rewards.insert(key, row);
                Ok(true)
            })
        }

        fn pending_rewards<'a>(
            &'a self,
            tournament_index: i64,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<GuildLeagueRewardRow>, LeagueError>> + Send + 'a>>
        {
            Box::pin(async move {
                Ok(self
                    .rewards
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|((tournament, _), _)| *tournament == tournament_index)
                    .filter(|(_, row)| row.status == GuildLeagueRewardStatus::Pending)
                    .map(|(_, row)| row.clone())
                    .collect())
            })
        }

        fn record_reward_failure<'a>(
            &'a self,
            tournament_index: i64,
            source_key: &'a str,
            error: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<bool, LeagueError>> + Send + 'a>> {
            Box::pin(async move {
                let mut rewards = self.rewards.lock().unwrap();
                let Some(row) = rewards.get_mut(&(tournament_index, source_key.to_owned())) else {
                    return Ok(false);
                };
                row.attempts += 1;
                row.last_error = Some(error.to_owned());
                Ok(true)
            })
        }

        fn mark_reward_delivered<'a>(
            &'a self,
            tournament_index: i64,
            source_key: &'a str,
            mail_id: &'a str,
            now: i64,
        ) -> Pin<Box<dyn Future<Output = Result<bool, LeagueError>> + Send + 'a>> {
            Box::pin(async move {
                let mut rewards = self.rewards.lock().unwrap();
                let Some(row) = rewards.get_mut(&(tournament_index, source_key.to_owned())) else {
                    return Err(LeagueError::Invalid("reward not found".into()));
                };
                if row.status == GuildLeagueRewardStatus::Delivered {
                    return Ok(row.mail_id.as_deref() == Some(mail_id));
                }
                row.status = GuildLeagueRewardStatus::Delivered;
                row.delivered_at = Some(now);
                row.mail_id = Some(mail_id.to_owned());
                row.last_error = None;
                Ok(true)
            })
        }
    }

    struct FlakyExecutor {
        failures_before_success: Mutex<usize>,
        calls: Mutex<usize>,
    }

    impl RewardExecutor for FlakyExecutor {
        fn execute<'a>(
            &'a self,
            obligation: &'a GuildLeagueRewardRow,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
            Box::pin(async move {
                *self.calls.lock().unwrap() += 1;
                let mut failures = self.failures_before_success.lock().unwrap();
                if *failures > 0 {
                    *failures -= 1;
                    return Err("mail callback failed".into());
                }
                Ok(format!("mail-{}", obligation.source_key))
            })
        }
    }

    fn obligation() -> RewardObligationInput {
        RewardObligationInput {
            tournament_index: 1,
            source_key: "round-1-pair-1".into(),
            recipient_role_id: 100,
            award_group: 9001,
            mail_template_id: 1001,
            payload: RewardPayload {
                level: 30,
                career: 1,
                open_day: 1,
                content_params: vec![RewardContentParam::Number(1)],
            },
        }
    }

    #[tokio::test]
    async fn drawn_round_is_blocked_and_repeated_settlement_is_idempotent() {
        let repository = MemoryRepository::default();
        let executor = FlakyExecutor {
            failures_before_success: Mutex::new(0),
            calls: Mutex::new(0),
        };
        let pairs = vec![pair(1, 1, 2)];
        let finishes = HashMap::from([(
            1,
            GuildLeagueMatchFinish::Scored {
                blue_score: 2,
                red_score: 2,
            },
        )]);
        let first = settle_round_with_rewards(
            &repository,
            &executor,
            1,
            1,
            1,
            1,
            pairs.clone(),
            finishes.clone(),
            Vec::new(),
            100,
        )
        .await
        .unwrap();
        assert_eq!(first, GuildLeagueRoundSettlement::BlockedDraw);
        let second = settle_round_with_rewards(
            &repository,
            &executor,
            1,
            1,
            1,
            1,
            pairs,
            finishes,
            Vec::new(),
            101,
        )
        .await
        .unwrap();
        assert_eq!(second, GuildLeagueRoundSettlement::BlockedDraw);
        assert_eq!(repository.results.lock().unwrap().len(), 1);
        assert_eq!(*executor.calls.lock().unwrap(), 0);
        assert!(repository
            .rounds
            .lock()
            .unwrap()
            .values()
            .all(|status| *status == GuildLeagueRoundStatus::BlockedDraw));
    }

    #[tokio::test]
    async fn round_settlement_retries_failed_reward_callback_without_duplicate_effects() {
        let repository = MemoryRepository::default();
        let executor = FlakyExecutor {
            failures_before_success: Mutex::new(1),
            calls: Mutex::new(0),
        };
        let pairs = vec![pair(1, 1, 2)];
        let finishes = HashMap::from([(
            1,
            GuildLeagueMatchFinish::Scored {
                blue_score: 2,
                red_score: 1,
            },
        )]);
        let first = settle_round_with_rewards(
            &repository,
            &executor,
            1,
            1,
            1,
            1,
            pairs.clone(),
            finishes.clone(),
            vec![obligation()],
            100,
        )
        .await;
        assert!(matches!(first, Err(LeagueError::RewardDeliveryFailed(_))));
        assert!(repository.rounds.lock().unwrap().is_empty());
        let pending = repository.pending_rewards(1).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].attempts, 1);

        let second = settle_round_with_rewards(
            &repository,
            &executor,
            1,
            1,
            1,
            1,
            pairs.clone(),
            finishes.clone(),
            vec![obligation()],
            101,
        )
        .await
        .unwrap();
        assert_eq!(second, GuildLeagueRoundSettlement::Committed);
        assert!(repository.pending_rewards(1).await.unwrap().is_empty());
        assert_eq!(
            repository
                .rewards
                .lock()
                .unwrap()
                .get(&(1, "round-1-pair-1".into()))
                .unwrap()
                .status,
            GuildLeagueRewardStatus::Delivered
        );

        let third = settle_round_with_rewards(
            &repository,
            &executor,
            1,
            1,
            1,
            1,
            pairs,
            finishes,
            vec![obligation()],
            102,
        )
        .await
        .unwrap();
        assert_eq!(third, GuildLeagueRoundSettlement::Replay);
        assert_eq!(*executor.calls.lock().unwrap(), 2);
        assert_eq!(repository.results.lock().unwrap().len(), 1);
    }
}
