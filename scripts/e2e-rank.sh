#!/usr/bin/env bash
# Read-only Micro RankService 1401 equipment leaderboard smoke test.
# Reuse e2e.sh's fresh client data, SQLite DB and server bootstrap, stopping
# immediately before its first game scenario so this test stays focused.
set -euo pipefail
cd "$(dirname "$0")/.."

generated="scripts/.e2e-rank.$$.sh"
trap 'rm -f "$generated"' EXIT
awk '/^RUST_LOG=info \.\/target\/debug\/prontera-bot \\$/ {exit} {print}' scripts/e2e.sh > "$generated"

cat >> "$generated" <<'RANK_CASE'
# The prefix above defined tmp, the three ports, server_pid and cleanup.
bot() {
  RUST_LOG=info ./target/debug/prontera-bot \
    --http "http://127.0.0.1:$http_port" \
    --micro "127.0.0.1:$micro_port" \
    --game "127.0.0.1:$game_port" \
    "$@"
}

wait_ready() {
  for _ in $(seq 1 100); do
    if curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null; then
      return 0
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

rank_db_snapshot() {
  python3 - "$tmp/data/prontera.db" <<'PY'
import sqlite3
import sys

conn = sqlite3.connect(f"file:{sys.argv[1]}?mode=ro", uri=True)
for table in ("role", "item", "currency"):
    exists = conn.execute(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?", (table,)
    ).fetchone()
    if exists:
        rows = conn.execute(f'SELECT * FROM "{table}" ORDER BY rowid').fetchall()
        print(table, repr(rows))
PY
}

# Bot A crafts one unappraised piece of rank-1/subtype-4 gear (entry 622).
bot --identity "e2e-rank-a-$$" --credential "e2e-password" \
  --create-role RankHero --attack-monster 150010 --attack-skill 5003301 \
  --craft-rank 1 --craft-subtype 4 --craft-material 620=1 --craft-material 7=5 \
  --stay-seconds 8 2>&1 | tee "$tmp/bot-rank-a-craft.log"

read -r crafted_entry crafted_guid < <(perl -ne '
  if (/equipment crafted: rank=1 subtype=4 entry=(\d+) guid=(\d+)/) {
    print "$1 $2\n"; exit
  }
' "$tmp/bot-rank-a-craft.log")
[[ "$crafted_entry" == "622" ]]
role_id=$(perl -ne 'if (/role selected role=(\d+)/) { print $1; exit }' "$tmp/bot-rank-a-craft.log")
[[ -n "$role_id" ]]

# Bot B is a different account and has not selected a role. The fresh board must
# exclude A's unappraised item. Every probe also checks malformed/unsupported ids.
bot --identity "e2e-rank-b-$$" --credential "e2e-password" \
  --micro-rank-range 1:1401 --micro-rank-start 1 --micro-rank-end 200 \
  2>&1 | tee "$tmp/bot-rank-b-before.log"
grep -q "rank probe: malformed rank id rejected" "$tmp/bot-rank-b-before.log"
grep -q "rank probe: unsupported rank ids return empty boards" "$tmp/bot-rank-b-before.log"
grep -q "rank probe: response .*count=0 rows=0" "$tmp/bot-rank-b-before.log"
if grep -q "rank probe: row .*guid=$crafted_guid" "$tmp/bot-rank-b-before.log"; then
  echo "unappraised equipment leaked into the rank board" >&2
  exit 1
fi

# Appraise through the existing 31401 path. ro3-bot verifies result=0, a positive
# itemInfos[2] score and the matching post-reply 5009 appraisal flag for this GUID.
bot --identity "e2e-rank-a-$$" --credential "e2e-password" \
  --appraise-item "$crafted_entry" --stay-seconds 3 \
  2>&1 | tee "$tmp/bot-rank-a-appraise.log"
score=$(perl -ne '
  if (/equipment appraised: entry=\d+ guid=\d+ result=0 score=(\d+)/) {
    print $1; exit
  }
' "$tmp/bot-rank-a-appraise.log")
[[ -n "$score" && "$score" -gt 0 ]]
grep -q "equipment appraised: entry=$crafted_entry guid=$crafted_guid result=0 score=$score" \
  "$tmp/bot-rank-a-appraise.log"

# A has disconnected. Restart against the same SQLite file so no process-local
# rank snapshot can survive, then read A's offline public equipment as B.
kill -TERM "$server_pid"
wait "$server_pid" 2>/dev/null || true
server_pid=""
RUST_LOG="${RUST_LOG:-info}" ./target/debug/prontera-server --config "$tmp/prontera.toml" &
server_pid=$!
wait_ready
rank_db_snapshot > "$tmp/rank-db-before.txt"

bot --identity "e2e-rank-b-$$" --credential "e2e-password" \
  --micro-rank-range 1:1401 --micro-rank-start 1 --micro-rank-end 200 \
  2>&1 | tee "$tmp/bot-rank-b-range.log"
grep -q "rank probe: response .*count=1 rows=1" "$tmp/bot-rank-b-range.log"
[[ $(grep -c "rank probe: row .*guid=$crafted_guid" "$tmp/bot-rank-b-range.log") -eq 1 ]]
grep -q "rank probe: row .*role=$role_id" "$tmp/bot-rank-b-range.log"
grep -q "rank probe: row .*guid=$crafted_guid.*score=$score" "$tmp/bot-rank-b-range.log"
grep "rank probe: row " "$tmp/bot-rank-b-range.log" | sed 's/^.*rank probe: row /rank probe: row /; s/ method="[^"]*"//' > "$tmp/rank-row-range.txt"

bot --identity "e2e-rank-b-$$" --credential "e2e-password" \
  --micro-rank-query 1:1401 --micro-rank-uids "$crafted_guid" \
  2>&1 | tee "$tmp/bot-rank-b-query.log"
grep -q "rank probe: response .*count=1 rows=1" "$tmp/bot-rank-b-query.log"
grep "rank probe: row " "$tmp/bot-rank-b-query.log" | sed 's/^.*rank probe: row /rank probe: row /; s/ method="[^"]*"//' > "$tmp/rank-row-query.txt"
cmp "$tmp/rank-row-range.txt" "$tmp/rank-row-query.txt"

# Unknown GUIDs keep the total Count but return no rows.
bot --identity "e2e-rank-b-$$" --credential "e2e-password" \
  --micro-rank-query 1:1401 --micro-rank-uids 999999999999 \
  2>&1 | tee "$tmp/bot-rank-b-query-unknown.log"
grep -q "rank probe: response .*count=1 rows=0" "$tmp/bot-rank-b-query-unknown.log"

# Oversized Before/After values are clamped by the client and server; the window
# is contiguous and contains the target row.
bot --identity "e2e-rank-b-$$" --credential "e2e-password" \
  --micro-rank-surrounding 1:1401 --micro-rank-user "$crafted_guid" \
  --micro-rank-before 100 --micro-rank-after 100 \
  2>&1 | tee "$tmp/bot-rank-b-surrounding.log"
grep -q "rank probe: response .*count=1 rows=1" "$tmp/bot-rank-b-surrounding.log"
grep -q "rank probe: row .*guid=$crafted_guid" "$tmp/bot-rank-b-surrounding.log"

# Reconnect B and repeat the query: order, Count and decoded GameData are stable.
bot --identity "e2e-rank-b-$$" --credential "e2e-password" \
  --micro-rank-query 1:1401 --micro-rank-uids "$crafted_guid" \
  2>&1 | tee "$tmp/bot-rank-b-query-reconnect.log"
grep -q "rank probe: response .*count=1 rows=1" "$tmp/bot-rank-b-query-reconnect.log"
grep "rank probe: row " "$tmp/bot-rank-b-query-reconnect.log" | sed 's/^.*rank probe: row /rank probe: row /; s/ method="[^"]*"//' > "$tmp/rank-row-reconnect.txt"
cmp "$tmp/rank-row-query.txt" "$tmp/rank-row-reconnect.txt"

# Public rank reads must not mutate role, bag/item or currency state.
rank_db_snapshot > "$tmp/rank-db-after.txt"
cmp "$tmp/rank-db-before.txt" "$tmp/rank-db-after.txt"
echo "rank e2e: 1401 equipment board is committed, ordered and read-only"
RANK_CASE

bash "$generated"
