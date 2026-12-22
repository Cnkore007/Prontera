# Prontera / ro3emu parity update — 2026-12-20

后续生活职业、Rift、Mock Battle 与 Guild Challenge 进展见 [PARITY_UPDATE_2026-12-21.md](PARITY_UPDATE_2026-12-21.md)；当前汇总见 [PROJECT_STATUS.md](PROJECT_STATUS.md)。

## Baselines

- Prontera: `0e610318292451252574177dc9e7d8cf85e4c743`
- Rust reference (`Cnkore007/ro3emu-rs`): `8a387c9da158e7b1b4d9035f9c6394bebf10a4be`
- Upstream C# (`aethai/ro3emu-server`): `b2b6fba7`

## Comparison result

The Rust reference has no production function that is absent from Prontera after accounting for renames and the instance-scoped territory-capacity refactor. Prontera additionally has 114 production/test functions and 53 tests that the reference does not have, mostly from the adversarial hardening pass.

The upstream C# repository has 207 commits since the Rust parity audit baseline. This slice ports four small, independently verifiable upstream fixes rather than importing large new content systems without their client data and E2E coverage.

## Ported fixes

1. **31400 unequip capacity** — upstream `54c2bc10`. Refuse with `BagFull` before changing the item, saved equipment plan, or persisted bag when the destination tab is full. The audit also extended the guard to replacement-gear equips that grow a bag tab.
2. **Linked portal landing** — upstream `4bdb988a`. Keep a walkable grounded portal arrival; otherwise use the height-bounded nearby walkable cell without crossing floors.
3. **Card-granted skill slots** — upstream `0139c6f0`. Derive `SpecialEffectConfig` Skill(3) grants from active sockets, preserve manual/auto slots through login reconciliation, refresh on gear/card/job changes, and revoke cast admission when the granting card is no longer active. Derived grants are not persisted as learned allocations.
4. **Timed cooked-food stats** — upstream `00f68afd`. Validate the hidden child row and draw one inclusive stat roll for the visible buff's lifetime. Prontera's existing in-memory-only buff lifetime is unchanged; no offline-buff schema was added.

## Audit follow-up

The audit fixed five issues found in the first implementation:

- Replace/unload validation now uses the reconciled visible bar after a card grant is revoked.
- Job transforms reconcile and resync career-dependent skill data.
- Portal fallback cannot jump to another navigation floor.
- Replacement-gear equips cannot grow a bag tab beyond capacity.
- Card effect references accept trimmed integer strings as well as JSON integers.

A pre-existing timing-sensitive checkpoint retry test was also made deterministic under parallel test scheduling.

## Content-system slice — 2026-12-21

The independent client installation at `/Users/kimmy/Documents/ro3/Morroc/vendor/Ragnarok3` was decoded read-only with the existing Morroc Lua decoder and an isolated, audited upstream config exporter. The resulting temporary export contains 518 config tables, 381 scene-editor documents, 2,222 skill files and 172 navigation grids. Five navigation names are absent from the client VFS itself. See [CLIENT_DATA_PARITY_2026-12-21.md](CLIENT_DATA_PARITY_2026-12-21.md) for paths, row evidence and audit results.

Ported in this slice:

1. **Moonlight Flower hide-and-seek (`3120802`)** — exact upstream opening/countdown/lookup timing, all-loaded-member hiding-place checks, searched-radius exclusion, found/reset, two-round victory and one-time settlement. Hiding points no longer complete the step early, and stale timers stop after generation changes or cleanup.
2. **MVP shared reward banks** — client protobuf fields `join_remain`, `team_remain`, `first_remain`, `last_remain`, `mvp_bank_initialized`; Schema v53 nullable bank columns; `43011` query with commit-before-reply; missed-day refill up to the client's `70/42` caps; killing-blow spend updates the bank and daily counter in the existing kill transaction.
3. **Weekly day-counter reissue** — daily rollover now reissues only weekly activity quests backed by `106901`/`106906`/`104011` day-counter targets while preserving the week's completion count; weekly rollover still resets both.
4. **Bonus Time field runtime** — Schema v54 persists the upstream AFK JSON wrapper with CAS; 5035 login sync, 05:00 refill/cap, fractional 10-second kill-monitor accounting, field/ordinary/MVP qualification, environment-1 drops, 434xx panel messages, kill/drop/snapshot history and `106901` committed-second progress are ported. Offline rewards and AFK dungeon start remain explicit refusals.
5. **Vigor state foundation** — restriction 1004/1005 and the daily runtime persist together, 5018 projects the currency-407-aware usable balance/cap, and `106906` reads committed daily spending. Base forging landed separately in [PARITY_UPDATE_2026-12-21.md](PARITY_UPDATE_2026-12-21.md); gathering and title-skill modifiers remain open.

Full life-job gathering/title skills, the playable Mock Battle arena, Ilmata, player market/auction and siege ladder/rampart systems remain separate content slices.

The follow-up seek audit found and fixed three lifecycle defects before validation: later scene-loaded frames no longer restarted the active seek or began its countdown before all members loaded; dead and reconnect-pending members remain lookup participants; terminal actor destruction now preserves retired-UID tombstones and does not restore stale actor/mechanics snapshots over cleanup or the next step.

A second independent Bonus Time audit found and fixed eight remaining issues: routine reconciliation again publishes increments; pending daily awards actively settle before rollover; ordinary `106901` quests read lifetime `SumHighMultiplierTime` while daily tracking reads today's counter; successful reset immediately reissues eligible tracking quests; daily tracking acceptance enforces the row's weekly `_iCount`; failed detach/leave cleanup is retried; party-AFK remainders are discarded on leave; and scene transitions/death capture an exact cutoff so loading or post-death time is never charged. Regression tests cover lifetime objectives, active award settlement, same-rollover reissue, weekly caps, transition accounting and remainder cleanup. The vigor foundation audit also corrected restriction 1005's missing limit and the recovery timestamp units; scene-data test roots now use an atomic uniqueness suffix after an observed parallel-fixture failure.

A third independent audit found and fixed five more defects: pending-award checks now compare game-day indices rather than Unix seconds and login loads the task book before rollover; the final pre-05:00 second is credited and settled before the old day resets; periodic damage and already-suspended transitions clear stale kill-monitor anchors; failed task-progress writes remain retryable and party remainders roll back on failure; and kill monitors use kill time rather than reward-commit time. Rollover also no longer charges the freshly restored bank in the same reconcile. Regression tests cover login-time held awards, the boundary second, CAS retry, stale anchors and staged kill timestamps.

## Validation

- `cargo test --workspace`: 961 passed, 0 failed.
- `cargo test --workspace --release`: 961 passed, 0 failed.
- `cargo clippy --workspace --all-targets -- -D warnings`: passed.
- `cargo fmt --all -- --check`: passed.
- `bash scripts/e2e.sh`: passed, including MVP `43011` bank queries, Bonus Time `43401` probes, interval restart and crash restart.
- `git diff --check`: passed.
