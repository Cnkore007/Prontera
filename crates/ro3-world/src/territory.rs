//! Territory-war map, stage, ownership and auction projections.
//!
//! Battles and siege entry are deliberately not fabricated; this module publishes
//! configured hierarchy, durable ownership and the guild auction seat pool.

use prost::Message;
use rand::Rng;
use ro3_data::{int, GameData};
use ro3_proto::romsg::{
    CommonErrorNtf, GetTerritoryWarsAuctionInfoReq, GetTerritoryWarsAuctionInfoResp,
    GetTerritoryWarsStageReq, GetTerritoryWarsStageResp, TerritoryAuctionBidReq,
    TerritoryAuctionBidRes, TerritoryAuctionQueryReq, TerritoryAuctionRankDataNtf,
    TerritoryAutoBidCancelReq, TerritoryAutoBidCancelRes, TerritoryAutoBidQueryReq,
    TerritoryAutoBidSetReq, TerritoryAutoBidSetRes, TerritoryAutoBidSettingChangeNtf,
    TerritoryBidRankEntry, TerritoryWarQueueAreaStatusNotify, TerritoryWarQueueCancelReq,
    TerritoryWarQueueCancelRes, TerritoryWarQueueEnterNotify, TerritoryWarQueueNotify,
    TerritoryWarsAuctionReq, TerritoryWarsAuctionResp, TerritoryWarsAuctionStateInfo,
    TerritoryWarsBattleState, TerritoryWarsGetGuildDataReq, TerritoryWarsGetGuildDataResp,
    TerritoryWarsGetMapDataReq, TerritoryWarsGetMapDataResp, TerritoryWarsGuildData,
    TerritoryWarsMapData, TerritoryWarsMapDataNotify, TerritoryWarsNotifySiegeCampChange,
    TerritoryWarsPointMapData, TerritoryWarsStateMapData, TerritoryWarsZoneMapData,
    TerritoryZoneRankData,
};

use crate::{msg_id, LoopState};

#[derive(Debug, Clone, Default)]
pub(crate) struct TerritoryRoleStats {
    pub damage: i64,
    pub taken: i64,
    pub cure: i64,
    pub kills: i64,
    pub deaths: i64,
    /// Personal warzone score used by settlement ranking.
    pub score: i64,
}

#[derive(Debug, Clone)]
pub(crate) struct TerritoryFieldObjective {
    pub uid: i64,
    pub point_id: i64,
    pub owner_guild: i64,
    pub challenger_guild: i64,
    pub progress: i64,
}

#[derive(Debug, Clone)]
pub(crate) struct TerritoryInstance {
    pub zone_id: i32,
    pub scene: i64,
    pub start_time: i64,
    pub end_time: i64,
    pub owner: i64,
    pub guild_ids: Vec<i64>,
    pub npc_id: i32,
    pub point_id: i64,
    pub objective_uid: Option<i64>,
    pub phase: i32,
    pub fields_spawned: bool,
    pub fields: Vec<TerritoryFieldObjective>,
    pub scores: std::collections::HashMap<i64, i64>,
    pub role_stats: std::collections::HashMap<i64, TerritoryRoleStats>,
    pub last_capture_tick: i64,
    pub settled: bool,
}

fn reusable_territory_instance<'a>(
    instances: impl IntoIterator<Item = (i64, &'a TerritoryInstance)>,
    zone_id: i32,
    scene: i64,
    capacity: i64,
    now: i64,
    in_room: impl Fn(i64) -> i64,
) -> Option<i64> {
    if capacity <= 0 {
        return None;
    }
    instances
        .into_iter()
        .filter_map(|(instance_id, instance)| {
            (instance.zone_id == zone_id
                && instance.scene == scene
                && !instance.settled
                && instance.start_time <= now
                && instance.end_time > now
                && in_room(instance_id) < capacity)
                .then_some(instance_id)
        })
        .min()
}

#[derive(Debug, Clone)]
struct Zone {
    id: i32,
    kind: i32,
    parent: i32,
    root: i32,
}

