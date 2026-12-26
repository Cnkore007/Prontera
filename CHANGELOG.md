# 更新日志

本文件记录 Prontera 的发布变更。版本号与 `Cargo.toml` 的 workspace 版本保持一致。

## [Unreleased]

## [0.0.5] - 2026-12-26

### Added

- Virtual `Clock` abstraction (`ro3-world/src/clock.rs`: `Clock` trait, `SystemClock`, `ManualClock`) wired into `LoopState` for deterministic world simulation and unit testing (PR #19).
- `SpatialGrid` spatial grid AOI (`GRID_CELL_SIZE = 68.0`) and `BinaryHeap` `O(N log N)` player-cap rebalancing in `ro3-world/src/aoi.rs`, preserving 60m/68m hysteresis, 5m replacement thresholds, forced distant units, and safe handling of negative or non-finite coordinates (PR #20).
- Non-blocking per-role ordered async checkpoint persistence pipeline `AsyncCheckpointQueue` (`ro3-world/src/persistence.rs`) featuring in-place snapshot coalescing, bounded 64 concurrent in-flight writes (`MAX_INFLIGHT_CHECKPOINTS = 64`), zero busy-loop idling, and safe draining across `select_role`, `detach_role`, final cleanup, and graceful shutdown (PR #20).
- 8 slow-tick and async persistence observability metrics (`ticks_total`, `slow_ticks_total`, `max_tick_ms`, `checkpoint_async_submitted`, `checkpoint_async_coalesced`, `checkpoint_async_completed`, `checkpoint_async_failed`, `checkpoint_in_flight`) exported via `WorldMetricsSnapshot` and `/prontera/metrics` (PR #20).
- 8 new unit tests covering spatial grid equivalence/safety/crowded battlefield scale (`aoi.rs`), async checkpoint concurrency/coalescing/retry/drain (`persistence.rs`), and world metrics snapshots (`metrics.rs`), alongside `/prontera/metrics` export assertions in `ro3-server/src/main.rs` (PR #20).

### Changed

- Split `ro3-world/src/lib.rs` by 96.2% (52,825 → 2,008 lines) into 15 cohesive submodules (`msg_id`, `session_lifecycle`, `world_dispatch`, `scene_aoi`, `world_tick`, `combat_runtime`, `buff_runtime`, `role_inventory`, `dungeon_runtime`, `dungeon_specials_runtime`, `role_progression`, `combat_helpers`, `inventory_helpers`, `tests`, `metrics`) and grouped 30 internal `LoopState` fields into 5 sub-structs (`WorldCoreStores`, `LifecycleState`, `WorldTimers`, `DungeonRuntimeState`, `SceneCombatState`) with full API compatibility (PR #19).
- Refactored `sync_all_aoi` (plus `join_scene` / `leave_scene_inner` peer syncs) into scene-level batched visibility refreshes using one `SpatialGrid` and `forced` set per active `(scene, instance_id)` with zero-copy `Bytes` broadcast envelopes (PR #20).
- Advanced the workspace version from `0.0.4` to `0.0.5` across all 12 `ro3-*` workspace crates; the SQLite database schema remains **v70** (no migration required when upgrading from `v0.0.4`).
- Updated `README.md`, `CHANGELOG.md`, and `ROADMAP.md` to highlight the P0 architectural refactoring and P1 concurrency/performance upgrades.

### Fixed

- Eliminated all 389 production `.unwrap()` calls and 150+ unsafe map `[&key]` indexings across server crates (`ro3-world`, `ro3-data`, `ro3-db`, `ro3-http`, `ro3-micro`), bringing production `.unwrap()` count to zero (PR #19).
- Fixed all 5 flaky wall-clock assertions in `guild_challenge_tests.rs` by routing timing through the virtual `Clock` abstraction (PR #19).
- Eliminated serial per-role SQLite fsync stalls on the 50ms world tick loop during high-concurrency checkpoint flushes while preserving strict monotonic per-role revision order and failure retry semantics (PR #20).

### Validation

- Validated in GitHub Actions across 5 parallel CI jobs (`Lint & Audit`, `MSRV 1.89 Check`, `test`, `Check (macos-15)`, `Check (windows-latest)`); 3-platform release archives are built and verified in cloud by `release.yml`.
- Static audit confirmed 0 production `.unwrap()` calls across all server crates; all automated tests use synthetic configuration and do not certify native-client compatibility.

## [0.0.4] - 2026-12-26

### Added

- Skill cleanse support for Cleanse/Cleanse2, Antidote, and Detoxify, including +50/+79 debuff copies, non-dispellable poison removal, delayed poison immunity, protocol notifications, and regression coverage for locked, area, and healing casts.
- Static raid trials for Maya, Osiris, Pharaoh, Orc Hero, and Baphomet, including frozen player circles, shelter shadows, marked-player spread verdicts, per-trial repeat scheduling, mark-buff cleanup, and maximum-HP failure damage.
- Nasha's raid `Dance test` (`stand` rule), including multi-dungeon Boss activation, timed trigger circles, countdown tips, Boss hold/show, Perfect State rewards, maximum-HP failure damage, AOI resync, and cleanup.
- Scripted dungeon companions for `1022001`, including independent target/search/attack AI, participant kill credit, monster retaliation, Boss area hits, AOI isolation, cleanup, and permanent death.
- Scripted dungeon ride/drive and scene continuation for `1000301`, including route interpolation, alone carrier re-show, vehicle seat/3C/carry synchronization, driver region sampling, exit delay, and `continuesTo`.
- Melody's remaining combat beats: Bagpipe Sound Blade ring/spin/triangle/square volleys, Almagia Water Wall sweeps and five-pulse Water Vortex, 15% second-row Harp, and authored Shadow/Almagia lifecycle with damage, clear and reward isolation.
- Melody's 30% Opening Movement stage, including three note rounds, red/blue transformations, matching-note removal, opposing-note knockback, remaining-note explosions, camera/BGM/scenery restoration, reconnect resync, and the two-step Boss hide/rebuild sequence.
- Nightmare ChaosCourt's authoritative three-phase script, including HP floors and phase skipping, Almagia and statue placement, data-driven warning timing and geometry, seeded random targets, note colours, Kun actions, stage lights, music-box pillars, shockwaves, cleanup, and script-unit damage/reward isolation.
- Ilmata opening/win stories with per-member delivery and result gating, won-stage Kafra interactions and untracked Whale lobbies, followed by client-driven 30400 continuation into each member's next-stage room.
- Durable Guild Challenge auctions: activity-125 publication, manual/fixed/proxy bidding, public pre-buys, pause/resume, batch operations, World Auction transfer, dungeon passing/random-unsold settlement, participant dividends, personal history, idempotent mailbox delivery, restart recovery and schema v61 migration.
- Ordinary-dungeon and Guild League auction producers: personal-reward eligibility journaling, run ready/finalize recovery, participant-count tiers, win/loss reward groups, nonqualifying mail 1124, durable match schedules, and schema v62 recovery tables.
- All 16 reconstructed raid scripts and 50 trials, including occupy/kill/collect/carry/guard/charge/lure/compose rules, linked players, moving sweeps, fuse deadlines, waves and compose replay.
- Spirit Tower floors, owned-pet formation and combat, first-pass rewards, Valhalla challenges and prayer, Realm preparation/shared revives/honors, and Training countdown/DPS rewards.
- Economy and social growth slices: gift codes, player market and stalls, ordinary auction producer, voice messages, tavern, adventure group ceremonies/rally/rewards, appearance and class specialization, plus generic pets/totems/Emblem/Paragon persistence.
- Mock Battle 40v40 battlefield slice (team balancing, prep/main/sudden-death phases, PvP/PvE scoring, Madogear vehicles, settlement and login replay).
- Survivor 100-player battle royale core server loop (matchmaking, job/drop selection, poison ring, loot/upgrades, death/revive/ID cards, rankings/scores/currency rewards and login replay).
- Cloud CI & multi-platform release automation: parallel cached `ci.yml` (Lint & Audit, MSRV 1.89, test, `macos-15`, `windows-latest`), tag-driven 3-platform `release.yml` (`linux-x86_64`, `macos-aarch64`, `windows-x86_64` with `.sha256` and `SHA256SUMS.txt`), and scheduled/manual `e2e.yml`.

### Changed

- Replace the MIT option with [MIT + NO CLAUDE (MITNC-1.0)](LICENSE-MITNC), a source-available license that excludes Anthropic, PBC and related parties. Existing GPL licensing and prior releases remain unchanged.
- Upgrade the database schema from v58 to v70 with Guild Challenge auction tables, item binding columns, ordinary-dungeon/Guild League auction recovery tables, owned-pet roster and Training blobs, market/appearance/specialization/pet/totem/Emblem/Paragon and social state tables.
- Advanced the workspace version from `0.0.3` to `0.0.4`.
- Refreshed `README.md` with release/build/platform badges, quick navigation, Alert callouts, prebuilt 3-platform quick start, deduplicated feature overview, and cloud automation documentation.

### Fixed

- Fixed Windows compilation in `ro3-private-files` by using `SetSecurityInfo` (instead of non-existent `SetSecurityInfoW`), adding Windows `verify_owner`, and guarding `INVALID_HANDLE_VALUE`.
- Updated GitHub Actions macOS runners from deprecated `macos-14` to `macos-15`, and switched Rust caching to GitHub-owned `actions/cache` to comply with repository allowlist policy.
- Fixed-price auction purchases no longer grant the item both immediately and again on login; fixed purchases and expiring bids share the durable item Outbox and online 5009 synchronization.
- Fixed-price self-buyout charges only the difference between the buyout price and the leader's existing reservation.
- Mail attachment claims now create a missing mailbox atomically and accept legacy unbound attachment vectors; equipment ranking reads the new binding columns at the correct offsets.
- Expiry settlement now compares the previous lot revision against the terminal CAS update, and refunded bidders receive their updated currency online.
- Kafra confirmation no longer advances the shared stage for one player; the client's next 30400 creates the next-stage room and preserves each member's original return point.
- Database reopening revalidates both existing content-state tables and the v61 auction schema; auction expiry scans are throttled to avoid per-tick database contention.
- Background auction and league scans are throttled so reconnect admission cannot be blocked by idle world ticks.
- Raid fuses now initialize at trial start, early blasts judge before removing their bells, late blasts judge at the window end, and charges freeze their aim at the authored deadline.
- Raid charge timing waits for its frozen aim, uses the navigation-clamped reach and authoritative Boss position/facing, and publishes the final movement; carry consumes its buff on the Boss hit, breaker hits remove only landed-area objects, and late pull/link events drain again.
- Tower pet action time now honors `_iActionTimeInfluence`; support healing keeps authoritative HP properties and viewer updates synchronized.
- Training reset now respawns the dummy and publishes an idle snapshot; committed challenge results persist the authoritative Training blob and advance quest target 210006 once.
- Training dummy updates now require an open, loaded practice attempt in a training scene and always answer refusal paths; challenge completion rejects departed or concurrent finishes, keeps failed commits retryable, and stops repeating results after settlement.
- Tower settlement now advances quest targets 101007/101010 and cleared-floor targets 101014/104008, while Valhalla clears advance 334001. Quest progress commits atomically with dungeon rewards, refreshes on login/late task acceptance, and duplicate Training results cannot advance 210006 twice.

### Validation

- Validated in GitHub Actions across `ubuntu-latest` (`Lint & Audit`, `MSRV 1.89 Check`, `test`), `macos-15`, and `windows-latest`; release archives are built and verified in cloud by `release.yml`.
- All automated tests use synthetic configuration and do not certify native-client compatibility or upstream inferred rules.

### Known boundaries

- Survivor shop, Magic Dice/Adventure, full follow, spectating, and weekly quests remain to be implemented.
- Mock Battle, Survivor, Ilmata/ChaosCourt, and raid trials have not yet been verified against an official client.
- The repository does not include official client assets, exported tables, keys, or runtime databases.

## [0.0.3] - 2026-12-23

### Added

- GitHub Actions CI for formatting, shell syntax, Clippy, and workspace tests.
- Dependabot configuration for Cargo and GitHub Actions dependencies, plus `cargo audit` in CI.
- Security policy, private vulnerability reporting guidance, and a pull request checklist for validation and security review.
- Expanded `.gitignore` coverage for private keys, environment files, and SQLite databases.

### Changed

- Restructured the README with release/CI badges, an architecture diagram, quick navigation, and clearer security guidance.
- Added MIT as an alternative license alongside GPL-3.0-or-later.
- Upgraded the `rsa` crate from 0.9 to 0.10 to address RUSTSEC-2023-0071 / CVE-2023-49092.
- Raised the minimum supported Rust version to 1.89 for the patched RSA and SQLite dependency stacks.
- Upgraded `rusqlite` and `serde_json` to resolve RUSTSEC-2026-0459, RUSTSEC-2026-0649, RUSTSEC-2026-0650, and RUSTSEC-2026-0659.
- Advanced the workspace version to `0.0.3`; the database schema remains v58.

### Fixed

- Guild founding now charges the client-visible `GuildCreateCostShow` item cost for both instant and responder flows, with legacy `GuildCreateCost` fallback.
- Party markers now accept, synchronize, and resync the ten `TeamSetFlag` slots for all online party members.
- Wild MVP briefs now include every configured MVP and report alive or reborn state with a client-compatible respawn countdown.

### Validation

- `cargo fmt --all -- --check`：通过。
- `cargo clippy --workspace --all-targets --locked -- -D warnings`：通过，零警告。
- `cargo test --workspace --locked`：1103 passed。
- `cargo audit`：通过；保留 5 条既有警告（1 条 unmaintained、4 条 yanked）。
- Shell 语法检查、`bash scripts/e2e.sh`、`bash scripts/e2e-party.sh` 与 `bash scripts/e2e-guild.sh`：通过。

### Known boundaries

- Issue #9 中的精灵之塔、魔物征讨计数、完整衣橱与图鉴仍需独立功能切片；进入世界重连提示和新手主线仍需真实客户端复现。
- 当前普通队伍仍为 5 人；现有协议没有 6 人队伍类型，不能直接映射 Issue 中的“6 人队伍”。
- 仓库不包含官方客户端素材、配置导出、密钥或运行数据库，真实客户端完整兼容性仍需单独验证。

## [0.0.2] - 2026-12-22

### 新增

- OnePiece/Rift 权威运行时：公共地图石柱、轮次 tracker、队伍 ready check、私有 Boss 房间、超时/团灭与持久化奖励。
- Ilmata/Guild Challenge 子集：公会管理、权威单场景战斗、Whale 跨场景迁移、鲸背战斗与 Melody 90% Harp/Lope。
- Bonus Time 野外计时、奖励池、怪物记录与快照。
- 生活职业切换、配方学习、锻造、生活称号与技能修正、活力药剂和魔法食物。
- 脚本化副本 seek、shelter、slide/shuffle、guides、cannon、飞船巡航与远程 AOI；目录内场景从 9/12 提升至 11/12。
- 首章 `101000 → 102016` 共 24 个任务的服务端链路，覆盖装备品质目标、材料提交、场景任务点与首次转职。

### 变更

- 数据库 Schema 从 v52 升级至 v58，启动时自动执行迁移；升级前请备份 `prontera.db`。
- 扩展加密协议 E2E，覆盖重启、崩溃恢复、Rift、Guild Challenge、脚本副本与更多角色/经济路径。
- 新增 ro3emu 服务端对比、客户端数据对比、内容缺口与脚本副本剩余清单。

### 修复

- 修正任务审计对退役根前置、客户端剧情对话、UI 追踪动作和目标形状的误判。
- 修正任务交付对已支持目标的完成判定，并补齐提交材料原子扣除。
- 修正脚本化 actors、路线、炮台协议、飞船 AOI 与步骤清理中的失败关闭和状态泄漏问题。

### 验证

- `cargo test --workspace`：1099 passed。
- `cargo test --workspace --release`：1099 passed。
- `cargo clippy --workspace --all-targets -- -D warnings`：零警告。
- `bash scripts/e2e.sh`：通过，记录 25 条 kill receipts。

### 已知边界

- 脚本副本 `1022001` 仍等待 companions，`1000301` 仍等待 ride/drive 与场景续接。
- Mock Battle 仍为可用性壳；Tower、Valhalla、Realm、Training 等完整玩法尚未实现。
- 仓库不包含官方客户端素材、配置导出、密钥或运行数据库，真实客户端完整兼容性仍需单独验证。
