# Operations Runbook

Concise operational guide for running, monitoring, backing up, restoring, and releasing `prontera-server`.

> Never commit `prontera.toml`, `prontera.db` (or `-wal`/`-shm`), RSA keys (`gate_rsa_*.pem`), or operator tokens.

## 1. Startup Validation Checklist

Before starting `prontera-server --config prontera.toml`, verify:

- **Config invariants enforced by `validate_config` (startup fails fast on violation)**:
  - `server.public_host` is not blank/whitespace-only.
  - `server.data_dir` is not empty.
  - `server.http_port`, `server.micro_port`, and `server.game_port` are in `1..=65535` and pairwise distinct.
  - `server.drain_timeout_seconds` is in `1..=3600`.
  - `cluster.utc_offset_seconds` is in `-50400..=50400` (`-14h..=+14h`).
  - `accounts.max_roles` is in `1..=100`.
  - `accounts.login_attempts_per_minute` is in `1..=10000`.
  - `world.tick_ms` is in `1..=1000`.
  - `world.position_save_seconds` is in `1..=3600`.
  - `world.reconnect_grace_seconds` is in `0..=3600` (`0` explicitly disables reconnect grace).
- **Fallback warnings (`config_warnings`)**:
  - Unrecognized `world.walk_check` logs a `WARN` and falls back to `"log"` (expected `"enforce"`, `"log"`, or `"off"`).
  - Unrecognized `world.guild_founding` logs a `WARN` and falls back to `"instant"` (expected `"instant"` or `"responders"`).
- **Secret-free startup summary**:
  - Confirm the `configuration validated` `INFO` log line prints expected ports, `data_dir`, `tick_ms`, `walk_check`, `guild_founding`, and `operator_token_configured=true|false`. It never logs the value of `operator_token`.
- **Private file permissions**:
  - On Unix, `data_dir` is repaired to `0700`; `prontera.db` (and sidecars) and `gate_rsa_*.pem` are repaired to `0600`. On Windows, protected DACLs restrict access to the current user, SYSTEM, and Administrators.

## 2. Monitoring `/prontera/metrics`

`/prontera/metrics` requires a loopback peer, no forwarded headers, and a matching `x-prontera-operator` header against `accounts.operator_token`.

```bash
curl -fsS -H "x-prontera-operator: $OPERATOR_TOKEN" \
  "http://127.0.0.1:${HTTP_PORT:-5380}/prontera/metrics" | jq .
```

### Key Sections to Watch

| Section | Fields / What to Watch | Action |
| --- | --- | --- |
| `alerts` | `slow_tick_streak`, `slow_tick_alert_active` (`streak >= 5`), `slow_tick_alerts_total`, `checkpoint_failures_present` (`checkpoint_async_failed > 0`) | Investigate sustained slow ticks or any checkpoint failure immediately. |
| `world.tick_duration_ms` | 36-bucket `HistogramSnapshot` (`count`, `min`, `max`, `sum`, `p50`, `p99`, `buckets`) | Track p50/p99 drift relative to `world.tick_ms` (default 50 ms). |
| `world.checkpoint_async_*` | `checkpoint_async_submitted`, `checkpoint_async_coalesced`, `checkpoint_async_completed`, `checkpoint_async_failed`, `checkpoint_in_flight` (bounded at 64) | Rising `failed` or sustained saturation at 64 indicates SQLite writer pressure or I/O stall. |
| `database` | `jobs_total`, `groups_total`, `group_jobs_max`, `failures_total`, `last_group_us` | Alert on `failures_total > 0` or sudden spikes in `last_group_us`. |
| `anticheat` | `abnormal_movement_total`, `gate_abuse_total` (excludes `gate_reconnect_rate_limited` subset to avoid double-counting), `http_abuse_total`, `walk_refused_total`, `walk_refused_log_only` (on `fix/p0-p1-e2e-observability`, pending CI verification: adds `action_abuse_total` for `skill_cast_cooldown_refused + vehicle_out_of_range_refused` and adds `ride_invalid_face_refused` to `abnormal_movement_total`) | Investigate sharp spikes; drill down into `world.walk_refused_*`, `world.walk_dropped_*`, `world.gate_*`, and `http.*`. |
| `http` | `login_rate_limited`, `login_refused`, `gift_rate_limited_ip`, `gift_rate_limited_account`, `gift_auth_refused`, `gift_role_mismatch`, `gift_invalid_code`, `operator_denied` | `operator_denied` is isolated here so unauthorized probes do not perturb `.world`, `.inbound`, or `.outbound`. |

