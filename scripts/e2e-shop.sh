#!/usr/bin/env bash
# Synthetic 82332/82340/5024 purchase smoke test. No client export or art.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/e2e-log.sh

tmp="$(mktemp -d "${TMPDIR:-/tmp}/prontera-shop.XXXXXX")"
http_port=$((18000 + $$ % 1000))
micro_port=$((http_port + 3000))
game_port=$((http_port + 6000))
server_pid=""
cleanup() {
  if [[ -n "$server_pid" ]]; then
    kill "$server_pid" 2>/dev/null || true
    wait "$server_pid" 2>/dev/null || true
  fi
  if [[ "${KEEP_E2E:-0}" == "1" ]]; then
    printf 'e2e artifacts: %s\n' "$tmp" >&2
  else
    rm -rf "$tmp"
  fi
}
trap cleanup EXIT
cargo build -p ro3-server -p ro3-bot
mkdir -p "$tmp/data/config" "$tmp/data/sceneeditor" "$tmp/data/skills"
cat > "$tmp/data/config/MapConfig.json" <<'EOF'
{"10111":{"_iID":10111,"_kName":[1],"_kResSceneEditorName":"map_a","_iMapResourceID":501}}
EOF
cat > "$tmp/data/config/MapResource.json" <<'EOF'
{"501":{"_iID":501}}
EOF
cat > "$tmp/data/config/Localization_en.json" <<'EOF'
{"1":{"_iID":1,"_kDes":"Synthetic shop map"}}
EOF
cat > "$tmp/data/sceneeditor/map_a.json" <<'EOF'
{"m_kBornPoints":[{"isDefault":true,"position":{"x":156.0,"y":0.0,"z":192.0},"direction":0.0}],"kNpcList":{}}
EOF
cat > "$tmp/data/config/ShopConfig.json" <<'EOF'
{"9701":{"_iClassID":9701,"_iShopType":3},"900":{"_iClassID":900,"_iShopType":2}}
EOF
cat > "$tmp/data/config/ShopCommodityConfig.json" <<'EOF'
{
 "9810":{"_iID":9810,"_iClassID":9701,"_iItemId":501,"_kItemPerPrice":[1,0],
         "_iPurchaseNum":1,"_iPurchaseTimesLimit":1,"_kMultiverseArray":[0]},
 "9811":{"_iID":9811,"_iClassID":9701,"_iItemId":501,"_kItemPerPrice":[1,25]},
 "9812":{"_iID":9812,"_iClassID":900,"_iItemId":501,"_kItemPerPrice":[1,0]}
}
EOF
cat > "$tmp/data/config/ItemConfig.json" <<'EOF'
{"1":{"_iID":1,"_iType":1},"501":{"_iID":501,"_iType":9,"_iStackLimit":100}}
EOF
cat > "$tmp/data/config/BackpackConfig.json" <<'EOF'
{"1":{"_iID":1,"_iTabCapacity":60,"_iTabContent":[9]},"2":{"_iID":2,"_iTabCapacity":60,"_iTabContent":[5]},
 "3":{"_iID":3,"_iTabCapacity":10,"_iTabContent":[]},"4":{"_iID":4,"_iTabCapacity":10,"_iTabContent":[]},
 "5":{"_iID":5,"_iTabCapacity":10,"_iTabContent":[]}}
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
[accounts]
allow_registration = true
login_attempts_per_minute = 100
[world]
position_save_seconds = 30
reconnect_grace_seconds = 0
EOF
RUST_LOG="${RUST_LOG:-info}" ./target/debug/prontera-server --config "$tmp/prontera.toml" &
server_pid=$!
for _ in $(seq 1 100); do
  if curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null; then break; fi
  if ! kill -0 "$server_pid" 2>/dev/null; then echo "server exited during startup" >&2; exit 1; fi
  sleep 0.1
done
curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null
bot() {
  RUST_LOG=info ./target/debug/prontera-bot \
    --http "http://127.0.0.1:$http_port" --micro "127.0.0.1:$micro_port" \
    --game "127.0.0.1:$game_port" --credential "e2e-password" "$@"
}
bot --identity "shop-single-$$" --create-role ShopHero --timeout-seconds 8 \
  --shop-buy 9810:1 --shop-buy 9810:1 --shop-buy 9811:1 \
  --shop-expect-result 0 --shop-expect-result 2304 --shop-expect-result 192 \
  --shop-expect-bag 501:1 --shop-expect-count 9810:1 2>&1 | tee "$tmp/single.log"
e2e_log_matches "$tmp/single.log" 'shop publication: 5024 and 5009 verified'
bot --identity "shop-single-$$" --timeout-seconds 8 --shop-expect-login-count 9810:1 \
  2>&1 | tee "$tmp/relog.log"
e2e_log_matches "$tmp/relog.log" 'heartbeat ok'
bot --identity "shop-batch-$$" --create-role BatchHero --timeout-seconds 8 \
  --shop-batch --shop-buy 9812:1 --shop-buy 9811:1 --shop-buy 9812:1 \
  --shop-expect-result 0 --shop-expect-result 192 --shop-expect-result 0 \
  --shop-expect-bag 501:2 --shop-expect-count 9812:2 2>&1 | tee "$tmp/batch.log"
e2e_log_matches "$tmp/batch.log" 'shop publication: 5024 and 5009 verified'
python3 -I - "$tmp/data/prontera.db" <<'PY'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1])
count = conn.execute("SELECT COUNT(*) FROM operation_receipt WHERE command_kind = 'cd13a/npc-shop-buy'").fetchone()[0]
assert count == 3, count
print(f"shop receipts verified: {count}")
PY
printf 'NPC/point shop purchase E2E passed\n'
