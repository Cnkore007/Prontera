# Wire protocol

Protocol formats and message contracts implemented by Prontera, grounded in the
client's exported `.proto` definitions; guesses are marked explicitly where applicable.

## Phonest framing

All TCP listeners use the same frame:

```text
int32 little-endian length (excludes the 4 bytes)
uint16 little-endian rpc index
protobuf body (length - 2 bytes)
```

A frame is at most 1 MiB. Lengths below 2 or above the cap close the connection.
Handshake frames are plaintext; every byte after the handshake is deflated with a
persistent zlib stream (`Z_SYNC_FLUSH` per batch) and RC4-encrypted with the same
20-byte key in both directions (standard RC4, no drop, no skip).

## Handshake (MicroGate and GameGate)

| Direction | Index | Message |
| --- | --- | --- |
| C→S | 1 | `requestEncryptToken` (empty) |
| S→C | 10 | `EncryptToken { token: i64 }` |
| C→S | 2 | `confirmEncryptKey(EncryptKeyString)` |
| S→C | 11 | `confirmEncryptKey` ack (`Void`) — the first encrypted outbound frame |

`EncryptKeyString.keyString` is RSA-OAEP(SHA-1) over
`EncryptKey { headPadding: bytes, key: bytes(20), token: i64, tailPadding: bytes }`,
encrypted with the server's `gate_rsa_private.pem` public half. The token must equal the
one just issued. From the confirm onward the inbound direction is decrypted after the
confirm frame; bytes already buffered are replayed through the converter.

## HTTP

| Method | Path | Response |
| --- | --- | --- |
| POST | `/sdk/login` | form `identity` + `credential`; HTTP 200 JSON `{"code":0,"data":{"token":"…"}}`, `{"code":401}` for a bad credential, `{"code":500}` on a server fault, HTTP 429 when rate-limited |
| GET | `/serverlist/v2/{big_area}/serverlist.json` | `text/plain`, body `RO3_RECOVERY_JSON:` + compact JSON (below) |
| GET | `/prontera/gate-key.pem` | PKCS#1 public key (PEM) |
| GET | `/prontera/status` | `{"code":0,"online":n}` |
| GET | `/prontera/online`, `/prontera/metrics` | operator only: loopback, no forwarded headers, `x-prontera-operator` matches |

Server list shape:

```json
{"code":0,"data":{
  "big_area":168,
  "gate_address":["host:20000"],
  "ms_gate":["host:20000"],
  "clusters":[{"cluster_id":"1","name":"…","state":1,
               "game_gate":["host:33100"],
               "ext":"{\"playbook_id\":0,\"season\":1,…}"}]}}
```

`ext` is a JSON **string** inside the JSON document, as the client expects.

## MicroGate services

Transport index 33 carries `MsRequest{rid, service, method, params}` where `params` is a
MessagePack document. The reply uses index 34 `MsResponse{rid, params}`. Only
`LoginService.verifySdk` and `PhonestGate.bind` are admitted before sign-in.

| Service | Method | Params | Reply |
| --- | --- | --- | --- |
| LoginService | verifySdk | `{Ticket: string}` | `{Ret: [true, ""], Token: bin(msgpack{Username,Expired,Sign}), Expired: int}` |
| LoginService | getRoleInfo | `{}` | `{Ret, RoleInfos: [{area, baseInfo: bin(RoleBaseInfo), appearances: bin(DbWardRobeInfo)}]}` |
| ClusterRecommendService | getRecommendCluster | `{}` | `{Ret, Cluster: int}` |
| PlatformProxyService | sensitiveCheck | `{}` | `{Ret, Detected: bool}` |
| PhonestGate | bind | `{Id: string, Auth: bin(16)}` | `Ret`; verifies the current GameGate-issued credential |
| PhonestGate | unbind | `{}` | `Ret` |
| PhonestGate | refreshAuth | `{Id: string, OldAuth: bin(16)}` | `Ret`; rotates a valid credential and returns base64 `Secret` |

`Sign` is an opaque 16-byte hex value stored for 24 h and bound to the account. Fresh
GameGate login accepts this account token; same-role reconnect instead uses the
memory-only mailbox auth described below.

GameGate `OnGetAuth` issues a separate, memory-only 16-byte binary credential for
`PhonestGate.bind`. Reconnect auth and gate-bind auth are distinct secrets; neither is
logged or persisted. Rotation and revocation update the same MicroGate registry used by
`bind` and `refreshAuth`.

## GameGate frame indices

| Direction | Index | Meaning |
| --- | --- | --- |
| C→S | 1 / 2 | handshake |
| C→S | 3 | `ConnectServerReq` |
| C→S | 4 | `EntityMessage` (`EntityMessageIn`) |
| C→S | 5 | channel message — ignored |
| S→C | 10 / 11 | handshake |
| S→C | 1 | `ConnectServerResp` |
| S→C | 2 | `EntityMessage` (`EntityMessageOut`) |
| S→C | 4 | `ChannelEntityInfo` (`CreateChannelEntity`) |
| S→C | 5 | `DisconnectClient` |

## Same-role reconnect

This is the bounded settled-scene slice only. A role keeps its original fresh-login
session id, authoritative state, scene membership and owner while its transport is
absent. The accepted connection id and transport generation are provisional admission
identities, never world/scene/reward keys. Scene-loading and handoff states fail closed.

`ConnectServerReq{ReConnection}` carries msgpack `entityInfo` (mailbox) and msgpack
`auth`. Mailbox accepts an array beginning with the entity id or a map with `Id`/integer
key `0`; auth accepts 32-character hex or raw 16-byte binary. Parsing is depth-limited and
auth comparison checks all 16 bytes without early exit. The existing nested msgpack
`ReconnectInfo{Auth, Mailbox}` shape is unchanged. Ticket secrets and gate-auth registry
secrets share `ro3-micro`'s constant-time comparison and random-generation helpers.
Reconnect rechecks the stable session account in `AccountStore`. A confirmed ban refuses
the new transport and immediately revokes/final-cleans the retained role; a transient
ban-check error refuses this attempt but preserves grace and the ticket for retry.
Both authenticated refusal paths are recorded once in the entity bucket.

The success enqueue order is gate `1 Reconnected -> 4 ClientAvatar(channel 2, rotated
auth, same mailbox) -> 2 OnGetAuth(entityId,true,true,raw binary gate auth)`. After
`OnClientReadyInternal(true,true,true)` or the three-second fallback **(inferred)**, the
game order is `1011 -> 31005 -> 31053 -> [one self-only 31104 view-sync, possibly empty] -> 31037`.
Party members additionally receive 42048 after 31053; an unchanged team id needs no
redundant 31049 because 31005 already carries it.
The 31037 reconnect baseline explicitly sets `AoIViewChangeData.b_reset = true` to clear
entities that left during grace and is
built from current peers (excluding loading peers), monsters and NPCs; it is sent even when
empty. Initial ready is `(true,false,false)`; reconnect ready is
`(true,true,true)`. `(false,true,true)` refuses reconnect with reason 16 and final cleanup.
After 31037, the server sends current authoritative snapshots: 5009 items, 5007 equipment,
5026 card plans, 5066 role/EXP (exactly once), 5056 functions, 5067 stats and 31502 current
power. This is not the full login sequence: role-select assets, scene-load, spawn setup,
login hooks and peer enter/leave packets are not injected. Only the dedicated reconnect
31037 sets `b_reset = true`; normal scene AOI enter/leave packets retain their existing
default `b_reset = false`.

Authoritative increments emitted while the transport is absent or resync is pending are
held in a bounded per-session queue (256 packets / 1 MiB, oldest evicted; full snapshots
coalesced). After the current snapshots, only deferred 31322 reward notices and 30112 revive
info remain and flush in order; stale deferred snapshots cannot overwrite current state.
AOI, combat and presentation deltas superseded by the baseline are not replayed. A dead role
receives exactly one 30112 after the baseline, using its deferred packet when present or
generating it at resync otherwise.
Logout, detach, ticket revocation and role reselection
clear pending suppression and deferred state.

Ordinary gameplay output is suppressed for the reconnecting session from the accepted
swap until the resync turn starts; handshake frames 1/4/2 are unaffected. The resync then
emits its baseline without world-loop interleaving. Self and peer snapshots carry the
authoritative dead state in both entity state and player life status.
During pending resync, ordinary gameplay requests are refused before dispatch or mutation,
increment the refusal metric, and receive no direct reply (the existing stage-refusal
semantics); their state changes are not silently consumed. Only heartbeat, logout,
pre-switch-role, client-enter-main-UI, save-setting, scene-loaded and API errors are
admitted. Direct control replies also bypass pending suppression. Accepted reconnect keeps
the gate's stable account binding, so same-socket `SwitchToAccount` can return to the
account stage and reconnect with `ConnectServerReq{SwitchToAccount}`.

