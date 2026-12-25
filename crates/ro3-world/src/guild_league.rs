//! Guild league calendar and read-only panel projections.
//!
//! The first slice implements the steady two-week tournament calendar and the
//! 30410/30411/30412 queries. Registration, brackets and matches remain open.

use prost::Message;
use ro3_data::{int, GameData};
use ro3_db::league::{
    GuildLeagueMatchFinish, GuildLeagueMatchOutcome, GuildLeagueMatchResultRow,
    GuildLeagueResolvedMatch, GuildLeagueRoundSettlement, GuildLeagueSettlement, GuildLeagueStore,
};
use ro3_proto::romsg::{
    GetGuildLeagueGroupInfoReq, GetGuildLeagueGroupInfoRsp, GetGuildLeagueInfoReq,
    GetGuildLeagueInfoRsp, GetGuildLeagueMgrDataReq, GetGuildLeagueMgrDataRsp,
    GuildLeagueGuildDungeonData, GuildLeagueInfo, GuildLeagueStatus, LeagueActivityInfo,
};

use crate::league::{
    advance_bracket, history_projection, LeaguePair, MailRewardExecutor, RewardDeliveryReport,
    RewardObligationInput,
};
use crate::{msg_id, LoopState, ERROR_PARAMETER};

#[derive(Clone, Debug)]
pub(crate) struct LeagueInstance {
    pub round: i32,
    pub pair: i64,
    pub blue: i64,
    pub red: i64,
    pub end_time: i64,
    pub settled: bool,
    pub personal_scores: std::collections::HashMap<i64, i64>,
    pub player_guilds: std::collections::HashMap<i64, i64>,
}

