#!/usr/bin/env bash
# Synthetic portal/Kafra wire and durable-return smoke test. No client export or art.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/e2e-log.sh

tmp="$(mktemp -d "${TMPDIR:-/tmp}/prontera-npc.XXXXXX")"
http_port=$((17000 + $$ % 1000))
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
{"10111":{"_iID":10111,"_kName":[1],"_kResSceneEditorName":"map_a","_iMapResourceID":501},
 "20222":{"_iID":20222,"_kName":[2],"_kResSceneEditorName":"map_b","_iMapResourceID":502},
 "30333":{"_iID":30333,"_kName":[3],"_kResSceneEditorName":"map_c","_iMapResourceID":503}}
EOF
cat > "$tmp/data/config/MapResource.json" <<'EOF'
{"501":{"_iID":501},"502":{"_iID":502},"503":{"_iID":503}}
EOF
cat > "$tmp/data/config/NPCConfig.json" <<'EOF'
{"7010001":{"_iID":7010001,"_kName":[1],"_iCamp":1,"_iInteractID":[8,9]}}
EOF
cat > "$tmp/data/config/Localization_en.json" <<'EOF'
{"1":{"_iID":1,"_kDes":"Guide"},"2":{"_iID":2,"_kDes":"Map B"},"3":{"_iID":3,"_kDes":"Map C"}}
EOF
mkdir -p "$tmp/localization/zh-CN"
cat > "$tmp/localization/zh-CN/text.json" <<'EOF'
{"1":"中文向导"}
EOF
cat > "$tmp/data/sceneeditor/map_a.json" <<'EOF'
{"m_kBornPoints":[{"isDefault":true,"position":{"x":156.0,"y":0.0,"z":192.0},"direction":0.0}],
 "kNpcList":{
  "0":{"NpcTag":28,"NpcId":7010001,"IsKaPuLaPos":true,"x":154.0,"y":0.0,"z":190.0,"eulerAnglesY":90.0,"Id":11,"AreaID":12},
  "1":{"NpcTag":26,"NpcId":7010001,"x":160.0,"y":0.0,"z":192.0,"eulerAnglesY":180.0,"Id":21,
       "TravelPointID":22,"TravelTargetInfoArray":[{"MapID":20222,"TravelPointID":22}],
       "FootholdPos_x":2.0,"FootholdPos_y":0.0,"FootholdPos_z":3.0,"FootholdPosRot":90.0}}}
EOF
cat > "$tmp/data/sceneeditor/map_b.json" <<'EOF'
{"m_kBornPoints":[{"isDefault":true,"position":{"x":400.0,"y":0.0,"z":500.0},"direction":0.0}],
 "kNpcList":{"0":{"NpcTag":28,"NpcId":7010001,"IsKaPuLaPos":true,"x":400.0,"y":0.0,"z":500.0,"eulerAnglesY":90.0},
             "1":{"NpcTag":26,"NpcId":7010001,"x":402.0,"y":0.0,"z":500.0,"eulerAnglesY":0.0,"TravelPointID":22}}}
EOF
cat > "$tmp/data/sceneeditor/map_c.json" <<'EOF'
{"m_kBornPoints":[{"isDefault":true,"position":{"x":1.0,"y":0.0,"z":1.0},"direction":0.0}]}
EOF
cat > "$tmp/data/sceneeditor/MapLinkData.json" <<'EOF'
{"Capra":{"20222":{}}}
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
[localization]
locale = "zh-CN"
dir = "$tmp/localization"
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
portal_uid=$(( (1 << 40) + (10111 << 16) + 1 ))
kafra_uid=$(( (1 << 40) + (10111 << 16) ))
bot --identity "npc-portal-$$" --create-role PortalHero --timeout-seconds 8 \
  --expect-npc "中文向导" \
  --npc-uid "$portal_uid" --npc-query-point 11 --npc-query-point 12 \
  --npc-query-point 11 --npc-query-point 999 --npc-expect-point 11 --npc-expect-point 12 \
  --npc-interaction 8 --npc-target-scene 20222 --npc-expect-result 0 \
  2>&1 | tee "$tmp/portal.log"
e2e_log_matches "$tmp/portal.log" 'npc interaction: .*result=0 switch=true loaded=true'
bot --identity "npc-portal-$$" --timeout-seconds 8 --expect-scene 20222 \
  2>&1 | tee "$tmp/return.log"
bot --identity "npc-kafra-$$" --create-role KafraHero --timeout-seconds 8 \
  --npc-uid "$kafra_uid" --npc-query-point 11 --npc-expect-point 11 \
  --npc-interaction 9 --npc-target-scene 20222 --npc-expect-result 0 \
  2>&1 | tee "$tmp/kafra.log"
e2e_log_matches "$tmp/kafra.log" 'npc interaction: .*result=0 switch=true loaded=true'
bot --identity "npc-refused-$$" --create-role RefusedHero --timeout-seconds 8 \
  --npc-uid "$kafra_uid" --npc-query-point 999 \
  --npc-interaction 9 --npc-target-scene 30333 --npc-expect-result 806 \
  2>&1 | tee "$tmp/refused.log"
e2e_log_matches "$tmp/refused.log" 'npc interaction: .*result=806 switch=false'
printf 'NPC portal/Kafra E2E passed\n'
