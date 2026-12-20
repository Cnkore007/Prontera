#!/usr/bin/env bash
# Exercises SIGTERM clean drain, active-role final save, and deadline force-close.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/e2e-log.sh

tmp="$(mktemp -d "${TMPDIR:-/tmp}/prontera-shutdown.XXXXXX")"
http_port=$((23000 + $$ % 1000))
micro_port=$((http_port + 3000))
game_port=$((http_port + 6000))
server_pid=""
bot_pid=""
cleanup() {
  for pid in "$bot_pid" "$server_pid"; do
    if [[ -n "$pid" ]]; then kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; fi
  done
  if [[ "${KEEP_E2E:-0}" == "1" ]]; then echo "e2e artifacts: $tmp" >&2; else rm -rf "$tmp"; fi
}
trap cleanup EXIT
cargo build -p ro3-server -p ro3-bot
mkdir -p "$tmp/data/config" "$tmp/data/sceneeditor" "$tmp/data/nav"
cat > "$tmp/data/config/Localization_en.json" <<'JSON'
{"1": {"_iID": 1, "_kDes": "Prontera South Gate"}}
JSON
cat > "$tmp/data/sceneeditor/10111.json" <<'JSON'
{"m_kBornPoints": [{"isDefault": true, "position": {"x": 156, "y": 0, "z": 192}, "direction": 0}], "kNpcList": []}
JSON
cat > "$tmp/data/config/PublicParamConfig.json" <<'JSON'
{"BaseToJobConversionPercent": 1000}
JSON
cat > "$tmp/prontera.toml" <<TOML
[server]
bind = "127.0.0.1"
public_host = "127.0.0.1"
http_port = $http_port
micro_port = $micro_port
game_port = $game_port
data_dir = "$tmp/data"
drain_timeout_seconds = 1
[world]
position_save_seconds = 3600
reconnect_grace_seconds = 0
TOML
start_server() {
  RUST_LOG="${RUST_LOG:-info}" ./target/debug/prontera-server --config "$tmp/prontera.toml" > "$tmp/server.log" 2>&1 &
  server_pid=$!
  for _ in $(seq 1 100); do
    if curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null; then return; fi
    if ! kill -0 "$server_pid" 2>/dev/null; then cat "$tmp/server.log" >&2; exit 1; fi
    sleep 0.05
  done
  echo "server startup timed out" >&2; exit 1
}
start_server
RUST_LOG=info ./target/debug/prontera-bot --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" --game "127.0.0.1:$game_port" \
  --identity "shutdown-clean-$$" --credential "e2e-password" --create-role CleanDrain \
  --walk-x 166 --stay-seconds 1 --timeout-seconds 5 > "$tmp/clean-bot.log" 2>&1
bot_pid=""
grep -q "heartbeat ok" "$tmp/clean-bot.log"
kill -TERM "$server_pid"
started=$(date +%s%N)
while kill -0 "$server_pid" 2>/dev/null; do
  if (( $(date +%s%N) - started > 5000000000 )); then echo "clean shutdown exceeded deadline" >&2; exit 1; fi
  sleep 0.05
done
wait "$server_pid"
server_pid=""
(( $(date +%s%N) - started < 1500000000 ))
grep -q "world drain started" "$tmp/server.log"
saved_x="$(python3 - "$tmp/data/prontera.db" <<'PY'
import sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    print(db.execute("select pos_x from role where name='CleanDrain'").fetchone()[0])
PY
)"
[[ "$saved_x" == "166.0" ]]

# A live role must remain connected until the configured deadline, then receive final cleanup.
sed -i -e 's/drain_timeout_seconds = 1/drain_timeout_seconds = 2/' -e 's/reconnect_grace_seconds = 0/reconnect_grace_seconds = 60/' "$tmp/prontera.toml"
start_server
RUST_LOG=info ./target/debug/prontera-bot --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" --game "127.0.0.1:$game_port" \
  --identity "shutdown-timeout-$$" --credential "e2e-password" --create-role DeadlineDrain \
  --walk-x 167 --stay-seconds 60 --timeout-seconds 65 > "$tmp/timeout-bot.log" 2>&1 &
bot_pid=$!
for _ in $(seq 1 100); do
  if grep -q "heartbeat ok" "$tmp/timeout-bot.log" 2>/dev/null; then break; fi
  if ! kill -0 "$bot_pid" 2>/dev/null; then cat "$tmp/timeout-bot.log" >&2; exit 1; fi
  sleep 0.05
done
grep -q "heartbeat ok" "$tmp/timeout-bot.log"
kill -TERM "$server_pid"
for _ in $(seq 1 100); do
  if grep -q "world drain started" "$tmp/server.log" 2>/dev/null; then break; fi
  sleep 0.01
done
grep -q "world drain started" "$tmp/server.log"
if curl -sf --max-time 1 "http://127.0.0.1:$http_port/prontera/status" >/dev/null; then
  echo "HTTP listener still accepting during drain" >&2; exit 1
fi
if (echo > "/dev/tcp/127.0.0.1/$game_port") 2>/dev/null; then
  echo "GameGate listener still accepting during drain" >&2; exit 1
fi
started=$(date +%s%N)
while kill -0 "$server_pid" 2>/dev/null; do
  if (( $(date +%s%N) - started > 5000000000 )); then echo "forced shutdown exceeded deadline" >&2; exit 1; fi
  sleep 0.05
done
wait "$server_pid"
server_pid=""
elapsed_ms=$(( ($(date +%s%N) - started) / 1000000 ))
(( elapsed_ms >= 1900 && elapsed_ms < 4500 ))
grep -q "world drain started" "$tmp/server.log"
grep -q "shutdown drain deadline reached; force-closing transports" "$tmp/server.log"
grep -q "shutdown" "$tmp/server.log"
saved_x="$(python3 - "$tmp/data/prontera.db" <<'PY'
import sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    print(db.execute("select pos_x from role where name='DeadlineDrain'").fetchone()[0])
PY
)"
[[ "$saved_x" == "167.0" ]]
echo "graceful shutdown e2e passed on ports $http_port/$micro_port/$game_port (forced close ${elapsed_ms}ms)"