Grace defaults to 60 seconds and zero disables it. The five-refusals/ten-seconds per IP
and entity limiter, one-second refused close, ready fallback and pending-player-cast
cancellation are **(inferred)** policies. A valid swap retires the old transport with a
flushed reason-10 frame and wakes its reader; stale messages and close callbacks are
no-ops. `(false,true,true)` ready closes with reason 16 and performs final cleanup
without grace. `ChannelHandle::send` is best-effort enqueue, not delivery acknowledgement.
Only authenticated tickets participate in entity refusal buckets; their admission is not
blocked by an unrelated full IP bucket. Bad-auth, unknown and malformed attempts retain
IP-only accounting. A successful reconnect records no refusal,
and a delayed refused close is ignored if its channel has become the live binding.
At 4096 buckets the limiter evicts an existing bucket rather than refusing every new key.
An attempt reserves capacity for all of its keys before recording, so its IP and entity
keys both survive at capacity.
Closed channels are rejected before gate/world attach or reattach can create or reset a
session, and no success frame is attempted for them.
After a successful attach, the accepted channel is registered for disconnect cleanup
before any success reply, so closing immediately after `Connected` cannot leak a session.
When the reader closes, the writer gets a two-second drain timeout; a stalled writer is
then aborted and awaited before the disconnect callback and active-connection decrement.

1037/cross-role handover, ownership leases, cross-cluster/restart recovery, handoff replay,
full MicroSessions and PlayerAsset remain unimplemented. Rust raw-wire tests are not
real-client verification; real-client ready timing and Lua rendering remain unverified.

`ConnectServerReq.type`: `NewConnection = 0`, `ReConnection = 1`, `BindSoul = 2`,
`BindAvatar = 3`, `BindAccount = 4`, `ReBindSoul = 5`, `SwitchToAccount = 6`.
`ConnectServerResp.type`: `Busy = 0`, `Connected = 1`, `ConnectRefused = 2`,
`Reconnected = 3`, `ReconnectRefused = 4`, `Forbidden = 5`, `MaxConnections = 6`,
`SwitchToAccount = 7`, `ClusterShutdown = 8`.

Accepted connect requires the encryption handshake to be complete. For
`NewConnection`/`SwitchToAccount` the `token` bytes are a MessagePack map; the server
reads `Sign` and resolves it to an account. `SwitchToAccount` must resolve to the account
already bound to the connection.

On success the server sends, in order:

1. `ConnectServerResp` with `Connected` (or `SwitchToAccount`);
2. `CreateChannelEntity` `{type: "ClientAccount", entityId: "acc-<account>-<n>", channelId: 1, channelMode: 0}`;
3. RPC `OnQueueFinishedNotify` (empty args) — **this** is what moves Lua to the role screen.

## Entity messages

`EntityMessage.methodName` absent → raw game message: `parameters` is
`uint32 LE msg_id ‖ protobuf body`.

`methodName == "EZAdaptorCS"` → `parameters` is two concatenated MessagePack values:
`uint msgId`, then `bin body` (no array header). Used in the account stage.

Other named RPCs are housekeeping; this server handles `SwitchToAccount` (replies
`SwitchToAccountCB` and returns to the role screen). The documented same-socket flow
`SwitchToAccount` is accepted directly or through the documented same-socket
`SwitchToAccount` RPC followed by `ConnectServerReq{SwitchToAccount}`; a fresh
`NewConnection` on an already attached socket is refused with `Busy`. Reattach resets a
role-detached session to the account stage but never displaces an in-world role.
`OnClientReadyInternal` is handled with the initial/reconnect/false-ready tuples described
above; the three-second fallback policy and ready timing are **(inferred)**.

## Message ids implemented

| Id | Name | Direction |
| --- | --- | --- |
| 1 | Heartbeat / `Pong` | both |
| 1006 | `AccountLoginCreateRoleReq/Resp` | C→S / S→C |
| 1007 | `AccountLoginSelectRoleReq/Resp` | C→S / S→C |
| 1019 | upload client SDK info | C→S (no-op) |
| 1036 | logout | C→S / S→C |
| 1037 | pre-switch role | C→S / S→C |
| 1038 | client entered main UI | C→S / S→C |
| 5007 | `DBEquipInfoIncrement` (worn items and the plan's grids; full sync) | S→C |
| 5009 | `DBItemsInfoIncrement` (bag packs, items and sort order; full sync) | S→C |
| 5026 | `DBStorageHoleInfoIncrement` (saved card plans, current plan and plan power; full sync) | S→C |
| 5061 | `DBSettingInfoIncrement` auto sync | S→C |
| 5066 | `RoleBaseInfoIncrement` (level, EXP, job level; full sync) | S→C |
| 5067 | `BaseAttrInfoIncrement` (stat plans; full sync) | S→C |
| 30005 | `SceneLoadedReq/Resp` | C→S / S→C |
| 30112 | `SyncClientPlayerReviveInfoNtf` | S→C |
| 31005 | `EntitySelf` | S→C |
| 31008 | `OnePropertyChange` | S→C |
| 31013 | `EntityReliveReq/Ack` | C→S / S→C |
| 31014 | `EntityFaceToAll` | S→C |
| 31024 | `PlayerLifeStatusNotify` | S→C |
| 31037 | `AoIViewChangeData` | S→C |
| 31048 | `AoiAttrChange` | S→C |
| 31049 | `EntityBase` (base change) | S→C |
| 31053 | `SelfInfoEndFrameNotify` | S→C |
| 31081 | `MovementChangeNtf` | S→C |
| 31082 | `WalkReq` | C→S |
| 31100 | `UseInSkillInfo` | S→C |
| 31101 | `SkillHitInfo` | S→C |
| 31102 | `CastSkillReq/Resp` | C→S / S→C |
| 31104 | `BuffUpdateNotify` (a buff placed or refreshed) | S→C |
| 31105 | `BuffRemoveNotify` (buffs gone) | S→C |
| 31106 | `UseInSkillInfo` (HIGH_LEVEL route) | S→C |
| 31301 | `ArrangeItemReq/Res` (bag pack arrange) | C→S / S→C |
| 31323 | `ItemUseReq/Resp` (use one item) | C→S / S→C |
| 31325 | `ItemsCDNotify` (item and shared cooldowns) | S→C |
| 31332 | `ClientRemoveBuffReq/Resp` (drop a hand-removable buff) | C→S / S→C |
| 31404 | `StrengthenEquipmentReq/Resp` (strengthen one equipment grid) | C→S / S→C |
| 31405 | `RefineEquipmentReq/Resp` (refine one equipment grid with optional helpers) | C→S / S→C |
| 31409 | `EquipCraftReq/Resp` (craft unappraised gear with persistent quality pity) | C→S / S→C |
| 31413 | `EquipSwitchPlanReq/Resp` (switch one of three saved equipment sets) | C→S / S→C |
| 31414 | `EquipChangePlanNameReq/Resp` (rename one saved equipment set) | C→S / S→C |
| 31406 | `EquipmentCardInsertReq/Resp` (insert one card into an equipment socket) | C→S / S→C |
| 31407 | `EquipmentCardRemoveReq/Resp` (return a socketed card to its bag) | C→S / S→C |
| 31408 | `EquipmentCardTransferReq/Resp` (atomically move or swap a socketed card) | C→S / S→C |
| 31411 | `CardSwitchPlanReq/Resp` (switch a saved card layout) | C→S / S→C |
| 31412 | `StorageholeChangeNameReq/Resp` (rename a saved card layout) | C→S / S→C |
| 31415 | `EnchantReq/Resp` (install one scroll on a bag or worn equipment instance) | C→S / S→C |
| 31400 | `EquipItemOprReq/Resp` (equip or unequip one item) | C→S / S→C |
| 31322 | `GetRewardNotify` (EXP float; `rewardType` 1; drops `rewardType` 8) | S→C |
| 31500 | `AllocateAttrPointReq/Resp` | C→S / S→C |
| 31501 | `ResetAttrPointReq/Resp` | C→S / S→C |
| 31504 | `PlanAttrPointChangeReq` / `PlanAttrPointChangeResq` | C→S / S→C |
| 31505 | `PlanAttrPointNameChangeReq` / `PlanAttrPointNameChangeResq` | C→S / S→C |
| 39000 | `SaveSettingReq/Resp` | C→S / S→C |
| 70010 | `SwitchSceneLineResp` | S→C |
| 77001 | `IMSDKUserSigReq/Rsp` | C→S / S→C |
| 77002 | `JoinChatChannelReq/Rsp` (map groups) | C→S / S→C |
| 77010 | Tencent.IM command tunnel (send/leave) | C→S |
| 77011 | Tencent.IM command tunnel (send ACK/new-text push/leave ACK) | S→C |
| 99999 | `APIErrorMsg` (`MsgId.ApiError`: a refusal without its own reply) | S→C |

## Map text channels

Only canonical `4_<runtimeScene>` and legacy `@TGS#_4_<runtimeScene>` groups are
accepted. 77001 returns `IMSDKUserSigRsp{result: 0, userSig: "prontera", sdkAppID:
20047690, expireTime: now + 1 day}`. 77002 echoes the request in its ACK; an invalid,
non-map, stale-scene, or already-departed group is refused. Joining requires a loaded
role in the named scene. The first join replays at most 20 in-memory recent lines as
ordinary 77011 command-4 pushes; repeated joins ACK without replay, and leave/rejoin
replays again.

The 77010/77011 body is `uint32 LE command || int32 LE error || protobuf body`.
Command 3 is `SendTextChatMessageRequest` upward and `SendTextChatMessageResponse`
downward; command 4 is `NotifyNewTextChatMessage` downward. Command 1 carries
`QuitChannelRequest/Response`. Malformed frames and unsupported commands are ignored.
Accepted sends produce a successful command-3 ACK to the sender, then command-4 pushes
to the sender and joined, loaded roles in the same scene and scene generation. Scene
departure, role detach, and disconnect remove membership. History is generation-scoped,
capped at 20, and never persisted.

The per-session send budget is one accepted line per 10 seconds. Text over 500
characters or extra parameters over 4000 are refused with `chat_result=false`, no
push, and no history entry. Rust counts Unicode scalar values (`chars().count()`), not
.NET UTF-16 code units; astral characters therefore consume one rather than two units.
This deliberate difference is unit-tested, not claimed as exact .NET parity.

World, guild, team, friend, tavern and whisper channels, voice, GM/feedback commands,
recruitment, operator duplicate/mute policy, and 77012 client cooldown overrides are
not implemented by this slice.

## Role selection sequence

After 1007 with a valid role id owned by the session's account and not already in world:

1. `AccountLoginSelectRoleResp{result: 0, roleAssets: {basicInfo, serverTimeMs, serverInfo}}`;
2. `CreateChannelEntity` `ClientAvatar`, entity id `ava-<role id>`, channel 2, with
   `ReconnectInfo` msgpack `{Auth, Mailbox}`;
3. RPC `OnGetAuth(entityId, false, false, auth)` — arguments are concatenated MessagePack
   values, not an array;
4. 5061 `DBSettingInfoIncrement` with `syncAllMark`, `version: 1`, and every stored value
   as field N×10 `{all: value}`;
5. 70010 `SwitchSceneLineResp{result: 0, sceneEntry, sceneID, linenum: 1, reason: Login}`.

The client then loads the Unity scene and reports 30005. The server replies with
`SceneLoadedResp` carrying the client's counts, then 31005 `EntitySelf` (uuid = role id,
entityType 3, movementInfo position, hair in `curUseAppearances[7]`, properties
101/102/113/115/2000/2001), then 31053. Walks reported before 30005 are dropped because
they refer to the previous map.

