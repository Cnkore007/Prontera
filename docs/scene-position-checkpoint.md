# Scene and position checkpoints

The durable return location is `(scene_entry, x, y, z, face)`. `RoleStore::save_position`
updates all five columns in one SQL statement; no schema migration is required.

`RoleInWorld.checkpoint` is the last fully loaded tuple. Same-map movement, facing and
revive replace it immediately. Butterfly Wing action 102 changes the live scene and
coordinates but leaves the checkpoint at the old scene until a matching `30005`
(`SceneLoadedReq`) arrives. Periodic checkpoints skip loading roles; disconnect and
shutdown save the last fully loaded tuple instead of a half-loaded destination.

The single game loop serializes checkpoint writes. Each tuple carries a monotonic
revision: stale captures are rejected before writing, and a successful write clears
`dirty` only if the live revision still matches. Failures leave the role dirty and do
not advance `last_save`; periodic retries wait at least `position_save_seconds` after
both the last successful save and the last failed attempt.

Final checkpoints are reserved in a bounded in-memory map before disconnect, logout,
role leave, or account displacement removes the live role, and before shutdown attempts
its final writes. A failed final write remains queued with its authoritative tuple and
retries at the checkpoint cadence even though the session is gone. Role selection is
refused while that tuple is pending, preventing reads of the stale database row. At
capacity (1024 distinct roles), removal is refused rather than evicting an unsaved
tuple; account attachment fails before displacing an existing session. The queue is not
durable and is lost if the process exits before a retry succeeds.

## Reconnect interaction

This branch integrates PR #3's reconnect lifecycle from `main` merge commit
`e2342cb7a3534c0e574010e0af2bbd73064d972b`. Checkpoints remain keyed by durable role
id and scene membership remains keyed by the stable role-session id. A provisional
reconnect transport is only a generation-checked `ConnectionBinding`; it is never a
world, scene, reward or pending-final-checkpoint key.

A ready, settled role entering reconnect grace keeps its role session, scene
membership and chat membership until grace expires or a ban/displacement forces final
cleanup. Periodic checkpoint retries continue during grace. Final cleanup revokes the
reconnect ticket and gate auth, removes all connection bindings and live transports,
clears pending resync/grace state, leaves chat and the scene with the role's scene
generation, cancels role casts, and reserves/saves the last fully loaded checkpoint.
Failed final writes remain queued for the normal periodic retry. At pending capacity,
cleanup retains the role rather than evicting an authoritative tuple.

`scripts/e2e.sh` keeps reconnect grace disabled for its legacy disconnect assertions,
then exercises the five-second periodic checkpoint through `SIGKILL`/restart and the
map-chat scenarios. `scripts/e2e-reconnect.sh` covers the reconnect lifecycle
separately. Real-client reconnect/checkpoint timing remains unverified.
