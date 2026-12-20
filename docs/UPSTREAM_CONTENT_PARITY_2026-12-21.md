# Upstream content parity inventory — 2026-12-21

## Baselines

- Prontera audit base: `0e610318292451252574177dc9e7d8cf85e4c743`
- Upstream C# `aethai/ro3emu-server`: `b2b6fba77e618e612ed79c5e0fe09031959c68f6`
- Rust reference `Cnkore007/ro3emu-rs`: `8a387c9da158e7b1b4d9035f9c6394bebf10a4be`
- Client data: `/Users/kimmy/Games/Ragnarok3` (read-only; see [CLIENT_DATA_PARITY_2026-12-21.md](CLIENT_DATA_PARITY_2026-12-21.md))

The Rust reference has no remaining production-function gap after accounting for renames and Prontera's instance-scoped territory-capacity refactor. The items below are upstream C# content systems outside that reference baseline.

## Status by system

| System | Upstream entry points | Prontera status | Remaining work |
| --- | --- | --- | --- |
| OnePiece / Rift | `RiftBattleService.Rift.cs`, `RiftBattleService.OnePiece.cs`; `32700`, `30400`, `30406`, `42033/42047`, `30401/30403`, `83350/83351` | Missing | `DailyActivityConfig[200]` window, stone interaction, ready queue, map/monster/reward tables, `role.timed_battle` and obligation persistence |
| Mock Battle / Leisure Forty | `CasualBattleService*.cs`; `43504`, `82682`, `30441`, `30442–30451`, `30117/30132`, `5070` | Missing | Signup/roster, arena and Madogear runtime, settlement, `role.timed_battle` / `casual_battle_obligation` |
| Ilmata / Guild Challenge | `GuildChallengeService.cs`, `ScriptedDungeonService.Whale.cs`, `.Melody.cs`, `ChaosCourtService.cs`; `83300–83302`, `32266/32267`, `30400`, `30106/30124` | Missing | Guild challenge schema, call-to-arms, multi-scene stage runtimes and rewards |
| Player stalls / auction | `StallsService.cs`, `EconomyMessages.cs`; `5058`, `33401/33403–33418`; `5063`, `82000/82001/82004–82020` | Missing | Stall ownership/listing/trade, server-created auction lots, tax/fee/refund persistence. Guild black market and territory auction are separate systems |
| Siege ladders / ramparts | `SiegeService.SiegeJumps.cs`, `.SiegeUnits.cs`; skills `4900001/4900101/4902001/4902101`, `31102`, `5025` | Missing | Castle scene `2230101`, ladder placement/state, rampart skill lending and wall-jump movement |
| MVP reward banks | `MvpService.Banks.cs`, `MvpService.AwardNumAsync`; `43011` | **Implemented** | Schema v53, five client fields, `70/42` caps, missed-day refill, atomic killing-blow spend, E2E. First/team/join/rare/ranking awards remain closed |
| Bonus Time / vigor | `WildAfkService.cs`, `LifeJobService.cs`, `DailyActivityService.RingBank.cs`, `TaskObjectives.CountsTheDay`; `5035`, `43401–43412`, `5018`, `5010`, `33501/33504/33506/33510/33513/33514`, restrictions `1004/1005` | **Bonus Time implemented; base forge implemented; full life jobs partial** | Durable profession/recipe state, base forge vigor payment and 106906 are implemented. Gathering/minigame, titles and selected life-skill modifiers remain missing |
| Moonlight Flower seek | `ScriptedDungeonService.HideAndSeek.cs`; scene `3120802`, `1022` chats | **Implemented** | Multi-round timing, all-member lookup, searched places, reset/win, cleanup and integration tests |

## Implemented correctness slice

The upstream weekly day-counter reset rule is now ported:

- `DailyActivityConfig[106]` and `[107]` are weekly rows (`_iCount = 7`, `_iResetTimeType = 105`) whose quests count a game day (`500130 -> [106901, 3600]`, `500070 -> [106906, 1004, 100]`, caravan `500080 -> [104011, 1]`).
- A daily rollover reissues only those quests while preserving the weekly row's `TaskCompleteTimes`.
- A weekly rollover still resets the row and its quests.
- Reference: `DailyActivityService.cs` rollover lines 174–188, `DailyActivityService.RingBank.OncePerDay`, `TaskObjectives.CountsTheDay`, and `DailyTests.AWeeklyRowCountedFromTheDaysCounterCompletesOncePerDay`.

The next life-job slice is gathering: authored map nodes, 32700/32702/33516 interaction and settlement, collection/drop unlocks and the same atomic vigor/material/reward transaction. Title selection and selected-skill modifiers remain separate work; the current forge intentionally uses base `_iVitalitycost` only.

## Bonus Time implementation slice

- Schema v54 stores the upstream JSON wrapper (`DBWildAFKInfo` plus daily epoch, consumed-today counter, millisecond remainder, toggle timestamp and lifetime totals) with full-state CAS.
- Schema v55 stores `DBLifeJobInfo` separately. Login/asset replay sends 5010; 33501 switches professions, 33506 learns authored recipes, 33510 reserves a non-mutating single-use quote, and 33504 commits batch materials, currency-407-first vigor, outputs, profession EXP and 106906 together. 33513/33514 return both base vigor-cost maps through 33515.
- The 05:00 local clock uses the client's 60-minute daily grant and 50400-second cap, preserves fractional milliseconds, caps each active interval at the 10-second kill monitor, and never charges offline time.
- Login sends full 5035 plus the end-notice increment; 43401/43403/43404/43405/43406/43408/43409/43410/43411 are routed. Offline summary and AFK dungeon start remain refused with upstream codes.
- Only unlocked, alive, loaded players on qualifying public fields/caves killing ordinary monsters with an active bank select environment 1. MVP/boss aggro suspends the clock.
- Qualified kills update kill/drop/lifetime totals and the AFK blob in the existing kill receipt transaction. Daily rollover writes activity/task/AFK/life state together.
- `106901` reads lifetime `SumHighMultiplierTime` for ordinary quests and committed today's whole seconds for daily tracking; `106906` reads committed vigor spending. Daily rollover immediately reissues eligible tracking quests up to the row's weekly `_iCount`.
- Scene leave/loading and death settle only through the transition timestamp and clear the kill-monitor anchor, preventing transition-tail charging. The final second before 05:00 is credited and any held award settled before reset; the restored bank is not charged by that same reconcile.
- Vigor has durable restriction 1004/1005, currency-407-aware 5018 projection, daily runtime state and atomic base-forge spending. Gathering and selected life-skill modifiers are not yet ported.

## Validation boundary

A system is marked implemented only when its authoritative runtime, persistence (where required), client-visible protocol path and automated tests exist. Data-table presence alone is not parity. The current real-client smoke run proves loading/AOI/login/MVP-bank compatibility for the normalized export, not full gameplay compatibility for the missing systems.