After 31053 the server sends the login datasets: 5066 (role base info) and 5067 (stat
plans), each as a full increment, before the scene's monsters join.

## Settings merge

`SaveSettingReq.dbSettingInfo` carries only changed parts. The server merges the
submessage's **wire bytes** into the stored `DBSettingInfo`, which preserves an explicitly
encoded `false`, leaves absent siblings alone, and overwrites map entries by key. The
merged blob is capped at 256 KiB; a larger result is refused with `ErrorCodes.Parameter`
(82) and the stored settings are left intact.

## Stat plans

5066 and 5067 are auto-sync datasets: the server mirrors a `RoleBaseInfo` and a
`BaseAttrInfo` to the client as `*Increment` messages (field N travels as field N*10; a map
entry carries `all` for a key the client does not have). The first sync after login is a full
one with `syncAllMark`, and every later sync advances the dataset's `version`.

`BaseAttrInfo` holds five plans (`allPlanBaseProperty`), the selected index and
`allAttrPoints`, the points earned: 48 at level 1 plus `BaseLvConfig._iStatusPoint` of every
level reached plus GM extras. A plan's `attrPoints` is the free budget and
`usedAttrPoints` the sum of `BasePointConfig` steps from 1 to each of its six values; the
selected plan mirrors the role's stored stats.

31500 `AllocateAttrPointReq{planIndex, points}` sends six **absolute** values (only changed
stats need to be present; absent ones keep the saved value). Values must be 1..99 and the
total cost at most the earned points: otherwise the reply is `ErrorCodes.StatPointsShort`
(200) when over budget, else `ErrorCodes.Parameter` (82). `AllocateAttrPointRsp` echoes the
plan; on the selected plan the role's stats and attributes are recomputed. 31501
`ResetAttrPointReq{planIndex}` puts every value back to 1 and replies
`ResetAttrPointResp`. Both replies precede the 5067 sync and the 31008 attribute push; the
new state is committed before the reply.

31504 `PlanAttrPointChangeReq{destPlanIndex}` makes another saved plan active. The
destination's six values are validated again against the earned budget (values 1..99, total
cost at most the earned points); an unknown or incomplete plan is `Parameter`, an
over-budget one `StatPointsShort`. `PlanAttrPointChangeResq{result, destPlanIndex, flag}`
echoes the destination with `flag` 0 on success and the **retained** index with `flag` 1 on
refusal, because the client changes its selection without checking `result`. A successful
switch commits the outgoing plan (mirrored from the active stats) and the incoming plan,
then replies, syncs 5067 and publishes 31008/31048. Switching to the active index answers
success without a commit or a sync.

31505 `PlanAttrPointNameChangeReq{planIndex, planName}` renames a plan. The name must not be
blank or contain control characters and is at most 8 Unicode scalars
(`PublicParamConfig.SchemeNameNumMax`), otherwise `Parameter`. The reply
`PlanAttrPointNameChangeResq{result, planIndex, planName}` echoes the **persisted** name
(the client writes it without checking `result`); a successful rename is committed, replies
and syncs 5067. An index the role does not have is answered with `APIErrorMsg`
`{errorCode, originMsgId: 31505}` at message id 99999 instead of the reply.

## Skill casts

31102 `CastSkillReq{skillId, targetId, isAutoCast}` accepts a `SkillConfig` row with
`_iBasicType` 1 that is either the career's normal attack (`_iIsNormalAtk` 1), a
single-target physical/magic hit (`_iDmgType` 1/2 with `_kDamageParam1`/`_kDamageParam2`),
a single-target or circle-area recovery (`_iDmgType` 3, the client's typed fallback), a self or
friendly buff (a `_kBuff1` row with neither damage nor recovery), a hostile buff (`_kBuff2`, with or without
its own damage) or a hostile buff-only area; rectangle/arrow areas and other unported
area effects are refused with `ErrorCodes.SkillRequirements` (3018). A damaging cast needs a live monster in the scene within `_iDistanceMax`
(+0.5 m); a heal needs the caster or another live player in the scene within the same
reach. An unknown row answers 3001, a passive row 3032, a dead or loading caster 3004, an
invalid target 3022 and an out-of-reach one 3024.

A heal lands at the hit point as 31101 with `DamageType.Heal` (1): MATK ×
`_kDamageParam1[0]` × the row's heal formula (Heal's `T_AXadd0_Xisskilllv`, +0.01% per base
level) plus `_kDamageParam2[0]`, clamped to the target's missing HP; the target's HP is
published through 31008/31048. Heal crits and heal-ratio party bonuses are not ported.

For `_iRangeType` 2 and `_iRelease` 2, recovery instead selects living players admitted by
the same relation masks and script exceptions as friendly buffs. The caster is included,
others must be inside `_kRange[0] / 100` metres, and the nearest `_iTargetMax` are healed
(id breaks a distance tie). The client's aimed point is ignored for this origin-centred
release. Every recipient's `_kBuff1` and HP publication run as for a locked heal; one 31101
carries all green entries. Locked Heal/High Heal/S1_Poem/Kyrie Eleison/Aspersio rows also
heal the caster when they reach another ally.

## Buffs

A buff-only cast (a `_kBuff1` row with no damage or recovery) lands at its hit point on the
recipients admitted by the show template's `m_kSelectInfo`. A missing template falls back to
`_iDmgType == 3`. For a locked row, target 0 means the caster; another target must be a living
player in the scene admitted by the friendly/non-self mask and within `_iDistanceMax` + 0.5 m.
For a circle area, the caster is included, allies must be within `_kRange[0] / 100` metres, and
the nearest `_iTargetMax` are selected (id breaks a distance tie). Magnificat, Impositio Manus
and Assumptio may reach allies despite a self-only selector; King's Grace buffs only the caster.
Party-only scripts (`Praefatio`, `Cantocandidus`, `Epiclesis`, `Offertorium`) include living
same-scene members of the caster's durable party, plus the caster; non-party allies are
excluded. The same `PartyService::buff_recipient` rule admits locked casts and area hits;
it is checked again at the delayed hit. A target that left the party, changed scenes, died,
started loading or lost its online owner is skipped. Two roles with no party are not a party
(team id zero never matches). A locked non-party target is refused with 3022 and no cast is
scheduled. Leaving, kicking or disbanding changes new admissions immediately but does not
retroactively remove an already-placed timed buff. A stable reconnect retains that live buff
and includes it in 31005; a full logout drops ordinary in-memory buffs.

A `_kBuff2` row instead targets a live monster (or the same area geometry as a damage
cast), including rows with no damage parameters. On a damaging hit, `_kBuff2` is rolled only
for monsters that survive. Each tuple `[buffConfigId, chance per 10000, durationMs]` is rolled, and a hit places
the buff through `BuffConfig`: `_iBuffID` is the stack group (a row without one is ignored),
`_iTime` is the duration (60 s when zero or absent), `_iMultiSource` lets each source keep its
own buff, and `_iStackType` 1/2/3/7 adds a pile up to `_iMaxStack`. A placement under the
same group and source normally refreshes the buff's GUID; a different config row in the group
replaces the old GUID. A skill's live `_iStackType` 4 cover buff is instead removed and
replaced under a new GUID (31105 then 31104), resetting its pile and timer; type 5 keeps its
GUID. Item and ordinary placements retain the existing GUID. `_kChangeAttri` pairs × pile fold into the stat sheet: attributes 1–6 join the
base stats that conversions read, the others add to the raw pool. A locked friendly buff may
name another admitted player; release 8 is still refused with 3018.

