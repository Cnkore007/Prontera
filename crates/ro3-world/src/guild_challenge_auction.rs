//! Guild Challenge auction publication, bidding, settlement and dividends.

//! This uses the existing MG_Auction protocol, not the territory auction.
//! Publication is server-owned and deduplicated by the stage occurrence. Fixed
//! and manual bids escrow through conditional currency updates. Awards use the
//! same durable Outbox for fixed purchases and expirations. Automatic proxy
//! bidding, World Auction transfer, scheduled system publication and durable
//! mailbox delivery.

use prost::Message as _;
use rand::Rng;
use ro3_data::{int, int_value};
use ro3_db::{
    GuildChallengeAuctionBid, GuildChallengeAuctionLot, GuildChallengeAuctionMail,
    GuildChallengeAuctionPrebuy, GuildChallengeAuctionSettlement,
};
use ro3_proto::romsg::{
    AuctionItemChangeNotify, AuctionReddotNtf, AuctionReddotType, AuctionState, AuctionType,
    BatchBiddingAuctionReq, BatchBiddingAuctionRes, BatchCancelBiddingAuctionReq,
    BatchCancelBiddingAuctionRes, BiddingAuctionItem, BiddingAuctionReq, BiddingAuctionRes,
    BiddingType, CancelBiddingAuctionReq, CancelBiddingAuctionRes, DbAuctionItem, DbAutoBidding,
    DbBonus, DungeonAuctionData, DungeonAuctionDoneNtf, DungeonAuctionItemChangeNotify,
    GetAuctionBonusReq, GetAuctionBonusRes, GetAuctionReq, GetAuctionRes, GroupBonusState,
    HasAutoBiddingAuctionNtf, HistoryAuctionItem, PreAuctionItemStack, PreAuctionItemStackQueryReq,
    PreAuctionItemStackQueryRes, PreBiddingAuctionItem, QueryAuctionBonusReq, QueryAuctionBonusRes,
    QueryAuctionCountReq, QueryAuctionCountRes, QueryAuctionReq, QueryAuctionRes,
    QueryAuctionSrcTypeCount, QueryHistoryAuctionReq, QueryHistoryAuctionRes, QuerySelfAuctionReq,
    QuerySelfAuctionRes, QuitAuctionReq, QuitAuctionRes, ResumeAutoBiddingAuctionRes,
};
use std::collections::{HashMap, HashSet};

use super::guild_challenge;
use crate::{LoopState, RoleInWorld};
use tracing::warn;

pub(super) const QUERY: u32 = 82000;
pub(super) const BID: u32 = 82001;
pub(super) const CHANGED: u32 = 82002;
pub(super) const SELF: u32 = 82005;
pub(super) const HISTORY: u32 = 82004;
pub(super) const QUERY_BONUS: u32 = 82006;
pub(super) const GET_BONUS: u32 = 82007;
pub(super) const GET: u32 = 82009;
pub(super) const CANCEL: u32 = 82010;
pub(super) const QUIT: u32 = 82011;
pub(super) const DUNGEON_DONE: u32 = 82012;
pub(super) const DUNGEON_CHANGED: u32 = 82013;
pub(super) const BATCH_BID: u32 = 82014;
pub(super) const HAS_AUTO: u32 = 82015;
pub(super) const RESUME: u32 = 82016;
pub(super) const PRESTACK: u32 = 82017;
pub(super) const BATCH_CANCEL: u32 = 82018;
pub(super) const COUNT: u32 = 82019;
pub(super) const REDDOT: u32 = 82020;
const ERROR_AUCTION_PARAMETER: i32 = 2102;
const ERROR_AUCTION_PRICE_CHANGED: i32 = 2103;
const ERROR_AUCTION_CURRENCY_SHORT: i32 = 2104;
const ERROR_AUCTION_NOT_FOR_SALE: i32 = 2117;
const ERROR_AUCTION_MAX_PRICE: i32 = 2118;
const ERROR_AUCTION_GUILD: i32 = 2100;
const ERROR_AUCTION_NO_PERMISSION: i32 = 1204;
const ERROR_AUCTION_NO_BONUS: i32 = 2106;
const ERROR_AUCTION_BONUS_CLAIMED: i32 = 2107;
const ERROR_ITEM_MISSING: i32 = 150;

fn public_param(data: &ro3_data::GameData, name: &str, default: i64) -> i64 {
    data.table("PublicParamConfig")
        .get(name)
        .map(|row| int(row, "_kValue"))
        .filter(|value| {
            matches!(
                name,
                "GuildAuctionExhibit"
                    | "GuildAuctionTime"
                    | "WorldAuctionExhibit"
                    | "WorldAuctionEnd"
                    | "GamePlayAuctionDividend"
            ) || *value > 0
        })
        .unwrap_or(default)
}

fn source_type(data: &ro3_data::GameData) -> i32 {
    data.table("AuctionTabConfig")
        .values()
        .filter(|row| int(row, "_iAuctionType") == 1)
        .filter(|row| {
            row.get("_kDailyActivity")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|values| {
                    values
                        .iter()
                        .filter_map(int_value)
                        .any(|activity| activity == guild_challenge::ACTIVITY_ID)
                })
        })
        .map(|row| int(row, "_iID") as i32)
        .find(|src_type| *src_type > 0)
        .unwrap_or(0)
}

fn parse_attempt_run_id(attempt_id: &str) -> i64 {
    attempt_id
        .rsplit_once(':')
        .and_then(|(prefix, _)| prefix.rsplit_once(':'))
        .and_then(|(_, id)| id.parse().ok())
        .filter(|id| *id > 0)
        .unwrap_or(0)
}

fn parse_attempt_nonce(attempt_id: &str) -> u128 {
    attempt_id
        .rsplit_once(':')
        .and_then(|(_, nonce)| u128::from_str_radix(nonce, 16).ok())
        .unwrap_or(0)
}

fn world_tab(data: &ro3_data::GameData) -> i32 {
    data.table("AuctionTabConfig")
        .values()
        .find(|row| int(row, "_iAuctionType") == 2 && int(row, "_iType") == 0)
        .map(|row| int(row, "_iID") as i32)
        .unwrap_or(2)
}

fn row_src(data: &ro3_data::GameData, kind: i32, src_type: i32) -> i32 {
    if kind == AuctionType::World as i32 && src_type == 0 {
        world_tab(data)
    } else {
        src_type
    }
}

fn auction_type(lot: &GuildChallengeAuctionLot) -> i32 {
    lot.auction_type
}

fn history_of(lot: &GuildChallengeAuctionLot) -> HistoryAuctionItem {
    HistoryAuctionItem {
        item_id: lot.entry,
        item_price: lot.price as i32,
        end_time: lot.end,
        src_type: lot.src_type,
        user_id: lot.winner,
        auction_id: lot.id,
        auction_type: i64::from(auction_type(lot)),
    }
}

fn mail(
    lot: &GuildChallengeAuctionLot,
    role_id: i64,
    suffix: &str,
    template_id: i32,
    params: Vec<i64>,
    attachments: Vec<(i32, i64)>,
) -> GuildChallengeAuctionMail {
    GuildChallengeAuctionMail {
        source_key: format!("auction:{}:{suffix}", lot.id),
        role_id,
        template_id,
        params,
        attachments,
    }
}

fn outbid_mail(
    lot: &GuildChallengeAuctionLot,
    role_id: i64,
    reserve: i64,
) -> GuildChallengeAuctionMail {
    let dungeon = lot.auction_type == AuctionType::Dungeon as i32;
    mail(
        lot,
        role_id,
        &format!("outbid:{}:{role_id}", lot.revision),
        if dungeon { 1055 } else { 1041 },
        if dungeon {
            vec![401, i64::from(lot.entry)]
        } else {
            vec![i64::from(lot.entry), i64::from(auction_type(lot))]
        },
        vec![(lot.currency, reserve)],
    )
}

fn prior_auto_wins_price(lot: &GuildChallengeAuctionLot, offered: i64) -> i64 {
    lot.reserve.min(offered.saturating_add(lot.raise.max(1)))
}

fn split_guild_challenge_auction_dividends(
    lot: &GuildChallengeAuctionLot,
    roles: &[i64],
    data: &ro3_data::GameData,
) -> Vec<(i64, String, i64)> {
    let count = roles.len().max(1) as i64;
    let budget = if matches!(
        lot.auction_type,
        value if value == AuctionType::Dungeon as i32 || value == AuctionType::Act as i32
    ) {
        lot.price
            .saturating_mul(public_param(data, "GamePlayAuctionDividend", 8000).clamp(0, 10_000))
            / 10_000
    } else {
        lot.price
    };
    let share = budget / count;
    let remainder = budget % count;
    roles
        .iter()
        .enumerate()
        .map(|(index, role)| {
            (
                *role,
                format!(
                    "{}:{}",
                    match lot.auction_type {
                        value if value == AuctionType::World as i32 => "world",
                        value if value == AuctionType::Dungeon as i32 => "dungeon",
                        value if value == AuctionType::Act as i32 => "act",
                        _ => "guild",
                    },
                    lot.id
                ),
                share + i64::from((index as i64) < remainder),
            )
        })
        .filter(|(_, _, amount)| *amount > 0)
        .collect()
}

fn award_mail(lot: &GuildChallengeAuctionLot) -> Option<GuildChallengeAuctionMail> {
    (lot.winner > 0).then(|| {
        let mut attachments = vec![(lot.entry, 1)];
        if !lot.random_award && lot.reserve > lot.price {
            attachments.push((lot.currency, lot.reserve - lot.price));
        }
        mail(
            lot,
            lot.winner,
            if lot.random_award { "unsold" } else { "award" },
            if lot.auction_type == AuctionType::Dungeon as i32 && !lot.random_award {
                1053
            } else if lot.random_award {
                1113
            } else if lot.auto {
                1045
            } else {
                1042
            },
            if lot.auction_type == AuctionType::Dungeon as i32 && !lot.random_award {
                vec![401, i64::from(lot.entry)]
            } else if lot.random_award {
                Vec::new()
            } else {
                vec![
                    lot.price,
                    i64::from(lot.currency),
                    i64::from(if lot.auction_type == AuctionType::World as i32 {
                        2
                    } else {
                        lot.src_type
                    }),
                    i64::from(lot.entry),
                ]
            },
            attachments,
        )
    })
}

impl crate::LoopState {
    fn auction_item_type(&self, lot: &GuildChallengeAuctionLot) -> i32 {
        self.world_data
            .data()
            .row("AuctionConfig", i64::from(lot.entry))
            .map(|row| int(row, "_iType"))
            .unwrap_or(i64::from(lot.type_attr)) as i32
    }

    fn guild_challenge_auction_view(
        &self,
        role: &RoleInWorld,
        lot: &GuildChallengeAuctionLot,
    ) -> Option<BiddingAuctionItem> {
        if !self.guild_challenge_auction_visible(role, lot) {
            return None;
        }
        let now = crate::now_secs() as i64;
        let end = if lot.state == 1 { lot.start } else { lot.end };
        Some(BiddingAuctionItem {
            auction_id: lot.id,
            item_id: lot.entry,
            item_price: lot.price as i32,
            end_time: end,
            owner_id: lot.owner,
            src_type: lot.src_type,
            cur_max_auto_bidding: (lot.owner == role.row.id && lot.auto).then_some(DbAutoBidding {
                role_id: lot.owner,
                max_price: lot.reserve as i32,
                bidding_time: lot.last_bidding_time,
                is_paused: lot.auto_paused,
            }),
            is_can_bidding: matches!(lot.state, 1 | 2)
                && lot.end > now
                && !lot.give_up.contains(&role.row.id),
            is_bidded: lot.joined.contains(&role.row.id),
            is_bidding: lot.owner == role.row.id,
            is_giveup: lot.give_up.contains(&role.row.id),
            state: lot.state,
            guild_id: lot.guild_id,
            bidding_price: if lot.owner == role.row.id {
                lot.reserve
            } else {
                0
            },
            type_attr: lot.type_attr,
            last_bidding_time: lot.last_bidding_time,
            dungeon_auction_data: (lot.auction_type == AuctionType::Dungeon as i32).then(|| {
                DungeonAuctionData {
                    qu_unique_id: if lot.run_id > 0 {
                        lot.run_id
                    } else {
                        lot.guild_id
                    },
                    dungeon_begin_time: lot.start,
                    giveup_users: lot.give_up.clone(),
                    pre_bidding: lot.state == 1,
                    ..Default::default()
                }
            }),
            ..Default::default()
        })
    }

    fn guild_challenge_auction_visible(
        &self,
        role: &RoleInWorld,
        lot: &GuildChallengeAuctionLot,
    ) -> bool {
        if !self.role_function_open(role, 4)
            || lot.auction_type == AuctionType::Dungeon as i32
                && !self.role_function_open(role, 401)
            || lot.auction_type == AuctionType::World as i32 && !self.role_function_open(role, 402)
        {
            return false;
        }
        match lot.auction_type {
            value if value == AuctionType::Guild as i32 => {
                lot.guild_id > 0 && role.row.guild_id == lot.guild_id
            }
            value if value == AuctionType::World as i32 => true,
            value if value == AuctionType::Dungeon as i32 => lot.eligible.contains(&role.row.id),
            value if value == AuctionType::Act as i32 => true,
            _ => false,
        }
    }

    fn guild_challenge_auction_db_view(
        &self,
        lot: &GuildChallengeAuctionLot,
        viewer: i64,
    ) -> DbAuctionItem {
        let mut view = DbAuctionItem {
            auction_id: lot.id,
            auction_type: auction_type(lot),
            guild_id: lot.guild_id,
            src_type: lot.src_type,
            item_id: lot.entry,
            item_price: lot.price as i32,
            start_time: lot.start,
            end_time: lot.end,
            state: lot.state,
            owner_id: lot.owner,
            bidding_role_ids: Default::default(),
            join_bidding_role_ids: lot.joined.iter().map(|role| (*role, *role)).collect(),
            last_bidding_time: lot.last_bidding_time,
            ..Default::default()
        };
        if lot.owner == viewer && lot.auto {
            view.cur_max_auto_bidding = Some(DbAutoBidding {
                role_id: lot.owner,
                max_price: lot.reserve as i32,
                bidding_time: lot.last_bidding_time,
                is_paused: lot.auto_paused,
            });
        }
        if lot.auction_type == AuctionType::Dungeon as i32 {
            view.dungeonauc_data = Some(DungeonAuctionData {
                qu_unique_id: if lot.run_id > 0 {
                    lot.run_id
                } else {
                    lot.guild_id
                },
                dungeon_begin_time: lot.start,
                giveup_users: lot.give_up.clone(),
                pre_bidding: lot.state == 1,
                ..Default::default()
            });
        }
        view
    }

