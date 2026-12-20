# Parity update — 2026-12-21

## Life professions and base forging

This slice ports the authoritative base of upstream `LifeJobService` rather than pretending the gathering/title-skill layers already exist.

- Schema v55 adds `role_life_job(role_id, payload)` and preserves all v54 WildAFK/life rows during migration.
- `DBLifeJobInfo` is loaded before world publication, normalized with one row per authored profession, persisted with CAS, emitted as 5010 on login and replayed for asset category 59.
- 33501 switches one of two profession slots after the authored condition and certificate cost. Condition-zero/earned collections and free drops are unlocked from the staged profession state.
- 33506 validates profession, unlock condition and recipe membership, then commits the recipe and `_kUnlockCost` together.
- 33510 validates one recipe and replaces a session-local, single-use quote without mutating inventory, vigor or profession state. Scene leave and role detach clear the quote.
- 33504 accepts batches 1–1000, revalidates the quote, scene, profession, death/loading state and 30-minute expiry, rolls each output independently, and commits materials, currency 407, restriction 1004, daily vigor spending, profession EXP/levels, outputs, bag capacity and 106906 task progress in one transaction.
- 33513/33514 return both complete base vigor-cost maps through outbound-only 33515. Inbound 33515 is not routed.
- Award resolution now accepts the real export's empty `_kEXP: {}` object, matching upstream's empty numeric-list behavior.

Title selection, selected life-skill cost/speed/EXP/output modifiers, free-vigor procs, material refunds, zero-vigor recovery, gathering nodes/minigame and season-specific award selection remain separate slices. Base forging uses `_iVitalitycost` and default award groups only.

## Regression coverage

- Profession switch, learned-recipe enforcement, non-mutating quote, batch output, currency-407-first payment, restriction spending, profession level/EXP, 106906 progress and duplicate-start refusal.
- Both health-cost maps and asset-category 59 -> 5010 replay.
- Injected life-job CAS failure leaves live and durable inventory, currency, vigor and profession state unchanged.
- Schema v54 -> v55 migration preserves existing content; combined DB action rolls back every leg on a stale revision.

An independent audit found and fixed three defects before final validation: batch forging now rejects costs above the capped usable-vigor projection; profession EXP no longer advances the independent title level; and day reconciliation/task evaluation share one action-time reading so a 05:00 crossing cannot drop 106906 progress. A release-only parallel shop-fixture collision was also removed with an atomic test-root suffix.

## Validation

- `cargo test --workspace`: 967 passed, 0 failed.
- `cargo test --workspace --release`: 967 passed, 0 failed.
- `cargo clippy --workspace --all-targets -- -D warnings`: passed.
- `cargo fmt --all -- --check`: passed.
- `bash scripts/e2e.sh`: passed, including 33513/33515 life-cost probes and the existing Bonus Time/MVP checks.
- `git diff --check`: passed.
