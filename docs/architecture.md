# Architecture

## Process and threads

One process, one database, one game loop.

```mermaid
flowchart LR
  Client["Patched RO3 client"] -->|"HTTP 5380"| HTTP["ro3-http<br/>axum"]
  Client -->|"Phonest 20000"| MICRO["ro3-micro<br/>MicroGate"]
  Client -->|"Phonest 33100"| GAME["ro3-world<br/>GameGate tasks"]
  HTTP --> DB[("SQLite WAL<br/>prontera.db")]
  MICRO --> DB
  GAME -->|"commands + oneshot"| LOOP["ro3-game-loop thread<br/>50 ms tick"]
  LOOP --> DB
  MICRO --> CRYPTO["ro3-crypto<br/>RSA / RC4 / zlib"]
  GAME --> CRYPTO
```

| Thread / task | Owns |
| --- | --- |
| Tokio runtime | HTTP handlers, gate accept loops, per-connection readers/writers |
| `ro3-game-loop` (dedicated thread, current-thread runtime) | All world state: sessions, roles in world, scene-loading flags, settings caches |
| `ro3-db-writer` thread | The single SQLite writer connection and its group commit |
| DB read pools (4 gameplay + 2 panel) | `query_only` connections for HTTP/MicroGate reads |

Gameplay state is not behind a mutex. Gates submit a `Command` with a `oneshot::Sender`,
the loop handles it to completion, then answers. This serializes a connection's messages
and makes every state transition run on one thread, matching the original server's
single-threaded game loop.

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

`PRAGMA synchronous=FULL` and WAL are configured on the writer. Tokens carry a 24 h
`expired_at` and are checked on every resolve. Bans are checked there too.

## Security boundaries

* **Untrusted input**: every protobuf is decoded with prost (bounded), every MessagePack
  document is depth-scanned (`MAX_DEPTH = 32`) before decoding, every frame is capped at
  1 MiB, and the settings blob is capped at 256 KiB after merging.
* **Credentials**: PBKDF2-SHA256, 100 000 iterations, random 16-byte salt, 32-byte hash,
  constant-time comparison. Login attempts are limited per source address.
* **Private files**: the data directory is owner-only (0700 on Unix); RSA keys, the SQLite
  database and its WAL/SHM/journal sidecars are 0600. Existing loose modes are repaired at
  startup. Windows uses a protected DACL for the current user, SYSTEM and Administrators.
* **Operator endpoints** (`/prontera/online`, `/prontera/metrics`) require loopback peer,
  no forwarded headers, and a constant-time match of `x-prontera-operator` against a
  configured token. With no token configured they are effectively absent.
* **Client-authoritative fields are narrowed**: role sex is normalized to 1/2, career is
  always Novice, hair comes from the appearance slot, names are length-checked in the DB
  layer, and role ownership is re-checked at selection.
* **Stage admission** drops messages that do not belong to the session's stage instead of
  letting them reach a handler with the wrong assumptions.

## Configuration

`prontera.toml` (all sections optional):

| Section | Keys | Default |
| --- | --- | --- |
| `server` | `bind`, `public_host`, `http_port`, `micro_port`, `game_port`, `data_dir` | `0.0.0.0`, `127.0.0.1`, 5380/20000/33100, `data` |
| `cluster` | `id`, `name`, `area`, `area_name`, `big_area`, `utc_offset_seconds`, `tz` | 1, `Prontera`, 1, `Prontera`, 168, +8h, `Asia/Shanghai` |
| `accounts` | `allow_registration`, `max_roles`, `operator_token`, `login_attempts_per_minute` | true, 6, none, 20 |
| `world` | `tick_ms`, `position_save_seconds` | 50, 5 |

`data_dir` holds `prontera.db`, `gate_rsa_private.pem` and `gate_rsa_public.pem`.
The public key is served at `/prontera/gate-key.pem`; the patched client pins the private
half on the server side only.

## Why this shape

* Keeping a single game loop and a single SQLite writer makes behavior auditable and avoids lock-order bugs.
* Rust removes whole classes of defects (use-after-free in
  session handoff, unvalidated casts, accidentally shared static state).
* The protocol crates are generated from the client's own `.proto` files, so field names
  and ids are evidence-based rather than hand-copied.
