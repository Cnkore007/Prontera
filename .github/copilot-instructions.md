# Prontera Copilot Instructions

Read `AGENTS.md` first. These instructions add Copilot-specific context and do not override repository security rules.

## Build and test

- Rust workspace, minimum supported Rust version: 1.89.
- Format: `cargo fmt --all -- --check`
- Lint: `cargo clippy --workspace --all-targets --locked -- -D warnings`
- Test: `cargo test --workspace --locked`
- Dependency audit: `cargo audit`
- E2E: build `prontera-server` and `prontera-bot`, then run the relevant `scripts/e2e*.sh`.

## Review priorities

- World-loop determinism, blocking work, and unbounded queues.
- Database migration safety, transaction boundaries, and commit-before-reply behavior.
- Protocol compatibility, protobuf coverage, and bot/E2E evidence.
- Authentication, operator endpoints, secret handling, and private-file permissions.
- Documentation claims must match code and tests; do not imply full real-client compatibility without evidence.

## Change boundaries

- Work on a feature branch and open a PR.
- Do not modify `main` directly.
- Do not create tags, releases, deployments, or security-setting changes without explicit maintainer approval.
- Do not add official client assets, exported data, runtime databases, local configuration, or credentials.
