#!/usr/bin/env bash
# Territory map/stage/guild projections over encrypted GameGate.
set -euo pipefail
cd "$(dirname "$0")/.."

tmp="$(mktemp -d "${TMPDIR:-/tmp}/prontera-e2e-territory.XXXXXX")"
http_port=$((21000 + $$ % 400))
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
mkdir -p "$tmp/data/config"
cat > "$tmp/data/config/GVGWarZoneConfig.json" <<'EOF'
{"1": {"_iID": 1, "_iType": 1, "_iBelongID": 0},
 "2": {"_iID": 2, "_iType": 2, "_iBelongID": 1},
 "3": {"_iID": 3, "_iType": 3, "_iBelongID": 2}}
EOF
cat > "$tmp/data/config/TerritoryWarStageConfig.json" <<'EOF'
{"1": {"_iStageID": 1, "_iStageType": 6, "_iTimeLimitID": 1}}
EOF
cat > "$tmp/data/config/TimeLimitConfig.json" <<'EOF'
{"1": {"_iTimeLimitId": 1, "_iServerOpenStart": 10, "_iServerOpenEnd": 20}}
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
name = "E2ETerritory"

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
  RUST_LOG=info ./target/debug/prontera-bot \
    --http "http://127.0.0.1:$http_port" \
    --micro "127.0.0.1:$micro_port" \
    --game "127.0.0.1:$game_port" \
    --identity "territory-$$" --credential "territory-password" \
    --create-role TerritoryWatcher --territory-e2e \
    2>&1 | tee "$tmp/bot-${phase}.log"
  grep -q "territory projections: login/map/stage/guild verified" "$tmp/bot-${phase}.log"
}

start_server first
run_bot first
stop_server
start_server resumed
run_bot resumed

echo "territory projection e2e passed on ports $http_port/$micro_port/$game_port"
