#!/usr/bin/env bash
# Two synthetic accounts exercise durable party membership, party chat and same-role reconnect.
set -euo pipefail
cd "$(dirname "$0")/.."

tmp="$(mktemp -d "${TMPDIR:-/tmp}/prontera-party.XXXXXX")"
http_port=$((19000 + $$ % 2000))
micro_port=$((http_port + 3000))
game_port=$((http_port + 6000))
server_pid=""
cleanup() {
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
name = "PartyE2E"

[accounts]
allow_registration = true
max_roles = 6
EOF
mkdir -p "$tmp/data/config" "$tmp/data/skills"
cat > "$tmp/data/config/SkillConfig.json" <<'EOF'
{"800001":{"_iID":800001,"_iBasicType":1,"_kScriptLogic":"Praefatio","_iScriptShow":800001,"_iRelease":1,"_iDistanceMax":500,"_kBuff1":[[9001,10000,5000]]},"800003":{"_iID":800003,"_iBasicType":1,"_kScriptLogic":"Offertorium","_iScriptShow":800001,"_iRelease":1,"_iDistanceMax":500,"_kDescData":["30","20","20","60"],"_kBuff1":[[9002,10000,2000]]}}
EOF
cat > "$tmp/data/config/BuffConfig.json" <<'EOF'
{"9001":{"_iID":9001,"_iBuffID":9001,"_iTime":5000,"_iStackType":4,"_kChangeAttri":[[101,10]]},"9002":{"_iID":9002,"_iBuffID":9002,"_iTime":2000}}
EOF
cat > "$tmp/data/skills/skill_800001.json" <<'EOF'
{"800001":{"m_kSelectInfo":[{"m_kSelectType":2,"m_kSelectSubType":2},{"m_kSelectType":2,"m_kSelectSubType":16}]}}
EOF
RUST_LOG=info ./target/debug/prontera-server --config "$tmp/prontera.toml" > "$tmp/server.log" 2>&1 &
server_pid=$!
for _ in $(seq 1 100); do
  if curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null; then break; fi
  if ! kill -0 "$server_pid" 2>/dev/null; then cat "$tmp/server.log" >&2; exit 1; fi
  sleep 0.1
done
curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null

RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "party-a-$$" --credential "e2e-password" --create-role PartyLead \
  --party --party-buff-skill 800001 --party-buff-config 9001 --party-hymn-skill 800003 \
  --party-peer-identity "party-b-$$" --party-peer-credential "e2e-password" \
  --party-peer-role PartyMember --timeout-seconds 15 2>&1 | tee "$tmp/bot.log"

grep -q "party E2E passed" "$tmp/bot.log"
grep -q "party chat solo refusal passed" "$tmp/bot.log"
grep -q "party chat cross-member delivery/history replay passed" "$tmp/bot.log"
grep -q "party chat kick cleanup passed" "$tmp/bot.log"
echo "party buff/chat E2E passed on ports $http_port/$micro_port/$game_port"
