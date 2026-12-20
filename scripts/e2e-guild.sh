#!/usr/bin/env bash
# Guild lifecycle, private home and category-3 group mail over encrypted GameGate/MicroGate.
set -euo pipefail
cd "$(dirname "$0")/.."

tmp="$(mktemp -d "${TMPDIR:-/tmp}/prontera-e2e-guild.XXXXXX")"
http_port=$((20000 + $$ % 500))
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
cat > "$tmp/data/config/GuildPositionConfig.json" <<'EOF'
{"2": {"_iID": 2, "_iPositionNum": 2}}
EOF
cat > "$tmp/data/config/GuildSettingConfig.json" <<'EOF'
{"GuildMap": {"_kValue": 4000101}, "GuildMassEmailNum": {"_kValue": 10}, "GuildMassEmailCD": {"_kValue": 0}, "GuildEmailContentNumNew": {"_kValue": [0, 80]}}
EOF
cat > "$tmp/data/config/MapConfig.json" <<'EOF'
{"4000101": {"_iID": 4000101, "_kName": [1], "_kResSceneEditorName": "guild_home_e2e", "_iMapResourceID": 501}}
EOF
cat > "$tmp/data/sceneeditor/guild_home_e2e.json" <<'EOF'
{"m_kBornPoints": [{"isDefault": true, "position": {"x": 400.0, "y": 0.0, "z": 500.0}, "direction": 0.0}], "kNpcList": {}}
EOF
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
name = "E2EGuild"

[accounts]
allow_registration = true
max_roles = 6

[world]
reconnect_grace_seconds = 0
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
  local marker="$2"
  shift 2
  RUST_LOG=info ./target/debug/prontera-bot \
    --http "http://127.0.0.1:$http_port" \
    --micro "127.0.0.1:$micro_port" \
    --game "127.0.0.1:$game_port" \
    --identity "guild-leader-$$" --credential "guild-password" \
    --create-role GuildLeader "$@" \
    2>&1 | tee "$tmp/bot-${phase}.log"
  grep -q -- "$marker" "$tmp/bot-${phase}.log"
}

start_server first
run_bot first "guild lifecycle: create/invite/join/transfer/disband verified" --guild-e2e
run_bot first-home "guild home: enter/base/private-instance/return/reuse/no-guild/group-mail verified" --guild-home-e2e
stop_server
start_server resumed
run_bot resumed "guild lifecycle: create/invite/join/transfer/disband verified" --guild-e2e
run_bot resumed-home "guild home: enter/base/private-instance/return/reuse/no-guild/group-mail verified" --guild-home-e2e --guild-home-resume
python3 -I - "$tmp/data/prontera.db" <<'PY'
import sqlite3
import sys

conn = sqlite3.connect(sys.argv[1])
assert conn.execute("SELECT COUNT(*) FROM guild").fetchone()[0] == 0
assert conn.execute("SELECT COUNT(*) FROM guild_member").fetchone()[0] == 0
assert conn.execute("SELECT COUNT(*) FROM role WHERE guild_id != 0").fetchone()[0] == 0
PY

echo "guild lifecycle e2e passed on ports $http_port/$micro_port/$game_port"
