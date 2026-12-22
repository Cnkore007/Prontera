# Client-data parity evidence — 2026-12-21

## Source and safety

The independent client installation at `/Users/kimmy/Documents/ro3/Morroc/vendor/Ragnarok3` was inspected read-only. No client executable, managed DLL, recovered Lua chunk, or downloaded exporter was run from inside the client directory.

The recovered Lua payload uses the custom `0x1E Lua 0x54` bytecode format. It is not plaintext Lua or JSON. The existing Morroc decoder (`scripts/decode_lua_chunks.py`, documented by `Ro3Emu.DataExport.LuaChunkDecoder`) decoded all 13,517 modules successfully into a new temporary directory. Config tables were then evaluated by an isolated .NET 8 build of the audited upstream `LuaConfigExporter`, with the decoded tree and output directory passed as arguments. The client VFS was read through the audited read-only `Vfs`/`NavExporter` implementation.

Raw client data and generated exports are not committed to this repository.

## Export inventory

The normalized temporary game-data export contains:

- 518 config tables (`config/*.json`)
- 381 scene-editor documents (`sceneeditor/*.json`)
- 2,222 skill/show templates (`skills/*.json`)
- 172 navigation grids (`nav/*.bytes`)

Five `MapResource` navigation names are absent from the client VFS itself:

- `sc_gvg_lingtuzhan_001_0_0data.bytes`
- `sc_gvg_lingtuzhan_001_0_1data.bytes`
- `sc_gvg_lingtuzhan_001_1_0data.bytes`
- `sc_gvg_lingtuzhan_001_1_1data.bytes`
- `sc_gve_s2_seesaw_001data.bytes`

`Lua_DBManager` is the only config-module evaluation failure; upstream `GameDataExport.ExpectedTableFailures` explicitly classifies it as a non-table module.

A real-data smoke run loaded the normalized export, created/selected a role in scene `10111`, received the client NPC/monster AOI and login datasets, and verified the `70/42` MVP bank projection through encrypted `43011` (`5,3,3,3` on a new role).

## Verified content rows

### MVP reward banks

`PublicParamConfig`:

- `MvpJoinBankCap = 70`
- `MvpSideBankCap = 42`

The 17 `MVPConfig` rows expose `_iFirstDamageAward`, `_iLastDamageAward`, `_iPartAward`, `_iTeamAward`, `_iRareAward`, `_iNPCID`, `_iMapID`, `_iLevelDiff`, and `_iRefreshTime`. The client protobuf descriptor confirms `MVPPlayerInfo.join_remain`, `team_remain`, `first_remain`, `last_remain`, and `mvp_bank_initialized`.

### Weekly activities

`DailyActivityConfig`:

- Row `106` (Bonus Time): `_iCount = 7`, `_iResetTimeType = 105`, `_iiLv = 37`, `_kTaskProgress = [500130]`.
- Row `107` (vigor/Life): `_iCount = 7`, `_iResetTimeType = 105`, `_iiLv = 34`, `_kTaskProgress = [500070]`.
- Row `200` (OnePiece): `_kTime = [1000, 2200]`, `_iiLv = 44`, `_iFunction = 95`, `_kTaskProgress = [1400011]`.

`PublicParamConfig` also exposes `VitalityInitCount = 500`, `VitalityExtraLimit = 5000`, `OnHookDailyFightTime = 60`, `OnHookPointsLimit = 50400`, `OnHookFightTimeLimit = 180`, and `OnHookConditionMonito = 10`.

### Moonlight Flower hide-and-seek

`ChatConfig[5310010]` is type `16` (`CombatCountdownTip`) with `_iTime = 5000`. Rows `5310011`–`5310014` are type `2` bubbles; `5310005`–`5310007` are type `7` secretary messages. These values match the timing and message types used by the upstream `3120802` reconstruction.

## Content audit

Running `ro3-data audit` against the normalized export read 2,740 tables/skill files, 121 maps, 1,072 tasks, 1,289 equipment rows, 102 crafting recipes, 192 enchantments, and 959 special effects. It reported 191 errors and 3,996 warnings. The task engine supports only the ported condition/target/action subset, so tasks outside that subset remain unsupported; this is a known capability gap, not evidence that the client rows are unreadable. The audit remains a reference-integrity report and does not by itself prove gameplay parity.
