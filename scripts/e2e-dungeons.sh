#!/usr/bin/env bash
# Multi-dungeon 5062 progress, preferences and PlayerAsset replay over GameGate.
set -euo pipefail
cd "$(dirname "$0")/.."

tmp="$(mktemp -d "${TMPDIR:-/tmp}/prontera-e2e-dungeon.XXXXXX")"
http_port=$((19000 + $$ % 500))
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
mkdir -p "$tmp/data/config" "$tmp/data/sceneeditor"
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
name = "E2EDungeon"
utc_offset_seconds = 28800

[accounts]
allow_registration = true
max_roles = 6

[world]
reconnect_grace_seconds = 0
EOF
cat > "$tmp/data/config/JobConfig.json" <<'EOF'
{"1000": {"_iID": 1000, "_iDungeonJobPositionID": [11, 12, 99]}}
EOF
cat > "$tmp/data/config/DungeonJobPositionConfig.json" <<'EOF'
{"11": {"_iID": 11}, "12": {"_iID": 12}}
EOF
cat > "$tmp/data/config/TenGameplayConfig.json" <<'EOF'
{"100": {"_iID": 100, "_iGroup": 1, "_iDifficulty": 1, "_kBoss": [[1, 200, 7]]},
 "101": {"_iID": 101, "_iGroup": 1, "_iDifficulty": 1, "_kBoss": [[1, 201, 7]], "_kLimit": [1, 2]}}
EOF
cat > "$tmp/data/config/TenGameplayBossConfig.json" <<'EOF'
{"200": {"_iID": 200, "_iDungeon": 300, "_iPartAward": 400},
 "201": {"_iID": 201, "_iDungeon": 30333, "_iBoss": 150003, "_iPartAward": 400, "_iMatchID": 9001}}
EOF
cat > "$tmp/data/config/TenGameplayRefreshTimeConfig.json" <<'EOF'
{"1": {"_iID": 1, "_iGroupID": 1, "_iRewardNumRefreshType": 1, "_iRewardNumRefreshParam": [5], "_iRewardMaxNum": 3, "_iAddRewardNum": 2}}
EOF
cat > "$tmp/data/config/MatchConfig.json" <<'EOF'
{"9001": {"_iID": 9001, "_iMatchType": 2, "_iStartQuantity": 2}}
EOF
cat > "$tmp/data/config/MapConfig.json" <<'EOF'
{"10111": {"_iID": 10111, "_kName": [1], "_kResSceneEditorName": "south_gate_e2e", "_iFly": 1},
 "20222": {"_iID": 20222, "_kName": [1], "_kResSceneEditorName": "butterfly_e2e", "_iFly": 1},
 "30333": {"_iID": 30333, "_kName": [1], "_kResSceneEditorName": "multi_boss_e2e", "_iMapResourceID": 501}}
EOF
cat > "$tmp/data/config/DungeonConfig.json" <<'EOF'
{"20222": {"_iID": 20222, "_iDungeonType": 1, "_iGamePlayType": 6, "_iRoleCntLimit": 1},
 "30333": {"_iID": 30333, "_iDungeonType": 1, "_iGamePlayType": 6, "_iRoleCntLimit": 2}}
