#!/usr/bin/env bash
# Same-role reconnect over the real encrypted GameGate, with an independent observer.
# Reuses only the invented fixture setup from e2e.sh; no exported/client data is used.
set -euo pipefail
cd "$(dirname "$0")/.."

if ! command -v jq >/dev/null 2>&1; then
  echo "error: jq is required to configure the reconnect E2E fixture" >&2
  exit 1
fi

# Load the existing throwaway-server/fixture preamble, stopping before its first bot.
# macOS' Bash 3.2 returns an empty stream for `source <(...)`, so use a real temp file.
preamble="$(mktemp "${TMPDIR:-/tmp}/prontera-reconnect-preamble.XXXXXX")"
sed '/^RUST_LOG=.*target\/debug\/prontera-server/,$d' scripts/e2e.sh > "$preamble"
source "$preamble"
rm -f "$preamble"

observer_pid=""
alpha_pid=""
cleanup() {
  for pid in "$alpha_pid" "$observer_pid"; do
    if [[ -n "$pid" ]]; then
      kill "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
    fi
  done
  if [[ -n "$server_pid" ]]; then
    kill "$server_pid" 2>/dev/null || true
    wait "$server_pid" 2>/dev/null || true
  fi
  rm -rf "$tmp"
}
trap cleanup EXIT

jq '. + {"5003902": {"_iID": 5003902, "_iSkillID": 50039, "_iBasicType": 1,
     "_iRangeType": 2, "_iRelease": 2, "_iTargetMax": 2, "_iDistanceMax": 3000,
     "_iCD": 5000, "_iActionTime": 300, "_kRange": [1000], "_iScriptShow": 700003,
     "_kBuff1": [[9103, 60000, 60000]]}}' \
  "$tmp/data/config/SkillConfig.json" > "$tmp/skills.json"
mv "$tmp/skills.json" "$tmp/data/config/SkillConfig.json"
jq '."9103"._iTime = 60000 | ."9103"._iShowIcon = 1' \
  "$tmp/data/config/BuffConfig.json" > "$tmp/buffs.json"
mv "$tmp/buffs.json" "$tmp/data/config/BuffConfig.json"
cat > "$tmp/data/skills/skill_700003.json" <<'EOF'
{"700003": {"m_kSelectInfo": [{"m_kSelectType": 2, "m_kSelectSubType": 0}]}}
EOF
sed 's/^reconnect_grace_seconds = 0$/reconnect_grace_seconds = 20/' \
  "$tmp/prontera.toml" > "$tmp/prontera.toml.new"
mv "$tmp/prontera.toml.new" "$tmp/prontera.toml"

RUST_LOG="${RUST_LOG:-info}" ./target/debug/prontera-server --config "$tmp/prontera.toml" &
server_pid=$!
for _ in $(seq 1 100); do
  if curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null; then break; fi
  if ! kill -0 "$server_pid" 2>/dev/null; then
    echo "server exited during startup" >&2
    exit 1
  fi
  sleep 0.1
done
curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null

RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" --identity "reconnect-observer-$$" \
  --credential "e2e-password" --create-role Observer --expect-peer Alpha \
  --expect-peer-buff 9103 --stay-seconds 20 --timeout-seconds 23 \
  > "$tmp/observer.log" 2>&1 &
observer_pid=$!

RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" --identity "reconnect-alpha-$$" \
  --credential "e2e-password" --create-role Alpha --expect-peer Observer \
  --expect-peer-buff 9103 --expect-npc "E2E Guide" --expect-template 150001 \
  --buff-skill 5003902 --reconnect-after-seconds 1 --reconnect-half-open \
  --reconnect-hold-seconds 5 --stay-seconds 12 --timeout-seconds 15 2>&1 | tee "$tmp/alpha.log"
alpha_pid=""
if ! wait "$observer_pid"; then
  cat "$tmp/observer.log" >&2
  exit 1
fi
observer_pid=""
grep -q "peer visible: Alpha" "$tmp/observer.log"
grep -q "peer buff applied: config=9103" "$tmp/observer.log"
grep -q "reconnect handshake: 1->4->2" "$tmp/alpha.log"
grep -q "old transport retired: reason=10" "$tmp/alpha.log"
grep -Eq 'reconnect resync: 1011->31005->31053->\[31104 x[1-9][0-9]*\]->31037 bases=([3-9]|[1-9][0-9]+)' "$tmp/alpha.log"
grep -q "replacement movement/heartbeat ok" "$tmp/alpha.log"

# Ready fallback must produce the same single resync without a ready RPC.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" --identity "reconnect-fallback-$$" \
  --credential "e2e-password" --create-role Fallback --expect-npc "E2E Guide" \
  --expect-template 150001 --reconnect-after-seconds 0 --reconnect-skip-ready \
  --timeout-seconds 15 2>&1 | tee "$tmp/fallback.log"
grep -q "reconnect resync: 1011->31005->31053->\[31104 x0\]->31037" "$tmp/fallback.log"

# A pre-rotation credential is refused and cannot disturb the retained role.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" --identity "reconnect-stale-$$" \
  --credential "e2e-password" --create-role Stale --reconnect-after-seconds 0 \
  --reconnect-stale-auth --timeout-seconds 15 2>&1 | tee "$tmp/stale.log"
grep -q "reconnect refused: stale auth" "$tmp/stale.log"

# False reconnect ready closes with reason 16 and performs final cleanup.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" --identity "reconnect-false-$$" \
  --credential "e2e-password" --create-role FalseReady --reconnect-after-seconds 0 \
  --reconnect-false-ready --timeout-seconds 15 2>&1 | tee "$tmp/false.log"
grep -q "false ready: reason=16" "$tmp/false.log"

echo "same-role reconnect e2e passed on ports $http_port/$micro_port/$game_port"