31104 `BuffUpdateNotify{unitId, buffs}` and a 31048 with `AoIBuffInfo.add_buffs` announce a
placement (`pileCount`, end time in server ms, full `duration`, `sourceId`). The same 31048
carries the role's unspent shield as property 2003. A hostile cast's `_kBuff1` reaches its
caster even when nothing was hit; a heal's applies to its target. A friendly buff-only
cast's 31101 carries one `DamageType.DamageShare` (2) entry per buffed player; a pure
hostile cast reports zero-damage entries for the monsters that accepted a buff.

### Offertorium

After a resolved `Offertorium` cast hit, `_kDescData` supplies `[radiusMetres,
matkPercent, flatHealing, seconds]`. Starting one second after the hit and every second
through the final due tick, the caster is included with living, non-loading, connected
same-scene durable party members within the radius of the caster's **current** position.
There is no `_iTargetMax` cap for this loop. Membership is reread on every tick; leaving the
party, moving out of range, dying, loading, losing online ownership or changing scene removes
a recipient from subsequent ticks. Each tick heals `round(MATK × percent / 100 + flat)`,
clamped to missing HP, and sends one 31101 with `DamageType.Heal` (1) entries plus per-target
31008/31048 publication. It does not reapply `_kBuff1`. The ordinary cast buff and hymn have
independent lifetimes; recasting replaces the prior hymn loop rather than stacking loops.
Death, scene travel, cast cancellation and full cleanup stop the loop. Stable reconnect keeps
the existing session/role owner and loop. A stun after the cast hit does not cancel the hymn
(**inferred**, matching C# `HymnOfDevotionAsync`, which rechecks death/loading/generation but
not control state). Malformed descriptions start no loop (**inferred** defensive policy).
The shared Rust heal path does not yet implement C#'s healing-crit/healing modifiers.

### Monster hostile buffs and controls

Monster buffs use the same BuffConfig stack/pile rules and 31104/31048 placement packets as
player buffs. `BuffTagConfig` scales a `_kBuff2` tuple before its chance roll: each tag named
by the buff's `_kBuffCategory` reads the caster's `_iAtkAttrID` against the monster's
`_iDefAttrID`. Formula 1 multiplies chance by
`(1 + max(attack, −0.9 × 10000 / r) × r/10000) / (1 + max(defense, −0.9 × 10000 / r) × r/10000)`;
other formulas multiply duration by `(1 + share(attack)) × (1 − share(defense))`, where
`share(v) = max(v, −0.9 × d) / (max(v, −0.9 × d) + d)`. Here `r` and `d` are
`PublicParamConfig.FormulaParamState1/2`, defaulting to 10 and 1000. A zero tuple duration falls back to
`BuffConfig._iTime`; a resistance-scaled duration that rounds to zero does not land.

A monster holding a live category-20 buff refuses incoming type-2 category-37 controls
(Chimera's category-20 charge group 9101 is excluded). Control ordinals come from the named
`_iBuffID` groups, then the control categories; `SpecialStatusConfig._kForbidden` supplies the
wire mask and the move/attack restrictions, and `_iStaggerType` supplies the stagger mask.
Monster state, forbid and stagger masks are published in 31048 and entity snapshots. A
move-forbidden monster stops; an attack-forbidden one does not start a swing; Blind group
9025 limits new target acquisition to 5 m. Player control states use the same masks and
restrictions, described next.

For monsters, each successful hostile-buff roll then passes through `SpecialStatusDecay`.
A row whose `_kBuffCategory` intersects the buff's categories and whose `_iDecayType` matches
the scene (`DungeonConfig`, else `WorldConfig`, default 10000) shortens duration by
`_iDecayRatio / 10000` once per prior application inside `_iIntervalDetection`. Reaching
`_iImmunodetection` refuses that application and starts `_iImmunityTime` immunity; later
applications inside the window are also refused. Multiple matching rows take the shortest
factor and any refusal wins. History is retained for 60 seconds after the last application
or immunity, with a 10-second sweep.

Live monster `_kChangeAttri` × pile overlays its template through the attribute pipeline.
Effective DEF/MDEF/FLEE/crit resistance apply against player hits; effective ATK/MATK/HIT/crit
apply to monster hits; speed 113 changes movement; base attack speed 115 scales the swing
interval (clamped to 0.1–5×). Expiry removes the buff through 31105/31048 and republishes the
restored attributes and masks. Death clears the monster's buffs; a respawn starts clean.

### Player control states

Player buffs reuse `BuffService.StateFor`: named groups 9016/9022/9023/9020/9021/9024/9018 map
to Stun/Sleep/Silence/Frozen/Petrify/Root/Knock-Up, and other negative rows map through
`_kBuffCategory` (13/12/6/9/10/8/16). A live state below 32 sets `1 << (state - 1)` in the
31048 `stateInfo` mask. `SpecialStatusConfig._kForbidden` supplies the forbid mask and
`_iStaggerType` supplies the stagger mask. Every buff placement/removal recomputes all three;
an actual change is broadcast to the player and scene viewers, and entity snapshots carry
the same masks.

Walk ordinal 3 refuses 31082, item-use ordinal 12 returns `ItemUseForbidden` (180), and cast
ordinal 4 or normal-attack ordinal 5 returns `SkillBadState` (3004). A normal attack already in
flight is dropped if attack becomes forbidden. A newly forbidden SkillChant (14) or SkillCast
(15) ends the affected in-flight cast with 31103 `SkillEndNotify`, `Interrupted`, `clearEffect`
and interrupt type `State`; Stun/Frozen rows without those ordinals do not interrupt the
server-side cast. Death cancels all in-flight casts and clears `_iDeadClear` buffs through the
normal 31105/31048 path; control masks are zero while dead and recomputed on revive.

Player placements from another source use the same `SpecialStatusDecay` rows: matching map
decay type and buff categories shorten duration by `_iDecayRatio / 10000` per prior landing
inside `_iIntervalDetection`; reaching `_iImmunodetection` refuses the placement and starts
`_iImmunityTime` immunity. Multiple rows take the shortest factor and any refusal wins.
Self-applied buffs bypass decay, while category-20 control immunity still rejects incoming
category-37 controls. Histories are swept after 60 seconds of inactivity or immunity.

Scene departure, account displacement and role switching remove live `_iSceneClear == 1` rows
before the role leaves the scene. Removal follows the normal 31105/31048 path, including
control-mask and attribute refreshes; other buffs keep their remaining lifetime.

Positive committed HP damage breaks Freeze, Petrify, Sleep and Lex Aeterna controls on players
and monsters. A row qualifies when `_iID / 100` is 9020, 9021, 9022 or 14102, or when its state
is 11, 12 or 19. Shield-only hits and lethal hits do not trigger this break. Removal publishes
31105/31048 first; a two-number `_kLogicData [buffId, durationMs]` with a positive duration then
places that follow-up under the broken buff's original source and publishes 31104/31048. Player
properties and control masks, or monster attributes and control masks, are refreshed after the
replacement. Normal attacks and periodic damage use the same path.

Player-versus-player hostile buff placement is still missing, so the player decay path is
currently reachable through cross-source halo placement and shared buff helpers.

### Halos

A carried `BuffConfig` row with a `HaloConfig` entry applies the valid buff ids in its
`_kLogicData` (excluding itself and other aura carriers) on a cadence. `_iRadius / 100` is metres,
`_iTickTime` is clamped to at least 50 ms, and `_iTargetMax` caps nearest-first targets.
`_iExtraTarget` containing 1 includes the carrier first. Target type 1 is friendly; 2/3 is hostile;
type 0 follows the applied buffs' `_iType` (all type-2 debuffs means hostile). Friendly auras reach
live players in the scene; hostile auras reach live monsters. Player-versus-player hostility is not
ported, so hostile auras do not target other players.

Later aura levels without their own HaloConfig row reuse the first row in their `_iBuffID` group,
but read their own `_kLogicData`. The inferred borrowed groups 11506/11546/11547/111614 use the
named upstream aura's range/count rules. Target buffs use the carrier as source and the carrier's
remaining lifetime, clamped to at least three cadences. A tick refreshes missing buffs or buffs that
would end within two cadences, and removes this carrier's buffs from targets that left range. Losing
the carrier buff removes its remaining aura targets. Monster placements use the same control
immunity and SpecialStatusDecay checks as hostile skill buffs. Placement/removal use 31104/31105 and
31048, with player stats or monster overlays refreshed. Offertorium's independent continuous
per-second party reselection/healing is described above.

King's Grace's hostile orbit (`HaloConfig` id / 100 == 11620) is the exception to aura refresh:
every cadence adds another Slow pile (config id / 100 == 11621). At five live piles it removes
only that carrier's Slow and places Stun 901601 for one second under the same source, using the
normal monster control immunity/decay checks. The Slow and Stun are published through
31104/31105 and 31048. Other auras keep normal BuffConfig pile rules. Party-only placement and
PvP-specific target rules remain separate missing systems.

### Periodic damage and healing

`BuffRuleTables.PeriodicOf` discovers ticking rows from the client formulas, not a hard-coded
buff list. A type-2 damage debuff with `_iDmgType` 1/2 and a positive `_kData1[0]` ticks when
its formula is `T_Xplus1_Xplus2_Xisbuff` (the first extra parameter is seconds), or its
localized description says it periodically loses HP/damage (`every @{1} sec` uses the second
description parameter; other periodic/over-time text uses one second). Shields and one-shot
blasts do not qualify. `T_AXaddBadd3_etc [source, coefficient, attribute, flat]` heals once per
second.

A damage tick uses the applier's ATK/MATK snapshot from placement, the target's live DEF/MDEF,
the buff element and the normal element factor, with no hit/float/crit roll. The result is
multiplied by piles. Player damage consumes shields first, then HP, and can kill; 31101 carries
`srcId` of the applier, `skillId = 0`, `showPoint = 0`, `sheildDamage` and `isDead`, followed by
31008/31048 and the ordinary death/revive notices. A monster tick requires its applier to still
be in that scene, publishes HP through 31048, adds threat and credits a kill through the normal
drop/EXP path. A heal uses the bearer's named attribute and flat value, multiplied by piles and
clamped to missing HP; 31101 uses `DamageType.Heal` and the bearer as source.

The first tick is one interval after placement, or at expiry for a shorter buff. A tick due
exactly at expiry still lands; a late loop does not burst missed ticks. Refresh replaces the
applier snapshot and restarts the cadence. Removal, expiry and death stop future ticks. Healing
modifiers from talents and other not-yet-ported systems are not applied.

Not ported: energy and passive buffs, buff costs, monster skill selection and party-only placement.

A `_kBuff1` buff is a shield when `BuffConfig._kBuffCategory` contains 30 or `_iBuffID` is
16346. One pile's amount is `SkillShieldRules.Amount`: a `T_AXadd0_etc` row's
`[source, coefficient, attribute, 3]` gives `floor(attribute × coefficient / 10000)`
(source 0/1 reads the caster, 2 the recipient), or `_iDmgType` 2 falls back to
`_kData1[0]` basis points of the caster's MATK; the caster's attribute 1205 then scales the
result per 10000. A placement adds one shield per pile up to `_iMaxStack`. Incoming monster
damage consumes live shields before HP, oldest GUID first; Kyrie Eleison (`_iBuffID` 14117)
absorbs physical damage only. The consumed part is reported in 31101 `DamageInfo.sheildDamage`.
A fully spent shield buff is removed through 31105; a partial shield keeps its remainder, and
both paths refresh 2003 and the HP through 31008/31048.

Buffs expire in the game loop: 31105 `BuffRemoveNotify{unitId, buffGuids}` and a 31048
`remove_buffs` announce the removal, then the stat sheet is rebuilt and 31008/31048 follow.
31332 `ClientRemoveBuffReq{buffGuid}` answers `ClientRemoveBuffRsp{result, buffGuid}`: 0 when
the GUID is live and `BuffConfig._iHandRemove` is set, otherwise `Parameter` (82); a success
removes the buff like an expiry. Entity snapshots carry the live buffs in `buffData` and the
live shield as property 2003.

`_kCost` tuples charge HP/SP: `[1, resource, percent-of-max, flat]` and
`[7, resource, basis, per-10000]`, where resource is 2000 (HP) or 2001 (SP); the two-element
type-4 markers are skipped. Item, buff and energy costs are not ported and refuse the cast.
SP is adjusted by attributes 1231 (flat) and 1232 (per 10000, rounded up). A cost above the
pool (an HP cost may not take the caster down) answers `SkillCostShort` (3013); otherwise
the pools are deducted and published through 31008/31048 before the reply.

`_iCD` (at least the action time) starts a cooldown keyed by `_iSkillID` for a skill and the
single swing lock for the normal attack; a cast inside it answers `SkillCooldown` (3012).
`CastSkillRsp{result, sessionId, isAutoCast}` precedes the 31100/31106 timeline; the hit
lands at the show template's `m_kAtkPoints[0]` mapped through `m_kState.Time`.

An `_iRangeType` 2 row is an area hit. Its geometry is the row's `_kRange` circle (a missing
range is 3 m) around the cast's centre: the client's `targetPos` for `_iRelease` 8, the
caster for every other release; a FixCircle's `_kRange[3]` moves the centre forward, release
4 is a fan of `_kRange[1]` degrees (90 without one), and `_iAreaHeightRange` limits the
height difference. Rectangle (3/7), arrow (5) and Rect360 (6) shapes are refused with
`SkillRequirements` (3018). Every live monster of the scene inside the shape is hit, nearest
first, at most `_iTargetMax`; a release other than Lock does not check the row's reach. One
31101 carries all the hit entries.