EOF
cat > "$tmp/data/config/NPCConfig.json" <<'EOF'
{"150003": {"_iID": 150003, "_iNPCType": 1, "_iLevel": 1, "_iAttribute": 9002, "_iAI": 20000001, "_iCamp": 2, "_iElement": 3, "_iRace": 1, "_iSize": 1, "_iDrop": 900}}
EOF
cat > "$tmp/data/config/AIConfig.json" <<'EOF'
{"20000001": {"_iID": 20000001, "_iRoamDis": 0, "_iRoamTime": 2000, "_iViewRange": 800, "_iChaseDistance": 1800}}
EOF
cat > "$tmp/data/config/AttriMonsterConfig.json" <<'EOF'
{"9002": {"_iID": 9002, "_kAttri": [[101, 60], [102, 10], [103, 5], [104, 1], [105, 3], [106, 2], [109, 12], [110, 8], [111, 1], [113, 140]]}}
EOF
cat > "$tmp/data/sceneeditor/south_gate_e2e.json" <<'EOF'
{"m_kBornPoints": [{"isDefault": true, "position": {"x": 156.0, "y": 0.0, "z": 192.0}, "direction": 0.0}], "kNpcList": {}}
EOF
cat > "$tmp/data/sceneeditor/butterfly_e2e.json" <<'EOF'
{
  "m_kBornPoints": [{"isDefault": true, "position": {"x": 400.0, "y": 0.0, "z": 500.0}, "direction": 0.0}],
  "kNpcList": {},
  "m_kWorldMonsterSpawnPoints": {
    "1": {"Id": 1, "monsterGroupId": 9, "m_kConfigIds": [150003],
          "position": {"x": 405.0, "y": 0.0, "z": 505.0}, "direction": 180.0}
  },
  "m_kWorldMonsterSpawnGroups": {
    "9": {"Id": 9, "m_bUseMaxMinRefreshId": false,
          "genNumberRandomRange": {"x": 1.0}, "reSpawnTime": {"x": 7.0}}
  }
}
EOF
cat > "$tmp/data/sceneeditor/multi_boss_e2e.json" <<'EOF'
{"m_kBornPoints": [{"isDefault": true, "position": {"x": 600.0, "y": 0.0, "z": 700.0}, "direction": 0.0}], "kNpcList": {}}
EOF

start_server() {
  RUST_LOG=info ./target/debug/prontera-server --config "$tmp/prontera.toml" \
    > "$tmp/server-${1}.log" 2>&1 &
  server_pid=$!
  for _ in $(seq 1 100); do
    if curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null; then
      return
    fi
    if ! kill -0 "$server_pid" 2>/dev/null; then
      echo "server exited during startup" >&2
      cat "$tmp/server-${1}.log" >&2
      exit 1
    fi
    sleep 0.1
  done
  echo "server did not become ready" >&2
  exit 1
}

stop_server() {
  if [[ -n "$server_pid" ]]; then
    kill "$server_pid" 2>/dev/null || true
    wait "$server_pid" 2>/dev/null || true
    server_pid=""
  fi
}

run_bot() {
  local phase="$1"
  shift
  RUST_LOG=info ./target/debug/prontera-bot \
    --http "http://127.0.0.1:$http_port" \
    --micro "127.0.0.1:$micro_port" \
    --game "127.0.0.1:$game_port" \
    --identity "dungeon-$$" --credential "dungeon-password" \
    --create-role DungeonRunner "$@" \
    2>&1 | tee "$tmp/bot-${phase}.log"
}

start_server first
run_bot first --dungeon-e2e
grep -q "dungeon progress: login/position/guide/asset replay verified" "$tmp/bot-first.log"
run_bot first-enter --dungeon-enter-e2e
grep -q "dungeon enter/leave: private instance, wave, multi-boss and return verified" "$tmp/bot-first-enter.log"
run_bot first-party --party-dungeon-e2e
grep -q "party dungeon: shared instance, boss AOI and return verified" "$tmp/bot-first-party.log"
stop_server
start_server resumed
run_bot resumed --dungeon-e2e
grep -q "dungeon progress: login/position/guide/asset replay verified" "$tmp/bot-resumed.log"
run_bot resumed-enter --dungeon-enter-e2e
grep -q "dungeon enter/leave: private instance, wave, multi-boss and return verified" "$tmp/bot-resumed-enter.log"
run_bot resumed-party --party-dungeon-e2e
grep -q "party dungeon: shared instance, boss AOI and return verified" "$tmp/bot-resumed-party.log"
python3 -I - "$tmp/data/prontera.db" "dungeon-$$" <<'PY'
import json
import sqlite3
import sys

conn = sqlite3.connect(sys.argv[1])
row = conn.execute(
    "SELECT dungeon_state FROM role WHERE account = ?", (sys.argv[2],)
).fetchone()
assert row is not None and row[0] is not None
state = json.loads(row[0])
assert state["JobPosition"] == 11, state
assert state["FirstSetted"] is True, state
assert state["Allowances"], state
PY

echo "dungeon progress e2e passed on ports $http_port/$micro_port/$game_port"
