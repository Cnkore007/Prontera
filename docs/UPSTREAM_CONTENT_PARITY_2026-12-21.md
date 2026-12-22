# Upstream content parity inventory — 2026-12-21

当前汇总见 [PROJECT_STATUS.md](PROJECT_STATUS.md)；按上游最新提交重新核对的全量对比见 [RO3EMU_PARITY_2026-12-22.md](RO3EMU_PARITY_2026-12-22.md)。

## Baselines

- Prontera audit base: `0e610318292451252574177dc9e7d8cf85e4c743`
- Upstream C# `aethai/ro3emu-server`: `b2b6fba77e618e612ed79c5e0fe09031959c68f6`
- Rust reference `Cnkore007/ro3emu-rs`: `8a387c9da158e7b1b4d9035f9c6394bebf10a4be`
- Client data: `/Users/kimmy/Documents/ro3/Morroc/vendor/Ragnarok3` (read-only; see [CLIENT_DATA_PARITY_2026-12-21.md](CLIENT_DATA_PARITY_2026-12-21.md))

The Rust reference has no remaining production-function gap after accounting for renames and Prontera's instance-scoped territory-capacity refactor. The items below are upstream C# content systems outside that reference baseline.

## Status by system

| System | Upstream entry points | Prontera status | Remaining work |
| --- | --- | --- | --- |
| OnePiece / Rift | `RiftBattleService.Rift.cs`, `RiftBattleService.OnePiece.cs`; `32700`, `30400`, `30406`, `42033/42047`, `30401/30403`, `83350/83351` | Partial: authoritative public and private slices | Implemented `DailyActivityConfig[200]` weekday/window rounds, weighted map/point/star/scene stone placement, reserved UID/custom data, AOI, 32700 validation/echo, 83350/83351 tracker, appearance broadcast and rollover. Remaining: encrypted three-client party/boss/reward E2E |
| Mock Battle / Leisure Forty | `CasualBattleService*.cs`; `43504`, `82682`, `30441`, `30442–30451`, `30117/30132`, `5070` | Partial: non-playable availability/signup/profile shell | Implemented table-driven 1084 weekly phase projection, 3304 signup with party admission, 82682 group cancellation/HUD expiry and durable 5070 profile fields. Remaining: arena formation/entry, PvP/PvE scoring, virtual teams, Madogear, a separate deferred-settlement schema and rewards |
| Ilmata / Guild Challenge | `GuildChallengeService.cs`, `ScriptedDungeonService.Whale.cs`, `.Melody.cs`, `ChaosCourtService.cs`; `83300–83302`, `32266/32267`, `30400`, `30106/30124` | Partial: management, single-scene combat, Whale escape and Melody opener | Schema v57 durable guild state and v58 personal/attempt journals, custom-week schedule/5004 projection, cycle/unlock reconciliation, management/call-to-arms, shared preparation, authored monsters, 30401 vars, revive/wipe/deadline rules, 30403 results, durable progress/best times, atomic personal rewards, 103014 participation and frozen clear journal are implemented. Whale room migration preserves run identity/return points, carries var 142 and boss HP, enforces 70%/40% escape floors, plays the authored chase/slide preparation before each escape, returns from authored Wastes/Chute finish regions, synchronizes Chute slide/Lope controls, and implements the phase 1/6 airship cannon puzzle, grappling-line boarding, phase 2/4/7 group-71 Rapid-Fire Cannons, Hollow Jellyfish/Almagia mouth front mechanics, airship summon waves, four-elite summons, cloud explosion/tracking props, Ilmata AI-family skill-book reconstruction, self-centred normal Boss damage rotation with show-timed single-target/circle/fan/rect hits, self/hostile buffs, monster summons/ground objects with blast/cleanup, server-started ground warnings, per-wave hit rings, charge/knockback/pull displacement, Melody health-led threshold guards, the 90% Harp/Lope window with TransformMark/normal-attack remapping/double jump/airborne Harp evasion, ephemeral dungeon task-chain projection and phase 4 point-39 rally return. Remaining: Melody 15% last Harp, Shadows, Almagia, Water Wall/Vortex and Movement, ChaosCourt, stories/lobbies and auction publication/dividends |
| Player stalls / auction | `StallsService.cs`, `EconomyMessages.cs`; `5058`, `33401/33403–33418`; `5063`, `82000/82001/82004–82020` | Missing | Stall ownership/listing/trade, server-created auction lots, tax/fee/refund persistence. Guild black market and territory auction are separate systems |
| Siege ladders / ramparts | `SiegeService.SiegeJumps.cs`, `.SiegeUnits.cs`; skills `4900001/4900101/4902001/4902101`, `31102`, `5025` | Missing | Castle scene `2230101`, ladder placement/state, rampart skill lending and wall-jump movement |
| MVP reward banks | `MvpService.Banks.cs`, `MvpService.AwardNumAsync`; `43011` | **Implemented** | Schema v53, five client fields, `70/42` caps, missed-day refill, atomic killing-blow spend, E2E. First/team/join/rare/ranking awards remain closed |
| Bonus Time / vigor | `WildAfkService.cs`, `LifeJobService.cs`, `GatheringService.cs`, `DailyActivityService.RingBank.cs`, `TaskObjectives.CountsTheDay`; `5035`, `43401–43412`, `5018`, `5010`, `31323`, `32700/32702/33516`, `33501–33516`, restrictions `1004/1005` | **Implemented** | Durable profession/recipe state, forge, gathering/minigame, titles/skills, type-45 vigor potions, magic-food permanent attributes and season reset. Type 35 stays excluded because recipe 20054 is absent, matching upstream |
| Moonlight Flower seek | `ScriptedDungeonService.HideAndSeek.cs`; scene `3120802`, `1022` chats | **Implemented** | Multi-round timing, all-member lookup, searched places, reset/win, cleanup and integration tests |

