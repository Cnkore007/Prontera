#!/usr/bin/env bash
# Offline private chat over the encrypted GameGate, including restart durability.
set -euo pipefail
cd "$(dirname "$0")/.."

tmp="$(mktemp -d "${TMPDIR:-/tmp}/prontera-e2e-chat.XXXXXX")"
http_port=$((18000 + $$ % 1000))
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
name = "E2EChat"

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

bot() {
  local identity="$1"
  local credential="$2"
  shift 2
  RUST_LOG=info ./target/debug/prontera-bot \
    --http "http://127.0.0.1:$http_port" \
    --micro "127.0.0.1:$micro_port" \
    --game "127.0.0.1:$game_port" \
    --identity "$identity" --credential "$credential" "$@"
}

start_server first
sender="chat-sender-$$"
recipient="chat-recipient-$$"
bot "$recipient" "chat-password" --create-role ChatRecipient \
  > "$tmp/recipient-create.log" 2>&1
recipient_role=$(python3 -I - "$tmp/data/prontera.db" "$recipient" <<'PY'
import sqlite3
import sys

conn = sqlite3.connect(sys.argv[1])
row = conn.execute("SELECT id FROM role WHERE account = ?", (sys.argv[2],)).fetchone()
assert row is not None
print(row[0])
PY
)
# Let the server finish unbinding the disconnected recipient before sending.
sleep 0.3
bot "$sender" "chat-password" --create-role ChatSender \
  --private-chat-send "$recipient_role" 2>&1 | tee "$tmp/sender.log"
grep -q "private chat sent: target=$recipient_role committed=true" "$tmp/sender.log"
sender_role=$(python3 -I - "$tmp/data/prontera.db" "$sender" <<'PY'
import sqlite3
import sys

conn = sqlite3.connect(sys.argv[1])
row = conn.execute("SELECT id FROM role WHERE account = ?", (sys.argv[2],)).fetchone()
assert row is not None
print(row[0])
PY
)
python3 -I - "$tmp/data/prontera.db" "$sender_role" "$recipient_role" <<'PY'
import sqlite3
import sys

conn = sqlite3.connect(sys.argv[1])
sender, recipient = int(sys.argv[2]), int(sys.argv[3])
row = conn.execute(
    "SELECT delivered, length(payload) FROM private_chat WHERE sender_id = ? AND recipient_id = ?",
    (sender, recipient),
).fetchone()
assert row is not None and row[0] == 0 and row[1] > 0, row
PY

stop_server
start_server resumed
bot "$recipient" "chat-password" --private-chat-history "$sender_role" \
  2>&1 | tee "$tmp/recipient-history.log"
grep -q "private chat history: offline handover verified once" "$tmp/recipient-history.log"
python3 -I - "$tmp/data/prontera.db" "$sender_role" "$recipient_role" <<'PY'
import sqlite3
import sys

conn = sqlite3.connect(sys.argv[1])
sender, recipient = int(sys.argv[2]), int(sys.argv[3])
row = conn.execute(
    "SELECT delivered FROM private_chat WHERE sender_id = ? AND recipient_id = ?",
    (sender, recipient),
).fetchone()
assert row == (1,), row
PY

echo "offline private chat e2e passed on ports $http_port/$micro_port/$game_port"