The cast's chant time is `UseInSkillInfo.chant_ms` and delays the hit point. A row's chant
is its variable plus fixed part. The variable part is
`max(0, _iChantVar + attribute 201)` scaled by
`max(0, 1 + (attribute 202 + 1335) / 10000 − reduction)`, the fixed part is
`max(0, _iChantFix + attribute 203)` scaled by `max(0, 1 + attribute 204 / 10000)`, with
`reduction = A × cspd / (B + C × cspd)` from `PublicParamConfig.VariableChantPerParamA/B/C`
and `cspd` the cast speed (116) clamped to `FinalAtkSpdThdAndCastSpdThd[1]`. The total is
floored; without the table the reduction is 0.

## Parties

The five-person party request ids are 42000 create, 42001 leave, 42004 invite, 42006
invite response, and 42007 kick/leader transfer. Responses use the matching `*Resp` types;
42005 notifies the invitee, 42026 publishes a new member, 42037 broadcasts a departure,
42048 sends the full ordered roster, 42050 updates member cards, and 42051 updates battle
cards every two seconds. 31049 `EntityBase.teamId` with `NotifyType.TeamInfo` is published
to the member and current viewers on roster changes and scene entry.

Slots are zero-based and stable until removal. Only the leader may invite, kick or
transfer leadership (rAthena rule; the inspected C# invite path omits that check). Invites
expire after 30 seconds and are never persisted: disconnect/logout invalidates invites
held by or targeting that role (inferred cleanup policy), while membership survives. An absent/expired acceptance
returns parameter error 82. Offline members keep their slots; the first remaining member
becomes leader when the leader leaves, and the last departure deletes the party.
Roster and leader changes commit in one revision-checked SQLite transaction before any
success response. The C# reference is memory-only; durability is a RO3-port requirement.
The C# allocator increments from `1 << 24`, making `16777217` the first id; target 0
normalizes to `NoTargetID` 1001.

## Monster hatred

Each monster keeps a threat entry per player (`ThreatRecord`): damage dealt adds to the
entry and refreshes its timestamp. An idle monster engages the attacker at once; a fighting
one switches only when the attacker's entry exceeds the current target's by
`PublicParamConfig.HatredExceedValue` per 10000 (`hatred * 10000 > target * (10000 + margin)`).
Every `AIConfig._iHatredDeclineTime` an entry loses `_iHatredDeclineSpeed` per 10000 of
itself, but at least `_iMinHatredDecline`, never below zero. A non-target entry is dropped
when its player is farther than `HateClearDistance` (in metres; the config value is cm) or
when it has not grown for `HateClearTime` ms; the current target is always kept.

## Kill rewards

A monster killed by a player pays Base EXP rolled from the client's drop chain, not from a
field on `NPCConfig`: `_iDrop` names a `MultiverseGroupConfig` value whose
`NPCDropConfig` row carries environments (environment `"0"` is the ordinary one; bonus time
and fatigue are not ported), and `_iNormalDrop` adds `NpcNormalDropConfig` rows filtered by
`_iMapId`. Each row's `_iDropPoolN` names a `DropPoolConfig`; a pool's slots
`_iDropGroup_1..16` are `[group, chance per million, rolls, picks]`. A successful slot picks
up to `picks` different `DropGroupConfig` rows by `_iWeights`, filtered by `_iMinLevelLimit`/
`_iMaxLevelLimit`/`_iJobLimit`, skipping `_iActivityid` rows and quest drops (quests are not
ported), with a count in `_iMinNumber..=_iMaxNumber` scaled by `DropAttenuationConfig`.
Entry 100 of a picked row is Base EXP; every other entry is granted to the killer's bag
(currency rows are not ported).

The pool is corrected by the killer's level gap (`LvExpCorrectionConfig`, at least 1 EXP
when the kill pays any), the `BaseExpAddConfig` catch-up percent below the server level
(`BaseLvLimitConfig[10000 + day]._iServerLv`, day 1 is the server's opening day), and Job
EXP comes from `PublicParamConfig.BaseToJobConversionPercent` per 10000. `apply_exp` levels
through `BaseLvConfig`/`JobLvConfig`. The new progress is committed before any packet; then
5066 syncs it, 31322 `GetRewardNotify` floats the EXP (`rewardType` 1, entries 100/101),
and a level-up also syncs 5067, recomputes the sheet and refills HP/SP. Drops are stacked
into the bag (`ItemConfig._iStackLimit`, equipment never stacks), committed with the same
progress update, then synced with 5009 and floated with 31322 (`rewardType` 8).

## Bag

5009 carries `DBItemsInfo`: a map from pack (the Backpack window's tabs 1..5) to a
`DBPackInfo` with its items keyed by guid, their sort index and the tab's capacity
(`BackpackConfig._iTabCapacity`). The first 5009 after login is a full `syncAllMark`
increment carrying every non-empty pack as an `all` value; a kill's drops later repeat the
full bag. An item's pack is the first `BackpackConfig` row whose `_iTabContent` names its
`ItemConfig._iType` (else pack 1); stackable rows fill the open stack up to `_iStackLimit`,
equipment (`_iType` 5) never shares a stack. Currency (`_iType` 1) is summed into
`DBItemsInfo.currency` (an entry maps to a `currencyFieldIncrement.all` balance) instead of
the bag; the cart and storages are not ported.

31301 `ArrangeItemReq{packType}` arranges one pack: its items are ordered by
`ItemConfig._iSort`, then entry id, then larger stacks first (guid breaks a remaining tie)
and renumbered from 1. `ArrangeItemRes{result, req}` echoes the request. A successful
arrange is committed before the reply, and the full 5009 sync follows it; a save failure
answers `ErrorCodes.Parameter` (82) and leaves the pack as it was.

## Item use

31323 `ItemUseReq{itemGuid, itemCount, itemParam}` uses one item from a stack
(`CharacterInventoryService.UseItemCoreAsync`). `itemCount` must be 1..999 and at most the
stack, and more than 1 needs `_iGroupUse` 1. The item must exist in a bag pack and have an
`ItemConfig` row, and the character must be alive. `_iLevelNeed`, `_kJobNeed` (empty, 0 or
the career) and `_iSexNeed` refuse with 172/173/174. `_iCD` and the shared group
`_kCDGroup` `[group, shareMs]` refuse with 161 while running.

The `_iUseEffect` action 100 (RecoverFixed) recovers `[100, 1 HP / 2 SP, flat,
per-10000 of max]` as `(flat + max × percent / 10000) × itemCount`, clamped to the
missing pool; action 203 gives `[203, buffConfigId]` through the normal buff pipeline
once per use (not once per consumed unit), publishing 31104/31048 and recomputing stats.
The two actions can be mixed. Action 101 `JumpSameMap` (Fly Wing) requires a loaded scene whose
`MapConfig._iFly` is 1; otherwise it refuses with `FeatureUnavailable` before consuming the
item. After the bag commit it picks an authored map point or monster spawn point, grounds it
on the nav grid when available, updates the role position, and sends the mover 31081 with
`MoveTransForceTeleport` while watchers receive the same position with `MoveTransNormal`.
If no candidates survive grounding, the role stays put. Upstream's reachability flood fill is
not ported; the map arrival is the fallback when no candidates exist. Action 102
`JumpOtherMap` (Butterfly Wing) requires exactly one `itemParam` whose oneof is
`butterflyWings{mapId}`, and a destination `MapConfig` with `_iFly` 1; otherwise it returns
`Parameter` before consuming the item. A scene load in progress refuses either wing with
`FeatureUnavailable`. After the bag commit the role leaves its old AOI, moves to the
destination's Kafra point flagged `IsKaPuLaPos` (else the map born/revive arrival), persists
the new scene/position, receives 70010 `SwitchSceneLineResp` with the normal reason and manual
source, and completes the same 30005 scene-load flow as login.
Client-hosted actions are accepted only on a wing row
(one naming jump action 101/102), matching upstream `CanApplyUseEffects`; any other
action refuses the whole use with `FeatureUnavailable` (28), as does a row without
`_iIsUse` 1 (179). On success the unit is removed from the stack and committed,
`ItemUseResp{result 0, itemGuid, itemCount, itemId, itemCd, shareCd}` replies, 5009
carries the new stack (the guid disappears when its last unit is consumed), and 31325
`ItemsCdNotify` reports the cooldowns that were set.
Cooldowns live in memory only for now.

## Award boxes

A usable `ItemConfig` row with `_iAward > 0` and no server-hosted use effect is an award box.
`MultiverseGroupConfig._iValue_default` must route (type 0) to `AwardConfig`; multiple award rows
select the inclusive `_kServerOpenDay` range for the server's open day (past the last range uses
the latest started row). Fixed `_kAward [entry, count, bind]` grants and `_iDropPool` terminals
resolve with the usual chance/roll/distinct-pick rules, level/job filters and quantity ranges.
An unmet `_kCondition [2, minLevel, maxLevel]` returns 172; malformed or unsupported award
configuration returns 151. Each consumed unit rolls a plain box independently.

`_kEXP [1,n]` resolves to virtual base-EXP entry 100 with bind 0. All units in one
request aggregate before `BaseToJobConversionPercent` derives job EXP; level caps and
EXP overflow follow the existing kill-settlement rules. Kind 2, malformed tuples,
non-positive/non-integral amounts, amounts above int32 and multi-unit totals above
int32 refuse before consumption. Ordinary virtual entries 100/101 outside `_kEXP`
remain refused.

Subtype 303 is a self-choice box: its sole parameter must be
`selfChooseGift.chooseGift {oneBasedOption: units}`, every index must name a resolved option,
all unit counts must be positive and sum to `itemCount`. Invalid box parameters return 155.
31322 reports the granted goods with `_kAwardperformance[0]` as its manifest type (2 otherwise).
The box, goods, currency, progression and cooldown state commit together (EXP boxes reuse
the kill-settlement transaction); a failed commit leaves live and durable state unchanged
and emits no success dataset. On success 31323 is followed by 5009 and one 31322 containing
the EXP entry and ordinary grants with `_kAwardperformance[0]` as its manifest type (2
otherwise). EXP awards also publish 5066/5056 and changed power; a base-level increase adds
the shared level-up follow-ups 5067, refreshed properties and power. Only unbound,
non-expiring grants are currently exchanged; bound grants, unsupported EXP policies,
`AwardRestricConfig` replacements, season playbook overrides and persisted daily use-time
counts remain excluded.

## Item combine

31326 `ItemCombineReq{costItem, itemId, itemCount}` crafts `itemCount` outputs of an
`ItemConfig` row (`EquipmentService.CombineAsync`). The authoritative recipe is the row's
`_kCombine` `[[entry, count], ...]`, aggregated by entry and multiplied by `itemCount`.
A missing item returns 151, an empty recipe or non-positive count returns 82, and a non-empty
client `costItem` that differs from the authoritative total returns 82. Costs are paid from
currency (`_iType` 1) or bag stacks, smallest stack first; a shortage returns 154.
Payment and goods are staged on copies, then the bag and currency commit together. The server
sends 5009 followed by `ItemCombineResp{result 0}`; no reward popup is emitted.

## Auto-decompose settings

31328 `ItemAutoDecomposeSettingReq{tabId, optionSetting, isOpen}` replaces one saved tab.
The tab must exist in `DecomposeConfig` and have a nonempty `_kAutomatic` list (else 183/82).
Every condition must be in that list and exist in `DecomposeConditionConfig`; each option
must occur in `_kParam`, and duplicates are rejected with 82. A valid setting is persisted
as an `AutoDecomposeSetting` protobuf blob before 5009 field 80 and the 31328 reply. Invalid
requests change nothing. Login restores the blob and publishes it with the initial bag.
For monster-kill loot, only the newly gained
quantity is eligible, even when it restacks an old instance; locked/worn instances are
excluded. Type/subtype tabs and quality/part/entry-count/special-presence conditions use
OR within a group and AND across groups. Sources and returns must fit int32. Returns are
granted once, never fed back through the filter, and the committed 5009 is followed by
31330 `ItemAutoDecomposeTipsNtf` with matching source and per-source gain maps. Purchases,
crafting, GM grants and manual decompose returns do not use the automatic filter.

## Item decompose protection

31329 `ItemLockDecomposeReq{itemGuid, isLocked}` sets (rather than toggles) protection on
one owned instance. A missing GUID returns 150 with `isLocked false` and no sync. Success
commits the changed bag first, sends 5009 for a bag item or 5007 for a worn item, then
`ItemLockDecomposeResp{result 0, itemGuid, isLocked}`. The value is persisted on the item
row and published as `ItemBaseInfo.isLocked`; 31327 refuses locked instances with 3357.

## Item decompose

31327 `ItemDecomposeReq{decomposeItem, isLapseDecompose}` maps bag guids to counts
(`CharacterInventoryService.DecomposeAsync`). Ordinary items use `ItemConfig._kDecompose`
`[[entry, count], ...]`; returns may be bag items or currency and are aggregated across the
request. Lapse decompose, season-reset items, empty requests and missing/no returns are refused
(28, 193 and 82). Missing/locked/equipped guids return 150/3357/663; a count above the stack
returns 154. Equipment uses upstream's rank/quality/entry-count/special-count
`EquipReturnConfig` matching by `EquipConfig._iRank`, `ItemConfig._iQuality`, actual entry
count (paired itemInfos keys 100..119/140..159) and positive special count (80..89). Numeric
itemInfos are persisted as JSON on each item row and published in 5009/5007 `ItemBaseInfo`.
When no equipment row matches, or the item has no positive `_iEquipId`/EquipConfig, the
ordinary `ItemConfig._kDecompose` yield is used, as upstream does. String itemInfos (card-cost
history) and string itemInfos (card-cost history) are not stored yet.

The exchange is staged on bag/currency copies. A success commits the bag and currency together
before sending 5009 and then `ItemDecomposeResp{result 0}`. A refusal sends only the reply and
leaves live and persisted state unchanged. Return totals must fit `1..=i32::MAX`.

Ordinary monster loot has no ground-item entity or pickup RPC in upstream: it is credited
directly to the killer's bag/currency and animated by 31322. Ground pickup exists only in
specialized activities (the Survivor/Chicken battle's 82631/82632/82642), not as a generic
field-item subsystem.

## Equipment

Every item row carries the grid it is worn in: 0 is the bag, 1..8 the equipment slots
(`EquipGridType`: main hand, off hand, armor, cloak, shoes, two accessory slots, and 8..10
the appearance grids). 5009 syncs only grid-0 rows; 5007 syncs the worn set. A relog
restores both, and 5007 is sent at login.

31400 `EquipItemOprReq{opr, pos, itemGUID}` with `opr` 0 equips and 1 unequips. An equip
needs a grid-0 item whose `ItemConfig._iType` is 5 (else 659) and checks `_iLevelNeed` (657),
`_kJobNeed` (655) and `_iSexNeed` (656). `_iEquipPart` maps to grids: 1 main hand, 2 main
hand (plus the off hand when the career's `JobConfig._kWeaponForm` names DoubleHand 3 and
not SingleHand 1), 3 off hand, 4 armor, 5 cloak, 6 shoes, 7 either accessory, 8..10 the
appearance slots. A `pos` outside those grids falls back to a free one. A two-hander clears
the off hand, and an off-hand piece clears a two-hander in the main hand; a replaced piece
returns to its bag pack with the next sort index. An unequip sends the worn piece back to
its pack.

31401 `EquipAppraiseReq{itemGuids}` validates a distinct, nonempty batch before changing
anything. Missing items return 150, non-equipment 659, missing EquipConfig 151, worn/socketed
items 654, and stacks other than one or already-appraised items 651. Appraisal preserves
existing base rolls and unrelated itemInfos, generates entries/specials, sets itemInfos[3] to
1, and commits before sending 5009 and `EquipAppraiseResp{result, appraiseResult}` containing
every full `ItemBaseInfo`. Equip 31400 refuses unappraised gear with 653; function 7 gates
appraisal with 28. Appraisal fees and achievement hooks are not implemented.

Every appraised equipment instance publishes its derived score in `ItemBaseInfo.itemInfos[2]`
(0 for unappraised gear; non-equipment leaves key 2 absent). Following upstream's inferred
`EquipmentRating.Calculate` formula, base attribute pairs 30..49/60..79 and entry pairs
100..119/140..159 contribute value × `AttributeConfig._iPower`; special ids in 80..89 contribute
`SpecialEffectConfig._iPower`. Fractional attribute weights are retained exactly; the sum is
clamped nonnegative, rounded to nearest with halves away from zero, and saturated at int64 max. The score appears in 5009, 5007, 31400 replies and 31401 full item
replies, and is recomputed rather than persisted.

The bag is committed before any packet; then 5009, then 5007 (both before the reply so the
client's gear map exists), then `EquipItemOprResp{result, opr, pos, itemGUID, item}`. The
reply's `pos` is the grid used, and `strengthenEffectLv`/`refineEffectLv` report reached
resonance. Worn rows use pack 2; unequipping restores the item's configured bag pack and sort.
After a successful change the sheet is recomputed and
published through 31008/31048; current HP/SP are clamped to the new maxima.

## Equipment strengthen and refine

31404 `StrengthenEquipmentReq{equipPos, strengthenNum}` raises the grid's own level by
1..=5, including while empty. Every intermediate `StrengthenTable` row must exist and its
`_iLev` must not exceed the role level (668); every `_kDeplete` item/currency cost is paid (669
on shortage). 31405 `RefineEquipmentReq{equipPos, extraItems}` performs one attempt against
`RefiningTable`, charging `_kDeplete` (671 on shortage; malformed helpers return 670).

Refine chance is `_iSuccess + current luck + lucky-item bonus`, rolled per 10000. Success adds
one level and clears luck. Failure at level 0 or a row with `_iSafeLev != 0` neither demotes nor
adds luck. An unsafe failure adds `_iSuccessNum` luck and may demote when the separate roll is
below `_iDemote`. `_kBlessingDeplete01 [item,count]` only prevents demotion;
`_kBlessingDeplete02 [item,count,bonus]` also adds chance and prevents demotion.

Levels and luck persist per grid as `EquipLevels` JSON (`Strength`, `Refine`, `Luck` maps), in
the same transaction as bag/currency payment. Craft counters share this role blob through
`CraftInfo` and `CraftRankCount`. The 31404/31405 reply precedes dataset updates.
Success publishes 5009, 5007 (all seven grid levels, nonzero luck and resonance effect), 31008
and 31502/31503. A paid refine failure also publishes 5007 before 5009. Worn grids 1..7 count
toward resonance; a two-handed grid-1 weapon also activates grid 2. The highest qualifying
`_kRequest [grid count, level]` row supplies `_iEffectLev`, `_kEffect` raw attributes and power.

Economy receipts, task hooks, GM commands, season reset coupling and refine-dependent equipment
stunts are not implemented.

## Saved equipment plans

31413 `EquipSwitchPlanReq{targetIndex}` selects one of three zero-based plans stored in
`EquipLevels.EquipPlans`; 31414 `EquipChangePlanNameReq{targetIndex, name}` renames one. Login
requires successful bag/currency reads, creates missing plans, removes GUIDs whose instances no
longer exist, repairs the selected index and records currently worn gear in the active plan. Every
later 5009 prunes deleted GUIDs again and persists the plan blob; a successful pruning save also
publishes 5007 so no client retains dead GUIDs or stale plan power. Plans retain item GUIDs, not
copies of items; strengthen/refine levels and cards remain owned by the worn grid. Full 5007
snapshots carry every plan's name, grid map and rank/refine/strengthen/enchant power.

The entire target plan is validated before any GUID moves: every item must exist, be a single
equipment instance and be in its configured bag pack or already worn. `_iEquipPart` selects the
allowed grid and wear requirements still apply. A two-handed weapon saved in grid 2 repeats the
grid-1 placement and is not a second item; a two-hander and separate off hand are rejected.
Unknown targets or invalid plans return 661. The switch may not increase an already-overfull bag
beyond its `BackpackConfig` pack-2 capacity (159), but may reduce it. The current plan is validated
too; selecting it after validation is an idempotent success without dataset changes.

Outgoing worn instances return to their configured bag pack with grid 0; incoming bag instances
leave the bag. Items, selected plan and both affected plan maps commit atomically. Selecting the
current plan is an idempotent success without dataset changes. A successful switch publishes
5009, 5007, `EquipSwitchPlanResp{result:0, currentPlan}`, then refreshed 31008/31048 and
31502/31503. A failed save returns 24 and leaves the live items and selected plan unchanged.

Names must be nonblank, contain no control characters and fit eight Unicode scalars; invalid names
return 661. A successful rename commits before publishing 5007 (including the updated plan name
and selected index), then `EquipChangePlanNameResp{result:0}`. Empty legacy/default names may be
retained but cannot be saved through rename.

## Equipment card sockets

31406 `EquipmentCardInsertReq{equipPos, cardGuid, slotIndex}` inserts one copy of a bag card;
31407 `EquipmentCardRemoveReq{equipPos, slotIndex}` removes it. Cards are `ItemConfig` type 4 /
subtype 400 and normally live in bag pack 3. The item row is retained with
`grid = -(equipGrid * 10 + socket)`; 5009 publishes the complete map as `storagePack`, including
an explicit empty `all` value after the last removal. No separate item copy is created.

Insertion validates in upstream order: an existing grid-0 instance (150), card type (82),
socket 1..4 (1806), equipment/fashion grid (654), `_iCardPart` grid compatibility (654), positive
and met `_kSocketOpenN` (1811), and same-name/fixed-element/card-group restrictions (1816/1818).
Weapon grids also require their worn item. Replacing an occupant returns it to pack 3 and merges
an identical unlocked stack when possible. Taking one from a stack keeps the requested GUID and
remaining count in the bag; the socketed single copy receives a fresh GUID, returned by the reply.
Removal rejects an invalid address with 1806/654 and an empty valid socket with 1810. Both
operations validate and stage the complete item list before committing it with unchanged currency.

31408 `EquipmentCardTransferReq{srcEquipPos, srcEquipSlot, destEquipPos, destEquipSlot}` moves a
socketed card or swaps both occupants. Validation order is source presence (1806/654/1810), source
fits destination (654), destination socket-open/worn checks (1811/654), destination card fits the
source when occupied (654), then both cards' same-name/element/group rules against the cards they
stay beside (1816/1818). The two negative grids change atomically. Success publishes 5009, stats
and power before the reply; `srcCardInfo` is the card moved into the source socket (absent for a
move), and `destCardInfo` is the source card now in the destination.

Success commits first, then publishes 5009 `storagePack`, 31008/31048 stats, 31502/31503/5066
power, and finally the 31406/31407/31408 reply. A failed save leaves live state unchanged. Active card
attributes come from `CardConfig[(entry, star)]._kBasicAttribute` plus
`CardUpgradeConfig[(level, part, quality)]._iAttr`; ids 1..6 enter base stats before conversion.
Fashion grids 8..10 are always active, grids above 2 require worn gear, and weapon grids 1/2 use
the upstream `_kWeaponForm` / `_iEquipPart` socket activation rules. All socketed cards contribute
`CardConfig._iPower` (or `_iFlashPower` for attr 530) plus upgrade power to
`PlayerPowerPackage.card_fill_in_equip_score` and total normal power, even while inactive for stats.

### Saved card plans

`role.card_plans` stores `DBStorageHoleInfo`; login creates five one-based plans when absent,
repairs an invalid current index to 1, persists the blob and sends 5026 after 5009/5007. The plan
count and eight-rune name limit come from `PublicParamConfig.SchemeNum`/`SchemeNameNumMax`
(inferred fallbacks 5/8). Empty plans carry the nested `cardInfo[1].cardSlotInfo[1]` placeholder.
A saved slot matches only the same entry, attrs 502/530, bind type and bind expiry.

31411 `CardSwitchPlanReq{targetIndex}` rejects an unknown index with 82 and treats the current
plan as a successful no-op. Every selected target socket and card-part fit is validated first;
any failure collapses to 654. The old current layout is captured, all socketed cards return to
the bag (merging identical stacks), and the first exact bag copies are placed in grid/socket
order. Missing copies and same-name/element/group clashes leave those sockets empty. The item
list and plan blob commit atomically, then 5009, stats, 5026 and the 31411 reply are sent; power
follows the reply.

31412 `StorageholeChangeNameReq{targetIndex, name}` rejects an unknown plan, blank name or more
than eight Unicode scalar values with 82. Success persists the original name string, sends 5026,
then replies; it does not publish 5009. Plan power is presentation-only: the current plan sums
live socketed cards, while inactive plans sum saved entry/star/flash selections.

Card progression, collection and card-owned special effects are not implemented yet.

## Equipment crafting

31409 `EquipCraftReq{rank, subtype}` selects the stable first `EquipCraftConfig` row matching
both fields. A missing recipe returns 661 before the function-43 gate; a closed craft function
returns the feature-unavailable error. `_kQualityEquipID` supplies `[quality,item]` outputs and
`EquipCraftQualityConfig._iWeight` weights the requested rank's qualities. With no due pity,
a pool whose weights are all zero returns 661. When orange (quality 5) or red (quality 6) pity is
due, the eligible pool is restricted to that floor; if its positive weights are empty, outputs
at the floor are drawn uniformly. Reaching either threshold, or naturally drawing that quality
or better, resets the corresponding counter. Recipes without such an output do not count it.

`_kCost` is paid from bag stacks and currency in the same transaction as the new unappraised
item and the role blob's `CraftInfo`/`CraftRankCount`. Short payment returns 662; a persistence
failure returns 24. Success publishes the 5009 exchange (consumed materials/currency and the
new bag item), replies `EquipCraftResp{result:0, item}`, then publishes the full 5007 carrying
`craftInfo` (recipe row `_iID`, rank, equipType, orangeGuarantee, redGuarantee, craftCount) and
`CraftRankCount` (rank). Bag-only crafting does not
change stats or power. World-level recipe availability, economy receipts and craft progression
hooks are not implemented.

## Equipment enchantment

31415 `EnchantReq{equipGuid, itemGuid}` installs one scroll GUID from the bag on appraised
bag or worn gear. Functions 7 and 83 must be open (28). Validation follows upstream's order:
missing gear/scroll 150; missing item row or non-equipment 659; negative grid, stack other
than one, or `_iEnchantSlot <= 0`/overfull map 672; unappraised gear 653; empty scroll stack
673; non-type-9 or non-subtype-931 scroll, no matching `Enchantment._iItem`, missing
`_iEquipPart` in `_kEquipType`, or a star level absent from
`PublicParamConfig.EnchantStarsLevel`/above the gear's `_iLevelNeed` 672. Malformed costs,
attribute ranges or conflicting saved maps also return 672.

`_kEnchanCost [entry,count]` must name an existing item row; its count may be zero. Costs and
one exact scroll instance commit atomically with the updated equipment. `_iEnchantIDs` picks
one `EnchantIDConfig._kAttrs [attribute,min,max]` uniformly and rolls the value inclusively.
A skill-only row with valid `SpecialEffectConfig` ids installs an empty attribute map. The
same `_iEquipGroup`, or two unique (`_iIfUnique == 1`) rows, replaces the installed row;
otherwise a free slot is used, or one sorted key is evicted uniformly when full.
`getTime = max(now, previousMax + 1)` keeps rapid rerolls monotonic. Instances persist as
PascalCase `{Attr, GetTime}` JSON keyed by `Enchantment._iID` (schema 11), and 5009/5007
publish `ItemBaseInfo.enchantment`.

Success commits and publishes 5009 (plus 5007 for worn gear) before
`EnchantResp{result:0, enchantId, type:1}`, then refreshes worn stats/power; refusal returns
28/150/653/659/672/673 with zero id/type and writes nothing; a failed persistence commit returns
24 and publishes no success sync. Bag gear publishes 5009; worn
gear also publishes 5007, 31008 and 31502/31503. Worn enchant attributes feed the split stat
pipeline, and `_iPower`/`_iSeasonPower` enter normal/season equipment-rank power. Emblem-mark
skill attributes, playbook enchantments and economy receipts are not implemented.

## Equipment attributes

A worn piece contributes its `ItemConfig._iEquipId`'s `EquipConfig._kBasicAttribute` pairs
to the character's raw attributes (`CharacterStatsService.AddOwnAttributes`): ids 1..6 add to
the base stats the `AttributeConversionConfig` conversions read, every other id enters the
raw pool. New gear rolls these bases through quality-weighted `EquipAttriRandom` ratios and
stores ids/values in itemInfos 30..49/60..79; stored rolls replace `_kBasicAttribute`. Fixed
entries plus weighted `EquipEntryRandom` counts and `EquipAttriGroupConfig` pools fill
100..119/140..159 without duplicate attribute ids. Fixed specials and chance-gated
`EquipSpecialGroupConfig` pools fill 80..89, rejecting duplicates and nonzero
`SpecialEffectConfig._iGroupID` families. Gear with `EquipConfig._iIfAppraise` 1 stores
only its base rolls until 31401 appraises it. Installed enchant attributes are added to the
same raw pool, including ids 1..6 before conversions. Cast speed reads the same sheet. Saved
equipment plans and card sockets/plans are ported; grid progression, its raw attributes/power and
numeric enchant attributes are included. Emblem skill effects, talents and card-owned special
effects remain absent.

## Function availability

5056 `FunctionOpenInfoIncrement` publishes the open functions as a versioned full map; each
present entry is `all=true` and closed functions are omitted. It is sent at login and refreshed
after base-level/job progression and bag/currency changes. `FunctionConfig._kOpenCondition`
selects an `LC_ConditionList`; a missing function row is ungated, a missing condition row is
closed, and every sub-condition must hold (`m_bInverse` negates its result).

The ported condition types are base level 1002, job rank 1019, elapsed server-open seconds
3030, server-open day 3031, owned item/currency count 1020, and parent function 1100. Counts use
currency balances or grid-0 stacks, excluding worn items. Parent recursion is cycle-bounded.
Season talent function 1003 and task/tower/skill/life/journey/guild/activity-owned conditions
fail closed until those owners exist; To-Do/Dodo functions 25/5902 wait for the unported daily
login sync. Function 2602 gates 31327/31328 at the authoritative handlers (28); 31329 is not gated.
Function 7 gates 31401 and 31415 (28); enchantment also requires function 83, and function 43
gates craft 31409. The full map is
recomputed rather than diffed.

## Player power

31502 `PlayerChangePowerNtf` carries current power, the delta from the last publication, the
historical maximum and the component package; 31503 repeats the package. 5066 carries current
and historical power. Login primes the snapshot before 5066, then always publishes 31502/31503;
level changes, active stat-plan changes and equip/unequip republish when the snapshot changes.
The four current/history normal/season values are stored as big-endian int64s in the role's
`power_record` blob (schema 9) before the packets. A higher total raises history; a failed write
publishes nothing.

The ported terms are `BaseLvConfig._iPower`, allocated STR..LUK stat points (value - 1 times
`AttributeConfig._iPower`, rounded up), and worn grids 1..7 equipment rank (itemInfos[2] rating
plus `EquipConfig._iPower`). Worn enchant rows add `_iPower` to normal and `_iSeasonPower` to
season power within the same equipment-rank component. Socketed-card fill-in score includes every
card's `CardConfig` power and upgrade power. Package entries without a ported owner are zero:
skills, titles, totems, emblems and pets.
This is a partial `PowerService.Compute`, not the complete upstream package.

## Speed overflow

`PublicParamConfig.FinalAtkSpdThdAndCastSpdThd` holds the ASPD and cast-speed caps (500 and
400 in the client export). Each excess point of ASPD (115) adds
`OverflowAtkSpd2PhysDmgR`'s per-step value to its target attribute (rule
`[source, step, target, perStep, cap]`, 2000 physical ATK% at most), and cast speed (116)
does the same through `OverflowCastSpd2MagicDmgR` (20% magic ATK at most). The bonuses are
added to the raw contributions and the pipeline is recomputed; without the table nothing
changes.

## Constants

Spawn scene `10111`, spawn `x = 156`, `z = 192` (from the original server); hair slot `7`;
career `1000` (Novice); sex `1` male, `2` female.