    async fn send_guild_challenge_auction_changed(
        &mut self,
        lot: &GuildChallengeAuctionLot,
    ) -> Result<(), String> {
        let members = self
            .guild_store
            .members(lot.guild_id)
            .await
            .map_err(|error| error.to_string())?;
        let notice = AuctionItemChangeNotify {
            auction_type: auction_type(lot),
            auction_id: lot.id,
            src_type: lot.src_type,
            item_price: lot.price as i32,
            state: lot.state,
            owner_id: lot.owner,
            item_id: i64::from(lot.entry),
        };
        let sessions = if lot.auction_type == AuctionType::Guild as i32 {
            members
                .iter()
                .filter_map(|member| self.role_owner.get(&member.role_id).copied())
                .collect::<Vec<_>>()
        } else {
            self.sessions.keys().copied().collect::<Vec<_>>()
        };
        for session_id in sessions {
            if !self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|role| self.guild_challenge_auction_visible(role, lot))
            {
                continue;
            }
            self.send_game(session_id, CHANGED, &notice);
            if lot.auction_type == AuctionType::Dungeon as i32 {
                self.send_game(
                    session_id,
                    DUNGEON_CHANGED,
                    &DungeonAuctionItemChangeNotify {
                        auction_id: lot.id,
                        item_price: lot.price as i32,
                        owner_id: lot.owner,
                        end_time: if lot.state == 1 { lot.start } else { lot.end },
                        is_fix: lot.state == 3,
                        last_bidding_time: lot.last_bidding_time,
                        pre_bidding: lot.state == 1,
                    },
                );
            }
        }
        Ok(())
    }

    pub(crate) async fn publish_guild_challenge_auction(
        &mut self,
        run: &guild_challenge::Run,
        participants: &[i64],
        open_day: i32,
    ) -> Result<(), String> {
        let mut participants = participants.to_vec();
        participants.sort_unstable();
        participants.dedup();
        if participants.is_empty() {
            return Err("Guild Challenge auction participant missing".into());
        }
        let data = self.world_data.data().clone();
        if guild_challenge::configs(data.as_ref())
            .into_iter()
            .all(|config| int(config, "_iGuildChallengeId") != i64::from(run.config_id))
        {
            return Err("Guild Challenge auction config missing".into());
        }
        let reward = data
            .table("GuildChallengeRewardConfig")
            .values()
            .find(|row| {
                int(row, "_iGuildChallengeId") == i64::from(run.config_id)
                    && int(row, "_iStage") == i64::from(run.stage)
            })
            .ok_or("Guild Challenge auction reward missing")?;
        let group = int(reward, "_kRewardStageAuction");
        let mut award = 0;
        if group > 0 {
            let group = data
                .row("MultiverseGroupConfig", group)
                .ok_or("Guild Challenge auction group missing")?;
            award = int(group, &format!("_iValue_{}", guild_challenge::PLAYBOOK_ID));
            if award == 0 {
                award = int(group, "_iValue_default");
            }
        }
        let mut goods = Vec::new();
        if award > 0 {
            let Some(role) = self
                .roles
                .get(participants[0])
                .await
                .map_err(|error| error.to_string())?
            else {
                return Err("Guild Challenge auction participant missing".into());
            };
            let plan = crate::awards::resolve_award(
                data.as_ref(),
                award,
                role.level,
                role.career,
                open_day,
                &mut rand::thread_rng(),
            )
            .map_err(|_| "Guild Challenge auction reward refused")?;
            for grant in plan.grants {
                let cfg = data
                    .row("AuctionConfig", i64::from(grant.entry))
                    .ok_or("Guild Challenge auction pricing missing")?;
                if grant.count <= 0
                    || !(0..=2).contains(&grant.bind)
                    || data.row("ItemConfig", i64::from(grant.entry)).is_none()
                    || int(cfg, "_iAuction") != 1
                    || int(cfg, "_iAuctionPrice") <= 0
                    || int(cfg, "_iSellPrice") < int(cfg, "_iAuctionPrice")
                    || int(cfg, "_iBaseRaisePrice") <= 0
                    || data.row("ItemConfig", int(cfg, "_iCurrency")).is_none()
                {
                    return Err("Guild Challenge auction reward is not sellable".into());
                }
                goods.push((grant.entry, grant.count, grant.bind, cfg));
            }
        }
        let now = crate::now_secs() as i64;
        let start = now + public_param(data.as_ref(), "GuildAuctionExhibit", 5) * 60;
        let end = start + public_param(data.as_ref(), "GuildAuctionTime", 30).max(1) * 60;
        let completion = format!(
            "{}:{}:{}:{}:{}",
            run.guild_id,
            guild_challenge::SEASON_ID,
            run.cycle,
            run.difficulty,
            run.stage
        );
        let source_key = format!(
            "guild:challenge:{}:{}:{}:{completion}:{}:{:x}",
            run.guild_id, run.config_id, run.stage, run.id, run.nonce
        );
        let src_type = source_type(data.as_ref());
        if src_type == 0 {
            return Err("Guild Challenge auction tab missing".into());
        }
        let mut lots = Vec::new();
        let mut serial = 0;
        for (entry, amount, bind, cfg) in goods {
            for _ in 0..amount {
                lots.push(GuildChallengeAuctionLot::new(
                    format!("{source_key}:{serial}"),
                    source_key.clone(),
                    run.guild_id,
                    src_type,
                    entry,
                    bind,
                    start,
                    end,
                    int(cfg, "_iAuctionPrice"),
                    int(cfg, "_iBaseRaisePrice"),
                    int(cfg, "_iSellPrice"),
                    int(cfg, "_iCurrency") as i32,
                    int(cfg, "_iTypeAttr") as i32,
                    participants.to_vec(),
                ));
                serial += 1;
            }
        }
        self.roles
            .publish_guild_challenge_auction(source_key.clone(), run.guild_id, lots)
            .await
            .map_err(|error| error.to_string())?;
        let state = self.ensure_guild_challenge_state(run.guild_id).await?;
        let mut next = state;
        if next.season == guild_challenge::SEASON_ID && next.cycle == run.cycle {
            let cycle = run.cycle.to_string();
            next.auction_entries = self
                .roles
                .guild_challenge_auction_lots(run.guild_id)
                .await
                .map_err(|error| error.to_string())?
                .into_iter()
                .filter(|lot| {
                    lot.source_key == source_key
                        || lot
                            .source_key
                            .split(':')
                            .nth(7)
                            .is_some_and(|value| value == cycle)
                })
                .map(|lot| lot.entry)
                .collect();
            self.save_guild_challenge_state(run.guild_id, next).await?;
        }
        let notice = AuctionReddotNtf {
            reddot_type: AuctionReddotType::NewUpload as i32,
            auction_type: AuctionType::Guild as i64,
            src_types: vec![i64::from(src_type)],
            ..Default::default()
        };
        for session_id in self.guild_challenge_online_members(run.guild_id).await {
            self.send_game(session_id, REDDOT, &notice);
        }
        Ok(())
    }

    async fn guild_challenge_online_members(&self, guild_id: i64) -> Vec<u64> {
        let Ok(members) = self.guild_store.members(guild_id).await else {
            return Vec::new();
        };
        members
            .iter()
            .filter_map(|member| self.role_owner.get(&member.role_id).copied())
            .collect()
    }

    pub(crate) async fn recover_guild_challenge_auctions(&mut self) -> Result<(), String> {
        self.roles
            .pause_guild_challenge_auction_prebuys_for_all()
            .await
            .map_err(|error| error.to_string())?;
        let attempts = self
            .roles
            .guild_challenge_attempts_all()
            .await
            .map_err(|error| error.to_string())?;
        for attempt in attempts {
            if !attempt.won {
                continue;
            }
            if attempt.challenge_id <= 0 || attempt.open_day <= 0 {
                warn!(attempt = %attempt.id, "Guild Challenge auction recovery skipped legacy clear without captured identity");
                continue;
            }
            let run = guild_challenge::Run {
                id: parse_attempt_run_id(&attempt.id),
                nonce: parse_attempt_nonce(&attempt.id),
                guild_id: attempt.guild_id,
                cycle: attempt.cycle,
                difficulty: attempt.difficulty,
                stage: attempt.stage,
                scene: 0,
                config_id: attempt.challenge_id,
                end: 0,
                members: Vec::new(),
                loaded: HashSet::new(),
                return_points: HashMap::new(),
                started_ms: None,
                settled: true,
                result: None,
                whale: None,
                story: 0,
                story_watchers: HashSet::new(),
                story_deadline_ms: 0,
                opening_sent: HashSet::new(),
                lobby: false,
                ending_done: true,
            };
            if let Err(error) = self
                .publish_guild_challenge_auction(
                    &run,
                    &attempt.personal.keys().copied().collect::<Vec<_>>(),
                    attempt.open_day,
                )
                .await
            {
                warn!(attempt = %attempt.id, %error, "Guild Challenge auction publication deferred");
            }
        }
        self.next_guild_challenge_auction_tick_ms = 0;
        self.tick_guild_challenge_auctions().await
    }

    fn auction_history_limit(&self) -> usize {
        let limit = self
            .world_data
            .data()
            .table("PublicParamConfig")
            .get("AuctionRecordLimit")
            .map(|row| int(row, "_kValue"))
            .unwrap_or(50);
        usize::try_from(limit.clamp(1, 500)).unwrap_or(50)
    }

    fn auction_record_limit(&self) -> usize {
        let limit = self
            .world_data
            .data()
            .table("PublicParamConfig")
            .get("WorldAuctionNumber")
            .map(|row| int(row, "_kValue"))
            .unwrap_or(300);
        usize::try_from(limit.clamp(1, 1000)).unwrap_or(300)
    }

    fn world_auction_window(&self, now: i64) -> (i64, i64) {
        let data = self.world_data.data();
        let start = now.saturating_add(public_param(data, "WorldAuctionExhibit", 5) * 60);
        let hour = public_param(data, "WorldAuctionEnd", 18).clamp(0, 23);
        let offset = self.config.utc_offset_seconds;
        let local_day = (start + offset).div_euclid(86_400);
        for day in local_day..local_day.saturating_add(3) {
            let end = day.saturating_mul(86_400).saturating_add(hour * 3_600) - offset;
            if end > start {
                return (start, end);
            }
        }
        (start, start.saturating_add(86_400))
    }

    async fn flush_guild_challenge_auction_mail(&mut self) -> Result<(), String> {
        let pending = self
            .roles
            .guild_challenge_auction_pending_mail()
            .await
            .map_err(|error| error.to_string())?;
        for item in pending {
            self.roles
                .deliver_guild_challenge_auction_mail(item)
                .await
                .map_err(|error| error.to_string())?;
        }
        for session_id in self.sessions.keys().copied().collect::<Vec<_>>() {
            let Some(live) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
            else {
                continue;
            };
            let Ok(currency) = self.roles.load_currency(live.row.id).await else {
                continue;
            };
            if let Some(session) = self.sessions.get_mut(&session_id) {
                if let Some(role) = session.role.as_mut() {
                    role.currency = currency;
                }
            }
        }
        Ok(())
    }

    async fn world_transfer_allowed(&self, lot: &GuildChallengeAuctionLot) -> bool {
        if lot.auction_type != AuctionType::Guild as i32 || lot.owner != 0 || lot.random_award {
            return false;
        }
        let cfg = self
            .world_data
            .data()
            .row("AuctionConfig", i64::from(lot.entry));
        let Some(cfg) = cfg else {
            return false;
        };
        if int(cfg, "_iAuction") != 1
            || int(cfg, "_iAuctionPrice") <= 0
            || int(cfg, "_iSellPrice") < int(cfg, "_iAuctionPrice")
            || int(cfg, "_iBaseRaisePrice") <= 0
            || self
                .world_data
                .data()
                .row("ItemConfig", int(cfg, "_iCurrency"))
                .is_none()
        {
            return false;
        }
        let ceiling = int(cfg, "_iWorldAuctionCeiling");
        let Ok(open) = self
            .roles
            .guild_challenge_auction_open(AuctionType::World as i32)
            .await
        else {
            return false;
        };
        ceiling > 0
            && (open.iter().filter(|open| open.entry == lot.entry).count() as i64) < ceiling
            && self
                .roles
                .guild_challenge_auction_prebuys_for_lot(lot.id)
                .await
                .is_ok_and(|orders| orders.is_empty())
    }

    pub(crate) async fn sync_auction_personal(&mut self, role_id: i64) -> Result<(), String> {
        let personal = self
            .roles
            .guild_challenge_auction_personal(role_id)
            .await
            .map_err(|error| error.to_string())?;
        if let Some(session_id) = self.role_owner.get(&role_id).copied() {
            let version = self.next_sync_version(session_id, 5063);
            let mut sync = personal;
            sync.ro3_define_sync_version = version * 10;
            self.send_game_encoded(session_id, 5063, &sync.encode_to_vec());
        }
        Ok(())
    }

    pub(crate) async fn tick_guild_challenge_auctions(&mut self) -> Result<(), String> {
        let now = crate::now_secs() as i64;
        let now_ms = crate::now_ms();
        if now_ms < self.next_guild_challenge_auction_tick_ms {
            return Ok(());
        }
        self.next_guild_challenge_auction_tick_ms = now_ms.saturating_add(1_000);
        let due = self
            .roles
            .guild_challenge_auction_due(now)
            .await
            .map_err(|error| error.to_string())?;
        for mut lot in due {
            if lot.state == 1 {
                let expected = lot.clone();
                lot.state = 2;
                self.roles
                    .bid_guild_challenge_auction(
                        expected,
                        GuildChallengeAuctionBid {
                            lot: lot.clone(),
                            debit: 0,
                            refund_role: 0,
                            refund: 0,
                        },
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                self.send_guild_challenge_auction_changed(&lot).await?;
                continue;
            }
        }
        let prebuys = self
            .roles
            .guild_challenge_auction_pending_prebuys()
            .await
            .map_err(|error| error.to_string())?;
        for prebuy in prebuys {
            if let Err(error) = self.process_guild_challenge_auction_prebuy(prebuy).await {
                warn!(%error, "Guild Challenge auction prebuy processing deferred");
            }
        }
        let due = self
            .roles
            .guild_challenge_auction_due(now)
            .await
            .map_err(|error| error.to_string())?;
        for mut lot in due {
            if lot.state == 2 && now >= lot.end {
                let expected = lot.clone();
                let now = crate::now_secs() as i64;
                if lot.auction_type == AuctionType::Dungeon as i32 && lot.owner == 0 {
                    let mut eligible = lot.eligible.clone();
                    eligible.sort_unstable();
                    eligible.dedup();
                    let mut existing = Vec::new();
                    for role in eligible {
                        if self
                            .roles
                            .get(role)
                            .await
                            .map_err(|error| error.to_string())?
                            .is_some()
                        {
                            existing.push(role);
                        }
                    }
                    if !existing.is_empty() {
                        lot.winner = existing[rand::thread_rng().gen_range(0..existing.len())];
                        lot.random_award = true;
                    }
                }
                let winner_deleted = lot.owner != 0
                    && self
                        .roles
                        .get(lot.owner)
                        .await
                        .map_err(|error| error.to_string())?
                        .is_none();
                if winner_deleted {
                    warn!(
                        lot = lot.id,
                        winner = lot.owner,
                        "Guild Challenge auction settlement deferred for deleted winner"
                    );
                    continue;
                }
                if lot.owner == 0 && self.world_transfer_allowed(&lot).await {
                    lot.revision = lot.revision.saturating_add(1);
                    lot.auction_type = AuctionType::World as i32;
                    lot.src_type = world_tab(self.world_data.data());
                    lot.state = 1;
                    let (start, end) = self.world_auction_window(now);
                    let Some((price, raise, fixed_price, currency)) = self
                        .world_data
                        .data()
                        .row("AuctionConfig", i64::from(lot.entry))
                        .map(|cfg| {
                            (
                                int(cfg, "_iAuctionPrice"),
                                int(cfg, "_iBaseRaisePrice"),
                                int(cfg, "_iSellPrice"),
                                int(cfg, "_iCurrency") as i32,
                            )
                        })
                    else {
                        warn!(
                            lot = lot.id,
                            entry = lot.entry,
                            "Guild Challenge auction transfer skipped: missing AuctionConfig"
                        );
                        continue;
                    };
                    lot.start = start;
                    lot.end = end;
                    lot.price = price;
                    lot.raise = raise;
                    lot.fixed_price = fixed_price;
                    lot.max_price = lot.fixed_price;
                    lot.currency = currency;
                    lot.reserve = 0;
                    lot.last_bidding_time = 0;
                    lot.joined.clear();
                    lot.auto = false;
                    lot.auto_paused = false;
                    lot.give_up.clear();
                    lot.random_award = false;
                    self.roles
                        .bid_guild_challenge_auction(
                            expected,
                            GuildChallengeAuctionBid {
                                lot: lot.clone(),
                                debit: 0,
                                refund_role: 0,
                                refund: 0,
                            },
                        )
                        .await
                        .map_err(|error| error.to_string())?;
                    self.send_guild_challenge_auction_changed(&lot).await?;
                    let notice = AuctionReddotNtf {
                        reddot_type: AuctionReddotType::NewUpload as i32,
                        auction_type: AuctionType::World as i64,
                        item_types: vec![i64::from(self.auction_item_type(&lot))],
                        ..Default::default()
                    };
                    for session_id in self.sessions.keys().copied().collect::<Vec<_>>() {
                        if self
                            .sessions
                            .get(&session_id)
                            .and_then(|session| session.role.as_ref())
                            .is_some_and(|role| self.guild_challenge_auction_visible(role, &lot))
                        {
                            self.send_game(session_id, REDDOT, &notice);
                        }
                    }
                    continue;
                }
                if !lot.random_award {
                    lot.winner = lot.owner;
                }
                lot.state = 3;
                let dividend_roles = if lot.random_award {
                    Vec::new()
                } else {
                    self.guild_challenge_auction_dividend_roles(&lot).await
                };
                let dividends = split_guild_challenge_auction_dividends(
                    &lot,
                    &dividend_roles,
                    self.world_data.data(),
                );
                let letters = award_mail(&lot).into_iter().collect::<Vec<_>>();
                self.roles
                    .settle_guild_challenge_auction(
                        GuildChallengeAuctionSettlement {
                            expected,
                            lot: lot.clone(),
                            dividends,
                            award: false,
                        },
                        self.auction_history_limit(),
                        letters,
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                for role in dividend_roles {
                    self.sync_auction_personal(role).await?;
                }
                self.send_guild_challenge_auction_changed(&lot).await?;
                if lot.auction_type == AuctionType::Dungeon as i32 {
                    let notice = DungeonAuctionDoneNtf {
                        history_auctions: vec![history_of(&lot)],
                    };
                    for session_id in self.sessions.keys().copied().collect::<Vec<_>>() {
                        let Some(role) = self
                            .sessions
                            .get(&session_id)
                            .and_then(|session| session.role.as_ref())
                        else {
                            continue;
                        };
                        if lot.eligible.contains(&role.row.id) {
                            self.send_game(session_id, DUNGEON_DONE, &notice);
                        }
                    }
                }
            }
        }
        self.flush_guild_challenge_auction_mail().await?;
        Ok(())
    }

    async fn process_guild_challenge_auction_prebuy(
        &mut self,
        expected: GuildChallengeAuctionPrebuy,
    ) -> Result<(), String> {
        if expected.paused {
            return Ok(());
        }
        let all = if expected.auction_type == AuctionType::World as i32 {
            self.roles
                .guild_challenge_auction_open(expected.auction_type)
                .await
                .map_err(|error| error.to_string())?
        } else {
            let mut all = self
                .roles
                .guild_challenge_auction_open(expected.auction_type)
                .await
                .map_err(|error| error.to_string())?;
            let requested_guild = all
                .iter()
                .find(|lot| lot.id == expected.requested_id)
                .map(|lot| lot.guild_id);
            if let Some(guild) = requested_guild {
                all = self
                    .roles
                    .guild_challenge_auction_lots(guild)
                    .await
                    .map_err(|error| error.to_string())?;
            }
            all
        };
        let requested = all.iter().find(|lot| lot.id == expected.requested_id);
        let online = self.sessions.iter().any(|(_, session)| {
            session
                .role
                .as_ref()
                .is_some_and(|role| role.row.id == expected.role_id)
        });
        if !online {
            self.roles
                .pause_guild_challenge_auction_prebuys(expected.role_id, true)
                .await
                .map_err(|error| error.to_string())?;
            return Ok(());
        }
        if requested.is_some_and(|lot| lot.start > crate::now_secs() as i64)
            || all.iter().any(|lot| {
                lot.auction_type == expected.auction_type
                    && lot.src_type == expected.src_type
                    && lot.entry == expected.entry
                    && lot.end > crate::now_secs() as i64
                    && lot.start > crate::now_secs() as i64
            })
        {
            return Ok(());
        }
        let candidates = all
            .iter()
            .filter(|lot| {
                lot.auction_type == expected.auction_type
                    && (expected.auction_type != AuctionType::Dungeon as i32
                        || !lot.give_up.contains(&expected.role_id))
                    && lot.src_type == expected.src_type
                    && lot.entry == expected.entry
                    && lot.state != 3
                    && lot.end > crate::now_secs() as i64
                    && lot.owner != expected.role_id
                    && lot.start <= crate::now_secs() as i64
            })
            .filter(|lot| {
                expected.unit_price >= lot.price + if lot.owner == 0 { 0 } else { lot.raise.max(1) }
            })
            .min_by_key(|lot| (lot.price, lot.id));
        let Some(candidate) = candidates else {
            let unused = mail(
                &GuildChallengeAuctionLot {
                    id: expected.id,
                    revision: 1,
                    ..requested.cloned().unwrap_or_else(|| {
                        GuildChallengeAuctionLot::new(
                            format!("prebuy:{}", expected.id),
                            format!("prebuy:{}", expected.id),
                            0,
                            expected.src_type,
                            expected.entry,
                            0,
                            0,
                            0,
                            expected.unit_price,
                            0,
                            expected.unit_price,
                            expected.currency,
                            0,
                            Vec::new(),
                        )
                    })
                },
                expected.role_id,
                "unused",
                1040,
                vec![i64::from(expected.entry)],
                vec![(expected.currency, expected.unit_price)],
            );
            self.roles
                .commit_guild_challenge_auction_prebuy(
                    Some(expected.clone()),
                    GuildChallengeAuctionPrebuy {
                        processed: true,
                        ..expected.clone()
                    },
                    None,
                    None,
                    0,
                    Vec::new(),
                    vec![unused],
                )
                .await
                .map_err(|error| error.to_string())?;
            let requested_id = expected.requested_id;
            if let Err(error) = self
                .end_guild_challenge_auction_if_everyone_passed(requested_id)
                .await
            {
                warn!(%error, "Guild Challenge reservation release settlement deferred");
            }
            return Ok(());
        };
        let expected_lot = candidate.clone();
        let mut next = expected_lot.clone();
        next.state = 2;
        next.revision = next.revision.saturating_add(1);
        next.last_bidding_time = crate::now_secs() as i64;
        next.prebuy_id = expected.id;
        if !next.joined.contains(&expected.role_id) {
            next.joined.push(expected.role_id);
        }
        let prior_auto_wins = next.owner != 0
            && next.owner != expected.role_id
            && next.auto
            && !next.auto_paused
            && next.reserve >= expected.unit_price;
        if prior_auto_wins {
            next.price = next
                .reserve
                .min(expected.unit_price.saturating_add(next.raise.max(1)));
            next.owner = expected_lot.owner;
            next.reserve = expected_lot.reserve;
            next.auto = expected_lot.auto;
            next.auto_paused = expected_lot.auto_paused;
        } else {
            next.owner = expected.role_id;
            next.reserve = expected.unit_price;
            next.auto = true;
            next.auto_paused = false;
            next.price = if expected_lot.owner == 0 {
                expected_lot.price
            } else {
                expected.unit_price.min(
                    if expected_lot.auto {
                        expected_lot.reserve
                    } else {
                        expected_lot.price
                    }
                    .saturating_add(expected_lot.raise.max(1)),
                )
            };
        }
        let mut letters = Vec::new();
        let mut unused_mail = Vec::new();
        if !prior_auto_wins && expected_lot.owner > 0 {
            letters.push(outbid_mail(&next, expected_lot.owner, expected_lot.reserve));
        } else if prior_auto_wins {
            let mut unused = mail(
                &next,
                expected.role_id,
                "unused",
                1040,
                vec![i64::from(expected.entry)],
                vec![(expected.currency, expected.unit_price)],
            );
            unused.source_key = format!("prebuy:{}:unused", expected.id);
            unused_mail.push(unused);
        }
        self.roles
            .commit_guild_challenge_auction_prebuy(
                Some(expected.clone()),
                GuildChallengeAuctionPrebuy {
                    processed: true,
                    ..expected.clone()
                },
                Some(expected_lot),
                Some(next.clone()),
                0,
                letters,
                unused_mail,
            )
            .await
            .map_err(|error| error.to_string())?;
        let requested_id = expected.requested_id;
        if let Err(error) = self
            .end_guild_challenge_auction_if_everyone_passed(requested_id)
            .await
        {
            warn!(%error, "Guild Challenge reservation release settlement deferred");
        }
        let _ = self.send_guild_challenge_auction_changed(&next).await;
        self.sync_auction_personal(expected.role_id).await?;
        Ok(())
    }

    pub(crate) async fn guild_challenge_auction_request(
        &mut self,
        session_id: u64,
        message_id: u32,
        body: &[u8],
    ) -> bool {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.clone())
        else {
            return true;
        };
        match message_id {
            QUERY | SELF | GET | COUNT | PRESTACK | HISTORY => {
                self.guild_challenge_auction_query(session_id, &role, message_id, body)
                    .await;
            }
            BID => {
                let req = BiddingAuctionReq::decode(body).unwrap_or_default();
                let response = self
                    .guild_challenge_auction_bid(session_id, &role, &req)
                    .await;
                self.send_game(session_id, BID, &response);
            }
            BATCH_BID => {
                let req = BatchBiddingAuctionReq::decode(body).unwrap_or_default();
                let mut response = BatchBiddingAuctionRes {
                    opt_type: req.opt_type,
                    ..Default::default()
                };
                if req.bidding_items.is_empty() {
                    response.result = if req.item_id > 0 && req.pre_buy_num == 0 {
                        self.set_guild_challenge_auction_prebuy_count(
                            &role,
                            req.auction_type,
                            req.src_type as i32,
                            req.item_id as i32,
                            req.pre_buy_num,
                        )
                        .await
                    } else {
                        ERROR_AUCTION_PARAMETER
                    };
                } else if req.bidding_items.len() > 200 || req.pre_buy_num < 0 {
                    response.result = crate::ERROR_PARAMETER;
                } else {
                    for item in &req.bidding_items {
                        let candidates = if role.row.guild_id > 0 {
                            let mut lots = self
                                .roles
                                .guild_challenge_auction_lots(role.row.guild_id)
                                .await
                                .unwrap_or_default();
                            lots.extend(
                                self.roles
                                    .guild_challenge_auction_open(AuctionType::World as i32)
                                    .await
                                    .unwrap_or_default(),
                            );
                            lots.extend(
                                self.roles
                                    .guild_challenge_auction_open(AuctionType::Dungeon as i32)
                                    .await
                                    .unwrap_or_default(),
                            );
                            lots
                        } else {
                            let mut lots = self
                                .roles
                                .guild_challenge_auction_open(AuctionType::World as i32)
                                .await
                                .unwrap_or_default();
                            lots.extend(
                                self.roles
                                    .guild_challenge_auction_open(AuctionType::Dungeon as i32)
                                    .await
                                    .unwrap_or_default(),
                            );
                            lots
                        };
                        let matches = candidates.iter().any(|lot| {
                            lot.id == item.auction_id
                                && lot.auction_type == req.auction_type
                                && (req.src_type == 0
                                    || req.src_type
                                        == i64::from(row_src(
                                            self.world_data.data(),
                                            req.auction_type,
                                            lot.src_type,
                                        )))
                                && (req.item_id == 0 || i64::from(lot.entry) == req.item_id)
                        });
                        response.results.insert(
                            item.auction_id,
                            if matches {
                                self.guild_challenge_auction_bid(
                                    session_id,
                                    &role,
                                    &BiddingAuctionReq {
                                        auction_id: item.auction_id,
                                        price: item.price,
                                        op_type: item.op_type,
                                        extra_price: item.extra_price,
                                        ..Default::default()
                                    },
                                )
                                .await
                            } else {
                                BiddingAuctionRes {
                                    result: ERROR_AUCTION_PARAMETER,
                                    auction_id: item.auction_id,
                                    op_type: item.op_type,
                                    extra_price: item.extra_price,
                                    ..Default::default()
                                }
                            },
                        );
                    }
                    response.result = response
                        .results
                        .values()
                        .map(|item| item.result)
                        .find(|result| *result == 0)
                        .unwrap_or_else(|| {
                            response
                                .results
                                .values()
                                .next()
                                .map(|item| item.result)
                                .unwrap_or(ERROR_AUCTION_PARAMETER)
                        });
                    if req.pre_buy_num > 0 {
                        let count = self
                            .set_guild_challenge_auction_prebuy_count(
                                &role,
                                req.auction_type,
                                req.src_type as i32,
                                req.item_id as i32,
                                req.pre_buy_num,
                            )
                            .await;
                        if count != 0 && response.result == 0 {
                            response.result = count;
                        }
                    }
                }
                self.send_game(session_id, BATCH_BID, &response);
            }
            BATCH_CANCEL => {
                let req = BatchCancelBiddingAuctionReq::decode(body).unwrap_or_default();
                let mut response = BatchCancelBiddingAuctionRes {
                    opt_type: req.opt_type,
                    ..Default::default()
                };
                if req.auction_ids.len() > 200 {
                    response.result = crate::ERROR_PARAMETER;
                } else {
                    for id in &req.auction_ids {
                        let result = self
                            .cancel_guild_challenge_auction(
                                session_id,
                                &role,
                                *id,
                                req.guild_id,
                                false,
                            )
                            .await;
                        response.batch_results.insert(*id, result.0);
                    }
                    response.result = response
                        .batch_results
                        .values()
                        .find(|result| **result == 0)
                        .copied()
                        .unwrap_or_else(|| {
                            response.batch_results.values().next().copied().unwrap_or(0)
                        });
                    for (entry, remaining) in &req.after_cancel_pre_buy_num {
                        let result = self
                            .set_guild_challenge_auction_prebuy_count(
                                &role,
                                req.auction_type as i32,
                                req.src_type as i32,
                                *entry as i32,
                                *remaining,
                            )
                            .await;
                        if result != 0 && response.result == 0 {
                            response.result = result;
                        }
                    }
                }
                self.send_game(session_id, BATCH_CANCEL, &response);
            }
            CANCEL | QUIT => {
                let (id, guild_id, quit) = if message_id == CANCEL {
                    let req = CancelBiddingAuctionReq::decode(body).unwrap_or_default();
                    (req.auction_id, req.guild_id, false)
                } else {
                    let req = QuitAuctionReq::decode(body).unwrap_or_default();
                    (req.auction_id, 0, true)
                };
                let (result, entry) = self
                    .cancel_guild_challenge_auction(session_id, &role, id, guild_id, quit)
                    .await;
                if message_id == CANCEL {
                    self.send_game(
                        session_id,
                        CANCEL,
                        &CancelBiddingAuctionRes {
                            result,
                            auction_id: id,
                            item_id: i64::from(entry),
                        },
                    );
                } else {
                    self.send_game(
                        session_id,
                        QUIT,
                        &QuitAuctionRes {
                            result,
                            auction_id: id,
                            item_id: i64::from(entry),
                        },
                    );
                }
            }
            RESUME => {
                let _ = body;
                let mut lots = if role.row.guild_id > 0 {
                    self.roles
                        .guild_challenge_auction_lots(role.row.guild_id)
                        .await
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                lots.extend(
                    self.roles
                        .guild_challenge_auction_open(AuctionType::World as i32)
                        .await
                        .unwrap_or_default(),
                );
                lots.extend(
                    self.roles
                        .guild_challenge_auction_open(AuctionType::Dungeon as i32)
                        .await
                        .unwrap_or_default(),
                );
                let mut result = 0;
                for expected in lots {
                    if expected.owner != role.row.id
                        || !expected.auto
                        || !expected.auto_paused
                        || expected.state != 2
                        || expected.end <= crate::now_secs() as i64
                    {
                        continue;
                    }
                    let mut next = expected.clone();
                    next.auto_paused = false;
                    if let Err(error) = self
                        .roles
                        .bid_guild_challenge_auction(
                            expected,
                            GuildChallengeAuctionBid {
                                lot: next.clone(),
                                debit: 0,
                                refund_role: 0,
                                refund: 0,
                            },
                        )
                        .await
                    {
                        let _ = error;
                        result = crate::ERROR_FEATURE_UNAVAILABLE;
                        break;
                    }
                    let _ = self.send_guild_challenge_auction_changed(&next).await;
                }
                if let Err(error) = self
                    .roles
                    .pause_guild_challenge_auction_prebuys(role.row.id, false)
                    .await
                {
                    result = crate::ERROR_FEATURE_UNAVAILABLE;
                    let _ = error;
                }
                self.send_game(session_id, RESUME, &ResumeAutoBiddingAuctionRes { result });
            }
            QUERY_BONUS => {
                let req = QueryAuctionBonusReq::decode(body).unwrap_or_default();
                let bonuses = self
                    .roles
                    .guild_challenge_auction_dividends(role.row.id)
                    .await
                    .unwrap_or_default();
                let mut response = QueryAuctionBonusRes::default();
                for (key, guild, currency, amount, claimed) in bonuses {
                    if req.guild_id != 0 && req.guild_id != guild {
                        continue;
                    }
                    response.group_bonus.insert(
                        key,
                        DbBonus {
                            bonus: amount as i32,
                            guild_id: guild,
                            state: if claimed {
                                GroupBonusState::Recieved as i32
                            } else {
                                GroupBonusState::Finished as i32
                            },
                            ..Default::default()
                        },
                    );
                    let _ = currency;
                }
                self.send_game(session_id, QUERY_BONUS, &response);
            }
            GET_BONUS => {
                let req = GetAuctionBonusReq::decode(body).unwrap_or_default();
                let bonuses = self
                    .roles
                    .guild_challenge_auction_dividends(role.row.id)
                    .await
                    .unwrap_or_default();
                let Some((_, _, _, _, claimed)) = bonuses
                    .iter()
                    .find(|bonus| bonus.0 == req.src_type_group_key)
                else {
                    self.send_game(
                        session_id,
                        GET_BONUS,
                        &GetAuctionBonusRes {
                            src_type_group_key: req.src_type_group_key,
                            result: ERROR_AUCTION_NO_BONUS,
                            ..Default::default()
                        },
                    );
                    return true;
                };
                if *claimed {
                    self.send_game(
                        session_id,
                        GET_BONUS,
                        &GetAuctionBonusRes {
                            src_type_group_key: req.src_type_group_key,
                            result: ERROR_AUCTION_BONUS_CLAIMED,
                            ..Default::default()
                        },
                    );
                    return true;
                }
                let result = match self
                    .roles
                    .claim_guild_challenge_auction_dividend(
                        role.row.id,
                        req.src_type_group_key.clone(),
                    )
                    .await
                {
                    Ok(0) => GetAuctionBonusRes {
                        src_type_group_key: req.src_type_group_key.clone(),
                        result: ERROR_AUCTION_BONUS_CLAIMED,
                        ..Default::default()
                    },
                    Ok(amount) => GetAuctionBonusRes {
                        src_type_group_key: req.src_type_group_key,
                        result: 0,
                        bonus: amount as i32,
                    },
                    Err(_) => GetAuctionBonusRes {
                        src_type_group_key: req.src_type_group_key,
                        result: crate::ERROR_FEATURE_UNAVAILABLE,
                        ..Default::default()
                    },
                };
                if result.result == 0 {
                    let _ = self.flush_guild_challenge_auction_mail().await;
                    let _ = self.sync_auction_personal(role.row.id).await;
                }
                self.send_game(session_id, GET_BONUS, &result);
            }
            _ => return false,
        }
        true
    }

    async fn guild_challenge_auction_query(
        &mut self,
        session_id: u64,
        role: &RoleInWorld,
        message_id: u32,
        body: &[u8],
    ) {
        let requested = match message_id {
            QUERY => {
                QueryAuctionReq::decode(body)
                    .unwrap_or_default()
                    .auction_type
            }
            SELF => {
                QuerySelfAuctionReq::decode(body)
                    .unwrap_or_default()
                    .auction_type
            }
            GET => GetAuctionReq::decode(body).unwrap_or_default().auction_type,
            PRESTACK => {
                PreAuctionItemStackQueryReq::decode(body)
                    .unwrap_or_default()
                    .auction_type
            }
            _ => 0,
        };
        let mut lots = Vec::new();
        if message_id == COUNT {
            let req = QueryAuctionCountReq::decode(body).unwrap_or_default();
            for kind in req
                .auction_types
                .iter()
                .copied()
                .collect::<std::collections::BTreeSet<_>>()
            {
                if !matches!(kind, 1..=4) {
                    continue;
                }
                lots.extend(
                    self.roles
                        .guild_challenge_auction_open(kind as i32)
                        .await
                        .unwrap_or_default(),
                );
            }
        } else {
            lots = self
                .roles
                .guild_challenge_auction_open(requested)
                .await
                .unwrap_or_default();
        }
        let views = lots
            .iter()
            .filter_map(|lot| self.guild_challenge_auction_view(role, lot))
            .collect::<Vec<_>>();
        match message_id {
            QUERY => {
                let req = QueryAuctionReq::decode(body).unwrap_or_default();
                let mut filtered = lots
                    .iter()
                    .filter(|lot| {
                        lot.end > crate::now_secs() as i64
                            && (req.src_type == 0
                                || i64::from(req.src_type)
                                    == i64::from(row_src(
                                        self.world_data.data(),
                                        req.auction_type,
                                        lot.src_type,
                                    )))
                            && (req.guild_id == 0 || req.guild_id == lot.guild_id)
                            && (req.auction_item_types.is_empty()
                                || req
                                    .auction_item_types
                                    .contains(&i64::from(self.auction_item_type(lot))))
                            && self.guild_challenge_auction_visible(role, lot)
                    })
                    .collect::<Vec<_>>();
                filtered.sort_by_key(|lot| (lot.end, lot.id));
                let total = filtered.len() as i32;
                let from = req.start_index.saturating_sub(1).max(0) as usize;
                let count = if req.start_index <= 0 || req.end_index < req.start_index {
                    0
                } else {
                    (i64::from(req.end_index) - i64::from(req.start_index) + 1).clamp(0, 500)
                        as usize
                };
                let available_item_types = filtered
                    .iter()
                    .map(|lot| i64::from(self.auction_item_type(lot)))
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>();
                let response = QueryAuctionRes {
                    auction_type: req.auction_type,
                    start_index: req.start_index,
                    end_index: req.end_index,
                    src_type: req.src_type,
                    total_num: total,
                    auction_item_types: req.auction_item_types,
                    srv_auction_item_types: available_item_types,
                    auctions: filtered
                        .into_iter()
                        .filter_map(|lot| self.guild_challenge_auction_view(role, lot))
                        .skip(from)
                        .take(count)
                        .collect(),
                    ..Default::default()
                };
                self.send_game(session_id, QUERY, &response);
            }
            SELF => {
                let req = QuerySelfAuctionReq::decode(body).unwrap_or_default();
                let mut own = views
                    .into_iter()
                    .filter(|lot| {
                        lot.end_time > crate::now_secs() as i64
                            && (requested == AuctionType::Dungeon as i32
                                || lot.owner_id == role.row.id
                                || lot.is_bidded)
                    })
                    .collect::<Vec<_>>();
                let history = self
                    .roles
                    .guild_challenge_auction_history(requested, i64::MAX as usize)
                    .await
                    .unwrap_or_default();
                if requested != AuctionType::Dungeon as i32 {
                    own.extend(history.iter().filter_map(|lot| {
                        (lot.owner == role.row.id || lot.joined.contains(&role.row.id))
                            .then(|| self.guild_challenge_auction_view(role, lot))
                            .flatten()
                    }));
                } else if own.is_empty() {
                    for lot in history {
                        if lot.eligible.contains(&role.row.id) {
                            self.send_game(
                                session_id,
                                DUNGEON_CHANGED,
                                &DungeonAuctionItemChangeNotify {
                                    auction_id: lot.id,
                                    is_fix: true,
                                    ..Default::default()
                                },
                            );
                        }
                    }
                    return;
                }
                own.sort_by_key(|lot| std::cmp::Reverse(lot.last_bidding_time));
                let response = QuerySelfAuctionRes {
                    auction_type: req.auction_type,
                    self_auctions: own,
                };
                self.send_game(session_id, SELF, &response);
            }
            HISTORY => {
                let req = QueryHistoryAuctionReq::decode(body).unwrap_or_default();
                let limit = if req.auction_type == AuctionType::World as i32 {
                    self.auction_record_limit()
                } else {
                    self.auction_history_limit()
                };
                let history = self
                    .roles
                    .guild_challenge_auction_history(req.auction_type, i64::MAX as usize)
                    .await
                    .unwrap_or_default();
                let mut filtered = history
                    .iter()
                    .filter(|lot| {
                        (req.guild_id == 0 || req.guild_id == lot.guild_id)
                            && self.guild_challenge_auction_visible(role, lot)
                    })
                    .collect::<Vec<_>>();
                filtered.sort_by_key(|lot| std::cmp::Reverse((lot.end, lot.id)));
                self.send_game(
                    session_id,
                    HISTORY,
                    &QueryHistoryAuctionRes {
                        auction_type: req.auction_type,
                        history_auctions: filtered
                            .into_iter()
                            .take(limit)
                            .map(history_of)
                            .collect(),
                    },
                );
            }
            GET => {
                let req = GetAuctionReq::decode(body).unwrap_or_default();
                let ids = req.auction_ids.clone();
                let filtered = views
                    .into_iter()
                    .filter(|lot| {
                        ids.contains(&lot.auction_id)
                            && (req.src_type == 0
                                || i64::from(req.src_type)
                                    == i64::from(row_src(
                                        self.world_data.data(),
                                        req.auction_type,
                                        lot.src_type,
                                    )))
                            && (req.guild_id == 0 || req.guild_id == lot.guild_id)
                    })
                    .collect::<Vec<_>>();
                let response = GetAuctionRes {
                    auction_type: req.auction_type,
                    auction_ids: req.auction_ids,
                    src_type: req.src_type,
                    total_num: filtered.len() as i32,
                    auctions: filtered,
                };
                self.send_game(session_id, GET, &response);
            }
            COUNT => {
                let req = QueryAuctionCountReq::decode(body).unwrap_or_default();
                let mut response = QueryAuctionCountRes::default();
                for auction_type in req
                    .auction_types
                    .iter()
                    .copied()
                    .collect::<std::collections::BTreeSet<_>>()
                {
                    if !matches!(auction_type, 1..=4) {
                        continue;
                    }
                    let mut counts = QueryAuctionSrcTypeCount::default();
                    for lot in lots.iter().filter(|lot| {
                        auction_type == i64::from(lot.auction_type)
                            && lot.end > crate::now_secs() as i64
                            && self.guild_challenge_auction_visible(role, lot)
                    }) {
                        *counts
                            .src_type_count
                            .entry(i64::from(lot.src_type))
                            .or_default() += 1;
                        *counts
                            .item_type_count
                            .entry(i64::from(self.auction_item_type(lot)))
                            .or_default() += 1;
                    }
                    response.auction_src_type_count.insert(auction_type, counts);
                }
                self.send_game(session_id, COUNT, &response);
            }
            PRESTACK => {
                let req = PreAuctionItemStackQueryReq::decode(body).unwrap_or_default();
                let mut response = PreAuctionItemStackQueryRes::default();
                let mut groups =
                    std::collections::BTreeMap::<i32, Vec<&GuildChallengeAuctionLot>>::new();
                for lot in lots.iter().filter(|lot| {
                    self.guild_challenge_auction_visible(role, lot)
                        && (req.src_type == 0
                            || i64::from(row_src(
                                self.world_data.data(),
                                lot.auction_type,
                                lot.src_type,
                            )) == req.src_type)
                        && lot.end > crate::now_secs() as i64
                }) {
                    groups.entry(lot.entry).or_default().push(lot);
                }
                let prebuys = self
                    .roles
                    .guild_challenge_auction_prebuys(role.row.id)
                    .await
                    .unwrap_or_default();
                for (entry, group) in groups {
                    if !req.query_item_types.is_empty()
                        && !group
                            .iter()
                            .any(|lot| req.query_item_types.contains(&self.auction_item_type(lot)))
                    {
                        continue;
                    }
                    let pending_ids = prebuys
                        .iter()
                        .filter(|prebuy| {
                            prebuy.entry == entry
                                && prebuy.auction_type == requested
                                && group.iter().any(|lot| {
                                    lot.id == prebuy.requested_id
                                        && row_src(self.world_data.data(), requested, lot.src_type)
                                            == prebuy.src_type
                                })
                        })
                        .map(|prebuy| prebuy.requested_id)
                        .collect::<std::collections::BTreeSet<_>>();
                    let pending = pending_ids.len() as i64;
                    let mut stack = PreAuctionItemStack {
                        item_id: i64::from(entry),
                        pre_buy_num: pending,
                        own_count: group
                            .iter()
                            .filter(|lot| {
                                lot.owner == role.row.id && !pending_ids.contains(&lot.id)
                            })
                            .count() as i64
                            + pending,
                        first_end_time: group
                            .iter()
                            .filter(|lot| lot.state == 1)
                            .map(|lot| lot.start)
                            .min()
                            .or_else(|| group.iter().map(|lot| lot.end).min())
                            .unwrap_or(0),
                        state: if group.iter().any(|lot| lot.state == 1) {
                            AuctionState::Public as i32
                        } else {
                            AuctionState::Bidding as i32
                        },
                        ..Default::default()
                    };
                    for lot in group {
                        stack.pre_auction_item.insert(
                            lot.id,
                            PreBiddingAuctionItem {
                                auction_id: lot.id,
                                bidding_price: lot.price,
                                self_is_auto_bidding: lot.owner == role.row.id && lot.auto
                                    || pending_ids.contains(&lot.id),
                                owner_id: lot.owner,
                                auto_bidding: (lot.owner == role.row.id && lot.auto
                                    || pending_ids.contains(&lot.id))
                                .then(|| {
                                    let queued =
                                        prebuys.iter().find(|prebuy| prebuy.requested_id == lot.id);
                                    DbAutoBidding {
                                        role_id: role.row.id,
                                        max_price: if lot.owner == role.row.id && lot.auto {
                                            lot.reserve as i32
                                        } else {
                                            queued
                                                .map(|prebuy| prebuy.unit_price as i32)
                                                .unwrap_or(0)
                                        },
                                        bidding_time: lot.last_bidding_time,
                                        is_paused: lot.auto_paused,
                                    }
                                }),
                                ..Default::default()
                            },
                        );
                    }
                    response.pre_items.insert(i64::from(entry), stack);
                }
                self.send_game(session_id, PRESTACK, &response);
            }
            _ => {}
        }
    }

    async fn set_guild_challenge_auction_prebuy_count(
        &mut self,
        role: &RoleInWorld,
        auction_type: i32,
        src_type: i32,
        entry: i32,
        target: i64,
    ) -> i32 {
        let limit = public_param(self.world_data.data(), "AUCTIONBATCHNUM", 100).clamp(1, 200);
        if entry <= 0 || !(0..=limit).contains(&target) || !matches!(auction_type, 1..=4) {
            return ERROR_AUCTION_PARAMETER;
        }
        match self
            .roles
            .set_guild_challenge_auction_prebuy_count(role.row.id, auction_type, src_type, entry)
            .await
        {
            Ok(actual) => {
                let result = if actual == target {
                    0
                } else {
                    ERROR_AUCTION_PRICE_CHANGED
                };
                let _ = self.sync_auction_personal(role.row.id).await;
                result
            }
            Err(_) => crate::ERROR_FEATURE_UNAVAILABLE,
        }
    }

    pub(super) async fn guild_challenge_auction_bid(
        &mut self,
        _session_id: u64,
        role: &RoleInWorld,
        req: &BiddingAuctionReq,
    ) -> BiddingAuctionRes {
        if role.row.id <= 0 {
            return BiddingAuctionRes {
                result: crate::ERROR_PARAMETER,
                auction_id: req.auction_id,
                ..Default::default()
            };
        }
        let all = if role.row.guild_id > 0 {
            self.roles
                .guild_challenge_auction_lots(role.row.guild_id)
                .await
                .unwrap_or_default()
        } else {
            self.roles
                .guild_challenge_auction_open(AuctionType::World as i32)
                .await
                .unwrap_or_default()
        };
        let lots = if role.row.guild_id > 0 {
            let mut all = all;
            all.extend(
                self.roles
                    .guild_challenge_auction_open(AuctionType::World as i32)
                    .await
                    .unwrap_or_default(),
            );
            all.extend(
                self.roles
                    .guild_challenge_auction_open(AuctionType::Dungeon as i32)
                    .await
                    .unwrap_or_default(),
            );
            all
        } else {
            let mut all = all;
            all.extend(
                self.roles
                    .guild_challenge_auction_open(AuctionType::Dungeon as i32)
                    .await
                    .unwrap_or_default(),
            );
            all
        };
        let lot = match lots.iter().find(|lot| lot.id == req.auction_id).cloned() {
            Some(lot) => lot,
            None => match self.roles.guild_challenge_auction_lot(req.auction_id).await {
                Ok(Some(lot)) => lot,
                _ => {
                    return BiddingAuctionRes {
                        result: ERROR_ITEM_MISSING,
                        auction_id: req.auction_id,
                        op_type: req.op_type,
                        ..Default::default()
                    };
                }
            },
        };
        let now = crate::now_secs() as i64;
        let minimum = if lot.owner == 0 {
            lot.price
        } else {
            lot.price.saturating_add(lot.raise.max(1))
        };
        let same_owner = lot.owner == role.row.id;
        let fixed = req.op_type == BiddingType::Fixed as i32;
        let automatic = req.op_type == BiddingType::Auto as i32;
        let prebuys = self
            .roles
            .guild_challenge_auction_prebuys(role.row.id)
            .await
            .unwrap_or_default();
        let existing_prebuy = prebuys.iter().find(|prebuy| prebuy.requested_id == lot.id);
        let prebuy = existing_prebuy.cloned();
        if automatic && lot.state == 1 {
            let error = if !self.guild_challenge_auction_visible(role, &lot)
                || req.guild_id != 0 && req.guild_id != lot.guild_id
            {
                if lot.auction_type == AuctionType::Guild as i32 {
                    ERROR_AUCTION_GUILD
                } else {
                    ERROR_AUCTION_NO_PERMISSION
                }
            } else if lot.give_up.contains(&role.row.id)
                || !matches!(lot.state, 1 | 2)
                || now >= lot.end
            {
                ERROR_AUCTION_NOT_FOR_SALE
            } else if req.price <= 0
                || i64::from(req.price) >= lot.fixed_price
                || i64::from(req.price) > lot.max_price
            {
                ERROR_AUCTION_PARAMETER
            } else {
                0
            };
            if error != 0 {
                return BiddingAuctionRes {
                    result: error,
                    auction_id: req.auction_id,
                    op_type: req.op_type,
                    extra_price: req.extra_price,
                    auction_type: auction_type(&lot),
                    end_time: lot.start,
                    cur_price: lot.price as i32,
                    bidding_auction_item: self.guild_challenge_auction_view(role, &lot),
                    ..Default::default()
                };
            }
            if prebuy
                .as_ref()
                .is_some_and(|prebuy| prebuy.unit_price == i64::from(req.price) && !prebuy.paused)
            {
                return BiddingAuctionRes {
                    result: 0,
                    auction_id: req.auction_id,
                    op_type: req.op_type,
                    extra_price: req.extra_price,
                    auction_type: auction_type(&lot),
                    end_time: lot.start,
                    cur_price: lot.price as i32,
                    auction_item: Some(self.guild_challenge_auction_db_view(&lot, role.row.id)),
                    bidding_auction_item: self.guild_challenge_auction_view(role, &lot),
                };
            }
            let prior_price = prebuy.as_ref().map(|prebuy| prebuy.unit_price).unwrap_or(0);
            let next_prebuy = GuildChallengeAuctionPrebuy {
                id: prebuy.as_ref().map(|prebuy| prebuy.id).unwrap_or(0),
                role_id: role.row.id,
                auction_type: lot.auction_type,
                src_type: if lot.auction_type == AuctionType::World as i32 {
                    world_tab(self.world_data.data())
                } else {
                    lot.src_type
                },
                entry: lot.entry,
                requested_id: lot.id,
                unit_price: i64::from(req.price),
                currency: lot.currency,
                processed: false,
                paused: false,
            };
            if let Err(error) = self
                .roles
                .commit_guild_challenge_auction_prebuy(
                    prebuy.clone(),
                    next_prebuy.clone(),
                    None,
                    None,
                    (i64::from(req.price) - prior_price).max(0),
                    Vec::new(),
                    (prior_price > i64::from(req.price))
                        .then(|| {
                            mail(
                                &lot,
                                role.row.id,
                                &format!("prebuy:{}:revise", next_prebuy.id),
                                1040,
                                vec![i64::from(lot.entry)],
                                vec![(lot.currency, prior_price - i64::from(req.price))],
                            )
                        })
                        .into_iter()
                        .collect(),
                )
                .await
            {
                let _ = error;
                return BiddingAuctionRes {
                    result: ERROR_AUCTION_CURRENCY_SHORT,
                    auction_id: req.auction_id,
                    op_type: req.op_type,
                    auction_type: auction_type(&lot),
                    ..Default::default()
                };
            }
            if let Ok(currency) = self.roles.load_currency(role.row.id).await {
                if let Some(live) = self
                    .sessions
                    .get_mut(&_session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    live.currency = currency;
                }
                self.send_items_sync(_session_id).await;
            }
            let _ = self.flush_guild_challenge_auction_mail().await;
            self.sync_auction_personal(role.row.id).await.ok();
            return BiddingAuctionRes {
                result: 0,
                auction_id: req.auction_id,
                op_type: req.op_type,
                extra_price: req.extra_price,
                auction_type: auction_type(&lot),
                end_time: lot.start,
                cur_price: lot.price as i32,
                auction_item: Some(self.guild_challenge_auction_db_view(&lot, role.row.id)),
                bidding_auction_item: self.guild_challenge_auction_view(role, &lot),
            };
        }
        let debit = if fixed {
            lot.fixed_price - if same_owner { lot.reserve } else { 0 }
        } else if lot.state == 1 {
            (i64::from(req.price) - prebuy.as_ref().map(|prebuy| prebuy.unit_price).unwrap_or(0))
                .max(0)
        } else if same_owner {
            (i64::from(req.price) - lot.reserve).max(0)
        } else {
            i64::from(req.price)
        };
        let prior_auto_wins = automatic
            && !fixed
            && !same_owner
            && lot.owner > 0
            && lot.auto
            && !lot.auto_paused
            && lot.reserve >= i64::from(req.price);
        let error = if !self.guild_challenge_auction_visible(role, &lot)
            || req.guild_id != 0 && req.guild_id != lot.guild_id
        {
            if lot.auction_type == AuctionType::Guild as i32 {
                ERROR_AUCTION_GUILD
            } else {
                ERROR_AUCTION_NO_PERMISSION
            }
        } else if lot.give_up.contains(&role.row.id)
            || !matches!(lot.state, 1 | 2)
            || now < lot.start
            || now >= lot.end
            || lot.auction_type == AuctionType::Guild as i32 && role.row.guild_id == 0
        {
            ERROR_AUCTION_NOT_FOR_SALE
        } else if lot.state == 1 && (fixed || !automatic || i64::from(req.price) >= lot.fixed_price)
        {
            ERROR_AUCTION_PARAMETER
        } else if req.op_type == BiddingType::Fixed as i32 {
            if i64::from(req.price) != lot.fixed_price {
                ERROR_AUCTION_PARAMETER
            } else {
                0
            }
        } else if automatic || req.op_type == BiddingType::Manual as i32 {
            if same_owner && i64::from(req.price) < lot.reserve {
                ERROR_AUCTION_PRICE_CHANGED
            } else if i64::from(req.price) <= 0
                || i64::from(req.price) > lot.max_price
                || !same_owner && i64::from(req.price) < minimum && !prior_auto_wins
            {
                if i64::from(req.price) > lot.max_price {
                    ERROR_AUCTION_MAX_PRICE
                } else {
                    ERROR_AUCTION_PRICE_CHANGED
                }
            } else {
                0
            }
        } else {
            ERROR_AUCTION_PARAMETER
        };
        if error == 0 && same_owner && i64::from(req.price) == lot.reserve && automatic == lot.auto
        {
            return BiddingAuctionRes {
                result: 0,
                auction_id: req.auction_id,
                op_type: req.op_type,
                extra_price: req.extra_price,
                auction_type: auction_type(&lot),
                end_time: if lot.state == 1 { lot.start } else { lot.end },
                cur_price: lot.price as i32,
                auction_item: Some(self.guild_challenge_auction_db_view(&lot, role.row.id)),
                bidding_auction_item: self.guild_challenge_auction_view(role, &lot),
            };
        }
        if error == 0 {
            let currency = self
                .roles
                .load_currency(role.row.id)
                .await
                .unwrap_or_default();
            if currency
                .iter()
                .find(|(entry, _)| *entry == lot.currency)
                .map(|(_, amount)| *amount)
                .unwrap_or(0)
                < debit
            {
                return BiddingAuctionRes {
                    result: ERROR_AUCTION_CURRENCY_SHORT,
                    auction_id: req.auction_id,
                    op_type: req.op_type,
                    auction_type: auction_type(&lot),
                    end_time: if lot.state == 1 { lot.start } else { lot.end },
                    cur_price: lot.price as i32,
                    bidding_auction_item: self.guild_challenge_auction_view(role, &lot),
                    ..Default::default()
                };
            }
        }
        if error != 0 || req.check_only {
            return BiddingAuctionRes {
                result: error,
                auction_id: req.auction_id,
                op_type: req.op_type,
                extra_price: req.extra_price,
                auction_type: auction_type(&lot),
                end_time: if lot.state == 1 { lot.start } else { lot.end },
                cur_price: lot.price as i32,
                auction_item: (error == 0 && req.check_only)
                    .then(|| self.guild_challenge_auction_db_view(&lot, role.row.id)),
                bidding_auction_item: self.guild_challenge_auction_view(role, &lot),
            };
        }
        let refund_role = if fixed && same_owner { 0 } else { lot.owner };
        let refund = if fixed && same_owner { 0 } else { lot.reserve };
        let mut next = lot.clone();
        next.revision = next.revision.saturating_add(1);
        next.last_bidding_time = now;
        next.prebuy_id = 0;
        let countdown = public_param(self.world_data.data(), "AuctionCountdown", 5).max(0);
        if !fixed && next.end.saturating_sub(now) <= countdown {
            next.end = next.end.saturating_add(
                public_param(self.world_data.data(), "AuctionExtendTime", 3).max(0),
            );
        }
        if fixed {
            next.state = 3;
            next.winner = role.row.id;
            next.end = now;
            next.price = lot.fixed_price;
        } else if automatic {
            if same_owner {
                next.price = lot.price;
            } else {
                let prior = if lot.auto { lot.reserve } else { lot.price };
                next.price = i64::from(req.price).min(prior.saturating_add(lot.raise.max(1)));
            }
        } else {
            next.price = i64::from(req.price);
        }
        next.owner = role.row.id;
        next.reserve = i64::from(req.price);
        next.state = if fixed { 3 } else { 2 };
        next.auto = automatic;
        next.auto_paused = false;
        if automatic && prior_auto_wins {
            next.owner = lot.owner;
            next.reserve = lot.reserve;
            next.auto = lot.auto;
            next.auto_paused = lot.auto_paused;
            next.price = prior_auto_wins_price(&lot, i64::from(req.price));
        }
        if !next.joined.contains(&role.row.id) {
            next.joined.push(role.row.id);
        }
        let dividends = if fixed {
            self.guild_challenge_auction_dividends(&next).await
        } else {
            Vec::new()
        };
        let letters = if prior_auto_wins {
            Vec::new()
        } else {
            award_mail(&next).into_iter().collect::<Vec<_>>()
        };
        let result = if automatic {
            let letter = if prior_auto_wins {
                None
            } else {
                (refund_role > 0 && refund > 0).then(|| outbid_mail(&next, refund_role, refund))
            };
            self.roles
                .commit_guild_challenge_auction_proxy(
                    lot.clone(),
                    next.clone(),
                    role.row.id,
                    i64::from(req.price),
                    debit,
                    letter,
                    self.auction_history_limit(),
                    letters,
                )
                .await
                .map(|_| ())
        } else {
            self.roles
                .commit_guild_challenge_auction_bid(
                    lot.clone(),
                    next.clone(),
                    role.row.id,
                    debit,
                    refund_role,
                    refund,
                    dividends,
                    self.auction_history_limit(),
                    letters,
                )
                .await
                .map(|_| ())
        };
        match result {
            Ok(()) => {
                if let Ok(currency) = self.roles.load_currency(role.row.id).await {
                    if let Some(live) = self.sessions.values_mut().find_map(|session| {
                        session
                            .role
                            .as_mut()
                            .filter(|live| live.row.id == role.row.id)
                    }) {
                        live.currency = currency;
                    }
                }
                if refund_role > 0 {
                    if let Some(session_id) = self.role_owner.get(&refund_role).copied() {
                        if let Ok(currency) = self.roles.load_currency(refund_role).await {
                            if let Some(live) = self
                                .sessions
                                .get_mut(&session_id)
                                .and_then(|session| session.role.as_mut())
                            {
                                live.currency = currency;
                            }
                            self.send_items_sync(session_id).await;
                        }
                    }
                }
                let _ = self.send_guild_challenge_auction_changed(&next).await;
                if let Err(error) = self.flush_guild_challenge_auction_mail().await {
                    warn!(%error, "Guild Challenge auction mail delivery deferred");
                }
                if let Err(error) = self.sync_auction_personal(role.row.id).await {
                    warn!(%error, "Guild Challenge auction personal sync deferred");
                }
                BiddingAuctionRes {
                    result: 0,
                    auction_id: req.auction_id,
                    op_type: req.op_type,
                    extra_price: req.extra_price,
                    auction_type: auction_type(&next),
                    end_time: next.end,
                    cur_price: next.price as i32,
                    auction_item: Some(self.guild_challenge_auction_db_view(&next, role.row.id)),
                    bidding_auction_item: self.guild_challenge_auction_view(role, &next),
                }
            }
            Err(error) => {
                let _ = error;
                BiddingAuctionRes {
                    result: crate::ERROR_FEATURE_UNAVAILABLE,
                    auction_id: req.auction_id,
                    op_type: req.op_type,
                    auction_type: auction_type(&lot),
                    bidding_auction_item: self.guild_challenge_auction_view(role, &lot),
                    ..Default::default()
                }
            }
        }
    }

    async fn cancel_guild_challenge_auction(
        &mut self,
        session_id: u64,
        role: &RoleInWorld,
        auction_id: i64,
        guild_id: i64,
        quit: bool,
    ) -> (i32, i32) {
        let prebuys = self
            .roles
            .guild_challenge_auction_prebuys(role.row.id)
            .await
            .unwrap_or_default();
        let open = if role.row.guild_id > 0 {
            let mut open = self
                .roles
                .guild_challenge_auction_lots(role.row.guild_id)
                .await
                .unwrap_or_default();
            open.extend(
                self.roles
                    .guild_challenge_auction_open(AuctionType::World as i32)
                    .await
                    .unwrap_or_default(),
            );
            open.extend(
                self.roles
                    .guild_challenge_auction_open(AuctionType::Dungeon as i32)
                    .await
                    .unwrap_or_default(),
            );
            open
        } else {
            let mut open = self
                .roles
                .guild_challenge_auction_open(AuctionType::World as i32)
                .await
                .unwrap_or_default();
            open.extend(
                self.roles
                    .guild_challenge_auction_open(AuctionType::Dungeon as i32)
                    .await
                    .unwrap_or_default(),
            );
            open
        };
        let expected = match open.iter().find(|lot| lot.id == auction_id).cloned() {
            Some(lot) => lot,
            None => match self.roles.guild_challenge_auction_lot(auction_id).await {
                Ok(Some(lot)) => lot,
                _ => return (ERROR_ITEM_MISSING, 0),
            },
        };
        if quit && expected.auction_type != AuctionType::Dungeon as i32 {
            return (crate::ERROR_PARAMETER, expected.entry);
        }
        let is_open = matches!(expected.state, 1 | 2) && expected.end > crate::now_secs() as i64;
        if quit && !is_open {
            return (ERROR_AUCTION_NOT_FOR_SALE, expected.entry);
        }
        let pending = prebuys
            .iter()
            .find(|prebuy| prebuy.requested_id == auction_id);
        if pending.is_none() {
            if !is_open {
                return (ERROR_AUCTION_NOT_FOR_SALE, expected.entry);
            }
            if !self.guild_challenge_auction_visible(role, &expected)
                || guild_id != 0 && guild_id != expected.guild_id
            {
                return (ERROR_AUCTION_GUILD, expected.entry);
            }
            if !quit && (expected.owner != role.row.id || !expected.auto) {
                return (ERROR_AUCTION_NO_PERMISSION, expected.entry);
            }
            if quit && expected.give_up.contains(&role.row.id) {
                return (0, expected.entry);
            }
        }
        let mut letters = pending
            .map(|prebuy| GuildChallengeAuctionMail {
                source_key: format!("prebuy:{}:cancel", prebuy.id),
                role_id: role.row.id,
                template_id: 1040,
                params: vec![i64::from(prebuy.entry)],
                attachments: vec![(prebuy.currency, prebuy.unit_price)],
            })
            .into_iter()
            .collect::<Vec<_>>();
        let refund = expected.owner == role.row.id && (quit || pending.is_none());
        if refund {
            letters.push(mail(
                &expected,
                role.row.id,
                &if quit {
                    format!("quit:{}", expected.revision)
                } else {
                    format!("cancel:{}", expected.revision)
                },
                1040,
                vec![i64::from(expected.entry)],
                vec![(expected.currency, expected.reserve)],
            ));
        }
        let mut next = expected.clone();
        let mut lot_changed = false;
        if refund {
            next.owner = 0;
            next.reserve = 0;
            next.auto = false;
            next.auto_paused = false;
            next.price = self
                .world_data
                .data()
                .row("AuctionConfig", i64::from(next.entry))
                .map(|cfg| {
                    int(
                        cfg,
                        if next.auction_type == AuctionType::Dungeon as i32 {
                            "_iDungeonPrice"
                        } else {
                            "_iAuctionPrice"
                        },
                    )
                })
                .unwrap_or(next.price);
            lot_changed = true;
        }
        if quit {
            if !expected.give_up.contains(&role.row.id) {
                next.give_up.push(role.row.id);
            }
            let active = prebuys
                .iter()
                .filter(|prebuy| {
                    !prebuy.processed && prebuy.id != pending.map(|order| order.id).unwrap_or(0)
                })
                .cloned()
                .collect::<Vec<_>>();
            if self.guild_challenge_auction_everyone_passed(&next, &active) {
                next.end = crate::now_secs() as i64;
                next.start = next.start.min(next.end);
                if next.state == 1 {
                    next.state = 2;
                }
            }
            lot_changed = true;
        }
        if lot_changed {
            next.revision = next.revision.saturating_add(1);
        }
        let next_prebuy = pending.cloned().map(|prebuy| GuildChallengeAuctionPrebuy {
            processed: true,
            ..prebuy
        });
        if let Err(error) = self
            .roles
            .cancel_guild_challenge_auction_bid(
                pending.cloned(),
                next_prebuy.unwrap_or_default(),
                lot_changed.then_some(expected),
                lot_changed.then_some(next.clone()),
                letters,
            )
            .await
        {
            let _ = error;
            return (crate::ERROR_FEATURE_UNAVAILABLE, next.entry);
        }
        if lot_changed {
            let _ = self.send_guild_challenge_auction_changed(&next).await;
            if !quit {
                let _ = self
                    .end_guild_challenge_auction_if_everyone_passed(next.id)
                    .await;
            }
        }
        let _ = self.flush_guild_challenge_auction_mail().await;
        let _ = self.sync_auction_personal(role.row.id).await;
        let _ = session_id;
        (0, next.entry)
    }

    async fn end_guild_challenge_auction_if_everyone_passed(
        &mut self,
        auction_id: i64,
    ) -> Result<(), String> {
        let Some(mut lot) = self
            .roles
            .guild_challenge_auction_lot(auction_id)
            .await
            .map_err(|error| error.to_string())?
        else {
            return Ok(());
        };
        if lot.auction_type != AuctionType::Dungeon as i32
            || !matches!(lot.state, 1 | 2)
            || lot.give_up.is_empty()
            || lot.end <= crate::now_secs() as i64
        {
            return Ok(());
        }
        let Ok(orders) = self
            .roles
            .guild_challenge_auction_prebuys_for_lot(lot.id)
            .await
        else {
            return Ok(());
        };
        if !self.guild_challenge_auction_everyone_passed(&lot, &orders) {
            return Ok(());
        }
        lot.end = crate::now_secs() as i64;
        lot.start = lot.start.min(lot.end);
        if lot.state == 1 {
            lot.state = 2;
        }
        lot.revision = lot.revision.saturating_add(1);
        let Some(expected) = self
            .roles
            .guild_challenge_auction_lot(auction_id)
            .await
            .map_err(|error| error.to_string())?
        else {
            return Ok(());
        };
        self.roles
            .advance_guild_challenge_auction(expected, lot.clone())
            .await
            .map_err(|error| error.to_string())?;
        self.send_guild_challenge_auction_changed(&lot).await
    }

    fn guild_challenge_auction_everyone_passed(
        &self,
        lot: &GuildChallengeAuctionLot,
        orders: &[GuildChallengeAuctionPrebuy],
    ) -> bool {
        if lot.run_id <= 0 || lot.give_up.is_empty() {
            return false;
        }
        let reserved = orders
            .iter()
            .filter(|order| !order.processed && !order.paused)
            .map(|order| order.role_id)
            .collect::<HashSet<_>>();
        let inside = |role_id: i64| {
            self.sessions.values().any(|session| {
                session
                    .role
                    .as_ref()
                    .is_some_and(|role| role.row.id == role_id && role.instance_id == lot.run_id)
            })
        };
        let anyone_inside = lot.eligible.iter().copied().any(inside);
        lot.eligible.iter().all(|role_id| {
            lot.give_up.contains(role_id)
                || anyone_inside
                    && !reserved.contains(role_id)
                    && lot.owner != *role_id
                    && !lot.joined.contains(role_id)
                    && !inside(*role_id)
        })
    }

    pub(crate) async fn deliver_guild_challenge_auction_items(
        &mut self,
        session_id: u64,
    ) -> Result<(), String> {
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id);
        let Some(role_id) = role_id else {
            return Ok(());
        };
        let result = self
            .roles
            .deliver_guild_challenge_auction_items(role_id, {
                let data = self.world_data.clone();
                move |items, currency, entries| {
                    let ordinary = entries
                        .iter()
                        .map(|entry| (i64::from(*entry), 1))
                        .collect::<Vec<_>>();
                    if crate::grant_items(data.data().as_ref(), items, currency, &ordinary) == 0 {
                        return Err(ro3_db::DbError::Rejected);
                    }
                    Ok(())
                }
            })
            .await
            .map_err(|error| error.to_string())?;
        let Some((items, currency)) = result else {
            return Ok(());
        };
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.items = items;
            role.currency = currency;
        }
        self.send_items_sync(session_id).await;
        Ok(())
    }

    async fn guild_challenge_auction_dividends(
        &self,
        lot: &GuildChallengeAuctionLot,
    ) -> Vec<(i64, String, i64)> {
        if lot.owner == 0 {
            return Vec::new();
        }
        let roles = self.guild_challenge_auction_dividend_roles(lot).await;
        split_guild_challenge_auction_dividends(lot, &roles, self.world_data.data())
    }

    async fn guild_challenge_auction_dividend_roles(
        &self,
        lot: &GuildChallengeAuctionLot,
    ) -> Vec<i64> {
        let mut roles = lot.eligible.clone();
        roles.sort_unstable();
        roles.dedup();
        let mut result = Vec::new();
        for role in roles {
            if self.roles.get(role).await.ok().flatten().is_none() {
                continue;
            }
            let member = lot.guild_id == 0
                || self
                    .guild_store
                    .for_role(role)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|(guild, _)| guild.id == lot.guild_id);
            if member {
                result.push(role);
            }
        }
        result
    }

    pub(crate) async fn sync_guild_challenge_auction(
        &mut self,
        session_id: u64,
    ) -> Result<(), String> {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        let bonuses = self
            .roles
            .guild_challenge_auction_dividends(role_id)
            .await
            .map_err(|error| error.to_string())?;
        if bonuses.iter().any(|(_, _, _, _, claimed)| !claimed) {
            let notice = AuctionReddotNtf {
                reddot_type: AuctionReddotType::NewUpload as i32,
                auction_type: AuctionType::Guild as i64,
                ..Default::default()
            };
            self.send_game(session_id, REDDOT, &notice);
        }
        if let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        {
            self.sync_auction_personal(role_id).await?;
            let paused = self
                .roles
                .pause_guild_challenge_auction_prebuys(role_id, true)
                .await
                .map_err(|error| error.to_string())?;
            let guild_id = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .map(|role| role.row.guild_id)
                .unwrap_or(0);
            let mut auto = if guild_id > 0 {
                self.roles
                    .guild_challenge_auction_lots(guild_id)
                    .await
                    .map_err(|error| error.to_string())?
            } else {
                Vec::new()
            };
            auto.extend(
                self.roles
                    .guild_challenge_auction_open(AuctionType::World as i32)
                    .await
                    .map_err(|error| error.to_string())?,
            );
            auto.extend(
                self.roles
                    .guild_challenge_auction_open(AuctionType::Dungeon as i32)
                    .await
                    .map_err(|error| error.to_string())?,
            );
            auto.retain(|lot| lot.owner == role_id && lot.auto && lot.state != 3);
            if !paused.is_empty() {
                self.send_game(
                    session_id,
                    HAS_AUTO,
                    &HasAutoBiddingAuctionNtf {
                        auction_ids: paused
                            .iter()
                            .map(|prebuy| prebuy.requested_id)
                            .chain(auto.iter().map(|lot| lot.id))
                            .collect(),
                    },
                );
            } else if !auto.is_empty() {
                self.send_game(
                    session_id,
                    HAS_AUTO,
                    &HasAutoBiddingAuctionNtf {
                        auction_ids: auto.iter().map(|lot| lot.id).collect(),
                    },
                );
            }
        }
        Ok(())
    }
}

