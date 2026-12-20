#!/usr/bin/env bash
# Two bots enter the spawn scene and must see each other's entity (31037).
# Usage: scripts/e2e-two.sh
set -euo pipefail
cd "$(dirname "$0")/.."

tmp="$(mktemp -d "${TMPDIR:-/tmp}/prontera-e2e2.XXXXXX")"
http_port=$((17000 + $$ % 2000))
micro_port=$((http_port + 3000))
game_port=$((http_port + 6000))
server_pid=""
bot_a_pid=""

cleanup() {
  if [[ -n "$bot_a_pid" ]]; then
    kill "$bot_a_pid" 2>/dev/null || true
    wait "$bot_a_pid" 2>/dev/null || true
  fi
  if [[ -n "$server_pid" ]]; then
    kill "$server_pid" 2>/dev/null || true
    wait "$server_pid" 2>/dev/null || true
  fi
  rm -rf "$tmp"
}
trap cleanup EXIT

cargo build -p ro3-server -p ro3-bot

cat > "$tmp/prontera.toml" <<EOF
[server]
bind = "127.0.0.1"
public_host = "127.0.0.1"
http_port = $http_port
micro_port = $micro_port
game_port = $game_port
data_dir = "$tmp/data"
drain_timeout_seconds = 1

[cluster]
id = 1
name = "E2E2"

[accounts]
allow_registration = true
max_roles = 6

[world]
# This regression checks the original two-client AOI flow, not grace retention.
reconnect_grace_seconds = 0
EOF

# A friendly area buff: the selector admits self and other living players, and the
# radius/target cap make both spawn-point occupants recipients.
mkdir -p "$tmp/data/config" "$tmp/data/skills"
cat > "$tmp/data/config/SkillConfig.json" <<'EOF'
{"5003902": {"_iID": 5003902, "_iSkillID": 50039, "_iBasicType": 1,
             "_iRangeType": 2, "_iRelease": 2, "_iTargetMax": 2,
             "_iDistanceMax": 3000, "_iCD": 5000, "_iActionTime": 300,
             "_kRange": [1000], "_iScriptShow": 700003,
             "_kBuff1": [[9103, 10000, 10000]]}}
EOF
cat > "$tmp/data/config/BuffConfig.json" <<'EOF'
{"9103": {"_iID": 9103, "_iBuffID": 9103, "_iTime": 10000,
          "_iMaxStack": 1, "_kChangeAttri": [[105, 4]]}}
EOF
cat > "$tmp/data/skills/skill_700003.json" <<'EOF'
{"700003": {"m_kSelectInfo": [{"m_kSelectType": 2, "m_kSelectSubType": 0}]}}
EOF

RUST_LOG=info ./target/debug/prontera-server --config "$tmp/prontera.toml" &
server_pid=$!

for _ in $(seq 1 100); do
  if curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null; then
    break
  fi
  if ! kill -0 "$server_pid" 2>/dev/null; then
    echo "server exited during startup" >&2
    exit 1
  fi
  sleep 0.1
done
curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null

RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "two-a-$$" --credential "e2e-password" \
  --create-role Alpha --expect-peer Beta --buff-skill 5003902 --expect-peer-buff 9103 \
  --stay-seconds 30 --timeout-seconds 15 \
  > "$tmp/bot-a.log" 2>&1 &
bot_a_pid=$!

sleep 1

if ! RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "two-b-$$" --credential "e2e-password" \
  --create-role Beta --expect-peer Alpha --expect-peer-buff 9103 --walk-x 160 \
  --stay-seconds 30 --timeout-seconds 15 \
  2>&1 | tee "$tmp/bot-b.log"; then
  echo "bot B failed; bot A log:" >&2
  cat "$tmp/bot-a.log" >&2
  echo "bot B log:" >&2
  cat "$tmp/bot-b.log" >&2
  exit 1
fi

if ! wait "$bot_a_pid"; then
  echo "bot A failed; log:" >&2
  cat "$tmp/bot-a.log" >&2
  exit 1
fi
bot_a_pid=""
grep -q "peer visible: Beta" "$tmp/bot-a.log"
grep -q "peer visible: Alpha" "$tmp/bot-b.log"
grep -q "buff applied: skill=5003902 config=9103" "$tmp/bot-a.log"
grep -q "peer buff applied: config=9103" "$tmp/bot-a.log"
grep -q "peer buff applied: config=9103" "$tmp/bot-b.log"
grep -Eq "peer movement speed: uid=[0-9]+ speed=7(\.0+)?" "$tmp/bot-a.log"
echo "two-client visibility, friendly buff and movement speed passed on ports $http_port/$micro_port/$game_port"