fn instance_finish(instance: &LeagueInstance) -> GuildLeagueMatchFinish {
    let score = |guild| {
        instance
            .personal_scores
            .iter()
            .filter(|(role, _)| instance.player_guilds.get(role) == Some(guild))
            .map(|(_, score)| *score)
            .sum::<i64>()
            / 10
    };
    let blue_score = score(&instance.blue);
    let red_score = score(&instance.red);
    if blue_score == 0 && red_score == 0 {
        GuildLeagueMatchFinish::Timeout
    } else {
        GuildLeagueMatchFinish::Scored {
            blue_score,
            red_score,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct LeagueMatchSettlementInput {
    pub tournament_index: i64,
    pub tier: i64,
    pub group_order: i64,
    pub round: i64,
    pub pair: LeaguePair,
    pub finish: GuildLeagueMatchFinish,
    pub reward_obligations: Vec<RewardObligationInput>,
    pub participants: Vec<ro3_db::dungeon_auction::GuildLeagueParticipantInput>,
    pub ended_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LeagueMatchSettlementReport {
    pub match_settlement: GuildLeagueSettlement,
    pub round_settlement: GuildLeagueRoundSettlement,
    pub rewards: RewardDeliveryReport,
    pub next_pairs: Vec<LeaguePair>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Window {
    pub start: i64,
    pub end: i64,
}

impl Window {
    fn contains(self, now: i64) -> bool {
        self.start <= now && now < self.end
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Tournament {
    pub index: i32,
    pub init: i64,
    pub preliminary: Window,
    pub semifinal: Window,
    pub final_window: Window,
}

fn setting(data: &GameData, key: &str, fallback: i64) -> i64 {
    data.table("GuildSettingConfig")
        .get(key)
        .map(|row| row.get("_kValue").unwrap_or(row))
        .and_then(ro3_data::int_value)
        .unwrap_or(fallback)
}

fn activity_window(data: &GameData, activity: i64, day: i64) -> Option<Window> {
    let row = data.row("DailyActivityConfig", activity)?;
    let weekday = row.get("_kDay")?.as_array()?.first()?.as_i64()?;
    let times = row.get("_kTime")?.as_array()?;
    if times.len() < 2 {
        return None;
    }
    let start = times[0].as_i64()?;
    let end = times[1].as_i64()?;
    let start = day + (weekday - 1) * 86_400 + (start / 100) * 3600 + (start % 100) * 60;
    let mut end = day + (weekday - 1) * 86_400 + (end / 100) * 3600 + (end % 100) * 60;
    if end <= start {
        end += 86_400;
    }
    Some(Window { start, end })
}

fn tournaments(data: &GameData, server_start: i64, offset: i64, now: i64) -> Vec<Tournament> {
    let registration = setting(data, "GuildLeagueActivityID0", 129);
    let rounds = [
        setting(data, "GuildLeagueActivityID1", 109),
        setting(data, "GuildLeagueActivityID2", 110),
        setting(data, "GuildLeagueActivityID3", 111),
    ];
    let opened_day = (server_start + offset).div_euclid(86_400);
    let weeks = data
        .table("DailyActivityCustomConfig")
        .values()
        .map(|row| int(row, "_iOpenedWeek"))
        .max()
        .unwrap_or(0)
        .clamp(0, 52);
    let anchor = opened_day + weeks * 7;
    let cycle = ((now + offset).div_euclid(86_400) - anchor).div_euclid(14);
    let mut result = Vec::new();
    for k in (cycle - 1)..=(cycle + 1) {
        let start = (anchor + k * 14) * 86_400 - offset;
        let Some(init) = activity_window(data, registration, start) else {
            continue;
        };
        let Some(preliminary) = activity_window(data, rounds[0], start) else {
            continue;
        };
        let Some(semifinal) = activity_window(data, rounds[1], start) else {
            continue;
        };
        let Some(final_window) = activity_window(data, rounds[2], start) else {
            continue;
        };
        result.push(Tournament {
            index: (k + 1).clamp(0, i32::MAX as i64) as i32,
            init: init.start,
            preliminary,
            semifinal,
            final_window,
        });
    }
    result
}

fn draw_pairs(mut guilds: Vec<i64>) -> [(i64, i64); 4] {
    use rand::seq::SliceRandom;
    guilds.shuffle(&mut rand::thread_rng());
    let mut pairs = [(0, 0); 4];
    for (index, pair) in pairs.iter_mut().enumerate() {
        *pair = (
            guilds.get(index).copied().unwrap_or(0),
            guilds.get(index + 4).copied().unwrap_or(0),
        );
    }
    pairs
}

fn build_pairs(
    data: &GameData,
    entries: &[ro3_db::GuildLeagueEntryRow],
) -> Vec<(i64, i64, i64, i64, i64)> {
    let mut tiers = data
        .table("GuildLeagueRankConfig")
        .values()
        .map(|row| (int(row, "_iRank"), int(row, "_iGroupNum").max(1)))
        .collect::<Vec<_>>();
    tiers.sort_by_key(|(tier, _)| *tier);
    let mut remaining = entries.to_vec();
    let mut pairs = Vec::new();
    for (tier, group_limit) in tiers {
        if remaining.is_empty() {
            break;
        }
        let capacity = group_limit * 8;
        let take = remaining.len().min(capacity as usize);
        let members = remaining.drain(..take).collect::<Vec<_>>();
        let group_count = group_limit.min(members.len().div_ceil(8) as i64).max(1);
        for group_index in 0..group_count {
            let dealt = members
                .iter()
                .enumerate()
                .filter(|(index, _)| *index as i64 % group_count == group_index)
                .map(|(_, entry)| entry)
                .collect::<Vec<_>>();
            let drawn = draw_pairs(dealt.into_iter().map(|entry| entry.guild_id).collect());
            for (pair_index, (blue, red)) in drawn.into_iter().enumerate() {
                if blue > 0 && red > 0 {
                    pairs.push((tier, group_index + 1, pair_index as i64 + 1, blue, red));
                }
            }
        }
    }
    pairs
}

pub(crate) fn current_tournament(
    data: &GameData,
    server_start: i64,
    offset: i64,
    now: i64,
) -> Option<Tournament> {
    tournaments(data, server_start, offset, now)
        .into_iter()
        .rev()
        .find(|tournament| tournament.init <= now)
}

fn open_round(tournament: Tournament, now: i64) -> i32 {
    if tournament.preliminary.contains(now) {
        1
    } else if tournament.semifinal.contains(now) {
        2
    } else if tournament.final_window.contains(now) {
        3
    } else {
        0
    }
}

fn round_window(tournament: Tournament, round: i32) -> Window {
    match round {
        2 => tournament.semifinal,
        3 => tournament.final_window,
        _ => tournament.preliminary,
    }
}

fn league_scene(data: &GameData, index: usize, fallback: i64) -> i64 {
    data.table("GuildSettingConfig")
        .get("GuildLeagueSceneID")
        .and_then(|row| row.get("_kValue"))
        .and_then(serde_json::Value::as_array)
        .and_then(|scenes| scenes.get(index))
        .and_then(serde_json::Value::as_i64)
        .filter(|scene| *scene > 0)
        .unwrap_or(fallback)
}

pub fn activity_info(
    data: &GameData,
    server_start: i64,
    offset: i64,
    now: i64,
) -> LeagueActivityInfo {
    let all = tournaments(data, server_start, offset, now);
    let current = all
        .iter()
        .rev()
        .find(|tournament| tournament.init <= now)
        .copied();
    let next = all
        .iter()
        .find(|tournament| tournament.init > now)
        .or_else(|| all.last())
        .copied();
    let Some(next) = next else {
        return LeagueActivityInfo {
            e_status: GuildLeagueStatus::NotOpen as i32,
            ..Default::default()
        };
    };
    let mut info = LeagueActivityInfo {
        next_preliminary_time: next.preliminary.start,
        preliminary_time: next.preliminary.start,
        preliminary_end_time: next.preliminary.end,
        semi_final_time: next.semifinal.start,
        semi_final_end_time: next.semifinal.end,
        final_time: next.final_window.start,
        final_end_time: next.final_window.end,
        e_status: GuildLeagueStatus::NotOpen as i32,
        start_time: next.preliminary.start,
        end_time: next.preliminary.end,
        ..Default::default()
    };
    let Some(current) = current else {
        return info;
    };
    info.index = current.index;
    info.init_time = current.init;
    info.preliminary_time = current.preliminary.start;
    info.preliminary_end_time = current.preliminary.end;
    info.semi_final_time = current.semifinal.start;
    info.semi_final_end_time = current.semifinal.end;
    info.final_time = current.final_window.start;
    info.final_end_time = current.final_window.end;
    let (status, window) = if now < current.preliminary.start {
        (GuildLeagueStatus::Init, current.preliminary)
    } else if current.preliminary.contains(now) {
        (GuildLeagueStatus::FightOne, current.preliminary)
    } else if now < current.semifinal.end {
        (GuildLeagueStatus::FightTwo, current.semifinal)
    } else if now < current.final_window.end {
        (GuildLeagueStatus::FightThree, current.final_window)
    } else {
        (GuildLeagueStatus::Reward, next.preliminary)
    };
    info.e_status = status as i32;
    info.start_time = window.start;
    info.end_time = window.end;
    info.open = window.contains(now);
    info
}

fn resolved_from_result(result: &GuildLeagueMatchResultRow) -> GuildLeagueResolvedMatch {
    GuildLeagueResolvedMatch {
        tournament_index: result.tournament_index,
        round: result.round,
        pair_order: result.pair_order,
        blue_guild_id: result.blue_guild_id,
        red_guild_id: result.red_guild_id,
        blue_score: result.blue_score,
        red_score: result.red_score,
        outcome: result.outcome,
        ended: result.ended,
    }
}

fn resolved_from_legacy_outcome(
    outcome: &ro3_db::GuildLeagueOutcomeRow,
    blue_guild_id: i64,
    red_guild_id: i64,
) -> Option<GuildLeagueResolvedMatch> {
    let match_outcome = if outcome.winner_guild_id == blue_guild_id
        && outcome.loser_guild_id == red_guild_id
    {
        GuildLeagueMatchOutcome::Blue
    } else if outcome.winner_guild_id == red_guild_id && outcome.loser_guild_id == blue_guild_id {
        GuildLeagueMatchOutcome::Red
    } else {
        return None;
    };
    Some(GuildLeagueResolvedMatch {
        tournament_index: outcome.tournament_index,
        round: outcome.round,
        pair_order: outcome.pair_order,
        blue_guild_id,
        red_guild_id,
        blue_score: 0,
        red_score: 0,
        outcome: match_outcome,
        ended: outcome.ended,
    })
}

async fn league_pairs_from_store(
    store: &GuildLeagueStore,
    tournament_index: i64,
    round: i32,
    tier: i64,
    group_order: i64,
) -> Vec<(i64, i64, i64)> {
    let stored = store.pairs(tournament_index).await.unwrap_or_default();
    let mut source = stored
        .iter()
        .filter(|pair| pair.tier == tier && pair.group_order == group_order)
        .map(|pair| (pair.pair_order, pair.blue_guild_id, pair.red_guild_id))
        .collect::<Vec<_>>();
    if round <= 1 {
        return source;
    }
    let results = store
        .match_results(tournament_index)
        .await
        .unwrap_or_default();
    let outcomes = store.outcomes(tournament_index).await.unwrap_or_default();
    for previous_round in 1..round {
        if source.len() != 4 {
            return Vec::new();
        }
        let mut resolved = results
            .iter()
            .filter(|result| result.round == i64::from(previous_round))
            .map(|result| (result.pair_order, resolved_from_result(result)))
            .collect::<std::collections::HashMap<_, _>>();
        for outcome in outcomes
            .iter()
            .filter(|outcome| outcome.round == i64::from(previous_round))
        {
            let Some((_, blue, red)) = source
                .iter()
                .find(|(pair_order, _, _)| *pair_order == outcome.pair_order)
            else {
                return Vec::new();
            };
            let Some(legacy) = resolved_from_legacy_outcome(outcome, *blue, *red) else {
                return Vec::new();
            };
            resolved.entry(outcome.pair_order).or_insert(legacy);
        }
        let pairs = source
            .iter()
            .map(|(pair_order, blue, red)| LeaguePair {
                pair_order: *pair_order,
                blue_guild_id: *blue,
                red_guild_id: *red,
            })
            .collect::<Vec<_>>();
        source = match advance_bracket(&pairs, &resolved, previous_round == 2) {
            Ok(pairs) => pairs
                .into_iter()
                .map(|pair| (pair.pair_order, pair.blue_guild_id, pair.red_guild_id))
                .collect(),
            Err(_) => return Vec::new(),
        };
    }
    source
}

/// New result rows retain their real blue/red orientation. Legacy outcome rows
/// only stored winner/loser, so their historical projection keeps the old
/// winner-in-blue representation and is added only when no new row exists.
async fn league_history_rows_from_store(
    store: &GuildLeagueStore,
    tournament_index: i64,
    guild_id: i64,
) -> Vec<GuildLeagueMatchResultRow> {
    let mut rows = store
        .history_for_guild(tournament_index, guild_id)
        .await
        .unwrap_or_default();
    let outcomes = store.outcomes(tournament_index).await.unwrap_or_default();
    for outcome in outcomes
        .into_iter()
        .filter(|outcome| outcome.winner_guild_id == guild_id || outcome.loser_guild_id == guild_id)
    {
        if rows
            .iter()
            .any(|row| row.round == outcome.round && row.pair_order == outcome.pair_order)
        {
            continue;
        }
        rows.push(GuildLeagueMatchResultRow {
            tournament_index: outcome.tournament_index,
            round: outcome.round,
            pair_order: outcome.pair_order,
            blue_guild_id: outcome.winner_guild_id,
            red_guild_id: outcome.loser_guild_id,
            blue_score: 0,
            red_score: 0,
            outcome: GuildLeagueMatchOutcome::Blue,
            ended: outcome.ended,
        });
    }
    rows.sort_by_key(|row| (row.ended, row.round, row.pair_order));
    rows
}

impl LoopState {
    async fn league_pairs_for_tournament(
        &self,
        tournament_index: i64,
        round: i32,
        tier: i64,
        group_order: i64,
    ) -> Vec<(i64, i64, i64)> {
        league_pairs_from_store(
            &self.guild_league_store,
            tournament_index,
            round,
            tier,
            group_order,
        )
        .await
    }

    async fn league_match_result(
        &self,
        tournament_index: i64,
        round: i64,
        pair_order: i64,
    ) -> Result<Option<GuildLeagueMatchResultRow>, String> {
        Ok(self
            .guild_league_store
            .match_results(tournament_index)
            .await
            .map_err(|error| error.to_string())?
            .into_iter()
            .find(|result| result.round == round && result.pair_order == pair_order))
    }

    async fn deliver_league_rewards(
        &self,
        tournament_index: i64,
        now: i64,
    ) -> Result<RewardDeliveryReport, String> {
        if let Some(mail) = self.config.mail.clone() {
            let executor = MailRewardExecutor {
                mail,
                data: self.world_data.data().clone(),
            };
            return crate::league::deliver_pending_rewards(
                &self.guild_league_store,
                &executor,
                tournament_index,
                now,
            )
            .await
            .map_err(|error| error.to_string());
        }
        let pending = self
            .guild_league_store
            .pending_rewards(tournament_index)
            .await
            .map_err(|error| error.to_string())?;
        for row in &pending {
            self.guild_league_store
                .record_reward_failure(
                    tournament_index,
                    &row.source_key,
                    "league reward mail service is not configured",
                )
                .await
                .map_err(|error| error.to_string())?;
        }
        if pending.is_empty() {
            Ok(RewardDeliveryReport::default())
        } else {
            Err(format!(
                "league reward delivery failed: {} obligation(s) remain pending",
                pending.len()
            ))
        }
    }

    async fn complete_league_match(
        &mut self,
        input: LeagueMatchSettlementInput,
        match_settlement: GuildLeagueSettlement,
        result: GuildLeagueMatchResultRow,
        round_pairs: Vec<LeaguePair>,
    ) -> Result<LeagueMatchSettlementReport, String> {
        for obligation in input.reward_obligations {
            if obligation.tournament_index != input.tournament_index {
                return Err("league reward obligation belongs to another tournament".into());
            }
            self.guild_league_store
                .enqueue_reward(obligation.to_row().map_err(|error| error.to_string())?)
                .await
                .map_err(|error| error.to_string())?;
        }
        let rewards = self
            .deliver_league_rewards(input.tournament_index, input.ended_at)
            .await?;
        if rewards.failed != 0 {
            return Err(format!(
                "league reward delivery failed: {} obligation(s) remain pending",
                rewards.failed
            ));
        }
        let round_settlement = self
            .guild_league_store
            .settle_round(
                input.tournament_index,
                input.tier,
                input.group_order,
                input.round,
                round_pairs
                    .iter()
                    .map(|pair| (pair.pair_order, pair.blue_guild_id, pair.red_guild_id))
                    .collect(),
                input.ended_at,
            )
            .await
            .map_err(|error| error.to_string())?;
        let next_pairs = if input.round < 3
            && matches!(
                round_settlement,
                GuildLeagueRoundSettlement::Committed | GuildLeagueRoundSettlement::Replay
            ) {
            self.league_pairs_for_tournament(
                input.tournament_index,
                input.round as i32 + 1,
                input.tier,
                input.group_order,
            )
            .await
            .into_iter()
            .map(|(pair_order, blue_guild_id, red_guild_id)| LeaguePair {
                pair_order,
                blue_guild_id,
                red_guild_id,
            })
            .collect()
        } else {
            Vec::new()
        };
        self.finalize_league_match_instances(
            input.tournament_index,
            input.round,
            input.pair.pair_order,
            &result,
        )
        .await;
        Ok(LeagueMatchSettlementReport {
            match_settlement,
            round_settlement,
            rewards,
            next_pairs,
        })
    }

    pub(crate) async fn settle_league_match(
        &mut self,
        input: LeagueMatchSettlementInput,
    ) -> Result<LeagueMatchSettlementReport, String> {
        if input.tournament_index <= 0
            || input.tier <= 0
            || input.group_order <= 0
            || !(1..=3).contains(&input.round)
            || input.ended_at < 0
            || input.pair.pair_order <= 0
            || input.pair.blue_guild_id <= 0
            || input.pair.red_guild_id <= 0
            || input.pair.blue_guild_id == input.pair.red_guild_id
        {
            return Err("invalid league match settlement input".into());
        }
        let round_pairs = self
            .league_pairs_for_tournament(
                input.tournament_index,
                input.round as i32,
                input.tier,
                input.group_order,
            )
            .await
            .into_iter()
            .map(|(pair_order, blue_guild_id, red_guild_id)| LeaguePair {
                pair_order,
                blue_guild_id,
                red_guild_id,
            })
            .collect::<Vec<_>>();
        if !round_pairs.iter().any(|pair| {
            pair.pair_order == input.pair.pair_order
                && pair.blue_guild_id == input.pair.blue_guild_id
                && pair.red_guild_id == input.pair.red_guild_id
        }) {
            return Err("league match is not part of the current bracket".into());
        }
        let match_settlement = self
            .guild_league_store
            .settle_scored_match_with_auction(
                input.tournament_index,
                input.round,
                input.pair.pair_order,
                input.pair.blue_guild_id,
                input.pair.red_guild_id,
                input.finish,
                input.tier,
                input.participants.clone(),
                input.ended_at,
            )
            .await
            .map_err(|error| error.to_string())?;
        let result = self
            .league_match_result(input.tournament_index, input.round, input.pair.pair_order)
            .await?
            .ok_or_else(|| "league match result disappeared after settlement".to_string())?;
        self.complete_league_match(input, match_settlement, result, round_pairs)
            .await
    }

    pub(crate) async fn league_pairs_for_round(
        &self,
        tournament: Tournament,
        round: i32,
        tier: i64,
        group_order: i64,
    ) -> Vec<(i64, i64, i64)> {
        self.league_pairs_for_tournament(tournament.index as i64, round, tier, group_order)
            .await
    }

    pub(crate) async fn try_enter_league(
        &mut self,
        session_id: u64,
        scene: i64,
    ) -> Result<Option<()>, String> {
        let data = self.world_data.data();
        let main = league_scene(data, 0, 2210101);
        let sub = league_scene(data, 1, 2220101);
        if scene != main && scene != sub {
            return Ok(None);
        }
        let now = crate::now_secs() as i64;
        let Some(tournament) = current_tournament(
            data,
            self.config.server_open_time_secs as i64,
            self.config.utc_offset_seconds,
            now,
        ) else {
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &ro3_proto::romsg::EnterDungeonRsp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(Some(()));
        };
        let round = open_round(tournament, now);
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(Some(()));
        };
        let Some((guild, _)) = self.guild_store.for_role(role.row.id).await.ok().flatten() else {
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &ro3_proto::romsg::EnterDungeonRsp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(Some(()));
        };
        self.ensure_league_registration().await;
        let preliminary = self
            .guild_league_store
            .pairs(tournament.index as i64)
            .await
            .unwrap_or_default();
        let Some(group) = preliminary
            .iter()
            .find(|pair| pair.blue_guild_id == guild.id || pair.red_guild_id == guild.id)
        else {
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &ro3_proto::romsg::EnterDungeonRsp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(Some(()));
        };
        let pairs = self
            .league_pairs_for_round(tournament, round, group.tier, group.group_order)
            .await;
        let Some(pair) = pairs
            .iter()
            .find(|pair| pair.1 == guild.id || pair.2 == guild.id)
            .copied()
        else {
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &ro3_proto::romsg::EnterDungeonRsp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(Some(()));
        };
        let results = self
            .guild_league_store
            .match_results(tournament.index as i64)
            .await
            .unwrap_or_default();
        let outcomes = self
            .guild_league_store
            .outcomes(tournament.index as i64)
            .await
            .unwrap_or_default();
        if results
            .iter()
            .any(|result| result.round == i64::from(round) && result.pair_order == pair.0)
            || outcomes
                .iter()
                .any(|outcome| outcome.round == i64::from(round) && outcome.pair_order == pair.0)
        {
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &ro3_proto::romsg::EnterDungeonRsp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(Some(()));
        }
        if role.instance_id != 0 || role.scene_loading || role.dead {
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &ro3_proto::romsg::EnterDungeonRsp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(Some(()));
        }
        let key = (tournament.index as i64, round, pair.0, scene);
        let instance_id = if let Some(instance_id) = self.league_instances.get(&key).copied() {
            self.record_league_participant(instance_id, role.row.id, guild.id)
                .await;
            instance_id
        } else {
            let raw = self
                .roles
                .load_dungeon_state(role.row.id)
                .await
                .map_err(|error| error.to_string())?;
            let mut state = match raw.as_deref() {
                Some(bytes) => crate::dungeons::DungeonState::decode(bytes)
                    .map_err(|error| error.to_string())?,
                None => crate::dungeons::DungeonState::default(),
            };
            state.return_position = Some(crate::dungeons::DungeonReturnPosition {
                scene: role.scene,
                x: role.pos[0],
                y: role.pos[1],
                z: role.pos[2],
                face: role.face,
            });
            let encoded = state.encode().map_err(|error| error.to_string())?;
            self.roles
                .save_dungeon_states(vec![(role.row.id, raw, encoded)])
                .await
                .map_err(|error| error.to_string())?;
            let Some(point) = self.world_data.map(scene).arrival() else {
                self.send_game(
                    session_id,
                    msg_id::DUNGEON_ENTER,
                    &ro3_proto::romsg::EnterDungeonRsp {
                        result: ERROR_PARAMETER,
                    },
                );
                return Ok(Some(()));
            };
            let instance_id = self
                .roles
                .allocate_instance_id()
                .await
                .map_err(|error| error.to_string())?;
            self.next_instance_id = self.next_instance_id.max(instance_id);
            self.roles
                .register_guild_league_match(
                    tournament.index as i64,
                    i64::from(round),
                    pair.0,
                    group.tier,
                    pair.1,
                    pair.2,
                    round_window(tournament, round).end,
                )
                .await
                .map_err(|error| error.to_string())?;
            self.league_schedule_pending = true;
            self.league_instances.insert(key, instance_id);
            self.league_instance_data.insert(
                instance_id,
                LeagueInstance {
                    round,
                    pair: pair.0,
                    blue: pair.1,
                    red: pair.2,
                    end_time: round_window(tournament, round).end,
                    settled: false,
                    personal_scores: std::collections::HashMap::new(),
                    player_guilds: std::collections::HashMap::new(),
                },
            );
            self.instance_started_ms
                .insert(instance_id, crate::now_ms());
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &ro3_proto::romsg::EnterDungeonRsp { result: 0 },
            );
            self.record_league_participant(instance_id, role.row.id, guild.id)
                .await;
            self.cross_map_travel(session_id, scene, point, instance_id);
            return Ok(Some(()));
        };
        let Some(point) = self.world_data.map(scene).arrival() else {
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &ro3_proto::romsg::EnterDungeonRsp {
                    result: ERROR_PARAMETER,
                },
            );
            return Ok(Some(()));
        };
        self.send_game(
            session_id,
            msg_id::DUNGEON_ENTER,
            &ro3_proto::romsg::EnterDungeonRsp { result: 0 },
        );
        self.record_league_participant(instance_id, role.row.id, guild.id)
            .await;
        self.cross_map_travel(session_id, scene, point, instance_id);
        Ok(Some(()))
    }

    async fn record_league_participant(&mut self, instance_id: i64, role_id: i64, guild_id: i64) {
        if let Some(instance) = self.league_instance_data.get_mut(&instance_id) {
            instance.personal_scores.entry(role_id).or_insert(0);
            instance.player_guilds.insert(role_id, guild_id);
        }
        let Some((key, _)) = self
            .league_instances
            .iter()
            .find(|(_, id)| **id == instance_id)
        else {
            return;
        };
        let score = self
            .league_instance_data
            .get(&instance_id)
            .and_then(|instance| instance.personal_scores.get(&role_id))
            .copied()
            .unwrap_or(0);
        if let Err(error) = self
            .roles
            .record_guild_league_participant(
                key.0,
                i64::from(key.1),
                key.2,
                role_id,
                guild_id,
                score,
            )
            .await
        {
            tracing::warn!(instance_id, role_id, %error, "league participant journal deferred");
        }
    }

    pub(crate) fn record_league_kill(&mut self, instance_id: i64, role_id: i64, npc_id: i32) {
        if let Some(instance) = self.league_instance_data.get_mut(&instance_id) {
            if instance.settled || !instance.player_guilds.contains_key(&role_id) {
                return;
            }
            let _ = npc_id;
            let score = instance.personal_scores.entry(role_id).or_default();
            *score = score.saturating_add(20);
        }
    }

    pub(crate) async fn persist_league_scores(&self) {
        let instances = self
            .league_instance_data
            .iter()
            .map(|(id, instance)| (*id, instance.clone()))
            .collect::<Vec<_>>();
        for (instance_id, instance) in instances {
            let Some((key, _)) = self
                .league_instances
                .iter()
                .find(|(_, id)| **id == instance_id)
            else {
                continue;
            };
            for (role_id, score) in instance.personal_scores {
                let Some(guild_id) = instance.player_guilds.get(&role_id) else {
                    continue;
                };
                if let Err(error) = self
                    .roles
                    .record_guild_league_participant(
                        key.0,
                        i64::from(key.1),
                        key.2,
                        role_id,
                        *guild_id,
                        score,
                    )
                    .await
                {
                    tracing::warn!(instance_id, role_id, %error, "league score journal deferred");
                }
            }
        }
    }

    async fn league_history(
        &self,
        result: &GuildLeagueMatchResultRow,
    ) -> Option<ro3_proto::romsg::GuildLeagueHistory> {
        let projected = history_projection(result);
        let protocol_result = projected.protocol_result().ok()?;
        Some(ro3_proto::romsg::GuildLeagueHistory {
            result_info: Some(ro3_proto::romsg::LeagueResultInfo {
                rank_type: 0,
                blue_guild: self.league_guild_data(projected.blue_guild_id, 0, 0).await,
                red_guild: self.league_guild_data(projected.red_guild_id, 0, 0).await,
                result: protocol_result,
                time: projected.ended_ms,
                cur_stage: result.round.clamp(0, i32::MAX as i64) as i32,
            }),
            result_id: projected.result_id,
            ..Default::default()
        })
    }

    async fn league_history_rows(
        &self,
        tournament_index: i64,
        guild_id: i64,
    ) -> Vec<GuildLeagueMatchResultRow> {
        league_history_rows_from_store(&self.guild_league_store, tournament_index, guild_id).await
    }

    async fn finalize_league_match_instances(
        &mut self,
        tournament_index: i64,
        round: i64,
        pair_order: i64,
        result: &GuildLeagueMatchResultRow,
    ) {
        let instance_ids = self
            .league_instances
            .iter()
            .filter(|(key, _)| {
                (key.0, key.1, key.2) == (tournament_index, round as i32, pair_order)
            })
            .map(|(_, instance_id)| *instance_id)
            .collect::<std::collections::HashSet<_>>();
        let mut newly_settled = std::collections::HashSet::new();
        for instance_id in &instance_ids {
            if let Some(instance) = self.league_instance_data.get_mut(instance_id) {
                if !instance.settled {
                    instance.settled = true;
                    newly_settled.insert(*instance_id);
                }
            }
        }
        if newly_settled.is_empty() {
            return;
        }
        let history = self.league_history(result).await;
        let notify = ro3_proto::romsg::GuildLeagueDungeonResultNtf {
            result: if history.is_some() {
                0
            } else {
                ERROR_PARAMETER
            },
            history,
        };
        for session in self.sessions.values() {
            if session
                .role
                .as_ref()
                .is_some_and(|role| newly_settled.contains(&role.instance_id))
            {
                self.send_game(session.id, msg_id::GUILD_LEAGUE_RESULT, &notify);
            }
        }
    }

    pub(crate) async fn settle_due_league_matches(&mut self) {
        let now = crate::now_secs() as i64;
        let mut due = std::collections::BTreeSet::new();
        for (key, instance_id) in &self.league_instances {
            if self
                .league_instance_data
                .get(instance_id)
                .is_some_and(|instance| !instance.settled && instance.end_time <= now)
            {
                due.insert((key.0, key.1, key.2));
            }
        }
        if self.league_schedule_pending {
            match self.guild_league_store.match_schedules().await {
                Ok(schedules) => {
                    self.league_schedule_pending = schedules.iter().any(|(_, _, _, _, _, end)| {
                        *end > now
                            && !self.league_instances.values().any(|id| {
                                self.league_instance_data.get(id).is_some_and(|instance| {
                                    !instance.settled && instance.end_time == *end
                                })
                            })
                    });
                    for (tournament, round, pair_order, _tier, _group, end_time) in schedules {
                        if end_time <= now {
                            due.insert((tournament, round as i32, pair_order));
                        }
                    }
                }
                Err(error) => {
                    self.league_schedule_pending = true;
                    tracing::warn!(%error, "league schedule recovery deferred");
                }
            }
        }
        for (tournament, round, pair_order) in due {
            let instance_id = self
                .league_instances
                .iter()
                .find(|(key, _)| (key.0, key.1, key.2) == (tournament, round, pair_order))
                .map(|(_, instance_id)| *instance_id)
                .unwrap_or(0);
            let stored = self
                .guild_league_store
                .pairs(tournament)
                .await
                .unwrap_or_default();
            let group = stored.iter().find(|pair| pair.pair_order == pair_order);
            let live = self.league_instance_data.get(&instance_id).cloned();
            let Some(group) = group else {
                tracing::warn!(
                    tournament,
                    round,
                    pair_order,
                    "league instance has no bracket group"
                );
                continue;
            };
            let instance = live.unwrap_or_else(|| LeagueInstance {
                round,
                pair: pair_order,
                blue: group.blue_guild_id,
                red: group.red_guild_id,
                end_time: now,
                settled: false,
                personal_scores: std::collections::HashMap::new(),
                player_guilds: std::collections::HashMap::new(),
            });
            let finish = instance_finish(&instance);
            let input = LeagueMatchSettlementInput {
                tournament_index: tournament,
                tier: group.tier,
                group_order: group.group_order,
                round: i64::from(round),
                pair: LeaguePair {
                    pair_order: instance.pair,
                    blue_guild_id: instance.blue,
                    red_guild_id: instance.red,
                },
                finish,
                reward_obligations: Vec::new(),
                participants: instance
                    .personal_scores
                    .iter()
                    .map(
                        |(role, score)| ro3_db::dungeon_auction::GuildLeagueParticipantInput {
                            role_id: *role,
                            guild_id: instance.player_guilds.get(role).copied().unwrap_or(0),
                            score: *score,
                        },
                    )
                    .collect(),
                ended_at: now,
            };
            let existing = match self
                .league_match_result(tournament, input.round, pair_order)
                .await
            {
                Ok(existing) => existing,
                Err(error) => {
                    tracing::warn!(%error, tournament, round, pair_order, "league result read failed");
                    continue;
                }
            };
            let settlement = if let Some(result) = existing {
                let round_pairs = self
                    .league_pairs_for_tournament(tournament, round, input.tier, input.group_order)
                    .await
                    .into_iter()
                    .map(|(pair_order, blue_guild_id, red_guild_id)| LeaguePair {
                        pair_order,
                        blue_guild_id,
                        red_guild_id,
                    })
                    .collect::<Vec<_>>();
                if !round_pairs.iter().any(|pair| {
                    pair.pair_order == input.pair.pair_order
                        && pair.blue_guild_id == input.pair.blue_guild_id
                        && pair.red_guild_id == input.pair.red_guild_id
                }) {
                    tracing::warn!(
                        tournament,
                        round,
                        pair_order,
                        "league instance left its bracket"
                    );
                    continue;
                }
                self.complete_league_match(
                    input,
                    GuildLeagueSettlement::Replay,
                    result,
                    round_pairs,
                )
                .await
            } else {
                self.settle_league_match(input).await
            };
            if let Err(error) = settlement {
                tracing::warn!(%error, tournament, round, pair_order, "league settlement deferred");
            }
        }
    }

    pub(crate) async fn league_base_info(
        &self,
        scene: i64,
        instance_id: i64,
    ) -> Option<ro3_proto::romsg::DungeonBaseInfoNotify> {
        let instance = self.league_instance_data.get(&instance_id)?;
        let blue = self.league_guild_data(instance.blue, 0, 0).await;
        let red = self.league_guild_data(instance.red, 0, 0).await;
        Some(ro3_proto::romsg::DungeonBaseInfoNotify {
            dungeon_entry: scene,
            dungeon_id: instance_id,
            stage: 2,
            level: 1,
            init_data: Some(ro3_proto::romsg::DungeonInitData {
                guild_league_init_str: Some(ro3_proto::romsg::GuildLeagueInitStr {
                    info: Some(ro3_proto::romsg::GuildLeagueMatchInfo {
                        blue_guild: blue,
                        red_guild: red,
                    }),
                    cur_stage: instance.round,
                }),
                ..Default::default()
            }),
            stage_module_data: Some(ro3_proto::romsg::DungeonStageModuleData {
                map_state: 2,
                stage: 2,
                map_state_start_time: instance.end_time - 1800,
                map_state_end_time: instance.end_time * 1000,
                stage_start_time: (instance.end_time - 1800) * 1000,
                stage_end_time: instance.end_time * 1000,
                ..Default::default()
            }),
            change_type: ro3_proto::romsg::dungeon_base_info_notify::EChangeType::All as i32,
            ..Default::default()
        })
    }

    async fn ensure_league_registration(&self) {
        let now = crate::now_secs() as i64;
        let Some(tournament) = current_tournament(
            self.world_data.data(),
            self.config.server_open_time_secs as i64,
            self.config.utc_offset_seconds,
            now,
        ) else {
            return;
        };
        let mut entries = self
            .guild_league_store
            .entries(tournament.index as i64)
            .await
            .unwrap_or_default();
        if entries.is_empty() {
            let min_members = setting(self.world_data.data(), "GuildLeaguePeopleNum", 40);
            let min_activity = setting(self.world_data.data(), "GuildLeagueActive", 0);
            let (week_start, previous_week_start) = self.guild_week_starts(now);
            let guilds = self.guild_store.list("", 100).await.unwrap_or_default();
            let mut eligible = Vec::new();
            for (guild, member_count) in guilds {
                if member_count < min_members {
                    continue;
                }
                let (_, last_activity) = self
                    .guild_store
                    .guild_activity(guild.id, week_start, previous_week_start)
                    .await
                    .unwrap_or((0, 0));
                if last_activity < min_activity {
                    continue;
                }
                let members = self.guild_store.members(guild.id).await.unwrap_or_default();
                let strength = members.iter().map(|member| i64::from(member.level)).sum();
                eligible.push((guild.id, strength));
            }
            let _ = self
                .guild_league_store
                .register(tournament.index as i64, eligible)
                .await;
            entries = self
                .guild_league_store
                .entries(tournament.index as i64)
                .await
                .unwrap_or_default();
        }
        if self
            .guild_league_store
            .pairs(tournament.index as i64)
            .await
            .unwrap_or_default()
            .is_empty()
        {
            let _ = self
                .guild_league_store
                .register_pairs(
                    tournament.index as i64,
                    build_pairs(self.world_data.data(), &entries),
                )
                .await;
        }
    }

    async fn league_guild_data(
        &self,
        guild_id: i64,
        rank: i32,
        strength: i64,
    ) -> Option<GuildLeagueGuildDungeonData> {
        let guild = self.guild_store.get(guild_id).await.ok()??;
        Some(GuildLeagueGuildDungeonData {
            guild_id,
            name: guild.name,
            icon: Some(prost::Message::decode(guild.icon.as_slice()).unwrap_or_default()),
            rank,
            rank_order: rank,
            score: strength.clamp(0, i32::MAX as i64) as i32,
            ..Default::default()
        })
    }

    pub(crate) async fn guild_league_mgr(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req =
            GetGuildLeagueMgrDataReq::decode(body).map_err(|_| "bad guild league mgr request")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        if req.playerid != 0 && req.playerid != role.row.id {
            self.send_game(
                session_id,
                msg_id::GUILD_LEAGUE_MGR,
                &GetGuildLeagueMgrDataRsp {
                    result: ERROR_PARAMETER,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        self.ensure_league_registration().await;
        let activity_info = activity_info(
            self.world_data.data(),
            self.config.server_open_time_secs as i64,
            self.config.utc_offset_seconds,
            crate::now_secs() as i64,
        );
        let mut rank_guild_info = Vec::new();
        let mut my_guild_info = GuildLeagueGuildDungeonData::default();
        if let Some(tournament) = current_tournament(
            self.world_data.data(),
            self.config.server_open_time_secs as i64,
            self.config.utc_offset_seconds,
            crate::now_secs() as i64,
        ) {
            let entries = self
                .guild_league_store
                .entries(tournament.index as i64)
                .await
                .unwrap_or_default();
            let own_guild = self
                .guild_store
                .for_role(role.row.id)
                .await
                .ok()
                .flatten()
                .map(|(guild, _)| guild.id);
            for entry in entries {
                let Some(info) = self
                    .league_guild_data(
                        entry.guild_id,
                        entry.rank.clamp(0, i32::MAX as i64) as i32,
                        entry.strength,
                    )
                    .await
                else {
                    continue;
                };
                if own_guild == Some(entry.guild_id) {
                    my_guild_info = info.clone();
                }
                rank_guild_info.push(info);
            }
        }
        self.send_game(
            session_id,
            msg_id::GUILD_LEAGUE_MGR,
            &GetGuildLeagueMgrDataRsp {
                result: 0,
                my_guild_info: Some(my_guild_info),
                rank_guild_info,
                activity_info: Some(activity_info),
                ..Default::default()
            },
        );
        Ok(())
    }

    pub(crate) async fn guild_league_info(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req =
            GetGuildLeagueInfoReq::decode(body).map_err(|_| "bad guild league info request")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let result = if req.playerid == 0 || req.playerid == role.row.id {
            0
        } else {
            ERROR_PARAMETER
        };
        let mut history = Vec::new();
        if result == 0 {
            self.ensure_league_registration().await;
            if let Some(tournament) = current_tournament(
                self.world_data.data(),
                self.config.server_open_time_secs as i64,
                self.config.utc_offset_seconds,
                crate::now_secs() as i64,
            ) {
                if let Some(own_guild) = self
                    .guild_store
                    .for_role(role.row.id)
                    .await
                    .ok()
                    .flatten()
                    .map(|(guild, _)| guild.id)
                {
                    for result in self
                        .league_history_rows(tournament.index as i64, own_guild)
                        .await
                    {
                        if let Some(entry) = self.league_history(&result).await {
                            history.push(entry);
                        }
                    }
                }
            }
        }
        self.send_game(
            session_id,
            msg_id::GUILD_LEAGUE_INFO,
            &GetGuildLeagueInfoRsp {
                result,
                info: Some(GuildLeagueInfo { history }),
            },
        );
        Ok(())
    }

    pub(crate) async fn guild_league_group(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = GetGuildLeagueGroupInfoReq::decode(body)
            .map_err(|_| "bad guild league group request")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(());
        };
        let result = if req.playerid == 0 || req.playerid == role.row.id {
            0
        } else {
            ERROR_PARAMETER
        };
        let status = activity_info(
            self.world_data.data(),
            self.config.server_open_time_secs as i64,
            self.config.utc_offset_seconds,
            crate::now_secs() as i64,
        )
        .e_status;
        let mut matches = Vec::new();
        if result == 0 {
            self.ensure_league_registration().await;
            if let Some(tournament) = current_tournament(
                self.world_data.data(),
                self.config.server_open_time_secs as i64,
                self.config.utc_offset_seconds,
                crate::now_secs() as i64,
            ) {
                let own_guild = self
                    .guild_store
                    .for_role(role.row.id)
                    .await
                    .ok()
                    .flatten()
                    .map(|(guild, _)| guild.id);
                let entries = self
                    .guild_league_store
                    .entries(tournament.index as i64)
                    .await
                    .unwrap_or_default();
                let stored = self
                    .guild_league_store
                    .pairs(tournament.index as i64)
                    .await
                    .unwrap_or_default();
                let Some(group) = stored.iter().find(|pair| {
                    own_guild == Some(pair.blue_guild_id) || own_guild == Some(pair.red_guild_id)
                }) else {
                    self.send_game(
                        session_id,
                        msg_id::GUILD_LEAGUE_GROUP,
                        &GetGuildLeagueGroupInfoRsp {
                            result,
                            e_status: status,
                            ..Default::default()
                        },
                    );
                    return Ok(());
                };
                let round = open_round(tournament, crate::now_secs() as i64).max(1);
                let pairs = self
                    .league_pairs_for_round(tournament, round, group.tier, group.group_order)
                    .await;
                for pair in pairs {
                    let blue = entries
                        .iter()
                        .find(|entry| entry.guild_id == pair.1)
                        .map(|entry| entry.rank.clamp(0, i32::MAX as i64) as i32)
                        .unwrap_or(0);
                    let red = entries
                        .iter()
                        .find(|entry| entry.guild_id == pair.2)
                        .map(|entry| entry.rank.clamp(0, i32::MAX as i64) as i32)
                        .unwrap_or(0);
                    matches.push(ro3_proto::romsg::GuildLeagueMatchInfo {
                        blue_guild: self.league_guild_data(pair.1, blue, 0).await,
                        red_guild: self.league_guild_data(pair.2, red, 0).await,
                    });
                }
            }
        }
        self.send_game(
            session_id,
            msg_id::GUILD_LEAGUE_GROUP,
            &GetGuildLeagueGroupInfoRsp {
                result,
                e_status: status,
                info: matches,
            },
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn league_store(label: &str) -> (std::path::PathBuf, GuildLeagueStore) {
        let root = std::env::temp_dir().join(format!(
            "ro3-league-runtime-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let db = Arc::new(ro3_db::Db::open(ro3_db::DbConfig::new(root.join("league.db"))).unwrap());
        (root, GuildLeagueStore::new(db))
    }

    #[tokio::test]
    async fn scored_replay_is_idempotent_and_timeout_remains_distinct() {
        let (root, store) = league_store("replay");
        store
            .register(1, (1..=4).map(|guild| (guild, 100)).collect())
            .await
            .unwrap();
        store
            .register_pairs(1, vec![(1, 1, 1, 1, 2), (1, 1, 2, 3, 4)])
            .await
            .unwrap();
        let finish = GuildLeagueMatchFinish::Scored {
            blue_score: 2,
            red_score: 1,
        };
        assert_eq!(
            store
                .settle_scored_match(1, 1, 1, 1, 2, finish, 100)
                .await
                .unwrap(),
            GuildLeagueSettlement::Committed
        );
        assert_eq!(
            store
                .settle_scored_match(1, 1, 1, 1, 2, finish, 101)
                .await
                .unwrap(),
            GuildLeagueSettlement::Replay
        );
        assert_eq!(store.match_results(1).await.unwrap().len(), 1);
        assert_eq!(store.outcomes(1).await.unwrap().len(), 1);
        assert!(store
            .settle_scored_match(1, 1, 1, 1, 2, GuildLeagueMatchFinish::Timeout, 102)
            .await
            .is_err());
        assert_eq!(
            store
                .settle_scored_match(1, 1, 2, 3, 4, GuildLeagueMatchFinish::Timeout, 103)
                .await
                .unwrap(),
            GuildLeagueSettlement::Committed
        );
        let timeout = store
            .match_results(1)
            .await
            .unwrap()
            .into_iter()
            .find(|result| result.pair_order == 2)
            .unwrap();
        assert_eq!((timeout.blue_score, timeout.red_score), (0, 0));
        assert_eq!(timeout.outcome, GuildLeagueMatchOutcome::Blue);
        drop(store);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn bracket_progression_uses_scored_results_and_blocks_draws() {
        let (root, store) = league_store("bracket");
        store
            .register(1, (1..=8).map(|guild| (guild, 100)).collect())
            .await
            .unwrap();
        store
            .register_pairs(
                1,
                vec![
                    (1, 1, 1, 1, 2),
                    (1, 1, 2, 3, 4),
                    (1, 1, 3, 5, 6),
                    (1, 1, 4, 7, 8),
                ],
            )
            .await
            .unwrap();
        for (order, blue, red) in [(1, 1, 2), (2, 3, 4), (3, 5, 6), (4, 7, 8)] {
            store
                .settle_scored_match(
                    1,
                    1,
                    order,
                    blue,
                    red,
                    GuildLeagueMatchFinish::Scored {
                        blue_score: if order == 2 { 1 } else { 2 },
                        red_score: 1,
                    },
                    100,
                )
                .await
                .unwrap();
        }
        assert!(league_pairs_from_store(&store, 1, 2, 1, 1).await.is_empty());
        assert_eq!(
            store
                .settle_round(
                    1,
                    1,
                    1,
                    1,
                    vec![(1, 1, 2), (2, 3, 4), (3, 5, 6), (4, 7, 8),],
                    100,
                )
                .await
                .unwrap(),
            GuildLeagueRoundSettlement::BlockedDraw
        );
        drop(store);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn bracket_progression_keeps_legacy_outcomes_compatible() {
        let (root, store) = league_store("legacy-bracket");
        store
            .register(1, (1..=8).map(|guild| (guild, 100)).collect())
            .await
            .unwrap();
        store
            .register_pairs(
                1,
                vec![
                    (1, 1, 1, 1, 2),
                    (1, 1, 2, 3, 4),
                    (1, 1, 3, 5, 6),
                    (1, 1, 4, 7, 8),
                ],
            )
            .await
            .unwrap();
        for (order, blue, red) in [(1, 1, 2), (2, 3, 4), (3, 5, 6), (4, 7, 8)] {
            let (winner, loser) = if order == 2 { (4, 3) } else { (blue, red) };
            store
                .settle_match(1, 1, order, winner, loser, 100)
                .await
                .unwrap();
        }
        assert_eq!(
            league_pairs_from_store(&store, 1, 2, 1, 1).await,
            vec![(1, 1, 5), (2, 2, 6), (3, 4, 7), (4, 3, 8)]
        );
        drop(store);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn history_projection_merges_legacy_rows_without_duplicates() {
        let (root, store) = league_store("history");
        store
            .register(1, (1..=4).map(|guild| (guild, 100)).collect())
            .await
            .unwrap();
        store
            .register_pairs(1, vec![(1, 1, 1, 1, 2), (1, 1, 2, 3, 4)])
            .await
            .unwrap();
        store
            .settle_scored_match(
                1,
                1,
                1,
                1,
                2,
                GuildLeagueMatchFinish::Scored {
                    blue_score: 0,
                    red_score: 1,
                },
                100,
            )
            .await
            .unwrap();
        store.settle_match(1, 1, 2, 3, 4, 101).await.unwrap();
        let rows = league_history_rows_from_store(&store, 1, 1).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].blue_guild_id, 1);
        assert_eq!(rows[0].red_guild_id, 2);
        assert_eq!(rows[0].outcome, GuildLeagueMatchOutcome::Red);
        let legacy = league_history_rows_from_store(&store, 1, 3).await;
        assert_eq!(legacy.len(), 1);
        assert_eq!(legacy[0].blue_guild_id, 3);
        assert_eq!(legacy[0].red_guild_id, 4);
        assert_eq!(legacy[0].outcome, GuildLeagueMatchOutcome::Blue);
        drop(store);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn bracket_draw_spreads_byes_and_keeps_each_guild_once() {
        let full = (1..=8).collect::<Vec<_>>();
        let pairs = draw_pairs(full.clone());
        let mut drawn = pairs
            .into_iter()
            .flat_map(|(blue, red)| [blue, red])
            .collect::<Vec<_>>();
        drawn.sort_unstable();
        assert_eq!(drawn, full);
        let short = draw_pairs(vec![10, 20]);
        assert_eq!(
            short
                .into_iter()
                .filter(|(blue, red)| *blue > 0 && *red > 0)
                .count(),
            0
        );
        let mut present = short
            .into_iter()
            .flat_map(|(blue, red)| [blue, red])
            .filter(|guild| *guild > 0)
            .collect::<Vec<_>>();
        present.sort_unstable();
        assert_eq!(present, vec![10, 20]);
    }

    #[test]
    fn steady_calendar_reports_registration_and_match_windows() {
        let root = std::env::temp_dir().join(format!(
            "ro3-league-calendar-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/DailyActivityConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "129": {"_iID": 129, "_kDay": [1], "_kTime": [503, 530]},
                "109": {"_iID": 109, "_kDay": [3], "_kTime": [2000, 2100]},
                "110": {"_iID": 110, "_kDay": [6], "_kTime": [2000, 2100]},
                "111": {"_iID": 111, "_kDay": [13], "_kTime": [2000, 2100]}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(root.join("config/DailyActivityCustomConfig.json"), b"{}").unwrap();
        std::fs::write(root.join("config/GuildSettingConfig.json"), b"{}").unwrap();
        let data = GameData::load(&root);
        // 2026-12-14 is a Monday; registration is 05:03 local time.
        let monday = 1_797_206_400_i64;
        let init = activity_info(&data, monday, 0, monday + 503 * 60);
        assert_eq!(init.e_status, GuildLeagueStatus::Init as i32);
        assert!(!init.open);
        let preliminary = activity_info(&data, monday, 0, monday + 2 * 86_400 + 20 * 3600);
        assert_eq!(preliminary.e_status, GuildLeagueStatus::FightOne as i32);
        assert!(preliminary.open);
        let reward = activity_info(&data, monday, 0, monday + 27 * 86_400);
        assert_eq!(reward.e_status, GuildLeagueStatus::Reward as i32);
        let _ = std::fs::remove_dir_all(root);
    }
}