fn resolve_group_award(
    data: &ro3_data::GameData,
    group: i64,
    play_book: i32,
) -> Result<i64, String> {
    if group == 0 {
        return Ok(0);
    }
    if group < 0 {
        return Err("auction reward group is invalid".into());
    }
    let config = data
        .row("MultiverseGroupConfig", group)
        .ok_or("auction reward group missing")?;
    let award = int(config, &format!("_iValue_{play_book}"));
    let award = if award > 0 {
        award
    } else {
        int(config, "_iValue_default")
    };
    if award <= 0 || data.row("AwardConfig", award).is_none() {
        return Err("auction award missing".into());
    }
    Ok(award)
}

fn auction_guild_source(data: &ro3_data::GameData, activity: i64) -> Result<i32, String> {
    data.table("AuctionTabConfig")
        .values()
        .filter(|row| int(row, "_iAuctionType") == AuctionType::Guild as i64)
        .filter(|row| {
            row.get("_kDailyActivity")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|activities| {
                    activities
                        .iter()
                        .any(|activity_id| ro3_data::int_value(activity_id) == Some(activity))
                })
        })
        .map(|row| int(row, "_iID").clamp(0, i32::MAX as i64) as i32)
        .find(|source| *source > 0)
        .ok_or_else(|| "auction source tab missing".into())
}

