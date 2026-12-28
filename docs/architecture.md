# Architecture

## Process and threads

One process, one database, one game loop.

```mermaid
flowchart LR
  Client["Patched RO3 client"] -->|"HTTP 5380"| HTTP["ro3-http<br/>axum"]
  Client -->|"Phonest 20000"| MICRO["ro3-micro<br/>MicroGate"]
  Client -->|"Phonest 33100"| GAME["ro3-world<br/>GameGate tasks"]
  HTTP --> DB[("SQLite WAL<br/>prontera.db (schema v70)")]
  MICRO --> DB
  GAME -->|"commands + oneshot"| LOOP["ro3-game-loop thread<br/>50 ms tick"]
  LOOP -->|"sync writes +<br/>AsyncCheckpointQueue"| DB
  MICRO --> CRYPTO["ro3-crypto<br/>RSA / RC4 / zlib"]
  GAME --> CRYPTO
```

| Thread / task | Owns |
| --- | --- |
| Tokio runtime | HTTP handlers, gate accept loops, per-connection readers/writers |
| `ro3-game-loop` (dedicated thread, current-thread runtime) | All world state (organized in 15 cohesive submodules and 5 `LoopState` sub-structs: `WorldCoreStores`, `LifecycleState`, `WorldTimers`, `DungeonRuntimeState`, `SceneCombatState`), virtual `Clock` abstraction, `SpatialGrid` AOI (`GRID_CELL_SIZE = 68.0`, `O(N log N)` `BinaryHeap` player-cap rebalancing, zero-copy `Bytes` broadcast envelopes), and `AsyncCheckpointQueue` scheduling |
| `ro3-db-writer` thread | The single SQLite writer connection and its group commit |
| DB read pools (4 gameplay + 2 panel) | `query_only` connections for HTTP/MicroGate reads |

Gameplay state is not behind a mutex. Gates submit a `Command` with a `oneshot::Sender`,
the loop handles it to completion, then answers. This serializes a connection's messages
and makes every state transition run on one thread, matching the original server's
single-threaded game loop.

Time-dependent logic inside `LoopState` routes through `ro3-world::clock::Clock`
(`SystemClock` in production, `ManualClock` in deterministic unit tests).

## A login, step by step

```mermaid
sequenceDiagram
  participant C as Client
  participant H as HTTP
  participant M as MicroGate
  participant G as GameGate
  participant L as Game loop
  participant D as SQLite

  C->>H: POST /sdk/login
  H->>D: login_or_register (PBKDF2)
  H->>D: issue "sdk" token (24 h)
  H-->>C: {code:0, data:{token}}
  C->>M: requestEncryptToken / confirmEncryptKey
  M-->>C: EncryptToken, ack (RC4+zlib from here)
  C->>M: MsRequest LoginService.verifySdk(Ticket)
  M->>D: resolve sdk token, issue "engine" sign
  M-->>C: Token = msgpack{Username,Expired,Sign}
  C->>M: MsRequest getRoleInfo
  M-->>C: RoleInfos
  C->>G: requestEncryptToken / confirmEncryptKey
  G-->>C: EncryptToken, ack
  C->>G: ConnectServer(NewConnection, Token)
  G->>D: resolve "engine" Sign
  G->>L: Attach {account, channel}
  G-->>C: ConnectServerResp(Connected)
  G-->>C: CreateChannelEntity ClientAccount
  G-->>C: RPC OnQueueFinishedNotify
  C->>G: EZAdaptorCS(1006 CreateRole) / (1007 SelectRole)
  G->>L: Message
  L->>D: insert role / touch login / load settings
  L-->>C: 1007 RoleAssets, ClientAvatar, OnGetAuth, 5061
  L-->>C: 70010 SwitchSceneLine(Login)
  C->>G: 30005 SceneLoaded
  L-->>C: 30005 resp, 31005 EntitySelf, 31053
  C->>G: 31082 Walk
  L->>D: position (throttled 5 s, and on leave)
```

## Session state machine

```mermaid
stateDiagram-v2
  [*] --> Connected: ConnectServer accepted
  Connected --> RoleScreen: SwitchToAccountCB + ConnectServer(SwitchToAccount)
  Connected --> InWorld: 1007 SelectRole
  InWorld --> RoleScreen: 1036 Logout / RPC SwitchToAccount
  RoleScreen --> InWorld: 1007 SelectRole
  InWorld --> [*]: disconnect (position saved)
```

| Stage | Admitted message ids |
| --- | --- |
| Connected / RoleScreen | 1 heartbeat, 1006 create, 1007 select, 1019 SDK info, 1036 logout |
| InWorld | everything except 1006/1007 (1006/1007 are refused again) |

Only one live session per account: a newer login closes the older connection and saves its
role before the new session is inserted.

## Persistence and commit-before-reply

`Db::write` posts a job to the writer thread. The writer batches queued jobs into one
transaction, runs each under a savepoint, commits, and only then resolves the jobs'
`oneshot`s. Consequences:

* a reply that depends on a write (role created, token issued, settings saved) cannot
  describe state a crash would lose;
* readers on other connections never see uncommitted rows;
* a failed job rolls back to its savepoint without discarding its neighbors.

