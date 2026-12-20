#!/usr/bin/env bash
# Skill learning, bar loading, unlearned-cast refusal, learned cast and 31113 cooldown over the encrypted path.
set -euo pipefail
cd "$(dirname "$0")/.."

tmp="$(mktemp -d "${TMPDIR:-/tmp}/prontera-skills.XXXXXX")"
http_port=$((17000 + $$ % 1000))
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
mkdir -p "$tmp/data/config" "$tmp/data/sceneeditor" "$tmp/data/skills"
cat > "$tmp/data/config/JobConfig.json" <<'EOF'
{"1000":{"_iID":1000,"_iJobRank":1,"_iParentId":0,"_kSkillNormalID":[1000001]}}
EOF
cat > "$tmp/data/config/JobLvConfig.json" <<'EOF'
{"101":{"_iID":101,"_iMaxJobLv":10,"_iJobeExp":100,"_iSkillPoint":1}}
EOF
cat > "$tmp/data/config/SkillConfig.json" <<'EOF'
{"1000001":{"_iID":1000001,"_iSkillID":10000,"_iLevel":1,"_iMode":0,"_iMaxLevel":1,"_iBasicType":1,"_iIsNormalAtk":1,"_iActionTime":500,"_iCD":1000,"_iDistanceMax":500,"_iScriptShow":700001},
 "1000101":{"_iID":1000101,"_iSkillID":10001,"_iLevel":1,"_iMode":0,"_iMaxLevel":1,"_iBasicType":1,"_iInitialLevel":0,"_iActionTime":300,"_iCD":1000,"_iDistanceMax":500,"_iDmgType":1,"_kDamageParam1":[10000],"_kDamageParam2":[10],"_iScriptShow":700001},
 "1000102":{"_iID":1000102,"_iSkillID":10001,"_iLevel":2,"_iMode":0,"_iMaxLevel":1,"_iBasicType":1,"_iInitialLevel":0,"_iActionTime":300,"_iCD":1000,"_iDistanceMax":500,"_iDmgType":1,"_kDamageParam1":[10000],"_kDamageParam2":[10],"_iScriptShow":700001}}
EOF
cat > "$tmp/data/config/SkillTreeConfig.json" <<'EOF'
{"1":{"_iID":1,"_iJob":1000,"_iY":0,"_iX1":10001}}
EOF
cat > "$tmp/data/skills/skill_700001.json" <<'EOF'
{"700001":{"m_kAtkPoints":[0.2]}}
EOF
cat > "$tmp/data/config/MapConfig.json" <<'EOF'
{"10111":{"_iID":10111,"_kName":[1],"_kResSceneEditorName":"map_a","_iMapResourceID":501}}
EOF
cat > "$tmp/data/config/MapResource.json" <<'EOF'
{"501":{"_iID":501}}
EOF
cat > "$tmp/data/config/Localization_en.json" <<'EOF'
{"1":{"_iID":1,"_kDes":"Skill Arena"}}
EOF
cat > "$tmp/data/config/NPCConfig.json" <<'EOF'
{"150001":{"_iID":150001,"_iNPCType":1,"_iLevel":1,"_iAttribute":9001,"_iAI":20000001,"_iCamp":2,"_iElement":1,"_iRace":1,"_iSize":1,"_kAttriScale":[[101,1000]],"_kSkills":[1000001],"_iBodyRemainTime":100,"_iDrop":900}}
EOF
cat > "$tmp/data/config/MultiverseGroupConfig.json" <<'EOF'
{"900":{"_iID":900,"_iType":0,"_iValue_default":700}}
EOF
cat > "$tmp/data/config/NPCDropConfig.json" <<'EOF'
{"700":{"0":{"_iDropPool1":500}}}
EOF
cat > "$tmp/data/config/DropPoolConfig.json" <<'EOF'
{"500":{"_iDropGroup_1":[10,1000000,1,10]}}
EOF
cat > "$tmp/data/config/DropGroupConfig.json" <<'EOF'
{"10":[{"_iWeights":1,"_kDropItem":100,"_iMinNumber":120,"_iMaxNumber":120}]}
EOF
cat > "$tmp/data/config/BaseLvConfig.json" <<'EOF'
{"1":{"_iID":1,"_iBaseExp":100,"_iStatusPoint":3},"2":{"_iID":2,"_iBaseExp":1000,"_iStatusPoint":3}}
EOF
cat > "$tmp/data/config/BaseLvLimitConfig.json" <<'EOF'
{"10001":{"_iID":10001,"_iBaseLimit":99}}
EOF
cat > "$tmp/data/config/AttriMonsterConfig.json" <<'EOF'
{"9001":{"_iID":9001,"_kAttri":[[101,50],[102,10],[103,20],[104,5],[105,3],[106,2],[109,12],[110,8],[111,1],[113,140]]}}
EOF
cat > "$tmp/data/config/AIConfig.json" <<'EOF'
{"20000001":{"_iID":20000001,"_iRoamDis":0,"_iRoamTime":1000,"_iViewRange":0,"_iChaseDistance":0}}
EOF
cat > "$tmp/data/sceneeditor/map_a.json" <<'EOF'
{"m_kBornPoints":[{"isDefault":true,"position":{"x":156.0,"y":0.0,"z":192.0},"direction":0.0}],
 "m_kWorldMonsterSpawnPoints":{"1":{"Id":1,"monsterGroupId":9,"m_kConfigIds":[150001],"position":{"x":160.0,"y":0.0,"z":192.0},"direction":0.0}},
 "m_kWorldMonsterSpawnGroups":{"9":{"Id":9,"m_bUseMaxMinRefreshId":false,"genNumberRandomRange":{"x":1.0},"reSpawnTime":{"x":1.0},"m_kMonsterRefreshLimitDatas":[{"m_kConfigId":150001,"m_iLimitCount_min":1,"m_iLimitCount_max":1}]}}}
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

RUST_LOG=info ./target/debug/prontera-server --config "$tmp/prontera.toml" &
server_pid=$!
for _ in $(seq 1 100); do
  if curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null; then break; fi
  if ! kill -0 "$server_pid" 2>/dev/null; then echo "server exited during startup" >&2; exit 1; fi
  sleep 0.1
done
curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null

RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" --identity "skills-$$" --credential "e2e-password" \
  --create-role SkillHero --timeout-seconds 10 --stay-seconds 5 \
  --learn-skill 10001:1 --load-skill 10001:1:1 --expect-unlearned-skill 1000102 --player-asset \
  --attack-monster 150001 --attack-skill 1000001 --cast-skill 1000101 --expect-skill-cooldown \
  2>&1 | tee "$tmp/bot.log"
grep -q "skill learned: group=10001 level=1" "$tmp/bot.log"
grep -q "skill loaded: group=10001 level=1 slot=1" "$tmp/bot.log"
grep -q "unlearned skill refused: id=1000102 result=3002" "$tmp/bot.log"
grep -q "skill cooldown: group=10001 mode=0 duration=1000" "$tmp/bot.log"
grep -q "player assets ready:" "$tmp/bot.log"
printf 'skill learning/load/cast E2E passed\n'