pub(crate) fn dungeon_auction_source(
    data: &ro3_data::GameData,
    difficulty: i64,
) -> Result<i32, String> {
    data.table("AuctionTabConfig")
        .values()
        .filter(|row| int(row, "_iAuctionType") == AuctionType::Dungeon as i64)
        .filter(|row| {
            row.get("_KTypeParam")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|params| {
                    params
                        .iter()
                        .any(|param| ro3_data::int_value(param) == Some(difficulty))
                })
        })
        .map(|row| int(row, "_iID").clamp(0, i32::MAX as i64) as i32)
        .find(|source| *source > 0)
        .ok_or_else(|| "auction dungeon source tab missing".into())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AuctionGrant {
    entry: i32,
    count: i64,
    bind: i32,
}

fn roll_auction_grants(
    data: &ro3_data::GameData,
    award: i64,
    reward_role: &ro3_db::RoleRow,
    open_day: i32,
) -> Result<Vec<AuctionGrant>, String> {
    if award == 0 {
        return Ok(Vec::new());
    }
    let plan = crate::awards::resolve_award(
        data,
        award,
        reward_role.level,
        reward_role.career,
        open_day,
        &mut rand::thread_rng(),
    )
    .map_err(|_| "auction reward resolution failed")?;
    let mut grants = Vec::new();
    for grant in plan.grants {
        let Some(config) = data.row("AuctionConfig", i64::from(grant.entry)) else {
            return Err("auction pricing missing".into());
        };
        if grant.count <= 0
            || !(0..=2).contains(&grant.bind)
            || matches!(grant.entry, 100 | 101)
            || data.row("ItemConfig", i64::from(grant.entry)).is_none()
            || int(config, "_iAuction") != 1
            || int(config, "_iAuctionPrice") <= 0
            || int(config, "_iSellPrice") < int(config, "_iAuctionPrice")
            || int(config, "_iBaseRaisePrice") <= 0
            || data.row("ItemConfig", int(config, "_iCurrency")).is_none()
        {
            return Err("auction reward is not sellable".into());
        }
        grants.push(AuctionGrant {
            entry: grant.entry,
            count: grant.count,
            bind: grant.bind,
        });
    }
    Ok(grants)
}