`PRAGMA synchronous=FULL` and WAL are configured on the writer (currently **schema v70**).
Tokens carry a 24 h `expired_at` and are checked on every resolve. Bans are checked there too.

Periodic role position/state checkpoints use `ro3-world::persistence::AsyncCheckpointQueue`,
which keeps the 50 ms world tick loop non-blocking while still feeding the single
`ro3-db-writer` group commit: writes are ordered per role with in-place snapshot
coalescing, bounded at `MAX_INFLIGHT_CHECKPOINTS = 64` concurrent in-flight writes,
retried on transient failure, and explicitly drained across role switch, detach, final
cleanup, and graceful shutdown.

## Security boundaries

* **Untrusted input**: every protobuf is decoded with prost (bounded), every MessagePack
  document is depth-scanned (`MAX_DEPTH = 32`) before decoding, every frame is capped at
  1 MiB, and the settings blob is capped at 256 KiB after merging.
* **Credentials**: PBKDF2-SHA256, 100 000 iterations, random 16-byte salt, 32-byte hash,
  constant-time comparison. Login attempts are limited per source address.
* **Private files**: the data directory is owner-only (0700 on Unix); RSA keys, the SQLite
  database and its WAL/SHM/journal sidecars are 0600. Existing loose modes are repaired at
  startup. Windows uses a protected DACL for the current user, SYSTEM and Administrators.
* **Operator endpoints** (`/prontera/online`, `/prontera/metrics`, and loopback `POST /prontera/mail/system`) require loopback peer,
  no forwarded headers, and a constant-time match of `x-prontera-operator` against a
  configured token. With no token configured they are effectively absent. `/prontera/metrics`
  includes TCP, world message, slow-tick, async checkpoint observability counters,
  per-reason `walk_refused_*` counters, 36-bucket `world.tick_duration_ms` histogram,
  rate-limited `slow_tick_*` alert counters, and a top-level `alerts` summary (merged in
  PR #23, `67f1904`), plus 8 `ro3-world` abnormal-movement/gate-abuse counters
  (`walk_dropped_*`, `gate_*`), a top-level `http` object (`ro3_http::HttpMetricsSnapshot`,
  including `operator_denied` kept separate from `.world`/`.inbound`/`.outbound`), and a
  top-level `anticheat` summary (`gate_abuse_total` excludes the
  `gate_reconnect_rate_limited` subset to avoid double-counting; merged in PR #24,
  `b567b42`). `fix/p0-p1-e2e-observability` (in progress, pending CI verification)
  additively adds `skill_cast_cooldown_refused`, `ride_invalid_face_refused`, and
  `vehicle_out_of_range_refused` under `world`, exposes `anticheat.action_abuse_total`, and
  includes `ride_invalid_face_refused` in `anticheat.abnormal_movement_total`. See
  [OPERATIONS.md](OPERATIONS.md) for monitoring and backup/restore runbooks.
* **Client-authoritative fields are narrowed**: role sex is normalized to 1/2, career is
  always Novice, hair comes from the appearance slot, names are length-checked in the DB
  layer, and role ownership is re-checked at selection.
* **Stage admission** drops messages that do not belong to the session's stage instead of
  letting them reach a handler with the wrong assumptions.

## Configuration

`prontera.toml` (all sections optional):

| Section | Keys | Default |
| --- | --- | --- |
| `server` | `bind`, `public_host`, `http_port`, `micro_port`, `game_port`, `data_dir`, `game_data_dir`, `drain_timeout_seconds` | `0.0.0.0`, `127.0.0.1`, 5380/20000/33100, `data`, `data_dir`, 120 |
| `cluster` | `id`, `name`, `area`, `area_name`, `big_area`, `utc_offset_seconds`, `tz` | 1, `Prontera`, 1, `Prontera`, 168, +8h, `Asia/Shanghai` |
| `accounts` | `allow_registration`, `max_roles`, `operator_token`, `login_attempts_per_minute` | true, 6, none, 20 |
| `world` | `reconnect_grace_seconds`, `tick_ms`, `position_save_seconds`, `walk_check`, `guild_founding`, `guild_blocked_words` | 60, 50, 5, `"enforce"`, `"instant"`, `[]` |
| `localization` | `locale`, `dir` | `"zh-CN"`, `"localization"` |

`data_dir` holds `prontera.db`, `gate_rsa_private.pem` and `gate_rsa_public.pem`.
The public key is served at `/prontera/gate-key.pem`; the patched client pins the private
half on the server side only.

`ro3-server` validates startup configuration bounds and invariants (non-blank
`public_host`, non-empty `data_dir`, non-zero pairwise-distinct ports, UTC offset ±14h,
`max_roles` `1..=100`, `login_attempts_per_minute` `1..=10_000`,
`position_save_seconds` `1..=3600`, `reconnect_grace_seconds` `0..=3600`, warning on
unrecognized `walk_check`/`guild_founding` fallbacks) and logs a secret-free startup summary
(never logging `operator_token`; merged in PR #23, `67f1904`).

## Why this shape

* Keeping a single game loop and a single SQLite writer makes behavior auditable and avoids lock-order bugs.
* Rust removes whole classes of defects (use-after-free in
  session handoff, unvalidated casts, accidentally shared static state).
* The protocol crates are generated from the client's own `.proto` files, so field names
  and ids are evidence-based rather than hand-copied.