fn zones(data: &GameData) -> Vec<Zone> {
    let mut rows = data
        .table("GVGWarZoneConfig")
        .values()
        .filter_map(|row| {
            let id = int(row, "_iID") as i32;
            let kind = int(row, "_iType") as i32;
            (id > 0 && kind > 0).then_some((id, kind, int(row, "_iBelongID") as i32))
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| row.0);
    rows.iter()
        .copied()
        .map(|(id, kind, parent)| {
            let mut root = id;
            for _ in 0..32 {
                let Some((_, _, next)) = rows.iter().find(|row| row.0 == root) else {
                    break;
                };
                if *next == 0 || *next == root {
                    break;
                }
                root = *next;
            }
            Zone {
                id,
                kind,
                parent,
                root,
            }
        })
        .collect()
}

pub fn map_data(data: &GameData, request: &TerritoryWarsGetMapDataReq) -> TerritoryWarsMapData {
    let zones = zones(data);
    let all =
        request.zone_ids.is_empty() && request.state_ids.is_empty() && request.point_ids.is_empty();
    let mut result = TerritoryWarsMapData::default();
    for zone in &zones {
        if zone.kind == 1 && (all || request.zone_ids.contains(&zone.id)) {
            let mut value = TerritoryWarsZoneMapData {
                zone_id: zone.id,
                ..Default::default()
            };
            value.state_ids.extend(
                zones
                    .iter()
                    .filter(|child| child.kind == 2 && child.parent == zone.id)
                    .map(|child| i64::from(child.id)),
            );
            value.point_ids.extend(
                zones
                    .iter()
                    .filter(|child| child.kind >= 3 && child.root == zone.id)
                    .map(|child| i64::from(child.id)),
            );
            result.zone_datas.insert(zone.id, value);
        }
        if zone.kind == 2
            && (all
                || request.state_ids.contains(&i64::from(zone.id))
                || request.zone_ids.contains(&zone.root))
        {
            let mut value = TerritoryWarsStateMapData {
                state_id: zone.id,
                zone_id: zone.root,
                ..Default::default()
            };
            value.point_ids.extend(
                zones
                    .iter()
                    .filter(|child| child.parent == zone.id)
                    .map(|child| i64::from(child.id)),
            );
            result.state_datas.insert(i64::from(zone.id), value);
        }
        if zone.kind >= 3
            && (all
                || request.point_ids.contains(&i64::from(zone.id))
                || request.state_ids.contains(&i64::from(zone.parent))
                || request.zone_ids.contains(&zone.root))
        {
            result.point_datas.insert(
                i64::from(zone.id),
                TerritoryWarsPointMapData {
                    point_id: zone.id,
                    zone_id: zone.root,
                    state_id: i64::from(zone.parent),
                    ..Default::default()
                },
            );
        }
    }
    result
}

fn stage_type(stage_type: i32) -> TerritoryWarsBattleState {
    match stage_type {
        4 | 8 | 12 => TerritoryWarsBattleState::OnAuction,
        16..=18 => TerritoryWarsBattleState::OnLastAuction,
        5 | 9 | 13 => TerritoryWarsBattleState::AuctionEnd,
        6 | 10 | 14 => TerritoryWarsBattleState::Fighting,
        15 | 99 => TerritoryWarsBattleState::End,
        _ => TerritoryWarsBattleState::NotOpen,
    }
}

fn territory_clock(
    data: &GameData,
    server_start: i64,
    utc_offset_seconds: i64,
) -> Result<
    crate::territory_season::TerritorySeasonClock,
    crate::territory_season::TerritoryClockError,
> {
    crate::territory_season::TerritorySeasonClock::from_data(
        data,
        server_start,
        crate::territory_season::TERRITORY_PLAYBOOK,
        utc_offset_seconds,
        crate::territory_season::OpenContentOptions::default(),
    )
}

pub fn stage_data(data: &GameData, now: i64, server_start: i64) -> GetTerritoryWarsStageResp {
    stage_data_with_offset(data, now, server_start, 0)
}

pub fn stage_data_with_offset(
    data: &GameData,
    now: i64,
    server_start: i64,
    utc_offset_seconds: i64,
) -> GetTerritoryWarsStageResp {
    let Ok(clock) = territory_clock(data, server_start, utc_offset_seconds) else {
        return GetTerritoryWarsStageResp {
            result: 6031,
            state: TerritoryWarsBattleState::NotOpen as i32,
            start_time: server_start,
            end_time: server_start,
        };
    };
    let current = clock.current(now);
    GetTerritoryWarsStageResp {
        result: 0,
        state: stage_type(current.stage_type) as i32,
        start_time: current.start_time,
        end_time: current.end_time,
    }
}

fn current_stage_at(
    data: &GameData,
    now: i64,
    server_start: i64,
    utc_offset_seconds: i64,
) -> Option<(i32, i64, i64, i64, i64)> {
    let clock = territory_clock(data, server_start, utc_offset_seconds).ok()?;
    let stage = clock.current(now);
    (stage.stage_type > 0).then_some((
        stage.stage_type,
        stage.result_rule,
        stage.start_time,
        stage.end_time,
        0,
    ))
}

fn auction_round(stage_type: i32) -> Option<i64> {
    match stage_type {
        4 => Some(1),
        8 => Some(2),
        12 | 16 | 17 | 18 => Some(3),
        _ => None,
    }
}

fn auction_final_end(data: &GameData, start: i64, end: i64) -> i64 {
    let Some(range) = data
        .table("PublicParamConfig")
        .get("TerritoryAuctionFinalTimeRandomRange")
        .and_then(serde_json::Value::as_array)
    else {
        return end;
    };
    if range.len() != 2 {
        return end;
    }
    let low = range[0].as_i64().unwrap_or(0).max(0);
    let high = range[1].as_i64().unwrap_or(low).max(low);
    let seconds = if low == high {
        low
    } else {
        rand::thread_rng().gen_range(low..=high)
    };
    end.min(start.saturating_add(seconds))
}

fn auction_phase(round_id: i64) -> i64 {
    if round_id > 0 {
        round_id % 10
    } else {
        0
    }
}

fn apply_territory_reward(role: &mut crate::RoleInWorld, reward: &crate::progression::Reward) {
    role.row.level = reward.level;
    role.row.exp = reward.exp;
    role.row.job_level = reward.job_level;
    role.row.job_exp = reward.job_exp;
    role.items = reward.items.clone();
    role.currency = reward.currency.clone();
}

fn rank_award(data: &GameData, table: &str, rank: i32) -> Option<i64> {
    for row in data.table(table).values() {
        let in_range = row
            .get("_kRank")
            .and_then(serde_json::Value::as_array)
            .is_none_or(|range| {
                range.len() < 2
                    || (range[0].as_i64().unwrap_or(0) as i32
                        ..=range[1].as_i64().unwrap_or(0) as i32)
                        .contains(&rank)
            });
        let playbook_ok = row
            .get("_kMultiverseArray")
            .and_then(serde_json::Value::as_array)
            .is_none_or(|values| {
                values.is_empty() || values.iter().any(|value| value.as_i64() == Some(101))
            });
        if in_range && playbook_ok {
            let award = int(row, "_iAwardGroupID");
            if award > 0 {
                return Some(award);
            }
        }
    }
    None
}

fn public_param(data: &GameData, key: &str, default: i64) -> i64 {
    data.table("PublicParamConfig")
        .get(key)
        .and_then(ro3_data::int_value)
        .unwrap_or(default)
}

fn territory_timeout_winner(
    round: i32,
    incumbent: i64,
    guild_ids: &[i64],
    scores: &std::collections::HashMap<i64, i64>,
) -> i64 {
    if round >= 2 {
        return incumbent;
    }
    let highest = scores
        .iter()
        .filter(|(_, score)| **score > 0)
        .max_by(|(left_id, left_score), (right_id, right_score)| {
            left_score
                .cmp(right_score)
                .then_with(|| (**left_id == incumbent).cmp(&(**right_id == incumbent)))
                .then_with(|| right_id.cmp(left_id))
        })
        .map(|(guild_id, _)| *guild_id)
        .unwrap_or(0);
    if highest != 0 {
        highest
    } else if guild_ids.contains(&incumbent) {
        incumbent
    } else {
        0
    }
}

impl LoopState {
    async fn territory_map_data(
        &self,
        request: &TerritoryWarsGetMapDataReq,
    ) -> TerritoryWarsMapData {
        let mut result = map_data(self.world_data.data(), request);
        let owners = self.territory_store.owners().await.unwrap_or_default();
        let mut snapshots = std::collections::HashMap::new();
        for owner in owners {
            let snapshot = match snapshots.entry(owner.guild_id) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(self.guild_snapshot(owner.guild_id).await)
                }
            };
            for zone in result.zone_datas.values_mut() {
                if i64::from(zone.zone_id) == i64::from(owner.zone_id) {
                    zone.strategy_guild_id = owner.guild_id;
                    zone.strategy_guild_info = (*snapshot).clone();
                }
            }
            for state in result.state_datas.values_mut() {
                if i64::from(state.state_id) == i64::from(owner.zone_id) {
                    state.strategy_guild_id = owner.guild_id;
                    state.strategy_guild_info = (*snapshot).clone();
                }
            }
            for point in result.point_datas.values_mut() {
                if i64::from(point.point_id) == i64::from(owner.zone_id) {
                    point.strategy_guild_id = owner.guild_id;
                    point.strategy_guild_info = (*snapshot).clone();
                }
            }
        }
        result
    }

    fn auction_seat_count(&self, round_id: i64) -> i32 {
        let data = self.world_data.data();
        let phase = auction_phase(round_id);
        let (key, default) = match phase {
            1 => ("TerritoryAuctionPointSeatCount", 9),
            2 => ("TerritoryAuctionStateSeatCount", 2),
            _ => ("TerritoryAuctionSiegeSeatCount", 2),
        };
        public_param(data, key, default).clamp(1, 100) as i32
    }

    fn auction_zone_type(&self, round_id: i64) -> i32 {
        if auction_phase(round_id) == 3 {
            1
        } else {
            2
        }
    }

    async fn settle_due_auctions(&self) {
        let due = self
            .territory_store
            .active_auction_rounds(crate::now_secs() as i64)
            .await
            .unwrap_or_default();
        for round in due {
            let bids = self
                .territory_store
                .auction_bids(round.round_id)
                .await
                .unwrap_or_default();
            let rule_id = self
                .world_data
                .data()
                .table("TerritoryWarStageConfig")
                .values()
                .filter(|row| matches!(int(row, "_iStageType") as i32, 16..=18))
                .filter_map(|row| {
                    let rule = self
                        .world_data
                        .data()
                        .table("TerritoryWarResultRuleConfig")
                        .values()
                        .find(|rule| {
                            int(rule, "_iRuleID") == int(row, "_iResultRule")
                                && int(rule, "_iRuleType") == 1
                        })?;
                    Some((int(row, "_iResultRule"), int(rule, "_iLimitCount")))
                })
                .min_by_key(|(rule, _)| *rule)
                .map(|(_, limit)| limit);
            let selected = rule_id.map(|limit| {
                let mut ranked = bids;
                ranked.sort_by(|a, b| {
                    b.occupier
                        .cmp(&a.occupier)
                        .then(b.amount.cmp(&a.amount))
                        .then(a.bid_time.cmp(&b.bid_time))
                        .then(a.guild_id.cmp(&b.guild_id))
                });
                ranked
                    .into_iter()
                    .map(|bid| bid.guild_id)
                    .collect::<std::collections::HashSet<_>>()
                    .into_iter()
                    .take(limit.clamp(0, 1000) as usize)
                    .collect::<Vec<_>>()
            });
            let _ = self
                .territory_store
                .settle_auction_round(round.round_id, selected, crate::now_secs() as i64)
                .await;
        }
    }

    async fn ensure_auction_round(&self) -> Option<(i64, i64)> {
        self.settle_due_auctions().await;
        let now = crate::now_secs() as i64;
        let stage = current_stage_at(
            self.world_data.data(),
            now,
            self.config.server_open_time_secs as i64,
            self.config.utc_offset_seconds,
        );
        let (stage_type, _, start, end, _) = stage?;
        let round_id = auction_round(stage_type)?;
        let day =
            ro3_data::GameData::server_day(self.config.server_open_time_secs, crate::now_secs());
        let round_key = day.saturating_mul(10).saturating_add(round_id);
        if let Some(round) = self
            .territory_store
            .auction_round(round_key)
            .await
            .ok()
            .flatten()
        {
            return Some((round.round_id, round.final_end));
        }
        let owners = self.territory_store.owners().await.unwrap_or_default();
        let zone_type = self.auction_zone_type(round_id);
        let seats = self.auction_seat_count(round_id);
        let zones = self
            .world_data
            .data()
            .table("GVGWarZoneConfig")
            .values()
            .filter(|row| int(row, "_iType") as i32 == zone_type)
            .filter_map(|row| {
                let id = int(row, "_iID") as i32;
                let owner = owners
                    .iter()
                    .find(|owner| owner.zone_id == id)
                    .map_or(0, |owner| owner.guild_id);
                (id > 0).then_some((id, seats, owner))
            })
            .collect();
        let final_end = auction_final_end(self.world_data.data(), start, end);
        self.territory_store
            .open_auction_round(round_key, final_end, zones)
            .await
            .ok()?;
        Some((round_key, final_end))
    }

    async fn auction_minimum(
        &self,
        round_id: i64,
        zone_id: i32,
        guild_id: i64,
        legacy: bool,
    ) -> i64 {
        let data = self.world_data.data();
        let start = if legacy {
            public_param(data, "TerritoryStrongHoldAuctionDefaultPrice", 100)
        } else {
            public_param(data, "TerritoryAuctionMinBidCost", 1000)
        };
        let increment = if legacy {
            public_param(data, "TerritoryStrongHoldBidNum", 100)
        } else {
            ((start as i128
                * public_param(data, "TerritoryAuctionBidIncrementRatio", 1000) as i128
                + 9_999)
                / 10_000) as i64
        };
        let bids = self
            .territory_store
            .auction_bids(round_id)
            .await
            .unwrap_or_default();
        let zone = bids
            .iter()
            .filter(|bid| bid.zone_id == zone_id)
            .collect::<Vec<_>>();
        let prior = zone
            .iter()
            .find(|bid| bid.guild_id == guild_id)
            .map_or(0, |bid| bid.amount);
        let lowest = zone
            .iter()
            .filter(|bid| !bid.occupier)
            .map(|bid| bid.amount)
            .min()
            .unwrap_or(i64::MAX);
        let threshold = if zone.len() < self.auction_seat_count(round_id) as usize {
            start
        } else {
            lowest.saturating_add(increment)
        };
        threshold.max(if prior > 0 {
            prior.saturating_add(increment)
        } else {
            start
        })
    }

    async fn send_auction_ranks(&self, session_id: u64, round_id: i64, settled: bool) {
        let bids = self
            .territory_store
            .auction_bids(round_id)
            .await
            .unwrap_or_default();
        let own_guild = if let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        {
            self.guild_store
                .for_role(role_id)
                .await
                .ok()
                .flatten()
                .map(|(guild, _)| guild.id)
        } else {
            None
        };
        let zone_type = self.auction_zone_type(round_id);
        let seats = self.auction_seat_count(round_id);
        let mut zones = Vec::new();
        for row in self
            .world_data
            .data()
            .table("GVGWarZoneConfig")
            .values()
            .filter(|row| int(row, "_iType") as i32 == zone_type)
        {
            let zone_id = int(row, "_iID") as i32;
            let mut entries = bids
                .iter()
                .filter(|bid| bid.zone_id == zone_id)
                .collect::<Vec<_>>();
            entries.sort_by(|a, b| {
                b.occupier
                    .cmp(&a.occupier)
                    .then(b.amount.cmp(&a.amount))
                    .then(a.bid_time.cmp(&b.bid_time))
                    .then(a.guild_id.cmp(&b.guild_id))
            });
            let self_bid = entries
                .iter()
                .find(|bid| Some(bid.guild_id) == own_guild)
                .is_some();
            let other_bid = own_guild.is_some_and(|guild| {
                bids.iter()
                    .any(|bid| bid.guild_id == guild && bid.zone_id != zone_id)
            });
            zones.push(TerritoryZoneRankData {
                zone_id,
                seat_count: seats,
                entries: entries
                    .into_iter()
                    .enumerate()
                    .map(|(index, bid)| TerritoryBidRankEntry {
                        rank: index as i32 + 1,
                        guild_id: bid.guild_id,
                        bid_amount: bid.amount,
                        is_occupier: bid.occupier,
                    })
                    .collect(),
                self_guild_bidded: self_bid,
                self_guild_can_bid: own_guild.is_some() && !self_bid && !other_bid && !settled,
            });
        }
        zones.sort_by_key(|zone| zone.zone_id);
        self.send_game(
            session_id,
            msg_id::TERRITORY_AUCTION_RANK_NOTIFY,
            &TerritoryAuctionRankDataNtf {
                is_settled: settled,
                zones,
            },
        );
    }

    async fn broadcast_auction_ranks(&self, round_id: i64, settled: bool) {
        let sessions = self.sessions.keys().copied().collect::<Vec<_>>();
        for session_id in sessions {
            self.send_auction_ranks(session_id, round_id, settled).await;
        }
    }

    pub(crate) async fn territory_auction_bid(
        &mut self,
        session_id: u64,
        body: &[u8],
        legacy: bool,
    ) -> Result<(), String> {
        let (zone_id, amount, observed) = if legacy {
            let req =
                TerritoryWarsAuctionReq::decode(body).map_err(|_| "bad territory auction bid")?;
            (req.state_id, req.auction_price, 0)
        } else {
            let req =
                TerritoryAuctionBidReq::decode(body).map_err(|_| "bad territory auction bid")?;
            (req.zone_id, req.target_bid, req.current_bid)
        };
        let Some((round_id, final_end)) = self.ensure_auction_round().await else {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6121,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        self.territory_auction_rounds.insert(round_id);
        if self
            .territory_store
            .auction_round(round_id)
            .await
            .ok()
            .flatten()
            .is_some_and(|round| round.settled)
        {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6127,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id);
        let Some(role_id) = role_id else {
            return Ok(());
        };
        let Some((guild, member)) = self.guild_store.for_role(role_id).await.unwrap_or(None) else {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6001,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        let rights = self.guild_store.rights(guild.id).await.unwrap_or_default();
        if member.official != 1
            && !rights
                .iter()
                .any(|(right, officials)| *right == 25 && officials.contains(&member.official))
        {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 1204,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        let members = self.guild_store.members(guild.id).await.unwrap_or_default();
        if (members.len() as i64)
            < public_param(
                self.world_data.data(),
                "TerritoryAuctionMinGuildMemberCount",
                20,
            )
        {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6129,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        if crate::now_secs() as i64 >= final_end {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6127,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        let bids = self
            .territory_store
            .auction_bids(round_id)
            .await
            .unwrap_or_default();
        if !bids.iter().any(|bid| bid.zone_id == zone_id)
            && !self
                .world_data
                .data()
                .table("GVGWarZoneConfig")
                .values()
                .any(|row| {
                    int(row, "_iID") as i32 == zone_id
                        && int(row, "_iType") as i32 == self.auction_zone_type(round_id)
                })
        {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6035,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        if bids
            .iter()
            .any(|bid| bid.guild_id == guild.id && bid.occupier)
        {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6126,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        let actual_observed = bids
            .iter()
            .find(|bid| bid.guild_id == guild.id && bid.zone_id == zone_id)
            .map_or(0, |bid| bid.amount);
        let observed = if legacy { actual_observed } else { observed };
        let minimum = self
            .auction_minimum(round_id, zone_id, guild.id, legacy)
            .await;
        match self
            .territory_store
            .place_auction_bid(
                round_id,
                zone_id,
                guild.id,
                amount,
                observed,
                crate::now_secs() as i64,
                minimum,
                legacy,
            )
            .await
        {
            Ok(_) => {
                if legacy {
                    self.send_game(
                        session_id,
                        msg_id::TERRITORY_AUCTION_BID_LEGACY,
                        &TerritoryWarsAuctionResp {
                            result: 0,
                            ..Default::default()
                        },
                    );
                } else {
                    self.send_game(
                        session_id,
                        msg_id::TERRITORY_AUCTION_BID,
                        &TerritoryAuctionBidRes { actual_bid: amount },
                    );
                }
                self.broadcast_auction_ranks(round_id, false).await;
            }
            Err(_) => {
                let code = if observed != actual_observed {
                    6124
                } else if amount < minimum {
                    if legacy {
                        6052
                    } else {
                        6122
                    }
                } else {
                    6128
                };
                self.send_game(
                    session_id,
                    msg_id::COMMON_ERROR,
                    &CommonErrorNtf {
                        error_code: code,
                        ..Default::default()
                    },
                );
            }
        }
        Ok(())
    }

    pub(crate) async fn territory_auction_query(
        &mut self,
        session_id: u64,
        body: &[u8],
        legacy: bool,
    ) -> Result<(), String> {
        if legacy {
            let req = GetTerritoryWarsAuctionInfoReq::decode(body)
                .map_err(|_| "bad territory auction query")?;
            let Some((round_id, _)) = self.ensure_auction_round().await else {
                self.send_game(
                    session_id,
                    msg_id::COMMON_ERROR,
                    &CommonErrorNtf {
                        error_code: 6121,
                        ..Default::default()
                    },
                );
                return Ok(());
            };
            let bids = self
                .territory_store
                .auction_bids(round_id)
                .await
                .unwrap_or_default();
            let mut state_infos = std::collections::HashMap::new();
            for zone_id in req.state_id {
                let mut guild_infos = std::collections::HashMap::new();
                for bid in bids.iter().filter(|bid| bid.zone_id == zone_id) {
                    guild_infos.insert(
                        bid.guild_id,
                        ro3_proto::romsg::TerritoryWarsAuctionGuildInfo {
                            guild_id: bid.guild_id,
                            guild_info: self.guild_snapshot(bid.guild_id).await,
                            auction_price: bid.amount,
                            auction_time: bid.bid_time * 1000,
                            ..Default::default()
                        },
                    );
                }
                state_infos.insert(
                    zone_id,
                    TerritoryWarsAuctionStateInfo {
                        state_id: zone_id,
                        guild_infos,
                    },
                );
            }
            self.send_game(
                session_id,
                msg_id::TERRITORY_AUCTION_QUERY_LEGACY,
                &GetTerritoryWarsAuctionInfoResp {
                    result: 0,
                    info: Some(ro3_proto::romsg::TerritoryWarsAuctionInfo { state_infos }),
                },
            );
        } else {
            let _ = TerritoryAuctionQueryReq::decode(body)
                .map_err(|_| "bad territory auction query")?;
            let Some((round_id, _)) = self.ensure_auction_round().await else {
                self.send_game(
                    session_id,
                    msg_id::COMMON_ERROR,
                    &CommonErrorNtf {
                        error_code: 6121,
                        ..Default::default()
                    },
                );
                return Ok(());
            };
            let settled = self
                .territory_store
                .auction_round(round_id)
                .await
                .ok()
                .flatten()
                .is_some_and(|round| round.settled);
            self.send_auction_ranks(session_id, round_id, settled).await;
        }
        Ok(())
    }

    fn auto_bid_delay(&self, style: i32) -> i64 {
        let key = match style {
            1 => "TerritoryAuctionAutoBidDelayAggressive",
            2 => "TerritoryAuctionAutoBidDelaySteady",
            _ => "TerritoryAuctionAutoBidDelayStealth",
        };
        self.world_data
            .data()
            .table("PublicParamConfig")
            .get(key)
            .and_then(serde_json::Value::as_array)
            .filter(|range| range.len() == 2)
            .map(|range| {
                let low = range[0].as_i64().unwrap_or(1).max(1);
                let high = range[1].as_i64().unwrap_or(low).max(low);
                low + (crate::now_secs() as i64).rem_euclid(high - low + 1)
            })
            .unwrap_or(5)
    }

    async fn send_auto_bid(&self, session_id: u64, round_id: i64, guild_id: i64) {
        let plan = self
            .territory_store
            .auto_bid(round_id, guild_id)
            .await
            .ok()
            .flatten();
        let notice = plan.map_or_else(TerritoryAutoBidSettingChangeNtf::default, |plan| {
            TerritoryAutoBidSettingChangeNtf {
                zone_id: plan.zone_id,
                is_active: plan.state,
                initial_bid: plan.initial_bid,
                max_bid: plan.max_bid,
                style: plan.style,
            }
        });
        self.send_game(session_id, msg_id::TERRITORY_AUTO_BID_NOTIFY, &notice);
    }

    async fn notify_auto_guild(&self, round_id: i64, guild_id: i64) {
        let members = self.guild_store.members(guild_id).await.unwrap_or_default();
        for member in members {
            if let Some(session) = self.role_owner.get(&member.role_id) {
                self.send_auto_bid(*session, round_id, guild_id).await;
            }
        }
    }

    pub(crate) async fn territory_auto_bid_set(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = TerritoryAutoBidSetReq::decode(body).map_err(|_| "bad territory auto bid")?;
        let Some((round_id, final_end)) = self.ensure_auction_round().await else {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6121,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        self.territory_auction_rounds.insert(round_id);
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
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6001,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        let rights = self.guild_store.rights(guild.id).await.unwrap_or_default();
        if member.official != 1
            && !rights
                .iter()
                .any(|(right, officials)| *right == 25 && officials.contains(&member.official))
        {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 1204,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        let members = self.guild_store.members(guild.id).await.unwrap_or_default();
        if (members.len() as i64)
            < public_param(
                self.world_data.data(),
                "TerritoryAuctionMinGuildMemberCount",
                20,
            )
        {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6129,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        let bids = self
            .territory_store
            .auction_bids(round_id)
            .await
            .unwrap_or_default();
        let zone_valid = bids.iter().any(|bid| bid.zone_id == req.zone_id)
            || self
                .world_data
                .data()
                .table("GVGWarZoneConfig")
                .values()
                .any(|row| {
                    int(row, "_iID") as i32 == req.zone_id
                        && int(row, "_iType") as i32 == self.auction_zone_type(round_id)
                });
        let code = if crate::now_secs() as i64 >= final_end {
            6127
        } else if !zone_valid {
            6035
        } else if bids
            .iter()
            .any(|bid| bid.guild_id == guild.id && bid.occupier)
        {
            6126
        } else if bids
            .iter()
            .any(|bid| bid.guild_id == guild.id && bid.zone_id != req.zone_id)
        {
            6123
        } else if req.initial_bid
            < public_param(self.world_data.data(), "TerritoryAuctionMinBidCost", 1000)
        {
            6125
        } else if req.max_bid <= 0
            || req.max_bid as i128 * 10_000
                < req.initial_bid as i128
                    * public_param(
                        self.world_data.data(),
                        "TerritoryAuctionMaxBidMinMultiplier",
                        20_000,
                    ) as i128
        {
            6130
        } else if !(1..=3).contains(&req.style) {
            crate::ERROR_PARAMETER
        } else {
            0
        };
        if code != 0 {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: code,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        let next = crate::now_secs() as i64 + self.auto_bid_delay(req.style);
        if self
            .territory_store
            .set_auto_bid(
                round_id,
                guild.id,
                req.zone_id,
                req.initial_bid,
                req.max_bid,
                req.style,
                1,
                next,
                role_id,
            )
            .await
            .is_err()
        {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6128,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        self.send_game(
            session_id,
            msg_id::TERRITORY_AUTO_BID_SET,
            &TerritoryAutoBidSetRes {},
        );
        self.notify_auto_guild(round_id, guild.id).await;
        Ok(())
    }

    pub(crate) async fn territory_auto_bid_cancel(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req =
            TerritoryAutoBidCancelReq::decode(body).map_err(|_| "bad territory auto bid cancel")?;
        let Some((round_id, _)) = self.ensure_auction_round().await else {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6121,
                    ..Default::default()
                },
            );
            return Ok(());
        };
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
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6001,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        let rights = self.guild_store.rights(guild.id).await.unwrap_or_default();
        if member.official != 1
            && !rights
                .iter()
                .any(|(right, officials)| *right == 25 && officials.contains(&member.official))
        {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 1204,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        if let Some(plan) = self
            .territory_store
            .auto_bid(round_id, guild.id)
            .await
            .ok()
            .flatten()
        {
            if plan.zone_id == req.zone_id {
                let _ = self
                    .territory_store
                    .set_auto_bid(
                        round_id,
                        guild.id,
                        req.zone_id,
                        plan.initial_bid,
                        plan.max_bid,
                        plan.style,
                        0,
                        plan.next_bid,
                        plan.creator,
                    )
                    .await;
            }
        }
        self.send_game(
            session_id,
            msg_id::TERRITORY_AUTO_BID_CANCEL,
            &TerritoryAutoBidCancelRes {},
        );
        self.notify_auto_guild(round_id, guild.id).await;
        Ok(())
    }

    pub(crate) async fn territory_auto_bid_query(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let _ =
            TerritoryAutoBidQueryReq::decode(body).map_err(|_| "bad territory auto bid query")?;
        let Some((round_id, _)) = self.ensure_auction_round().await else {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6121,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        let guild_id = if let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        {
            self.guild_store
                .for_role(role_id)
                .await
                .ok()
                .flatten()
                .map_or(0, |(guild, _)| guild.id)
        } else {
            0
        };
        self.send_auto_bid(session_id, round_id, guild_id).await;
        Ok(())
    }

    pub(crate) async fn process_territory_auto_bids(&mut self) {
        let now = crate::now_secs() as i64;
        let due = self
            .territory_store
            .due_auto_bids(now)
            .await
            .unwrap_or_default();
        for plan in due {
            let members = self
                .guild_store
                .members(plan.guild_id)
                .await
                .unwrap_or_default();
            let rights = self
                .guild_store
                .rights(plan.guild_id)
                .await
                .unwrap_or_default();
            let creator = members.iter().find(|member| member.role_id == plan.creator);
            let permitted = creator.is_some_and(|member| {
                member.official == 1
                    || rights.iter().any(|(right, officials)| {
                        *right == 25 && officials.contains(&member.official)
                    })
            }) && (members.len() as i64)
                >= public_param(
                    self.world_data.data(),
                    "TerritoryAuctionMinGuildMemberCount",
                    20,
                );
            if !permitted {
                let _ = self
                    .territory_store
                    .set_auto_bid(
                        plan.round_id,
                        plan.guild_id,
                        plan.zone_id,
                        plan.initial_bid,
                        plan.max_bid,
                        plan.style,
                        2,
                        now + self.auto_bid_delay(plan.style),
                        plan.creator,
                    )
                    .await;
                self.notify_auto_guild(plan.round_id, plan.guild_id).await;
                continue;
            }
            let minimum = self
                .auction_minimum(plan.round_id, plan.zone_id, plan.guild_id, false)
                .await;
            let bids = self
                .territory_store
                .auction_bids(plan.round_id)
                .await
                .unwrap_or_default();
            let observed = bids
                .iter()
                .find(|bid| bid.guild_id == plan.guild_id && bid.zone_id == plan.zone_id)
                .map_or(0, |bid| bid.amount);
            let mut amount = plan.initial_bid.max(minimum);
            if let Some(steps) = self
                .world_data
                .data()
                .table("PublicParamConfig")
                .get("TerritoryAuctionAutoBidSteps")
                .and_then(serde_json::Value::as_array)
            {
                if let Some(step) = steps
                    .iter()
                    .filter_map(serde_json::Value::as_i64)
                    .find(|step| *step >= amount && *step <= plan.max_bid)
                {
                    amount = step;
                }
            }
            let result = if amount > plan.max_bid {
                Err(ro3_db::DbError::Rejected)
            } else {
                self.territory_store
                    .place_auction_bid(
                        plan.round_id,
                        plan.zone_id,
                        plan.guild_id,
                        amount,
                        observed,
                        now,
                        minimum,
                        false,
                    )
                    .await
            };
            let state = if result.is_ok() { 1 } else { 2 };
            let next = now + self.auto_bid_delay(plan.style);
            let _ = self
                .territory_store
                .set_auto_bid(
                    plan.round_id,
                    plan.guild_id,
                    plan.zone_id,
                    plan.initial_bid,
                    plan.max_bid,
                    plan.style,
                    state,
                    next,
                    plan.creator,
                )
                .await;
            if result.is_ok() {
                self.broadcast_auction_ranks(plan.round_id, false).await;
            }
            self.notify_auto_guild(plan.round_id, plan.guild_id).await;
        }
    }

    fn territory_capacity(&self, zone_id: i32) -> i64 {
        let scene = self.territory_queue_scene(zone_id);
        self.world_data
            .data()
            .row("DungeonConfig", scene)
            .map(|row| {
                let limit = ro3_data::int(row, "_iRoleCntLimit");
                if limit > 0 {
                    limit
                } else {
                    200
                }
            })
            .unwrap_or(200)
    }

    fn territory_instance_in_room(&self, instance_id: i64) -> i64 {
        self.sessions
            .values()
            .filter(|session| {
                session
                    .role
                    .as_ref()
                    .is_some_and(|role| role.instance_id == instance_id)
            })
            .count() as i64
    }

    fn territory_available_instance(&self, zone_id: i32, scene: i64) -> Option<i64> {
        reusable_territory_instance(
            self.territory_instances
                .iter()
                .map(|(&instance_id, instance)| (instance_id, instance)),
            zone_id,
            scene,
            self.territory_capacity(zone_id),
            crate::now_secs() as i64,
            |instance_id| self.territory_instance_in_room(instance_id),
        )
    }

    fn territory_admission_ready(&self, zone_id: i32, scene: i64) -> bool {
        let now = crate::now_secs() as i64;
        let capacity = self.territory_capacity(zone_id);
        let mut has_active_instance = false;
        for (instance_id, instance) in &self.territory_instances {
            if instance.zone_id != zone_id
                || instance.scene != scene
                || instance.settled
                || instance.start_time > now
                || instance.end_time <= now
            {
                continue;
            }
            has_active_instance = true;
            if self.territory_instance_in_room(*instance_id) < capacity {
                return true;
            }
        }
        !has_active_instance
    }

    fn territory_objective(
        &self,
        zone_id: i32,
        scene: i64,
    ) -> Option<(i32, i64, ro3_data::SpawnPoint)> {
        let row = self
            .world_data
            .data()
            .table("GVGWarZoneConfig")
            .values()
            .find(|row| int(row, "_iID") as i32 == zone_id)?;
        let npc_id = int(row, "_iNPCID") as i32;
        let npc_id = if npc_id > 0 { npc_id } else { 4905101 };
        let _template = ro3_data::MonsterTemplate::resolve(self.world_data.data(), npc_id)?;
        let map = self.world_data.map(scene);
        let configured = int(row, "_iDungeonPointID");
        let point_id = if configured > 0 && map.points.contains_key(&configured) {
            configured
        } else if map.points.contains_key(&33) {
            33
        } else {
            return None;
        };
        let point = map.points.get(&point_id)?;
        Some((
            npc_id,
            point_id,
            ro3_data::SpawnPoint {
                id: point_id.clamp(0, i32::MAX as i64) as i32,
                x: point.x,
                y: point.y,
                z: point.z,
                face: point.face,
                config_id: npc_id,
            },
        ))
    }

    pub(crate) async fn admit_territory(
        &mut self,
        session_id: u64,
        zone_id: i32,
        scene: i64,
        end_time: i64,
        guild_ids: Vec<i64>,
        owner: i64,
    ) -> Result<(), String> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        if role.instance_id != 0 || role.scene_loading || role.dead {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: crate::ERROR_PARAMETER,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        let Some((npc_id, point_id, _)) = self.territory_objective(zone_id, scene) else {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6035,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        let raw = self
            .roles
            .load_dungeon_state(role.row.id)
            .await
            .map_err(|error| error.to_string())?;
        let mut state = match raw.as_deref() {
            Some(bytes) => {
                crate::dungeons::DungeonState::decode(bytes).map_err(|error| error.to_string())?
            }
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
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6035,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        if let Some(instance_id) = self.territory_available_instance(zone_id, scene) {
            if let Some(instance) = self.territory_instances.get_mut(&instance_id) {
                for guild_id in guild_ids {
                    if !instance.guild_ids.contains(&guild_id) {
                        instance.guild_ids.push(guild_id);
                    }
                }
            }
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &ro3_proto::romsg::EnterDungeonRsp { result: 0 },
            );
            self.cross_map_travel(session_id, scene, point, instance_id);
            return Ok(());
        }
        self.next_instance_id = self.next_instance_id.saturating_add(1);
        let instance_id = self.next_instance_id;
        let start_time = crate::now_secs() as i64;
        let phase = current_stage_at(
            self.world_data.data(),
            start_time,
            self.config.server_open_time_secs as i64,
            self.config.utc_offset_seconds,
        )
        .map(|(stage_type, _, _, _, _)| match stage_type {
            5 | 6 => 1,
            9 | 10 => 2,
            13 | 14 => 3,
            _ => 0,
        })
        .unwrap_or(0);
        self.instance_started_ms
            .insert(instance_id, crate::now_ms());
        self.territory_instances.insert(
            instance_id,
            TerritoryInstance {
                zone_id,
                scene,
                start_time,
                end_time,
                owner,
                guild_ids,
                npc_id,
                point_id,
                objective_uid: None,
                phase,
                fields_spawned: false,
                fields: Vec::new(),
                scores: std::collections::HashMap::new(),
                role_stats: std::collections::HashMap::new(),
                last_capture_tick: crate::now_ms() as i64,
                settled: false,
            },
        );
        self.hydrate_war_machine_room(instance_id).await;
        self.send_game(
            session_id,
            msg_id::DUNGEON_ENTER,
            &ro3_proto::romsg::EnterDungeonRsp { result: 0 },
        );
        self.cross_map_travel(session_id, scene, point, instance_id);
        Ok(())
    }

    pub(crate) async fn territory_base_info(
        &self,
        scene: i64,
        instance_id: i64,
    ) -> Option<ro3_proto::romsg::DungeonBaseInfoNotify> {
        let instance = self.territory_instances.get(&instance_id)?;
        let zone_type = self
            .world_data
            .data()
            .table("GVGWarZoneConfig")
            .values()
            .find(|row| int(row, "_iID") as i32 == instance.zone_id)
            .map_or(0, |row| int(row, "_iType") as i32);
        let request = if zone_type == 1 {
            ro3_proto::romsg::TerritoryWarsGetMapDataReq {
                zone_ids: vec![instance.zone_id],
                ..Default::default()
            }
        } else {
            ro3_proto::romsg::TerritoryWarsGetMapDataReq {
                state_ids: vec![instance.zone_id as i64],
                ..Default::default()
            }
        };
        let map_data = self.territory_map_data(&request).await;
        let mut guild_ids = std::collections::HashMap::new();
        let mut guild_infos = std::collections::HashMap::new();
        for guild_id in &instance.guild_ids {
            guild_ids.insert(*guild_id, *guild_id);
            if let Some(snapshot) = self.guild_snapshot(*guild_id).await {
                guild_infos.insert(*guild_id, snapshot);
            }
        }
        Some(ro3_proto::romsg::DungeonBaseInfoNotify {
            dungeon_entry: scene,
            dungeon_id: instance_id,
            stage: 2,
            level: 99,
            init_data: Some(ro3_proto::romsg::DungeonInitData {
                territory_war_init_data: Some(ro3_proto::romsg::TerritoryWarsInitData {
                    map_data: Some(map_data),
                    guild_ids,
                    guild_infos,
                    end_time: instance.end_time * 1000,
                    point_war_zone_id_guild: std::collections::HashMap::from([(
                        instance.zone_id as i64,
                        instance.owner,
                    )]),
                }),
                ..Default::default()
            }),
            stage_module_data: Some(ro3_proto::romsg::DungeonStageModuleData {
                map_state: 2,
                stage: 2,
                map_state_start_time: instance.start_time * 1000,
                map_state_end_time: instance.end_time * 1000,
                stage_start_time: instance.start_time * 1000,
                stage_end_time: instance.end_time * 1000,
                ..Default::default()
            }),
            change_type: ro3_proto::romsg::dungeon_base_info_notify::EChangeType::All as i32,
            ..Default::default()
        })
    }

    pub(crate) fn ensure_territory_objective(&mut self, instance_id: i64) {
        let Some(instance) = self.territory_instances.get(&instance_id) else {
            return;
        };
        let npc_id = instance.npc_id;
        let point_id = instance.point_id;
        let scene = instance.scene;
        let phase = instance.phase;
        let crystal_spawned = instance.objective_uid.is_some();
        let fields_spawned = instance.fields_spawned;
        let Some(template) = ro3_data::MonsterTemplate::resolve(self.world_data.data(), npc_id)
        else {
            return;
        };
        if !crystal_spawned {
            let Some(point) = self.world_data.map(scene).points.get(&point_id).copied() else {
                return;
            };
            let spawn = ro3_data::SpawnPoint {
                id: point_id.clamp(0, i32::MAX as i64) as i32,
                x: point.x,
                y: point.y,
                z: point.z,
                face: point.face,
                config_id: npc_id,
            };
            let unit = self.spawn_monster(scene, instance_id, template.clone(), spawn, -1, 0);
            if let Some(instance) = self.territory_instances.get_mut(&instance_id) {
                instance.objective_uid = Some(unit.uid);
            }
        }
        if phase < 2 || fields_spawned {
            return;
        }
        let map = self.world_data.map(scene);
        let center = map
            .points
            .get(&point_id)
            .copied()
            .unwrap_or(ro3_data::MapPoint {
                x: 0.0,
                y: 0.0,
                z: 0.0,
                face: 0.0,
            });
        let offsets = [(20.0, 0.0), (-20.0, 0.0), (0.0, 20.0), (0.0, -20.0)];
        let mut spawned = Vec::new();
        for (index, (dx, dz)) in offsets.into_iter().enumerate() {
            let field_point_id = 100 + index as i64;
            let point = if let Some(point) = map.points.get(&field_point_id).copied() {
                point
            } else {
                let x = center.x + dx;
                let z = center.z + dz;
                let grounded = map
                    .nav
                    .as_ref()
                    .and_then(|nav| nav.nearest_walkable(x, z, center.y, 8))
                    .unwrap_or([x, center.y, z]);
                ro3_data::MapPoint {
                    x: grounded[0],
                    y: grounded[1],
                    z: grounded[2],
                    face: 0.0,
                }
            };
            let spawn = ro3_data::SpawnPoint {
                id: field_point_id as i32,
                x: point.x,
                y: point.y,
                z: point.z,
                face: point.face,
                config_id: npc_id,
            };
            let unit = self.spawn_monster(scene, instance_id, template.clone(), spawn, -1, 0);
            spawned.push(TerritoryFieldObjective {
                uid: unit.uid,
                point_id: field_point_id,
                owner_guild: 0,
                challenger_guild: 0,
                progress: 0,
            });
        }
        if let Some(instance) = self.territory_instances.get_mut(&instance_id) {
            instance.fields = spawned;
            instance.fields_spawned = true;
        }
    }

    pub(crate) fn record_territory_stat(
        &mut self,
        instance_id: i64,
        role_id: i64,
        kind: u8,
        amount: i64,
    ) {
        if amount <= 0 {
            return;
        }
        let Some(instance) = self.territory_instances.get_mut(&instance_id) else {
            return;
        };
        let stats = instance.role_stats.entry(role_id).or_default();
        match kind {
            0 => stats.damage = stats.damage.saturating_add(amount),
            1 => stats.taken = stats.taken.saturating_add(amount),
            2 => stats.cure = stats.cure.saturating_add(amount),
            3 => stats.kills = stats.kills.saturating_add(amount),
            4 => stats.deaths = stats.deaths.saturating_add(amount),
            _ => {}
        }
    }

    pub(crate) async fn handle_territory_objective_kill(
        &mut self,
        role_id: i64,
        monster_uid: i64,
    ) -> bool {
        if self.capture_territory_objective(role_id, monster_uid).await {
            return true;
        }
        let found = self
            .territory_instances
            .iter()
            .find_map(|(instance_id, instance)| {
                instance
                    .fields
                    .iter()
                    .any(|field| field.uid == monster_uid)
                    .then_some(*instance_id)
            });
        let Some(instance_id) = found else {
            return false;
        };
        let Ok(Some((guild, _))) = self.guild_store.for_role(role_id).await else {
            return false;
        };
        if let Some(instance) = self.territory_instances.get_mut(&instance_id) {
            *instance.scores.entry(guild.id).or_default() += 1;
            instance.fields.retain(|field| field.uid != monster_uid);
            let stats = instance.role_stats.entry(role_id).or_default();
            stats.kills += 1;
            stats.score += 1;
        }
        true
    }

    async fn territory_statistics(
        &self,
        instance_id: i64,
    ) -> std::collections::HashMap<i64, ro3_proto::romsg::SceneStatisticsInfo> {
        let Some(instance) = self.territory_instances.get(&instance_id) else {
            return std::collections::HashMap::new();
        };
        let scene = instance.scene;
        let stats = instance.role_stats.clone();
        let mut roles = std::collections::HashMap::new();
        for (role_id, stats) in stats {
            let session = self
                .role_owner
                .get(&role_id)
                .and_then(|session_id| self.sessions.get(session_id));
            let live = session.and_then(|session| session.role.as_ref());
            let stored = if live.is_none() {
                self.roles.get(role_id).await.ok().flatten()
            } else {
                None
            };
            let name = live
                .map(|role| role.row.name.clone())
                .or_else(|| stored.as_ref().map(|role| role.name.clone()))
                .unwrap_or_default();
            let career = live.map_or(stored.as_ref().map_or(0, |role| role.career), |role| {
                role.row.career
            });
            let guild_id = self
                .guild_store
                .for_role(role_id)
                .await
                .ok()
                .flatten()
                .map_or(0, |(guild, _)| guild.id);
            let mut extra_data = std::collections::HashMap::new();
            for (key, value) in [
                (1001001, stats.damage),
                (1001002, stats.taken),
                (1001003, stats.cure),
                (1021005, stats.deaths),
                (1021006, stats.kills),
            ] {
                extra_data.insert(
                    key,
                    ro3_proto::romsg::ExtraValueData {
                        long_value: value,
                        ..Default::default()
                    },
                );
            }
            for (key, value) in self.machinery_statistics_extra(instance_id, role_id) {
                extra_data.insert(
                    key,
                    ro3_proto::romsg::ExtraValueData {
                        long_value: value,
                        ..Default::default()
                    },
                );
            }
            roles.insert(
                role_id,
                ro3_proto::romsg::RoleStatisticsInfo {
                    base_info: Some(ro3_proto::romsg::StatisticsRoleBaseInfo {
                        id: role_id,
                        area: 1,
                        name,
                        job: career,
                        guild_id,
                        ..Default::default()
                    }),
                    total_damage: stats.damage,
                    total_be_damage: stats.taken,
                    total_cure: stats.cure,
                    totalscore: stats.kills,
                    extra_data,
                    ..Default::default()
                },
            );
        }
        std::collections::HashMap::from([(
            instance_id,
            ro3_proto::romsg::SceneStatisticsInfo {
                scene_id: scene,
                dungeon_id: scene.clamp(0, i32::MAX as i64) as i32,
                role_statistics: roles,
                ..Default::default()
            },
        )])
    }

    pub(crate) async fn deliver_territory_rewards(&mut self, role_id: i64) {
        let pending = self
            .territory_store
            .pending_territory_rewards(role_id)
            .await
            .unwrap_or_default();
        for reward in pending {
            let Ok(payload) =
                serde_json::from_slice::<ro3_db::TerritoryRewardPayload>(&reward.payload)
            else {
                continue;
            };
            let Ok(Some(current_row)) = self.roles.get(role_id).await else {
                continue;
            };
            let Ok(mut current_items) = self.roles.load_items(role_id).await else {
                continue;
            };
            let Ok(mut current_currency) = self.roles.load_currency(role_id).await else {
                continue;
            };
            let (level, exp, job_level, job_exp) = if payload.delta_version >= 1 {
                let grants = payload
                    .rewards
                    .iter()
                    .map(|(entry, count)| (i64::from(*entry), *count))
                    .collect::<Vec<_>>();
                crate::grant_items(
                    self.world_data.data(),
                    &mut current_items,
                    &mut current_currency,
                    &grants,
                );
                let progress = self.world_data.data().apply_exp_on_day(
                    current_row.career,
                    ro3_data::progress::Progress {
                        level: current_row.level,
                        exp: current_row.exp,
                        job_level: current_row.job_level,
                        job_exp: current_row.job_exp,
                    },
                    payload.granted_exp,
                    payload.granted_job_exp,
                    ro3_data::GameData::server_day(
                        self.config.server_open_time_secs,
                        crate::now_secs(),
                    ),
                );
                (
                    progress.level,
                    progress.exp,
                    progress.job_level,
                    progress.job_exp,
                )
            } else {
                (
                    payload.level,
                    payload.exp,
                    payload.job_level,
                    payload.job_exp,
                )
            };
            let next_payload = ro3_db::TerritoryRewardPayload {
                level,
                exp,
                job_level,
                job_exp,
                items: current_items,
                currency: current_currency,
                ..payload.clone()
            };
            if self
                .roles
                .save_territory_reward(
                    reward.zone_id,
                    reward.instance_id,
                    role_id,
                    next_payload.clone(),
                )
                .await
                .is_err()
            {
                continue;
            }
            if let Some(session_id) = self.role_owner.get(&role_id).copied() {
                if let Some(role) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    role.row.level = level;
                    role.row.exp = exp;
                    role.row.job_level = job_level;
                    role.row.job_exp = job_exp;
                    role.items = next_payload.items;
                    role.currency = next_payload.currency;
                }
                self.send_items_sync(session_id).await;
                self.send_base_info_sync(session_id);
            }
        }
    }

    pub(crate) async fn recover_territory_rewards(&mut self, session_id: u64) {
        if let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        {
            self.deliver_territory_rewards(role_id).await;
        }
    }

    async fn territory_settlement_rewards(
        &mut self,
        instance_id: i64,
        winner_guild: i64,
    ) -> Vec<(i64, ro3_db::TerritoryRewardPayload)> {
        let Some(instance) = self.territory_instances.get(&instance_id) else {
            return Vec::new();
        };
        let phase = instance.phase;
        let stats = instance.role_stats.clone();
        let members = self
            .sessions
            .iter()
            .filter_map(|(session_id, session)| {
                let role = session.role.as_ref()?;
                (role.instance_id == instance_id).then_some((*session_id, role.clone()))
            })
            .collect::<Vec<_>>();
        let data = self.world_data.data().clone();
        let open_day =
            ro3_data::GameData::server_day(self.config.server_open_time_secs, crate::now_secs())
                .min(i32::MAX as i64) as i32;
        let occupy_award = public_param(&data, "TerritoryStrongHoldOccupyAuctionAward", 1001006);
        let join_award = public_param(&data, "TerritoryStrongHoldJoinAuctionAward", 1001006);
        let mut ranked = members
            .iter()
            .map(|(_, role)| role.row.id)
            .collect::<Vec<_>>();
        ranked.sort_by(|a, b| {
            let left = stats.get(a).cloned().unwrap_or_default();
            let right = stats.get(b).cloned().unwrap_or_default();
            right
                .score
                .cmp(&left.score)
                .then(right.damage.cmp(&left.damage))
                .then(a.cmp(b))
        });
        let mut rewards = Vec::new();
        for (_, role) in &members {
            let member_guild = self
                .guild_store
                .for_role(role.row.id)
                .await
                .ok()
                .flatten()
                .map_or(0, |(guild, _)| guild.id);
            let award_id = if winner_guild > 0 && member_guild == winner_guild {
                occupy_award
            } else {
                join_award
            };
            if award_id <= 0 {
                continue;
            }
            let Ok(mut reward) =
                crate::progression::reward(&data, role, award_id, i64::from(open_day))
            else {
                tracing::warn!(
                    role_id = role.row.id,
                    award_id,
                    "territory reward resolution failed"
                );
                continue;
            };
            let mut next_role = role.clone();
            apply_territory_reward(&mut next_role, &reward);
            let mut granted_exp = reward.granted_exp;
            let mut granted_job_exp = reward.granted_job_exp;
            let rank = ranked
                .iter()
                .position(|candidate| *candidate == role.row.id)
                .map_or(i32::MAX, |index| index as i32 + 1);
            if let Some(primary) = rank_award(&data, "SiegeSettlementPrimaryAward", rank) {
                if let Ok(extra) =
                    crate::progression::reward(&data, &next_role, primary, i64::from(open_day))
                {
                    granted_exp = granted_exp.saturating_add(extra.granted_exp);
                    granted_job_exp = granted_job_exp.saturating_add(extra.granted_job_exp);
                    apply_territory_reward(&mut next_role, &extra);
                    reward = extra;
                }
            }
            if winner_guild > 0 && member_guild == winner_guild && phase >= 2 {
                if let Some(senior) = rank_award(&data, "SiegeSettlementSeniorAward", rank) {
                    if let Ok(extra) =
                        crate::progression::reward(&data, &next_role, senior, i64::from(open_day))
                    {
                        granted_exp = granted_exp.saturating_add(extra.granted_exp);
                        granted_job_exp = granted_job_exp.saturating_add(extra.granted_job_exp);
                        apply_territory_reward(&mut next_role, &extra);
                        reward = extra;
                    }
                }
            }
            let mut before = std::collections::BTreeMap::<i32, i64>::new();
            for item in &role.items {
                *before.entry(item.entry).or_default() += i64::from(item.stack);
            }
            for (entry, amount) in &role.currency {
                *before.entry(*entry).or_default() += *amount;
            }
            let mut after = std::collections::BTreeMap::<i32, i64>::new();
            for item in &reward.items {
                *after.entry(item.entry).or_default() += i64::from(item.stack);
            }
            for (entry, amount) in &reward.currency {
                *after.entry(*entry).or_default() += *amount;
            }
            let reward_deltas = after
                .into_iter()
                .filter_map(|(entry, amount)| {
                    let delta = amount.saturating_sub(before.get(&entry).copied().unwrap_or(0));
                    (delta > 0).then_some((entry, delta))
                })
                .collect();
            rewards.push((
                role.row.id,
                ro3_db::TerritoryRewardPayload {
                    delta_version: 1,
                    rewards: reward_deltas,
                    granted_exp,
                    granted_job_exp,
                    level: reward.level,
                    exp: reward.exp,
                    job_level: reward.job_level,
                    job_exp: reward.job_exp,
                    items: reward.items,
                    currency: reward.currency,
                },
            ));
        }
        rewards
    }

    async fn publish_territory_settlement(
        &mut self,
        instance_id: i64,
        winner_guild: i64,
        now: i64,
    ) {
        let Some(instance) = self.territory_instances.get(&instance_id) else {
            return;
        };
        let scene = instance.scene;
        let start_time = instance.start_time;
        let mut scores = instance.scores.clone();
        if winner_guild > 0 {
            scores.entry(winner_guild).or_default();
        }
        let mut score_rows = scores.into_iter().collect::<Vec<_>>();
        score_rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut result_param = Vec::with_capacity(score_rows.len() * 2);
        for (guild_id, score) in score_rows {
            result_param.push(guild_id);
            result_param.push(score);
        }
        let notify = TerritoryWarsMapDataNotify {
            data: Some(
                self.territory_map_data(&ro3_proto::romsg::TerritoryWarsGetMapDataReq::default())
                    .await,
            ),
        };
        for session_id in self.sessions.keys().copied().collect::<Vec<_>>() {
            self.send_game(session_id, msg_id::TERRITORY_MAP_NOTIFY, &notify);
        }
        let result = ro3_proto::romsg::TerritoryWarsDungeonResultNotify {
            common_result_info: Some(ro3_proto::romsg::DungeonResultInfo {
                first_result_type: 1,
                second_result_type: 1,
                result: i32::from(winner_guild > 0),
                win_entity_id: winner_guild,
                statistics_id: instance_id,
                scene_statistics: self.territory_statistics(instance_id).await,
                dungeon_id: scene.clamp(0, i32::MAX as i64) as i32,
                statistics_time: now * 1000,
                dungeon_start_timestamp: start_time * 1000,
                result_param,
                ..Default::default()
            }),
        };
        let members = self
            .sessions
            .iter()
            .filter_map(|(session_id, session)| {
                let role = session.role.as_ref()?;
                (role.instance_id == instance_id).then_some(*session_id)
            })
            .collect::<Vec<_>>();
        for session_id in members {
            self.send_game(session_id, msg_id::TERRITORY_RESULT_NOTIFY, &result);
        }
    }

    async fn settle_territory_timeout(&mut self, instance_id: i64) -> bool {
        let Some(instance) = self.territory_instances.get(&instance_id) else {
            return false;
        };
        if instance.settled {
            return true;
        }
        let zone_id = instance.zone_id;
        let incumbent = instance.owner;
        let round = instance.phase;
        let guild_ids = instance.guild_ids.clone();
        let scores = instance.scores.clone();
        let winner = territory_timeout_winner(round, incumbent, &guild_ids, &scores);
        let rewards = self.territory_settlement_rewards(instance_id, winner).await;
        let persisted = self
            .territory_store
            .settle_with_rewards(
                zone_id,
                instance_id,
                (winner > 0).then_some(winner),
                rewards,
                crate::now_secs() as i64,
            )
            .await;
        if let Err(error) = persisted {
            tracing::warn!(instance_id, %error, "territory timeout settlement failed");
            return false;
        }
        let members = self
            .sessions
            .values()
            .filter_map(|session| {
                let role = session.role.as_ref()?;
                (role.instance_id == instance_id).then_some(role.row.id)
            })
            .collect::<Vec<_>>();
        for role_id in members {
            self.deliver_territory_rewards(role_id).await;
        }
        if let Some(instance) = self.territory_instances.get_mut(&instance_id) {
            if winner > 0 {
                instance.owner = winner;
            }
            instance.settled = true;
        }
        self.publish_territory_settlement(instance_id, winner, crate::now_secs() as i64)
            .await;
        true
    }

    pub(crate) async fn capture_territory_objective(
        &mut self,
        role_id: i64,
        monster_uid: i64,
    ) -> bool {
        let instance_id = self
            .territory_instances
            .iter()
            .find_map(|(instance_id, instance)| {
                (instance.objective_uid == Some(monster_uid) && !instance.settled)
                    .then_some(*instance_id)
            });
        let Some(instance_id) = instance_id else {
            return false;
        };
        let Ok(Some((guild, _))) = self.guild_store.for_role(role_id).await else {
            return false;
        };
        let Some(instance) = self.territory_instances.get(&instance_id) else {
            return false;
        };
        let zone_id = instance.zone_id;
        let rewards = self
            .territory_settlement_rewards(instance_id, guild.id)
            .await;
        if self
            .territory_store
            .capture_with_rewards(
                zone_id,
                instance_id,
                guild.id,
                rewards,
                crate::now_secs() as i64,
            )
            .await
            .is_err()
        {
            return false;
        }
        let members = self
            .sessions
            .values()
            .filter_map(|session| {
                let role = session.role.as_ref()?;
                (role.instance_id == instance_id).then_some(role.row.id)
            })
            .collect::<Vec<_>>();
        for member_role in members {
            self.deliver_territory_rewards(member_role).await;
        }
        if let Some(instance) = self.territory_instances.get_mut(&instance_id) {
            instance.owner = guild.id;
            instance.settled = true;
            let stats = instance.role_stats.entry(role_id).or_default();
            stats.kills += 1;
            stats.score += 1;
        }
        self.publish_territory_settlement(instance_id, guild.id, crate::now_secs() as i64)
            .await;
        true
    }

    fn territory_queue_scene(&self, zone_id: i32) -> i64 {
        self.world_data
            .data()
            .table("GVGWarZoneConfig")
            .values()
            .find(|row| int(row, "_iID") as i32 == zone_id)
            .map_or(0, |row| int(row, "_iDungeonID"))
    }

    async fn notify_territory_queue(&self, session_id: u64, row: &ro3_db::TerritoryQueueRow) {
        let ahead = self
            .territory_store
            .territory_queue_zone(row.zone_id)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|other| (other.joined, other.role_id) < (row.joined, row.role_id))
            .count() as i32;
        self.send_game(
            session_id,
            msg_id::TERRITORY_QUEUE_NOTIFY,
            &TerritoryWarQueueNotify {
                channel: 1,
                ahead_count: ahead,
                scene_entry_id: row.scene_entry,
                ..Default::default()
            },
        );
    }

    pub(crate) async fn territory_enqueue(
        &mut self,
        session_id: u64,
        zone_id: i32,
    ) -> Result<(), String> {
        let now = crate::now_secs() as i64;
        let Some((stage_type, _, _, end_time, _)) = current_stage_at(
            self.world_data.data(),
            now,
            self.config.server_open_time_secs as i64,
            self.config.utc_offset_seconds,
        ) else {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6031,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        let phase = match stage_type {
            5 | 6 => 1,
            9 | 10 => 2,
            13 | 14 => 3,
            _ => 0,
        };
        let zone_type = match phase {
            1 => 3,
            2 => 2,
            3 => 1,
            _ => 0,
        };
        let zone = self
            .world_data
            .data()
            .table("GVGWarZoneConfig")
            .values()
            .find(|row| {
                int(row, "_iID") as i32 == zone_id && int(row, "_iType") as i32 == zone_type
            });
        let Some(zone) = zone else {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6035,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        if role.dead || role.scene_loading {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: crate::ERROR_PARAMETER,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        let Some((guild, _)) = self.guild_store.for_role(role.row.id).await.unwrap_or(None) else {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6001,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        let day =
            ro3_data::GameData::server_day(self.config.server_open_time_secs, crate::now_secs());
        let round_key = day.saturating_mul(10).saturating_add(phase);
        let mut bids = self
            .territory_store
            .auction_bids(round_key)
            .await
            .unwrap_or_default();
        let target = if phase == 1 && zone_type == 3 {
            int(zone, "_iBelongID") as i32
        } else {
            zone_id
        };
        bids.retain(|bid| bid.zone_id == target);
        bids.sort_by(|a, b| {
            b.occupier
                .cmp(&a.occupier)
                .then(b.amount.cmp(&a.amount))
                .then(a.bid_time.cmp(&b.bid_time))
                .then(a.guild_id.cmp(&b.guild_id))
        });
        bids.truncate(self.auction_seat_count(round_key) as usize);
        if !bids.iter().any(|bid| bid.guild_id == guild.id) {
            self.send_game(
                session_id,
                msg_id::COMMON_ERROR,
                &CommonErrorNtf {
                    error_code: 6071,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        let scene = self.territory_queue_scene(zone_id);
        let owner = self
            .territory_store
            .owners()
            .await
            .unwrap_or_default()
            .iter()
            .find(|owner| owner.zone_id == zone_id)
            .map_or(0, |owner| owner.guild_id);
        let guild_ids = bids.into_iter().map(|bid| bid.guild_id).collect::<Vec<_>>();
        if self.territory_admission_ready(zone_id, scene) {
            self.admit_territory(session_id, zone_id, scene, end_time, guild_ids, owner)
                .await?;
            return Ok(());
        }
        let row = self
            .territory_store
            .enqueue_territory(
                role.row.id,
                zone_id,
                self.territory_queue_scene(zone_id),
                role.pos,
                now,
            )
            .await
            .map_err(|error| error.to_string())?;
        self.territory_queue_roles.insert(role.row.id);
        self.notify_territory_queue(session_id, &row).await;
        Ok(())
    }

    pub(crate) async fn territory_queue_cancel(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let _ =
            TerritoryWarQueueCancelReq::decode(body).map_err(|_| "bad territory queue cancel")?;
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        let removed = self
            .territory_store
            .remove_territory_queue(role_id)
            .await
            .map_err(|error| error.to_string())?;
        if removed {
            self.territory_queue_roles.remove(&role_id);
        }
        let result = if removed { 0 } else { crate::ERROR_PARAMETER };
        if removed {
            self.send_game(
                session_id,
                msg_id::TERRITORY_QUEUE_NOTIFY,
                &TerritoryWarQueueNotify {
                    channel: 1,
                    exit_reason: 3,
                    exit_player_id: role_id,
                    ..Default::default()
                },
            );
        }
        self.send_game(
            session_id,
            msg_id::TERRITORY_QUEUE_CANCEL,
            &TerritoryWarQueueCancelRes { result },
        );
        Ok(())
    }

    async fn exit_territory_queue(
        &mut self,
        session_id: u64,
        role_id: i64,
        reason: i32,
        scene_entry: i64,
    ) {
        let _ = self.territory_store.remove_territory_queue(role_id).await;
        self.territory_queue_roles.remove(&role_id);
        self.send_game(
            session_id,
            msg_id::TERRITORY_QUEUE_NOTIFY,
            &TerritoryWarQueueNotify {
                channel: 1,
                exit_reason: reason,
                exit_player_id: role_id,
                scene_entry_id: scene_entry,
                ..Default::default()
            },
        );
    }

    pub(crate) async fn process_territory_queue(&mut self) {
        let now = crate::now_secs() as i64;
        let roles = self
            .territory_queue_roles
            .iter()
            .copied()
            .collect::<Vec<_>>();
        for role_id in roles {
            let Ok(Some(row)) = self.territory_store.territory_queue(role_id).await else {
                self.territory_queue_roles.remove(&role_id);
                continue;
            };
            let Some(session_id) = self.role_owner.get(&role_id).copied() else {
                let _ = self.territory_store.remove_territory_queue(role_id).await;
                self.territory_queue_roles.remove(&role_id);
                continue;
            };
            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .cloned()
            else {
                self.territory_queue_roles.remove(&role_id);
                continue;
            };
            if role.dead || role.scene_loading || role.scene != row.scene_entry {
                self.exit_territory_queue(
                    session_id,
                    role_id,
                    if role.dead { 6 } else { 5 },
                    row.scene_entry,
                )
                .await;
                continue;
            }
            let dx = role.pos[0] - row.x;
            let dz = role.pos[2] - row.z;
            if dx * dx + dz * dz > 25.0 {
                if row.away_since == 0 {
                    if let Err(error) = self
                        .territory_store
                        .update_territory_queue_times(role_id, row.enter_at, now)
                        .await
                    {
                        tracing::warn!(
                            session_id,
                            role_id,
                            %error,
                            "territory queue away-time update failed"
                        );
                        continue;
                    }
                    self.send_game(
                        session_id,
                        msg_id::TERRITORY_QUEUE_AREA,
                        &TerritoryWarQueueAreaStatusNotify {
                            status: 1,
                            expire_time: (now + 5) * 1000,
                        },
                    );
                } else if now >= row.away_since + 5 {
                    self.exit_territory_queue(session_id, role_id, 7, row.scene_entry)
                        .await;
                }
            } else if row.away_since != 0 {
                if let Err(error) = self
                    .territory_store
                    .update_territory_queue_times(role_id, row.enter_at, 0)
                    .await
                {
                    tracing::warn!(
                        session_id,
                        role_id,
                        %error,
                        "territory queue return-time update failed"
                    );
                    continue;
                }
                self.send_game(
                    session_id,
                    msg_id::TERRITORY_QUEUE_AREA,
                    &TerritoryWarQueueAreaStatusNotify::default(),
                );
            }
            if row.away_since == 0 && self.territory_admission_ready(row.zone_id, row.scene_entry) {
                if row.enter_at == 0 {
                    let enter_at = now + 3;
                    if let Err(error) = self
                        .territory_store
                        .update_territory_queue_times(role_id, enter_at, row.away_since)
                        .await
                    {
                        tracing::warn!(
                            session_id,
                            role_id,
                            %error,
                            "territory queue enter-time update failed"
                        );
                        continue;
                    }
                    self.send_game(
                        session_id,
                        msg_id::TERRITORY_QUEUE_ENTER_NOTIFY,
                        &TerritoryWarQueueEnterNotify {
                            enter_time: enter_at * 1000,
                        },
                    );
                } else if now >= row.enter_at {
                    self.exit_territory_queue(session_id, role_id, 2, row.scene_entry)
                        .await;
                    if let Err(error) = self.territory_enqueue(session_id, row.zone_id).await {
                        tracing::warn!(session_id, %error, "territory queue admission failed");
                    }
                }
            } else if row.enter_at != 0 {
                if let Err(error) = self
                    .territory_store
                    .update_territory_queue_times(role_id, 0, row.away_since)
                    .await
                {
                    tracing::warn!(
                        session_id,
                        role_id,
                        %error,
                        "territory queue reset-time update failed"
                    );
                    continue;
                }
                self.notify_territory_queue(session_id, &row).await;
            }
        }
    }

    pub(crate) async fn process_territory_capture(&mut self) {
        let now = crate::now_ms() as i64;
        let instance_ids = self.territory_instances.keys().copied().collect::<Vec<_>>();
        let mut changed = false;
        for instance_id in instance_ids {
            let Some(instance) = self.territory_instances.get(&instance_id) else {
                continue;
            };
            if instance.settled {
                continue;
            }
            let elapsed = (now - instance.last_capture_tick).clamp(0, 5000);
            let fields = instance.fields.clone();
            let mut players = Vec::new();
            for session in self.sessions.values() {
                let Some(role) = session.role.as_ref() else {
                    continue;
                };
                if role.instance_id != instance_id || role.dead || role.scene_loading {
                    continue;
                }
                let guild_id = self
                    .guild_store
                    .for_role(role.row.id)
                    .await
                    .ok()
                    .flatten()
                    .map_or(0, |(guild, _)| guild.id);
                if guild_id > 0 {
                    players.push((guild_id, role.pos));
                }
            }
            let mut updates = Vec::new();
            let mut captured = Vec::new();
            for field in fields {
                let Some(unit) = self.monsters.get(&field.uid) else {
                    continue;
                };
                if unit.life != crate::MonsterLife::Alive {
                    continue;
                }
                let mut present = std::collections::HashSet::new();
                for (guild_id, pos) in &players {
                    let dx = pos[0] - unit.pos[0];
                    let dz = pos[2] - unit.pos[2];
                    if dx * dx + dz * dz <= 36.0 {
                        present.insert(*guild_id);
                    }
                }
                let mut owner = field.owner_guild;
                let mut challenger = field.challenger_guild;
                let mut progress = field.progress;
                let single_guild = (present.len() == 1)
                    .then(|| present.iter().next().copied())
                    .flatten();
                if let Some(guild_id) = single_guild {
                    if guild_id != owner {
                        if challenger != guild_id {
                            challenger = guild_id;
                            progress = 0;
                        }
                        progress = (progress + elapsed / 100).min(100);
                    }
                } else {
                    challenger = 0;
                    progress = (progress - elapsed / 200).max(0);
                }
                if progress >= 100 && challenger > 0 {
                    owner = challenger;
                    challenger = 0;
                    progress = 0;
                    captured.push((field.point_id, owner));
                }
                updates.push((field.uid, owner, challenger, progress));
            }
            if let Some(instance) = self.territory_instances.get_mut(&instance_id) {
                instance.last_capture_tick = now;
                for (uid, owner, challenger, progress) in updates {
                    if let Some(field) = instance.fields.iter_mut().find(|field| field.uid == uid) {
                        field.owner_guild = owner;
                        field.challenger_guild = challenger;
                        field.progress = progress;
                    }
                }
                for (_, guild_id) in &captured {
                    *instance.scores.entry(*guild_id).or_default() += 1;
                }
            }
            if !captured.is_empty() {
                let owners = captured
                    .into_iter()
                    .map(|(point_id, guild_id)| {
                        (point_id.clamp(0, i32::MAX as i64) as i32, guild_id)
                    })
                    .collect::<Vec<_>>();
                if self
                    .territory_store
                    .set_owners(owners, crate::now_secs() as i64)
                    .await
                    .is_ok()
                {
                    changed = true;
                }
            }
        }
        if changed {
            let notify = TerritoryWarsMapDataNotify {
                data: Some(
                    self.territory_map_data(
                        &ro3_proto::romsg::TerritoryWarsGetMapDataReq::default(),
                    )
                    .await,
                ),
            };
            for session_id in self.sessions.keys().copied().collect::<Vec<_>>() {
                self.send_game(session_id, msg_id::TERRITORY_MAP_NOTIFY, &notify);
            }
        }
    }

    pub(crate) async fn expire_territory_instances(&mut self) {
        let now = crate::now_secs() as i64;
        let due = self
            .territory_instances
            .iter()
            .filter_map(|(instance_id, instance)| {
                (instance.end_time <= now).then_some(*instance_id)
            })
            .collect::<Vec<_>>();
        for instance_id in due {
            let Some(instance) = self.territory_instances.get(&instance_id) else {
                continue;
            };
            if !instance.settled && !self.settle_territory_timeout(instance_id).await {
                continue;
            }
            let members = self
                .sessions
                .iter()
                .filter_map(|(session_id, session)| {
                    let role = session.role.as_ref()?;
                    (role.instance_id == instance_id).then_some(*session_id)
                })
                .collect::<Vec<_>>();
            for session_id in &members {
                let loading = self
                    .sessions
                    .get(session_id)
                    .and_then(|session| session.role.as_ref())
                    .is_some_and(|role| role.scene_loading);
                if !loading {
                    let _ = self
                        .leave_dungeon(
                            *session_id,
                            &ro3_proto::romsg::LeaveDungeonReq::default().encode_to_vec(),
                        )
                        .await;
                }
            }
            let remaining = self.sessions.values().any(|session| {
                session
                    .role
                    .as_ref()
                    .is_some_and(|role| role.instance_id == instance_id)
            });
            if !remaining {
                self.cleanup_instance_monsters(instance_id);
            }
        }
    }

    pub(crate) async fn send_territory_sync(&mut self, session_id: u64) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        self.refresh_guild_tech_attributes(session_id).await;
        if let Ok(Some(row)) = self.territory_store.territory_queue(role_id).await {
            self.territory_queue_roles.insert(role_id);
            self.notify_territory_queue(session_id, &row).await;
        }
        if let Some((round_id, _)) = self.ensure_auction_round().await {
            self.territory_auction_rounds.insert(round_id);
        }
        let data = self.world_data.data();
        let now = crate::now_secs() as i64;
        self.send_game(
            session_id,
            msg_id::TERRITORY_STAGE_NOTIFY,
            &stage_data_with_offset(
                data,
                now,
                self.config.server_open_time_secs as i64,
                self.config.utc_offset_seconds,
            ),
        );
        self.send_game(
            session_id,
            msg_id::TERRITORY_MAP_NOTIFY,
            &TerritoryWarsMapDataNotify {
                data: Some(
                    self.territory_map_data(&TerritoryWarsGetMapDataReq::default())
                        .await,
                ),
            },
        );
        self.send_game(
            session_id,
            msg_id::TERRITORY_GUILD_NOTIFY,
            &TerritoryWarsNotifySiegeCampChange {
                guild_data: Some(TerritoryWarsGuildData::default()),
            },
        );
    }

    pub(crate) async fn territory_map(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req =
            TerritoryWarsGetMapDataReq::decode(body).map_err(|_| "bad territory map request")?;
        if self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_none()
        {
            return Ok(());
        }
        self.send_game(
            session_id,
            msg_id::TERRITORY_MAP_QUERY,
            &TerritoryWarsGetMapDataResp {
                result: 0,
                data: Some(self.territory_map_data(&req).await),
            },
        );
        Ok(())
    }

    pub(crate) async fn territory_guild(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let _ = TerritoryWarsGetGuildDataReq::decode(body)
            .map_err(|_| "bad territory guild request")?;
        if self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_none()
        {
            return Ok(());
        }
        self.send_game(
            session_id,
            msg_id::TERRITORY_GUILD_QUERY,
            &TerritoryWarsGetGuildDataResp {
                result: 0,
                guild_data: Some(TerritoryWarsGuildData::default()),
            },
        );
        Ok(())
    }

    pub(crate) async fn territory_stage(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let _ =
            GetTerritoryWarsStageReq::decode(body).map_err(|_| "bad territory stage request")?;
        if self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_none()
        {
            return Ok(());
        }
        self.send_game(
            session_id,
            msg_id::TERRITORY_STAGE_QUERY,
            &stage_data_with_offset(
                self.world_data.data(),
                crate::now_secs() as i64,
                self.config.server_open_time_secs as i64,
                self.config.utc_offset_seconds,
            ),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instance(
        zone_id: i32,
        scene: i64,
        start_time: i64,
        end_time: i64,
        settled: bool,
    ) -> TerritoryInstance {
        TerritoryInstance {
            zone_id,
            scene,
            start_time,
            end_time,
            owner: 0,
            guild_ids: Vec::new(),
            npc_id: 0,
            point_id: 0,
            objective_uid: None,
            phase: 1,
            fields_spawned: false,
            fields: Vec::new(),
            scores: std::collections::HashMap::new(),
            role_stats: std::collections::HashMap::new(),
            last_capture_tick: 0,
            settled,
        }
    }

    #[test]
    fn admission_reuses_only_active_instances_with_spare_capacity() {
        let active = instance(3, 101, 10, 100, false);
        let full = instance(3, 101, 10, 100, false);
        let settled = instance(3, 101, 10, 100, true);
        let expired = instance(3, 101, 10, 50, false);
        let future = instance(3, 101, 60, 100, false);
        let other_zone = instance(4, 101, 10, 100, false);
        let other_scene = instance(3, 202, 10, 100, false);
        let instances = [
            (1, &active),
            (2, &full),
            (3, &settled),
            (4, &expired),
            (5, &future),
            (6, &other_zone),
            (7, &other_scene),
        ];
        let reusable = |zone_id, scene, capacity, now| {
            reusable_territory_instance(
                instances.iter().copied(),
                zone_id,
                scene,
                capacity,
                now,
                |instance_id| i64::from(instance_id == 2),
            )
        };
        assert_eq!(reusable(3, 101, 2, 55), Some(1));
        assert_eq!(reusable(3, 101, 1, 55), Some(1));
        assert_eq!(
            reusable_territory_instance([(2, &full)], 3, 101, 1, 55, |_| 1,),
            None
        );
        assert_eq!(reusable(3, 101, 2, 100), None);
        assert_eq!(reusable(3, 101, 0, 55), None);
    }

    #[tokio::test]
    async fn reward_outbox_keeps_unclaimed_instances_distinct_within_one_zone() {
        let root = std::env::temp_dir().join(format!(
            "ro3-world-territory-rewards-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let db = std::sync::Arc::new(
            ro3_db::Db::open(ro3_db::DbConfig::new(root.join("world.db"))).unwrap(),
        );
        let roles = std::sync::Arc::new(ro3_db::RoleStore::new(db.clone(), 4));
        let role = roles
            .create(ro3_db::NewRole {
                account: "territory-reward",
                area: 1,
                name: "Reward",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: ro3_db::Spawn::default(),
            })
            .await
            .unwrap();
        let payload = ro3_db::TerritoryRewardPayload {
            delta_version: 1,
            rewards: std::collections::HashMap::from([(100, 5)]),
            granted_exp: 5,
            granted_job_exp: 0,
            level: role.level,
            exp: role.exp + 5,
            job_level: role.job_level,
            job_exp: role.job_exp,
            items: Vec::new(),
            currency: Vec::new(),
        };
        let store = ro3_db::TerritoryStore::new(db);
        store
            .settle_with_rewards(3, 11, Some(1), vec![(role.id, payload.clone())], 1)
            .await
            .unwrap();
        store
            .settle_with_rewards(3, 12, Some(1), vec![(role.id, payload.clone())], 2)
            .await
            .unwrap();
        let pending = store.pending_territory_rewards(role.id).await.unwrap();
        assert_eq!(
            pending
                .iter()
                .map(|row| (row.zone_id, row.instance_id))
                .collect::<Vec<_>>(),
            vec![(3, 11), (3, 12)]
        );

        roles
            .save_territory_reward(3, 11, role.id, payload.clone())
            .await
            .unwrap();
        let pending = store.pending_territory_rewards(role.id).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].instance_id, 12);
        assert!(roles
            .save_territory_reward(3, 11, role.id, payload)
            .await
            .is_err());
        assert_eq!(
            store.pending_territory_rewards(role.id).await.unwrap()[0].instance_id,
            12
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn timeout_winner_uses_score_then_incumbent_and_later_rounds_keep_owner() {
        let guilds = [10, 20, 30];
        let mut scores = std::collections::HashMap::new();
        scores.insert(10, 2);
        scores.insert(20, 2);
        assert_eq!(territory_timeout_winner(1, 20, &guilds, &scores), 20);
        scores.insert(30, 3);
        assert_eq!(territory_timeout_winner(1, 20, &guilds, &scores), 30);
        scores.clear();
        assert_eq!(territory_timeout_winner(1, 20, &guilds, &scores), 20);
        assert_eq!(territory_timeout_winner(1, 99, &guilds, &scores), 0);
        scores.insert(10, 9);
        assert_eq!(territory_timeout_winner(2, 20, &guilds, &scores), 20);
        assert_eq!(territory_timeout_winner(2, 0, &guilds, &scores), 0);
    }

    fn data() -> GameData {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("ro3-territory-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(dir.join("config")).unwrap();
        for (name, value) in [
            (
                "GVGWarZoneConfig.json",
                serde_json::json!({
                    "1": {"_iID": 1, "_iType": 1, "_iBelongID": 0},
                    "2": {"_iID": 2, "_iType": 2, "_iBelongID": 1},
                    "3": {"_iID": 3, "_iType": 3, "_iBelongID": 2}
                }),
            ),
            (
                "TerritoryWarStageConfig.json",
                serde_json::json!({"1": {"_iStageID": 1, "_iStageType": 6, "_iTimeLimitID": 1}}),
            ),
            (
                "TimeLimitConfig.json",
                serde_json::json!({"1": {"_iTimeLimitId": 1, "_iServerOpenStart": 10, "_iServerOpenEnd": 20}}),
            ),
            (
                "PublicParamConfig.json",
                serde_json::json!({"TerritoryAuctionFinalTimeRandomRange": [5, 5]}),
            ),
        ] {
            std::fs::write(
                dir.join("config").join(name),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        GameData::load(dir)
    }

    #[test]
    fn auction_final_deadline_uses_the_configured_interval_once() {
        let data = data();
        assert_eq!(auction_final_end(&data, 10, 20), 15);
        assert_eq!(auction_final_end(&data, 10, 12), 12);
    }

    #[test]
    fn map_hierarchy_filters_and_neutral_owners_follow_config() {
        let data = data();
        let all = map_data(&data, &TerritoryWarsGetMapDataReq::default());
        assert_eq!(all.zone_datas[&1].state_ids, vec![2]);
        assert_eq!(all.zone_datas[&1].point_ids, vec![3]);
        assert_eq!(all.state_datas[&2].point_ids, vec![3]);
        assert_eq!(all.point_datas[&3].zone_id, 1);
        assert_eq!(all.point_datas[&3].strategy_guild_id, 0);
        let point = map_data(
            &data,
            &TerritoryWarsGetMapDataReq {
                point_ids: vec![3_i64],
                ..Default::default()
            },
        );
        assert!(point.zone_datas.is_empty());
        assert!(point.state_datas.is_empty());
        assert_eq!(point.point_datas.len(), 1);
    }

    #[test]
    fn stage_clock_uses_server_open_offsets_and_boundaries() {
        let data = data();
        assert_eq!(
            stage_data(&data, 109, 100).state,
            TerritoryWarsBattleState::NotOpen as i32
        );
        assert_eq!(
            stage_data(&data, 110, 100).state,
            TerritoryWarsBattleState::Fighting as i32
        );
        assert_eq!(
            stage_data(&data, 119, 100).state,
            TerritoryWarsBattleState::Fighting as i32
        );
        assert_eq!(
            stage_data(&data, 120, 100).state,
            TerritoryWarsBattleState::End as i32
        );
    }
}