#[allow(clippy::too_many_arguments)]
fn build_auction_lots(
    data: &ro3_data::GameData,
    source_key: String,
    source_type: i32,
    guild_id: i64,
    participants: &[i64],
    grants: &[AuctionGrant],
    dungeon: bool,
    run_id: i64,
    start: i64,
    end: i64,
) -> Result<Vec<ro3_db::GuildChallengeAuctionLot>, String> {
    let mut lots = Vec::new();
    let mut serial = 0usize;
    for grant in grants {
        if grant.count <= 0 || grant.count > 1_000_000 {
            return Err("auction reward count is invalid".into());
        }
        let config = data
            .row("AuctionConfig", i64::from(grant.entry))
            .ok_or("auction pricing missing")?;
        let (price, maximum) = if dungeon {
            let price = int(config, "_iDungeonPrice");
            let maximum = int(config, "_iDungeonPriceMax");
            if price <= 0 || maximum < price {
                return Err("dungeon auction pricing is invalid".into());
            }
            (price, maximum)
        } else {
            let price = int(config, "_iAuctionPrice");
            let maximum = int(config, "_iSellPrice");
            (price, maximum)
        };
        for _ in 0..grant.count {
            let mut lot = GuildChallengeAuctionLot::new(
                format!("{source_key}:{serial}"),
                source_key.clone(),
                guild_id,
                source_type,
                grant.entry,
                grant.bind,
                start,
                end,
                price,
                int(config, "_iBaseRaisePrice"),
                maximum,
                int(config, "_iCurrency") as i32,
                int(config, "_iTypeAttr") as i32,
                participants.to_vec(),
            );
            lot.auction_type = if dungeon {
                AuctionType::Dungeon as i32
            } else {
                AuctionType::Guild as i32
            };
            lot.run_id = run_id;
            lots.push(lot);
            serial += 1;
        }
    }
    Ok(lots)
}