For quick liveness checks without a token, use `GET /prontera/status` (returns online player count).

## 3. SQLite WAL Backup and Restore

Current database schema is **v70** (`PRAGMA synchronous=FULL`, WAL mode).

- Upgrading from `v0.0.4` to `v0.0.5+` keeps **schema v70** (no migration required).
- Upgrading from `v0.0.3` (schema v58) triggers automatic migration on startup; take a verified backup first.

### Online Backup (Zero Downtime)

Use SQLite's online backup API rather than copying `prontera.db` alone (which misses uncommitted WAL frames):

```bash
BACKUP_DIR="/path/to/secure-backups/$(date -u +%Y%m%dT%H%M%SZ)"
mkdir -p "$BACKUP_DIR" && chmod 700 "$BACKUP_DIR"

sqlite3 "$DATA_DIR/prontera.db" ".backup '$BACKUP_DIR/prontera.db'"
chmod 600 "$BACKUP_DIR/prontera.db"
sqlite3 "$BACKUP_DIR/prontera.db" "PRAGMA integrity_check;"
```

Back up `prontera.toml`, `gate_rsa_private.pem`, and `gate_rsa_public.pem` securely outside git in a separate secret/config backup with restricted permissions (`0600`).

### Cold Backup (Clean Stop)

1. Send `SIGINT` or `SIGTERM` to `prontera-server` and wait for graceful drain and shutdown (up to `drain_timeout_seconds` + 5 s flush deadline).
2. Copy `prontera.db` (and any existing `-wal`/`-shm` sidecars if present) plus `gate_rsa_*.pem` and `prontera.toml` to a `0700` backup directory.
3. Verify the copied DB with `sqlite3 "$BACKUP_DIR/prontera.db" "PRAGMA integrity_check;"`.

### Restore Procedure

1. Stop `prontera-server` completely and verify no process holds `data_dir`.
2. Preserve the current `prontera.db`, `prontera.db-wal`, and `prontera.db-shm` in a quarantine folder for rollback.
3. Copy the verified backup `prontera.db` into `$DATA_DIR/prontera.db` (ensure no stale `-wal`/`-shm` files from the replaced DB remain in `$DATA_DIR`).
4. Restore permissions (`chmod 700 "$DATA_DIR"`, `chmod 600 "$DATA_DIR/prontera.db"`).
5. Run `sqlite3 "$DATA_DIR/prontera.db" "PRAGMA integrity_check;"` (must return `ok`).
6. Start `prontera-server --config prontera.toml`, verify the `configuration validated` log line, and check `/prontera/status` and `/prontera/metrics` (`database.failures_total == 0`, `alerts.checkpoint_failures_present == false`).

## 4. Release `v*` Checklist

Releases are built and published by `.github/workflows/release.yml`:

1. Ensure the target commit is on `main` and its push CI run succeeded across **all 5 required checks**:
   - `Lint & Audit`
   - `MSRV 1.89 Check`
   - `test`
   - `Check (macos)` (runs on `macos-15-intel`; `release.yml` also accepts legacy `Check (macos-15)`)
   - `Check (windows-latest)`
   (`release.yml` automatically reuses that `main` CI run only when the exact SHA matches and all 5 checks passed; otherwise it runs full release verification before building.)
2. Verify `Cargo.toml` workspace version, `CHANGELOG.md`, and `docs/PROJECT_STATUS.md` are aligned, and note any schema version changes.
3. Tag and push `vX.Y.Z` (prerelease tags containing `-` are automatically marked as prerelease).
4. Confirm all 3 platform archives build and upload:
   - `prontera-vX.Y.Z-linux-x86_64.zip` (built on **Ubuntu 24.04**, glibc 2.39 compatible)
   - `prontera-vX.Y.Z-macos-aarch64.zip` (built on `macos-15`)
   - `prontera-vX.Y.Z-windows-x86_64.zip` (built on `windows-latest`)
5. Verify release checksums before deploying:

```bash
sha256sum -c SHA256SUMS.txt
# On macOS:
shasum -a 256 -c SHA256SUMS.txt
```

6. Keep only `main` on remote after releases/PR merges.