## Implemented correctness slice

The upstream weekly day-counter reset rule is now ported:

- `DailyActivityConfig[106]` and `[107]` are weekly rows (`_iCount = 7`, `_iResetTimeType = 105`) whose quests count a game day (`500130 -> [106901, 3600]`, `500070 -> [106906, 1004, 100]`, caravan `500080 -> [104011, 1]`).
- A daily rollover reissues only those quests while preserving the weekly row's `TaskCompleteTimes`.
- A weekly rollover still resets the row and its quests.
- Reference: `DailyActivityService.cs` rollover lines 174–188, `DailyActivityService.RingBank.OncePerDay`, `TaskObjectives.CountsTheDay`, and `DailyTests.AWeeklyRowCountedFromTheDaysCounterCompletesOncePerDay`.

The gathering slice is implemented: authored RefreshInfo nodes become public-map NPC actors in the `1<<42` UID range; 32700/32702 validate and publish the cast, 33516 bounds selected minigame completion, and collection rewards commit with vigor, profession EXP, collection counters, tasks and inventory. Movement/death/scene leave/disconnect cancel pending casts, while depletion schedules independent refreshes with new actor generations. Title selection and selected-skill modifiers use the same transactional life-job path; type-45 vigor potions, magic-food permanent attributes and season title reset complete the life-job slice.

## Bonus Time implementation slice

- Schema v54 stores the upstream JSON wrapper (`DBWildAFKInfo` plus daily epoch, consumed-today counter, millisecond remainder, toggle timestamp and lifetime totals) with full-state CAS.
- Schema v55 stores `DBLifeJobInfo` separately. Login/asset replay sends 5010; 33501 switches professions, 33506 learns authored recipes, 33510 reserves a non-mutating single-use quote, and 33504 commits batch materials, currency-407-first vigor, outputs, profession EXP and 106906 together. 33513/33514 return both base vigor-cost maps through 33515.
- The 05:00 local clock uses the client's 60-minute daily grant and 50400-second cap, preserves fractional milliseconds, caps each active interval at the 10-second kill monitor, and never charges offline time.
- Login sends full 5035 plus the end-notice increment; 43401/43403/43404/43405/43406/43408/43409/43410/43411 are routed. Offline summary and AFK dungeon start remain refused with upstream codes.
- Only unlocked, alive, loaded players on qualifying public fields/caves killing ordinary monsters with an active bank select environment 1. MVP/boss aggro suspends the clock.
- Qualified kills update kill/drop/lifetime totals and the AFK blob in the existing kill receipt transaction. Daily rollover writes activity/task/AFK/life state together.
- `106901` reads lifetime `SumHighMultiplierTime` for ordinary quests and committed today's whole seconds for daily tracking; `106906` reads committed vigor spending. Daily rollover immediately reissues eligible tracking quests up to the row's weekly `_iCount`.
- Scene leave/loading and death settle only through the transition timestamp and clear the kill-monitor anchor, preventing transition-tail charging. The final second before 05:00 is credited and any held award settled before reset; the restored bank is not charged by that same reconcile.
- Vigor has durable restriction 1004/1005, currency-407-aware 5018 projection, daily runtime state and atomic forge/gathering spending. Selected life-skill modifiers adjust costs, speed, EXP, output, free-vigor rolls, refunds, zero-vigor recovery and the durable vigor cap; vigor potions and magic-food permanent attributes use the same reconciled life state.

## Validation boundary

A system is marked implemented only when its authoritative runtime, persistence (where required), client-visible protocol path and automated tests exist. Data-table presence alone is not parity. The current real-client smoke run proves loading/AOI/login/MVP-bank compatibility for the normalized export, not full gameplay compatibility for the missing systems.