fn public_auction_param(data: &ro3_data::GameData, key: &str, default: i64) -> i64 {
    data.table("PublicParamConfig")
        .get(key)
        .map(|row| row.get("_kValue").unwrap_or(row))
        .and_then(ro3_data::int_value)
        .unwrap_or(default)
}

impl LoopState {
    pub(crate) async fn recover_activity_auctions(&mut self) -> Result<(), String> {
        self.roles
            .promote_orphan_dungeon_auction_runs()
            .await
            .map_err(|error| error.to_string())?;
        self.pending_dungeon_completions.extend(
            self.roles
                .dungeon_auction_runs(false)
                .await
                .map_err(|error| error.to_string())?
                .into_iter()
                .map(|run| run.run_id),
        );
        self.pending_dungeon_completions.sort_unstable();
        self.pending_dungeon_completions.dedup();
        self.tick_activity_auction_publications().await
    }

    pub(crate) async fn publish_world_auction_system(
        &mut self,
        source: &str,
        entries: &[i32],
        start_now: bool,
    ) -> Result<usize, String> {
        if source.trim().is_empty() || source.len() > 240 || entries.is_empty() {
            return Err("world auction source is invalid".into());
        }
        let data = self.world_data.data().clone();
        let mut goods = Vec::new();
        let mut unique = entries.to_vec();
        unique.sort_unstable();
        unique.dedup();
        for entry in unique {
            let Some(config) = data.row("AuctionConfig", i64::from(entry)) else {
                continue;
            };
            if int(config, "_iAuction") != 1
                || int(config, "_iAuctionPrice") <= 0
                || int(config, "_iSellPrice") < int(config, "_iAuctionPrice")
                || int(config, "_iBaseRaisePrice") <= 0
                || data.row("ItemConfig", i64::from(entry)).is_none()
                || data.row("ItemConfig", int(config, "_iCurrency")).is_none()
            {
                continue;
            }
            let ceiling = int(config, "_iWorldAuctionCeiling").max(0);
            let open = self
                .roles
                .guild_challenge_auction_open(AuctionType::World as i32)
                .await
                .map_err(|error| error.to_string())?;
            if open.iter().filter(|lot| lot.entry == entry).count() as i64 >= ceiling {
                continue;
            }
            goods.push(entry);
        }
        if goods.is_empty() {
            return Ok(0);
        }
        let now = crate::now_secs() as i64;
        let (start, end) = if start_now {
            (now, now.saturating_add(86_400))
        } else {
            self.world_auction_window(now)
        };
        let source_key = format!("world:{source}");
        let exists = self
            .roles
            .db()
            .read({
                let source_key = source_key.clone();
                move |conn| {
                    Ok(conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM guild_challenge_auction_source WHERE source_key = ?1)",
                        [source_key],
                        |row| row.get::<_, bool>(0),
                    )?)
                }
            })
            .await
            .map_err(|error| error.to_string())?;
        if exists {
            return Ok(0);
        }
        let lots = build_auction_lots(
            &data,
            source_key.clone(),
            world_tab(&data),
            0,
            &[],
            &goods
                .into_iter()
                .map(|entry| AuctionGrant {
                    entry,
                    count: 1,
                    bind: 0,
                })
                .collect::<Vec<_>>(),
            false,
            0,
            start,
            end,
        )?
        .into_iter()
        .map(|mut lot| {
            lot.auction_type = AuctionType::World as i32;
            lot.state = if start > now { 1 } else { 2 };
            Ok(lot)
        })
        .collect::<Result<Vec<_>, String>>()?;
        let published = self
            .roles
            .publish_guild_challenge_auction(source_key, 0, lots.clone())
            .await
            .map_err(|error| error.to_string())?;
        if published.is_empty() {
            return Ok(0);
        }
        let notice = AuctionReddotNtf {
            reddot_type: AuctionReddotType::NewUpload as i32,
            auction_type: AuctionType::World as i64,
            item_types: lots
                .iter()
                .map(|lot| i64::from(self.auction_item_type(lot)))
                .collect(),
            ..Default::default()
        };
        for session_id in self.sessions.keys().copied().collect::<Vec<_>>() {
            if self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|role| self.guild_challenge_auction_visible(role, &lots[0]))
            {
                self.send_game(session_id, REDDOT, &notice);
            }
        }
        Ok(published.len())
    }

    async fn publish_due_world_auction_system(&mut self) {
        let now = crate::now_secs() as i64;
        if now < self.next_world_auction_publication_secs {
            return;
        }
        let day = (now + self.config.utc_offset_seconds).div_euclid(86_400);
        let data = self.world_data.data().clone();
        let entries = data
            .table("AuctionConfig")
            .iter()
            .filter(|(_, config)| {
                int(config, "_iAuction") == 1
                    && int(config, "_iAuctionPrice") > 0
                    && int(config, "_iSellPrice") >= int(config, "_iAuctionPrice")
                    && int(config, "_iBaseRaisePrice") > 0
                    && int(config, "_iWorldAuctionCeiling") > 0
                    && data.row("ItemConfig", int(config, "_iCurrency")).is_some()
            })
            .filter_map(|(entry, _)| entry.parse::<i32>().ok())
            .collect::<Vec<_>>();
        if entries.is_empty() {
            return;
        }
        if let Err(error) = self
            .publish_world_auction_system(&format!("system:{day}"), &entries, true)
            .await
        {
            warn!(%error, "scheduled world auction publication failed");
            return;
        }
        self.next_world_auction_publication_secs = day
            .saturating_add(1)
            .saturating_mul(86_400)
            .saturating_add(5 * 3_600)
            .saturating_sub(self.config.utc_offset_seconds);
    }

    pub(crate) async fn tick_activity_auction_publications(&mut self) -> Result<(), String> {
        let now_ms = crate::now_ms();
        if now_ms < self.next_activity_auction_tick_ms {
            return Ok(());
        }
        self.next_activity_auction_tick_ms = now_ms.saturating_add(1_000);
        self.publish_due_world_auction_system().await;
        let data = self.world_data.data().clone();
        for run in self
            .roles
            .dungeon_auction_runs(true)
            .await
            .map_err(|error| error.to_string())?
        {
            let result = async {
                if run.finalized || run.eligible.is_empty() {
                    self.roles
                        .finalize_dungeon_auction(
                            run.run_id,
                            format!("dungeon:{}", run.run_id),
                            run.guild_id,
                            Vec::new(),
                        )
                        .await
                        .map_err(|error| error.to_string())?;
                    return Ok::<(), String>(());
                }
                let source_type = run.src_type;
                let reward_role_id = if run.reward_role_id > 0 {
                    run.reward_role_id
                } else {
                    run.eligible.first().copied().unwrap_or(0)
                };
                let reward_role = self
                    .roles
                    .get(reward_role_id)
                    .await
                    .map_err(|error| error.to_string())?;
                let role = reward_role.ok_or("dungeon auction reward role missing")?;
                let group = run
                    .tiers
                    .iter()
                    .filter(|(minimum, _)| i64::from(*minimum) <= run.eligible.len() as i64)
                    .max_by_key(|(minimum, _)| *minimum)
                    .map(|(_, group)| *group)
                    .unwrap_or(0);
                let award = resolve_group_award(data.as_ref(), group, run.play_book)?;
                let grants = roll_auction_grants(data.as_ref(), award, &role, run.open_day)?;
                let start = crate::now_secs() as i64
                    + public_auction_param(data.as_ref(), "GamePlayAuctionAwaitTime", 30).max(0);
                let lots = build_auction_lots(
                    data.as_ref(),
                    format!("dungeon:{}", run.run_id),
                    source_type,
                    run.guild_id,
                    &run.eligible,
                    &grants,
                    true,
                    run.run_id,
                    start,
                    // Each item retains its own configured duration below.
                    start,
                )?;
                let lots = lots
                    .into_iter()
                    .map(|mut lot| {
                        let duration = data
                            .row("AuctionConfig", i64::from(lot.entry))
                            .map(|config| int(config, "_iTimeLast").max(1))
                            .ok_or("auction pricing missing")?;
                        lot.end = start.saturating_add(duration);
                        Ok::<_, String>(lot)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let published = self
                    .roles
                    .finalize_dungeon_auction(
                        run.run_id,
                        format!("dungeon:{}", run.run_id),
                        run.guild_id,
                        lots,
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                if published.is_empty() {
                    return Ok(());
                }
                let notice = AuctionReddotNtf {
                    reddot_type: AuctionReddotType::NewUpload as i32,
                    auction_type: AuctionType::Dungeon as i64,
                    src_types: vec![i64::from(source_type)],
                    ..Default::default()
                };
                for role_id in run.eligible {
                    if let Some(session) = self.role_owner.get(&role_id).copied() {
                        self.send_game(session, REDDOT, &notice);
                    }
                }
                Ok(())
            }
            .await;
            if let Err(error) = result {
                warn!(run_id = run.run_id, %error, "dungeon auction publication deferred");
            }
        }
        self.publish_pending_guild_league_auctions().await
    }

    pub(crate) async fn publish_pending_guild_league_auctions(&mut self) -> Result<(), String> {
        let data = self.world_data.data().clone();
        for pending in self
            .roles
            .pending_guild_league_auctions()
            .await
            .map_err(|error| error.to_string())?
        {
            let result = async {
                let completion = format!(
                    "{}:{}:{}:{}:{}:{}",
                    pending.tournament_index,
                    pending.tier,
                    pending.group_order,
                    pending.round,
                    pending.pair_order,
                    pending.ended_at
                );
                let source_key = format!("guild:league:{}:{completion}", pending.guild_id);
                let guild_setting = |key: &str, fallback| {
                    data.table("GuildSettingConfig")
                        .get(key)
                        .map(|row| row.get("_kValue").unwrap_or(row))
                        .and_then(ro3_data::int_value)
                        .unwrap_or(fallback)
                };
                let guild_need = guild_setting("GuildLeagueAuctionAwardNeedScore", 1000);
                let personal_need = guild_setting("GuildLeagueAuctionNeedScore", 20);
                let count_need = guild_setting("GuildLeagueAuctionNeedNum", 20);
                let guild_score = if pending.guild_id == pending.blue_guild_id {
                    pending.blue_score
                } else {
                    pending.red_score
                };
                let qualifying = pending
                    .participants
                    .iter()
                    .filter(|participant| {
                        participant.guild_id == pending.guild_id
                            && participant.score >= personal_need
                    })
                    .map(|participant| participant.role_id)
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>();
                let mail_template = guild_setting("GuildLeagueJoinAwardFailedMailID", 1124)
                    .clamp(0, i32::MAX as i64) as i32;
                let guild_members = self
                    .guild_store
                    .members(pending.guild_id)
                    .await
                    .map_err(|error| error.to_string())?
                    .into_iter()
                    .map(|member| member.role_id)
                    .collect::<std::collections::HashSet<_>>();
                let mut mail = Vec::new();
                for participant in &pending.participants {
                    if participant.guild_id == pending.guild_id
                        && guild_members.contains(&participant.role_id)
                        && !(guild_score >= guild_need && qualifying.len() as i64 >= count_need)
                    {
                        mail.push(GuildChallengeAuctionMail {
                            source_key: format!(
                                "guild-league:{completion}:no-auction:{}",
                                participant.role_id
                            ),
                            role_id: participant.role_id,
                            template_id: mail_template,
                            params: vec![guild_need, count_need],
                            attachments: Vec::new(),
                        });
                    }
                }
                for letter in mail {
                    self.roles
                        .enqueue_guild_league_auction_mail(
                            pending.tournament_index,
                            pending.round,
                            pending.pair_order,
                            pending.guild_id,
                            letter,
                        )
                        .await
                        .map_err(|error| error.to_string())?;
                }
                let mut lots = None;
                if guild_score >= guild_need && qualifying.len() as i64 >= count_need {
                    if !data
                        .table("GuildLeagueRankConfig")
                        .values()
                        .any(|row| int(row, "_iRank") == pending.tier)
                    {
                        return Err("guild league rank config missing".into());
                    }
                    let rank = data
                        .table("GuildLeagueRankConfig")
                        .values()
                        .find(|row| int(row, "_iRank") == pending.tier)
                        .ok_or("guild league rank config missing")?;
                    let field = if pending.won {
                        "_kAuctionAwardList"
                    } else {
                        "_kAuctionLoseAwardList"
                    };
                    let mut group = 0i64;
                    let mut threshold = -1i64;
                    if let Some(tiers) = rank.get(field).and_then(serde_json::Value::as_array) {
                        for tier in tiers {
                            let Some(tier) = tier.as_array().filter(|tier| tier.len() >= 2) else {
                                continue;
                            };
                            let minimum = ro3_data::int_value(&tier[0]).unwrap_or(i64::MAX);
                            if minimum <= qualifying.len() as i64 && minimum > threshold {
                                threshold = minimum;
                                group = ro3_data::int_value(&tier[1]).unwrap_or(0);
                            }
                        }
                    }
                    if qualifying
                        .iter()
                        .any(|role_id| !guild_members.contains(role_id))
                    {
                        return Err("guild league participant left the guild".into());
                    }
                    let source_type = auction_guild_source(data.as_ref(), 109)?;
                    let award = resolve_group_award(data.as_ref(), group, 101)?;
                    let role = self
                        .roles
                        .get(qualifying[0])
                        .await
                        .map_err(|error| error.to_string())?
                        .ok_or("guild league participant missing")?;
                    for role_id in &qualifying {
                        if self
                            .roles
                            .get(*role_id)
                            .await
                            .map_err(|error| error.to_string())?
                            .is_none()
                        {
                            return Err("guild league participant is missing".into());
                        }
                    }
                    let open_day = ro3_data::GameData::server_day(
                        self.config.server_open_time_secs,
                        crate::now_secs(),
                    )
                    .min(i32::MAX as i64) as i32;
                    let grants = roll_auction_grants(data.as_ref(), award, &role, open_day)?;
                    let start = crate::now_secs() as i64
                        + public_auction_param(data.as_ref(), "GuildAuctionExhibit", 5).max(0) * 60;
                    let end = start
                        + public_auction_param(data.as_ref(), "GuildAuctionTime", 30).max(1) * 60;
                    lots = Some(build_auction_lots(
                        data.as_ref(),
                        source_key.clone(),
                        source_type,
                        pending.guild_id,
                        &qualifying,
                        &grants,
                        false,
                        0,
                        start,
                        end,
                    )?);
                }
                self.roles
                    .complete_guild_league_auction(
                        pending.tournament_index,
                        pending.round,
                        pending.pair_order,
                        pending.guild_id,
                        source_key,
                        lots,
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                Ok::<(), String>(())
            }
            .await;
            if let Err(error) = result {
                warn!(
                    tournament = pending.tournament_index, round = pending.round,
                    pair = pending.pair_order, guild = pending.guild_id, %error,
                    "guild league auction publication deferred"
                );
            }
        }
        self.flush_guild_challenge_auction_mail().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{checkpoint_fixture, checkpoint_state, TestRoot};
    use std::sync::Arc;

    #[tokio::test]
    async fn world_system_publication_is_idempotent_and_queryable() {
        let (root, roles, _) = checkpoint_fixture();
        std::fs::write(
            root.join("data/config/AuctionConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "501": {"_iID": 501, "_iAuction": 1, "_iType": 2, "_iAuctionPrice": 100,
                    "_iSellPrice": 200, "_iBaseRaisePrice": 10, "_iCurrency": 7,
                    "_iWorldAuctionCeiling": 2, "_iTypeAttr": 3}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/AuctionTabConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "2": {"_iID": 2, "_iAuctionType": 2, "_iType": 0}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/ItemConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "501": {"_iID": 501, "_iType": 4},
                "7": {"_iID": 7, "_iType": 1}
            }))
            .unwrap(),
        )
        .unwrap();
        let data = Arc::new(crate::WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        let (mut state, _) = checkpoint_state(roles, data).await;
        let _cleanup = TestRoot(root);
        assert_eq!(
            state
                .publish_world_auction_system("test", &[501], true)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            state
                .publish_world_auction_system("test", &[501], true)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            state
                .publish_world_auction_system("other", &[501], true)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            state
                .publish_world_auction_system("full", &[501], true)
                .await
                .unwrap(),
            0
        );
        let lots = state
            .roles
            .guild_challenge_auction_open(AuctionType::World as i32)
            .await
            .unwrap();
        assert_eq!(lots.len(), 2);
        assert!(lots
            .iter()
            .all(|lot| lot.guild_id == 0 && lot.eligible.is_empty()));
        assert!(lots.iter().all(|lot| lot.src_type == 2 && lot.price == 100));
    }

    #[tokio::test]
    async fn scheduled_world_publication_runs_daily_and_survives_restart_without_duplicates() {
        let (root, roles, _) = checkpoint_fixture();
        let _cleanup = TestRoot(root.clone());
        for (name, value) in [
            (
                "AuctionConfig.json",
                serde_json::json!({"501": {"_iID": 501, "_iAuction": 1, "_iType": 2,
                    "_iAuctionPrice": 100, "_iSellPrice": 200, "_iBaseRaisePrice": 10,
                    "_iCurrency": 7, "_iWorldAuctionCeiling": 2, "_iTypeAttr": 3}}),
            ),
            (
                "AuctionTabConfig.json",
                serde_json::json!({"2": {"_iID": 2, "_iAuctionType": 2, "_iType": 0}}),
            ),
            (
                "ItemConfig.json",
                serde_json::json!({"501": {"_iID": 501, "_iType": 4}, "7": {"_iID": 7, "_iType": 1}}),
            ),
        ] {
            std::fs::write(
                root.join(format!("data/config/{name}")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = Arc::new(crate::WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        let (mut state, _) = checkpoint_state(roles.clone(), data.clone()).await;
        state.publish_due_world_auction_system().await;
        state.publish_due_world_auction_system().await;
        assert_eq!(
            state
                .roles
                .guild_challenge_auction_open(AuctionType::World as i32)
                .await
                .unwrap()
                .len(),
            1
        );
        let (mut restarted, _) = checkpoint_state(roles, data).await;
        restarted.publish_due_world_auction_system().await;
        assert_eq!(
            restarted
                .roles
                .guild_challenge_auction_open(AuctionType::World as i32)
                .await
                .unwrap()
                .len(),
            1
        );
    }
}
