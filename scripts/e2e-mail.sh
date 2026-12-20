#!/usr/bin/env bash
# System text mail over the real encrypted MicroGate, including restart durability.
set -euo pipefail
cd "$(dirname "$0")/.."

cargo build -p ro3-server -p ro3-bot

# Load the throwaway server/fixture preamble, stopping before its first server launch.
preamble="$(mktemp "${TMPDIR:-/tmp}/ro3-mail-preamble.XXXXXX")"
sed '/^RUST_LOG=.*target\/debug\/prontera-server/,$d' scripts/e2e.sh > "$preamble"
source "$preamble"
rm -f "$preamble"

operator_token="mail-$$-$(date +%s)"
sed "s/^allow_registration = true$/allow_registration = true\noperator_token = \"$operator_token\"/" \
  "$tmp/prontera.toml" > "$tmp/prontera.toml.new"
mv "$tmp/prontera.toml.new" "$tmp/prontera.toml"

start_server() {
  RUST_LOG="${RUST_LOG:-info}" ./target/debug/prontera-server --config "$tmp/prontera.toml" &
  server_pid=$!
  for _ in $(seq 1 100); do
    if curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null; then
      return
    fi
    if ! kill -0 "$server_pid" 2>/dev/null; then
      echo "server exited during startup" >&2
      exit 1
    fi
    sleep 0.1
  done
  echo "server did not become ready" >&2
  exit 1
}

stop_server() {
  if [[ -n "${server_pid:-}" ]]; then
    kill "$server_pid" 2>/dev/null || true
    wait "$server_pid" 2>/dev/null || true
    server_pid=""
  fi
}

start_server
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "mail-user-$$" --credential "mail-password" \
  --create-role MailUser --mail-e2e --mail-phase online \
  --mail-operator-token "$operator_token" 2>&1 | tee "$tmp/mail-online.log"
grep -q "mail push: service=MailService method=newMailNotice" "$tmp/mail-online.log"
grep -q "mail online closed loop: read/delete verified" "$tmp/mail-online.log"
grep -q "mail offline committed: id=" "$tmp/mail-online.log"

# A separate role receives item/currency attachments and claims them through 31602.
claim_identity="mc-$$-$(date +%s)"
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" --identity "$claim_identity" \
  --credential "mail-password" --create-role MailClaim --stay-seconds 1 \
  2>&1 | tee "$tmp/mail-claim-create.log"
# Recover the newly created role id.
claim_role=$(python3 -I - "$tmp/data/prontera.db" "$claim_identity" <<'PY'
import sqlite3
import sys

conn = sqlite3.connect(sys.argv[1])
row = conn.execute("SELECT id FROM role WHERE account = ?", (sys.argv[2],)).fetchone()
assert row is not None
print(row[0])
PY
)
claim_body=$(python3 -I - "$claim_role" <<'PY'
import json
import sys

print(json.dumps({"role_id": int(sys.argv[1]), "title": "附件", "content": "领取材料",
                  "attachments": [{"entry": 501, "count": 2}, {"entry": 7, "count": 5}]}))
PY
)
claim_response=$(curl -sf -H 'Content-Type: application/json' \
  -H "x-prontera-operator: $operator_token" -d "$claim_body" \
  "http://127.0.0.1:$http_port/prontera/mail/system")
claim_mail_id=$(python3 -I -c 'import json,sys; print(json.loads(sys.argv[1])["data"]["mail_id"])' "$claim_response")
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" --identity "$claim_identity" \
  --credential "mail-password" --claim-mail "$claim_mail_id" \
  2>&1 | tee "$tmp/mail-claim.log"
grep -q "mail claim response verified" "$tmp/mail-claim.log"
python3 -I - "$tmp/data/prontera.db" "$claim_role" "$claim_mail_id" <<'PY'
import json
import sqlite3
import sys

conn = sqlite3.connect(sys.argv[1])
role_id, mail_id = int(sys.argv[2]), sys.argv[3]
assert conn.execute("SELECT SUM(stack) FROM item WHERE role_id = ? AND entry = 501", (role_id,)).fetchone()[0] == 2
assert conn.execute("SELECT amount FROM currency WHERE role_id = ? AND entry = 7", (role_id,)).fetchone()[0] == 5
mailbox = json.loads(conn.execute("SELECT payload FROM mailbox WHERE role_id = ?", (role_id,)).fetchone()[0])
letter = next(item for item in mailbox["Letters"] if item["Id"] == mail_id)
assert letter["Claimed"] is True, letter
print("mail sqlite: attachments claimed atomically")
PY

stop_server
python3 -I - "$tmp/data/prontera.db" <<'PY'
import json
import sqlite3
import sys

conn = sqlite3.connect(sys.argv[1])
row = conn.execute("SELECT payload FROM mailbox").fetchone()
assert row is not None, "mailbox row missing after online phase"
mailbox = json.loads(row[0])
assert len(mailbox["Letters"]) == 1, mailbox
letter = mailbox["Letters"][0]
assert letter["Category"] == 1, letter
assert letter["Sender"] == "RO3", letter
assert letter["SenderId"] == "0", letter
assert letter["Title"] == "离线通知", letter
assert letter["Read"] is False, letter
assert mailbox["NextId"] >= int(letter["Id"]), mailbox
print("mail sqlite: offline letter persisted")
PY

start_server
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "mail-user-$$" --credential "mail-password" \
  --mail-e2e --mail-phase resume 2>&1 | tee "$tmp/mail-resume.log"
grep -q "mail resume: persisted content and login notice verified" "$tmp/mail-resume.log"
grep -q "mail e2e passed" "$tmp/mail-resume.log"

body='{"role_id":999999,"title":"x","content":"y"}'
missing=$(curl -s -o /dev/null -w '%{http_code}' -H 'Content-Type: application/json' \
  -d "$body" "http://127.0.0.1:$http_port/prontera/mail/system")
wrong=$(curl -s -o /dev/null -w '%{http_code}' -H 'Content-Type: application/json' \
  -H 'x-prontera-operator: wrong' -d "$body" \
  "http://127.0.0.1:$http_port/prontera/mail/system")
forwarded=$(curl -s -o /dev/null -w '%{http_code}' -H 'Content-Type: application/json' \
  -H "x-prontera-operator: $operator_token" -H 'x-forwarded-for: 127.0.0.1' \
  -d "$body" "http://127.0.0.1:$http_port/prontera/mail/system")
unknown=$(curl -s -o /dev/null -w '%{http_code}' -H 'Content-Type: application/json' \
  -H "x-prontera-operator: $operator_token" -d "$body" \
  "http://127.0.0.1:$http_port/prontera/mail/system")
[[ "$missing" == "404" && "$wrong" == "404" && "$forwarded" == "404" && "$unknown" == "404" ]]

python3 -I - "$tmp/data/prontera.db" <<'PY'
import json
import sqlite3
import sys

conn = sqlite3.connect(sys.argv[1])
row = conn.execute("SELECT payload FROM mailbox").fetchone()
assert row is not None, "mailbox row missing after resume phase"
mailbox = json.loads(row[0])
assert mailbox["Letters"] == [], mailbox
print("mail sqlite: mailbox empty after resume delete")
PY

echo "system text mail e2e passed on ports $http_port/$micro_port/$game_port"
